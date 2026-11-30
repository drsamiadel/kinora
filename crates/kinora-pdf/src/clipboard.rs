//! Read an image from the Windows clipboard as PNG bytes (registered "PNG" format first, then
//! `CF_DIBV5` / `CF_DIB`, which is what screenshots and most apps put there).

use crate::render::{dib_to_bmp, parse_bmp, Bitmap};

/// PNG bytes of the clipboard image, if any. Call from the UI thread (opens the clipboard briefly).
#[cfg(windows)]
pub fn image_png() -> Option<Vec<u8>> {
    use windows::core::w;
    use windows::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW};
    use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    const CF_DIB: u32 = 8;
    const CF_DIBV5: u32 = 17;

    // SAFETY: standard clipboard protocol; the data handle is only read while locked and the
    // clipboard is closed on every path.
    unsafe {
        let mut opened = false;
        for _ in 0..5 {
            if OpenClipboard(None).is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if !opened {
            return None;
        }
        let read = |fmt: u32| -> Option<Vec<u8>> {
            IsClipboardFormatAvailable(fmt).ok()?;
            let h: HANDLE = GetClipboardData(fmt).ok()?;
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g);
            if p.is_null() {
                return None;
            }
            let n = GlobalSize(g);
            let v = std::slice::from_raw_parts(p as *const u8, n).to_vec();
            let _ = GlobalUnlock(g);
            Some(v)
        };
        let png_fmt = RegisterClipboardFormatW(w!("PNG"));
        let result = read(png_fmt)
            .filter(|b| b.starts_with(b"\x89PNG"))
            .or_else(|| read(CF_DIBV5).or_else(|| read(CF_DIB)).and_then(|dib| dib_to_bmp(&dib)).and_then(|bmp| parse_bmp(&bmp).ok()).and_then(|b: Bitmap| b.to_png().ok()));
        let _ = CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn image_png() -> Option<Vec<u8>> {
    None
}
