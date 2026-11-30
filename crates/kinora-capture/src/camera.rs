//! Webcam: a shared live feed (for preview) plus a writer that encodes it with ffmpeg.

use anyhow::{anyhow, Result};
use crossbeam_channel::bounded;
use parking_lot::Mutex;
use std::io::Write;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct CamFrame {
    pub width: u32,
    pub height: u32,
    pub rgb: Arc<Vec<u8>>,
    pub seq: u64,
}

/// Run on a brand-new thread: Media Foundation needs its own COM apartment.
fn fresh_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::spawn(f).join().expect("camera thread panicked")
}

pub fn list_cameras() -> Vec<String> {
    fresh_thread(list_cameras_inner)
}

fn list_cameras_inner() -> Vec<String> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        match nokhwa::query(nokhwa::utils::ApiBackend::Auto) {
            Ok(v) => v.into_iter().map(|c| c.human_name()).collect(),
            Err(e) => {
                log::warn!("camera query failed: {e}");
                vec![]
            }
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        vec![]
    }
}

pub struct CameraFeed {
    pub name: String,
    latest: Arc<Mutex<Option<CamFrame>>>,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

fn yuyv_to_rgb(src: &[u8], w: u32, h: u32) -> Vec<u8> {
    let mut out = vec![0u8; (w * h * 3) as usize];
    let conv = |y: i32, u: i32, v: i32| {
        let c = y - 16;
        let d = u - 128;
        let e = v - 128;
        let r = (298 * c + 409 * e + 128) >> 8;
        let g = (298 * c - 100 * d - 208 * e + 128) >> 8;
        let b = (298 * c + 516 * d + 128) >> 8;
        [r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8]
    };
    for (i, ch) in src.chunks_exact(4).enumerate() {
        let (y0, u, y1, v) = (ch[0] as i32, ch[1] as i32, ch[2] as i32, ch[3] as i32);
        let o = i * 6;
        if o + 6 > out.len() {
            break;
        }
        out[o..o + 3].copy_from_slice(&conv(y0, u, v));
        out[o + 3..o + 6].copy_from_slice(&conv(y1, u, v));
    }
    out
}

fn nv12_to_rgb(src: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let mut out = vec![0u8; w * h * 3];
    if src.len() < w * h * 3 / 2 {
        return out;
    }
    let (yp, uvp) = src.split_at(w * h);
    for y in 0..h {
        for x in 0..w {
            let yy = yp[y * w + x] as i32 - 16;
            let uv = (y / 2) * w + (x & !1);
            let u = uvp[uv] as i32 - 128;
            let v = uvp[uv + 1] as i32 - 128;
            let r = (298 * yy + 409 * v + 128) >> 8;
            let g = (298 * yy - 100 * u - 208 * v + 128) >> 8;
            let b = (298 * yy + 516 * u + 128) >> 8;
            let o = (y * w + x) * 3;
            out[o] = r.clamp(0, 255) as u8;
            out[o + 1] = g.clamp(0, 255) as u8;
            out[o + 2] = b.clamp(0, 255) as u8;
        }
    }
    out
}

impl CameraFeed {
    #[cfg(any(windows, target_os = "macos"))]
    pub fn open(name: &str) -> Result<Arc<Self>> {
        use nokhwa::pixel_format::RgbFormat;
        use nokhwa::utils::{ApiBackend, CameraFormat, FrameFormat, RequestedFormat, RequestedFormatType, Resolution};
        let infos = fresh_thread(|| nokhwa::query(ApiBackend::Auto).map_err(|e| anyhow!("camera query: {e}")))?;
        let info = infos
            .into_iter()
            .find(|c| c.human_name() == name)
            .ok_or_else(|| anyhow!("camera '{name}' not found"))?;
        let index = info.index().clone();
        let latest: Arc<Mutex<Option<CamFrame>>> = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = bounded::<Result<()>>(1);
        let (l2, s2) = (latest.clone(), stop.clone());
        let thread = std::thread::Builder::new().name("kinora-camera".into()).spawn(move || {
            let formats = [
                RequestedFormatType::Closest(CameraFormat::new(Resolution::new(1280, 720), FrameFormat::MJPEG, 30)),
                RequestedFormatType::Closest(CameraFormat::new(Resolution::new(1280, 720), FrameFormat::YUYV, 30)),
                RequestedFormatType::AbsoluteHighestFrameRate,
            ];
            let mut cam = None;
            let mut last_err = String::new();
            for f in formats {
                match nokhwa::Camera::new(index.clone(), RequestedFormat::new::<RgbFormat>(f)) {
                    Ok(mut c) => match c.open_stream() {
                        Ok(()) => {
                            cam = Some(c);
                            break;
                        }
                        Err(e) => last_err = e.to_string(),
                    },
                    Err(e) => last_err = e.to_string(),
                }
            }
            let Some(mut cam) = cam else {
                let _ = ready_tx.send(Err(anyhow!("could not open camera: {last_err}")));
                return;
            };
            let _ = ready_tx.send(Ok(()));
            let mut seq = 0u64;
            while !s2.load(Ordering::Relaxed) {
                let buf = match cam.frame() {
                    Ok(b) => b,
                    Err(e) => {
                        log::warn!("camera frame: {e}");
                        std::thread::sleep(Duration::from_millis(30));
                        continue;
                    }
                };
                let res = buf.resolution();
                let (w, h) = (res.width(), res.height());
                let data = buf.buffer();
                let rgb = match buf.source_frame_format() {
                    FrameFormat::MJPEG => match image::load_from_memory_with_format(data, image::ImageFormat::Jpeg) {
                        Ok(img) => img.to_rgb8().into_raw(),
                        Err(_) => continue,
                    },
                    FrameFormat::YUYV => yuyv_to_rgb(data, w, h),
                    FrameFormat::NV12 => nv12_to_rgb(data, w, h),
                    FrameFormat::RAWRGB => data.to_vec(),
                    FrameFormat::RAWBGR => data.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]).collect(),
                    FrameFormat::GRAY => data.iter().flat_map(|v| [*v, *v, *v]).collect(),
                };
                if rgb.len() != (w * h * 3) as usize {
                    continue;
                }
                seq += 1;
                *l2.lock() = Some(CamFrame { width: w, height: h, rgb: Arc::new(rgb), seq });
            }
            let _ = cam.stop_stream();
        })?;
        match ready_rx.recv_timeout(Duration::from_secs(8)) {
            Ok(Ok(())) => Ok(Arc::new(Self { name: name.to_string(), latest, stop, thread: Mutex::new(Some(thread)) })),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(anyhow!("camera did not start in time")),
        }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub fn open(_name: &str) -> Result<Arc<Self>> {
        Err(anyhow!("camera not supported on this platform"))
    }

    pub fn latest(&self) -> Option<CamFrame> {
        self.latest.lock().clone()
    }

    pub fn close(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.lock().take() {
            let _ = t.join();
        }
    }
}

impl Drop for CameraFeed {
    fn drop(&mut self) {
        self.close();
    }
}

/// Encodes the feed at a constant 30 fps into an MP4 via ffmpeg.
pub struct CameraWriter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Result<(u32, u32)>>>,
    first: Arc<Mutex<Option<Instant>>>,
}

pub const CAMERA_FPS: u32 = 30;

impl CameraWriter {
    pub fn start(feed: Arc<CameraFeed>, path: PathBuf) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let first = Arc::new(Mutex::new(None));
        let (s2, f2) = (stop.clone(), first.clone());
        let thread = std::thread::Builder::new().name("kinora-camera-writer".into()).spawn(move || -> Result<(u32, u32)> {
            // wait for a first frame
            let started = Instant::now();
            let frame = loop {
                if let Some(f) = feed.latest() {
                    break f;
                }
                if s2.load(Ordering::Relaxed) || started.elapsed() > Duration::from_secs(5) {
                    return Err(anyhow!("camera produced no frames"));
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let (w, h) = (frame.width, frame.height);
            let mut child = kinora_project::tool_command("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s"])
                .arg(format!("{w}x{h}"))
                .args(["-framerate", &CAMERA_FPS.to_string(), "-i", "-"])
                .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "21", "-pix_fmt", "yuv420p", "-g", "60", "-movflags", "+frag_keyframe+empty_moov+default_base_moof"])
                .arg(&path)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| anyhow!("ffmpeg not found ({e}). Install ffmpeg and add it to PATH."))?;
            let mut stdin = child.stdin.take().unwrap();
            let t0 = Instant::now();
            *f2.lock() = Some(t0);
            let mut n: u64 = 0;
            let mut last = frame;
            while !s2.load(Ordering::Relaxed) {
                let due = t0 + Duration::from_secs_f64(n as f64 / CAMERA_FPS as f64);
                let now = Instant::now();
                if due > now {
                    std::thread::sleep(due - now);
                }
                if let Some(f) = feed.latest() {
                    if f.width == w && f.height == h {
                        last = f;
                    }
                }
                if stdin.write_all(&last.rgb).is_err() {
                    break;
                }
                n += 1;
            }
            drop(stdin);
            let _ = child.wait();
            Ok((w, h))
        })?;
        Ok(Self { stop, thread: Some(thread), first })
    }

    pub fn first_frame(&self) -> Option<Instant> {
        *self.first.lock()
    }

    /// Returns the encoded resolution.
    pub fn stop(mut self) -> Result<(u32, u32)> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().map_err(|_| anyhow!("camera writer panicked"))?
    }
}
