//! Rectangle normalisation (pure): screen pixels ⇄ fractions of a monitor's work area, and
//! keeping a restored window on screen.

use crate::model::{IRect, NRect};

/// Smallest window we create when a saved size is degenerate (px).
pub const MIN_SIZE: i32 = 160;

/// `r` (screen px) as fractions of `work`.
pub fn normalize(r: &IRect, work: &IRect) -> NRect {
    let ww = work.w().max(1) as f64;
    let wh = work.h().max(1) as f64;
    NRect { x: (r.l - work.l) as f64 / ww, y: (r.t - work.t) as f64 / wh, w: r.w() as f64 / ww, h: r.h() as f64 / wh }
}

/// Fractions of `work` back to screen px (rounded to the nearest pixel).
pub fn denormalize(n: &NRect, work: &IRect) -> IRect {
    let ww = work.w() as f64;
    let wh = work.h() as f64;
    let l = work.l + (n.x * ww).round() as i32;
    let t = work.t + (n.y * wh).round() as i32;
    let r = work.l + ((n.x + n.w) * ww).round() as i32;
    let b = work.t + ((n.y + n.h) * wh).round() as i32;
    IRect { l, t, r, b }
}

/// Make `r` fit inside `work`: size clamped to the work area (and at least [`MIN_SIZE`] when
/// the work area allows), then moved so it lies fully inside. A rectangle that already fits is
/// returned unchanged.
pub fn fit(r: &IRect, work: &IRect) -> IRect {
    if work.is_empty() {
        return *r;
    }
    let min_w = MIN_SIZE.min(work.w());
    let min_h = MIN_SIZE.min(work.h());
    let w = r.w().clamp(min_w, work.w());
    let h = r.h().clamp(min_h, work.h());
    let l = r.l.clamp(work.l, work.r - w);
    let t = r.t.clamp(work.t, work.b - h);
    IRect { l, t, r: l + w, b: t + h }
}

/// Where a normalised rect lands on `work`, kept on screen.
pub fn place(n: &NRect, work: &IRect) -> IRect {
    fit(&denormalize(n, work), work)
}

/// Visible frame → window rect by adding invisible-border margins `(left, top, right, bottom)`.
pub fn add_margins(visible: &IRect, m: (i32, i32, i32, i32)) -> IRect {
    IRect { l: visible.l - m.0, t: visible.t - m.1, r: visible.r + m.2, b: visible.b + m.3 }
}

/// Window rect → visible frame by removing margins.
pub fn sub_margins(window: &IRect, m: (i32, i32, i32, i32)) -> IRect {
    IRect { l: window.l + m.0, t: window.t + m.1, r: window.r - m.2, b: window.b - m.3 }
}

/// Position presets offered when adding an item by hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    /// Whole work area.
    Full,
    /// Left half.
    Left,
    /// Right half.
    Right,
    /// Centred, 70 % of the work area.
    Center,
}

impl Preset {
    /// Every preset, for pickers.
    pub const ALL: [Preset; 4] = [Preset::Full, Preset::Left, Preset::Right, Preset::Center];
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Preset::Full => "Full screen",
            Preset::Left => "Left half",
            Preset::Right => "Right half",
            Preset::Center => "Centre",
        }
    }
    /// Normalised rectangle.
    pub fn rect(self) -> NRect {
        match self {
            Preset::Full => NRect::new(0.0, 0.0, 1.0, 1.0),
            Preset::Left => NRect::new(0.0, 0.0, 0.5, 1.0),
            Preset::Right => NRect::new(0.5, 0.0, 0.5, 1.0),
            Preset::Center => NRect::new(0.15, 0.15, 0.7, 0.7),
        }
    }
    /// The preset `n` equals (within half a percent), if any.
    pub fn of(n: &NRect) -> Option<Preset> {
        let close = |a: f64, b: f64| (a - b).abs() < 0.005;
        Preset::ALL.into_iter().find(|p| {
            let r = p.rect();
            close(r.x, n.x) && close(r.y, n.y) && close(r.w, n.w) && close(r.h, n.h)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_round_trip_is_exact_on_the_same_monitor() {
        let works = [
            IRect::new(0, 0, 2560, 1392),
            IRect::new(2560, -200, 4480, 880),
            IRect::new(-1920, 0, 0, 1040),
            IRect::new(0, 48, 3840, 2160),
        ];
        let rects = [
            IRect::new(0, 0, 1280, 1392),
            IRect::new(17, 33, 913, 701),
            IRect::new(2600, -150, 4000, 800),
            IRect::new(-1900, 10, -20, 1030),
            IRect::new(-5, 40, 3845, 2160),
        ];
        for w in &works {
            for r in &rects {
                let n = normalize(r, w);
                assert_eq!(denormalize(&n, w), *r, "work {w:?} rect {r:?}");
            }
        }
    }

    #[test]
    fn normalize_scales_to_another_resolution() {
        let a = IRect::new(0, 0, 1920, 1040);
        let b = IRect::new(1920, 0, 1920 + 3840, 2080);
        let half = IRect::new(960, 0, 1920, 1040);
        let n = normalize(&half, &a);
        assert_eq!(n, NRect::new(0.5, 0.0, 0.5, 1.0));
        assert_eq!(denormalize(&n, &b), IRect::new(1920 + 1920, 0, 1920 + 3840, 2080));
        assert_eq!(Preset::of(&n), Some(Preset::Right));
    }

    #[test]
    fn fit_keeps_windows_on_screen() {
        let w = IRect::new(0, 0, 1920, 1040);
        let inside = IRect::new(100, 100, 900, 700);
        assert_eq!(fit(&inside, &w), inside);
        // Too far right / down: moved back, size kept.
        assert_eq!(fit(&IRect::new(1800, 900, 2600, 1500), &w), IRect::new(1120, 440, 1920, 1040));
        // Bigger than the work area: shrunk.
        assert_eq!(fit(&IRect::new(-50, -50, 3000, 2000), &w), w);
        // Degenerate: grown to the minimum size.
        let f = fit(&IRect::new(10, 10, 12, 12), &w);
        assert_eq!((f.w(), f.h()), (MIN_SIZE, MIN_SIZE));
        // Saved on a big monitor, restored on a small one through normalisation.
        let n = NRect::new(0.8, 0.8, 0.5, 0.5);
        let p = place(&n, &w);
        assert!(p.l >= w.l && p.r <= w.r && p.t >= w.t && p.b <= w.b);
    }

    #[test]
    fn margins_round_trip() {
        let v = IRect::new(100, 50, 900, 650);
        let m = (7, 0, 7, 7);
        assert_eq!(sub_margins(&add_margins(&v, m), m), v);
    }
}
