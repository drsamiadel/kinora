//! Freeze the screen: one GDI `BitBlt` per monitor in physical pixels (the grabbing thread is
//! made per-monitor DPI aware, so mixed-DPI setups are exact), plus the visible top-level
//! windows for "click a window". Taken **before** the selection overlay appears, so menus and
//! tooltips that close on focus loss are still in the picture.

use crate::annotate::{Image, Rect};

/// What the frozen screen is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Screenshot: select region / window / screen.
    Shot,
    /// Colour picker: click a pixel.
    Picker,
}

/// One monitor's picture.
#[derive(Clone, Debug)]
pub struct Monitor {
    /// Virtual-screen rectangle in physical pixels.
    pub rect: Rect,
    /// DPI scale (1.0 = 96 DPI).
    pub scale: f32,
    /// Primary monitor?
    pub primary: bool,
    /// The frozen pixels (`rect.w × rect.h`).
    pub img: Image,
}

/// A visible top-level window (virtual-screen physical pixels).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinRect {
    /// Frame rectangle without the invisible resize borders.
    pub rect: Rect,
    /// Title (may be empty).
    pub title: String,
}

/// Everything grabbed at hotkey time.
#[derive(Clone, Debug)]
pub struct Frozen {
    /// Shot or picker.
    pub mode: Mode,
    /// Monitors.
    pub monitors: Vec<Monitor>,
    /// Visible windows, topmost first.
    pub windows: Vec<WinRect>,
    /// Cursor position (virtual-screen physical pixels).
    pub cursor: (i32, i32),
}

impl Monitor {
    /// Origin in the logical units GPUI (and Windows) report for this display: physical pixels
    /// divided by **this monitor's own** scale (so a 125 % monitor at x = −1920 is at −1536).
    pub fn logical_origin(&self) -> (f32, f32) {
        let s = self.scale.max(0.5);
        (self.rect.x as f32 / s, self.rect.y as f32 / s)
    }

    /// Size in logical units (physical / own scale).
    pub fn logical_size(&self) -> (f32, f32) {
        let s = self.scale.max(0.5);
        (self.rect.w as f32 / s, self.rect.h as f32 / s)
    }

    /// Is a display reported as logical `origin` + `size` (each at its own scale) this monitor?
    /// Compared in physical pixels with a 2 px tolerance for rounding.
    pub fn matches_logical(&self, origin: (f32, f32), size: (f32, f32)) -> bool {
        matches_logical(self.rect, self.scale, origin, size)
    }

    /// A point in a window that covers this monitor exactly (`win` = its logical size, whatever
    /// scale the window currently uses) → virtual-screen physical pixel. Works for points outside
    /// the window too (mouse capture while dragging into the next monitor).
    pub fn logical_to_global(&self, win: (f32, f32), p: (f32, f32)) -> (i32, i32) {
        let (kx, ky) = (self.rect.w as f32 / win.0.max(1.0), self.rect.h as f32 / win.1.max(1.0));
        (self.rect.x + (p.0 * kx).floor() as i32, self.rect.y + (p.1 * ky).floor() as i32)
    }

    /// The part of a virtual-screen rectangle on this monitor, as `(x, y, w, h)` in the logical
    /// units of a window covering the monitor (`win` = its logical size). None when off-monitor.
    pub fn global_to_logical(&self, win: (f32, f32), r: Rect) -> Option<(f32, f32, f32, f32)> {
        let local = to_monitor(r, self)?;
        let (kx, ky) = (win.0 / self.rect.w.max(1) as f32, win.1 / self.rect.h.max(1) as f32);
        Some((local.x as f32 * kx, local.y as f32 * ky, local.w as f32 * kx, local.h as f32 * ky))
    }
}

/// Is a display reported as logical `origin` + `size` (at its own scale) the monitor with physical
/// rectangle `rect` and DPI scale `scale`? Compared in physical pixels, 2 px tolerance.
pub fn matches_logical(rect: Rect, scale: f32, origin: (f32, f32), size: (f32, f32)) -> bool {
    let s = scale.max(0.5);
    let near = |l: f32, p: i64| ((l * s).round() as i64 - p).abs() <= 2;
    near(origin.0, rect.x as i64) && near(origin.1, rect.y as i64) && near(size.0, rect.w as i64) && near(size.1, rect.h as i64)
}

/// Bounding box of all monitors (the virtual screen), physical pixels.
pub fn virtual_bounds(monitors: &[Monitor]) -> Rect {
    let mut it = monitors.iter().map(|m| m.rect);
    let Some(first) = it.next() else { return Rect::default() };
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.right(), first.bottom());
    for r in it {
        x0 = x0.min(r.x);
        y0 = y0.min(r.y);
        x1 = x1.max(r.right());
        y1 = y1.max(r.bottom());
    }
    Rect::new(x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32)
}

impl Frozen {
    /// Index of the monitor containing a virtual-screen point.
    pub fn monitor_at(&self, x: i32, y: i32) -> Option<usize> {
        self.monitors.iter().position(|m| m.rect.contains(x, y))
    }

    /// `0xRRGGBB` of the frozen pixel at a virtual-screen point (black off every monitor).
    pub fn rgb_at(&self, x: i32, y: i32) -> u32 {
        match self.monitor_at(x, y) {
            Some(i) => {
                let m = &self.monitors[i];
                m.img.rgb_at(x - m.rect.x, y - m.rect.y)
            }
            None => 0,
        }
    }

    /// The frozen pixels of a virtual-screen rectangle, stitched across monitors (a window that
    /// spans two screens comes out whole). Parts on no monitor stay transparent; the rectangle is
    /// first clipped to the virtual screen.
    pub fn crop(&self, r: Rect) -> Image {
        let Some(r) = r.intersect(&virtual_bounds(&self.monitors)) else { return Image::new(0, 0) };
        let mut out = Image::new(r.w, r.h);
        for m in &self.monitors {
            let Some(part) = r.intersect(&m.rect) else { continue };
            let row = part.w as usize * 4;
            for y in 0..part.h as i32 {
                let (sx, sy) = ((part.x - m.rect.x) as usize, (part.y + y - m.rect.y) as usize);
                let (dx, dy) = ((part.x - r.x) as usize, (part.y + y - r.y) as usize);
                let s = (sy * m.img.w as usize + sx) * 4;
                let d = (dy * r.w as usize + dx) * 4;
                if s + row <= m.img.px.len() && d + row <= out.px.len() {
                    out.px[d..d + row].copy_from_slice(&m.img.px[s..s + row]);
                }
            }
        }
        out
    }

    /// Topmost window under a virtual-screen point.
    pub fn window_at(&self, x: i32, y: i32) -> Option<&WinRect> {
        self.windows.iter().find(|w| w.rect.contains(x, y))
    }

    /// The monitor the cursor is on (else the primary, else the first).
    pub fn cursor_monitor(&self) -> usize {
        self.monitor_at(self.cursor.0, self.cursor.1).or_else(|| self.monitors.iter().position(|m| m.primary)).unwrap_or(0)
    }
}

/// A window rectangle clipped to a monitor, in that monitor's pixels.
pub fn to_monitor(r: Rect, m: &Monitor) -> Option<Rect> {
    let local = Rect::new(r.x - m.rect.x, r.y - m.rect.y, r.w, r.h);
    local.clamp(m.rect.w, m.rect.h)
}

#[cfg(windows)]
pub use win::grab;

#[cfg(windows)]
mod win {
    use super::*;
    use std::ffi::c_void;
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI};
    use windows::Win32::UI::WindowsAndMessaging::*;

    unsafe extern "system" fn mon_cb(h: HMONITOR, _: HDC, _: *mut RECT, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `&mut Vec<HMONITOR>` passed below, alive for the call.
        let v = unsafe { &mut *(lp.0 as *mut Vec<HMONITOR>) };
        v.push(h);
        true.into()
    }

    unsafe extern "system" fn win_cb(h: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: as above.
        let v = unsafe { &mut *(lp.0 as *mut Vec<HWND>) };
        v.push(h);
        true.into()
    }

    /// Grab every monitor and the window list now (any thread; takes ~20–60 ms).
    pub fn grab(mode: Mode) -> Result<Frozen, String> {
        // SAFETY: affects only this thread; restored before returning.
        let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let r = grab_inner(mode);
        if !old.0.is_null() {
            unsafe { SetThreadDpiAwarenessContext(old) };
        }
        r
    }

    fn grab_inner(mode: Mode) -> Result<Frozen, String> {
        let mut hmons: Vec<HMONITOR> = Vec::new();
        // SAFETY: callback only pushes into the vector passed as LPARAM.
        unsafe {
            let _ = EnumDisplayMonitors(None, None, Some(mon_cb), LPARAM(&mut hmons as *mut _ as isize));
        }
        let mut monitors = Vec::new();
        for h in hmons {
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            // SAFETY: valid monitor handle from the enumeration; `mi` sized correctly.
            if !unsafe { GetMonitorInfoW(h, &mut mi) }.as_bool() {
                continue;
            }
            let r = mi.rcMonitor;
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
            let rect = Rect::new(r.left, r.top, (r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
            if rect.is_empty() {
                continue;
            }
            let img = blit(rect)?;
            monitors.push(Monitor { rect, scale: dx as f32 / 96.0, primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0, img });
        }
        if monitors.is_empty() {
            return Err("No monitor found.".into());
        }
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        Ok(Frozen { mode, monitors, windows: windows_list(), cursor: (pt.x, pt.y) })
    }

    /// Copy one screen rectangle (physical pixels) into an opaque BGRA image.
    fn blit(r: Rect) -> Result<Image, String> {
        let (w, h) = (r.w as i32, r.h as i32);
        // SAFETY: standard GDI capture; every object created here is released before return.
        unsafe {
            let screen = GetDC(None);
            if screen.is_invalid() {
                return Err("Could not read the screen.".into());
            }
            let mem = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let dib = match CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(d) if !bits.is_null() => d,
                _ => {
                    let _ = DeleteDC(mem);
                    ReleaseDC(None, screen);
                    return Err("Could not allocate the screenshot.".into());
                }
            };
            let old = SelectObject(mem, dib.into());
            let ok = BitBlt(mem, 0, 0, w, h, Some(screen), r.x, r.y, SRCCOPY | CAPTUREBLT).is_ok();
            let _ = GdiFlush();
            let len = (w as usize) * (h as usize) * 4;
            let px = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
            SelectObject(mem, old);
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            if !ok {
                return Err("Could not read the screen.".into());
            }
            let mut img = Image::from_bgra(r.w, r.h, px).ok_or("bad size")?;
            img.set_opaque();
            Ok(img)
        }
    }

    fn class_of(h: HWND) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }

    /// Visible, uncloaked top-level windows of other processes, topmost first.
    fn windows_list() -> Vec<WinRect> {
        let mut hs: Vec<HWND> = Vec::new();
        // SAFETY: callback only pushes into the vector.
        unsafe {
            let _ = EnumWindows(Some(win_cb), LPARAM(&mut hs as *mut _ as isize));
        }
        let me = std::process::id();
        let mut out = Vec::new();
        for h in hs {
            // SAFETY: read-only queries on window handles (stale handles just fail).
            unsafe {
                if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                    continue;
                }
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid == me {
                    continue;
                }
                let mut cloaked = 0u32;
                if DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4).is_ok() && cloaked != 0 {
                    continue;
                }
                let class = class_of(h);
                if matches!(class.as_str(), "Progman" | "WorkerW") {
                    continue;
                }
                let mut rc = RECT::default();
                if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut rc as *mut RECT as *mut c_void, std::mem::size_of::<RECT>() as u32).is_err() {
                    let _ = GetWindowRect(h, &mut rc);
                }
                let (w, ht) = (rc.right - rc.left, rc.bottom - rc.top);
                if w < 24 || ht < 24 {
                    continue;
                }
                let mut buf = [0u16; 256];
                let n = GetWindowTextW(h, &mut buf);
                let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                out.push(WinRect { rect: Rect::new(rc.left, rc.top, w as u32, ht as u32), title });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(x: i32, w: u32, primary: bool) -> Monitor {
        Monitor { rect: Rect::new(x, 0, w, 100), scale: 1.0, primary, img: Image::new(w, 100) }
    }

    #[test]
    fn lookup() {
        let f = Frozen {
            mode: Mode::Shot,
            monitors: vec![mon(-200, 200, false), mon(0, 300, true)],
            windows: vec![WinRect { rect: Rect::new(10, 10, 50, 50), title: "top".into() }, WinRect { rect: Rect::new(0, 0, 300, 100), title: "below".into() }],
            cursor: (-50, 10),
        };
        assert_eq!(f.monitor_at(-1, 5), Some(0));
        assert_eq!(f.monitor_at(0, 5), Some(1));
        assert_eq!(f.monitor_at(400, 5), None);
        assert_eq!(f.cursor_monitor(), 0);
        assert_eq!(f.window_at(20, 20).unwrap().title, "top");
        assert_eq!(f.window_at(200, 20).unwrap().title, "below");
        assert_eq!(to_monitor(Rect::new(-250, 10, 100, 20), &f.monitors[0]), Some(Rect::new(0, 10, 50, 20)));
    }

    fn mon_at(x: i32, y: i32, w: u32, h: u32, scale: f32) -> Monitor {
        Monitor { rect: Rect::new(x, y, w, h), scale, primary: x == 0 && y == 0, img: Image::new(w, h) }
    }

    #[test]
    fn logical_display_matching_mixed_dpi() {
        // DISPLAY1 primary 1920×1080 at (0,0) 100 %, DISPLAY2 1920×1080 at (−1920,0) 125 %.
        let d1 = mon_at(0, 0, 1920, 1080, 1.0);
        let d2 = mon_at(-1920, 0, 1920, 1080, 1.25);
        assert_eq!(d2.logical_origin(), (-1536.0, 0.0));
        assert_eq!(d2.logical_size(), (1536.0, 864.0));
        // GPUI reports each display at its own scale.
        assert!(d2.matches_logical((-1536.0, 0.0), (1536.0, 864.0)));
        assert!(!d2.matches_logical((0.0, 0.0), (1920.0, 1080.0)));
        assert!(d1.matches_logical((0.0, 0.0), (1920.0, 1080.0)));
        assert!(!d1.matches_logical((-1536.0, 0.0), (1536.0, 864.0)));
        // Same at 150 % with a monitor above-left (negative x and y).
        let d3 = mon_at(-2560, -1440, 2560, 1440, 1.5);
        assert!(d3.matches_logical((-1706.6666, -960.0), (1706.6666, 960.0)));
    }

    #[test]
    fn window_point_to_virtual_screen() {
        let d2 = mon_at(-1920, 0, 1920, 1080, 1.25);
        // Overlay window on DISPLAY2 at the right DPI: 1536 × 864 logical.
        assert_eq!(d2.logical_to_global((1536.0, 864.0), (0.0, 0.0)), (-1920, 0));
        assert_eq!(d2.logical_to_global((1536.0, 864.0), (768.0, 432.0)), (-960, 540));
        assert_eq!(d2.logical_to_global((1536.0, 864.0), (1535.9, 863.9)), (-1, 1079));
        // Dragged past the window's right edge onto DISPLAY1 (mouse capture).
        assert_eq!(d2.logical_to_global((1536.0, 864.0), (1600.0, 10.0)), (80, 12));
        // Left of the window: floor keeps negative pixels exact.
        assert_eq!(d2.logical_to_global((1536.0, 864.0), (-0.4, 0.0)), (-1921, 0));
        // Window still at the primary's 100 % (DPI not switched yet): the ratio follows the window.
        assert_eq!(d2.logical_to_global((1920.0, 1080.0), (960.0, 540.0)), (-960, 540));
        // And back: the part of a virtual rectangle on this monitor, in window units.
        let r = Rect::new(-100, 100, 400, 200); // spans both monitors
        assert_eq!(d2.global_to_logical((1536.0, 864.0), r), Some((1456.0, 80.0, 80.0, 160.0)));
        let d1 = mon_at(0, 0, 1920, 1080, 1.0);
        assert_eq!(d1.global_to_logical((1920.0, 1080.0), r), Some((0.0, 100.0, 300.0, 200.0)));
        assert_eq!(d1.global_to_logical((1920.0, 1080.0), Rect::new(-500, 0, 100, 100)), None);
    }

    #[test]
    fn virtual_screen_and_stitched_crop() {
        let mut d2 = mon_at(-4, 0, 4, 2, 1.25);
        let mut d1 = mon_at(0, 0, 4, 3, 1.0);
        d2.img = Image::filled(4, 2, [1, 2, 3, 255]);
        d1.img = Image::filled(4, 3, [9, 8, 7, 255]);
        let f = Frozen { mode: Mode::Shot, monitors: vec![d1, d2], windows: vec![], cursor: (0, 0) };
        assert_eq!(virtual_bounds(&f.monitors), Rect::new(-4, 0, 8, 3));
        assert_eq!(virtual_bounds(&[]), Rect::default());
        assert_eq!(f.rgb_at(-1, 1), 0x030201);
        assert_eq!(f.rgb_at(0, 2), 0x070809);
        assert_eq!(f.rgb_at(-1, 2), 0, "below the shorter monitor");
        // A window spanning both monitors, partly off the virtual screen.
        let img = f.crop(Rect::new(-2, -5, 4, 10));
        assert_eq!((img.w, img.h), (4, 3));
        assert_eq!(img.pixel(0, 0), [1, 2, 3, 255]);
        assert_eq!(img.pixel(1, 1), [1, 2, 3, 255]);
        assert_eq!(img.pixel(2, 0), [9, 8, 7, 255]);
        assert_eq!(img.pixel(0, 2)[3], 0, "no monitor there: transparent");
        assert_eq!(img.pixel(3, 2), [9, 8, 7, 255]);
        assert!(f.crop(Rect::new(100, 100, 5, 5)).is_empty());
    }
}
