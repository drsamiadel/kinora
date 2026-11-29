//! macOS backend: ScreenCaptureKit screen video (cursor excluded, Kinora's own windows excluded),
//! cursor / click polling, a listen-only event tap for shortcut keys, Carbon global hotkeys,
//! CoreGraphics display and window lists.
//!
//! Coordinates follow the Windows backend's convention of "physical pixels in virtual-desktop
//! space": a display whose top-left is at (ox, oy) points with backing scale `s` has its pixel
//! origin at (ox * s, oy * s), and a point inside it maps to origin + (p - o) * s.

use crate::{CursorBitmap, DisplayInfo, HotkeyAction, RawInput, WindowInfo};
use anyhow::{anyhow, Result};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use kinora_project::MouseButton;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyClass, AnyObject, NSObject, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, AllocAnyThread, DefinedClass};
use objc2_core_foundation::{CGPoint, CGRect};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayModeGetPixelWidth, CGEventCreate,
    CGEventGetLocation, CGGetActiveDisplayList, CGGetOnlineDisplayList, CGMainDisplayID,
};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCRunningApplication, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamOutput, SCStreamOutputType, SCWindow,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ffi::c_void;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------- raw C APIs

#[link(name = "CoreGraphics", kind = "framework")]
extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> *const c_void;
    fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        mask: u64,
        callback: extern "C" fn(*mut c_void, u32, *mut c_void, *mut c_void) -> *mut c_void,
        user_info: *mut c_void,
    ) -> *mut c_void;
    fn CGEventTapEnable(tap: *mut c_void, enable: bool);
    fn CGEventGetIntegerValueField(event: *mut c_void, field: u32) -> i64;
    fn CGEventGetFlags(event: *mut c_void) -> u64;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopCommonModes: *const c_void;
    fn CFMachPortCreateRunLoopSource(alloc: *const c_void, port: *mut c_void, order: isize) -> *mut c_void;
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopAddSource(rl: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: *mut c_void);
    fn CFRelease(cf: *const c_void);
}

#[repr(C)]
#[derive(Clone, Copy)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

#[repr(C)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn RegisterEventHotKey(
        code: u32,
        modifiers: u32,
        id: EventHotKeyID,
        target: *mut c_void,
        options: u32,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32,
        num_types: u32,
        list: *const EventTypeSpec,
        user_data: *mut c_void,
        out_ref: *mut *mut c_void,
    ) -> i32;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        desired_type: u32,
        actual_type: *mut u32,
        buffer_size: usize,
        actual_size: *mut usize,
        data: *mut c_void,
    ) -> i32;
}

const fn fourcc(s: &[u8; 4]) -> u32 {
    ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32
}

// ---------------------------------------------------------------- platform

/// Ask for Screen Recording permission up front (shows the system prompt once).
pub fn init_platform() {
    unsafe {
        if !CGPreflightScreenCaptureAccess() {
            CGRequestScreenCaptureAccess();
        }
    }
}

pub fn permissions_ok() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Kinora's windows are excluded from capture by the ScreenCaptureKit content filter.
pub fn set_app_windows_excluded(_excluded: bool) {}

fn ns_window(view: isize) -> Option<Retained<AnyObject>> {
    if view == 0 {
        return None;
    }
    let view = view as *mut AnyObject;
    unsafe { msg_send![view, window] }
}

/// Keep a window above normal windows (HUD, area overlay). `handle` is the NSView pointer.
pub fn set_window_topmost(handle: isize) {
    if let Some(w) = ns_window(handle) {
        unsafe {
            let _: () = msg_send![&*w, setLevel: 101isize]; // NSPopUpMenuWindowLevel
            // also follow the user across Spaces / full-screen apps
            let _: () = msg_send![&*w, setCollectionBehavior: (1usize << 0) | (1usize << 8)];
        }
    }
}

/// Hide a window or bring it back. Deferred to the next run-loop turn so AppKit never
/// re-enters the UI framework from inside one of its own callbacks.
pub fn set_window_shown(handle: isize, show: bool) {
    if let Some(w) = ns_window(handle) {
        unsafe {
            let nil: *mut AnyObject = std::ptr::null_mut();
            let s: Sel = if show { sel!(makeKeyAndOrderFront:) } else { sel!(orderOut:) };
            let _: () = msg_send![&*w, performSelector: s, withObject: nil, afterDelay: 0.0f64];
            if show {
                if let Some(cls) = AnyClass::get(c"NSApplication") {
                    let app: *mut AnyObject = msg_send![cls, sharedApplication];
                    let _: () = msg_send![app, activateIgnoringOtherApps: true];
                }
            }
        }
    }
}

/// Put a file on the pasteboard (like ⌘C in Finder) so it can be pasted into chats / mail.
pub fn copy_file_to_clipboard(path: &std::path::Path) -> Result<()> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    autoreleasepool(|_| unsafe {
        let s = NSString::from_str(&abs.to_string_lossy());
        let url_cls = AnyClass::get(c"NSURL").ok_or_else(|| anyhow!("NSURL missing"))?;
        let url: Retained<AnyObject> = msg_send![url_cls, fileURLWithPath: &*s];
        let arr = NSArray::from_retained_slice(&[url]);
        let pb_cls = AnyClass::get(c"NSPasteboard").ok_or_else(|| anyhow!("NSPasteboard missing"))?;
        let pb: Retained<AnyObject> = msg_send![pb_cls, generalPasteboard];
        let _: isize = msg_send![&*pb, clearContents];
        let ok: bool = msg_send![&*pb, writeObjects: &*arr];
        if ok {
            Ok(())
        } else {
            Err(anyhow!("pasteboard refused the file"))
        }
    })
}

// ---------------------------------------------------------------- displays & windows

struct Disp {
    info: DisplayInfo,
    origin: CGPoint,
    size_pt: (f64, f64),
}

fn displays_raw() -> Vec<Disp> {
    let mut ids = [0 as CGDirectDisplayID; 16];
    let mut n = 0u32;
    let main = CGMainDisplayID();
    unsafe {
        let _ = CGGetActiveDisplayList(16, ids.as_mut_ptr(), &mut n);
        // the active list can come back empty (e.g. display asleep, remote session): fall back
        if n == 0 {
            let _ = CGGetOnlineDisplayList(16, ids.as_mut_ptr(), &mut n);
        }
    }
    if n == 0 && main != 0 {
        ids[0] = main;
        n = 1;
    }
    let mut out = vec![];
    for &id in &ids[..n as usize] {
        let b: CGRect = CGDisplayBounds(id);
        let mode = CGDisplayCopyDisplayMode(id);
        let pw = CGDisplayModeGetPixelWidth(mode.as_deref()) as f64;
        let scale = if b.size.width > 0.0 && pw > 0.0 { pw / b.size.width } else { 1.0 };
        out.push(Disp {
            info: DisplayInfo {
                id: id as u64,
                name: String::new(),
                x: (b.origin.x * scale).round() as i32,
                y: (b.origin.y * scale).round() as i32,
                width: (b.size.width * scale).round() as u32,
                height: (b.size.height * scale).round() as u32,
                scale,
                primary: id == main,
            },
            origin: b.origin,
            size_pt: (b.size.width, b.size.height),
        });
    }
    out.sort_by_key(|d| (!d.info.primary, d.info.x, d.info.y));
    out
}

pub fn list_displays() -> Vec<DisplayInfo> {
    displays_raw()
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let mut info = d.info;
            info.name = format!("Display {} · {}×{}", i + 1, info.width, info.height);
            info
        })
        .collect()
}

/// Global point (top-left origin, points) to Kinora pixel space.
fn pt_to_px(ds: &[Disp], x: f64, y: f64) -> (i32, i32) {
    let d = ds
        .iter()
        .find(|d| x >= d.origin.x && x < d.origin.x + d.size_pt.0 && y >= d.origin.y && y < d.origin.y + d.size_pt.1)
        .or_else(|| ds.first());
    match d {
        Some(d) => (
            d.info.x + ((x - d.origin.x) * d.info.scale).round() as i32,
            d.info.y + ((y - d.origin.y) * d.info.scale).round() as i32,
        ),
        None => (x.round() as i32, y.round() as i32),
    }
}

struct WinRow {
    id: u64,
    pid: i32,
    title: String,
    owner: String,
    layer: i64,
    bounds: (f64, f64, f64, f64),
}

fn num(d: &NSDictionary<NSString, AnyObject>, k: &str) -> Option<f64> {
    let v = d.objectForKey(&NSString::from_str(k))?;
    let n: &NSNumber = v.downcast_ref()?;
    Some(n.doubleValue())
}

fn string(d: &NSDictionary<NSString, AnyObject>, k: &str) -> Option<String> {
    let v = d.objectForKey(&NSString::from_str(k))?;
    let s: &NSString = v.downcast_ref()?;
    Some(s.to_string())
}

fn window_rows(option: u32, relative: u32) -> Vec<WinRow> {
    autoreleasepool(|_| unsafe {
        let p = CGWindowListCopyWindowInfo(option, relative);
        if p.is_null() {
            return vec![];
        }
        // CFArray is toll-free bridged to NSArray; take ownership of the +1 reference
        let arr: Retained<NSArray<NSDictionary<NSString, AnyObject>>> =
            Retained::from_raw(p as *mut NSArray<NSDictionary<NSString, AnyObject>>).unwrap();
        let mut out = vec![];
        for d in arr.iter() {
            let Some(bd) = d.objectForKey(&NSString::from_str("kCGWindowBounds")) else { continue };
            let Some(bd) = bd.downcast_ref::<NSDictionary>() else { continue };
            let bd: &NSDictionary<NSString, AnyObject> = &*(bd as *const NSDictionary as *const NSDictionary<NSString, AnyObject>);
            out.push(WinRow {
                id: num(&d, "kCGWindowNumber").unwrap_or(0.0) as u64,
                pid: num(&d, "kCGWindowOwnerPID").unwrap_or(0.0) as i32,
                title: string(&d, "kCGWindowName").unwrap_or_default(),
                owner: string(&d, "kCGWindowOwnerName").unwrap_or_default(),
                layer: num(&d, "kCGWindowLayer").unwrap_or(0.0) as i64,
                bounds: (
                    num(bd, "X").unwrap_or(0.0),
                    num(bd, "Y").unwrap_or(0.0),
                    num(bd, "Width").unwrap_or(0.0),
                    num(bd, "Height").unwrap_or(0.0),
                ),
            });
        }
        out
    })
}

fn row_rect_px(ds: &[Disp], r: &WinRow) -> (i32, i32, u32, u32) {
    let (x, y, w, h) = r.bounds;
    let (x0, y0) = pt_to_px(ds, x, y);
    let scale = ds
        .iter()
        .find(|d| {
            let (cx, cy) = (x + w / 2.0, y + h / 2.0);
            cx >= d.origin.x && cx < d.origin.x + d.size_pt.0 && cy >= d.origin.y && cy < d.origin.y + d.size_pt.1
        })
        .map(|d| d.info.scale)
        .unwrap_or(1.0);
    (x0, y0, (w * scale).round() as u32, (h * scale).round() as u32)
}

const ON_SCREEN_ONLY: u32 = 1 << 0;
const INCLUDING_WINDOW: u32 = 1 << 3;
const EXCLUDE_DESKTOP: u32 = 1 << 4;

/// Cursor position in the displays' pixel space (the same space as [`DisplayInfo`] x / y).
pub fn cursor_position() -> (i32, i32) {
    let (x, y) = cursor_location();
    pt_to_px(&displays_raw(), x, y)
}

pub fn list_windows() -> Vec<WindowInfo> {
    let ds = displays_raw();
    let me = std::process::id() as i32;
    window_rows(ON_SCREEN_ONLY | EXCLUDE_DESKTOP, 0)
        .into_iter()
        .filter(|r| r.layer == 0 && r.pid != me && r.owner != "Dock" && r.owner != "Window Server")
        .filter_map(|r| {
            let (x, y, w, h) = row_rect_px(&ds, &r);
            if w <= 80 || h <= 60 {
                return None;
            }
            let title = match (r.title.is_empty(), r.owner.is_empty()) {
                (true, _) => r.owner.clone(),
                (false, true) => r.title.clone(),
                (false, false) => format!("{} — {}", r.owner, r.title),
            };
            Some(WindowInfo { id: r.id, title, x, y, width: w, height: h })
        })
        .collect()
}

/// Current pixel rect of a window: (x, y, w, h).
pub fn window_rect(id: u64) -> Option<(i32, i32, u32, u32)> {
    let ds = displays_raw();
    let r = window_rows(INCLUDING_WINDOW, id as u32).into_iter().find(|r| r.id == id)?;
    Some(row_rect_px(&ds, &r))
}

pub fn focus_window(id: u64) {
    let Some(r) = window_rows(INCLUDING_WINDOW, id as u32).into_iter().find(|r| r.id == id) else { return };
    autoreleasepool(|_| unsafe {
        if let Some(cls) = AnyClass::get(c"NSRunningApplication") {
            let app: Option<Retained<AnyObject>> = msg_send![cls, runningApplicationWithProcessIdentifier: r.pid];
            if let Some(app) = app {
                // NSApplicationActivateAllWindows
                let _: bool = msg_send![&*app, activateWithOptions: 1usize];
            }
        }
    });
    // give the window server a moment to bring it forward before capture starts
    std::thread::sleep(Duration::from_millis(150));
}

// ---------------------------------------------------------------- hotkeys (⌘⇧R / ⌘⇧P)

static HOTKEY_TX: Mutex<Option<Sender<HotkeyAction>>> = Mutex::new(None);

extern "C" fn hotkey_handler(_next: *mut c_void, event: *mut c_void, _data: *mut c_void) -> i32 {
    let mut hk = EventHotKeyID { signature: 0, id: 0 };
    let r = unsafe {
        GetEventParameter(
            event,
            fourcc(b"----"),
            fourcc(b"hkid"),
            std::ptr::null_mut(),
            std::mem::size_of::<EventHotKeyID>(),
            std::ptr::null_mut(),
            &mut hk as *mut _ as *mut c_void,
        )
    };
    if r == 0 {
        let a = if hk.id == 1 { HotkeyAction::ToggleRecording } else { HotkeyAction::TogglePause };
        if let Some(tx) = HOTKEY_TX.lock().as_ref() {
            let _ = tx.send(a);
        }
    }
    0
}

/// Global hotkeys via Carbon (no Accessibility permission needed). Must be called on the main thread.
pub fn spawn_hotkeys() -> Receiver<HotkeyAction> {
    let (tx, rx) = unbounded();
    let first = HOTKEY_TX.lock().replace(tx).is_none();
    if first {
        unsafe {
            let target = GetApplicationEventTarget();
            let spec = EventTypeSpec { event_class: fourcc(b"keyb"), event_kind: 5 }; // kEventHotKeyPressed
            let mut h = std::ptr::null_mut();
            InstallEventHandler(target, hotkey_handler, 1, &spec, std::ptr::null_mut(), &mut h);
            let mods = 0x0100 | 0x0200; // cmdKey | shiftKey
            let sig = fourcc(b"KNRA");
            let mut r1 = std::ptr::null_mut();
            let mut r2 = std::ptr::null_mut();
            if RegisterEventHotKey(15, mods, EventHotKeyID { signature: sig, id: 1 }, target, 0, &mut r1) != 0 {
                log::warn!("⌘⇧R is taken by another app");
            }
            if RegisterEventHotKey(35, mods, EventHotKeyID { signature: sig, id: 2 }, target, 0, &mut r2) != 0 {
                log::warn!("⌘⇧P is taken by another app");
            }
        }
    }
    rx
}

// ---------------------------------------------------------------- screen video (ScreenCaptureKit)

type FrameMsg = Option<(f64, Vec<u8>)>;

pub struct OutputIvars {
    tx: Sender<FrameMsg>,
    first: Arc<Mutex<Option<Instant>>>,
    t0: Mutex<Option<f64>>,
    width: u32,
    height: u32,
    closed: Arc<AtomicBool>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "KinoraStreamOutput"]
    #[ivars = OutputIvars]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn stream_did_output(&self, _stream: &SCStream, sb: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                self.on_frame(sb);
            }
        }
    }
);

impl StreamOutput {
    fn new(ivars: OutputIvars) -> Retained<Self> {
        let this = Self::alloc().set_ivars(ivars);
        unsafe { msg_send![super(this), init] }
    }

    fn on_frame(&self, sb: &CMSampleBuffer) {
        let iv = self.ivars();
        if iv.closed.load(Ordering::Relaxed) {
            return;
        }
        // idle / blank frames carry no image
        let Some(px) = (unsafe { sb.image_buffer() }) else { return };
        let pts: CMTime = unsafe { sb.presentation_time_stamp() };
        let now_s = if pts.timescale > 0 && pts.flags.contains(CMTimeFlags::Valid) {
            pts.value as f64 / pts.timescale as f64
        } else {
            0.0
        };
        let t = {
            let mut t0 = iv.t0.lock();
            if t0.is_none() {
                *t0 = Some(now_s);
                *iv.first.lock() = Some(Instant::now());
            }
            now_s - t0.unwrap()
        };
        if iv.tx.is_full() {
            return; // encoder is behind: drop this frame (its time is not recorded)
        }
        let (w, h) = (iv.width as usize, iv.height as usize);
        let mut out = vec![0u8; w * h * 4];
        unsafe {
            if CVPixelBufferLockBaseAddress(&px, CVPixelBufferLockFlags::ReadOnly) != 0 {
                return;
            }
            let base = CVPixelBufferGetBaseAddress(&px) as *const u8;
            let stride = CVPixelBufferGetBytesPerRow(&px);
            let (fw, fh) = (CVPixelBufferGetWidth(&px), CVPixelBufferGetHeight(&px));
            if !base.is_null() {
                let (cw, ch) = (fw.min(w), fh.min(h));
                for y in 0..ch {
                    std::ptr::copy_nonoverlapping(base.add(y * stride), out.as_mut_ptr().add(y * w * 4), cw * 4);
                }
            }
            CVPixelBufferUnlockBaseAddress(&px, CVPixelBufferLockFlags::ReadOnly);
        }
        let _ = iv.tx.try_send(Some((t, out)));
    }
}

fn shareable_content() -> Result<Retained<SCShareableContent>> {
    let (tx, rx) = bounded::<std::result::Result<Retained<SCShareableContent>, String>>(1);
    let block = block2::RcBlock::new(move |c: *mut SCShareableContent, e: *mut NSError| {
        let r = if !c.is_null() {
            Ok(unsafe { Retained::retain(c) }.unwrap())
        } else if !e.is_null() {
            Err(unsafe { (*e).localizedDescription() }.to_string())
        } else {
            Err("no shareable content".into())
        };
        let _ = tx.send(r);
    });
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => Err(anyhow!(
            "{e}. Allow Kinora in System Settings → Privacy & Security → Screen & System Audio Recording, then restart Kinora."
        )),
        Err(_) => Err(anyhow!("timed out asking macOS for shareable content")),
    }
}

fn wait_completion(f: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<()> {
    let (tx, rx) = bounded::<Option<String>>(1);
    let block = block2::RcBlock::new(move |e: *mut NSError| {
        let msg = if e.is_null() { None } else { Some(unsafe { (*e).localizedDescription() }.to_string()) };
        let _ = tx.send(msg);
    });
    f(&block);
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(anyhow!(e)),
        Err(_) => Err(anyhow!("timed out")),
    }
}

pub struct ScreenRecorder {
    stream: Option<Retained<SCStream>>,
    _output: Option<Retained<StreamOutput>>,
    closed: Arc<AtomicBool>,
    writer: Option<JoinHandle<Result<()>>>,
    tx: Sender<FrameMsg>,
    first: Arc<Mutex<Option<Instant>>>,
    frames: Arc<AtomicU64>,
    times: Arc<Mutex<Vec<f64>>>,
    pub width: u32,
    pub height: u32,
}

// The SCStream / output objects are only touched to stop the stream, which is thread-safe.
unsafe impl Send for ScreenRecorder {}

impl ScreenRecorder {
    /// Record a whole display (pixel size) to an MP4 file, cursor and Kinora's own windows excluded.
    pub fn start(display_id: u64, width: u32, height: u32, fps: u32, path: PathBuf) -> Result<Self> {
        let (w, h) = (width, height);
        let first = Arc::new(Mutex::new(None));
        let frames = Arc::new(AtomicU64::new(0));
        let times = Arc::new(Mutex::new(Vec::with_capacity(4096)));
        let (tx, rx) = bounded::<FrameMsg>(4);

        let content = shareable_content()?;
        let display: Retained<SCDisplay> = unsafe { content.displays() }
            .iter()
            .find(|d| unsafe { d.displayID() } as u64 == display_id)
            .or_else(|| unsafe { content.displays() }.iter().next())
            .ok_or_else(|| anyhow!("no display available for capture — is the screen asleep or locked?"))?;
        let me = std::process::id() as i32;
        let mine: Vec<Retained<SCRunningApplication>> =
            unsafe { content.applications() }.iter().filter(|a| unsafe { a.processID() } == me).collect();
        let excluded = NSArray::from_retained_slice(&mine);
        let no_windows: Retained<NSArray<SCWindow>> = NSArray::new();
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(
                SCContentFilter::alloc(),
                &display,
                &excluded,
                &no_windows,
            )
        };
        let config = unsafe { SCStreamConfiguration::new() };
        unsafe {
            config.setWidth(w as usize);
            config.setHeight(h as usize);
            config.setPixelFormat(fourcc(b"BGRA"));
            config.setShowsCursor(false);
            config.setScalesToFit(false);
            config.setQueueDepth(6);
            config.setMinimumFrameInterval(CMTime {
                value: 1,
                timescale: fps as i32,
                flags: CMTimeFlags::Valid,
                epoch: 0,
            });
        }

        let (enc, enc_args) = kinora_project::h264_encoder().clone();
        log::info!("screen encoder: {enc}");
        let mut child = kinora_project::tool_command("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "bgra", "-s"])
            .arg(format!("{w}x{h}"))
            .args(["-framerate", &fps.to_string(), "-i", "-"])
            .args(["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p"])
            .args(["-c:v", &enc])
            .args(&enc_args)
            .args(["-g", &(fps * 2).to_string(), "-movflags", "+frag_keyframe+empty_moov+default_base_moof"])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| anyhow!("ffmpeg not found ({e}). Install it with `brew install ffmpeg`."))?;
        let mut stdin = child.stdin.take().unwrap();
        let (f2, t2) = (frames.clone(), times.clone());
        let writer = std::thread::Builder::new().name("kinora-screen-writer".into()).spawn(move || -> Result<()> {
            let mut err = None;
            while let Ok(Some((t, bytes))) = rx.recv() {
                if let Err(e) = stdin.write_all(&bytes) {
                    err = Some(e);
                    break;
                }
                t2.lock().push(t);
                f2.fetch_add(1, Ordering::Relaxed);
            }
            drop(stdin);
            let out = child.wait_with_output()?;
            if !out.status.success() || err.is_some() {
                return Err(anyhow!("screen encoder failed: {} {:?}", String::from_utf8_lossy(&out.stderr), err));
            }
            Ok(())
        })?;

        let closed = Arc::new(AtomicBool::new(false));
        let output = StreamOutput::new(OutputIvars {
            tx: tx.clone(),
            first: first.clone(),
            t0: Mutex::new(None),
            width: w,
            height: h,
            closed: closed.clone(),
        });
        let fail = |e: anyhow::Error, tx: &Sender<FrameMsg>, writer: JoinHandle<Result<()>>| {
            let _ = tx.send(None);
            let _ = writer.join();
            Err(anyhow!("screen capture failed to start: {e}"))
        };
        let stream = unsafe { SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &config, None) };
        let queue = dispatch2::DispatchQueue::new("kinora.screen", None);
        if let Err(e) = unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
        } {
            return fail(anyhow!("{}", e.localizedDescription()), &tx, writer);
        }
        if let Err(e) = wait_completion(|b| unsafe { stream.startCaptureWithCompletionHandler(Some(b)) }) {
            return fail(e, &tx, writer);
        }
        Ok(Self {
            stream: Some(stream),
            _output: Some(output),
            closed,
            writer: Some(writer),
            tx,
            first,
            frames,
            times,
            width: w & !1,
            height: h & !1,
        })
    }

    pub fn first_frame(&self) -> Option<Instant> {
        *self.first.lock()
    }

    pub fn frame_count(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    pub fn frame_times(&self) -> Vec<f64> {
        self.times.lock().clone()
    }

    /// Stop and return (frame count, real frame times) once everything is flushed.
    pub fn stop_and_times(mut self) -> Result<(u64, Vec<f64>)> {
        if let Some(stream) = self.stream.take() {
            if let Err(e) = wait_completion(|b| unsafe { stream.stopCaptureWithCompletionHandler(Some(b)) }) {
                log::warn!("stopping capture: {e}");
            }
        }
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.tx.send(None);
        if let Some(w) = self.writer.take() {
            w.join().map_err(|_| anyhow!("screen writer panicked"))??;
        }
        let n = self.frames.load(Ordering::Relaxed);
        let t = self.times.lock().clone();
        Ok((n, t))
    }

    pub fn stop(self) -> Result<()> {
        self.stop_and_times().map(|_| ())
    }
}

// ---------------------------------------------------------------- input

static KEY_SINK: Mutex<Option<Sender<(Instant, String)>>> = Mutex::new(None);

fn key_name(code: i64) -> Option<&'static str> {
    Some(match code {
        0 => "A", 11 => "B", 8 => "C", 2 => "D", 14 => "E", 3 => "F", 5 => "G", 4 => "H", 34 => "I",
        38 => "J", 40 => "K", 37 => "L", 46 => "M", 45 => "N", 31 => "O", 35 => "P", 12 => "Q", 15 => "R",
        1 => "S", 17 => "T", 32 => "U", 9 => "V", 13 => "W", 7 => "X", 16 => "Y", 6 => "Z",
        29 => "0", 18 => "1", 19 => "2", 20 => "3", 21 => "4", 23 => "5", 22 => "6", 26 => "7", 28 => "8", 25 => "9",
        122 => "F1", 120 => "F2", 99 => "F3", 118 => "F4", 96 => "F5", 97 => "F6", 98 => "F7", 100 => "F8",
        101 => "F9", 109 => "F10", 103 => "F11", 111 => "F12",
        51 => "⌫", 48 => "Tab", 36 => "Return", 53 => "Esc", 49 => "Space", 116 => "PgUp", 121 => "PgDn",
        119 => "End", 115 => "Home", 123 => "←", 124 => "→", 125 => "↓", 126 => "↑", 117 => "Del",
        41 => ";", 24 => "=", 43 => ",", 27 => "-", 47 => ".", 44 => "/", 50 => "`", 33 => "[", 42 => "\\",
        30 => "]", 39 => "'",
        _ => return None,
    })
}

extern "C" fn key_tap(_proxy: *mut c_void, ty: u32, event: *mut c_void, user: *mut c_void) -> *mut c_void {
    // the system disables a tap that is slow or after user input: turn it back on
    if ty == 0xFFFF_FFFE || ty == 0xFFFF_FFFF {
        unsafe {
            let tap = *(user as *mut *mut c_void);
            if !tap.is_null() {
                CGEventTapEnable(tap, true);
            }
        }
        return event;
    }
    if ty == 10 {
        // kCGEventKeyDown
        let (code, flags, repeat) = unsafe {
            (CGEventGetIntegerValueField(event, 9), CGEventGetFlags(event), CGEventGetIntegerValueField(event, 8))
        };
        let (shift, ctrl, alt, cmd) =
            (flags & 0x2_0000 != 0, flags & 0x4_0000 != 0, flags & 0x8_0000 != 0, flags & 0x10_0000 != 0);
        // only shortcuts (with a modifier other than shift) — never plain typing
        if repeat == 0 && (ctrl || alt || cmd) {
            if let Some(n) = key_name(code) {
                let mut parts: Vec<&str> = vec![];
                if ctrl {
                    parts.push("⌃");
                }
                if alt {
                    parts.push("⌥");
                }
                if shift {
                    parts.push("⇧");
                }
                if cmd {
                    parts.push("⌘");
                }
                parts.push(n);
                if let Some(tx) = KEY_SINK.lock().as_ref() {
                    let _ = tx.send((Instant::now(), parts.join(" + ")));
                }
            }
        }
    }
    event
}

struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}

pub struct InputRecorder {
    stop: Arc<AtomicBool>,
    poller: Option<JoinHandle<RawInput>>,
    tap_loop: Option<SendPtr>,
    tap_thread: Option<JoinHandle<()>>,
    keys: Option<Receiver<(Instant, String)>>,
}

impl InputRecorder {
    /// `keys`: record shortcut keys (needs Input Monitoring); `clicks`: record mouse buttons.
    /// Wheel ticks are not recorded on macOS (polling cannot see them).
    pub fn start(keys: bool, clicks: bool) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let poller = std::thread::Builder::new().name("kinora-input".into()).spawn(move || poll_input(st, clicks))?;

        // Shortcut keys need Input Monitoring permission; without it we simply record none.
        let (ktx, krx) = unbounded();
        *KEY_SINK.lock() = Some(ktx);
        let mut tap_loop = None;
        let mut tap_thread = None;
        if !keys {
            // shortcut keys switched off for this recording
        } else if unsafe { CGPreflightListenEventAccess() } {
            let (ltx, lrx) = bounded::<SendPtr>(1);
            let th = std::thread::Builder::new().name("kinora-keys".into()).spawn(move || unsafe {
                let mut cell: *mut c_void = std::ptr::null_mut();
                let tap = CGEventTapCreate(0, 0, 1, 1 << 10, key_tap, &mut cell as *mut _ as *mut c_void);
                if tap.is_null() {
                    let _ = ltx.send(SendPtr(std::ptr::null_mut()));
                    return;
                }
                // the callback receives `user` = pointer to cell; store the tap there for re-enabling
                cell = tap;
                let _ = &cell;
                let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
                let rl = CFRunLoopGetCurrent();
                CFRunLoopAddSource(rl, src, kCFRunLoopCommonModes);
                CGEventTapEnable(tap, true);
                let _ = ltx.send(SendPtr(rl));
                CFRunLoopRun();
                CGEventTapEnable(tap, false);
                CFRelease(src);
                CFRelease(tap);
            })?;
            if let Ok(p) = lrx.recv_timeout(Duration::from_secs(2)) {
                if !p.0.is_null() {
                    tap_loop = Some(p);
                }
            }
            tap_thread = Some(th);
        } else {
            unsafe { CGRequestListenEventAccess() };
            log::info!("no Input Monitoring permission: shortcut keys will not be recorded");
        }
        Ok(Self { stop, poller: Some(poller), tap_loop, tap_thread, keys: Some(krx) })
    }

    pub fn stop(mut self) -> RawInput {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(rl) = self.tap_loop.take() {
            unsafe { CFRunLoopStop(rl.0) };
        }
        if let Some(t) = self.tap_thread.take() {
            let _ = t.join();
        }
        *KEY_SINK.lock() = None;
        let mut raw = self.poller.take().and_then(|h| h.join().ok()).unwrap_or_default();
        if let Some(k) = self.keys.take() {
            raw.keys = k.try_iter().collect();
        }
        raw
    }
}

fn pressed_buttons() -> usize {
    unsafe {
        match AnyClass::get(c"NSEvent") {
            Some(cls) => msg_send![cls, pressedMouseButtons],
            None => 0,
        }
    }
}

fn cursor_location() -> (f64, f64) {
    let ev = CGEventCreate(None);
    let p = CGEventGetLocation(ev.as_deref());
    (p.x, p.y)
}

/// Mouse position / buttons and the cursor image, polled (no permission needed).
fn poll_input(stop: Arc<AtomicBool>, clicks: bool) -> RawInput {
    let mut out = RawInput::default();
    let mut ds = displays_raw();
    let mut last_ds = Instant::now();
    let mut last_pos = (i32::MIN, i32::MIN);
    let mut last_btn = 0usize;
    let mut last_shape = Instant::now() - Duration::from_secs(1);
    let mut shapes = ShapeTracker::default();
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now.duration_since(last_ds) > Duration::from_secs(2) {
            ds = displays_raw();
            last_ds = now;
        }
        let (px, py) = cursor_location();
        let (x, y) = pt_to_px(&ds, px, py);
        if (x, y) != last_pos {
            out.moves.push((now, x, y));
            last_pos = (x, y);
        }
        let b = pressed_buttons();
        if b != last_btn {
            for (bit, mb) in [(0usize, MouseButton::Left), (1, MouseButton::Right), (2, MouseButton::Middle)] {
                let (was, is) = (last_btn >> bit & 1 == 1, b >> bit & 1 == 1);
                if was != is && clicks {
                    out.moves.push((now, x, y));
                    out.buttons.push((now, x, y, mb, is));
                }
            }
            last_btn = b;
        }
        if now.duration_since(last_shape) >= Duration::from_millis(30) {
            last_shape = now;
            let scale = ds
                .iter()
                .find(|d| {
                    px >= d.origin.x && px < d.origin.x + d.size_pt.0 && py >= d.origin.y && py < d.origin.y + d.size_pt.1
                })
                .map(|d| d.info.scale)
                .unwrap_or(2.0);
            shapes.poll(now, scale);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    out.shapes = shapes.shapes;
    out.images = shapes.images;
    out
}

#[derive(Default)]
struct ShapeTracker {
    shapes: Vec<(Instant, String)>,
    images: Vec<CursorBitmap>,
    by_hash: HashMap<u64, String>,
    last: String,
}

impl ShapeTracker {
    fn poll(&mut self, now: Instant, scale: f64) {
        let id = autoreleasepool(|_| unsafe { self.current(scale) });
        if let Some(id) = id {
            if id != self.last {
                self.shapes.push((now, id.clone()));
                self.last = id;
            }
        }
    }

    unsafe fn current(&mut self, scale: f64) -> Option<String> {
        let cls = AnyClass::get(c"NSCursor")?;
        let cur: Option<Retained<AnyObject>> = msg_send![cls, currentSystemCursor];
        let cur = cur?;
        let img: Option<Retained<AnyObject>> = msg_send![&*cur, image];
        let img = img?;
        let tiff: Option<Retained<AnyObject>> = msg_send![&*img, TIFFRepresentation];
        let tiff = tiff?;
        let len: usize = msg_send![&*tiff, length];
        let bytes: *const u8 = msg_send![&*tiff, bytes];
        if bytes.is_null() || len == 0 {
            return None;
        }
        let data = std::slice::from_raw_parts(bytes, len);
        let hot: CGPoint = msg_send![&*cur, hotSpot];
        let mut h = fxhash(data);
        h ^= (hot.x.to_bits()).wrapping_mul(31) ^ hot.y.to_bits() ^ scale.to_bits();
        if let Some(id) = self.by_hash.get(&h) {
            return Some(id.clone());
        }
        // TIFF -> PNG through AppKit, then resample to the display's pixel scale
        let rep_cls = AnyClass::get(c"NSBitmapImageRep")?;
        let rep: Option<Retained<AnyObject>> = msg_send![rep_cls, imageRepWithData: &*tiff];
        let rep = rep?;
        let props: Retained<NSDictionary> = NSDictionary::new();
        let pngd: Option<Retained<AnyObject>> = msg_send![&*rep, representationUsingType: 4usize, properties: &*props];
        let pngd = pngd?;
        let plen: usize = msg_send![&*pngd, length];
        let pbytes: *const u8 = msg_send![&*pngd, bytes];
        if pbytes.is_null() || plen == 0 {
            return None;
        }
        let size: objc2_foundation::NSSize = msg_send![&*img, size];
        let decoded = image::load_from_memory(std::slice::from_raw_parts(pbytes, plen)).ok()?.to_rgba8();
        let (tw, th) = ((size.width * scale).round().max(1.0) as u32, (size.height * scale).round().max(1.0) as u32);
        let rgba = if decoded.width() != tw || decoded.height() != th {
            image::imageops::resize(&decoded, tw, th, image::imageops::FilterType::Lanczos3)
        } else {
            decoded
        };
        let mut png = vec![];
        rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
        let id = format!("c{}", self.images.len());
        self.images.push(CursorBitmap {
            id: id.clone(),
            png,
            width: tw,
            height: th,
            hotspot_x: (hot.x * scale).round() as u32,
            hotspot_y: (hot.y * scale).round() as u32,
            kind: None,
        });
        self.by_hash.insert(h, id.clone());
        Some(id)
    }
}

fn fxhash(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
