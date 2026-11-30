//! Live camera preview for the Record panel.
//!
//! One worker thread per preview session owns the [`CameraFeed`]: it opens the camera, polls
//! the newest frame at most ~15 times a second, shrinks + mirrors it to BGRA and posts it to
//! the shell thread (`runtime::post` + [`with`]), and closes the camera itself when told to
//! stop. The shell side only keeps the newest small frame and turns it into a Direct2D bitmap
//! while painting. A new session waits until every older one has closed the camera, and
//! [`Preview::when_closed`] lets the recorder start only once the camera is free again.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kinora_capture::camera::{CamFrame, CameraFeed};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::util;
use windows::core::Interface;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, D2D1_BITMAP_PROPERTIES};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::island::with;
use crate::view::View;

/// Poll interval of the worker (≈ 15 fps).
const FRAME_MS: u64 = 66;
/// Preview frames are shrunk to about this height (px).
const TARGET_H: u32 = 240;
/// Start the recorder anyway if a camera does not close within this time.
const CLOSE_FALLBACK_MS: u32 = 10_000;

/// A shrunk, mirrored BGRA frame.
pub struct Frame {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
}

/// Worker → shell thread.
pub enum Msg {
    /// The camera delivers.
    Opened,
    /// A new frame.
    Frame(Frame),
    /// Could not open the camera (error text).
    Failed(String),
    /// The worker released the camera and exits.
    Closed,
}

struct Session {
    id: u64,
    cam: String,
    stop: Arc<AtomicBool>,
    /// A frame is on its way to the shell thread (the worker skips frames meanwhile).
    busy: Arc<AtomicBool>,
}

/// What the preview area shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Opening the camera (or waiting for the first frame).
    Starting,
    /// Frames are coming.
    Live,
    /// The camera was not found.
    NotFound,
    /// The camera could not be opened (in use, blocked, timed out…).
    Failed,
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

/// Preview state (shell thread).
#[derive(Default)]
pub struct Preview {
    session: Option<Session>,
    /// Sessions told to stop that have not released the camera yet.
    closing: Vec<u64>,
    opened: bool,
    /// Camera that failed to open (with its error); not retried until asked.
    fail: Option<(String, String)>,
    frame: Option<Frame>,
    frame_new: bool,
    /// Bitmap of `frame` and the render target it belongs to.
    bmp: Option<(ID2D1Bitmap, usize)>,
    /// Run once the camera is free (recording start).
    after_close: Vec<Box<dyn FnOnce()>>,
    fallback_t: TimerId,
}

fn spawn_worker(id: u64, cam: String, stop: Arc<AtomicBool>, busy: Arc<AtomicBool>) -> bool {
    let send = move |m: Msg| runtime::post(move || with(move |n, c| n.acts.record.preview_msg(id, m, c)));
    std::thread::Builder::new()
        .name("kinora-notch-campreview".into())
        .spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&cam, &stop, &busy, &send)));
            if r.is_err() {
                send(Msg::Failed("camera thread panicked".into()));
            }
            send(Msg::Closed);
        })
        .is_ok()
}

/// Worker body: open, pump frames until `stop`, close.
fn run(cam: &str, stop: &AtomicBool, busy: &AtomicBool, send: &impl Fn(Msg)) {
    let feed = match CameraFeed::open(cam) {
        Ok(f) => f,
        Err(e) => {
            if !stop.load(Ordering::Relaxed) {
                send(Msg::Failed(e.to_string()));
            }
            return;
        }
    };
    if !stop.load(Ordering::Relaxed) {
        send(Msg::Opened);
    }
    let (mut seq, mut sent_at) = (0u64, Instant::now());
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(FRAME_MS));
        if stop.load(Ordering::Relaxed) {
            break;
        }
        // Skip while the shell thread is still on the previous frame (but never stall).
        if busy.load(Ordering::Relaxed) && sent_at.elapsed() < Duration::from_millis(600) {
            continue;
        }
        let Some(f) = feed.latest() else { continue };
        if f.seq == seq {
            continue;
        }
        seq = f.seq;
        if let Some(fr) = shrink_mirror(&f) {
            busy.store(true, Ordering::Relaxed);
            sent_at = Instant::now();
            send(Msg::Frame(fr));
        }
    }
    feed.close();
}

/// Box-filter the RGB frame down to about [`TARGET_H`] px high, mirror it, convert to BGRA.
fn shrink_mirror(f: &CamFrame) -> Option<Frame> {
    let (sw, sh) = (f.width as usize, f.height as usize);
    if sw == 0 || sh == 0 || f.rgb.len() < sw * sh * 3 {
        return None;
    }
    let step = (f.height / TARGET_H).max(1) as usize;
    let (w, h) = (sw / step, sh / step);
    if w == 0 || h == 0 {
        return None;
    }
    let n = (step * step) as u32;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
            for dy in 0..step {
                let row = (y * step + dy) * sw;
                for dx in 0..step {
                    let i = (row + x * step + dx) * 3;
                    r += f.rgb[i] as u32;
                    g += f.rgb[i + 1] as u32;
                    b += f.rgb[i + 2] as u32;
                }
            }
            let o = (y * w + (w - 1 - x)) * 4; // mirrored, like the bubble in the video
            out[o] = (b / n) as u8;
            out[o + 1] = (g / n) as u8;
            out[o + 2] = (r / n) as u8;
            out[o + 3] = 255;
        }
    }
    Some(Frame { w: w as u32, h: h as u32, bgra: out })
}

impl Preview {
    /// Show a live preview of `want` (None = no preview). Starts / stops / switches sessions.
    pub fn sync(&mut self, want: Option<&str>) {
        if let Some(s) = &self.session {
            if want != Some(s.cam.as_str()) {
                self.stop_session();
            }
        }
        let Some(cam) = want else {
            self.frame = None;
            self.bmp = None;
            return;
        };
        if self.session.is_some() || !self.closing.is_empty() {
            return; // running, or waiting until the previous session released the camera
        }
        if self.fail.as_ref().is_some_and(|(c, _)| c == cam) {
            return; // failed: wait for Retry
        }
        self.fail = None;
        self.frame = None;
        self.bmp = None;
        self.opened = false;
        let id = NEXT_ID.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        let (stop, busy) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        if spawn_worker(id, cam.to_owned(), stop.clone(), busy.clone()) {
            self.session = Some(Session { id, cam: cam.to_owned(), stop, busy });
        } else {
            self.fail = Some((cam.to_owned(), "could not start a thread".into()));
        }
    }

    fn stop_session(&mut self) {
        if let Some(s) = self.session.take() {
            s.stop.store(true, Ordering::Relaxed);
            self.closing.push(s.id);
        }
        self.frame = None;
        self.bmp = None;
        self.opened = false;
    }

    /// Stop everything now (notch shutting down). Workers still close their cameras.
    pub fn stop_all(&mut self) {
        self.stop_session();
        runtime::cancel(std::mem::take(&mut self.fallback_t));
        for f in self.after_close.drain(..) {
            runtime::defer(f);
        }
    }

    /// Forget a failure so the next [`Preview::sync`] tries again.
    pub fn retry(&mut self) {
        self.fail = None;
    }

    /// No camera held by a preview.
    pub fn idle(&self) -> bool {
        self.session.is_none() && self.closing.is_empty()
    }

    /// Run `f` (outside the notch state) once no preview holds a camera.
    pub fn when_closed(&mut self, f: impl FnOnce() + 'static) {
        if self.idle() {
            runtime::defer(f);
            return;
        }
        self.after_close.push(Box::new(f));
        if self.fallback_t.0 == 0 {
            self.fallback_t = runtime::after(CLOSE_FALLBACK_MS, || {
                with(|n, _| {
                    let p = &mut n.acts.record.preview;
                    p.fallback_t = TimerId(0);
                    util::log("notch: camera preview did not close in time; starting anyway");
                    for f in p.after_close.drain(..) {
                        runtime::defer(f);
                    }
                })
            });
        }
    }

    /// A worker message; true when the panel should repaint.
    pub fn on_msg(&mut self, id: u64, m: Msg) -> bool {
        let current = self.session.as_ref().is_some_and(|s| s.id == id);
        match m {
            Msg::Opened if current => self.opened = true,
            Msg::Frame(f) if current => {
                if let Some(s) = &self.session {
                    s.busy.store(false, Ordering::Relaxed);
                }
                self.opened = true;
                self.frame = Some(f);
                self.frame_new = true;
            }
            Msg::Failed(e) if current => {
                util::log(format!("notch: camera preview failed: {e}"));
                let cam = self.session.as_ref().map(|s| s.cam.clone()).unwrap_or_default();
                self.fail = Some((cam, e));
            }
            Msg::Closed => {
                if current {
                    self.session = None;
                    self.frame = None;
                    self.bmp = None;
                } else {
                    self.closing.retain(|x| *x != id);
                }
                if self.idle() && !self.after_close.is_empty() {
                    runtime::cancel(std::mem::take(&mut self.fallback_t));
                    for f in self.after_close.drain(..) {
                        runtime::defer(f);
                    }
                }
            }
            _ => return false,
        }
        true
    }

    /// What to show for camera `cam`.
    pub fn status(&self, cam: &str) -> Status {
        if let Some((c, e)) = &self.fail {
            if c == cam {
                return if e.contains("not found") { Status::NotFound } else { Status::Failed };
            }
        }
        if self.frame.is_some() && self.session.as_ref().is_some_and(|s| s.cam == cam) {
            Status::Live
        } else {
            Status::Starting
        }
    }

    /// The newest frame as a bitmap of the render target being painted.
    pub fn bitmap(&mut self, v: &mut View) -> Option<ID2D1Bitmap> {
        let f = self.frame.as_ref()?;
        let rt = v.c.rt().clone();
        let key = rt.as_raw() as usize;
        let size = D2D_SIZE_U { width: f.w, height: f.h };
        if let Some((b, k)) = &self.bmp {
            let same = *k == key && {
                let s = unsafe { b.GetPixelSize() };
                s.width == f.w && s.height == f.h
            };
            if same {
                if self.frame_new {
                    self.frame_new = false;
                    let _ = unsafe { b.CopyFromMemory(None, f.bgra.as_ptr() as *const _, f.w * 4) };
                }
                return Some(b.clone());
            }
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        let b = unsafe { rt.CreateBitmap(size, Some(f.bgra.as_ptr() as *const _), f.w * 4, &props) }.ok()?;
        self.frame_new = false;
        self.bmp = Some((b.clone(), key));
        Some(b)
    }
}
