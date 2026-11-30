//! Squarified treemap layout (Bruls, Huizing, van Wijk), pure and unit-tested.

/// Axis-aligned rectangle `x, y, w, h`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    /// Left.
    pub x: f32,
    /// Top.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl Rect {
    /// New rectangle.
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    /// Does it contain the point?
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    /// Shrunk by `d` on every side (never negative).
    pub fn inset(&self, d: f32) -> Rect {
        Rect { x: self.x + d, y: self.y + d, w: (self.w - 2.0 * d).max(0.0), h: (self.h - 2.0 * d).max(0.0) }
    }
    /// Area.
    pub fn area(&self) -> f32 {
        self.w * self.h
    }
}

fn worst(row: &[f64], side: f64) -> f64 {
    let s: f64 = row.iter().sum();
    if s <= 0.0 || side <= 0.0 {
        return f64::INFINITY;
    }
    let (mut mx, mut mn) = (0f64, f64::INFINITY);
    for &v in row {
        mx = mx.max(v);
        mn = mn.min(v);
    }
    let s2 = s * s;
    let w2 = side * side;
    (w2 * mx / s2).max(s2 / (w2 * mn))
}

/// Lay out `values` (sorted descending, all > 0) inside `r`; returns one rectangle per value,
/// areas proportional to the values. Zero / negative values get an empty rectangle.
pub fn squarify(values: &[f64], r: Rect) -> Vec<Rect> {
    let mut out = vec![Rect::default(); values.len()];
    let total: f64 = values.iter().filter(|v| **v > 0.0).sum();
    if total <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
        return out;
    }
    let scale = (r.w as f64 * r.h as f64) / total;
    let areas: Vec<f64> = values.iter().map(|v| v.max(0.0) * scale).collect();
    let (mut x, mut y, mut w, mut h) = (r.x as f64, r.y as f64, r.w as f64, r.h as f64);
    let mut i = 0;
    while i < areas.len() {
        if areas[i] <= 0.0 {
            i += 1;
            continue;
        }
        let side = w.min(h);
        let mut end = i + 1;
        while end < areas.len() && areas[end] > 0.0 && worst(&areas[i..=end], side) <= worst(&areas[i..end], side) {
            end += 1;
        }
        let row = &areas[i..end];
        let s: f64 = row.iter().sum();
        if w >= h {
            // column on the left
            let cw = if h > 0.0 { s / h } else { 0.0 };
            let mut yy = y;
            for (k, a) in row.iter().enumerate() {
                let hh = if cw > 0.0 { a / cw } else { 0.0 };
                out[i + k] = Rect::new(x as f32, yy as f32, cw as f32, hh as f32);
                yy += hh;
            }
            x += cw;
            w -= cw;
        } else {
            // row on top
            let rh = if w > 0.0 { s / w } else { 0.0 };
            let mut xx = x;
            for (k, a) in row.iter().enumerate() {
                let ww = if rh > 0.0 { a / rh } else { 0.0 };
                out[i + k] = Rect::new(xx as f32, y as f32, ww as f32, rh as f32);
                xx += ww;
            }
            y += rh;
            h -= rh;
        }
        i = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_proportional_and_inside() {
        let vals = [6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0];
        let r = Rect::new(10.0, 20.0, 600.0, 400.0);
        let out = squarify(&vals, r);
        let total: f64 = vals.iter().sum();
        let mut sum = 0.0;
        for (v, t) in vals.iter().zip(&out) {
            let want = v / total * (600.0 * 400.0);
            assert!((t.area() as f64 - want).abs() < 1.0, "{t:?} {want}");
            assert!(t.x >= 9.99 && t.y >= 19.99 && t.x + t.w <= 610.01 && t.y + t.h <= 420.01, "{t:?}");
            sum += t.area() as f64;
        }
        assert!((sum - 240000.0).abs() < 2.0);
        // squarified: no sliver for this classic example
        for t in &out {
            let ratio = (t.w / t.h).max(t.h / t.w);
            assert!(ratio < 4.0, "{t:?}");
        }
    }

    #[test]
    fn no_overlap() {
        let vals: Vec<f64> = (1..40).rev().map(|v| (v * v) as f64).collect();
        let out = squarify(&vals, Rect::new(0.0, 0.0, 300.0, 200.0));
        for (a, ra) in out.iter().enumerate() {
            for rb in out.iter().skip(a + 1) {
                let ox = (ra.x + ra.w).min(rb.x + rb.w) - ra.x.max(rb.x);
                let oy = (ra.y + ra.h).min(rb.y + rb.h) - ra.y.max(rb.y);
                assert!(ox <= 0.01 || oy <= 0.01, "{ra:?} {rb:?}");
            }
        }
    }

    #[test]
    fn degenerate() {
        assert!(squarify(&[], Rect::new(0.0, 0.0, 10.0, 10.0)).is_empty());
        let o = squarify(&[0.0, 5.0], Rect::new(0.0, 0.0, 10.0, 10.0));
        assert_eq!(o[0], Rect::default());
        assert!((o[1].area() - 100.0).abs() < 0.01);
        let o = squarify(&[1.0], Rect::new(0.0, 0.0, 0.0, 10.0));
        assert_eq!(o[0], Rect::default());
    }
}
