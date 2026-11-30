//! Arabic text → bitmap with DirectWrite + Direct2D (WIC render target).
//!
//! GPUI 0.2.2 cannot lay out Arabic correctly (runs drawn left-to-right, letters unjoined) and
//! Quran text carries heavy tashkeel and Quranic annotation marks, so the view draws each ayah
//! as an image made here: right-to-left paragraph, wrapped to the column width, in a Quran font
//! when one is installed. Any thread (COM is initialised per thread; factories are cached per
//! thread). Output is **BGRA with straight alpha**, the layout GPUI's `RenderImage` expects.

use std::cell::RefCell;
use std::sync::OnceLock;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};

/// Fonts tried in order for Quran text.
pub const QURAN_FONTS: [&str; 9] = [
    "KFGQPC HAFS Uthmanic Script",
    "KFGQPC Uthmanic Script HAFS",
    "KFGQPC Uthman Taha Naskh",
    "Amiri Quran",
    "Amiri",
    "Scheherazade New",
    "Traditional Arabic",
    "Arabic Typesetting",
    "Segoe UI",
];

/// Paragraph alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    /// Start edge of the paragraph direction (right for RTL).
    Start,
    /// Centred.
    Center,
}

/// What to draw.
#[derive(Clone, Debug, PartialEq)]
pub struct Opts {
    /// Wrap width in physical pixels.
    pub width_px: u32,
    /// Font size in DIPs (logical px).
    pub size: f32,
    /// Window scale factor (physical px per DIP).
    pub scale: f32,
    /// Text colour `0xRRGGBB`.
    pub color: u32,
    /// Line height as a multiple of the size (Quran text wants ~2).
    pub line_height: f32,
    /// Right-to-left paragraph.
    pub rtl: bool,
    /// Alignment.
    pub align: Align,
    /// Font family (`None` = [`quran_font`]).
    pub family: Option<String>,
}

impl Default for Opts {
    fn default() -> Self {
        Opts { width_px: 600, size: 28.0, scale: 1.0, color: 0xecebf1, line_height: 2.0, rtl: true, align: Align::Start, family: None }
    }
}

/// A rendered text bitmap (BGRA, straight alpha, tightly cropped around the ink).
#[derive(Clone, Debug)]
pub struct TextImage {
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
    /// `width * height * 4` bytes, B G R A.
    pub bgra: Vec<u8>,
    /// Scale it was rendered at (logical size = pixels / scale).
    pub scale: f32,
    /// Lines laid out.
    pub lines: u32,
}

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

/// Is a font family installed?
pub fn font_installed(family: &str) -> bool {
    with_fx(|fx| unsafe {
        let mut fc: Option<IDWriteFontCollection> = None;
        fx.dw.GetSystemFontCollection(&mut fc, false).ok()?;
        let fc = fc?;
        let name = wide(family);
        let (mut idx, mut exists) = (0u32, BOOL(0));
        fc.FindFamilyName(PCWSTR(name.as_ptr()), &mut idx, &mut exists).ok()?;
        Some(exists.as_bool())
    })
    .unwrap_or(false)
}

/// The best installed Quran font (see [`QURAN_FONTS`]).
pub fn quran_font() -> &'static str {
    static F: OnceLock<&'static str> = OnceLock::new();
    F.get_or_init(|| QURAN_FONTS.iter().copied().find(|f| font_installed(f)).unwrap_or("Segoe UI"))
}

/// Does the chosen font need extra vertical room (KFGQPC fonts have tall marks)?
fn tall(font: &str) -> bool {
    font.starts_with("KFGQPC") || font.starts_with("Amiri")
}

/// Lay out and rasterise `text`. `None` when DirectWrite is unavailable or the text is empty.
pub fn render(text: &str, o: &Opts) -> Option<TextImage> {
    let text = text.trim();
    if text.is_empty() || o.width_px < 8 {
        return None;
    }
    let family = o.family.clone().unwrap_or_else(|| quran_font().to_owned());
    let scale = o.scale.clamp(0.5, 4.0);
    let max_w = o.width_px as f32 / scale;
    let lh = o.size * o.line_height.max(1.0) * if tall(&family) { 1.05 } else { 1.0 };
    with_fx(|fx| unsafe {
        let fam = wide(&family);
        let locale = wide(if o.rtl { "ar-sa" } else { "en-us" });
        let format = fx
            .dw
            .CreateTextFormat(
                PCWSTR(fam.as_ptr()),
                None,
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                o.size,
                PCWSTR(locale.as_ptr()),
            )
            .ok()?;
        let _ = format.SetReadingDirection(if o.rtl { DWRITE_READING_DIRECTION_RIGHT_TO_LEFT } else { DWRITE_READING_DIRECTION_LEFT_TO_RIGHT });
        let _ = format.SetTextAlignment(match o.align {
            Align::Start => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
        });
        let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
        let _ = format.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, lh, lh * 0.72);

        let w: Vec<u16> = text.encode_utf16().collect();
        let layout = fx.dw.CreateTextLayout(&w, &format, max_w, 100_000.0).ok()?;
        let mut tm = DWRITE_TEXT_METRICS::default();
        layout.GetMetrics(&mut tm).ok()?;
        let _ = layout.SetMaxHeight(tm.height.max(1.0));
        let om = layout.GetOverhangMetrics().unwrap_or_default();

        // Ink box in DIPs (layout box is 0..max_w × 0..tm.height; overhangs extend past it).
        let pad = 2.0;
        let left = (tm.left).min(-om.left) - pad;
        let right = (tm.left + tm.widthIncludingTrailingWhitespace).max(max_w + om.right) + pad;
        let left = left.max(-o.size);
        let right = right.min(max_w + o.size);
        let top = (-om.top).min(0.0) - pad;
        let bottom = (tm.height + om.bottom.max(0.0)) + pad;
        let (wd, hd) = ((right - left).max(1.0), (bottom - top).max(1.0));
        let (wpx, hpx) = ((wd * scale).ceil() as u32, (hd * scale).ceil() as u32);
        if wpx == 0 || hpx == 0 || wpx > 16_384 || hpx > 16_384 {
            return None;
        }

        let bmp = fx.wic.CreateBitmap(wpx, hpx, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad).ok()?;
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = fx.d2d.CreateWicBitmapRenderTarget(&bmp, &props).ok()?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        let white = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
        let brush = rt.CreateSolidColorBrush(&white, None).ok()?;
        rt.BeginDraw();
        rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
        rt.DrawTextLayout(
            windows_numerics::Vector2 { X: -left, Y: -top },
            &layout,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        rt.EndDraw(None, None).ok()?;
        drop(rt);

        let stride = wpx * 4;
        let mut px = vec![0u8; (stride * hpx) as usize];
        bmp.CopyPixels(std::ptr::null(), stride, &mut px).ok()?;
        // White premultiplied coverage → the text colour with straight alpha.
        let (r, g, b) = (((o.color >> 16) & 0xff) as u8, ((o.color >> 8) & 0xff) as u8, (o.color & 0xff) as u8);
        for p in px.as_chunks_mut::<4>().0 {
            let a = p[3];
            p[0] = b;
            p[1] = g;
            p[2] = r;
            p[3] = a;
        }
        Some(TextImage { width: wpx, height: hpx, bgra: px, scale, lines: tm.lineCount })
    })
}
