//! CPU-rendered overlays (keyboard shortcut pills; keycaps, mouse graphic and scroll badge in
//! [`fx`]).

use crate::Image;
use std::collections::HashMap;
use std::sync::Mutex;

#[path = "overlay_fx.rs"]
mod fx;
pub use fx::*;

pub struct KeystrokeCache {
    font: Option<fontdue::Font>,
    cache: Mutex<HashMap<(String, u32), Image>>,
}

fn load_font() -> Option<fontdue::Font> {
    let candidates: &[&str] = if cfg!(windows) {
        &["C:\\Windows\\Fonts\\segoeuib.ttf", "C:\\Windows\\Fonts\\segoeui.ttf", "C:\\Windows\\Fonts\\arial.ttf"]
    } else if cfg!(target_os = "macos") {
        &["/System/Library/Fonts/SFNS.ttf", "/System/Library/Fonts/Supplemental/Arial Bold.ttf", "/Library/Fonts/Arial.ttf"]
    } else {
        &["/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"]
    };
    for c in candidates {
        if let Ok(bytes) = std::fs::read(c) {
            if let Ok(f) = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()) {
                return Some(f);
            }
        }
    }
    None
}

impl Default for KeystrokeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl KeystrokeCache {
    pub fn new() -> Self {
        Self { font: load_font(), cache: Mutex::new(HashMap::new()) }
    }

    pub fn get(&self, label: &str, px: f32) -> Option<Image> {
        let key = (label.to_string(), px as u32);
        if let Some(i) = self.cache.lock().unwrap().get(&key) {
            return Some(i.clone());
        }
        let img = self.render(label, px)?;
        self.cache.lock().unwrap().insert(key, img.clone());
        Some(img)
    }

    fn render(&self, label: &str, px: f32) -> Option<Image> {
        let font = self.font.as_ref()?;
        let glyphs: Vec<(fontdue::Metrics, Vec<u8>)> = label.chars().map(|c| font.rasterize(c, px)).collect();
        let text_w: f32 = glyphs.iter().map(|(m, _)| m.advance_width).sum();
        let lm = font.horizontal_line_metrics(px)?;
        let h = (px * 2.0).ceil() as usize;
        let padx = px * 0.9;
        let w = (text_w + padx * 2.0).ceil() as usize;
        let mut buf = vec![0u8; w * h * 4];
        // pill
        let r = h as f32 / 2.0;
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let cx = fx.clamp(r, w as f32 - r);
                let d = ((fx - cx).powi(2) + (fy - r).powi(2)).sqrt() - r;
                let a = (0.5 - d).clamp(0.0, 1.0);
                let i = (y * w + x) * 4;
                buf[i] = 22;
                buf[i + 1] = 22;
                buf[i + 2] = 28;
                buf[i + 3] = (a * 215.0) as u8;
            }
        }
        // text (white), vertically centered on the line box
        let text_h = lm.ascent - lm.descent;
        let baseline = (h as f32 - text_h) / 2.0 + lm.ascent;
        let mut pen = padx;
        for (m, cov) in &glyphs {
            let gx = (pen + m.xmin as f32).round() as i32;
            let gy = (baseline - m.height as f32 - m.ymin as f32).round() as i32;
            for yy in 0..m.height {
                for xx in 0..m.width {
                    let c = cov[yy * m.width + xx] as f32 / 255.0;
                    if c <= 0.0 {
                        continue;
                    }
                    let (px_, py_) = (gx + xx as i32, gy + yy as i32);
                    if px_ < 0 || py_ < 0 || px_ >= w as i32 || py_ >= h as i32 {
                        continue;
                    }
                    let i = (py_ as usize * w + px_ as usize) * 4;
                    let ba = buf[i + 3] as f32 / 255.0;
                    let oa = c + ba * (1.0 - c);
                    for k in 0..3 {
                        let bc = buf[i + k] as f32 / 255.0;
                        let v = (1.0 * c + bc * ba * (1.0 - c)) / oa.max(1e-4);
                        buf[i + k] = (v * 255.0).round() as u8;
                    }
                    buf[i + 3] = (oa * 255.0).round() as u8;
                }
            }
            pen += m.advance_width;
        }
        Some(Image::new(w as u32, h as u32, buf))
    }
}
