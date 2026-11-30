//! Window operations (shell thread): snap to a zone, move to the other monitor, minimize all /
//! bring back, always on top. Elevated windows (when Kinora is not elevated), hung windows,
//! full-screen windows and anything while a game runs are never touched.

use std::cell::RefCell;

use kinora_shell_core::{gfx, runtime, services, shell, util};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::layout::{self, Frac, Rect};

/// `HWND` ↔ `isize` (stored across threads).
pub fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

fn r(x: RECT) -> Rect {
    Rect::new(x.left, x.top, x.right, x.bottom)
}

/// Why a window cannot be arranged (English), None when it can.
pub fn refuse_reason(h: HWND) -> Option<&'static str> {
    unsafe {
        if h.is_invalid() || !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() {
            return Some("No window to arrange");
        }
        if services::game_active() {
            return Some("Not while a game is running");
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 || shell::is_elevated(pid) {
            return Some("This window belongs to an app running as administrator");
        }
        if IsHungAppWindow(h).as_bool() {
            return Some("This window is not responding");
        }
        let class = util::class_name(h);
        if matches!(class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return Some("No window to arrange");
        }
        let st = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        let resizable = st & WS_THICKFRAME.0 != 0 || st & WS_MAXIMIZEBOX.0 != 0 || st & WS_CAPTION.0 == WS_CAPTION.0;
        if !resizable {
            return Some("This window cannot be resized");
        }
        if fullscreen(h) {
            return Some("Not for full-screen windows");
        }
    }
    None
}

fn fullscreen(h: HWND) -> bool {
    unsafe {
        if IsIconic(h).as_bool() {
            return false;
        }
        let m = monitor_rect(h, false);
        let mut wr = RECT::default();
        if GetWindowRect(h, &mut wr).is_err() {
            return false;
        }
        let st = GetWindowLongPtrW(h, GWL_STYLE) as u32;
        wr.left <= m.left && wr.top <= m.top && wr.right >= m.right && wr.bottom >= m.bottom && st & WS_CAPTION.0 != WS_CAPTION.0
    }
}

/// Monitor rectangle (`work` = work area) of the monitor nearest to a window.
pub fn monitor_rect(h: HWND, work: bool) -> Rect {
    unsafe {
        let m = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return Rect::default();
        }
        r(if work { mi.rcWork } else { mi.rcMonitor })
    }
}

/// The visible frame of a window (DWM extended frame bounds, else the window rect).
pub fn frame(h: HWND) -> Rect {
    unsafe {
        let mut f = RECT::default();
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut f as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(h, &mut f);
        }
        r(f)
    }
}

fn window_rect(h: HWND) -> Rect {
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(h, &mut wr);
    }
    r(wr)
}

fn place(h: HWND, w: Rect) {
    unsafe {
        let _ = SetWindowPos(h, None, w.left, w.top, w.w(), w.h(), SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
    }
}

/// Move a window so its visible frame is `visible` (restores it first when maximized /
/// minimized; settles again once the restored borders are known).
pub fn to_visible(h: HWND, visible: Rect) {
    unsafe {
        if IsZoomed(h).as_bool() || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    let m = layout::margins(window_rect(h), frame(h));
    place(h, layout::visible_to_window(visible, m));
    let hv = h.0 as isize;
    runtime::after(60, move || {
        let h = hwnd(hv);
        if !unsafe { IsWindow(Some(h)).as_bool() } {
            return;
        }
        let want = layout::visible_to_window(visible, layout::margins(window_rect(h), frame(h)));
        if window_rect(h) != want {
            place(h, want);
        }
    });
}

/// Gap between snapped windows (settings, DIPs) in physical px for a window's monitor.
fn gap_px(h: HWND) -> i32 {
    let g = kinora_shell_core::settings::get_num(crate::module::KEY_GAP, 0.0).clamp(0.0, 48.0);
    let p = frame(h);
    let scale = gfx::monitor_for_rect(&RECT { left: p.left, top: p.top, right: p.right, bottom: p.bottom }).scale.max(0.5) as f64;
    (g * scale).round() as i32
}

/// Snap a window to a zone of its monitor's work area. Err(reason) when it cannot be touched.
pub fn snap(h: HWND, z: Frac) -> Result<(), &'static str> {
    if let Some(why) = refuse_reason(h) {
        return Err(why);
    }
    if z.is_full() {
        unsafe {
            let _ = ShowWindowAsync(h, SW_MAXIMIZE);
        }
        return Ok(());
    }
    let work = monitor_rect(h, true);
    to_visible(h, layout::zone_rect(work, z, gap_px(h)));
    Ok(())
}

/// Move a window to the next monitor (same relative place and size; stays maximized).
pub fn move_to_next_monitor(h: HWND) -> Result<(), &'static str> {
    if let Some(why) = refuse_reason(h) {
        return Err(why);
    }
    let mons = gfx::monitors();
    let works: Vec<Rect> = mons.iter().map(|m| r(m.work)).collect();
    let cur_mon = unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) };
    let Some(cur) = mons.iter().position(|m| m.handle == cur_mon) else { return Err("Only one monitor") };
    let Some(next) = layout::next_monitor(&works, cur) else { return Err("Only one monitor") };
    let zoomed = unsafe { IsZoomed(h).as_bool() };
    unsafe {
        if zoomed || IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    let target = layout::map_to_monitor(frame(h), works[cur], works[next]);
    to_visible(h, target);
    if zoomed {
        let hv = h.0 as isize;
        runtime::after(90, move || unsafe {
            let _ = ShowWindowAsync(hwnd(hv), SW_MAXIMIZE);
        });
    }
    Ok(())
}

// ---- minimize all / bring back --------------------------------------------------------------

thread_local! {
    /// Windows minimized by "minimize all", most recent first, and the window that had focus.
    static MINIMIZED: RefCell<Option<(Vec<isize>, isize)>> = const { RefCell::new(None) };
}

/// Windows Kinora made always-on-top (read by the view too).
static PINNED: parking_lot::Mutex<Vec<isize>> = parking_lot::Mutex::new(Vec::new());

/// Minimize every app window on every monitor; the next call brings them back (if they are
/// still minimized). Shell thread. Returns true when it minimized, false when it restored.
pub fn minimize_all_toggle() -> bool {
    if let Some((list, fg)) = MINIMIZED.with(|m| m.borrow_mut().take()) {
        for &h in list.iter().rev() {
            let h = hwnd(h);
            unsafe {
                if IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() {
                    let _ = ShowWindowAsync(h, SW_SHOWNOACTIVATE);
                }
            }
        }
        if fg != 0 {
            let fgv = fg;
            runtime::after(120, move || shell::activate(hwnd(fgv)));
        }
        return false;
    }
    let fg = shell::foreground().0 as isize;
    let mut wins = shell::windows();
    wins.sort_by_key(|w| std::cmp::Reverse(w.last_active));
    let mut done = Vec::new();
    for w in wins {
        if w.minimized || w.cloaked || w.elevated || w.pid == std::process::id() {
            continue;
        }
        let h = w.hwnd;
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsHungAppWindow(h).as_bool() {
                continue;
            }
            let st = GetWindowLongPtrW(h, GWL_STYLE) as u32;
            if st & WS_MINIMIZEBOX.0 == 0 {
                continue;
            }
            let _ = ShowWindowAsync(h, SW_MINIMIZE);
        }
        done.push(h.0 as isize);
    }
    let any = !done.is_empty();
    if any {
        MINIMIZED.with(|m| *m.borrow_mut() = Some((done, fg)));
    }
    any
}

/// Forget a pending "bring back" (e.g. the user restored windows by hand).
pub fn forget_minimized() {
    MINIMIZED.with(|m| *m.borrow_mut() = None);
}

// ---- always on top --------------------------------------------------------------------------

/// Is a window top-most?
pub fn is_topmost(h: HWND) -> bool {
    unsafe { (GetWindowLongPtrW(h, GWL_EXSTYLE) as u32) & WS_EX_TOPMOST.0 != 0 }
}

/// Toggle always-on-top for a window. Ok(now on top).
pub fn toggle_pin(h: HWND) -> Result<bool, &'static str> {
    if let Some(why) = refuse_reason(h) {
        return Err(why);
    }
    let on = !is_topmost(h);
    unsafe {
        let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        if SetWindowPos(h, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).is_err() {
            return Err("Windows refused");
        }
    }
    let v = h.0 as isize;
    {
        let mut p = PINNED.lock();
        p.retain(|&x| x != v && unsafe { IsWindow(Some(hwnd(x))).as_bool() });
        if on {
            p.push(v);
        }
    }
    crate::module::sync_watchdog();
    Ok(on)
}

/// Windows Kinora pinned that still exist (any thread).
pub fn pinned() -> Vec<isize> {
    PINNED.lock().iter().copied().filter(|&x| unsafe { IsWindow(Some(hwnd(x))).as_bool() }).collect()
}

/// Un-pin every window Kinora pinned (module stop: leave Windows as it was).
pub fn unpin_all() {
    let all = std::mem::take(&mut *PINNED.lock());
    for h in all {
        unpin(h);
    }
}

/// Un-pin one window if it still exists and is still top-most.
pub fn unpin(h: isize) {
    let h = hwnd(h);
    unsafe {
        if IsWindow(Some(h)).as_bool() && is_topmost(h) {
            let _ = SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }
}
