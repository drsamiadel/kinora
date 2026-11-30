//! Smoothed cursor path.

use crate::spring::{spring_step, SpringParams};
use crate::RATE;
use kinora_project::{ClickEvent, MouseButton, MoveEvent, Smoothing};

#[derive(Debug, Clone, Copy, Default)]
pub struct CursorSample {
    pub x: f64,
    pub y: f64,
    /// Velocity in content units / second.
    pub vx: f64,
    pub vy: f64,
    /// 0..1 (idle fade).
    pub opacity: f64,
}

pub struct CursorTimeline {
    xs: Vec<f32>,
    ys: Vec<f32>,
    op: Vec<f32>,
    pub has_data: bool,
}

/// Linear interpolation of raw (filtered) moves.
struct RawPath<'a> {
    m: &'a [MoveEvent],
}

impl RawPath<'_> {
    fn at(&self, t: f64) -> (f64, f64) {
        let m = self.m;
        if m.is_empty() {
            return (0.5, 0.5);
        }
        if t <= m[0].t {
            return (m[0].x, m[0].y);
        }
        if t >= m[m.len() - 1].t {
            let l = m[m.len() - 1];
            return (l.x, l.y);
        }
        let i = m.partition_point(|e| e.t <= t);
        let (a, b) = (m[i - 1], m[i]);
        let span = (b.t - a.t).max(1e-6);
        let u = ((t - a.t) / span).clamp(0.0, 1.0);
        (a.x + (b.x - a.x) * u, a.y + (b.y - a.y) * u)
    }
}

/// Removes tiny hand jitter: drop samples that barely moved from the last kept one.
fn filter_shake(moves: &[MoveEvent]) -> Vec<MoveEvent> {
    let mut out: Vec<MoveEvent> = Vec::with_capacity(moves.len());
    for m in moves {
        if let Some(l) = out.last() {
            let d = ((m.x - l.x).powi(2) + (m.y - l.y).powi(2)).sqrt();
            if d < 0.0012 && m.t - l.t < 0.12 {
                continue;
            }
        }
        out.push(*m);
    }
    out
}

const SNAP: SpringParams = SpringParams::new(700.0, 52.0, 1.0);
const DRAG: SpringParams = SpringParams::new(1100.0, 66.0, 1.0);
const RAW: SpringParams = SpringParams::new(3000.0, 110.0, 1.0);

impl CursorTimeline {
    pub fn build(moves: &[MoveEvent], clicks: &[ClickEvent], duration: f64, smoothing: Smoothing, hide_idle: bool) -> Self {
        Self::build_with_raw(moves, clicks, duration, smoothing, hide_idle, &[])
    }

    /// Like [`build`](Self::build), but inside `raw` ranges (source seconds) the cursor follows
    /// the recorded path exactly (no smoothing), blending in and out quickly.
    pub fn build_with_raw(
        moves: &[MoveEvent],
        clicks: &[ClickEvent],
        duration: f64,
        smoothing: Smoothing,
        hide_idle: bool,
        raw_ranges: &[(f64, f64)],
    ) -> Self {
        let n = (duration * RATE).ceil() as usize + 2;
        let filtered = filter_shake(moves);
        let raw = RawPath { m: &filtered };
        let mut xs = Vec::with_capacity(n);
        let mut ys = Vec::with_capacity(n);
        let mut op = Vec::with_capacity(n);
        let dt = 1.0 / RATE;

        let downs: Vec<&ClickEvent> = clicks.iter().filter(|c| c.down).collect();
        // intervals where the left button is held
        let mut holds: Vec<(f64, f64)> = vec![];
        let mut open: Option<f64> = None;
        for c in clicks.iter().filter(|c| c.button == MouseButton::Left) {
            if c.down {
                open = Some(c.t);
            } else if let Some(s) = open.take() {
                holds.push((s, c.t));
            }
        }

        let base = smoothing.spring().map(SpringParams::from_tuple);
        let (mut x, mut y) = raw.at(0.0);
        let (mut vx, mut vy) = (0.0, 0.0);
        let mut last_motion_t = 0.0;
        let mut prev_raw = raw.at(0.0);
        let mut opacity: f64 = 1.0;

        for i in 0..n {
            let t = i as f64 * dt;
            let r = raw.at(t);
            if (r.0 - prev_raw.0).abs() + (r.1 - prev_raw.1).abs() > 0.0005 {
                last_motion_t = t;
            }
            prev_raw = r;

            let in_raw = raw_ranges.iter().any(|(a, b)| t >= *a && t <= *b);
            match base {
                Some(_) if in_raw => {
                    (x, vx) = spring_step(x, vx, r.0, RAW, dt);
                    (y, vy) = spring_step(y, vy, r.1, RAW, dt);
                }
                None => {
                    x = r.0;
                    y = r.1;
                }
                Some(bp) => {
                    // choose spring profile + target
                    let upcoming = downs.iter().find(|c| c.t >= t - 0.04 && c.t - t <= 0.16);
                    let held = holds.iter().any(|(a, b)| t >= *a + 0.05 && t <= *b);
                    let (p, target) = if let Some(c) = upcoming {
                        (SNAP, (c.x, c.y))
                    } else if held {
                        (DRAG, raw.at(t + DRAG.lag()))
                    } else {
                        (bp, raw.at(t + bp.lag()))
                    };
                    (x, vx) = spring_step(x, vx, target.0, p, dt);
                    (y, vy) = spring_step(y, vy, target.1, p, dt);
                }
            }

            if hide_idle {
                let idle = t - last_motion_t;
                let want = if idle > 2.2 { 0.0 } else { 1.0 };
                let rate = if want > opacity { 1.0 / 0.12 } else { 1.0 / 0.3 };
                opacity = if want > opacity { (opacity + rate * dt).min(1.0) } else { (opacity - rate * dt).max(0.0) };
            }
            xs.push(x as f32);
            ys.push(y as f32);
            op.push(opacity as f32);
        }
        Self { xs, ys, op, has_data: !moves.is_empty() }
    }

    fn idx(&self, t: f64) -> (usize, f64) {
        let f = (t.max(0.0) * RATE).min((self.xs.len() - 1) as f64);
        let i = f.floor() as usize;
        (i.min(self.xs.len() - 1), f - i as f64)
    }

    pub fn sample(&self, t: f64) -> CursorSample {
        if self.xs.is_empty() {
            return CursorSample { x: 0.5, y: 0.5, opacity: 0.0, ..Default::default() };
        }
        let (i, u) = self.idx(t);
        let j = (i + 1).min(self.xs.len() - 1);
        let lerp = |v: &Vec<f32>| v[i] as f64 + (v[j] as f64 - v[i] as f64) * u;
        let k = i.saturating_sub(1);
        let vx = (self.xs[j] as f64 - self.xs[k] as f64) * RATE / ((j - k).max(1) as f64);
        let vy = (self.ys[j] as f64 - self.ys[k] as f64) * RATE / ((j - k).max(1) as f64);
        CursorSample { x: lerp(&self.xs), y: lerp(&self.ys), vx, vy, opacity: lerp(&self.op) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smooth_reaches_click_position() {
        let moves = vec![
            MoveEvent { t: 0.0, x: 0.1, y: 0.1 },
            MoveEvent { t: 0.5, x: 0.8, y: 0.7 },
        ];
        let clicks = vec![ClickEvent { t: 0.6, x: 0.8, y: 0.7, button: MouseButton::Left, down: true }];
        let tl = CursorTimeline::build(&moves, &clicks, 2.0, Smoothing::Smooth, false);
        let s = tl.sample(0.6);
        assert!((s.x - 0.8).abs() < 0.02 && (s.y - 0.7).abs() < 0.02, "{s:?}");
    }
}
