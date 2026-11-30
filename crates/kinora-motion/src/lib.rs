//! Kinora motion engine: deterministic, seekable animation timelines.
//!
//! Everything that moves in the final video (cursor, zoom, camera scale) is
//! precomputed here at [`RATE`] Hz from the recorded events and the project
//! config, then sampled by the renderer for both preview and export.

pub mod spring;
pub mod cursor;
pub mod zoom;

pub use cursor::{CursorSample, CursorTimeline};
pub use spring::{spring_step, SpringParams};
pub use zoom::{auto_zoom_segments, ZoomState, ZoomTimeline};

use kinora_project::{CameraSettings, ClickEvent, Corner, EffectKind, InputEvents, MoveEvent, ProjectConfig, RectF, WheelEvent};

/// Simulation / sampling rate of all timelines.
pub const RATE: f64 = 240.0;

/// Decide when the camera bubble should step aside because the cursor is under it.
fn smart_framing(cursor: &CursorTimeline, zoom: &ZoomTimeline, duration: f64, cam: &CameraSettings, aspect: f64) -> Vec<f32> {
    let n = (duration * RATE).ceil() as usize + 2;
    let dt = 1.0 / RATE;
    let aspect = aspect.max(0.1);
    // bubble size as a fraction of output width / height
    let (bw, bh) = if aspect >= 1.0 { (cam.size as f64 / aspect, cam.size as f64) } else { (cam.size as f64, cam.size as f64 * aspect) };
    let margin = 0.04;
    let right = matches!(cam.corner, Corner::TopRight | Corner::BottomRight);
    let bottom = matches!(cam.corner, Corner::BottomLeft | Corner::BottomRight);
    let inside = |u: f64, v: f64, on_right: bool| -> bool {
        let in_x = if on_right { u > 1.0 - bw - margin * 2.0 } else { u < bw + margin * 2.0 };
        let in_y = if bottom { v > 1.0 - bh - margin * 2.0 } else { v < bh + margin * 2.0 };
        in_x && in_y
    };
    let p = SpringParams::new(140.0, 24.0, 1.0);
    let (mut x, mut vx) = (0.0f64, 0.0f64);
    let mut flipped = false;
    let mut last_switch = -10.0f64;
    let mut under_since: Option<f64> = None;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let t = i as f64 * dt;
        let c = cursor.sample(t);
        let (ox, oy, s) = zoom.sample(t).view();
        let (u, v) = ((c.x - ox) / s, (c.y - oy) / s);
        let visible = c.opacity > 0.2 && (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v);
        let on_right_now = right != flipped;
        if visible && inside(u, v, on_right_now) {
            let since = *under_since.get_or_insert(t);
            // move only if the other side is free and we did not just move
            if t - since > 0.15 && t - last_switch > 1.0 && !inside(u, v, !on_right_now) {
                flipped = !flipped;
                last_switch = t;
                under_since = None;
            }
        } else {
            under_since = None;
            // drift back home after a while when home is free
            if flipped && t - last_switch > 4.0 && !(visible && inside(u, v, right)) {
                flipped = false;
                last_switch = t;
            }
        }
        let target = if flipped { 1.0 } else { 0.0 };
        (x, vx) = spring_step(x, vx, target, p, dt);
        out.push(x as f32);
    }
    out
}

/// Converts recorded events (normalized to the full video frame) into content
/// coordinates (normalized to the crop rect).
pub fn to_content_space(events: &InputEvents, crop: RectF) -> (Vec<MoveEvent>, Vec<ClickEvent>) {
    let map = |x: f64, y: f64| ((x - crop.x) / crop.w, (y - crop.y) / crop.h);
    let moves = events
        .moves
        .iter()
        .map(|m| {
            let (x, y) = map(m.x, m.y);
            MoveEvent { t: m.t, x, y }
        })
        .collect();
    let clicks = events
        .clicks
        .iter()
        .map(|c| {
            let (x, y) = map(c.x, c.y);
            ClickEvent { x, y, ..*c }
        })
        .collect();
    (moves, clicks)
}

/// All motion for a project, rebuilt whenever the config changes.
pub struct Motion {
    pub cursor: CursorTimeline,
    pub zoom: ZoomTimeline,
    pub clicks: Vec<ClickEvent>,
    /// Wheel ticks in content coordinates (like `clicks`).
    pub wheels: Vec<WheelEvent>,
    pub max_zoom: f64,
    /// Smart framing: 0 = bubble in its corner, 1 = moved to the opposite side.
    cam_flip: Vec<f32>,
}

impl Motion {
    /// `aspect` = output width / height (used to estimate where the camera bubble sits).
    pub fn build(events: &InputEvents, crop: RectF, duration: f64, cfg: &ProjectConfig, aspect: f64, has_camera: bool) -> Motion {
        let (moves, clicks) = to_content_space(events, crop);
        let raw: Vec<(f64, f64)> =
            cfg.effects.iter().filter(|e| e.kind == EffectKind::RawCursor).map(|e| (e.start, e.end)).collect();
        let cursor =
            CursorTimeline::build_with_raw(&moves, &clicks, duration, cfg.cursor.smoothing, cfg.cursor.hide_when_idle, &raw);
        let zoom = ZoomTimeline::build(&cfg.zooms, &cursor, &clicks, duration, cfg.zoom.smoothing);
        let max_zoom = cfg.zooms.iter().map(|z| z.amount).fold(1.0f64, f64::max);
        let cam_flip = if has_camera && !cfg.camera.hidden && cfg.camera.smart_framing && cursor.has_data {
            smart_framing(&cursor, &zoom, duration, &cfg.camera, aspect)
        } else {
            vec![]
        };
        let wheels = events
            .wheels
            .iter()
            .map(|w| WheelEvent { x: (w.x - crop.x) / crop.w, y: (w.y - crop.y) / crop.h, ..*w })
            .collect();
        Motion { cursor, zoom, clicks, wheels, max_zoom, cam_flip }
    }

    /// Smart-framing offset at t (0 = home corner, 1 = mirrored horizontally).
    pub fn camera_flip(&self, t: f64) -> f64 {
        if self.cam_flip.is_empty() {
            return 0.0;
        }
        let f = (t.max(0.0) * RATE).min((self.cam_flip.len() - 1) as f64);
        let i = f.floor() as usize;
        let j = (i + 1).min(self.cam_flip.len() - 1);
        let u = f - i as f64;
        self.cam_flip[i] as f64 + (self.cam_flip[j] as f64 - self.cam_flip[i] as f64) * u
    }

    /// Camera scale factor at time t given the configured zoom-shrink.
    pub fn camera_scale(&self, t: f64, zoom_scale: f32) -> f64 {
        let a = self.zoom.sample(t).amount;
        let p = if self.max_zoom > 1.001 { ((a - 1.0) / (self.max_zoom - 1.0)).clamp(0.0, 1.0) } else { 0.0 };
        1.0 - (1.0 - zoom_scale as f64) * p
    }

    /// Click ripples active at t: (x, y, progress 0..1).
    pub fn ripples(&self, t: f64, duration: f64) -> Vec<(f64, f64, f64)> {
        self.clicks
            .iter()
            .filter(|c| c.down && t >= c.t && t < c.t + duration)
            .map(|c| (c.x, c.y, (t - c.t) / duration))
            .collect()
    }

    /// 0..1 "press" amount used to shrink the cursor briefly on click.
    pub fn press(&self, t: f64) -> f64 {
        let mut p: f64 = 0.0;
        for c in &self.clicks {
            if c.down {
                let d = t - c.t;
                if d > -0.06 && d < 0.22 {
                    let v = if d < 0.0 { 1.0 + d / 0.06 } else { 1.0 - d / 0.22 };
                    p = p.max(v.clamp(0.0, 1.0));
                }
            }
        }
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_project::{MouseButton, Smoothing};

    #[test]
    fn camera_steps_aside_when_cursor_is_under_it() {
        // cursor parks in the bottom-right corner (where the bubble lives) from t=2
        let moves = vec![MoveEvent { t: 0.0, x: 0.3, y: 0.3 }, MoveEvent { t: 2.0, x: 0.95, y: 0.95 }];
        let clicks: Vec<ClickEvent> = vec![ClickEvent { t: 9.0, x: 0.95, y: 0.95, button: MouseButton::Left, down: true }];
        let cursor = CursorTimeline::build(&moves, &clicks, 10.0, Smoothing::Medium, false);
        let zoom = ZoomTimeline::build(&[], &cursor, &clicks, 10.0, Smoothing::Medium);
        let cam = CameraSettings::default();
        let flip = smart_framing(&cursor, &zoom, 10.0, &cam, 16.0 / 9.0);
        let at = |t: f64| flip[(t * RATE) as usize];
        assert!(at(1.0) < 0.01, "home while cursor is away");
        assert!(at(4.0) > 0.95, "moved aside: {}", at(4.0));
    }
}
