//! Keycaps, mouse graphic and scroll badge bitmaps (child of [`crate::overlay`]).
//!
//! The mouse graphic and the badge are SVG rasterized with resvg at the output pixel size, so
//! they are crisp at any export resolution and identical in preview and export. Keycaps are
//! DirectWrite text composed onto rounded caps.

use super::KeystrokeCache;
use crate::inputfx::{display_label, key_parts, ScrollDir};
use crate::Image;
use kinora_project::{HAlign, KeyTheme, MouseBody, TextStyle, VAlign};

/// Straight-alpha RGBA "over" of one pixel.
fn over(buf: &mut [u8], i: usize, c: [f32; 3], a: f32) {
    if a <= 0.0 {
        return;
    }
    let ba = buf[i + 3] as f32 / 255.0;
    let oa = a + ba * (1.0 - a);
    for k in 0..3 {
        let bc = buf[i + k] as f32 / 255.0;
        let v = (c[k] * a + bc * ba * (1.0 - a)) / oa.max(1e-4);
        buf[i + k] = (v * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    buf[i + 3] = (oa * 255.0).round() as u8;
}

fn rgb_f(c: u32) -> [f32; 3] {
    [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0]
}

/// Anti-aliased rounded rectangle.
fn fill_rrect(buf: &mut [u8], w: usize, h: usize, r: [f32; 4], rad: f32, color: u32, alpha: f32) {
    let c = rgb_f(color);
    let (x0, y0) = (r[0].floor().max(0.0) as usize, r[1].floor().max(0.0) as usize);
    let (x1, y1) = (((r[0] + r[2]).ceil().max(0.0) as usize).min(w), ((r[1] + r[3]).ceil().max(0.0) as usize).min(h));
    let (hx, hy) = (r[2] / 2.0, r[3] / 2.0);
    let (cx, cy) = (r[0] + hx, r[1] + hy);
    let rr = rad.min(hx).min(hy);
    for y in y0..y1 {
        for x in x0..x1 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let qx = (px - cx).abs() - hx + rr;
            let qy = (py - cy).abs() - hy + rr;
            let d = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - rr;
            over(buf, (y * w + x) * 4, c, (0.5 - d).clamp(0.0, 1.0) * alpha);
        }
    }
}

/// Draw `img` (straight alpha) at (x, y).
fn blit(buf: &mut [u8], w: usize, h: usize, img: &Image, x: i32, y: i32) {
    for yy in 0..img.height as i32 {
        let ty = y + yy;
        if ty < 0 || ty >= h as i32 {
            continue;
        }
        for xx in 0..img.width as i32 {
            let tx = x + xx;
            if tx < 0 || tx >= w as i32 {
                continue;
            }
            let s = ((yy as u32 * img.width + xx as u32) * 4) as usize;
            let p = &img.rgba[s..s + 4];
            over(buf, (ty as usize * w + tx as usize) * 4, [p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0], p[3] as f32 / 255.0);
        }
    }
}

/// Colours of the keycap overlay: (panel, panel alpha, cap, cap edge, key text, "+" text).
fn key_palette(theme: KeyTheme) -> (u32, f32, u32, u32, u32, u32) {
    match theme {
        KeyTheme::Dark => (0x111116, 0.74, 0x3B3B47, 0x1F1F27, 0xFFFFFF, 0xB4B4C2),
        KeyTheme::Light => (0xF4F4F8, 0.9, 0xFFFFFF, 0xC5C5D1, 0x1B1B22, 0x5A5A66),
    }
}

/// The mouse graphic, split into layers drawn on top of each other: all in one 56×56 box,
/// the body spans x 10..46, y 1.5..54.5 ([`MOUSE_BODY`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MousePart {
    Fill,
    Left,
    Right,
    Wheel,
    Lines,
    Arrow(ScrollDir),
}

/// Visible body of the mouse graphic inside its square box (x, y, w, h as fractions).
pub const MOUSE_BODY: [f32; 4] = [10.0 / 56.0, 1.5 / 56.0, 36.0 / 56.0, 53.0 / 56.0];

const BODY: &str = "M28 1.5 C17 1.5 10 9 10 20 L10 37 C10 48 18 54.5 28 54.5 C38 54.5 46 48 46 37 L46 20 C46 9 39 1.5 28 1.5 Z";

fn hex(c: u32) -> String {
    format!("#{:06X}", c & 0xFFFFFF)
}

/// SVG of one part of the mouse graphic. `color` is the highlight colour of that part.
pub fn mouse_svg(part: MousePart, body: MouseBody, color: u32) -> String {
    let (fill, line) = match body {
        MouseBody::Light => ("#F7F7FA", "#1C1C22"),
        MouseBody::Dark => ("#1E1E26", "#E6E6EE"),
        MouseBody::Outline => ("none", "#FFFFFF"),
    };
    let inner = match part {
        MousePart::Fill => {
            if body == MouseBody::Outline {
                String::new()
            } else {
                format!(r#"<path d="{BODY}" fill="{fill}"/>"#)
            }
        }
        MousePart::Left => format!(r#"<path d="M28 1.5 C17 1.5 10 9 10 20 L10 23 L28 23 Z" fill="{}"/>"#, hex(color)),
        MousePart::Right => format!(r#"<path d="M28 1.5 C39 1.5 46 9 46 20 L46 23 L28 23 Z" fill="{}"/>"#, hex(color)),
        MousePart::Wheel => format!(r#"<rect x="24.5" y="6.5" width="7" height="12" rx="3.5" fill="{}"/>"#, hex(color)),
        MousePart::Lines => {
            let shapes = format!(
                r#"<path d="{BODY}" fill="none"/><path d="M10 23 L46 23 M28 1.5 L28 6.5 M28 18.5 L28 23" fill="none"/><rect x="24.5" y="6.5" width="7" height="12" rx="3.5" fill="none"/>"#
            );
            let halo = if body == MouseBody::Outline {
                format!(r#"<g stroke="black" stroke-opacity="0.5" stroke-width="5" stroke-linejoin="round">{shapes}</g>"#)
            } else {
                String::new()
            };
            format!(r#"{halo}<g stroke="{line}" stroke-width="2.4" stroke-linejoin="round" stroke-linecap="round">{shapes}</g>"#)
        }
        MousePart::Arrow(d) => {
            let path = match d {
                ScrollDir::Up => "M21 42 L28 34 L35 42",
                ScrollDir::Down => "M21 34 L28 42 L35 34",
                ScrollDir::Left => "M32 31 L24 38 L32 45",
                ScrollDir::Right => "M24 31 L32 38 L24 45",
            };
            format!(
                r#"<path d="{path}" fill="none" stroke="{}" stroke-width="3.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
                hex(color)
            )
        }
    };
    format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 56 56">{inner}</svg>"#)
}

/// SVG of the scroll badge: a dark rounded square with a small mouse and 1 or 2 chevrons.
pub fn scroll_badge_svg(dir: ScrollDir, double: bool) -> String {
    let chevron = |o: f32| match dir {
        ScrollDir::Up => format!("M28 {a} L33.5 {b} L39 {a}", a = 27.0 + o, b = 21.0 + o),
        ScrollDir::Down => format!("M28 {a} L33.5 {b} L39 {a}", a = 21.0 + o, b = 27.0 + o),
        ScrollDir::Left => format!("M{a} 18.5 L{b} 24 L{a} 29.5", a = 37.0 + o, b = 31.0 + o),
        ScrollDir::Right => format!("M{a} 18.5 L{b} 24 L{a} 29.5", a = 31.0 + o, b = 37.0 + o),
    };
    let (a, b) = match dir {
        // Horizontal chevrons sit left of the mouse's right edge, so shift them right of it.
        ScrollDir::Left | ScrollDir::Right => (2.0, 2.0),
        _ => (0.0, 0.0),
    };
    let arrows = if double { format!("{} {}", chevron(-3.0 + a), chevron(3.0 + b)) } else { chevron(a) };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 48 48"><rect x="2" y="2" width="44" height="44" rx="12" fill="black" fill-opacity="0.78"/><g fill="none" stroke="white" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M16 10 C11.5 10 9 13 9 17 L9 31 C9 35 11.5 38 16 38 C20.5 38 23 35 23 31 L23 17 C23 13 20.5 10 16 10 Z"/><path d="M16 14 L16 19"/><path d="{arrows}" stroke-width="2.8"/></g></svg>"#
    )
}

impl KeystrokeCache {
    fn cached(&self, key: String, make: impl FnOnce() -> Option<Image>) -> Option<(String, Image)> {
        let k = (key.clone(), u32::MAX);
        if let Some(i) = self.cache.lock().unwrap().get(&k) {
            return Some((key, i.clone()));
        }
        let img = make()?;
        let mut c = self.cache.lock().unwrap();
        if c.len() > 600 {
            c.clear();
        }
        c.insert(k, img.clone());
        Some((key, img))
    }

    /// One part of the mouse graphic at `px`×`px` pixels, with its texture key.
    pub fn mouse(&self, part: MousePart, body: MouseBody, color: u32, px: u32) -> Option<(String, Image)> {
        let px = px.clamp(8, 1024);
        let key = format!("mouse:{part:?}:{body:?}:{color:06x}:{px}");
        self.cached(key, || crate::scene::rasterize_svg(&mouse_svg(part, body, color), px))
    }

    /// The scroll badge at `px`×`px` pixels, with its texture key.
    pub fn scroll_badge(&self, dir: ScrollDir, double: bool, px: u32) -> Option<(String, Image)> {
        let px = px.clamp(8, 1024);
        let key = format!("scroll:{}:{double}:{px}", dir.key());
        self.cached(key, || crate::scene::rasterize_svg(&scroll_badge_svg(dir, double), px))
    }

    /// The shortcut overlay: one keycap per key ("Ctrl" + "Shift" + "S", then "×3") on a
    /// rounded panel, drawn with DirectWrite. Falls back to the plain pill without it.
    pub fn keycaps(&self, label: &str, count: u32, px: f32, theme: KeyTheme) -> Option<(String, Image)> {
        let px = px.round().clamp(6.0, 300.0);
        let key = format!("keys:{theme:?}:{}:{count}:{label}", px as u32);
        if let Some(r) = self.cached(key, || compose_keycaps(label, count, px, theme)) {
            return Some(r);
        }
        let text = display_label(label, count);
        self.get(&text, px).map(|i| (format!("key:{text}:{px}"), i))
    }
}

/// Text bitmap without box or shadow (`None` without DirectWrite).
fn plain_text(s: &str, px: f32, color: u32, bold: bool) -> Option<Image> {
    let st = TextStyle {
        size: px,
        color,
        bold,
        boxed: true,
        box_color: 0,
        box_opacity: 0.0,
        halign: HAlign::Center,
        valign: VAlign::Middle,
        x: 0.5,
        y: 0.5,
        fade: false,
    };
    crate::text::render(s, &st, px, px * 40.0)
}

fn compose_keycaps(label: &str, count: u32, px: f32, theme: KeyTheme) -> Option<Image> {
    let (panel, panel_a, cap, edge, fg, dim) = key_palette(theme);
    let parts = key_parts(label);
    if parts.is_empty() {
        return None;
    }
    // (bitmap, drawn on a keycap?)
    let mut items: Vec<(Image, bool)> = vec![];
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            items.push((plain_text("+", px * 0.85, dim, false)?, false));
        }
        items.push((plain_text(p, px, fg, true)?, true));
    }
    if count > 1 {
        items.push((plain_text(&format!("×{count}"), px * 0.9, fg, true)?, false));
    }
    let cap_h = items.iter().filter(|x| x.1).map(|x| x.0.height).max()? as f32;
    let edge_h = (px * 0.09).max(1.5);
    let gap = (px * 0.22).round();
    let pad = (px * 0.38).round();
    // the text bitmaps carry 0.45 em side padding: plain glyphs ("+", "×3") are packed closer
    let widths: Vec<f32> =
        items.iter().map(|(img, c)| if *c { (img.width as f32).max(cap_h * 1.05) } else { img.width as f32 * 0.7 }).collect();
    let inner_w: f32 = widths.iter().sum::<f32>() + gap * (items.len() as f32 - 1.0);
    let (w, h) = ((inner_w + pad * 2.0).ceil() as usize, (cap_h + edge_h + pad * 2.0).ceil() as usize);
    if w > 8192 || h > 4096 {
        return None;
    }
    let mut buf = vec![0u8; w * h * 4];
    fill_rrect(&mut buf, w, h, [0.0, 0.0, w as f32, h as f32], (h as f32 * 0.32).min(px), panel, panel_a);
    let mut x = pad;
    let y = pad;
    let r = (cap_h * 0.22).max(2.0);
    for ((img, is_cap), cw) in items.iter().zip(&widths) {
        if *is_cap {
            fill_rrect(&mut buf, w, h, [x, y + edge_h, *cw, cap_h], r, edge, 1.0);
            fill_rrect(&mut buf, w, h, [x, y, *cw, cap_h], r, cap, 1.0);
        }
        let ix = x + (cw - img.width as f32) / 2.0;
        let iy = y + (cap_h - img.height as f32) / 2.0;
        blit(&mut buf, w, h, img, ix.round() as i32, iy.round() as i32);
        x += cw + gap;
    }
    Some(Image::new(w as u32, h as u32, buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha_at(img: &Image, fx: f32, fy: f32) -> u8 {
        let (x, y) = ((fx * img.width as f32) as u32, (fy * img.height as f32) as u32);
        img.rgba[((y * img.width + x) * 4 + 3) as usize]
    }

    #[test]
    fn mouse_parts_rasterize_crisply_at_any_size() {
        let c = KeystrokeCache::new();
        for px in [24u32, 96, 400] {
            let (_, fill) = c.mouse(MousePart::Fill, MouseBody::Light, 0, px).unwrap();
            assert_eq!((fill.width, fill.height), (px, px));
            assert!(alpha_at(&fill, 0.5, 0.6) > 240, "body is solid");
            assert!(alpha_at(&fill, 0.05, 0.5) < 10, "outside the body is clear");
            let (_, left) = c.mouse(MousePart::Left, MouseBody::Light, 0x8B6CFF, px).unwrap();
            assert!(alpha_at(&left, 0.35, 0.25) > 200 && alpha_at(&left, 0.65, 0.25) < 10, "left half only");
            let (_, right) = c.mouse(MousePart::Right, MouseBody::Light, 0xFF9F1C, px).unwrap();
            assert!(alpha_at(&right, 0.65, 0.25) > 200 && alpha_at(&right, 0.35, 0.25) < 10, "right half only");
        }
        // an empty SVG still rasterizes (to a clear bitmap)
        if let Some((_, o)) = c.mouse(MousePart::Fill, MouseBody::Outline, 0, 64) {
            assert!(o.rgba.chunks_exact(4).all(|p| p[3] == 0), "outline body has no fill");
        }
        for d in [ScrollDir::Up, ScrollDir::Down, ScrollDir::Left, ScrollDir::Right] {
            assert!(c.mouse(MousePart::Arrow(d), MouseBody::Dark, 0x2EC4B6, 64).is_some());
            assert!(c.scroll_badge(d, true, 48).is_some() && c.scroll_badge(d, false, 48).is_some());
        }
        let (k1, _) = c.mouse(MousePart::Lines, MouseBody::Dark, 0, 64).unwrap();
        let (k2, _) = c.mouse(MousePart::Lines, MouseBody::Light, 0, 64).unwrap();
        assert_ne!(k1, k2, "texture keys differ per look");
        if std::env::var("KINORA_TEXT_PNG").is_ok() {
            // light mouse, left pressed, scrolling up; then a scroll badge, on a grey strip
            let (w, h) = (240usize, 120usize);
            let mut buf = vec![0u8; w * h * 4];
            fill_rrect(&mut buf, w, h, [0.0, 0.0, w as f32, h as f32], 0.0, 0x6A7A8A, 1.0);
            for (i, body) in [MouseBody::Light, MouseBody::Dark, MouseBody::Outline].into_iter().enumerate() {
                for (part, col) in [(MousePart::Fill, 0), (MousePart::Left, 0x8B6CFF), (MousePart::Wheel, 0x2EC4B6), (MousePart::Lines, 0), (MousePart::Arrow(ScrollDir::Up), 0x2EC4B6)] {
                    let (_, img) = c.mouse(part, body, col, 64).unwrap();
                    blit(&mut buf, w, h, &img, 4 + i as i32 * 60, 4);
                }
            }
            let (_, b) = c.scroll_badge(ScrollDir::Down, true, 48).unwrap();
            blit(&mut buf, w, h, &b, 186, 4);
            image::save_buffer(std::env::temp_dir().join("kinora-mouse.png"), &buf, w as u32, h as u32, image::ColorType::Rgba8).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn keycaps_are_wider_for_more_keys_and_counts() {
        let c = KeystrokeCache::new();
        let (_, one) = c.keycaps("Ctrl + S", 1, 30.0, KeyTheme::Dark).unwrap();
        let (_, three) = c.keycaps("Ctrl + Shift + S", 1, 30.0, KeyTheme::Dark).unwrap();
        let (_, rep) = c.keycaps("Ctrl + S", 3, 30.0, KeyTheme::Light).unwrap();
        assert!(three.width > one.width && rep.width > one.width, "{} {} {}", one.width, three.width, rep.width);
        assert_eq!(one.height, three.height);
        assert!(alpha_at(&one, 0.5, 0.5) > 150, "panel behind the keys");
        if std::env::var("KINORA_TEXT_PNG").is_ok() {
            let dir = std::env::temp_dir();
            image::save_buffer(dir.join("kinora-keycaps.png"), &three.rgba, three.width, three.height, image::ColorType::Rgba8).unwrap();
        }
    }
}
