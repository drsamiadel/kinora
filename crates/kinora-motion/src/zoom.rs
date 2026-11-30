//! Zoom ("virtual camera") timeline.

use crate::cursor::CursorTimeline;
use crate::spring::{spring_step, SpringParams};
use crate::RATE;
use kinora_project::{ClickEvent, MouseButton, Smoothing, ZoomMode, ZoomSegment};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZoomState {
    pub amount: f64,
    /// Desired view center in content coordinates.
    pub fx: f64,
    pub fy: f64,
}

impl Default for ZoomState {
    fn default() -> Self {
        Self { amount: 1.0, fx: 0.5, fy: 0.5 }
    }
}

impl ZoomState {
    /// Visible region of the content: (origin x, origin y, size) in content units.
    /// The region never leaves the content (edge snapping).
    pub fn view(&self) -> (f64, f64, f64) {
        let a = self.amount.max(1.0);
        let s = 1.0 / a;
        let ox = (self.fx - s / 2.0).clamp(0.0, 1.0 - s);
        let oy = (self.fy - s / 2.0).clamp(0.0, 1.0 - s);
        (ox, oy, s)
    }
}

pub struct ZoomTimeline {
    a: Vec<f32>,
    x: Vec<f32>,
    y: Vec<f32>,
}

fn clamp_focus(f: f64, a: f64) -> f64 {
    let h = 0.5 / a.max(1.0);
    f.clamp(h, 1.0 - h)
}

impl ZoomTimeline {
    pub fn build(zooms: &[ZoomSegment], cursor: &CursorTimeline, clicks: &[ClickEvent], duration: f64, smoothing: Smoothing) -> Self {
        let n = (duration * RATE).ceil() as usize + 2;
        let dt = 1.0 / RATE;
        let p = SpringParams::from_tuple(smoothing.spring().unwrap_or((260.0, 32.0, 1.0)));
        let snap = smoothing == Smoothing::None;
        let mut segs: Vec<ZoomSegment> = zooms.to_vec();
        segs.sort_by(|a, b| a.start.partial_cmp(&b.start).unwrap());
        let downs: Vec<&ClickEvent> = clicks
            .iter()
            .filter(|c| c.down && c.button == MouseButton::Left && (0.0..=1.0).contains(&c.x) && (0.0..=1.0).contains(&c.y))
            .collect();

        let (mut a, mut va) = (1.0f64, 0.0f64);
        let (mut fx, mut vfx, mut fy, mut vfy) = (0.5f64, 0.0f64, 0.5f64, 0.0f64);
        let mut out_a = Vec::with_capacity(n);
        let mut out_x = Vec::with_capacity(n);
        let mut out_y = Vec::with_capacity(n);
        // auto-mode focus memory, so the camera does not chase every cursor wiggle
        let mut auto_focus: Option<(f64, f64)> = None;
        let mut cur_seg: Option<u64> = None;

        for i in 0..n {
            let t = i as f64 * dt;
            let seg = segs.iter().find(|s| t >= s.start && t < s.end);
            if seg.map(|s| s.id) != cur_seg {
                cur_seg = seg.map(|s| s.id);
                auto_focus = None;
            }
            let (ta, tfx, tfy, instant) = match seg {
                None => (1.0, fx, fy, false),
                Some(s) => {
                    let amt = s.amount.max(1.0);
                    let (x, y) = match s.mode {
                        ZoomMode::Manual { x, y } => (x, y),
                        ZoomMode::Follow => {
                            let cur = cursor.sample(t);
                            (cur.x, cur.y)
                        }
                        ZoomMode::Auto => {
                            // latest click so far inside the segment, else the first upcoming one
                            let past = downs.iter().rev().find(|c| c.t <= t && c.t >= s.start - 0.8);
                            let next = downs.iter().find(|c| c.t >= s.start - 0.8 && c.t < s.end);
                            let base = past.or(next).map(|c| (c.x, c.y));
                            let cur = cursor.sample(t);
                            let mut f = auto_focus.or(base).unwrap_or((cur.x, cur.y));
                            if let Some(b) = base {
                                if past.is_some() {
                                    f = b;
                                }
                            }
                            // follow the cursor if it leaves the visible region
                            let view = 1.0 / amt;
                            let margin = view * 0.38;
                            if (cur.x - f.0).abs() > margin || (cur.y - f.1).abs() > margin {
                                f = (cur.x, cur.y);
                            }
                            auto_focus = Some(f);
                            f
                        }
                    };
                    (amt, clamp_focus(x, amt), clamp_focus(y, amt), s.instant)
                }
            };

            if snap || instant {
                a = ta;
                fx = tfx;
                fy = tfy;
                va = 0.0;
                vfx = 0.0;
                vfy = 0.0;
            } else {
                (a, va) = spring_step(a, va, ta, p, dt);
                if a < 1.02 && ta > 1.0 {
                    // still (almost) unzoomed: aim instantly, nobody can see it
                    fx = tfx;
                    fy = tfy;
                    vfx = 0.0;
                    vfy = 0.0;
                } else {
                    (fx, vfx) = spring_step(fx, vfx, tfx, p, dt);
                    (fy, vfy) = spring_step(fy, vfy, tfy, p, dt);
                }
            }
            out_a.push(a.max(1.0) as f32);
            out_x.push(fx as f32);
            out_y.push(fy as f32);
        }
        Self { a: out_a, x: out_x, y: out_y }
    }

    pub fn sample(&self, t: f64) -> ZoomState {
        if self.a.is_empty() {
            return ZoomState::default();
        }
        let f = (t.max(0.0) * RATE).min((self.a.len() - 1) as f64);
        let i = f.floor() as usize;
        let j = (i + 1).min(self.a.len() - 1);
        let u = f - i as f64;
        let l = |v: &Vec<f32>| v[i] as f64 + (v[j] as f64 - v[i] as f64) * u;
        ZoomState { amount: l(&self.a), fx: l(&self.x), fy: l(&self.y) }
    }
}

/// Generate zoom segments from clicks (content coordinates).
pub fn auto_zoom_segments(clicks: &[ClickEvent], duration: f64, amount: f64, first_id: u64) -> Vec<ZoomSegment> {
    let mut downs: Vec<&ClickEvent> = clicks
        .iter()
        .filter(|c| c.down && c.button == MouseButton::Left && (0.0..=1.0).contains(&c.x) && (0.0..=1.0).contains(&c.y))
        .collect();
    downs.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap());
    let mut ranges: Vec<(f64, f64)> = vec![];
    for c in downs {
        let (s, e) = ((c.t - 0.7).max(0.0), (c.t + 1.9).min(duration));
        if let Some(last) = ranges.last_mut() {
            if s <= last.1 + 0.8 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        ranges.push((s, e));
    }
    ranges
        .into_iter()
        .filter(|(s, e)| e - s > 0.6)
        .enumerate()
        .map(|(i, (start, end))| ZoomSegment { id: first_id + i as u64, start, end, amount, mode: ZoomMode::Auto, instant: false })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_project::MoveEvent;

    #[test]
    fn view_stays_inside() {
        let z = ZoomState { amount: 2.0, fx: 0.95, fy: 0.02 };
        let (ox, oy, s) = z.view();
        assert!(ox + s <= 1.0 + 1e-9 && oy >= 0.0);
    }

    #[test]
    fn zooms_in_on_click() {
        let clicks = vec![ClickEvent { t: 2.0, x: 0.8, y: 0.3, button: MouseButton::Left, down: true }];
        let moves = vec![MoveEvent { t: 0.0, x: 0.8, y: 0.3 }];
        let segs = auto_zoom_segments(&clicks, 6.0, 2.0, 1);
        assert_eq!(segs.len(), 1);
        let cur = CursorTimeline::build(&moves, &clicks, 6.0, Smoothing::Medium, false);
        let tl = ZoomTimeline::build(&segs, &cur, &clicks, 6.0, Smoothing::Medium);
        let s = tl.sample(2.5);
        assert!(s.amount > 1.8, "{s:?}");
        assert!((s.fx - 0.75).abs() < 0.01, "{s:?}"); // clamped to 1 - 0.5/2
        assert!(tl.sample(5.9).amount < 1.3);
    }
}
