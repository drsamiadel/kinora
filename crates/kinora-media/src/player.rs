//! Editor preview: decodes + renders on a background thread, publishes the latest frame.

use crate::audio_preview::AudioPreview;
use crate::decode::VideoDecoder;
use crate::project::LoadedProject;
use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use kinora_project::*;
use kinora_render::{build_scene, output_size, Image, Renderer};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub struct PreviewFrame {
    pub width: u32,
    pub height: u32,
    /// BGRA (what GPUI wants).
    pub bgra: Vec<u8>,
    pub t_out: f64,
    pub seq: u64,
}

enum Cmd {
    Project(Box<ProjectConfig>),
    Seek(f64),
    Play,
    Pause,
    Quality(u32),
}

struct Shared {
    frame: Mutex<Option<Arc<PreviewFrame>>>,
    position: Mutex<f64>,
    playing: AtomicBool,
    seq: AtomicU64,
    error: Mutex<Option<String>>,
}

pub struct Player {
    tx: Sender<Cmd>,
    shared: Arc<Shared>,
    pub duration: Mutex<f64>,
}

impl Player {
    pub fn new(lp: Arc<LoadedProject>, project: ProjectConfig, short_side: u32) -> Self {
        let (tx, rx) = unbounded();
        let shared = Arc::new(Shared {
            frame: Mutex::new(None),
            position: Mutex::new(0.0),
            playing: AtomicBool::new(false),
            seq: AtomicU64::new(0),
            error: Mutex::new(None),
        });
        let dur = output_duration(&project.clips);
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("kinora-player".into())
            .spawn(move || {
                if let Err(e) = run(lp, project, short_side, rx, sh.clone()) {
                    log::error!("player: {e:#}");
                    *sh.error.lock() = Some(format!("{e:#}"));
                }
            })
            .ok();
        Self { tx, shared, duration: Mutex::new(dur) }
    }

    pub fn set_project(&self, p: &ProjectConfig) {
        *self.duration.lock() = output_duration(&p.clips);
        let _ = self.tx.send(Cmd::Project(Box::new(p.clone())));
    }
    pub fn seek(&self, t: f64) {
        *self.shared.position.lock() = t;
        let _ = self.tx.send(Cmd::Seek(t));
    }
    pub fn play(&self) {
        let _ = self.tx.send(Cmd::Play);
    }
    pub fn pause(&self) {
        let _ = self.tx.send(Cmd::Pause);
    }
    pub fn set_quality(&self, short_side: u32) {
        let _ = self.tx.send(Cmd::Quality(short_side));
    }
    pub fn toggle(&self) {
        if self.is_playing() {
            self.pause()
        } else {
            self.play()
        }
    }
    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }
    pub fn position(&self) -> f64 {
        *self.shared.position.lock()
    }
    pub fn latest(&self) -> Option<Arc<PreviewFrame>> {
        self.shared.frame.lock().clone()
    }
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().clone()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // dropping the sender ends the thread
    }
}

fn run(lp: Arc<LoadedProject>, mut project: ProjectConfig, mut short: u32, rx: Receiver<Cmd>, sh: Arc<Shared>) -> anyhow::Result<()> {
    let mut renderer = Renderer::new()?;
    let mut motion = lp.motion(&project);
    let (sw, sh_) = lp.screen_decode_size(1920);
    let mut screen = VideoDecoder::new(&lp.dir.file(&lp.meta.screen.file), lp.meta.screen.fps as f64, sw, sh_);
    let mut camera = lp.meta.camera.as_ref().map(|c| {
        let (cw, ch) = ((c.width / 2) & !1, (c.height / 2) & !1);
        (VideoDecoder::new(&lp.dir.file(&c.file), c.fps as f64, cw.max(2), ch.max(2)), cw.max(2), ch.max(2))
    });
    let audio = AudioPreview::start(lp.clone(), &project);
    let audio_key = |p: &ProjectConfig| (p.audio, p.cursor.click_sound, p.cursor.click_volume, p.cursor.hidden);
    let mut last_audio = audio_key(&project);
    let fps = 30.0;
    let mut dirty = true;
    let mut last_tick = Instant::now();
    loop {
        let playing = sh.playing.load(Ordering::Relaxed);
        let timeout = if playing || dirty { Duration::from_millis(0) } else { Duration::from_millis(40) };
        let mut cmds = vec![];
        match rx.recv_timeout(timeout) {
            Ok(c) => cmds.push(c),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
        while let Ok(c) = rx.try_recv() {
            cmds.push(c);
        }
        for c in cmds {
            match c {
                Cmd::Project(p) => {
                    project = *p;
                    motion = lp.motion(&project);
                    if let Some(a) = &audio {
                        *a.shared.clips.lock() = project.clips.clone();
                        let k = audio_key(&project);
                        if k != last_audio {
                            last_audio = k;
                            a.reload(lp.clone(), &project);
                        }
                    }
                    dirty = true;
                }
                Cmd::Seek(t) => {
                    *sh.position.lock() = t;
                    if let Some(a) = &audio {
                        *a.shared.pos.lock() = t;
                    }
                    dirty = true;
                }
                Cmd::Play => {
                    let dur = output_duration(&project.clips);
                    let mut pos = sh.position.lock();
                    if *pos >= dur - 0.05 {
                        *pos = 0.0;
                    }
                    if let Some(a) = &audio {
                        *a.shared.pos.lock() = *pos;
                        a.shared.playing.store(true, Ordering::Relaxed);
                    }
                    sh.playing.store(true, Ordering::Relaxed);
                    last_tick = Instant::now();
                }
                Cmd::Pause => {
                    sh.playing.store(false, Ordering::Relaxed);
                    if let Some(a) = &audio {
                        a.shared.playing.store(false, Ordering::Relaxed);
                    }
                    dirty = true;
                }
                Cmd::Quality(s) => {
                    short = s;
                    dirty = true;
                }
            }
        }
        let playing = sh.playing.load(Ordering::Relaxed);
        if !playing && !dirty {
            continue;
        }
        let dur = output_duration(&project.clips);
        let tick_start = Instant::now();
        if playing {
            let now = Instant::now();
            let mut pos = sh.position.lock();
            // follow the audio clock when audio is running
            let a_pos = audio.as_ref().filter(|a| a.shared.samples.lock().is_some()).map(|a| *a.shared.pos.lock());
            *pos = match a_pos {
                Some(p) => p,
                None => *pos + now.duration_since(last_tick).as_secs_f64(),
            };
            last_tick = now;
            if *pos >= dur {
                *pos = dur;
                sh.playing.store(false, Ordering::Relaxed);
                if let Some(a) = &audio {
                    a.shared.playing.store(false, Ordering::Relaxed);
                }
            }
        }
        dirty = false;
        let to = *sh.position.lock();
        let (ci, ts) = out_to_src(&project.clips, to.min(dur));
        let speed = project.clips.get(ci).map(|c| c.speed).unwrap_or(1.0);
        let (w, h) = output_size(&lp.meta, project.aspect, short);
        if let Ok(Some(f)) = screen.frame(lp.frames.frame_at(ts)) {
            renderer.set_screen(&Image::new(sw, sh_, f.to_vec()));
        }
        let mut has_cam = false;
        let mut cam_size = (1, 1);
        if !project.camera.hidden || project.layouts.iter().any(|l| l.kind.shows_camera()) {
            if let (Some((dec, cw, ch)), Some(ci)) = (camera.as_mut(), lp.camera_frame_index(ts)) {
                if let Ok(Some(f)) = dec.frame(ci) {
                    renderer.set_camera(&Image::new(*cw, *ch, f.to_vec()));
                    has_cam = true;
                    cam_size = (*cw, *ch);
                }
            }
        }
        let inputs = lp.scene_inputs(&project, &motion, has_cam, cam_size, speed / fps);
        let scene = build_scene(&inputs, ts, w, h);
        let mut px = renderer.render(&scene)?;
        for c in px.as_chunks_mut::<4>().0 {
            c.swap(0, 2);
        }
        let seq = sh.seq.fetch_add(1, Ordering::Relaxed) + 1;
        *sh.frame.lock() = Some(Arc::new(PreviewFrame { width: w, height: h, bgra: px, t_out: to, seq }));
        if playing {
            let spent = tick_start.elapsed();
            let budget = Duration::from_secs_f64(1.0 / fps);
            if spent < budget {
                std::thread::sleep(budget - spent);
            }
        }
    }
    Ok(())
}
