//! A tiny clipboard listener for link hints (independent of the clipboard history, which may be
//! off): a message-only window gets `WM_CLIPBOARDUPDATE`, reads short Unicode text only, never
//! what password managers mark as private, never Kinora's own copies.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, GetClipboardData, GetClipboardOwner, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowThreadProcessId, RegisterClassExW, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_CLIPBOARDUPDATE, WNDCLASSEXW,
};

use kinora_shell_core::{runtime, util};

use crate::matchers::MAX_CLIP_CHARS;

static WIN: AtomicIsize = AtomicIsize::new(0);
const CLASS: &str = "Kinora.HintsClipboard";

fn private_formats() -> &'static [u32; 2] {
    static F: OnceLock<[u32; 2]> = OnceLock::new();
    F.get_or_init(|| {
        let reg = |n: &str| {
            let w = util::wide(n);
            unsafe { RegisterClipboardFormatW(PCWSTR(w.as_ptr())) }
        };
        [reg("ExcludeClipboardContentFromMonitorProcessing"), reg("Clipboard Viewer Ignore")]
    })
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_CLIPBOARDUPDATE {
        // Let the copying app finish (and release the clipboard) first.
        runtime::after(120, || read_with_retry(0));
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

fn read_with_retry(tries: u32) {
    match read_text() {
        Ok(Some(t)) => crate::on_copied_text(&t),
        Ok(None) => {}
        Err(()) if tries < 3 => {
            runtime::after(150, move || read_with_retry(tries + 1));
        }
        Err(()) => {}
    }
}

/// Short text now on the clipboard (`Err` = busy, try again).
fn read_text() -> Result<Option<String>, ()> {
    let own = HWND(WIN.load(Ordering::SeqCst) as *mut _);
    if own.0.is_null() {
        return Ok(None);
    }
    unsafe {
        for f in private_formats() {
            if *f != 0 && IsClipboardFormatAvailable(*f).is_ok() {
                return Ok(None);
            }
        }
        if IsClipboardFormatAvailable(u32::from(CF_UNICODETEXT.0)).is_err() {
            return Ok(None);
        }
        if let Ok(owner) = GetClipboardOwner() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(owner, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                return Ok(None);
            }
        }
        if OpenClipboard(Some(own)).is_err() {
            return Err(());
        }
        let text = (|| {
            let h = GetClipboardData(u32::from(CF_UNICODETEXT.0)).ok()?;
            let g = HGLOBAL(h.0);
            let n = GlobalSize(g);
            if n < 2 || n > (MAX_CLIP_CHARS + 64) * 2 {
                return None;
            }
            let p = GlobalLock(g) as *const u16;
            if p.is_null() {
                return None;
            }
            let units = std::slice::from_raw_parts(p, n / 2);
            let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
            let s = String::from_utf16_lossy(&units[..end]);
            let _ = GlobalUnlock(g);
            Some(s)
        })();
        let _ = CloseClipboard();
        Ok(text)
    }
}

/// Start listening (shell thread).
pub fn start() {
    if WIN.load(Ordering::SeqCst) != 0 {
        return;
    }
    let _ = private_formats();
    unsafe {
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let cls = util::wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: inst.into(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly when already registered
        let Ok(h) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(inst.into()),
            None,
        ) else {
            util::log("hints: could not create the clipboard window");
            return;
        };
        if AddClipboardFormatListener(h).is_err() {
            util::log("hints: AddClipboardFormatListener failed");
            let _ = DestroyWindow(h);
            return;
        }
        WIN.store(h.0 as isize, Ordering::SeqCst);
    }
}

/// Stop listening (shell thread).
pub fn stop() {
    let h = HWND(WIN.swap(0, Ordering::SeqCst) as *mut _);
    if h.0.is_null() {
        return;
    }
    unsafe {
        let _ = RemoveClipboardFormatListener(h);
        let _ = DestroyWindow(h);
    }
}

/// Listening?
pub fn running() -> bool {
    WIN.load(Ordering::SeqCst) != 0
}
