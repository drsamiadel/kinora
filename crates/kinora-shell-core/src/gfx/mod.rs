//! Drawing for the few non-GPUI surfaces Kinora has: the notch (the pill at the top
//! centre — interactive, keyboard when activated) and small top-most overlays (Game Mode HUD,
//! mic-mute indicator, screen-edge entrance effect). Everything here runs on the shell thread,
//! except [`theme`] which is readable anywhere.
//!
//! * [`Surface`] — layered per-pixel-alpha popup drawn with Direct2D (see [`surface`]).
//! * [`Theme`] / [`theme`] — light/dark + accent colours (follows Windows or `general.theme`).
//! * [`TextStyle`], [`measure`], [`icon_font`] — DirectWrite text.
//! * [`Spring`], [`ease_out_cubic`], [`ease_in_out_cubic`], [`lerp`] — motion.
//! * [`monitors`], [`monitor_at`], [`primary`], [`dpi_scale_for`] — multi-monitor helpers.
//! * [`wave`] — the soft edge wave ("Kinora can help", shared with Game Mode's intro).
//!
//! Coordinates inside `paint()` are DIPs (1 DIP = 1 px at 100 %); window bounds are physical
//! screen pixels. Convert with [`SurfaceCtx::scale`].

use std::cell::RefCell;
use std::collections::HashMap;

use windows::core::{Result, BOOL, PCWSTR};
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{D2D1CreateFactory, ID2D1Factory, D2D1_FACTORY_TYPE_SINGLE_THREADED};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, HDC, HMONITOR, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Graphics::Imaging::{CLSID_WICImagingFactory, IWICImagingFactory};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use parking_lot::RwLock;
use std::sync::LazyLock;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use crate::{i18n, settings, util};

pub mod surface;
pub mod wave;
pub use surface::{Canvas, MouseButton, Surface, SurfaceCtx, SurfaceHandler, WeakSurface};

// ---- colours & rects ------------------------------------------------------------------------

/// Straight-alpha RGBA colour, components 0..1.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Color {
    /// Red.
    pub r: f32,
    /// Green.
    pub g: f32,
    /// Blue.
    pub b: f32,
    /// Alpha.
    pub a: f32,
}

impl Color {
    /// Same colour with alpha multiplied by `k`.
    pub fn fade(self, k: f32) -> Color {
        Color { a: self.a * k, ..self }
    }
    /// Same colour with alpha `a`.
    pub fn with_alpha(self, a: f32) -> Color {
        Color { a, ..self }
    }
    /// Direct2D colour.
    pub fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.r, g: self.g, b: self.b, a: self.a }
    }
}

/// `rgba(0xRRGGBB, alpha)`.
pub fn rgba(rgb: u32, a: f32) -> Color {
    Color {
        r: ((rgb >> 16) & 255) as f32 / 255.0,
        g: ((rgb >> 8) & 255) as f32 / 255.0,
        b: (rgb & 255) as f32 / 255.0,
        a,
    }
}

/// The Windows accent colour (`util::accent_color`) as a [`Color`].
pub fn accent() -> Color {
    rgba(util::accent_color(), 1.0)
}

// ---- theme ------------------------------------------------------------------------------------

/// Light/dark palette + accent. Follows Windows unless `"general.theme"` is 1 (light) or
/// 2 (dark). Refreshed automatically before the `"theme"` event; read with [`theme`] (any thread).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// Dark mode?
    pub dark: bool,
    /// Solid panel background.
    pub background: Color,
    /// Slightly raised background (rows, chips).
    pub raised: Color,
    /// Hairline border.
    pub stroke: Color,
    /// Primary text.
    pub text: Color,
    /// Secondary text.
    pub text_dim: Color,
    /// Tertiary / disabled text.
    pub text_faint: Color,
    /// Hover overlay.
    pub hover: Color,
    /// Pressed overlay.
    pub pressed: Color,
    /// Windows accent colour.
    pub accent: Color,
    /// Readable text on top of `accent`.
    pub accent_text: Color,
    /// Shadow colour.
    pub shadow: Color,
}

impl Theme {
    /// Compute the palette for `dark` with accent `0xRRGGBB`.
    pub fn new(dark: bool, accent_rgb: u32) -> Theme {
        let accent = rgba(accent_rgb, 1.0);
        let lum = 0.299 * accent.r + 0.587 * accent.g + 0.114 * accent.b;
        let accent_text = if lum > 0.6 { rgba(0x000000, 1.0) } else { rgba(0xFFFFFF, 1.0) };
        if dark {
            Theme {
                dark,
                background: rgba(0x1C1C1E, 1.0),
                raised: rgba(0x2C2C2E, 1.0),
                stroke: rgba(0xFFFFFF, 0.12),
                text: rgba(0xFFFFFF, 0.96),
                text_dim: rgba(0xFFFFFF, 0.66),
                text_faint: rgba(0xFFFFFF, 0.40),
                hover: rgba(0xFFFFFF, 0.10),
                pressed: rgba(0xFFFFFF, 0.18),
                accent,
                accent_text,
                shadow: rgba(0x000000, 0.35),
            }
        } else {
            Theme {
                dark,
                background: rgba(0xF7F7F9, 1.0),
                raised: rgba(0xFFFFFF, 1.0),
                stroke: rgba(0x000000, 0.10),
                text: rgba(0x000000, 0.90),
                text_dim: rgba(0x000000, 0.60),
                text_faint: rgba(0x000000, 0.38),
                hover: rgba(0x000000, 0.06),
                pressed: rgba(0x000000, 0.12),
                accent,
                accent_text,
                shadow: rgba(0x000000, 0.18),
            }
        }
    }
}

static THEME: LazyLock<RwLock<Theme>> = LazyLock::new(|| RwLock::new(compute_theme()));

fn compute_theme() -> Theme {
    let dark = match settings::get_int("general.theme", 0) {
        1 => false,
        2 => true,
        _ => util::system_dark(),
    };
    Theme::new(dark, util::accent_color())
}

/// Current palette (any thread).
pub fn theme() -> Theme {
    *THEME.read()
}

/// Recompute the palette (the runtime does this before emitting `"theme"`).
pub fn refresh_theme() {
    let t = compute_theme();
    *THEME.write() = t;
}

/// DIP rectangle from position and size.
pub fn xywh(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

/// DIP rectangle from edges.
pub fn rect(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F { left, top, right, bottom }
}

/// Shrink (`d > 0`) or grow (`d < 0`) a rectangle on every side.
pub fn inset(r: D2D_RECT_F, d: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left + d, top: r.top + d, right: r.right - d, bottom: r.bottom - d }
}

// ---- factories (thread-local) ----------------------------------------------------------------

struct Factories {
    d2d: Option<ID2D1Factory>,
    dw: Option<IDWriteFactory>,
    wic: Option<IWICImagingFactory>,
    icon_font: Option<&'static str>,
    formats: HashMap<FormatKey, IDWriteTextFormat>,
}

thread_local! {
    static F: RefCell<Factories> = RefCell::new(Factories { d2d: None, dw: None, wic: None, icon_font: None, formats: HashMap::new() });
}

/// The calling thread's Direct2D factory (single-threaded; created on first use).
pub fn d2d() -> Result<ID2D1Factory> {
    F.with(|f| {
        let mut f = f.borrow_mut();
        if f.d2d.is_none() {
            f.d2d = Some(unsafe { D2D1CreateFactory::<ID2D1Factory>(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? });
        }
        Ok(f.d2d.clone().unwrap())
    })
}

/// The shared DirectWrite factory (created on first use).
pub fn dwrite() -> Result<IDWriteFactory> {
    F.with(|f| {
        let mut f = f.borrow_mut();
        if f.dw.is_none() {
            f.dw = Some(unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)? });
        }
        Ok(f.dw.clone().unwrap())
    })
}

/// The calling thread's WIC imaging factory (needs COM on the thread; created on first use).
pub fn wic() -> Result<IWICImagingFactory> {
    F.with(|f| {
        let mut f = f.borrow_mut();
        if f.wic.is_none() {
            f.wic = Some(unsafe { CoCreateInstance::<_, IWICImagingFactory>(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? });
        }
        Ok(f.wic.clone().unwrap())
    })
}

/// Drop this thread's factories and caches (the runtime calls it when the shell thread ends).
pub fn release_thread_resources() {
    let _ = F.try_with(|f| {
        if let Ok(mut f) = f.try_borrow_mut() {
            f.formats.clear();
            f.d2d = None;
            f.dw = None;
            f.wic = None;
        }
    });
}

/// Icon font available on this system: `"Segoe Fluent Icons"` (Windows 11) or
/// `"Segoe MDL2 Assets"`.
pub fn icon_font() -> &'static str {
    if let Some(f) = F.with(|f| f.borrow().icon_font) {
        return f;
    }
    let mut font = "Segoe MDL2 Assets";
    if let Ok(dw) = dwrite() {
        let mut fc: Option<IDWriteFontCollection> = None;
        if unsafe { dw.GetSystemFontCollection(&mut fc, false) }.is_ok() {
            if let Some(fc) = fc {
                let name = util::wide("Segoe Fluent Icons");
                let (mut idx, mut exists) = (0u32, BOOL(0));
                if unsafe { fc.FindFamilyName(PCWSTR(name.as_ptr()), &mut idx, &mut exists) }.is_ok() && exists.as_bool() {
                    font = "Segoe Fluent Icons";
                }
            }
        }
    }
    F.with(|f| f.borrow_mut().icon_font = Some(font));
    font
}

// ---- text -------------------------------------------------------------------------------------

/// Horizontal alignment. `Leading` = left in LTR, right in RTL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Align {
    /// Start edge.
    #[default]
    Leading,
    /// Centred.
    Center,
    /// End edge.
    Trailing,
}

/// How [`Canvas::text`] / [`measure`] lay out text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    /// Size in DIPs.
    pub size: f32,
    /// Font weight (`DWRITE_FONT_WEIGHT_SEMI_BOLD`…).
    pub weight: DWRITE_FONT_WEIGHT,
    /// Horizontal alignment.
    pub align: Align,
    /// Centre vertically in the layout rect.
    pub vcenter: bool,
    /// Wrap words.
    pub wrap: bool,
    /// Trim with "…" when too long.
    pub ellipsis: bool,
    /// Font family (`None` = Segoe UI Variable Text, falling back to Segoe UI).
    pub family: Option<&'static str>,
}

impl Default for TextStyle {
    fn default() -> Self {
        TextStyle {
            size: 13.0,
            weight: DWRITE_FONT_WEIGHT_NORMAL,
            align: Align::Leading,
            vcenter: true,
            wrap: false,
            ellipsis: true,
            family: None,
        }
    }
}

impl TextStyle {
    /// Default style at `size` DIPs.
    pub fn new(size: f32) -> TextStyle {
        TextStyle { size, ..Default::default() }
    }
    /// Semi-bold.
    pub fn bold(mut self) -> TextStyle {
        self.weight = DWRITE_FONT_WEIGHT_SEMI_BOLD;
        self
    }
    /// Set alignment.
    pub fn align(mut self, a: Align) -> TextStyle {
        self.align = a;
        self
    }
    /// Enable word wrapping (and top alignment).
    pub fn wrapped(mut self) -> TextStyle {
        self.wrap = true;
        self.vcenter = false;
        self
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct FormatKey {
    family: &'static str,
    size: u32,
    weight: i32,
    align: Align,
    vcenter: bool,
    wrap: bool,
    ellipsis: bool,
    rtl: bool,
    locale: String,
}

pub(crate) fn text_format(st: &TextStyle) -> Option<IDWriteTextFormat> {
    let icon = icon_font();
    let rtl = i18n::rtl() && st.family != Some(icon);
    let key = FormatKey {
        family: st.family.unwrap_or(""),
        size: st.size.to_bits(),
        weight: st.weight.0,
        align: st.align,
        vcenter: st.vcenter,
        wrap: st.wrap,
        ellipsis: st.ellipsis,
        rtl,
        locale: i18n::locale(),
    };
    if let Some(f) = F.with(|f| f.borrow().formats.get(&key).cloned()) {
        return Some(f);
    }
    let dw = dwrite().ok()?;
    let locale = util::wide(&key.locale);
    let make = |fam: &str| unsafe {
        let fam = util::wide(fam);
        dw.CreateTextFormat(
            PCWSTR(fam.as_ptr()),
            None,
            st.weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            st.size,
            PCWSTR(locale.as_ptr()),
        )
    };
    let f = make(st.family.unwrap_or("Segoe UI Variable Text")).or_else(|_| make("Segoe UI")).ok()?;
    unsafe {
        let _ = f.SetReadingDirection(if rtl { DWRITE_READING_DIRECTION_RIGHT_TO_LEFT } else { DWRITE_READING_DIRECTION_LEFT_TO_RIGHT });
        let _ = f.SetTextAlignment(match st.align {
            Align::Leading => DWRITE_TEXT_ALIGNMENT_LEADING,
            Align::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Align::Trailing => DWRITE_TEXT_ALIGNMENT_TRAILING,
        });
        let _ = f.SetParagraphAlignment(if st.vcenter { DWRITE_PARAGRAPH_ALIGNMENT_CENTER } else { DWRITE_PARAGRAPH_ALIGNMENT_NEAR });
        let _ = f.SetWordWrapping(if st.wrap { DWRITE_WORD_WRAPPING_WRAP } else { DWRITE_WORD_WRAPPING_NO_WRAP });
        if st.ellipsis {
            if let Ok(sign) = dw.CreateEllipsisTrimmingSign(&f) {
                let t = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                let _ = f.SetTrimming(&t, &sign);
            }
        }
    }
    F.with(|c| c.borrow_mut().formats.insert(key, f.clone()));
    Some(f)
}

/// Size (width incl. trailing spaces, height) of `s` laid out at most `max_width` DIPs wide.
/// Usable outside `paint()` (layout in event handlers).
pub fn measure(s: &str, max_width: f32, st: &TextStyle) -> (f32, f32) {
    let m = TextStyle { vcenter: false, ..*st };
    let (Some(f), Ok(dw)) = (text_format(&m), dwrite()) else { return (0.0, 0.0) };
    let w: Vec<u16> = s.encode_utf16().collect();
    let Ok(layout) = (unsafe { dw.CreateTextLayout(&w, &f, max_width, 10000.0) }) else { return (0.0, 0.0) };
    let mut tm = DWRITE_TEXT_METRICS::default();
    if unsafe { layout.GetMetrics(&mut tm) }.is_err() {
        return (0.0, 0.0);
    }
    (tm.widthIncludingTrailingWhitespace, tm.height)
}

// ---- motion -------------------------------------------------------------------------------------

/// Damped spring. Call [`Spring::step`] every frame (from `runtime::animate`) until it
/// returns false.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    /// Current value.
    pub x: f32,
    /// Velocity.
    pub v: f32,
    /// Where it is heading.
    pub target: f32,
    /// Stiffness (higher = faster).
    pub stiffness: f32,
    /// Damping (higher = less bounce).
    pub damping: f32,
}

impl Default for Spring {
    fn default() -> Self {
        Spring { x: 0.0, v: 0.0, target: 0.0, stiffness: 380.0, damping: 34.0 }
    }
}

impl Spring {
    /// Spring resting at `x`.
    pub fn new(x: f32) -> Spring {
        Spring { x, target: x, ..Default::default() }
    }
    /// Jump to `t` with no motion.
    pub fn snap(&mut self, t: f32) {
        self.x = t;
        self.target = t;
        self.v = 0.0;
    }
    /// Advance by `dt` seconds (clamped to 1/30 s). Returns true while still moving.
    pub fn step(&mut self, dt: f64) -> bool {
        let d = dt.min(1.0 / 30.0) as f32;
        let a = self.stiffness * (self.target - self.x) - self.damping * self.v;
        self.v += a * d;
        self.x += self.v * d;
        if self.done() {
            self.x = self.target;
            self.v = 0.0;
            return false;
        }
        true
    }
    /// Settled at the target?
    pub fn done(&self) -> bool {
        (self.target - self.x).abs() < 0.001 && self.v.abs() < 0.01
    }
}

/// Cubic ease-out on `t` in 0..1.
pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Cubic ease-in-out on `t` in 0..1.
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// Linear interpolation.
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// ---- monitors --------------------------------------------------------------------------------------

/// One display.
#[derive(Clone, Copy, Debug)]
pub struct MonitorInfo {
    /// Monitor handle.
    pub handle: HMONITOR,
    /// Full monitor rectangle (physical px).
    pub rect: RECT,
    /// Work area (physical px).
    pub work: RECT,
    /// Physical px per DIP (1.0 at 100 %).
    pub scale: f32,
    /// Primary monitor?
    pub primary: bool,
}

/// DPI scale of a monitor (1.0 = 96 DPI).
pub fn dpi_scale_for(m: HMONITOR) -> f32 {
    let (mut x, mut y) = (96u32, 96u32);
    if unsafe { GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.is_err() {
        x = 96;
    }
    x as f32 / 96.0
}

fn info(h: HMONITOR) -> MonitorInfo {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(h, &mut mi);
    }
    MonitorInfo { handle: h, rect: mi.rcMonitor, work: mi.rcWork, scale: dpi_scale_for(h), primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0 }
}

/// All monitors.
pub fn monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        let v = unsafe { &mut *(lp.0 as *mut Vec<MonitorInfo>) };
        v.push(info(h));
        BOOL(1)
    }
    let mut v: Vec<MonitorInfo> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Monitor nearest to a screen point.
pub fn monitor_at(p: POINT) -> MonitorInfo {
    info(unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) })
}

/// Monitor nearest to a screen rectangle.
pub fn monitor_for_rect(r: &RECT) -> MonitorInfo {
    info(unsafe { MonitorFromRect(r, MONITOR_DEFAULTTONEAREST) })
}

/// The primary monitor.
pub fn primary() -> MonitorInfo {
    info(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_settles_on_target() {
        let mut s = Spring::new(0.0);
        s.target = 1.0;
        let mut frames = 0;
        while s.step(1.0 / 60.0) {
            frames += 1;
            assert!(frames < 600, "spring never settled");
        }
        assert_eq!(s.x, 1.0);
        assert_eq!(s.v, 0.0);
        assert!(frames > 5);
        s.snap(3.0);
        assert!(!s.step(0.016));
        assert_eq!(s.x, 3.0);
    }

    #[test]
    fn spring_clamps_huge_dt() {
        let mut s = Spring::new(0.0);
        s.target = 100.0;
        s.step(10.0);
        assert!(s.x.is_finite() && s.x < 200.0);
    }

    #[test]
    fn easing_and_colors() {
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        assert!((ease_in_out_cubic(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(lerp(2.0, 4.0, 0.5), 3.0);
        let c = rgba(0xFF8000, 0.5);
        assert_eq!((c.r, c.g, c.b, c.a), (1.0, 128.0 / 255.0, 0.0, 0.5));
        assert_eq!(c.fade(0.5).a, 0.25);
        let r = xywh(1.0, 2.0, 3.0, 4.0);
        assert_eq!((r.right, r.bottom), (4.0, 6.0));
        let d = Theme::new(true, 0xFFFFFF);
        assert!(d.dark && d.accent_text == rgba(0, 1.0));
        assert_eq!(Theme::new(false, 0x0078D4).accent_text, rgba(0xFFFFFF, 1.0));
    }
}
