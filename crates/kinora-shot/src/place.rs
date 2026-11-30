//! Win32 helpers for the overlay / editor windows (HWNDs of GPUI windows, passed as `isize`).
//!
//! GPUI 0.2.2 places a new window with the DPI of the monitor it was *created* on (the primary)
//! and then lets `WM_DPICHANGED` rescale it, so a window meant for a monitor with another scale
//! lands off by the scale ratio (part of that monitor stays uncovered, part spills off-screen).
//! [`place`] puts a window on an exact physical rectangle instead and reports whether it stuck.
//!
//! Call these from a GPUI async task (`cx.spawn`), never from inside an `update`: moving or
//! resizing runs GPUI's window procedure synchronously, which needs the app to be free.

use crate::annotate::Rect;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, IsWindow, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
};

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

fn alive(h: isize) -> bool {
    h != 0 && unsafe { IsWindow(Some(hwnd(h))) }.as_bool()
}

/// Window rectangle (physical pixels), None for a dead handle.
pub fn rect_of(h: isize) -> Option<Rect> {
    if !alive(h) {
        return None;
    }
    let mut rc = RECT::default();
    unsafe { GetWindowRect(hwnd(h), &mut rc) }.ok()?;
    Some(Rect::new(rc.left, rc.top, (rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32))
}

/// Make `h` top-most, shown, and exactly `r` (physical pixels), without activating it.
/// Returns true when the window already is / now is at `r`. Moving onto a monitor with another
/// DPI makes GPUI rescale the window, so call again until it returns true.
pub fn place(h: isize, r: Rect) -> bool {
    if !alive(h) {
        return true;
    }
    let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
    unsafe {
        if rect_of(h) == Some(r) {
            let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), 0, 0, 0, 0, flags | SWP_NOMOVE | SWP_NOSIZE);
            return true;
        }
        let _ = SetWindowPos(hwnd(h), Some(HWND_TOPMOST), r.x, r.y, r.w as i32, r.h as i32, flags);
    }
    rect_of(h) == Some(r)
}

/// Hide a window now (no activation games, no animation when DWM transitions are off).
pub fn hide(h: isize) {
    if alive(h) {
        unsafe {
            let _ = ShowWindow(hwnd(h), SW_HIDE);
        }
    }
}

/// Bring a window to the foreground with the keyboard focus, even when another app has it.
pub fn activate(h: isize) {
    if alive(h) {
        kinora_shell_core::shell::activate(hwnd(h));
    }
}

/// Is one of `hs` the foreground window?
pub fn is_foreground(hs: &[isize]) -> bool {
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    fg != 0 && hs.contains(&fg)
}

/// Is Esc held down right now (any window has the focus)?
pub fn esc_down() -> bool {
    (unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000) != 0
}

/// Mouse position (virtual-screen physical pixels).
pub fn cursor() -> (i32, i32) {
    let mut p = POINT::default();
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// Work area (without the taskbar) of the monitor nearest to `r`.
pub fn work_area(r: Rect) -> Rect {
    let rc = RECT { left: r.x, top: r.y, right: r.right(), bottom: r.bottom() };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let m = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return r;
        }
    }
    let w = mi.rcWork;
    Rect::new(w.left, w.top, (w.right - w.left).max(0) as u32, (w.bottom - w.top).max(0) as u32)
}

/// Where a window of `size` goes to be centred in `area` (kept inside it when it is smaller).
pub fn centered_in(size: (u32, u32), area: Rect) -> (i32, i32) {
    let x = area.x + (area.w as i32 - size.0 as i32) / 2;
    let y = area.y + (area.h as i32 - size.1 as i32) / 2;
    (x.max(area.x), y.max(area.y))
}

/// Move a window (keeping its size) to the centre of `area`. Returns true when it already was.
pub fn center_in(h: isize, area: Rect) -> bool {
    let Some(cur) = rect_of(h) else { return true };
    let (x, y) = centered_in((cur.w, cur.h), area);
    if (cur.x - x).abs() <= 1 && (cur.y - y).abs() <= 1 {
        return true;
    }
    unsafe {
        let _ = SetWindowPos(hwnd(h), None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn centring_on_a_monitor_left_of_the_primary() {
        // DISPLAY2 work area at (−1920, 0), 1040 px high (taskbar).
        let area = Rect::new(-1920, 0, 1920, 1040);
        assert_eq!(centered_in((1000, 600), area), (-1460, 220));
        // Bigger than the work area: pinned to its top-left.
        assert_eq!(centered_in((2400, 1200), area), (-1920, 0));
    }
}
