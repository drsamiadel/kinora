//! Where the GPUI popups go and how they are shown.
//!
//! The hotkey handlers (shell thread) call [`capture`] right before
//! `services::open_tool(..)`, which records the window that had focus (paste target) and an
//! anchor point (text caret when the app exposes one, else the mouse) with its monitor. The
//! GPUI side then asks for a physical rectangle ([`near_anchor`] / [`centered`]), opens its
//! window there and calls [`show`] with the window's HWND (top-most + focused).

use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetGUIThreadInfo, GetWindowThreadProcessId, IsWindow, SetWindowPos, GUITHREADINFO, HWND_TOPMOST,
    SWP_SHOWWINDOW,
};

use kinora_shell_core::gfx;
use kinora_shell_core::shell;

/// Anchor recorded by [`capture`] (physical screen pixels).
#[derive(Clone, Copy, Debug, Default)]
pub struct Anchor {
    /// Anchor point x (caret bottom-left or mouse).
    pub x: i32,
    /// Anchor point y.
    pub y: i32,
    /// Work area of the anchor's monitor: left, top, right, bottom.
    pub work: [i32; 4],
    /// DPI scale of that monitor (1.0 = 100 %).
    pub scale: f32,
    /// Window that had focus before the popup (paste target), as `HWND.0 as isize`.
    pub target: isize,
}

static ANCHOR: Mutex<Option<Anchor>> = Mutex::new(None);
static OWN: Mutex<Vec<isize>> = Mutex::new(Vec::new());

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

/// Remember the focused window and an anchor point. `caret`: prefer the text caret of the
/// focused window. If the focused window is one of our popups, the previous target is kept.
/// Any thread.
pub fn capture(caret: bool) {
    let fg = unsafe { GetForegroundWindow() };
    let mut target = fg.0 as isize;
    if is_own_popup(target) {
        target = ANCHOR.lock().map(|a| a.target).unwrap_or(0);
    }
    let mut p = shell::cursor();
    if caret && !fg.0.is_null() && !is_own_popup(fg.0 as isize) {
        let tid = unsafe { GetWindowThreadProcessId(fg, None) };
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if tid != 0 && unsafe { GetGUIThreadInfo(tid, &mut gi) }.is_ok() && !gi.hwndCaret.0.is_null() {
            let mut cp = POINT { x: gi.rcCaret.left, y: gi.rcCaret.bottom };
            if unsafe { ClientToScreen(gi.hwndCaret, &mut cp) }.as_bool() {
                p = cp;
            }
        }
    }
    let m = gfx::monitor_at(p);
    let w = m.work;
    *ANCHOR.lock() = Some(Anchor { x: p.x, y: p.y, work: [w.left, w.top, w.right, w.bottom], scale: m.scale.max(0.5), target });
}

/// The last anchor; without one, the mouse position now (and no target).
pub fn anchor() -> Anchor {
    if let Some(a) = *ANCHOR.lock() {
        return a;
    }
    let p = shell::cursor();
    let m = gfx::monitor_at(p);
    let w = m.work;
    Anchor { x: p.x, y: p.y, work: [w.left, w.top, w.right, w.bottom], scale: m.scale.max(0.5), target: 0 }
}

/// The paste target recorded by the last [`capture`] (0 = none / gone).
pub fn target() -> isize {
    let t = ANCHOR.lock().map(|a| a.target).unwrap_or(0);
    if t != 0 && unsafe { IsWindow(Some(hwnd(t))) }.as_bool() {
        t
    } else {
        0
    }
}

/// Register a popup window of ours (so it is never taken as the paste target).
pub fn register_popup(h: isize) {
    let mut v = OWN.lock();
    if !v.contains(&h) {
        v.push(h);
    }
}

/// Forget a popup window (closed).
pub fn unregister_popup(h: isize) {
    OWN.lock().retain(|&x| x != h);
}

/// Is `h` one of our registered popups?
pub fn is_own_popup(h: isize) -> bool {
    h != 0 && OWN.lock().contains(&h)
}

/// Physical rectangle `[x, y, w, h]` for a popup of `w_dip` × `h_dip` DIPs just below the
/// anchor (above it when there is no room), clamped to the work area. In RTL the popup's right
/// edge sits at the anchor.
pub fn near_anchor(a: &Anchor, w_dip: f32, h_dip: f32, rtl: bool) -> [i32; 4] {
    let s = a.scale;
    let (pw, ph) = ((w_dip * s).round() as i32, (h_dip * s).round() as i32);
    let [wl, wt, wr, wb] = a.work;
    let mut x = if rtl { a.x - pw } else { a.x };
    let mut y = a.y + (6.0 * s).round() as i32;
    if y + ph > wb {
        y = a.y - ph - (24.0 * s).round() as i32;
    }
    x = x.clamp(wl, (wr - pw).max(wl));
    y = y.clamp(wt, (wb - ph).max(wt));
    [x, y, pw, ph]
}

/// Physical rectangle `[x, y, w, h]` for a popup centred horizontally on the anchor's
/// monitor, 18 % from the top of its work area.
pub fn centered(a: &Anchor, w_dip: f32, h_dip: f32) -> [i32; 4] {
    let s = a.scale;
    let [wl, wt, wr, wb] = a.work;
    let pw = ((w_dip * s).round() as i32).min(wr - wl);
    let ph = ((h_dip * s).round() as i32).min(wb - wt);
    let x = wl + (wr - wl - pw) / 2;
    let y = (wt + ((wb - wt) as f32 * 0.18) as i32).min(wb - ph).max(wt);
    [x, y, pw, ph]
}

/// Move/size a popup window to a physical rectangle, make it top-most and give it the
/// keyboard focus. `hwnd` is the GPUI window's native handle. Main (GPUI) thread.
pub fn show(h: isize, r: [i32; 4]) {
    if h == 0 {
        return;
    }
    register_popup(h);
    unsafe {
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), r[0], r[1], r[2], r[3], SWP_SHOWWINDOW);
    }
    shell::activate(hwnd(h));
}

/// Is a full-screen app or game in front? Popups do not open over it (rule 2 of the spec).
pub fn fullscreen_in_front() -> bool {
    kinora_shell_core::util::foreground_is_fullscreen(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(x: i32, y: i32) -> Anchor {
        Anchor { x, y, work: [0, 0, 1920, 1040], scale: 1.5, target: 0 }
    }

    #[test]
    fn below_or_above_the_caret() {
        assert_eq!(near_anchor(&a(100, 100), 400.0, 500.0, false), [100, 109, 600, 750]);
        // no room below: above the anchor
        assert_eq!(near_anchor(&a(100, 900), 400.0, 500.0, false), [100, 900 - 750 - 36, 600, 750]);
        // clamped at the right edge, RTL puts the right edge at the anchor
        assert_eq!(near_anchor(&a(1900, 100), 400.0, 500.0, false)[0], 1320);
        assert_eq!(near_anchor(&a(700, 100), 400.0, 500.0, true)[0], 100);
    }

    #[test]
    fn centred() {
        let r = centered(&a(0, 0), 680.0, 480.0);
        assert_eq!(r, [(1920 - 1020) / 2, 187, 1020, 720]);
    }
}
