//! Global mouse / keyboard events via low-level hooks, plus cursor shape tracking.

use super::cursor_image::{capture_cursor, system_kind};
use crate::{CursorBitmap, RawInput};
use crossbeam_channel::{unbounded, Receiver, Sender};
use kinora_project::MouseButton;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetClassNameW, GetCursorInfo, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo,
    GetMessageW, GetWindowLongW, GetWindowThreadProcessId, PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    CURSORINFO, CURSOR_SHOWING, GUITHREADINFO, GWL_STYLE, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
    WM_XBUTTONUP,
};

enum Raw {
    Move(Instant, i32, i32),
    Button(Instant, i32, i32, MouseButton, bool),
    /// x, y, horizontal notches, vertical notches
    Wheel(Instant, i32, i32, f32, f32),
    Key(Instant, u32, bool),
}

static SINK: Mutex<Option<Sender<Raw>>> = Mutex::new(None);

fn emit(r: Raw) {
    if let Some(tx) = SINK.lock().as_ref() {
        let _ = tx.send(r);
    }
}

unsafe extern "system" fn mouse_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let ms = &*(l.0 as *const MSLLHOOKSTRUCT);
        let now = Instant::now();
        let (x, y) = (ms.pt.x, ms.pt.y);
        match w.0 as u32 {
            WM_MOUSEMOVE => emit(Raw::Move(now, x, y)),
            WM_LBUTTONDOWN => emit(Raw::Button(now, x, y, MouseButton::Left, true)),
            WM_LBUTTONUP => emit(Raw::Button(now, x, y, MouseButton::Left, false)),
            WM_RBUTTONDOWN => emit(Raw::Button(now, x, y, MouseButton::Right, true)),
            WM_RBUTTONUP => emit(Raw::Button(now, x, y, MouseButton::Right, false)),
            WM_MBUTTONDOWN => emit(Raw::Button(now, x, y, MouseButton::Middle, true)),
            WM_MBUTTONUP => emit(Raw::Button(now, x, y, MouseButton::Middle, false)),
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let b = if (ms.mouseData >> 16) & 0xffff == 2 { MouseButton::X2 } else { MouseButton::X1 };
                emit(Raw::Button(now, x, y, b, w.0 as u32 == WM_XBUTTONDOWN));
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let notches = ((ms.mouseData >> 16) as u16 as i16) as f32 / 120.0;
                if w.0 as u32 == WM_MOUSEWHEEL {
                    emit(Raw::Wheel(now, x, y, 0.0, notches));
                } else {
                    emit(Raw::Wheel(now, x, y, notches, 0.0));
                }
            }
            _ => {}
        }
    }
    CallNextHookEx(None, code, w, l)
}

unsafe extern "system" fn key_proc(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
        let now = Instant::now();
        match w.0 as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => emit(Raw::Key(now, k.vkCode, true)),
            WM_KEYUP | WM_SYSKEYUP => emit(Raw::Key(now, k.vkCode, false)),
            _ => {}
        }
    }
    CallNextHookEx(None, code, w, l)
}

pub struct InputRecorder {
    hook_tid: u32,
    hook_thread: Option<JoinHandle<()>>,
    collector: Option<JoinHandle<RawInput>>,
    shape_stop: Arc<AtomicBool>,
    shapes: Option<JoinHandle<(Vec<(Instant, String)>, Vec<CursorBitmap>)>>,
}

impl InputRecorder {
    /// `keys`: install the keyboard hook (shortcuts only, see [`crate::keys`]); `clicks`:
    /// keep button and wheel events (pointer moves are always kept).
    pub fn start(keys: bool, clicks: bool) -> anyhow::Result<Self> {
        let (tx, rx) = unbounded::<Raw>();
        *SINK.lock() = Some(tx);
        let (tid_tx, tid_rx) = crossbeam_channel::bounded::<u32>(1);
        let hook_thread = std::thread::Builder::new().name("kinora-hooks".into()).spawn(move || unsafe {
            let hinst = GetModuleHandleW(None).ok();
            let mh = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinst.map(|h| h.into()), 0);
            let kh = keys.then(|| SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_proc), hinst.map(|h| h.into()), 0));
            if mh.is_err() {
                log::error!("mouse hook failed: {mh:?}");
            }
            let _ = tid_tx.send(GetCurrentThreadId());
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            if let Ok(h) = mh {
                let _ = UnhookWindowsHookEx(h);
            }
            if let Some(Ok(h)) = kh {
                let _ = UnhookWindowsHookEx(h);
            }
        })?;
        let hook_tid = tid_rx.recv_timeout(Duration::from_secs(3)).unwrap_or(0);

        // initial position
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
        }
        emit(Raw::Move(Instant::now(), p.x, p.y));

        let collector = std::thread::Builder::new().name("kinora-input".into()).spawn(move || collect(rx, clicks))?;

        let shape_stop = Arc::new(AtomicBool::new(false));
        let st = shape_stop.clone();
        let shapes = std::thread::Builder::new().name("kinora-cursor".into()).spawn(move || track_shapes(st))?;

        Ok(Self { hook_tid, hook_thread: Some(hook_thread), collector: Some(collector), shape_stop, shapes: Some(shapes) })
    }

    pub fn stop(mut self) -> RawInput {
        unsafe {
            let _ = PostThreadMessageW(self.hook_tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.hook_thread.take() {
            let _ = h.join();
        }
        *SINK.lock() = None; // closes the channel -> collector finishes
        self.shape_stop.store(true, Ordering::Relaxed);
        let mut raw = self.collector.take().and_then(|h| h.join().ok()).unwrap_or_default();
        if let Some((shapes, images)) = self.shapes.take().and_then(|h| h.join().ok()) {
            raw.shapes = shapes;
            raw.images = images;
        }
        raw
    }
}

fn collect(rx: Receiver<Raw>, clicks: bool) -> RawInput {
    let mut out = RawInput::default();
    let mut keys = crate::keys::ShortcutFilter::new();
    while let Ok(ev) = rx.recv() {
        match ev {
            Raw::Move(t, x, y) => out.moves.push((t, x, y)),
            Raw::Button(t, x, y, b, d) => {
                out.moves.push((t, x, y));
                if clicks {
                    out.buttons.push((t, x, y, b, d));
                }
            }
            Raw::Wheel(t, x, y, dx, dy) => {
                if clicks && (dx != 0.0 || dy != 0.0) {
                    out.wheels.push((t, x, y, dx, dy));
                }
            }
            // shortcuts only — never plain typing, nothing while a password box has the focus
            Raw::Key(t, vk, down) => {
                if let Some(label) = keys.key_with(vk, down, focus_is_password) {
                    out.keys.push((t, label));
                }
            }
        }
    }
    out
}

/// Is the keyboard focus in a Win32 password edit box (ES_PASSWORD)? Browsers and UWP apps
/// don't expose this cheaply; there the shortcut-only rule is the protection.
fn focus_is_password() -> bool {
    // SAFETY: plain Win32 queries on window handles; no pointers are kept.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_invalid() {
            return false;
        }
        let tid = GetWindowThreadProcessId(fg, None);
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        if GetGUIThreadInfo(tid, &mut gi).is_err() || gi.hwndFocus.is_invalid() {
            return false;
        }
        const ES_PASSWORD: u32 = 0x20;
        if GetWindowLongW(gi.hwndFocus, GWL_STYLE) as u32 & ES_PASSWORD == 0 {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(gi.hwndFocus, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n.min(64)]).to_ascii_lowercase().contains("edit")
    }
}

fn track_shapes(stop: Arc<AtomicBool>) -> (Vec<(Instant, String)>, Vec<CursorBitmap>) {
    let mut shapes: Vec<(Instant, String)> = vec![];
    let mut images: Vec<CursorBitmap> = vec![];
    let mut by_handle: HashMap<usize, String> = HashMap::new();
    let mut by_hash: HashMap<u64, String> = HashMap::new();
    let mut last = String::new();
    while !stop.load(Ordering::Relaxed) {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        let ok = unsafe { GetCursorInfo(&mut ci).is_ok() };
        if ok {
            let id = if ci.flags.0 & CURSOR_SHOWING.0 == 0 || ci.hCursor.is_invalid() {
                "hidden".to_string()
            } else {
                let h = ci.hCursor.0 as usize;
                if let Some(id) = by_handle.get(&h) {
                    id.clone()
                } else if let Some(bmp) = capture_cursor(ci.hCursor) {
                    let hash = fxhash(&bmp.rgba);
                    let id = if let Some(id) = by_hash.get(&hash) {
                        id.clone()
                    } else {
                        let id = format!("c{}", images.len());
                        let mut png = vec![];
                        let img = image::RgbaImage::from_raw(bmp.width, bmp.height, bmp.rgba).unwrap();
                        let _ = img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png);
                        images.push(CursorBitmap {
                            id: id.clone(),
                            png,
                            width: bmp.width,
                            height: bmp.height,
                            hotspot_x: bmp.hot_x,
                            hotspot_y: bmp.hot_y,
                            kind: system_kind(ci.hCursor),
                        });
                        by_hash.insert(hash, id.clone());
                        id
                    };
                    by_handle.insert(h, id.clone());
                    id
                } else {
                    last.clone()
                }
            };
            if id != last && !id.is_empty() {
                shapes.push((Instant::now(), id.clone()));
                last = id;
            }
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    (shapes, images)
}

fn fxhash(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
