//! Win32 side of the clipboard history: the listener window (shell thread), reading and
//! writing the clipboard, DIB ↔ PNG through WIC, focus + Ctrl+V injection.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::OnceLock;

use windows::core::{GUID, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, GENERIC_READ, GENERIC_WRITE, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB, DIB_RGB_COLORS, HGDIOBJ, HPALETTE,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;

use kinora_shell_core::{runtime, settings, shell, util};

use super::{Item, ItemKind};

// ---- formats ---------------------------------------------------------------------------------

struct Formats {
    html: u32,
    rtf: u32,
    png: u32,
    exclude: u32,
    can_include: u32,
    viewer_ignore: u32,
    drop_effect: u32,
}

fn reg(name: &str) -> u32 {
    let w = util::wide(name);
    unsafe { RegisterClipboardFormatW(PCWSTR(w.as_ptr())) }
}

fn fmts() -> &'static Formats {
    static F: OnceLock<Formats> = OnceLock::new();
    F.get_or_init(|| Formats {
        html: reg("HTML Format"),
        rtf: reg("Rich Text Format"),
        png: reg("PNG"),
        exclude: reg("ExcludeClipboardContentFromMonitorProcessing"),
        can_include: reg("CanIncludeInClipboardHistory"),
        viewer_ignore: reg("Clipboard Viewer Ignore"),
        drop_effect: reg("Preferred DropEffect"),
    })
}

// ---- listener window -------------------------------------------------------------------------

static LISTENER: AtomicIsize = AtomicIsize::new(0);
/// Clipboard sequence number produced by our own writes (ignored by the listener).
static OWN_SEQ: AtomicU32 = AtomicU32::new(0);
const CLASS: &str = "Kinora.ClipboardListener";

fn listener() -> HWND {
    HWND(LISTENER.load(Ordering::SeqCst) as *mut _)
}

/// Is the listener window up?
pub(super) fn listening() -> bool {
    LISTENER.load(Ordering::SeqCst) != 0
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if m == WM_CLIPBOARDUPDATE {
        if catch_unwind(AssertUnwindSafe(capture)).is_err() {
            util::log("clipboard: panic while reading the clipboard (ignored)");
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

/// Create the message-only listener window (shell thread).
pub(super) fn start_listener() {
    if listening() {
        return;
    }
    let _ = fmts();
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
        let h = CreateWindowExW(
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
        );
        let Ok(h) = h else {
            util::log("clipboard: could not create the listener window");
            return;
        };
        LISTENER.store(h.0 as isize, Ordering::SeqCst);
        if AddClipboardFormatListener(h).is_err() {
            util::log("clipboard: AddClipboardFormatListener failed");
        }
        // Don't import what is already on the clipboard.
        OWN_SEQ.store(GetClipboardSequenceNumber(), Ordering::SeqCst);
    }
}

/// Remove the listener window (shell thread).
pub(super) fn stop_listener() {
    let h = listener();
    if h.0.is_null() {
        return;
    }
    LISTENER.store(0, Ordering::SeqCst);
    unsafe {
        let _ = RemoveClipboardFormatListener(h);
        let _ = DestroyWindow(h);
    }
}

// ---- reading ---------------------------------------------------------------------------------

struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open_clipboard(owner: HWND) -> Option<Open> {
    for _ in 0..6 {
        if unsafe { OpenClipboard(Some(owner)) }.is_ok() {
            return Some(Open);
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    None
}

fn available(fmt: u32) -> bool {
    unsafe { IsClipboardFormatAvailable(fmt) }.is_ok()
}

/// Raw bytes of a clipboard format (clipboard must be open), up to `max` bytes.
fn global_bytes(fmt: u32, max: usize) -> Vec<u8> {
    unsafe {
        let Ok(h) = GetClipboardData(fmt) else { return Vec::new() };
        let g = HGLOBAL(h.0);
        let n = GlobalSize(g);
        if n == 0 || n > max {
            return Vec::new();
        }
        let p = GlobalLock(g) as *const u8;
        if p.is_null() {
            return Vec::new();
        }
        let v = std::slice::from_raw_parts(p, n).to_vec();
        let _ = GlobalUnlock(g);
        v
    }
}

fn trim_nul(mut v: Vec<u8>) -> Vec<u8> {
    while v.last() == Some(&0) {
        v.pop();
    }
    v
}

/// FNV-1a.
pub(super) fn fnv(data: &[u8], seed: u64) -> u64 {
    let mut h = 1469598103934665603u64 ^ seed;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

fn utf16_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

/// Read the clipboard after `WM_CLIPBOARDUPDATE` and record it (shell thread).
fn capture() {
    let own = listener();
    if own.0.is_null() {
        return;
    }
    let seq = unsafe { GetClipboardSequenceNumber() };
    if seq == OWN_SEQ.load(Ordering::SeqCst) {
        return;
    }
    let f = fmts();
    let ignore_pw = settings::get_bool("clipboard.ignorePasswords", true);
    if ignore_pw && (available(f.exclude) || available(f.viewer_ignore)) {
        return;
    }
    let want_images = settings::get_bool("clipboard.images", true);
    let want_files = settings::get_bool("clipboard.files", true);
    let Some(_open) = open_clipboard(own) else { return };
    if ignore_pw && available(f.can_include) {
        let v = global_bytes(f.can_include, 16);
        if v.len() >= 4 && u32::from_le_bytes([v[0], v[1], v[2], v[3]]) == 0 {
            return;
        }
    }
    let mut it = Item { time: crate::unix_now(), ..Item::default() };
    unsafe {
        if let Ok(owner) = GetClipboardOwner() {
            let mut pid = 0u32;
            GetWindowThreadProcessId(owner, Some(&mut pid));
            if pid != 0 && pid != GetCurrentProcessId() {
                it.source = shell::exe_of(pid);
            }
        }
    }

    if available(u32::from(CF_HDROP.0)) {
        if !want_files {
            return;
        }
        let Ok(h) = (unsafe { GetClipboardData(u32::from(CF_HDROP.0)) }) else { return };
        let d = HDROP(h.0);
        let n = unsafe { DragQueryFileW(d, 0xFFFF_FFFF, None) };
        let mut list = Vec::new();
        for i in 0..n.min(500) {
            let len = unsafe { DragQueryFileW(d, i, None) } as usize;
            let mut buf = vec![0u16; len + 1];
            let got = unsafe { DragQueryFileW(d, i, Some(&mut buf)) } as usize;
            list.push(String::from_utf16_lossy(&buf[..got.min(len)]));
        }
        if list.is_empty() {
            return;
        }
        it.kind = ItemKind::Files;
        it.text = list.join("\n");
        it.hash = fnv(&utf16_bytes(&it.text), 7);
        super::add(it);
        return;
    }

    if available(u32::from(CF_UNICODETEXT.0)) {
        let raw = global_bytes(u32::from(CF_UNICODETEXT.0), 8 << 20);
        let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        if end == 0 || end >= 2_000_000 {
            return;
        }
        it.text = String::from_utf16_lossy(&units[..end]);
        if it.text.trim().is_empty() {
            return;
        }
        it.html = String::from_utf8(trim_nul(global_bytes(f.html, 4 << 20))).unwrap_or_default();
        it.rtf = String::from_utf8(trim_nul(global_bytes(f.rtf, 4 << 20))).unwrap_or_default();
        it.kind = ItemKind::Text;
        it.hash = fnv(&utf16_bytes(&it.text), 3);
        super::add(it);
        return;
    }

    let dib_fmt = if available(u32::from(CF_DIBV5.0)) {
        u32::from(CF_DIBV5.0)
    } else if available(u32::from(CF_DIB.0)) {
        u32::from(CF_DIB.0)
    } else {
        return;
    };
    if !want_images {
        return;
    }
    let dib = global_bytes(dib_fmt, 128 << 20);
    if dib.is_empty() {
        return;
    }
    it.kind = ItemKind::Image;
    it.hash = fnv(&dib, 5);
    if super::has_hash(ItemKind::Image, it.hash) {
        super::add(it); // moves the existing one up
        return;
    }
    it.image = format!("{:016x}.png", it.hash);
    let file = super::dir().join(&it.image);
    let _ = std::thread::Builder::new().name("kinora-clip-png".into()).spawn(move || {
        crate::background_thread();
        if let Some((w, h)) = dib_to_png(&dib, &file) {
            it.width = w;
            it.height = h;
            runtime::post(move || super::add(it));
        }
    });
}

// ---- DIB <-> PNG -----------------------------------------------------------------------------

fn rd_u32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn rd_i32(b: &[u8], o: usize) -> i32 {
    rd_u32(b, o) as i32
}
fn rd_u16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

/// Header facts of a packed DIB: `(width, height, pixel-data offset, has alpha)`.
pub(super) fn dib_layout(dib: &[u8]) -> Option<(u32, u32, usize, bool)> {
    if dib.len() < 40 {
        return None;
    }
    let size = rd_u32(dib, 0) as usize;
    let (w, h, bits, comp, used) = (rd_i32(dib, 4), rd_i32(dib, 8), rd_u16(dib, 14), rd_u32(dib, 16), rd_u32(dib, 32));
    if w <= 0 || h == 0 || !matches!(bits, 32 | 24 | 16 | 8) || size < 40 || size > dib.len() {
        return None;
    }
    let colors = if used != 0 { used as usize } else if bits <= 8 { 1usize << bits } else { 0 };
    let masks = if comp == BI_BITFIELDS.0 && size == 40 { 12 } else { 0 };
    let off = size + masks + colors * 4;
    if off >= dib.len() {
        return None;
    }
    let alpha = size >= 124 && bits == 32 && rd_u32(dib, 52) != 0;
    Some((w as u32, h.unsigned_abs(), off, alpha))
}

struct Com(bool);
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn wic() -> windows::core::Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// Encode a packed DIB as a PNG file (worker thread). Returns the size on success.
fn dib_to_png(dib: &[u8], file: &Path) -> Option<(u32, u32)> {
    let (w, h, off, alpha) = dib_layout(dib)?;
    let _com = Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok());
    let r = (|| -> windows::core::Result<()> {
        unsafe {
            let f = wic()?;
            let info = dib[..off].to_vec();
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let hb = CreateDIBSection(None, info.as_ptr() as *const BITMAPINFO, DIB_RGB_COLORS, &mut bits, None, 0)?;
            struct Obj(HGDIOBJ);
            impl Drop for Obj {
                fn drop(&mut self) {
                    unsafe {
                        let _ = DeleteObject(self.0);
                    }
                }
            }
            let _guard = Obj(hb.into());
            if bits.is_null() {
                return Err(windows::core::Error::empty());
            }
            let mut bm = BITMAP::default();
            GetObjectW(hb.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
            let need = bm.bmWidthBytes as usize * bm.bmHeight as usize;
            let n = need.min(dib.len() - off);
            std::ptr::copy_nonoverlapping(dib[off..].as_ptr(), bits as *mut u8, n);
            let opt = if alpha { WICBitmapUseAlpha } else { WICBitmapIgnoreAlpha };
            let wb = f.CreateBitmapFromHBITMAP(hb, HPALETTE::default(), opt)?;
            let st = f.CreateStream()?;
            let fw = util::wide(&file.to_string_lossy());
            st.InitializeFromFilename(PCWSTR(fw.as_ptr()), GENERIC_WRITE.0)?;
            let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
            enc.Initialize(&st, WICBitmapEncoderNoCache)?;
            let mut frame = None;
            let mut props = None;
            enc.CreateNewFrame(&mut frame, &mut props)?;
            let frame = frame.ok_or_else(windows::core::Error::empty)?;
            frame.Initialize(props.as_ref())?;
            frame.SetSize(w, h)?;
            let mut pf: GUID = if alpha { GUID_WICPixelFormat32bppBGRA } else { GUID_WICPixelFormat24bppBGR };
            frame.SetPixelFormat(&mut pf)?;
            let conv = f.CreateFormatConverter()?;
            conv.Initialize(&wb, &pf, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            frame.WriteSource(&conv, std::ptr::null())?;
            frame.Commit()?;
            enc.Commit()?;
            Ok(())
        }
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(file);
        return None;
    }
    Some((w, h))
}

fn alloc_global(data: &[u8], zero: bool) -> Option<HGLOBAL> {
    unsafe {
        let g = GlobalAlloc(if zero { GMEM_MOVEABLE | GMEM_ZEROINIT } else { GMEM_MOVEABLE }, data.len().max(1)).ok()?;
        let p = GlobalLock(g) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(g));
            return None;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
        let _ = GlobalUnlock(g);
        Some(g)
    }
}

/// `SetClipboardData` with a copy of `data` (clipboard open + emptied).
fn put(fmt: u32, data: &[u8]) -> bool {
    let Some(g) = alloc_global(data, false) else { return false };
    if unsafe { SetClipboardData(fmt, Some(HANDLE(g.0))) }.is_err() {
        unsafe {
            let _ = GlobalFree(Some(g));
        }
        return false;
    }
    true
}

/// PNG file → packed 32-bpp bottom-up DIB (`CF_DIB` bytes).
fn png_to_dib(file: &Path) -> Option<Vec<u8>> {
    unsafe {
        let f = wic().ok()?;
        let fw = util::wide(&file.to_string_lossy());
        let dec = f.CreateDecoderFromFilename(PCWSTR(fw.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok()?;
        let fr = dec.GetFrame(0).ok()?;
        let conv = f.CreateFormatConverter().ok()?;
        conv.Initialize(&fr, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        conv.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || (w as usize) * (h as usize) > 64 * 1024 * 1024 {
            return None;
        }
        let stride = w as usize * 4;
        let mut top = vec![0u8; stride * h as usize];
        conv.CopyPixels(std::ptr::null(), stride as u32, &mut top).ok()?;
        let hdr = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: h as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: top.len() as u32,
            ..Default::default()
        };
        let mut out = Vec::with_capacity(40 + top.len());
        out.extend_from_slice(std::slice::from_raw_parts(&hdr as *const _ as *const u8, std::mem::size_of::<BITMAPINFOHEADER>()));
        for y in (0..h as usize).rev() {
            out.extend_from_slice(&top[y * stride..(y + 1) * stride]);
        }
        Some(out)
    }
}

// ---- writing ---------------------------------------------------------------------------------

fn owner() -> HWND {
    let l = listener();
    if l.0.is_null() {
        runtime::host()
    } else {
        l
    }
}

/// Put an item on the clipboard (shell thread). `plain`: text only.
pub(super) fn set_clipboard(it: &Item, plain: bool) -> bool {
    let f = fmts();
    let Some(open) = open_clipboard(owner()) else { return false };
    unsafe {
        let _ = EmptyClipboard();
    }
    let mut ok = false;
    let text_utf16 = |s: &str| -> Vec<u8> {
        let mut v = utf16_bytes(s);
        v.extend_from_slice(&[0, 0]);
        v
    };
    match it.kind {
        ItemKind::Text => {
            ok = put(u32::from(CF_UNICODETEXT.0), &text_utf16(&it.text));
            if !plain {
                if !it.html.is_empty() {
                    let mut h = it.html.clone().into_bytes();
                    h.push(0);
                    put(f.html, &h);
                }
                if !it.rtf.is_empty() {
                    let mut r = it.rtf.clone().into_bytes();
                    r.push(0);
                    put(f.rtf, &r);
                }
            }
        }
        ItemKind::Files => {
            let mut list: Vec<u16> = Vec::new();
            for p in it.files() {
                list.extend(p.encode_utf16());
                list.push(0);
            }
            list.push(0);
            let df = DROPFILES { pFiles: std::mem::size_of::<DROPFILES>() as u32, pt: POINT::default(), fNC: false.into(), fWide: true.into() };
            let mut bytes = unsafe { std::slice::from_raw_parts(&df as *const _ as *const u8, std::mem::size_of::<DROPFILES>()) }.to_vec();
            bytes.extend(list.iter().flat_map(|u| u.to_le_bytes()));
            if let Some(g) = alloc_global(&bytes, true) {
                if unsafe { SetClipboardData(u32::from(CF_HDROP.0), Some(HANDLE(g.0))) }.is_ok() {
                    ok = true;
                } else {
                    unsafe {
                        let _ = GlobalFree(Some(g));
                    }
                }
                put(f.drop_effect, &DROPEFFECT_COPY.0.to_le_bytes());
            }
            if plain || !ok {
                ok = put(u32::from(CF_UNICODETEXT.0), &text_utf16(&it.text)) || ok;
            }
        }
        ItemKind::Image => {
            let file = it.image_path();
            if let Some(dib) = png_to_dib(&file) {
                ok = put(u32::from(CF_DIB.0), &dib);
            }
            if let Ok(png) = std::fs::read(&file) {
                put(f.png, &png);
            }
        }
    }
    drop(open);
    OWN_SEQ.store(unsafe { GetClipboardSequenceNumber() }, Ordering::SeqCst);
    ok
}

/// Put plain text on the clipboard (shell thread). It is recorded in the history like any
/// other copy.
pub fn set_text(s: &str) {
    let Some(_open) = open_clipboard(owner()) else { return };
    unsafe {
        let _ = EmptyClipboard();
    }
    let mut v = utf16_bytes(s);
    v.extend_from_slice(&[0, 0]);
    put(u32::from(CF_UNICODETEXT.0), &v);
}

// ---- pasting ---------------------------------------------------------------------------------

/// Bring the paste target back to the front.
pub(super) fn focus(target: isize) {
    let h = HWND(target as *mut _);
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return;
        }
        if GetForegroundWindow() != h {
            shell::activate(h);
        }
    }
}

/// Release held modifiers (Win from Win+V, Alt, Shift from Shift+Enter) and type Ctrl+V.
pub(super) fn send_ctrl_v() {
    let key = |vk: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    let mut v = Vec::new();
    for vk in [VK_LWIN, VK_RWIN, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT] {
        if unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0 {
            v.push(key(vk, true));
        }
    }
    v.extend([key(VK_CONTROL, false), key(VK_V, false), key(VK_V, true), key(VK_CONTROL, true)]);
    unsafe { SendInput(&v, std::mem::size_of::<INPUT>() as i32) };
}

// ---- time --------------------------------------------------------------------------------------

/// Local time (`today`) or short date of a unix time, in the user's Windows locale.
pub(super) fn local_time_text(t: i64, today: bool) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (t + 11_644_473_600) as u64 * 10_000_000;
    let ft = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut buf = [0u16; 64];
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let n = if today {
            GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut buf))
        } else {
            GetDateFormatEx(PCWSTR::null(), DATE_SHORTDATE, Some(&local), PCWSTR::null(), Some(&mut buf), PCWSTR::null())
        };
        util::from_wide(&buf[..n.max(0) as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dib_header() {
        let mut d = vec![0u8; 40 + 16];
        d[0..4].copy_from_slice(&40u32.to_le_bytes());
        d[4..8].copy_from_slice(&2i32.to_le_bytes());
        d[8..12].copy_from_slice(&(-2i32).to_le_bytes());
        d[14..16].copy_from_slice(&32u16.to_le_bytes());
        assert_eq!(dib_layout(&d), Some((2, 2, 40, false)));
        d[14..16].copy_from_slice(&8u16.to_le_bytes()); // palette of 256 → no pixels left
        assert_eq!(dib_layout(&d), None);
        assert_eq!(dib_layout(&d[..20]), None);
    }

    #[test]
    fn hashes_differ_by_seed() {
        assert_ne!(fnv(b"abc", 3), fnv(b"abc", 5));
        assert_eq!(fnv(b"abc", 3), fnv(b"abc", 3));
    }
}
