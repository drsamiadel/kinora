//! Text stamps for the editor's Text tool: DirectWrite + Direct2D on a WIC bitmap, so Arabic is
//! shaped and laid out right-to-left correctly (GPUI 0.2.2 cannot). Output is a tightly sized
//! straight-alpha BGRA [`Image`] with a soft shadow, ready for [`crate::annotate::Shape::Text`].
//! Any thread (COM and factories per thread).

use crate::annotate::Image;

/// Font used for stamps (has Arabic, Latin and Turkish letters).
pub const FONT: &str = "Segoe UI";

/// Is the paragraph direction of `s` right-to-left (first strong character)?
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

/// Render `text` (may contain `\n`) at `size_px` image pixels in `color` (`0xRRGGBB`).
/// `None` for empty text or when DirectWrite is unavailable.
#[cfg(windows)]
pub fn render(text: &str, size_px: f32, color: u32) -> Option<Image> {
    win::render(text, size_px, color)
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::cell::RefCell;
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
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

    pub fn render(text: &str, size_px: f32, color: u32) -> Option<Image> {
        let text = text.trim_end();
        if text.trim().is_empty() {
            return None;
        }
        let size = size_px.clamp(6.0, 400.0);
        let rtl = is_rtl(text);
        with_fx(|fx| unsafe {
            let fam = wide(FONT);
            let locale = wide(if rtl { "ar-sa" } else { "en-us" });
            let format = fx
                .dw
                .CreateTextFormat(PCWSTR(fam.as_ptr()), None, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, PCWSTR(locale.as_ptr()))
                .ok()?;
            let _ = format.SetReadingDirection(if rtl { DWRITE_READING_DIRECTION_RIGHT_TO_LEFT } else { DWRITE_READING_DIRECTION_LEFT_TO_RIGHT });
            let _ = format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let w: Vec<u16> = text.encode_utf16().collect();
            let max_w = 8192.0f32;
            let layout = fx.dw.CreateTextLayout(&w, &format, max_w, 8192.0).ok()?;
            let mut tm = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut tm).ok()?;
            let pad = (size * 0.12).ceil().max(2.0);
            let shadow = (size / 18.0).clamp(1.0, 4.0);
            let wd = tm.widthIncludingTrailingWhitespace.max(1.0) + pad * 2.0 + shadow;
            let hd = tm.height.max(1.0) + pad * 2.0 + shadow;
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
            // Dark text gets a light halo, light text a dark shadow: readable on any screenshot.
            let light = {
                let (r, g, b) = ((color >> 16) & 0xff, (color >> 8) & 0xff, color & 0xff);
                0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32 > 128.0
            };
            let shadow_brush = rt.CreateSolidColorBrush(&color_f(if light { 0x000000 } else { 0xffffff }, 0.55), None).ok()?;
            let brush = rt.CreateSolidColorBrush(&color_f(color, 1.0), None).ok()?;
            // The layout box is max_w wide: RTL text sits at its right edge (tm.left says where).
            let ox = pad - tm.left;
            let oy = pad - tm.top;
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            rt.DrawTextLayout(windows_numerics::Vector2 { X: ox + shadow, Y: oy + shadow }, &layout, &shadow_brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            rt.DrawTextLayout(windows_numerics::Vector2 { X: ox, Y: oy }, &layout, &brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            rt.EndDraw(None, None).ok()?;
            drop(rt);
            let stride = wpx * 4;
            let mut px = vec![0u8; (stride * hpx) as usize];
            bmp.CopyPixels(std::ptr::null(), stride, &mut px).ok()?;
            // Premultiplied → straight alpha.
            for p in px.as_chunks_mut::<4>().0 {
                let a = p[3] as u32;
                if a > 0 && a < 255 {
                    for c in p.iter_mut().take(3) {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
            Image::from_bgra(wpx, hpx, px)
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
        assert!(is_rtl("2026 مرحبا"));
        assert!(!is_rtl("123"));
    }

    #[cfg(windows)]
    #[test]
    fn renders_arabic_and_latin() {
        let a = render("مرحبا", 28.0, 0xff0000).expect("arabic");
        let b = render("Hello", 28.0, 0xff0000).expect("latin");
        assert!(a.w > 20 && a.h > 20 && b.w > 20);
        assert!(a.px.as_chunks::<4>().0.iter().any(|p| p[3] == 255 && p[2] > 200 && p[1] < 60));
        assert!(render("   ", 20.0, 0).is_none());
    }
}
