//! Page geometry and the continuous-scroll layout.
//!
//! Three coordinate spaces:
//!
//! | Space | Unit | Origin | Used for |
//! |---|---|---|---|
//! | PDF user space | points (1/72 in) | bottom-left of the *unrotated* page | text extraction, exported PDF annotations |
//! | normalized page | 0..1 of the *displayed* page | top-left, after `/CropBox` and `/Rotate` | everything stored (glyphs, annotations, clips) |
//! | document pixels | logical px at the current zoom | top-left of the first page | the reader's scroll view |
//!
//! Normalized coordinates make annotations independent of zoom, device scale and renderer.

use serde::{Deserialize, Serialize};

/// Device-independent pixels per PDF point at 100 % zoom (96 / 72).
pub const PX_PER_PT: f32 = 96.0 / 72.0;

/// A rectangle in normalized page coordinates (`x0 <= x1`, `y0 <= y1`, top-left origin).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl NRect {
    pub fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> NRect {
        NRect { x0: x0.min(x1), y0: y0.min(y1), x1: x0.max(x1), y1: y0.max(y1) }
    }
    pub fn w(&self) -> f32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> f32 {
        self.y1 - self.y0
    }
    pub fn cx(&self) -> f32 {
        (self.x0 + self.x1) * 0.5
    }
    pub fn cy(&self) -> f32 {
        (self.y0 + self.y1) * 0.5
    }
    pub fn union(&self, o: &NRect) -> NRect {
        NRect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
    /// Distance from a point to the rectangle (0 inside).
    pub fn dist(&self, x: f32, y: f32) -> f32 {
        let dx = (self.x0 - x).max(0.0).max(x - self.x1);
        let dy = (self.y0 - y).max(0.0).max(y - self.y1);
        (dx * dx + dy * dy).sqrt()
    }
    /// Clamp to the page (0..1).
    pub fn clamp(&self) -> NRect {
        let c = |v: f32| v.clamp(0.0, 1.0);
        NRect { x0: c(self.x0), y0: c(self.y0), x1: c(self.x1), y1: c(self.y1) }
    }
    pub fn is_empty(&self) -> bool {
        self.w() <= 0.0 || self.h() <= 0.0
    }
}

/// Visible box and rotation of one page, from the PDF (user space).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PageGeom {
    /// `[llx, lly, urx, ury]` of the crop box (clamped to the media box).
    pub crop: [f64; 4],
    /// `/Rotate`, normalized to 0, 90, 180 or 270 (clockwise).
    pub rotate: u16,
}

impl Default for PageGeom {
    fn default() -> Self {
        PageGeom { crop: [0.0, 0.0, 612.0, 792.0], rotate: 0 }
    }
}

impl PageGeom {
    pub fn new(crop: [f64; 4], rotate: i64) -> PageGeom {
        let r = rotate.rem_euclid(360) as u16;
        let r = (r / 90) * 90;
        let c = [crop[0].min(crop[2]), crop[1].min(crop[3]), crop[0].max(crop[2]), crop[1].max(crop[3])];
        PageGeom { crop: c, rotate: r }
    }

    fn uw(&self) -> f64 {
        (self.crop[2] - self.crop[0]).max(1e-6)
    }
    fn uh(&self) -> f64 {
        (self.crop[3] - self.crop[1]).max(1e-6)
    }

    /// Size of the displayed page in points (width and height swap at 90° / 270°).
    pub fn view_size(&self) -> (f64, f64) {
        if self.rotate % 180 == 90 {
            (self.uh(), self.uw())
        } else {
            (self.uw(), self.uh())
        }
    }

    /// User space (points) → normalized displayed page.
    pub fn user_to_norm(&self, x: f64, y: f64) -> (f64, f64) {
        // Unrotated, top-left origin.
        let u = (x - self.crop[0]) / self.uw();
        let v = (self.crop[3] - y) / self.uh();
        match self.rotate {
            90 => (1.0 - v, u),
            180 => (1.0 - u, 1.0 - v),
            270 => (v, 1.0 - u),
            _ => (u, v),
        }
    }

    /// Normalized displayed page → user space (points). Inverse of [`PageGeom::user_to_norm`].
    pub fn norm_to_user(&self, nx: f64, ny: f64) -> (f64, f64) {
        let (u, v) = match self.rotate {
            90 => (ny, 1.0 - nx),
            180 => (1.0 - nx, 1.0 - ny),
            270 => (1.0 - ny, nx),
            _ => (nx, ny),
        };
        (self.crop[0] + u * self.uw(), self.crop[3] - v * self.uh())
    }

    /// A normalized rectangle in user space: `[llx, lly, urx, ury]`.
    pub fn nrect_to_user(&self, r: &NRect) -> [f64; 4] {
        let (ax, ay) = self.norm_to_user(r.x0 as f64, r.y0 as f64);
        let (bx, by) = self.norm_to_user(r.x1 as f64, r.y1 as f64);
        [ax.min(bx), ay.min(by), ax.max(bx), ay.max(by)]
    }

    /// Quad points of a normalized rectangle (PDF order: upper-left, upper-right, lower-left,
    /// lower-right *as seen on the displayed page*), in user space.
    pub fn nrect_to_quad(&self, r: &NRect) -> [f64; 8] {
        let ul = self.norm_to_user(r.x0 as f64, r.y0 as f64);
        let ur = self.norm_to_user(r.x1 as f64, r.y0 as f64);
        let ll = self.norm_to_user(r.x0 as f64, r.y1 as f64);
        let lr = self.norm_to_user(r.x1 as f64, r.y1 as f64);
        [ul.0, ul.1, ur.0, ur.1, ll.0, ll.1, lr.0, lr.1]
    }
}

/// Where each page sits in the continuous (vertical) scroll view.
#[derive(Clone, Debug, Default)]
pub struct Layout {
    /// `(x, y, w, h)` of each page in document pixels.
    pub pages: Vec<(f32, f32, f32, f32)>,
    /// Total document size in pixels.
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

/// Gap between pages and around the document, in logical pixels.
pub const GAP: f32 = 14.0;

impl Layout {
    /// `sizes`: displayed page sizes in points; `zoom`: 1.0 = 100 %; `viewport_w`: visible width
    /// (pages are centered when narrower).
    pub fn new(sizes: &[(f32, f32)], zoom: f32, viewport_w: f32) -> Layout {
        let scale = zoom * PX_PER_PT;
        let maxw = sizes.iter().map(|s| s.0).fold(0.0f32, f32::max) * scale;
        let width = (maxw + 2.0 * GAP).max(viewport_w);
        let mut y = GAP;
        let mut pages = Vec::with_capacity(sizes.len());
        for &(w, h) in sizes {
            let (pw, ph) = (w * scale, h * scale);
            let x = ((width - pw) * 0.5).max(GAP);
            pages.push((x, y, pw, ph));
            y += ph + GAP;
        }
        Layout { pages, width, height: y, scale }
    }

    /// Index of the page under (or nearest above) the document y coordinate.
    pub fn page_at_y(&self, y: f32) -> usize {
        if self.pages.is_empty() {
            return 0;
        }
        // Binary search on page tops.
        let i = self.pages.partition_point(|p| p.1 <= y);
        i.saturating_sub(1).min(self.pages.len() - 1)
    }

    /// Pages intersecting `[top, bottom]` (document pixels).
    pub fn visible(&self, top: f32, bottom: f32) -> std::ops::Range<usize> {
        if self.pages.is_empty() {
            return 0..0;
        }
        let a = self.page_at_y(top);
        let mut b = a;
        while b < self.pages.len() && self.pages[b].1 <= bottom {
            b += 1;
        }
        a..b.max(a + 1).min(self.pages.len())
    }

    /// Page and normalized position under a document point; `None` between pages.
    pub fn hit(&self, x: f32, y: f32) -> Option<(usize, f32, f32)> {
        let i = self.page_at_y(y);
        let (px, py, pw, ph) = *self.pages.get(i)?;
        if x < px || x > px + pw || y < py || y > py + ph {
            return None;
        }
        Some((i, (x - px) / pw, (y - py) / ph))
    }

    /// Like [`Layout::hit`] but clamps to the nearest page (drag selections leaving a page).
    pub fn hit_clamped(&self, x: f32, y: f32) -> Option<(usize, f32, f32)> {
        if self.pages.is_empty() {
            return None;
        }
        let mut i = self.page_at_y(y);
        // In the gap below page i: pick the closer page.
        let (_, py, _, ph) = self.pages[i];
        if y > py + ph && i + 1 < self.pages.len() && (self.pages[i + 1].1 - y) < (y - (py + ph)) {
            i += 1;
        }
        let (px, py, pw, ph) = self.pages[i];
        Some((i, ((x - px) / pw).clamp(0.0, 1.0), ((y - py) / ph).clamp(0.0, 1.0)))
    }

    /// Document position of a normalized page point.
    pub fn to_doc(&self, page: usize, nx: f32, ny: f32) -> Option<(f32, f32)> {
        let (px, py, pw, ph) = *self.pages.get(page)?;
        Some((px + nx * pw, py + ny * ph))
    }
}

/// Zoom that fits the widest page into `viewport_w`.
pub fn fit_width_zoom(sizes: &[(f32, f32)], viewport_w: f32) -> f32 {
    let maxw = sizes.iter().map(|s| s.0).fold(1.0f32, f32::max);
    ((viewport_w - 2.0 * GAP - 16.0) / (maxw * PX_PER_PT)).clamp(MIN_ZOOM, MAX_ZOOM)
}

/// Zoom that fits a whole page (`size`, points) into the viewport.
pub fn fit_page_zoom(size: (f32, f32), viewport_w: f32, viewport_h: f32) -> f32 {
    let zw = (viewport_w - 2.0 * GAP) / (size.0.max(1.0) * PX_PER_PT);
    let zh = (viewport_h - 2.0 * GAP) / (size.1.max(1.0) * PX_PER_PT);
    zw.min(zh).clamp(MIN_ZOOM, MAX_ZOOM)
}

pub const MIN_ZOOM: f32 = 0.25;
pub const MAX_ZOOM: f32 = 6.0;

/// Zoom steps for Ctrl +/-.
pub const ZOOM_STEPS: [f32; 15] = [0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 3.0, 4.0, 6.0];

pub fn zoom_in(z: f32) -> f32 {
    ZOOM_STEPS.iter().copied().find(|&s| s > z + 0.001).unwrap_or(MAX_ZOOM)
}

pub fn zoom_out(z: f32) -> f32 {
    ZOOM_STEPS.iter().rev().copied().find(|&s| s < z - 0.001).unwrap_or(MIN_ZOOM)
}

/// Render width in device pixels for a page drawn `w_px` logical pixels wide, quantized to 32 px
/// so tiny zoom changes reuse the cache.
pub fn render_width(w_px: f32, device_scale: f32) -> u32 {
    let w = (w_px * device_scale).round().max(16.0) as u32;
    w.div_ceil(32) * 32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: (f64, f64), b: (f64, f64)) -> bool {
        (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9
    }

    #[test]
    fn user_norm_round_trip_all_rotations() {
        for rot in [0, 90, 180, 270, -90, 450] {
            let g = PageGeom::new([10.0, 20.0, 610.0, 820.0], rot);
            for &(x, y) in &[(10.0, 20.0), (610.0, 820.0), (100.0, 700.0), (310.0, 420.0)] {
                let n = g.user_to_norm(x, y);
                assert!(close(g.norm_to_user(n.0, n.1), (x, y)), "rot {rot} point {x},{y}");
            }
        }
    }

    #[test]
    fn rotation_corners() {
        // Unrotated top-left (llx, ury) is the displayed top-left at 0°, top-right at 90°,
        // bottom-right at 180°, bottom-left at 270°.
        let tl = (0.0, 100.0);
        assert!(close(PageGeom::new([0.0, 0.0, 50.0, 100.0], 0).user_to_norm(tl.0, tl.1), (0.0, 0.0)));
        assert!(close(PageGeom::new([0.0, 0.0, 50.0, 100.0], 90).user_to_norm(tl.0, tl.1), (1.0, 0.0)));
        assert!(close(PageGeom::new([0.0, 0.0, 50.0, 100.0], 180).user_to_norm(tl.0, tl.1), (1.0, 1.0)));
        assert!(close(PageGeom::new([0.0, 0.0, 50.0, 100.0], 270).user_to_norm(tl.0, tl.1), (0.0, 1.0)));
        assert_eq!(PageGeom::new([0.0, 0.0, 50.0, 100.0], 90).view_size(), (100.0, 50.0));
    }

    #[test]
    fn nrect_to_user_and_quads() {
        let g = PageGeom::new([0.0, 0.0, 200.0, 100.0], 0);
        let r = NRect::new(0.25, 0.5, 0.75, 1.0);
        assert_eq!(g.nrect_to_user(&r), [50.0, 0.0, 150.0, 50.0]);
        let q = g.nrect_to_quad(&r);
        // upper-left, upper-right, lower-left, lower-right
        assert_eq!(q, [50.0, 50.0, 150.0, 50.0, 50.0, 0.0, 150.0, 0.0]);
    }

    #[test]
    fn layout_hit_and_visible() {
        let sizes = [(612.0, 792.0), (612.0, 792.0), (792.0, 612.0)];
        let l = Layout::new(&sizes, 1.0, 800.0);
        assert_eq!(l.pages.len(), 3);
        let (x, y, w, h) = l.pages[1];
        // Center of page 2 maps to (1, 0.5, 0.5).
        let hit = l.hit(x + w / 2.0, y + h / 2.0).unwrap();
        assert_eq!(hit.0, 1);
        assert!((hit.1 - 0.5).abs() < 1e-4 && (hit.2 - 0.5).abs() < 1e-4);
        // Round trip doc <-> page.
        let (dx, dy) = l.to_doc(2, 0.1, 0.9).unwrap();
        let h2 = l.hit(dx, dy).unwrap();
        assert_eq!(h2.0, 2);
        assert!((h2.1 - 0.1).abs() < 1e-4 && (h2.2 - 0.9).abs() < 1e-4);
        // In the gap: no hit, but clamped hit picks a page.
        assert!(l.hit(x + 5.0, y - GAP / 2.0).is_none());
        assert!(l.hit_clamped(x + 5.0, y - GAP / 2.0).is_some());
        // Visible range.
        assert_eq!(l.visible(0.0, 10.0), 0..1);
        assert_eq!(l.visible(y - 1.0, y + 1.0), 0..2);
        assert_eq!(l.visible(0.0, l.height), 0..3);
        // Zoom doubles every size.
        let l2 = Layout::new(&sizes, 2.0, 800.0);
        assert!((l2.pages[0].2 - 2.0 * l.pages[0].2).abs() < 1e-3);
    }

    #[test]
    fn zoom_steps_and_render_width() {
        assert_eq!(zoom_in(1.0), 1.1);
        assert_eq!(zoom_out(1.0), 0.9);
        assert_eq!(zoom_in(6.0), MAX_ZOOM);
        assert_eq!(render_width(100.0, 1.5) % 32, 0);
        assert!(render_width(100.0, 1.5) >= 150);
    }
}
