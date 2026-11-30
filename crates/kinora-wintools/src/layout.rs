//! Snap layouts and the rectangle math behind them (pure, unit-tested). Port of the FluidWinPlus
//! `snap::toFrac` / picker logic.

/// A screen rectangle in physical pixels (`right` / `bottom` exclusive).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    /// Left.
    pub left: i32,
    /// Top.
    pub top: i32,
    /// Right.
    pub right: i32,
    /// Bottom.
    pub bottom: i32,
}

impl Rect {
    /// New rectangle.
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }
    /// Width.
    pub fn w(&self) -> i32 {
        self.right - self.left
    }
    /// Height.
    pub fn h(&self) -> i32 {
        self.bottom - self.top
    }
    /// Empty?
    pub fn is_empty(&self) -> bool {
        self.w() <= 0 || self.h() <= 0
    }
}

/// A zone as fractions of the work area (0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frac {
    /// Left.
    pub l: f32,
    /// Top.
    pub t: f32,
    /// Right.
    pub r: f32,
    /// Bottom.
    pub b: f32,
}

const fn f(l: f32, t: f32, r: f32, b: f32) -> Frac {
    Frac { l, t, r, b }
}

impl Frac {
    /// Covers the whole work area (= maximize).
    pub fn is_full(&self) -> bool {
        self.l <= 0.001 && self.t <= 0.001 && self.r >= 0.999 && self.b >= 0.999
    }
}

/// A layout: its English name and zones.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// English name (translate when shown).
    pub name: &'static str,
    /// Zones.
    pub zones: &'static [Frac],
}

/// The layouts of the picker, in order.
pub const LAYOUTS: &[Layout] = &[
    Layout { name: "Halves", zones: &[f(0.0, 0.0, 0.5, 1.0), f(0.5, 0.0, 1.0, 1.0)] },
    Layout { name: "Thirds", zones: &[f(0.0, 0.0, 1.0 / 3.0, 1.0), f(1.0 / 3.0, 0.0, 2.0 / 3.0, 1.0), f(2.0 / 3.0, 0.0, 1.0, 1.0)] },
    Layout { name: "Two thirds + one third", zones: &[f(0.0, 0.0, 2.0 / 3.0, 1.0), f(2.0 / 3.0, 0.0, 1.0, 1.0)] },
    Layout { name: "One third + two thirds", zones: &[f(0.0, 0.0, 1.0 / 3.0, 1.0), f(1.0 / 3.0, 0.0, 1.0, 1.0)] },
    Layout { name: "Quarters", zones: &[f(0.0, 0.0, 0.5, 0.5), f(0.5, 0.0, 1.0, 0.5), f(0.0, 0.5, 0.5, 1.0), f(0.5, 0.5, 1.0, 1.0)] },
    Layout { name: "Centered 60%", zones: &[f(0.2, 0.1, 0.8, 0.9)] },
];

/// The visible frame for a zone of a work area, with `gap` px between snapped windows and
/// around the edges (inner edges get half a gap each side).
pub fn zone_rect(work: Rect, z: Frac, gap: i32) -> Rect {
    let (w, h) = (work.w() as f64, work.h() as f64);
    let edge = |v: f32| v <= 0.001 || v >= 0.999;
    let lo = |v: f32| if edge(v) { gap } else { gap - gap / 2 };
    let hi = |v: f32| if edge(v) { gap } else { gap / 2 };
    Rect {
        left: work.left + (z.l as f64 * w).round() as i32 + lo(z.l),
        top: work.top + (z.t as f64 * h).round() as i32 + lo(z.t),
        right: work.left + (z.r as f64 * w).round() as i32 - hi(z.r),
        bottom: work.top + (z.b as f64 * h).round() as i32 - hi(z.b),
    }
}

/// Invisible resize borders of a window: (left, top, right, bottom) = window rect minus the
/// visible (DWM extended frame) rect, each clamped to 0..40 px.
pub fn margins(window: Rect, visible: Rect) -> [i32; 4] {
    let c = |v: i32| v.clamp(0, 40);
    [c(visible.left - window.left), c(visible.top - window.top), c(window.right - visible.right), c(window.bottom - visible.bottom)]
}

/// The window rectangle that makes the *visible* frame land on `visible`.
pub fn visible_to_window(visible: Rect, m: [i32; 4]) -> Rect {
    Rect { left: visible.left - m[0], top: visible.top - m[1], right: visible.right + m[2], bottom: visible.bottom + m[3] }
}

/// The same place on another monitor: position and size keep their share of the work area
/// (clamped inside the target work area).
pub fn map_to_monitor(r: Rect, from: Rect, to: Rect) -> Rect {
    if from.is_empty() || to.is_empty() {
        return r;
    }
    let sx = to.w() as f64 / from.w() as f64;
    let sy = to.h() as f64 / from.h() as f64;
    let w = ((r.w() as f64 * sx).round() as i32).clamp(1, to.w());
    let h = ((r.h() as f64 * sy).round() as i32).clamp(1, to.h());
    let mut x = to.left + ((r.left - from.left) as f64 * sx).round() as i32;
    let mut y = to.top + ((r.top - from.top) as f64 * sy).round() as i32;
    x = x.clamp(to.left, to.right - w);
    y = y.clamp(to.top, to.bottom - h);
    Rect { left: x, top: y, right: x + w, bottom: y + h }
}

/// Index of the next monitor after `current` in left-to-right (then top-to-bottom) order.
pub fn next_monitor(monitors: &[Rect], current: usize) -> Option<usize> {
    if monitors.len() < 2 || current >= monitors.len() {
        return None;
    }
    let mut order: Vec<usize> = (0..monitors.len()).collect();
    order.sort_by_key(|&i| (monitors[i].left, monitors[i].top));
    let pos = order.iter().position(|&i| i == current)?;
    Some(order[(pos + 1) % order.len()])
}

// ---- the picker --------------------------------------------------------------------------------

/// Picker metrics (DIPs).
pub mod picker {
    /// Columns of layout cells.
    pub const COLS: usize = 3;
    /// Cell width.
    pub const CELL_W: f32 = 104.0;
    /// Cell height.
    pub const CELL_H: f32 = 64.0;
    /// Gap between cells.
    pub const GAP: f32 = 10.0;
    /// Padding inside the panel.
    pub const PAD: f32 = 14.0;
    /// Title row.
    pub const TITLE: f32 = 26.0;
    /// Inset of the zones inside a cell.
    pub const INSET: f32 = 5.0;

    /// Rows for `n` layouts.
    pub fn rows(n: usize) -> usize {
        n.div_ceil(COLS)
    }
    /// Panel size (DIPs) for `n` layouts.
    pub fn panel_size(n: usize) -> (f32, f32) {
        let r = rows(n) as f32;
        (PAD * 2.0 + COLS as f32 * CELL_W + (COLS as f32 - 1.0) * GAP, PAD * 2.0 + TITLE + r * CELL_H + (r - 1.0) * GAP)
    }
}

/// Where the picker goes: centred on the target window's visible frame horizontally, just
/// under its top edge, clamped to the work area. All in physical px; `w`, `h` = picker size.
pub fn picker_origin(frame: Rect, work: Rect, w: i32, h: i32, scale: f32) -> (i32, i32) {
    let x = (frame.left + frame.right) / 2 - w / 2;
    let y = frame.top.max(work.top) + (8.0 * scale).round() as i32;
    (x.clamp(work.left, (work.right - w).max(work.left)), y.clamp(work.top, (work.bottom - h).max(work.top)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORK: Rect = Rect::new(0, 0, 1920, 1040);

    #[test]
    fn halves_and_quarters() {
        let l = LAYOUTS[0];
        assert_eq!(zone_rect(WORK, l.zones[0], 0), Rect::new(0, 0, 960, 1040));
        assert_eq!(zone_rect(WORK, l.zones[1], 0), Rect::new(960, 0, 1920, 1040));
        let q = LAYOUTS[4];
        assert_eq!(zone_rect(WORK, q.zones[3], 0), Rect::new(960, 520, 1920, 1040));
        // with a gap: outer edges full gap, inner edges half each
        assert_eq!(zone_rect(WORK, l.zones[0], 8), Rect::new(8, 8, 956, 1032));
        assert_eq!(zone_rect(WORK, l.zones[1], 8), Rect::new(964, 8, 1912, 1032));
    }

    #[test]
    fn thirds_tile_without_overlap() {
        let t = LAYOUTS[1];
        let r: Vec<Rect> = t.zones.iter().map(|z| zone_rect(WORK, *z, 0)).collect();
        assert_eq!(r[0].left, 0);
        assert_eq!(r[0].right, r[1].left);
        assert_eq!(r[1].right, r[2].left);
        assert_eq!(r[2].right, 1920);
        assert_eq!(r.iter().map(|x| x.w()).sum::<i32>(), 1920);
        let two = LAYOUTS[2];
        assert_eq!(zone_rect(WORK, two.zones[0], 0).right, 1280);
    }

    #[test]
    fn centered_and_offset_work_area() {
        let c = LAYOUTS[5].zones[0];
        assert_eq!(zone_rect(WORK, c, 0), Rect::new(384, 104, 1536, 936));
        assert!(!c.is_full() && Frac { l: 0.0, t: 0.0, r: 1.0, b: 1.0 }.is_full());
        // second monitor on the left with a top taskbar
        let w2 = Rect::new(-2560, 48, 0, 1440);
        assert_eq!(zone_rect(w2, LAYOUTS[0].zones[1], 0), Rect::new(-1280, 48, 0, 1440));
    }

    #[test]
    fn invisible_borders() {
        let window = Rect::new(100, 100, 916, 708);
        let visible = Rect::new(107, 100, 909, 701);
        let m = margins(window, visible);
        assert_eq!(m, [7, 0, 7, 7]);
        assert_eq!(visible_to_window(visible, m), window);
        assert_eq!(margins(Rect::new(0, 0, 10, 10), Rect::new(-5, 0, 100, 10)), [0, 0, 0, 0]);
    }

    #[test]
    fn other_monitor() {
        let a = Rect::new(0, 0, 1920, 1040);
        let b = Rect::new(1920, 0, 4480, 1400);
        let r = map_to_monitor(Rect::new(0, 0, 960, 1040), a, b);
        assert_eq!(r, Rect::new(1920, 0, 3200, 1400));
        let big = map_to_monitor(Rect::new(-50, -50, 3000, 3000), a, b);
        assert!(big.left >= b.left && big.right <= b.right && big.top >= b.top && big.bottom <= b.bottom);
        let mons = [b, a, Rect::new(-1920, 0, 0, 1080)];
        assert_eq!(next_monitor(&mons, 2), Some(1));
        assert_eq!(next_monitor(&mons, 1), Some(0));
        assert_eq!(next_monitor(&mons, 0), Some(2));
        assert_eq!(next_monitor(&[a], 0), None);
    }

    #[test]
    fn picker_placement() {
        let (w, h) = picker::panel_size(LAYOUTS.len());
        assert_eq!(picker::rows(LAYOUTS.len()), 2);
        assert!(w > 300.0 && h > 150.0);
        // window near the right edge: clamped inside the work area
        let (x, y) = picker_origin(Rect::new(1700, 200, 2100, 600), WORK, 400, 200, 1.0);
        assert_eq!((x, y), (1520, 208));
        // window above the work area top
        let (_, y) = picker_origin(Rect::new(0, -30, 800, 600), Rect::new(0, 40, 1920, 1080), 400, 200, 1.5);
        assert_eq!(y, 52);
    }
}
