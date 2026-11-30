//! A recording session: starts every source, tracks pauses, and writes the project folder on stop.

use crate::audio::{AudioCapture, AudioSource};
use crate::camera::{CameraFeed, CameraWriter, CAMERA_FPS};
use crate::{DisplayInfo, RawInput};
use anyhow::{anyhow, Context, Result};
use kinora_project::*;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Display(u64),
    /// Physical pixels relative to the display's top-left.
    Area { display: u64, x: i32, y: i32, w: u32, h: u32 },
    Window(u64),
}

pub struct SessionOptions {
    pub target: Target,
    /// `Some(None)` = default microphone, `Some(Some(name))` = that device, `None` = no mic.
    pub mic: Option<Option<String>>,
    pub system_audio: bool,
    pub camera: Option<Arc<CameraFeed>>,
    pub fps: u32,
    /// Record keyboard shortcuts (never plain typing; see [`crate::keys`]).
    pub record_keys: bool,
    /// Record mouse buttons and wheel scrolling.
    pub record_clicks: bool,
}

pub struct Session {
    pub dir: ProjectDir,
    display: DisplayInfo,
    crop: RectF,
    fps: u32,
    started: Instant,
    screen: Option<crate::ScreenRecorder>,
    input: Option<crate::InputRecorder>,
    mic: Option<AudioCapture>,
    system: Option<AudioCapture>,
    camera: Option<CameraWriter>,
    pauses: Vec<(Instant, Option<Instant>)>,
    pub warnings: Vec<String>,
}

fn resolve(target: &Target) -> Result<(DisplayInfo, RectF)> {
    let displays = crate::list_displays();
    let find = |id: u64| displays.iter().find(|d| d.id == id).cloned().or_else(|| displays.first().cloned());
    match target {
        Target::Display(id) => Ok((find(*id).ok_or_else(|| anyhow!("no display"))?, RectF::UNIT)),
        Target::Area { display, x, y, w, h } => {
            let d = find(*display).ok_or_else(|| anyhow!("no display"))?;
            let r = RectF {
                x: *x as f64 / d.width as f64,
                y: *y as f64 / d.height as f64,
                w: *w as f64 / d.width as f64,
                h: *h as f64 / d.height as f64,
            };
            Ok((d, clamp_rect(r)))
        }
        Target::Window(id) => {
            let (wx, wy, ww, wh) = crate::window_rect(*id).ok_or_else(|| anyhow!("window is gone"))?;
            let cx = wx + ww as i32 / 2;
            let cy = wy + wh as i32 / 2;
            let d = displays
                .iter()
                .find(|d| cx >= d.x && cx < d.x + d.width as i32 && cy >= d.y && cy < d.y + d.height as i32)
                .cloned()
                .or_else(|| displays.first().cloned())
                .ok_or_else(|| anyhow!("no display"))?;
            crate::focus_window(*id);
            let r = RectF {
                x: (wx - d.x) as f64 / d.width as f64,
                y: (wy - d.y) as f64 / d.height as f64,
                w: ww as f64 / d.width as f64,
                h: wh as f64 / d.height as f64,
            };
            Ok((d, clamp_rect(r)))
        }
    }
}

fn clamp_rect(r: RectF) -> RectF {
    let x0 = r.x.clamp(0.0, 1.0);
    let y0 = r.y.clamp(0.0, 1.0);
    let x1 = (r.x + r.w).clamp(0.0, 1.0);
    let y1 = (r.y + r.h).clamp(0.0, 1.0);
    RectF { x: x0, y: y0, w: (x1 - x0).max(0.01), h: (y1 - y0).max(0.01) }
}

impl Session {
    pub fn start(opts: SessionOptions) -> Result<Session> {
        let (display, crop) = resolve(&opts.target)?;
        let name = chrono::Local::now().format("Recording %Y-%m-%d %H-%M-%S").to_string();
        let path = recordings_root().join(&name);
        std::fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
        let dir = ProjectDir::new(path);
        crate::set_app_windows_excluded(true);
        let mut warnings = vec![];

        let input = crate::InputRecorder::start(opts.record_keys, opts.record_clicks)?;
        let screen = crate::ScreenRecorder::start(display.id, display.width, display.height, opts.fps, dir.file("screen.mp4"))?;

        let mic = match opts.mic {
            Some(name) => match AudioCapture::start(AudioSource::Mic(name), dir.file("mic.wav")) {
                Ok(a) => Some(a),
                Err(e) => {
                    warnings.push(format!("Microphone: {e}"));
                    None
                }
            },
            None => None,
        };
        let system = if opts.system_audio {
            match AudioCapture::start(AudioSource::System, dir.file("system.wav")) {
                Ok(a) => Some(a),
                Err(e) => {
                    warnings.push(format!("System audio: {e}"));
                    None
                }
            }
        } else {
            None
        };
        let camera = match opts.camera {
            Some(feed) => match CameraWriter::start(feed, dir.file("camera.mp4")) {
                Ok(c) => Some(c),
                Err(e) => {
                    warnings.push(format!("Camera: {e}"));
                    None
                }
            },
            None => None,
        };
        Ok(Session {
            dir,
            display,
            crop,
            fps: opts.fps,
            started: Instant::now(),
            screen: Some(screen),
            input: Some(input),
            mic,
            system,
            camera,
            pauses: vec![],
            warnings,
        })
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.pauses.last(), Some((_, None)))
    }

    pub fn pause(&mut self) {
        if !self.is_paused() {
            self.pauses.push((Instant::now(), None));
        }
    }

    pub fn resume(&mut self) {
        if let Some((_, end @ None)) = self.pauses.last_mut() {
            *end = Some(Instant::now());
        }
    }

    /// Recorded time excluding pauses.
    pub fn elapsed(&self) -> f64 {
        let now = Instant::now();
        let total = now.duration_since(self.started).as_secs_f64();
        let paused: f64 = self.pauses.iter().map(|(a, b)| b.unwrap_or(now).duration_since(*a).as_secs_f64()).sum();
        (total - paused).max(0.0)
    }

    pub fn mic_level(&self) -> f32 {
        self.mic.as_ref().map(|m| m.level()).unwrap_or(0.0)
    }

    fn stop_all(&mut self) -> (Result<()>, RawInput) {
        let raw = self.input.take().map(|i| i.stop()).unwrap_or_default();
        let r = self.screen.take().map(|s| s.stop()).unwrap_or(Ok(()));
        crate::set_app_windows_excluded(false);
        (r, raw)
    }

    pub fn discard(mut self) {
        let (_, _) = self.stop_all();
        if let Some(m) = self.mic.take() {
            let _ = m.stop();
        }
        if let Some(m) = self.system.take() {
            let _ = m.stop();
        }
        if let Some(c) = self.camera.take() {
            let _ = c.stop();
        }
        let _ = std::fs::remove_dir_all(&self.dir.path);
    }

    /// Stop everything and write `recording.json`, `events.json`, `project.json`.
    pub fn stop(mut self) -> Result<ProjectDir> {
        self.resume();
        let end = Instant::now();
        let s0 = self.screen.as_ref().and_then(|s| s.first_frame());
        let raw = self.input.take().map(|i| i.stop()).unwrap_or_default();
        let screen_res = self.screen.take().map(|s| s.stop_and_times()).unwrap_or(Ok((0, vec![])));
        crate::set_app_windows_excluded(false);
        let (frames, frame_times) = screen_res?;
        let mic_first = self.mic.as_ref().and_then(|m| m.first_sample());
        let sys_first = self.system.as_ref().and_then(|m| m.first_sample());
        let cam_first = self.camera.as_ref().and_then(|c| c.first_frame());
        if let Some(m) = self.mic.take() {
            if let Err(e) = m.stop() {
                log::error!("mic stop: {e}");
            }
        }
        if let Some(m) = self.system.take() {
            if let Err(e) = m.stop() {
                log::error!("system audio stop: {e}");
            }
        }
        let cam_size = self.camera.take().map(|c| c.stop());

        let s0 = s0.ok_or_else(|| anyhow!("the screen produced no video frames"))?;
        log::info!("screen frames: {frames}");
        let rel = |i: Instant| -> f64 {
            if i >= s0 {
                i.duration_since(s0).as_secs_f64()
            } else {
                -s0.duration_since(i).as_secs_f64()
            }
        };
        let duration = rel(end).max(0.1);
        let d = &self.display;
        let nx = |x: i32| (x - d.x) as f64 / d.width as f64;
        let ny = |y: i32| (y - d.y) as f64 / d.height as f64;

        // ---- events
        std::fs::create_dir_all(self.dir.file("cursors"))?;
        let mut images = vec![];
        for b in &raw.images {
            let file = format!("cursors/{}.png", b.id);
            std::fs::write(self.dir.file(&file), &b.png)?;
            images.push(CursorImage {
                id: b.id.clone(),
                file,
                width: b.width,
                height: b.height,
                hotspot_x: b.hotspot_x as f64,
                hotspot_y: b.hotspot_y as f64,
                kind: b.kind.clone(),
                scale: 1.0,
            });
        }
        let keep = |t: f64| t >= -1.0 && t <= duration + 0.5;
        // moves before t=0 collapse into one sample at t=0 (the starting position)
        let mut moves: Vec<MoveEvent> = vec![];
        let mut before: Option<MoveEvent> = None;
        for (t, x, y) in &raw.moves {
            let m = MoveEvent { t: rel(*t), x: nx(*x), y: ny(*y) };
            if m.t < 0.0 {
                before = Some(MoveEvent { t: 0.0, ..m });
            } else if m.t <= duration + 0.5 {
                moves.push(m);
            }
        }
        if let Some(b) = before {
            moves.insert(0, b);
        }
        write_json(&self.dir.file("screen_times.json"), &frame_times)?;
        let events = InputEvents {
            moves,
            clicks: raw
                .buttons
                .iter()
                .map(|(t, x, y, b, down)| ClickEvent { t: rel(*t), x: nx(*x), y: ny(*y), button: *b, down: *down })
                .filter(|c| keep(c.t))
                .collect(),
            keys: raw.keys.iter().map(|(t, l)| KeyEvent { t: rel(*t), label: l.clone() }).filter(|k| keep(k.t)).collect(),
            shapes: raw.shapes.iter().map(|(t, id)| CursorShapeEvent { t: rel(*t).max(0.0), id: id.clone() }).collect(),
            images,
            wheels: raw
                .wheels
                .iter()
                .map(|(t, x, y, dx, dy)| WheelEvent { t: rel(*t), x: nx(*x), y: ny(*y), dx: *dx, dy: *dy })
                .filter(|w| keep(w.t))
                .collect(),
        };
        self.dir.write_events(&events)?;

        // ---- meta
        let pauses: Vec<(f64, f64)> =
            self.pauses.iter().map(|(a, b)| (rel(*a).max(0.0), rel(b.unwrap_or(end)).min(duration))).filter(|(a, b)| b > a).collect();
        let audio_meta = |file: &str, first: Option<Instant>| -> Option<AudioMeta> {
            let p = self.dir.file(file);
            let ok = p.exists() && std::fs::metadata(&p).map(|m| m.len() > 1024).unwrap_or(false);
            ok.then(|| AudioMeta { file: file.to_string(), offset: first.map(rel).unwrap_or(0.0) })
        };
        let camera = match cam_size {
            Some(Ok((w, h))) if self.dir.file("camera.mp4").exists() => Some(CameraMeta {
                file: "camera.mp4".into(),
                width: w,
                height: h,
                fps: CAMERA_FPS,
                offset: cam_first.map(rel).unwrap_or(0.0),
            }),
            Some(Err(e)) => {
                log::error!("camera: {e}");
                None
            }
            _ => None,
        };
        let meta = RecordingMeta {
            version: 1,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            created_unix: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            platform: std::env::consts::OS.to_string(),
            screen: ScreenMeta {
                file: "screen.mp4".into(),
                width: d.width & !1,
                height: d.height & !1,
                fps: self.fps,
                crop: self.crop,
                scale: d.scale,
                times_file: Some("screen_times.json".into()),
            },
            camera,
            mic: audio_meta("mic.wav", mic_first),
            system_audio: audio_meta("system.wav", sys_first),
            duration,
            pauses,
        };
        self.dir.write_meta(&meta)?;

        // ---- default project with auto zooms
        let project = default_project(&meta, &events, self.dir.name());
        self.dir.write_project(&project)?;
        Ok(self.dir.clone())
    }
}

/// Build the default editable project (auto zooms from clicks).
pub fn default_project(meta: &RecordingMeta, events: &InputEvents, name: String) -> ProjectConfig {
    let mut p = ProjectConfig::new_for(meta, name);
    let (_, clicks) = kinora_motion::to_content_space(events, meta.screen.crop);
    p.zooms = kinora_motion::auto_zoom_segments(&clicks, meta.duration, p.zoom.default_amount, 1);
    if meta.camera.is_none() {
        p.camera.hidden = true;
    }
    p
}
