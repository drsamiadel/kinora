//! Low-level mouse hook (`WH_MOUSE_LL`) that lets the click-through notch notice the cursor
//! resting on its pill and button presses over it, without ever taking the mouse itself.
//!
//! It is installed only while the cursor is near the notch (the core polls the cursor cheaply
//! and calls [`set_installed`]), never while a game owns the cursor. The callback is trivial:
//! a rectangle test on cached values, and a `PostMessage` to the notch window when the cursor
//! crosses the pill's edge or a button goes down / up near it. It never blocks and never
//! touches notch state (the message is handled later in `SurfaceHandler::message`).

use std::cell::Cell;

use kinora_shell_core::util;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

/// Message posted to the notch window: `wParam` = [`EV_MOVE`] / [`EV_DOWN`] / [`EV_UP`],
/// `lParam` = 1 when the cursor is over the pill.
pub const WM_NOTCH_PTR: u32 = WM_APP + 0x4E1;
/// The cursor crossed the pill's edge.
pub const EV_MOVE: usize = 1;
/// A mouse button went down near the notch.
pub const EV_DOWN: usize = 2;
/// A mouse button went up near the notch.
pub const EV_UP: usize = 3;

thread_local! {
    static HOOK: Cell<isize> = const { Cell::new(0) };
    static TARGET: Cell<isize> = const { Cell::new(0) };
    static HOT: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    static BAND: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    static INSIDE: Cell<bool> = const { Cell::new(false) };
}

/// `p` inside `r` (right / bottom exclusive)?
pub fn in_rc(r: &RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

/// Screen rectangles (physical px): `hot` = the visible pill, `band` = where button presses are
/// reported (the pill plus a margin).
pub fn set_rects(hot: RECT, band: RECT) {
    let _ = HOT.try_with(|h| h.set(hot));
    let _ = BAND.try_with(|b| b.set(band));
}

/// Install (`Some(notch window)`) or remove (`None`) the hook. Shell thread only.
pub fn set_installed(target: Option<HWND>) {
    let cur = HOOK.with(Cell::get);
    match target {
        Some(h) => {
            TARGET.with(|t| t.set(h.0 as isize));
            if cur != 0 {
                return;
            }
            let inst = unsafe { GetModuleHandleW(None) }.ok().map(Into::into);
            match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(proc_), inst, 0) } {
                Ok(hk) => {
                    HOOK.with(|x| x.set(hk.0 as isize));
                    INSIDE.with(|x| x.set(false));
                }
                Err(e) => util::log(format!("notch: mouse hook failed ({e})")),
            }
        }
        None => {
            if cur != 0 {
                HOOK.with(|x| x.set(0));
                unsafe {
                    let _ = UnhookWindowsHookEx(HHOOK(cur as *mut _));
                }
            }
            TARGET.with(|t| t.set(0));
        }
    }
}

fn post(kind: usize, inside: bool) {
    let t = TARGET.try_with(Cell::get).unwrap_or(0);
    if t != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(t as *mut _)), WM_NOTCH_PTR, WPARAM(kind), LPARAM(inside as isize));
        }
    }
}

unsafe extern "system" fn proc_(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lp.0 != 0 {
        // Copy what we need; never panic or block in here.
        let pt = unsafe { (*(lp.0 as *const MSLLHOOKSTRUCT)).pt };
        let hot = HOT.try_with(Cell::get).unwrap_or_default();
        let inside = in_rc(&hot, pt);
        match wp.0 as u32 {
            WM_MOUSEMOVE => {
                if INSIDE.try_with(|x| x.replace(inside)).is_ok_and(|was| was != inside) {
                    post(EV_MOVE, inside);
                }
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                if BAND.try_with(|b| in_rc(&b.get(), pt)).unwrap_or(false) {
                    post(EV_DOWN, inside);
                }
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => post(EV_UP, inside),
            _ => {}
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}
