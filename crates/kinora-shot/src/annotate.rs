//! Screenshot image + annotation model, with its own rasterizer (pure Rust, any thread).
//!
//! A [`Doc`] is the captured image plus an ordered list of [`Shape`]s and an optional crop.
//! Every edit replaces the current [`State`] and pushes the old one on the undo stack, so undo /
//! redo are exact and cheap (text stamps are shared `Arc`s). [`Doc::render`] composites the
//! shapes onto a copy of the image in order (a blur drawn after an arrow blurs the arrow too)
//! and then applies the crop. Shape coordinates are **image pixels of the uncropped base**.
//!
//! Pixels are BGRA with straight alpha (the layout GPUI's `RenderImage` and GDI use).

use std::sync::Arc;

/// A point in image pixels.
pub type P = (f32, f32);

/// BGRA image, straight alpha, rows top-down, tightly packed.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    /// Width in pixels.
    pub w: u32,
    /// Height in pixels.
    pub h: u32,
    /// `w * h * 4` bytes: B G R A.
    pub px: Vec<u8>,
}

impl std::fmt::Debug for Image {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Image({}x{})", self.w, self.h)
    }
}

impl Image {
    /// Transparent image.
    pub fn new(w: u32, h: u32) -> Image {
        Image { w, h, px: vec![0; (w as usize) * (h as usize) * 4] }
    }

    /// Image filled with one BGRA value.
    pub fn filled(w: u32, h: u32, bgra: [u8; 4]) -> Image {
        let mut px = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..(w as usize) * (h as usize) {
            px.extend_from_slice(&bgra);
        }
        Image { w, h, px }
    }

    /// Wrap BGRA bytes (None if the length does not match).
    pub fn from_bgra(w: u32, h: u32, px: Vec<u8>) -> Option<Image> {
        (px.len() == (w as usize) * (h as usize) * 4).then_some(Image { w, h, px })
    }

    /// From RGBA bytes.
    pub fn from_rgba(w: u32, h: u32, mut rgba: Vec<u8>) -> Option<Image> {
        if rgba.len() != (w as usize) * (h as usize) * 4 {
            return None;
        }
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        Some(Image { w, h, px: rgba })
    }

    /// RGBA copy (for encoders).
    pub fn to_rgba(&self) -> Vec<u8> {
        let mut v = self.px.clone();
        for p in v.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        v
    }

    /// Empty (0×0)?
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }

    fn idx(&self, x: u32, y: u32) -> usize {
        ((y as usize) * (self.w as usize) + x as usize) * 4
    }

    /// BGRA at (x, y) (clamped to the image; transparent for an empty image).
    pub fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        if self.is_empty() {
            return [0; 4];
        }
        let x = x.clamp(0, self.w as i32 - 1) as u32;
        let y = y.clamp(0, self.h as i32 - 1) as u32;
        let i = self.idx(x, y);
        [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
    }

    /// `0xRRGGBB` at (x, y).
    pub fn rgb_at(&self, x: i32, y: i32) -> u32 {
        let p = self.pixel(x, y);
        (p[2] as u32) << 16 | (p[1] as u32) << 8 | p[0] as u32
    }

    /// Set one pixel (ignored outside).
    pub fn put(&mut self, x: i32, y: i32, bgra: [u8; 4]) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = self.idx(x as u32, y as u32);
        self.px[i..i + 4].copy_from_slice(&bgra);
    }

    /// Copy of a region (clamped to the image; empty when outside).
    pub fn crop(&self, r: Rect) -> Image {
        let Some(r) = r.clamp(self.w, self.h) else { return Image::new(0, 0) };
        let mut out = Vec::with_capacity((r.w as usize) * (r.h as usize) * 4);
        for y in r.y..r.y + r.h as i32 {
            let a = self.idx(r.x as u32, y as u32);
            out.extend_from_slice(&self.px[a..a + r.w as usize * 4]);
        }
        Image { w: r.w, h: r.h, px: out }
    }

    /// Bilinear resize (used before OCR and for previews).
    pub fn resize(&self, w: u32, h: u32) -> Image {
        if w == 0 || h == 0 || self.is_empty() {
            return Image::new(w, h);
        }
        if w == self.w && h == self.h {
            return self.clone();
        }
        let mut out = Image::new(w, h);
        let sx = self.w as f32 / w as f32;
        let sy = self.h as f32 / h as f32;
        for y in 0..h {
            let fy = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
            let y0 = (fy.floor() as u32).min(self.h - 1);
            let y1 = (y0 + 1).min(self.h - 1);
            let ty = fy - y0 as f32;
            for x in 0..w {
                let fx = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
                let x0 = (fx.floor() as u32).min(self.w - 1);
                let x1 = (x0 + 1).min(self.w - 1);
                let tx = fx - x0 as f32;
                let (a, b, c, d) = (self.idx(x0, y0), self.idx(x1, y0), self.idx(x0, y1), self.idx(x1, y1));
                let o = out.idx(x, y);
                for k in 0..4 {
                    let top = self.px[a + k] as f32 * (1.0 - tx) + self.px[b + k] as f32 * tx;
                    let bot = self.px[c + k] as f32 * (1.0 - tx) + self.px[d + k] as f32 * tx;
                    out.px[o + k] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }

    /// Make every pixel opaque (screen captures come with undefined alpha).
    pub fn set_opaque(&mut self) {
        for p in self.px.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
}

/// Integer pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    /// Left.
    pub x: i32,
    /// Top.
    pub y: i32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

impl Rect {
    /// Rect from origin and size.
    pub const fn new(x: i32, y: i32, w: u32, h: u32) -> Rect {
        Rect { x, y, w, h }
    }
    /// Smallest integer rect covering the two points (any order).
    pub fn from_points(a: P, b: P) -> Rect {
        let (x0, x1) = (a.0.min(b.0).floor() as i32, a.0.max(b.0).ceil() as i32);
        let (y0, y1) = (a.1.min(b.1).floor() as i32, a.1.max(b.1).ceil() as i32);
        Rect::new(x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
    }
    /// Right edge (exclusive).
    pub fn right(&self) -> i32 {
        self.x + self.w as i32
    }
    /// Bottom edge (exclusive).
    pub fn bottom(&self) -> i32 {
        self.y + self.h as i32
    }
    /// Zero area?
    pub fn is_empty(&self) -> bool {
        self.w == 0 || self.h == 0
    }
    /// Does it contain the pixel (x, y)?
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    /// Overlap (None when empty).
    pub fn intersect(&self, o: &Rect) -> Option<Rect> {
        let x0 = self.x.max(o.x);
        let y0 = self.y.max(o.y);
        let x1 = self.right().min(o.right());
        let y1 = self.bottom().min(o.bottom());
        (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
    }
    /// Clamp to an image of `w × h` (None when nothing is left).
    pub fn clamp(&self, w: u32, h: u32) -> Option<Rect> {
        self.intersect(&Rect::new(0, 0, w, h))
    }
    /// Grown by `d` on every side.
    pub fn inflate(&self, d: i32) -> Rect {
        Rect::new(self.x - d, self.y - d, (self.w as i32 + 2 * d).max(0) as u32, (self.h as i32 + 2 * d).max(0) as u32)
    }
}

/// Editor tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Nothing (pan / look).
    Select,
    /// Arrow from press to release.
    Arrow,
    /// Rectangle outline.
    Rect,
    /// Translucent marker box (multiply blend: dark text stays readable).
    Highlight,
    /// Freehand line.
    Pen,
    /// Text stamp (Arabic via DirectWrite).
    Text,
    /// Blur a region.
    Blur,
    /// Pixelate a region.
    Pixelate,
    /// Crop.
    Crop,
}

impl Tool {
    /// Every tool, toolbar order.
    pub const ALL: [Tool; 9] = [Tool::Select, Tool::Arrow, Tool::Rect, Tool::Highlight, Tool::Pen, Tool::Text, Tool::Blur, Tool::Pixelate, Tool::Crop];

    /// English name (translated by the view).
    pub fn label(self) -> &'static str {
        match self {
            Tool::Select => "Select",
            Tool::Arrow => "Arrow",
            Tool::Rect => "Rectangle",
            Tool::Highlight => "Highlighter",
            Tool::Pen => "Pen",
            Tool::Text => "Add text",
            Tool::Blur => "Blur",
            Tool::Pixelate => "Pixelate",
            Tool::Crop => "Crop",
        }
    }

    /// Keyboard shortcut (lower-case key).
    pub fn key(self) -> &'static str {
        match self {
            Tool::Select => "v",
            Tool::Arrow => "a",
            Tool::Rect => "r",
            Tool::Highlight => "h",
            Tool::Pen => "p",
            Tool::Text => "t",
            Tool::Blur => "b",
            Tool::Pixelate => "x",
            Tool::Crop => "c",
        }
    }

    /// Drawn by dragging a box (rect-like)?
    pub fn is_box(self) -> bool {
        matches!(self, Tool::Rect | Tool::Highlight | Tool::Blur | Tool::Pixelate | Tool::Crop)
    }
}

/// One annotation. Colours are `0xRRGGBB`; widths in image pixels.
#[allow(missing_docs)]
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    /// Arrow from `a` to the tip `b`.
    Arrow { a: P, b: P, color: u32, width: f32 },
    /// Rectangle outline.
    Rect { a: P, b: P, color: u32, width: f32 },
    /// Marker box.
    Highlight { a: P, b: P, color: u32 },
    /// Freehand line.
    Pen { pts: Vec<P>, color: u32, width: f32 },
    /// Pre-rendered text (straight-alpha BGRA) with its top-left corner at `at`.
    Text { at: P, stamp: Arc<Image>, text: String },
    /// Blurred region.
    Blur { r: Rect },
    /// Pixelated region.
    Pixelate { r: Rect },
}

impl Shape {
    /// Would this shape draw anything? (Degenerate shapes are not added.)
    pub fn is_visible(&self) -> bool {
        let big = |a: &P, b: &P, n: f32| (a.0 - b.0).abs() >= n || (a.1 - b.1).abs() >= n;
        let boxy = |a: &P, b: &P| (a.0 - b.0).abs() >= 2.0 && (a.1 - b.1).abs() >= 2.0;
        match self {
            Shape::Arrow { a, b, .. } => big(a, b, 4.0),
            Shape::Rect { a, b, .. } | Shape::Highlight { a, b, .. } => boxy(a, b),
            Shape::Pen { pts, .. } => !pts.is_empty(),
            Shape::Text { stamp, text, .. } => !stamp.is_empty() && !text.trim().is_empty(),
            Shape::Blur { r } | Shape::Pixelate { r } => r.w >= 2 && r.h >= 2,
        }
    }
}

/// Shapes + crop: one undo step.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    /// Annotations, drawing order.
    pub shapes: Vec<Shape>,
    /// Crop of the base image.
    pub crop: Option<Rect>,
}

/// Most undo steps kept.
pub const MAX_UNDO: usize = 200;

/// The image being annotated.
#[derive(Clone, Debug)]
pub struct Doc {
    base: Image,
    cur: State,
    undo: Vec<State>,
    redo: Vec<State>,
}

impl Doc {
    /// A new document over `base`.
    pub fn new(base: Image) -> Doc {
        Doc { base, cur: State::default(), undo: Vec::new(), redo: Vec::new() }
    }
    /// The captured image.
    pub fn base(&self) -> &Image {
        &self.base
    }
    /// Current shapes.
    pub fn shapes(&self) -> &[Shape] {
        &self.cur.shapes
    }
    /// Current crop.
    pub fn crop(&self) -> Option<Rect> {
        self.cur.crop
    }
    /// Visible part of the base image (the crop, or all of it).
    pub fn view(&self) -> Rect {
        self.cur.crop.unwrap_or(Rect::new(0, 0, self.base.w, self.base.h))
    }
    /// Anything to undo?
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    /// Anything to redo?
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    /// Has the user changed anything?
    pub fn is_edited(&self) -> bool {
        self.cur != State::default()
    }

    fn commit(&mut self, next: State) {
        self.undo.push(std::mem::replace(&mut self.cur, next));
        if self.undo.len() > MAX_UNDO {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Add a shape (false and nothing recorded when it would draw nothing).
    pub fn add(&mut self, s: Shape) -> bool {
        if !s.is_visible() {
            return false;
        }
        let mut n = self.cur.clone();
        n.shapes.push(s);
        self.commit(n);
        true
    }

    /// Crop to `r` (base-image pixels; clamped). False when too small.
    pub fn crop_to(&mut self, r: Rect) -> bool {
        let Some(r) = r.clamp(self.base.w, self.base.h) else { return false };
        if r.w < 4 || r.h < 4 || Some(r) == self.cur.crop {
            return false;
        }
        let mut n = self.cur.clone();
        n.crop = Some(r);
        self.commit(n);
        true
    }

    /// Show the whole image again (undoable).
    pub fn reset_crop(&mut self) -> bool {
        if self.cur.crop.is_none() {
            return false;
        }
        let mut n = self.cur.clone();
        n.crop = None;
        self.commit(n);
        true
    }

    /// Remove every annotation and the crop (undoable).
    pub fn clear(&mut self) -> bool {
        if !self.is_edited() {
            return false;
        }
        self.commit(State::default());
        true
    }

    /// Step back.
    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            Some(s) => {
                self.redo.push(std::mem::replace(&mut self.cur, s));
                true
            }
            None => false,
        }
    }

    /// Step forward.
    pub fn redo(&mut self) -> bool {
        match self.redo.pop() {
            Some(s) => {
                self.undo.push(std::mem::replace(&mut self.cur, s));
                true
            }
            None => false,
        }
    }

    /// Composite without the crop (full base size).
    pub fn render_full(&self) -> Image {
        let mut img = self.base.clone();
        for s in &self.cur.shapes {
            draw(&mut img, s);
        }
        img
    }

    /// The final image: annotations composited, then cropped.
    pub fn render(&self) -> Image {
        let full = self.render_full();
        match self.cur.crop {
            Some(r) => full.crop(r),
            None => full,
        }
    }
}

// ================================================================================================
// Rasterizer
// ================================================================================================

/// Coverage mask over a bounding box.
struct Mask {
    r: Rect,
    cov: Vec<f32>,
}

impl Mask {
    fn new(r: Rect) -> Mask {
        Mask { r, cov: vec![0.0; (r.w as usize) * (r.h as usize)] }
    }

    fn set_max(&mut self, x: i32, y: i32, c: f32) {
        let i = ((y - self.r.y) as usize) * (self.r.w as usize) + (x - self.r.x) as usize;
        if c > self.cov[i] {
            self.cov[i] = c;
        }
    }

    /// Round-capped stroke from `a` to `b`, half width `hw`.
    fn seg(&mut self, a: P, b: P, hw: f32) {
        let Some(bb) = Rect::from_points(a, b).inflate(hw.ceil() as i32 + 2).intersect(&self.r) else { return };
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = dx * dx + dy * dy;
        for y in bb.y..bb.bottom() {
            let py = y as f32 + 0.5;
            for x in bb.x..bb.right() {
                let px = x as f32 + 0.5;
                let t = if len2 > 0.0 { (((px - a.0) * dx + (py - a.1) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
                let (cx, cy) = (a.0 + t * dx - px, a.1 + t * dy - py);
                let d = (cx * cx + cy * cy).sqrt();
                let c = (hw + 0.5 - d).clamp(0.0, 1.0);
                if c > 0.0 {
                    self.set_max(x, y, c);
                }
            }
        }
    }

    /// Filled, anti-aliased triangle.
    fn tri(&mut self, p: [P; 3]) {
        let minx = p.iter().map(|q| q.0).fold(f32::MAX, f32::min);
        let maxx = p.iter().map(|q| q.0).fold(f32::MIN, f32::max);
        let miny = p.iter().map(|q| q.1).fold(f32::MAX, f32::min);
        let maxy = p.iter().map(|q| q.1).fold(f32::MIN, f32::max);
        let Some(bb) = Rect::from_points((minx, miny), (maxx, maxy)).inflate(2).intersect(&self.r) else { return };
        // Orientation: make edge normals point inwards.
        let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0);
        if area.abs() < 1e-3 {
            return;
        }
        let s = area.signum();
        let edges: Vec<(P, f32, f32)> = (0..3)
            .map(|i| {
                let (a, b) = (p[i], p[(i + 1) % 3]);
                let (ex, ey) = (b.0 - a.0, b.1 - a.1);
                let l = (ex * ex + ey * ey).sqrt().max(1e-6);
                // inward normal
                (a, -ey * s / l, ex * s / l)
            })
            .collect();
        for y in bb.y..bb.bottom() {
            let py = y as f32 + 0.5;
            for x in bb.x..bb.right() {
                let px = x as f32 + 0.5;
                let mut d = f32::MAX;
                for (a, nx, ny) in &edges {
                    d = d.min((px - a.0) * nx + (py - a.1) * ny);
                }
                let c = (d + 0.5).clamp(0.0, 1.0);
                if c > 0.0 {
                    self.set_max(x, y, c);
                }
            }
        }
    }
}

fn rgb(c: u32) -> (f32, f32, f32) {
    (((c >> 16) & 0xff) as f32, ((c >> 8) & 0xff) as f32, (c & 0xff) as f32)
}

/// Source-over blend of a solid colour through a mask.
fn blend_mask(img: &mut Image, m: &Mask, color: u32, opacity: f32) {
    let (r, g, b) = rgb(color);
    let w = m.r.w as usize;
    for y in 0..m.r.h as usize {
        for x in 0..w {
            let a = m.cov[y * w + x] * opacity;
            if a <= 0.0 {
                continue;
            }
            let i = img.idx((m.r.x + x as i32) as u32, (m.r.y + y as i32) as u32);
            let p = &mut img.px[i..i + 4];
            p[0] = (p[0] as f32 * (1.0 - a) + b * a).round() as u8;
            p[1] = (p[1] as f32 * (1.0 - a) + g * a).round() as u8;
            p[2] = (p[2] as f32 * (1.0 - a) + r * a).round() as u8;
            p[3] = (p[3] as f32 + (255.0 - p[3] as f32) * a).round() as u8;
        }
    }
}

/// Bounding box of points, grown by `pad`, clamped to the image.
fn bbox(img: &Image, pts: &[P], pad: f32) -> Option<Rect> {
    let minx = pts.iter().map(|q| q.0).fold(f32::MAX, f32::min);
    let maxx = pts.iter().map(|q| q.0).fold(f32::MIN, f32::max);
    let miny = pts.iter().map(|q| q.1).fold(f32::MAX, f32::min);
    let maxy = pts.iter().map(|q| q.1).fold(f32::MIN, f32::max);
    if minx > maxx {
        return None;
    }
    Rect::from_points((minx, miny), (maxx, maxy)).inflate(pad.ceil() as i32 + 2).clamp(img.w, img.h)
}

/// Arrow geometry: shaft end and head triangle (tip first).
pub fn arrow_geometry(a: P, b: P, width: f32) -> (P, [P; 3]) {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt().max(1e-3);
    let (ux, uy) = (dx / len, dy / len);
    let head = (width * 4.5).max(12.0).min(len * 0.6);
    let half = head * 0.55;
    let base = (b.0 - ux * head, b.1 - uy * head);
    let left = (base.0 - uy * half, base.1 + ux * half);
    let right = (base.0 + uy * half, base.1 - ux * half);
    // The shaft stops inside the head so its round cap does not poke out of the tip.
    let shaft_end = (b.0 - ux * head * 0.7, b.1 - uy * head * 0.7);
    (shaft_end, [b, left, right])
}

/// Draw one shape onto `img`.
pub fn draw(img: &mut Image, s: &Shape) {
    match s {
        Shape::Arrow { a, b, color, width } => {
            let (end, head) = arrow_geometry(*a, *b, *width);
            let Some(bb) = bbox(img, &[*a, *b, head[1], head[2]], *width) else { return };
            let mut m = Mask::new(bb);
            m.seg(*a, end, width / 2.0);
            m.tri(head);
            blend_mask(img, &m, *color, 1.0);
        }
        Shape::Rect { a, b, color, width } => {
            let (x0, y0, x1, y1) = (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
            let Some(bb) = bbox(img, &[*a, *b], *width) else { return };
            let mut m = Mask::new(bb);
            let hw = width / 2.0;
            m.seg((x0, y0), (x1, y0), hw);
            m.seg((x1, y0), (x1, y1), hw);
            m.seg((x1, y1), (x0, y1), hw);
            m.seg((x0, y1), (x0, y0), hw);
            blend_mask(img, &m, *color, 1.0);
        }
        Shape::Highlight { a, b, color } => {
            let Some(r) = Rect::from_points(*a, *b).clamp(img.w, img.h) else { return };
            let (cr, cg, cb) = rgb(*color);
            // Multiply blend, slightly softened: light background takes the marker colour,
            // dark text stays dark.
            let k = 0.92;
            for y in r.y..r.bottom() {
                for x in r.x..r.right() {
                    let i = img.idx(x as u32, y as u32);
                    let p = &mut img.px[i..i + 4];
                    for (j, c) in [(0usize, cb), (1, cg), (2, cr)] {
                        let v = p[j] as f32;
                        p[j] = (v * (1.0 - k) + v * c / 255.0 * k).round() as u8;
                    }
                }
            }
        }
        Shape::Pen { pts, color, width } => {
            let Some(bb) = bbox(img, pts, *width) else { return };
            let mut m = Mask::new(bb);
            let hw = width / 2.0;
            if pts.len() == 1 {
                m.seg(pts[0], pts[0], hw);
            }
            for w in pts.windows(2) {
                m.seg(w[0], w[1], hw);
            }
            blend_mask(img, &m, *color, 1.0);
        }
        Shape::Text { at, stamp, .. } => draw_stamp(img, stamp, at.0.round() as i32, at.1.round() as i32),
        Shape::Blur { r } => {
            if let Some(r) = r.clamp(img.w, img.h) {
                let radius = (r.w.min(r.h) / 4).clamp(6, 30);
                blur(img, r, radius);
            }
        }
        Shape::Pixelate { r } => {
            if let Some(r) = r.clamp(img.w, img.h) {
                let block = (r.w.min(r.h) / 6).clamp(10, 40);
                pixelate(img, r, block);
            }
        }
    }
}

/// Alpha-blend a straight-alpha stamp with its top-left at (x, y).
pub fn draw_stamp(img: &mut Image, stamp: &Image, x: i32, y: i32) {
    let Some(r) = Rect::new(x, y, stamp.w, stamp.h).clamp(img.w, img.h) else { return };
    for yy in r.y..r.bottom() {
        for xx in r.x..r.right() {
            let s = stamp.idx((xx - x) as u32, (yy - y) as u32);
            let a = stamp.px[s + 3] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let i = img.idx(xx as u32, yy as u32);
            for k in 0..3 {
                img.px[i + k] = (img.px[i + k] as f32 * (1.0 - a) + stamp.px[s + k] as f32 * a).round() as u8;
            }
            img.px[i + 3] = (img.px[i + 3] as f32 + (255.0 - img.px[i + 3] as f32) * a).round() as u8;
        }
    }
}

/// Replace each `block × block` cell of `r` with its average colour.
pub fn pixelate(img: &mut Image, r: Rect, block: u32) {
    let block = block.max(1) as i32;
    let mut y = r.y;
    while y < r.bottom() {
        let y1 = (y + block).min(r.bottom());
        let mut x = r.x;
        while x < r.right() {
            let x1 = (x + block).min(r.right());
            let mut sum = [0u64; 4];
            let mut n = 0u64;
            for yy in y..y1 {
                for xx in x..x1 {
                    let i = img.idx(xx as u32, yy as u32);
                    for (k, s) in sum.iter_mut().enumerate() {
                        *s += img.px[i + k] as u64;
                    }
                    n += 1;
                }
            }
            let avg = [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, (sum[3] / n) as u8];
            for yy in y..y1 {
                for xx in x..x1 {
                    let i = img.idx(xx as u32, yy as u32);
                    img.px[i..i + 4].copy_from_slice(&avg);
                }
            }
            x = x1;
        }
        y = y1;
    }
}

/// Three-pass box blur (≈ Gaussian) of `r`, sampling only inside `r`.
pub fn blur(img: &mut Image, r: Rect, radius: u32) {
    let (w, h) = (r.w as usize, r.h as usize);
    if w == 0 || h == 0 {
        return;
    }
    let mut buf: Vec<[f32; 4]> = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let p = img.pixel(r.x + x as i32, r.y + y as i32);
            buf.push([p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]);
        }
    }
    let rad = radius as usize;
    let mut tmp = vec![[0f32; 4]; w * h];
    for _ in 0..3 {
        box_pass(&buf, &mut tmp, w, h, rad, true);
        box_pass(&tmp, &mut buf, w, h, rad, false);
    }
    for y in 0..h {
        for x in 0..w {
            let v = buf[y * w + x];
            img.put(r.x + x as i32, r.y + y as i32, [v[0].round() as u8, v[1].round() as u8, v[2].round() as u8, v[3].round() as u8]);
        }
    }
}

/// One sliding-window box pass (edges clamped).
fn box_pass(src: &[[f32; 4]], dst: &mut [[f32; 4]], w: usize, h: usize, rad: usize, horizontal: bool) {
    let (n, lines) = if horizontal { (w, h) } else { (h, w) };
    let at = |line: usize, i: usize| if horizontal { line * w + i } else { i * w + line };
    let win = (2 * rad + 1) as f32;
    for line in 0..lines {
        let mut acc = [0f32; 4];
        for k in 0..=2 * rad {
            let i = (k as isize - rad as isize).clamp(0, n as isize - 1) as usize;
            let p = src[at(line, i)];
            for c in 0..4 {
                acc[c] += p[c];
            }
        }
        for i in 0..n {
            let mut o = [0f32; 4];
            for c in 0..4 {
                o[c] = acc[c] / win;
            }
            dst[at(line, i)] = o;
            let out_i = (i as isize - rad as isize).clamp(0, n as isize - 1) as usize;
            let in_i = (i + rad + 1).min(n - 1);
            let (po, pi) = (src[at(line, out_i)], src[at(line, in_i)]);
            for c in 0..4 {
                acc[c] += pi[c] - po[c];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: [u8; 4] = [255, 255, 255, 255];

    fn white(w: u32, h: u32) -> Image {
        Image::filled(w, h, WHITE)
    }

    #[test]
    fn rect_math() {
        let r = Rect::from_points((10.4, 20.0), (2.0, 5.6));
        assert_eq!(r, Rect::new(2, 5, 9, 15));
        assert_eq!(Rect::new(-5, -5, 10, 10).clamp(4, 4), Some(Rect::new(0, 0, 4, 4)));
        assert_eq!(Rect::new(10, 10, 5, 5).clamp(4, 4), None);
        assert!(Rect::new(0, 0, 2, 2).contains(1, 1));
        assert!(!Rect::new(0, 0, 2, 2).contains(2, 1));
    }

    #[test]
    fn crop_and_resize() {
        let mut img = white(10, 10);
        img.put(3, 4, [1, 2, 3, 255]);
        let c = img.crop(Rect::new(3, 4, 2, 2));
        assert_eq!((c.w, c.h), (2, 2));
        assert_eq!(c.pixel(0, 0), [1, 2, 3, 255]);
        let big = img.resize(20, 20);
        assert_eq!((big.w, big.h), (20, 20));
        assert_eq!(big.pixel(0, 0), WHITE);
        let rgba = Image::from_rgba(1, 1, vec![10, 20, 30, 40]).unwrap();
        assert_eq!(rgba.px, vec![30, 20, 10, 40]);
        assert_eq!(rgba.to_rgba(), vec![10, 20, 30, 40]);
        assert!(Image::from_bgra(2, 2, vec![0; 3]).is_none());
    }

    #[test]
    fn undo_redo_and_degenerate() {
        let mut d = Doc::new(white(50, 50));
        assert!(!d.add(Shape::Arrow { a: (5.0, 5.0), b: (6.0, 6.0), color: 0xff0000, width: 4.0 }), "too short");
        assert!(!d.can_undo());
        assert!(d.add(Shape::Rect { a: (5.0, 5.0), b: (40.0, 30.0), color: 0xff0000, width: 4.0 }));
        assert!(d.add(Shape::Pen { pts: vec![(1.0, 1.0), (20.0, 20.0)], color: 0x0000ff, width: 3.0 }));
        assert_eq!(d.shapes().len(), 2);
        assert!(d.undo());
        assert_eq!(d.shapes().len(), 1);
        assert!(d.redo());
        assert_eq!(d.shapes().len(), 2);
        assert!(d.undo());
        // A new edit drops the redo branch.
        assert!(d.add(Shape::Blur { r: Rect::new(0, 0, 10, 10) }));
        assert!(!d.can_redo());
        assert!(d.clear());
        assert!(!d.is_edited());
        assert!(d.undo());
        assert_eq!(d.shapes().len(), 2);
    }

    #[test]
    fn crop_is_an_undoable_step() {
        let mut d = Doc::new(white(100, 80));
        assert!(!d.crop_to(Rect::new(0, 0, 2, 2)), "too small");
        assert!(d.crop_to(Rect::new(10, 10, 500, 500)));
        assert_eq!(d.view(), Rect::new(10, 10, 90, 70));
        let out = d.render();
        assert_eq!((out.w, out.h), (90, 70));
        assert!(d.undo());
        assert_eq!(d.view(), Rect::new(0, 0, 100, 80));
        assert!(d.redo());
        assert!(d.reset_crop());
        assert_eq!(d.render().w, 100);
    }

    #[test]
    fn rect_outline_draws_border_only() {
        let mut d = Doc::new(white(60, 60));
        d.add(Shape::Rect { a: (10.0, 10.0), b: (50.0, 50.0), color: 0xff0000, width: 4.0 });
        let out = d.render();
        assert_eq!(out.rgb_at(10, 30), 0xff0000, "left edge");
        assert_eq!(out.rgb_at(30, 30), 0xffffff, "inside untouched");
        assert_eq!(out.rgb_at(2, 2), 0xffffff, "outside untouched");
        // The base is untouched (render works on a copy).
        assert_eq!(d.base().rgb_at(10, 30), 0xffffff);
    }

    #[test]
    fn arrow_has_a_head_at_the_tip() {
        let mut d = Doc::new(white(120, 60));
        d.add(Shape::Arrow { a: (10.0, 30.0), b: (110.0, 30.0), color: 0x00ff00, width: 4.0 });
        let out = d.render();
        assert_eq!(out.rgb_at(50, 30), 0x00ff00, "shaft");
        assert_eq!(out.rgb_at(50, 40), 0xffffff, "beside the shaft");
        // The head is wider than the shaft near the tip.
        assert_eq!(out.rgb_at(100, 34), 0x00ff00, "head");
        assert_eq!(out.rgb_at(115, 30), 0xffffff, "past the tip");
        let (_, head) = arrow_geometry((0.0, 0.0), (100.0, 0.0), 4.0);
        assert_eq!(head[0], (100.0, 0.0));
    }

    #[test]
    fn highlight_keeps_dark_pixels_dark() {
        let mut img = white(20, 20);
        img.put(5, 5, [0, 0, 0, 255]);
        let mut d = Doc::new(img);
        d.add(Shape::Highlight { a: (0.0, 0.0), b: (20.0, 20.0), color: 0xffe600 });
        let out = d.render();
        assert_eq!(out.rgb_at(5, 5), 0x000000);
        let p = out.pixel(10, 10);
        assert!(p[2] > 240 && p[1] > 200 && p[0] < 60, "{p:?}");
    }

    #[test]
    fn pixelate_makes_uniform_blocks_and_blur_smooths() {
        let mut img = white(40, 40);
        for y in 0..40 {
            for x in 0..40 {
                if (x + y) % 2 == 0 {
                    img.put(x, y, [0, 0, 0, 255]);
                }
            }
        }
        let mut p = img.clone();
        pixelate(&mut p, Rect::new(0, 0, 20, 20), 10);
        assert_eq!(p.pixel(0, 0), p.pixel(9, 9));
        assert_eq!(p.pixel(0, 0)[0], 127);
        assert_eq!(p.pixel(30, 30), img.pixel(30, 30), "outside untouched");
        let mut b = img.clone();
        blur(&mut b, Rect::new(0, 0, 40, 40), 6);
        let v = b.pixel(20, 20)[0] as i32;
        assert!((v - 127).abs() < 12, "{v}");
    }

    #[test]
    fn text_stamp_blends_with_alpha() {
        let mut stamp = Image::new(2, 1);
        stamp.put(0, 0, [0, 0, 255, 255]);
        stamp.put(1, 0, [0, 0, 255, 128]);
        let mut d = Doc::new(white(10, 10));
        assert!(d.add(Shape::Text { at: (3.0, 3.0), stamp: Arc::new(stamp), text: "x".into() }));
        let out = d.render();
        assert_eq!(out.rgb_at(3, 3), 0xff0000);
        let half = out.pixel(4, 3);
        assert!(half[0] > 100 && half[0] < 150, "{half:?}");
        assert!(!d.add(Shape::Text { at: (0.0, 0.0), stamp: Arc::new(Image::new(0, 0)), text: "x".into() }));
    }

    #[test]
    fn pen_dot_and_line() {
        let mut d = Doc::new(white(30, 30));
        d.add(Shape::Pen { pts: vec![(15.0, 15.0)], color: 0x000000, width: 6.0 });
        assert_eq!(d.render().rgb_at(15, 15), 0x000000);
        let mut img = white(30, 30);
        draw(&mut img, &Shape::Pen { pts: vec![(0.0, 5.0), (15.0, 5.0), (15.0, 25.0)], color: 0x0000ff, width: 3.0 });
        assert_eq!(img.rgb_at(8, 5), 0x0000ff);
        assert_eq!(img.rgb_at(15, 20), 0x0000ff);
        assert_eq!(img.rgb_at(5, 20), 0xffffff);
    }
}
