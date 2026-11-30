//! Clipboard helpers for pasting a snippet: save everything on it, put text on it (marked so
//! clipboard-history tools skip it), and put the saved content back. Shell thread (the clipboard
//! is opened for the shell host window).

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::Memory::*;

/// Saved clipboard content: (format, bytes) for every memory-based format.
pub struct Saved(Vec<(u32, Vec<u8>)>);

/// GDI / owner-drawn formats whose data is not a memory block (not saved).
const SKIP: [u32; 8] = [2, 3, 9, 14, 0x80, 0x82, 0x83, 0x8E];
const CF_UNICODETEXT: u32 = 13;
/// Do not save more than this (big images): the clipboard is then left as the snippet.
const MAX_BYTES: usize = 64 << 20;

struct Open;
impl Open {
    fn new() -> Option<Open> {
        let owner = kinora_shell_core::runtime::host();
        for _ in 0..10 {
            if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
                return Some(Open);
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        None
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn global_bytes(h: HANDLE) -> Option<Vec<u8>> {
    unsafe {
        let g = HGLOBAL(h.0);
        let n = GlobalSize(g);
        if n == 0 {
            return Some(Vec::new());
        }
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return None;
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(g);
        Some(v)
    }
}

fn put(format: u32, data: &[u8]) -> bool {
    unsafe {
        let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)) else { return false };
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        if SetClipboardData(format, Some(HANDLE(g.0))).is_err() {
            let _ = GlobalFree(Some(g));
            return false;
        }
        true
    }
}

/// Mark the content so clipboard history (Windows' and Kinora's) does not record it.
fn mark_private() {
    unsafe {
        for name in [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("CanIncludeInClipboardHistory"), w!("CanUploadToCloudClipboard")] {
            let f = RegisterClipboardFormatW(name);
            if f != 0 {
                put(f, &0u32.to_le_bytes());
            }
        }
    }
}

/// Text on the clipboard now.
pub fn read_text() -> Option<String> {
    let _o = Open::new()?;
    unsafe {
        let h = GetClipboardData(CF_UNICODETEXT).ok()?;
        let b = global_bytes(h)?;
        let w: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).take_while(|&c| c != 0).collect();
        Some(String::from_utf16_lossy(&w))
    }
}

/// Save every memory-based format (None when it cannot be opened or is too big).
pub fn save() -> Option<Saved> {
    let _o = Open::new()?;
    let mut v = Vec::new();
    let mut total = 0usize;
    unsafe {
        let mut f = EnumClipboardFormats(0);
        while f != 0 {
            if !SKIP.contains(&f) {
                if let Ok(h) = GetClipboardData(f) {
                    if let Some(b) = global_bytes(h) {
                        total += b.len();
                        if total > MAX_BYTES {
                            return None;
                        }
                        v.push((f, b));
                    }
                }
            }
            f = EnumClipboardFormats(f);
        }
    }
    Some(Saved(v))
}

/// Put text on the clipboard. Returns the clipboard sequence number after the change.
pub fn set_text(text: &str) -> Option<u32> {
    let _o = Open::new()?;
    unsafe {
        EmptyClipboard().ok()?;
        let bytes: Vec<u8> = text.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect();
        if !put(CF_UNICODETEXT, &bytes) {
            return None;
        }
        mark_private();
    }
    drop(_o);
    Some(unsafe { GetClipboardSequenceNumber() })
}

/// Put the saved content back, unless something else was copied since `seq`.
pub fn restore_if_unchanged(s: Saved, seq: u32) {
    if unsafe { GetClipboardSequenceNumber() } != seq {
        return;
    }
    let Some(_o) = Open::new() else { return };
    unsafe {
        if EmptyClipboard().is_err() {
            return;
        }
        for (f, b) in &s.0 {
            put(*f, b);
        }
        mark_private();
    }
}
