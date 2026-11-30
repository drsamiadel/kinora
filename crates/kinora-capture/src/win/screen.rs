//! Screen video via Windows.Graphics.Capture, encoded by ffmpeg (hardware H.264 when available).
//!
//! Frames are written as they arrive (capped at the target fps); the real capture time of every
//! written frame is kept so playback can map wall-clock time to frame index exactly.

use anyhow::{anyhow, Result};
use crossbeam_channel::{bounded, Sender};
use parking_lot::Mutex;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
    SecondaryWindowSettings, Settings,
};

type Shared = Arc<Mutex<Option<Instant>>>;
type FrameMsg = Option<(f64, Vec<u8>)>;

pub struct Flags {
    tx: Sender<FrameMsg>,
    first: Shared,
    width: u32,
    height: u32,
}

pub struct Handler {
    tx: Sender<FrameMsg>,
    first: Shared,
    t0: Option<i64>,
    width: u32,
    height: u32,
    scratch: Vec<u8>,
    closed: bool,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let f = ctx.flags;
        Ok(Self { tx: f.tx, first: f.first, t0: None, width: f.width, height: f.height, scratch: vec![], closed: false })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, _c: InternalCaptureControl) -> Result<(), Self::Error> {
        if self.closed {
            return Ok(());
        }
        let ts = frame.timestamp().map(|t| t.Duration).unwrap_or(0);
        if self.t0.is_none() {
            self.t0 = Some(ts);
            *self.first.lock() = Some(Instant::now());
        }
        let t = (ts - self.t0.unwrap()) as f64 / 10_000_000.0;
        if self.tx.is_full() {
            return Ok(()); // encoder is behind: drop this frame (its time is not recorded)
        }
        let buf = frame.buffer()?;
        let (fw, fh) = (buf.width() as usize, buf.height() as usize);
        let data = buf.as_nopadding_buffer(&mut self.scratch);
        let (w, h) = (self.width as usize, self.height as usize);
        let bytes = if fw == w && fh == h {
            data.to_vec()
        } else {
            let mut out = vec![0u8; w * h * 4];
            let (cw, ch) = (fw.min(w), fh.min(h));
            for y in 0..ch {
                let s = y * fw * 4;
                out[y * w * 4..y * w * 4 + cw * 4].copy_from_slice(&data[s..s + cw * 4]);
            }
            out
        };
        let _ = self.tx.try_send(Some((t, bytes)));
        Ok(())
    }
}

pub struct ScreenRecorder {
    control: Option<CaptureControl<Handler, anyhow::Error>>,
    writer: Option<JoinHandle<Result<()>>>,
    tx: Sender<FrameMsg>,
    first: Shared,
    frames: Arc<AtomicU64>,
    times: Arc<Mutex<Vec<f64>>>,
    pub width: u32,
    pub height: u32,
}

impl ScreenRecorder {
    /// Record a whole display (physical size) to an MP4 file, cursor excluded.
    pub fn start(display_id: u64, width: u32, height: u32, fps: u32, path: PathBuf) -> Result<Self> {
        let monitor = Monitor::from_raw_hmonitor(display_id as usize as *mut std::ffi::c_void);
        let (w, h) = (width, height);
        let first: Shared = Arc::new(Mutex::new(None));
        let frames = Arc::new(AtomicU64::new(0));
        let times = Arc::new(Mutex::new(Vec::with_capacity(4096)));
        let (tx, rx) = bounded::<FrameMsg>(4);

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
            .map_err(|e| anyhow!("ffmpeg not found ({e}). Install ffmpeg and add it to PATH."))?;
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

        let interval = std::time::Duration::from_micros(1_000_000 / fps as u64 - 500);
        let settings = Settings::new(
            monitor,
            CursorCaptureSettings::WithoutCursor,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Custom(interval),
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            Flags { tx: tx.clone(), first: first.clone(), width: w, height: h },
        );
        let control = match Handler::start_free_threaded(settings) {
            Ok(c) => c,
            Err(e) => {
                let _ = tx.send(None);
                let _ = writer.join();
                return Err(anyhow!("screen capture failed to start: {e:?}"));
            }
        };
        Ok(Self { control: Some(control), writer: Some(writer), tx, first, frames, times, width: w & !1, height: h & !1 })
    }

    pub fn first_frame(&self) -> Option<Instant> {
        *self.first.lock()
    }

    pub fn frame_count(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Stop and return (frame count, real frame times) once everything is flushed.
    pub fn stop_and_times(mut self) -> Result<(u64, Vec<f64>)> {
        if let Some(control) = self.control.take() {
            let cb = control.callback();
            cb.lock().closed = true;
            control.stop().map_err(|e| anyhow!("stopping capture: {e:?}"))?;
        }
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
