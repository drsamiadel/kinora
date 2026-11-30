//! Clip timeline: maps output time (what the viewer sees) to source time (what was recorded).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    /// Source start, seconds.
    pub start: f64,
    /// Source end, seconds.
    pub end: f64,
    pub speed: f64,
}

impl Clip {
    pub fn out_len(&self) -> f64 {
        ((self.end - self.start) / self.speed).max(0.0)
    }
}

/// One clip covering the recording, split around paused intervals.
pub fn clips_without_pauses(duration: f64, pauses: &[(f64, f64)]) -> Vec<Clip> {
    let mut clips = vec![];
    let mut cursor = 0.0;
    let mut ps: Vec<(f64, f64)> = pauses.to_vec();
    ps.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    for (a, b) in ps {
        if a > cursor + 0.05 {
            clips.push(Clip { start: cursor, end: a.min(duration), speed: 1.0 });
        }
        cursor = cursor.max(b);
    }
    if duration > cursor + 0.05 {
        clips.push(Clip { start: cursor, end: duration, speed: 1.0 });
    }
    if clips.is_empty() {
        clips.push(Clip { start: 0.0, end: duration.max(0.1), speed: 1.0 });
    }
    clips
}

pub fn output_duration(clips: &[Clip]) -> f64 {
    clips.iter().map(|c| c.out_len()).sum()
}

/// Output time -> (clip index, source time).
pub fn out_to_src(clips: &[Clip], t: f64) -> (usize, f64) {
    let mut acc = 0.0;
    for (i, c) in clips.iter().enumerate() {
        let len = c.out_len();
        if t < acc + len || i == clips.len() - 1 {
            let local = (t - acc).clamp(0.0, len);
            return (i, c.start + local * c.speed);
        }
        acc += len;
    }
    (0, 0.0)
}

/// Source time -> output time, if the source time is inside a clip.
pub fn src_to_out(clips: &[Clip], s: f64) -> Option<f64> {
    let mut acc = 0.0;
    for c in clips {
        if s >= c.start && s <= c.end {
            return Some(acc + (s - c.start) / c.speed);
        }
        acc += c.out_len();
    }
    None
}

/// Source time -> output time, clamping into the nearest clip boundary when cut out.
pub fn src_to_out_clamped(clips: &[Clip], s: f64) -> f64 {
    let mut acc = 0.0;
    for c in clips {
        if s < c.start {
            return acc;
        }
        if s <= c.end {
            return acc + (s - c.start) / c.speed;
        }
        acc += c.out_len();
    }
    acc
}

/// Output start time of each clip.
pub fn clip_out_starts(clips: &[Clip]) -> Vec<f64> {
    let mut acc = 0.0;
    clips
        .iter()
        .map(|c| {
            let s = acc;
            acc += c.out_len();
            s
        })
        .collect()
}

/// Split the clip under output time `t`. Returns true if a split happened.
pub fn split_at(clips: &mut Vec<Clip>, t: f64) -> bool {
    let (i, s) = out_to_src(clips, t);
    let c = clips[i];
    if s - c.start < 0.1 || c.end - s < 0.1 {
        return false;
    }
    clips[i].end = s;
    clips.insert(i + 1, Clip { start: s, end: c.end, speed: c.speed });
    true
}

/// Remove the output range [a, b) from the timeline. Keeps at least one clip.
pub fn remove_range(clips: &mut Vec<Clip>, a: f64, b: f64) {
    let (a, b) = (a.min(b), a.max(b));
    if b - a < 0.01 {
        return;
    }
    split_at(clips, a);
    split_at(clips, b);
    let starts = clip_out_starts(clips);
    let kept: Vec<Clip> = clips
        .iter()
        .zip(starts)
        .filter(|(c, s)| !(*s >= a - 1e-6 && s + c.out_len() <= b + 1e-6))
        .map(|(c, _)| *c)
        .collect();
    if !kept.is_empty() {
        *clips = kept;
    }
}

/// Keep only the output range [a, b).
pub fn keep_range(clips: &mut Vec<Clip>, a: f64, b: f64) {
    let (a, b) = (a.min(b), a.max(b));
    if b - a < 0.01 {
        return;
    }
    split_at(clips, a);
    split_at(clips, b);
    let starts = clip_out_starts(clips);
    let kept: Vec<Clip> = clips
        .iter()
        .zip(starts)
        .filter(|(c, s)| *s >= a - 1e-6 && s + c.out_len() <= b + 1e-6)
        .map(|(c, _)| *c)
        .collect();
    if !kept.is_empty() {
        *clips = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_roundtrip() {
        let clips = vec![
            Clip { start: 0.0, end: 4.0, speed: 1.0 },
            Clip { start: 6.0, end: 10.0, speed: 2.0 },
        ];
        assert!((output_duration(&clips) - 6.0).abs() < 1e-9);
        assert_eq!(out_to_src(&clips, 2.0).1, 2.0);
        assert!((out_to_src(&clips, 5.0).1 - 8.0).abs() < 1e-9);
        assert!((src_to_out(&clips, 8.0).unwrap() - 5.0).abs() < 1e-9);
        assert!(src_to_out(&clips, 5.0).is_none());
    }

    #[test]
    fn pauses_become_cuts() {
        let c = clips_without_pauses(10.0, &[(3.0, 5.0)]);
        assert_eq!(c.len(), 2);
        assert_eq!(c[1].start, 5.0);
    }

    #[test]
    fn split() {
        let mut c = vec![Clip { start: 0.0, end: 10.0, speed: 1.0 }];
        assert!(split_at(&mut c, 4.0));
        assert_eq!(c.len(), 2);
        assert_eq!(c[0].end, 4.0);
    }

    #[test]
    fn remove_and_keep_ranges() {
        let mut c = vec![Clip { start: 0.0, end: 10.0, speed: 1.0 }];
        remove_range(&mut c, 2.0, 5.0);
        assert!((output_duration(&c) - 7.0).abs() < 1e-6, "{c:?}");
        let mut k = vec![Clip { start: 0.0, end: 10.0, speed: 1.0 }];
        keep_range(&mut k, 2.0, 5.0);
        assert!((output_duration(&k) - 3.0).abs() < 1e-6 && (k[0].start - 2.0).abs() < 1e-6, "{k:?}");
    }
}
