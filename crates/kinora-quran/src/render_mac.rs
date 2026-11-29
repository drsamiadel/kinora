//! Arabic text → bitmap with CoreText (macOS version of `render.rs`).
//!
//! Same contract as the DirectWrite renderer: right-to-left paragraph wrapped to the column width,
//! in a Quran font when one is installed, line height `size × line_height`. Output is **BGRA with
//! straight alpha**, the layout GPUI's `RenderImage` expects, cropped vertically to the ink.
//! CoreText shapes Arabic (joining, tashkeel, Quranic marks) itself. Any thread.

#![allow(non_upper_case_globals, non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

/// Fonts tried in order for Quran text (the Windows list, then fonts that ship with macOS).
pub const QURAN_FONTS: [&str; 9] = [
    "KFGQPC HAFS Uthmanic Script",
    "KFGQPC Uthmanic Script HAFS",
    "KFGQPC Uthman Taha Naskh",
    "Amiri Quran",
    "Amiri",
    "Scheherazade New",
    "Al Bayan",
    "Geeza Pro",
    "Damascus",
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
    /// Font size in logical px.
    pub size: f32,
    /// Window scale factor (physical px per logical px).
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

/// A rendered text bitmap (BGRA, straight alpha).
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

// ---- CoreFoundation / CoreGraphics / CoreText FFI ------------------------------------------------

type CFTypeRef = *const c_void;
type CFIndex = isize;

#[repr(C)]
#[derive(Clone, Copy)]
struct CFRange {
    location: CFIndex,
    length: CFIndex,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[repr(C)]
struct CTParagraphStyleSetting {
    spec: u32,
    value_size: usize,
    value: *const c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFStringCreateWithBytes(alloc: CFTypeRef, bytes: *const u8, len: CFIndex, encoding: u32, external: u8) -> CFTypeRef;
    fn CFStringGetLength(s: CFTypeRef) -> CFIndex;
    fn CFStringGetCString(s: CFTypeRef, buf: *mut u8, size: CFIndex, encoding: u32) -> u8;
    fn CFDictionaryCreate(alloc: CFTypeRef, keys: *const CFTypeRef, values: *const CFTypeRef, n: CFIndex, kcb: *const c_void, vcb: *const c_void) -> CFTypeRef;
    fn CFAttributedStringCreate(alloc: CFTypeRef, s: CFTypeRef, attrs: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(a: CFTypeRef) -> CFIndex;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGColorSpaceCreateWithName(name: CFTypeRef) -> CFTypeRef;
    static kCGColorSpaceSRGB: CFTypeRef;
    fn CGColorCreateSRGB(r: f64, g: f64, b: f64, a: f64) -> CFTypeRef;
    fn CGBitmapContextCreate(data: *mut c_void, w: usize, h: usize, bpc: usize, bpr: usize, cs: CFTypeRef, info: u32) -> CFTypeRef;
    fn CGBitmapContextGetData(ctx: CFTypeRef) -> *mut u8;
    fn CGBitmapContextGetBytesPerRow(ctx: CFTypeRef) -> usize;
    fn CGContextSetShouldAntialias(ctx: CFTypeRef, v: bool);
    fn CGContextSetShouldSmoothFonts(ctx: CFTypeRef, v: bool);
    fn CGPathCreateWithRect(rect: CGRect, transform: *const c_void) -> CFTypeRef;
}

#[link(name = "CoreText", kind = "framework")]
extern "C" {
    static kCTFontAttributeName: CFTypeRef;
    static kCTForegroundColorAttributeName: CFTypeRef;
    static kCTParagraphStyleAttributeName: CFTypeRef;
    fn CTFontCreateWithName(name: CFTypeRef, size: f64, matrix: *const c_void) -> CFTypeRef;
    fn CTFontCopyFamilyName(font: CFTypeRef) -> CFTypeRef;
    fn CTParagraphStyleCreate(settings: *const CTParagraphStyleSetting, n: usize) -> CFTypeRef;
    fn CTFramesetterCreateWithAttributedString(s: CFTypeRef) -> CFTypeRef;
    fn CTFramesetterSuggestFrameSizeWithConstraints(fs: CFTypeRef, range: CFRange, attrs: CFTypeRef, constraints: CGSize, fit: *mut CFRange) -> CGSize;
    fn CTFramesetterCreateFrame(fs: CFTypeRef, range: CFRange, path: CFTypeRef, attrs: CFTypeRef) -> CFTypeRef;
    fn CTFrameGetLines(frame: CFTypeRef) -> CFTypeRef;
    fn CTFrameDraw(frame: CFTypeRef, ctx: CFTypeRef);
}

const UTF8: u32 = 0x0800_0100;
// CTParagraphStyleSpecifier
const SPEC_ALIGNMENT: u32 = 0;
const SPEC_MIN_LINE_HEIGHT: u32 = 8;
const SPEC_MAX_LINE_HEIGHT: u32 = 9;
const SPEC_BASE_WRITING_DIRECTION: u32 = 13;
// kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little = BGRA, premultiplied.
const BITMAP_BGRA_PREMUL: u32 = 2 | (2 << 12);

/// Owned CF object, released on drop.
struct Cf(CFTypeRef);
impl Cf {
    fn new(p: CFTypeRef) -> Option<Cf> {
        (!p.is_null()).then_some(Cf(p))
    }
}
impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

fn cfstr(s: &str) -> Option<Cf> {
    Cf::new(unsafe { CFStringCreateWithBytes(std::ptr::null(), s.as_ptr(), s.len() as CFIndex, UTF8, 0) })
}

fn to_string(s: CFTypeRef) -> String {
    unsafe {
        let n = CFStringGetLength(s).max(0) as usize;
        let mut buf = vec![0u8; n * 4 + 1];
        if CFStringGetCString(s, buf.as_mut_ptr(), buf.len() as CFIndex, UTF8) == 0 {
            return String::new();
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8_lossy(&buf[..end]).into_owned()
    }
}

/// Is a font family installed? (CoreText substitutes a fallback for unknown names.)
pub fn font_installed(family: &str) -> bool {
    let Some(name) = cfstr(family) else { return false };
    unsafe {
        let Some(font) = Cf::new(CTFontCreateWithName(name.0, 12.0, std::ptr::null())) else { return false };
        let Some(fam) = Cf::new(CTFontCopyFamilyName(font.0)) else { return false };
        to_string(fam.0).eq_ignore_ascii_case(family)
    }
}

/// The best installed Quran font (see [`QURAN_FONTS`]).
pub fn quran_font() -> &'static str {
    static F: OnceLock<&'static str> = OnceLock::new();
    F.get_or_init(|| QURAN_FONTS.iter().copied().find(|f| font_installed(f)).unwrap_or("Geeza Pro"))
}

/// Does the chosen font need extra vertical room (KFGQPC fonts have tall marks)?
fn tall(font: &str) -> bool {
    font.starts_with("KFGQPC") || font.starts_with("Amiri")
}

/// Lay out and rasterise `text`. `None` when the text is empty or CoreText fails.
pub fn render(text: &str, o: &Opts) -> Option<TextImage> {
    let text = text.trim();
    if text.is_empty() || o.width_px < 8 {
        return None;
    }
    let family = o.family.clone().unwrap_or_else(|| quran_font().to_owned());
    let scale = o.scale.clamp(0.5, 4.0) as f64;
    let size = o.size as f64 * scale;
    let lh = size * o.line_height.max(1.0) as f64 * if tall(&family) { 1.05 } else { 1.0 };
    let pad = (4.0 * scale).ceil();
    let wrap_w = o.width_px as f64;

    unsafe {
        let fam = cfstr(&family)?;
        let font = Cf::new(CTFontCreateWithName(fam.0, size, std::ptr::null()))?;
        let (r, g, b) = (((o.color >> 16) & 0xff) as f64 / 255.0, ((o.color >> 8) & 0xff) as f64 / 255.0, (o.color & 0xff) as f64 / 255.0);
        let color = Cf::new(CGColorCreateSRGB(r, g, b, 1.0))?;
        let align: u8 = match (o.align, o.rtl) {
            (Align::Center, _) => 2,
            (Align::Start, true) => 1,
            (Align::Start, false) => 0,
        };
        let dir: i8 = if o.rtl { 1 } else { 0 };
        let settings = [
            CTParagraphStyleSetting { spec: SPEC_ALIGNMENT, value_size: 1, value: &align as *const u8 as *const c_void },
            CTParagraphStyleSetting { spec: SPEC_BASE_WRITING_DIRECTION, value_size: 1, value: &dir as *const i8 as *const c_void },
            CTParagraphStyleSetting { spec: SPEC_MIN_LINE_HEIGHT, value_size: 8, value: &lh as *const f64 as *const c_void },
            CTParagraphStyleSetting { spec: SPEC_MAX_LINE_HEIGHT, value_size: 8, value: &lh as *const f64 as *const c_void },
        ];
        let para = Cf::new(CTParagraphStyleCreate(settings.as_ptr(), settings.len()))?;
        let keys = [kCTFontAttributeName, kCTForegroundColorAttributeName, kCTParagraphStyleAttributeName];
        let vals = [font.0, color.0, para.0];
        let attrs = Cf::new(CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            3,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        ))?;
        let s = cfstr(text)?;
        let astr = Cf::new(CFAttributedStringCreate(std::ptr::null(), s.0, attrs.0))?;
        let fs = Cf::new(CTFramesetterCreateWithAttributedString(astr.0))?;
        let all = CFRange { location: 0, length: 0 };
        let mut fit = all;
        let sz = CTFramesetterSuggestFrameSizeWithConstraints(fs.0, all, std::ptr::null(), CGSize { width: wrap_w, height: 1e7 }, &mut fit);
        // Room for marks above the first line and below the last (CoreText's box hugs the lines).
        let extra = (size * 0.6).ceil();
        let wpx = (wrap_w + 2.0 * pad).ceil() as usize;
        let hpx = (sz.height.ceil() + 2.0 * (pad + extra)) as usize;
        if wpx == 0 || hpx == 0 || wpx > 16_384 || hpx > 16_384 {
            return None;
        }
        let cs = Cf::new(CGColorSpaceCreateWithName(kCGColorSpaceSRGB))?;
        let ctx = Cf::new(CGBitmapContextCreate(std::ptr::null_mut(), wpx, hpx, 8, 0, cs.0, BITMAP_BGRA_PREMUL))?;
        CGContextSetShouldAntialias(ctx.0, true);
        CGContextSetShouldSmoothFonts(ctx.0, false);
        // CoreText's origin is bottom-left: the frame sits between the paddings.
        let rect = CGRect { origin: CGPoint { x: pad, y: pad + extra }, size: CGSize { width: wrap_w, height: sz.height.ceil() } };
        let path = Cf::new(CGPathCreateWithRect(rect, std::ptr::null()))?;
        let frame = Cf::new(CTFramesetterCreateFrame(fs.0, all, path.0, std::ptr::null()))?;
        CTFrameDraw(frame.0, ctx.0);
        let lines = CFArrayGetCount(CTFrameGetLines(frame.0)).max(0) as u32;

        // Copy out (rows top-down), un-premultiply, crop to the ink vertically.
        let data = CGBitmapContextGetData(ctx.0);
        if data.is_null() {
            return None;
        }
        let bpr = CGBitmapContextGetBytesPerRow(ctx.0);
        let src = std::slice::from_raw_parts(data, bpr * hpx);
        let ink = |y: usize| src[y * bpr..y * bpr + wpx * 4].chunks_exact(4).any(|p| p[3] != 0);
        let top = (0..hpx).find(|&y| ink(y)).unwrap_or(0).saturating_sub(pad as usize);
        let bottom = ((0..hpx).rev().find(|&y| ink(y)).unwrap_or(hpx - 1) + pad as usize + 1).min(hpx);
        let h = bottom.saturating_sub(top).max(1);
        let mut bgra = Vec::with_capacity(wpx * h * 4);
        for y in top..top + h {
            for p in src[y * bpr..y * bpr + wpx * 4].chunks_exact(4) {
                let a = p[3] as u32;
                if a == 0 {
                    bgra.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let un = |c: u8| ((c as u32 * 255 + a / 2) / a).min(255) as u8;
                    bgra.extend_from_slice(&[un(p[0]), un(p[1]), un(p[2]), p[3]]);
                }
            }
        }
        Some(TextImage { width: wpx as u32, height: h as u32, bgra, scale: scale as f32, lines })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_arabic() {
        let img = render("بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ", &Opts { width_px: 400, scale: 2.0, ..Default::default() }).expect("image");
        assert_eq!(img.bgra.len(), (img.width * img.height * 4) as usize);
        assert!(img.lines >= 1);
        assert!(img.bgra.chunks_exact(4).any(|p| p[3] > 0), "some ink");
        assert!(!quran_font().is_empty());
    }
}
