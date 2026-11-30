mod cursor_image;
mod hotkeys;
mod input;
mod screen;
mod targets;

pub use hotkeys::spawn_hotkeys;
pub use input::InputRecorder;
pub use screen::ScreenRecorder;
pub use targets::{focus_window, list_displays, list_windows, window_rect};

use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};

/// Make the process per-monitor DPI aware so all coordinates are physical pixels.
pub fn init_platform() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Hide (or show) every top-level window of this process from screen capture.
pub fn set_app_windows_excluded(excluded: bool) {
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            let aff = if lp.0 != 0 { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
            let _ = SetWindowDisplayAffinity(hwnd, aff);
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(excluded as isize));
    }
}

/// Keep a window above every normal window (HUD, area overlay).
pub fn set_window_topmost(hwnd: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE};
    // async: never re-enter the UI framework's window procedure from inside its own callbacks
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as _),
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

/// Hide a window completely (no taskbar entry) or bring it back to the front.
pub fn set_window_shown(hwnd: isize, show: bool) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
    use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, ShowWindowAsync, SW_HIDE, SW_RESTORE};
    // async variants: the window procedure runs later, not inside the caller's UI callback
    unsafe {
        let h = HWND(hwnd as _);
        // No show/hide/minimize animations for windows we hide and bring back ourselves: an
        // animation cut short by the next hide left a "ghost" frame (shadow) on screen after a
        // recording.
        let off: windows::core::BOOL = true.into();
        let _ = DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as *const _, std::mem::size_of_val(&off) as u32);
        if show {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        } else if IsWindowVisible(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_HIDE);
        }
    }
}

/// Windows needs no runtime permission prompts for screen capture.
pub fn permissions_ok() -> bool {
    true
}

/// Put a file on the clipboard (like Ctrl+C in Explorer), so it can be pasted into chats / mail.
pub fn copy_file_to_clipboard(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
    use windows::Win32::UI::Shell::DROPFILES;
    const CF_HDROP: u32 = 15;
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let full = abs.to_string_lossy().to_string();
    let s = full.strip_prefix("\\\\?\\").unwrap_or(&full).to_string();
    let wide: Vec<u16> = std::ffi::OsStr::new(&s).encode_wide().chain([0u16, 0u16]).collect();
    let header = std::mem::size_of::<DROPFILES>();
    let bytes = header + wide.len() * 2;
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes)?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            return Err(anyhow::anyhow!("GlobalLock failed"));
        }
        let df = p as *mut DROPFILES;
        (*df).pFiles = header as u32;
        (*df).fWide = true.into();
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, p.add(header), wide.len() * 2);
        let _ = GlobalUnlock(h);
        OpenClipboard(None)?;
        let _ = EmptyClipboard();
        let r = SetClipboardData(CF_HDROP, Some(HANDLE(h.0)));
        let _ = CloseClipboard();
        r?;
    }
    Ok(())
}
