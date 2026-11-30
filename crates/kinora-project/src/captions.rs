//! Captions: turning recognised speech into short on-screen cues (≤ 2 lines of ~42 characters),
//! and writing cues as SubRip (`.srt`) / WebVTT (`.vtt`).

use crate::text::{TextItem, TextStyle};

/// One recognised word (or word piece), times in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: f64,
    pub end: f64,
}

/// One caption on screen.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    /// At most two lines joined by `\n`.
    pub text: String,
}

pub const MAX_LINE: usize = 42;
pub const MAX_LINES: usize = 2;
/// Longest time one cue stays on screen.
pub const MAX_CUE_SECONDS: f64 = 7.0;

fn chars(s: &str) -> usize {
    s.chars().count()
}

fn ends_sentence(w: &str) -> bool {
    matches!(w.trim_end().chars().last(), Some('.' | '!' | '?' | '؟' | '…' | '۔'))
}

fn ends_clause(w: &str) -> bool {
    matches!(w.trim_end().chars().last(), Some(',' | '،' | ';' | '؛' | ':'))
}

/// Break `text` into lines of at most `max` characters, balanced (two lines of similar length
/// rather than one full and one short). Words are never cut; a text that does not fit in
/// `max_lines` lines comes back with more lines (see [`fits`]).
pub fn wrap_lines(text: &str, max: usize, max_lines: usize) -> Vec<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return vec![];
    }
    let total = chars(&words.join(" "));
    if total <= max || max_lines < 2 {
        return vec![words.join(" ")];
    }
    // Best two-line split: both lines fit, the longer one as short as possible.
    let mut best: Option<(usize, usize)> = None;
    for i in 1..words.len() {
        let (a, b) = (chars(&words[..i].join(" ")), chars(&words[i..].join(" ")));
        if a <= max && b <= max && best.is_none_or(|(_, m)| a.max(b) < m) {
            best = Some((i, a.max(b)));
        }
    }
    if let Some((i, _)) = best {
        return vec![words[..i].join(" "), words[i..].join(" ")];
    }
    // Greedy fill.
    let mut out: Vec<String> = vec![];
    let mut cur = String::new();
    for w in words {
        if !cur.is_empty() && chars(&cur) + 1 + chars(w) > max {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Does `text` fit in one cue ([`MAX_LINES`] lines of [`MAX_LINE`] characters)?
pub fn fits(text: &str) -> bool {
    let l = wrap_lines(text, MAX_LINE, MAX_LINES);
    l.len() <= MAX_LINES && l.iter().all(|x| chars(x) <= MAX_LINE)
}

/// Group words into cues: a cue ends at a sentence end (once it has some text), when two lines
/// are full, after [`MAX_CUE_SECONDS`], or at a pause of more than 0.8 s.
pub fn cues_from_words(words: &[Word]) -> Vec<Cue> {
    let cap = MAX_LINE * MAX_LINES;
    let mut cues = vec![];
    let mut cur: Vec<&Word> = vec![];
    let flush = |cur: &mut Vec<&Word>, cues: &mut Vec<Cue>| {
        if cur.is_empty() {
            return;
        }
        let text = cur.iter().map(|w| w.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
        let lines = wrap_lines(&text, MAX_LINE, MAX_LINES);
        if !lines.is_empty() {
            cues.push(Cue { start: cur[0].start, end: cur[cur.len() - 1].end.max(cur[0].start + 0.3), text: lines.join("\n") });
        }
        cur.clear();
    };
    for w in words.iter().filter(|w| !w.text.trim().is_empty()) {
        if let Some(last) = cur.last() {
            let joined = cur.iter().map(|x| x.text.trim()).chain(std::iter::once(w.text.trim())).collect::<Vec<_>>().join(" ");
            let long = w.end - cur[0].start > MAX_CUE_SECONDS;
            let pause = w.start - last.end > 0.8;
            let soft = chars(&joined) > cap / 2 && ends_clause(&last.text);
            if !fits(&joined) || long || pause || soft {
                flush(&mut cur, &mut cues);
            }
        }
        cur.push(w);
        let len: usize = cur.iter().map(|x| chars(x.text.trim()) + 1).sum();
        if ends_sentence(&w.text) && len >= 12 {
            flush(&mut cur, &mut cues);
        }
    }
    flush(&mut cur, &mut cues);
    // No overlaps, and a short gap is closed so captions do not flicker.
    for i in 1..cues.len() {
        let next = cues[i].start;
        let prev = &mut cues[i - 1];
        if prev.end > next {
            prev.end = next;
        } else if next - prev.end < 0.25 {
            prev.end = next;
        }
    }
    cues
}

fn ts(t: f64, sep: char) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    format!("{:02}:{:02}:{:02}{sep}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// SubRip text (UTF-8, CRLF like most players expect).
pub fn to_srt(cues: &[Cue]) -> String {
    let mut s = String::new();
    for (i, c) in cues.iter().enumerate() {
        s.push_str(&format!("{}\r\n{} --> {}\r\n{}\r\n\r\n", i + 1, ts(c.start, ','), ts(c.end, ','), c.text.replace('\n', "\r\n")));
    }
    s
}

/// WebVTT text.
pub fn to_vtt(cues: &[Cue]) -> String {
    let mut s = String::from("WEBVTT\n\n");
    for c in cues {
        s.push_str(&format!("{} --> {}\n{}\n\n", ts(c.start, '.'), ts(c.end, '.'), c.text));
    }
    s
}

/// Caption text items for `cues` (source times), ids from `first_id`.
pub fn cues_to_items(cues: &[Cue], first_id: u64, style: TextStyle) -> Vec<TextItem> {
    cues.iter()
        .enumerate()
        .map(|(i, c)| TextItem { id: first_id + i as u64, start: c.start, end: c.end, text: c.text.clone(), style, caption: true })
        .collect()
}

/// The project's caption items as cues in *output* time (after cuts and speed changes); parts
/// that were cut out are dropped.
pub fn project_cues(p: &crate::ProjectConfig) -> Vec<Cue> {
    let mut v: Vec<Cue> = p
        .texts
        .iter()
        .filter(|t| t.caption && !t.text.trim().is_empty())
        .filter_map(|t| {
            let a = crate::src_to_out_clamped(&p.clips, t.start);
            let b = crate::src_to_out_clamped(&p.clips, t.end);
            (b - a > 0.05).then(|| Cue { start: a, end: b, text: t.text.trim().to_string() })
        })
        .collect();
    v.sort_by(|a, b| a.start.total_cmp(&b.start));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str, step: f64) -> Vec<Word> {
        s.split(' ').enumerate().map(|(i, w)| Word { text: w.into(), start: i as f64 * step, end: i as f64 * step + step * 0.9 }).collect()
    }

    #[test]
    fn wraps_balanced() {
        let l = wrap_lines("one two three four five six seven eight nine ten eleven twelve", 42, 2);
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|x| x.chars().count() <= 42), "{l:?}");
        assert!((l[0].len() as i32 - l[1].len() as i32).abs() < 12, "{l:?}");
        assert_eq!(wrap_lines("short", 42, 2), vec!["short".to_string()]);
    }

    #[test]
    fn splits_long_speech() {
        let text = "this is a rather long sentence that keeps going and going without any stop so it must be split into more than one caption on the screen";
        let c = cues_from_words(&words(text, 0.3));
        assert!(c.len() >= 2, "{c:?}");
        for cue in &c {
            assert!(cue.text.lines().count() <= 2);
            assert!(cue.text.lines().all(|l| l.chars().count() <= MAX_LINE), "{cue:?}");
            assert!(cue.end - cue.start <= MAX_CUE_SECONDS + 0.5);
        }
        for p in c.windows(2) {
            assert!(p[0].end <= p[1].start + 1e-9);
        }
    }

    #[test]
    fn arabic_sentences_and_srt() {
        let c = cues_from_words(&words("مرحبا بكم في كينورا. هذا اختبار للترجمة", 0.4));
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(c[0].text.ends_with("كينورا."));
        let srt = to_srt(&c);
        assert!(srt.starts_with("1\r\n00:00:00,000 --> "));
        assert!(to_vtt(&c).starts_with("WEBVTT\n\n00:00:00.000 --> "));
        assert_eq!(ts(3723.456, ','), "01:02:03,456");
    }
}
