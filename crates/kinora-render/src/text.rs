//! Text overlays for the compositor: DirectWrite + Direct2D draw the text (Arabic shaped and laid
//! out right-to-left, mixed scripts, line wrapping) with its optional rounded box into an RGBA
//! [`Image`], cached by content and style. Preview and export both use [`TextCache`] through
//! `build_scene`, so a text looks the same in both.
//!
//! Any thread: COM and the factories live per thread.

use crate::Image;
use kinora_project::{HAlign, TextItem, TextStyle};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Mutex;

/// Font used for overlays (Latin, Arabic and Turkish letters).
pub const FONT: &str = "Segoe UI";

/// Paragraph direction of `s` (first strong character).
pub fn is_rtl(s: &str) -> bool {
    for c in s.chars() {
        let u = c as u32;
        if matches!(u, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC) {
            return true;
        }
        if c.is_alphabetic() {
            return false;
        }
    }
    false
}

/// Rendered text bitmaps, keyed by text + style + pixel size.
#[derive(Default)]
pub struct TextCache {
    cache: Mutex<HashMap<u64, Image>>,
}

fn key(text: &str, st: &TextStyle, px: f32, max_w: f32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    (px * 4.0).round().to_bits().hash(&mut h);
    (max_w.round() as u32).hash(&mut h);
    (st.color, st.bold, st.boxed, st.box_color, (st.box_opacity * 100.0).round() as u32, st.halign as u8).hash(&mut h);
    h.finish()
}

impl TextCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// The bitmap of `text` in `style` at `px` pixels, wrapped at `max_w` pixels, with its
    /// texture key for the renderer.
    pub fn get(&self, text: &str, style: &TextStyle, px: f32, max_w: f32) -> Option<(String, Image)> {
        let k = key(text, style, px, max_w);
        if let Some(i) = self.cache.lock().unwrap().get(&k) {
            return Some((format!("txt:{k:016x}"), i.clone()));
        }
        let img = render(text, style, px, max_w)?;
        let mut c = self.cache.lock().unwrap();
        if c.len() > 400 {
            c.clear();
        }
        c.insert(k, img.clone());
        Some((format!("txt:{k:016x}"), img))
    }

    /// Where `item` sits in a `w`×`h` output frame: (x, y, width, height) in pixels, plus the
    /// bitmap. Same placement for preview, export and the editor's hit testing.
    pub fn place(&self, item: &TextItem, w: u32, h: u32) -> Option<([f32; 4], String, Image)> {
        let (w, h) = (w as f32, h as f32);
        let m = w.min(h);
        let px = (item.style.size * m / 1080.0).max(6.0);
        let max_w = (w * 0.9).max(32.0);
        let (key, img) = self.get(&item.text, &item.style, px, max_w)?;
        let (iw, ih) = (img.width as f32, img.height as f32);
        let x = (item.style.x * w - iw * item.style.halign.frac()).clamp(0.0, (w - iw).max(0.0)).round();
        let y = (item.style.y * h - ih * item.style.valign.frac()).clamp(0.0, (h - ih).max(0.0)).round();
        Some(([x, y, iw, ih], key, img))
    }
}

/// Draw `text` as an RGBA image (straight alpha). `None` for blank text or without DirectWrite.
pub fn render(text: &str, style: &TextStyle, px: f32, max_w: f32) -> Option<Image> {
    #[cfg(windows)]
    {
        win::render(text, style, px, max_w)
    }
    #[cfg(not(windows))]
    {
        let _ = (text, style, px, max_w);
        None
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::RefCell;
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F};
    use windows::Win32::Graphics::Direct2D::*;
    use windows::Win32::Graphics::DirectWrite::*;
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

    struct Fx {
        dw: IDWriteFactory,
        d2d: ID2D1Factory,
        wic: IWICImagingFactory,
    }

    thread_local! {
        static FX: RefCell<Option<Fx>> = const { RefCell::new(None) };
    }

    fn with_fx<R>(f: impl FnOnce(&Fx) -> Option<R>) -> Option<R> {
        FX.with(|cell| {
            if cell.borrow().is_none() {
                // SAFETY: plain COM / factory creation for this thread.
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let dw = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).ok()?;
                    let d2d = D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok()?;
                    let wic = CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
                    *cell.borrow_mut() = Some(Fx { dw, d2d, wic });
                }
            }
            f(cell.borrow().as_ref()?)
        })
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn color_f(c: u32, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: ((c >> 16) & 0xff) as f32 / 255.0, g: ((c >> 8) & 0xff) as f32 / 255.0, b: (c & 0xff) as f32 / 255.0, a }
    }

    pub fn render(text: &str, st: &TextStyle, px: f32, max_w: f32) -> Option<Image> {
        let text = text.trim_end();
        if text.trim().is_empty() {
            return None;
        }
        let size = px.clamp(6.0, 400.0);
        let rtl = is_rtl(text);
        with_fx(|fx| unsafe {
            let fam = wide(FONT);
            let locale = wide(if rtl { "ar-sa" } else { "en-us" });
            let weight = if st.bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_SEMI_BOLD };
            let format = fx
                .dw
                .CreateTextFormat(PCWSTR(fam.as_ptr()), None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, PCWSTR(locale.as_ptr()))
                .ok()?;
            let _ = format.SetReadingDirection(if rtl { DWRITE_READING_DIRECTION_RIGHT_TO_LEFT } else { DWRITE_READING_DIRECTION_LEFT_TO_RIGHT });
            // Physical alignment of the lines inside the box (leading = right for RTL text).
            let align = match (st.halign, rtl) {
                (HAlign::Center, _) => DWRITE_TEXT_ALIGNMENT_CENTER,
                (HAlign::Left, false) | (HAlign::Right, true) => DWRITE_TEXT_ALIGNMENT_LEADING,
                _ => DWRITE_TEXT_ALIGNMENT_TRAILING,
            };
            let _ = format.SetTextAlignment(align);
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
            let pad_x = (size * 0.45).ceil();
            let pad_y = (size * 0.2).ceil();
            let wrap_w = (max_w - pad_x * 2.0).max(size * 2.0);
            let w: Vec<u16> = text.encode_utf16().collect();
            let layout = fx.dw.CreateTextLayout(&w, &format, wrap_w, 8192.0).ok()?;
            let mut tm = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut tm).ok()?;
            // Shrink the layout box to the widest line so the alignment works inside it.
            let tight = tm.width.ceil().max(1.0) + 1.0;
            let _ = layout.SetMaxWidth(tight.min(wrap_w));
            layout.GetMetrics(&mut tm).ok()?;
            let shadow = if st.boxed { 0.0 } else { (size / 18.0).clamp(1.0, 4.0) };
            let lw = tight.min(wrap_w);
            let wd = lw + pad_x * 2.0 + shadow;
            let hd = tm.height.max(1.0) + pad_y * 2.0 + shadow;
            let (wpx, hpx) = (wd.ceil() as u32, hd.ceil() as u32);
            if wpx > 8192 || hpx > 8192 {
                return None;
            }
            let bmp = fx.wic.CreateBitmap(wpx, hpx, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).ok()?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt = fx.d2d.CreateWicBitmapRenderTarget(&bmp, &props).ok()?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt.CreateSolidColorBrush(&color_f(st.color, 1.0), None).ok()?;
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            if st.boxed && st.box_opacity > 0.001 {
                let bb = rt.CreateSolidColorBrush(&color_f(st.box_color, st.box_opacity.clamp(0.0, 1.0)), None).ok()?;
                let r = (size * 0.28).min(hd / 2.0);
                let rr = D2D1_ROUNDED_RECT { rect: D2D_RECT_F { left: 0.0, top: 0.0, right: wd, bottom: hd }, radiusX: r, radiusY: r };
                rt.FillRoundedRectangle(&rr, &bb);
            }
            let ox = pad_x - tm.left;
            let oy = pad_y - tm.top;
            if shadow > 0.0 {
                let light = {
                    let (r, g, b) = ((st.color >> 16) & 0xff, (st.color >> 8) & 0xff, st.color & 0xff);
                    0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32 > 128.0
                };
                let sb = rt.CreateSolidColorBrush(&color_f(if light { 0x000000 } else { 0xffffff }, 0.6), None).ok()?;
                rt.DrawTextLayout(windows_numerics::Vector2 { X: ox + shadow, Y: oy + shadow }, &layout, &sb, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
            rt.DrawTextLayout(windows_numerics::Vector2 { X: ox, Y: oy }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            rt.EndDraw(None, None).ok()?;
            drop(rt);
            let stride = wpx * 4;
            let mut px = vec![0u8; (stride * hpx) as usize];
            bmp.CopyPixels(std::ptr::null(), stride, &mut px).ok()?;
            // Premultiplied BGRA -> straight RGBA.
            for p in px.chunks_exact_mut(4) {
                let a = p[3] as u32;
                if a > 0 && a < 255 {
                    for c in p.iter_mut().take(3) {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
                p.swap(0, 2);
            }
            Some(Image::new(wpx, hpx, px))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction() {
        assert!(is_rtl("مرحبا Kinora"));
        assert!(!is_rtl("Kinora مرحبا"));
    }

    #[cfg(windows)]
    #[test]
    fn renders_arabic_and_latin_with_box() {
        let st = TextStyle::captions();
        let a = render("مرحبا بكم\nسطر ثانٍ", &st, 40.0, 1000.0).expect("arabic");
        let b = render("Hello world", &st, 40.0, 1000.0).expect("latin");
        assert!(a.width > 60 && a.height > 80, "{}x{}", a.width, a.height);
        assert!(b.width > 100);
        // box corners transparent (rounded), box middle dark and opaque-ish, text white somewhere
        let px = |img: &Image, x: u32, y: u32| {
            let i = ((y * img.width + x) * 4) as usize;
            [img.rgba[i], img.rgba[i + 1], img.rgba[i + 2], img.rgba[i + 3]]
        };
        assert!(px(&b, 0, 0)[3] < 40);
        assert!(px(&b, 4, b.height / 2)[3] > 120);
        assert!(b.rgba.chunks_exact(4).any(|p| p[0] > 230 && p[1] > 230 && p[3] > 230));
        // wrapping: a narrow max width makes it taller
        let long = "one two three four five six seven eight nine ten";
        let wide = render(long, &st, 40.0, 4000.0).unwrap();
        let narrow = render(long, &st, 40.0, 400.0).unwrap();
        assert!(narrow.height > wide.height && narrow.width <= 400);
        assert!(render("  ", &st, 40.0, 400.0).is_none());
        if std::env::var("KINORA_TEXT_PNG").is_ok() {
            let dir = std::env::temp_dir();
            image::save_buffer(dir.join("kinora-text-ar.png"), &a.rgba, a.width, a.height, image::ColorType::Rgba8).unwrap();
        }
    }

    #[test]
    fn placement_respects_anchor() {
        let c = TextCache::new();
        let mut item = TextItem { id: 1, start: 0.0, end: 1.0, text: "Hi".into(), style: TextStyle::captions(), caption: false };
        if let Some((r, _, _)) = c.place(&item, 1920, 1080) {
            assert!((r[0] + r[2] / 2.0 - 960.0).abs() <= 1.0);
            assert!((r[1] + r[3] - 1080.0 * 0.92).abs() <= 1.0);
            item.style.place(HAlign::Left, kinora_project::VAlign::Top);
            let (r2, _, _) = c.place(&item, 1920, 1080).unwrap();
            assert_eq!((r2[0], r2[1]), ((1920.0f32 * 0.05).round(), (1080.0f32 * 0.07).round()));
        }
    }
}
