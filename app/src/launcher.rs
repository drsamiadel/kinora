//! The recorder window: pick what to record, devices, start recording, recent recordings.
//!
//! No window shows during a recording: the countdown, timer, Pause / Stop and errors live in
//! the notch, driven by `"kinora.recording"` events (`runtime::emit`, any thread):
//! `"countdown N"` (seconds left, only when the countdown is on), `"start <elapsed>"` (also on
//! resume), `"pause <elapsed>"`, `"stop"`, `"cancel"` (countdown cancelled) and
//! `"failed <message>"` (could not start / save; translated message). Preferences are the
//! shared `rec.*` keys ([`crate::settings`]), so the notch's Record panel can start a
//! recording with [`start_recording`] / [`pick_area_and_record`].

use crate::settings::{Settings, SourceMode};
use crate::theme::*;
use crate::titlebar::TitleDrag;
use gpui::prelude::*;
use gpui::*;
use kinora_capture::audio::{list_mics, MicMeter};
use kinora_capture::camera::{list_cameras, CameraFeed};
use kinora_capture::{AudioSession, DisplayInfo, HotkeyAction, Session, SessionOptions, Target, WindowInfo};
use crate::rtl_text::v;
use kinora_shell_core::{runtime, services, settings as store, tr};

/// Send a `"kinora.recording"` event to the notch.
fn rec_event(payload: &str) {
    runtime::emit("kinora.recording", payload);
}

/// Tell the user a recording could not start (or be saved): an important notch toast, or a
/// Windows notification when the notch is turned off.
fn report_failure(msg: &str) {
    log::error!("{msg}");
    rec_event(&format!("failed {msg}"));
    if !store::get_bool("notch.enabled", true) {
        services::notify_important(&tr("Recording failed"), msg);
    }
}

fn ffmpeg_missing() -> String {
    tr("Recording needs ffmpeg, which is not installed. Open the recorder and press \"Install ffmpeg\".")
}

/// The recording in progress: screen (+ audio, camera) or audio only.
enum Active {
    Screen(Session),
    Audio(AudioSession),
}

impl Active {
    fn elapsed(&self) -> f64 {
        match self {
            Active::Screen(s) => s.elapsed(),
            Active::Audio(s) => s.elapsed(),
        }
    }
    fn is_paused(&self) -> bool {
        match self {
            Active::Screen(s) => s.is_paused(),
            Active::Audio(s) => s.is_paused(),
        }
    }
    fn pause(&mut self) {
        match self {
            Active::Screen(s) => s.pause(),
            Active::Audio(s) => s.pause(),
        }
    }
    fn resume(&mut self) {
        match self {
            Active::Screen(s) => s.resume(),
            Active::Audio(s) => s.resume(),
        }
    }
    /// (folder, is audio-only)
    fn stop(self) -> anyhow::Result<(ProjectDir, bool)> {
        match self {
            Active::Screen(s) => s.stop().map(|d| (d, false)),
            Active::Audio(s) => s.stop().map(|d| (d, true)),
        }
    }
}
use kinora_project::ProjectDir;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    Camera,
    Mic,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Phase {
    Idle,
    Countdown(Instant),
    Recording,
    Stopping,
}

struct Recent {
    dir: ProjectDir,
    name: String,
    duration: f64,
    thumb: Option<PathBuf>,
    audio: bool,
}

pub struct Launcher {
    settings: Settings,
    displays: Vec<DisplayInfo>,
    windows: Vec<WindowInfo>,
    cameras: Vec<String>,
    mics: Vec<String>,
    camera_feed: Option<Arc<CameraFeed>>,
    camera_opening: bool,
    cam_img: Option<Arc<RenderImage>>,
    cam_seq: u64,
    meter: Option<MicMeter>,
    level: f32,
    picker: Option<Picker>,
    recents: Vec<Recent>,
    session: Option<Active>,
    importing: bool,
    pub phase: Phase,
    /// Last countdown second sent to the notch.
    cd_sent: Option<u32>,
    /// Settings changes (to pick up `rec.*` edits made in the notch).
    prefs_rx: crossbeam_channel::Receiver<String>,
    error: Option<String>,
    hotkeys: crossbeam_channel::Receiver<HotkeyAction>,
    window: Option<AnyWindowHandle>,
    /// Hidden while an editor window is open.
    hidden: bool,
    /// Sent to the tray: the user closed the recorder (or Kinora started hidden). The window
    /// stays alive (hidden) so the recording hotkeys keep working; reopened from the hub/tray.
    parked: bool,
    top_tick: u32,
    hwnd: Option<isize>,
    ffmpeg_ok: bool,
    /// The winget install window is open; Kinora is waiting for ffmpeg to appear.
    ffmpeg_installing: bool,
}

/// Create the recorder window. `show == false` creates it hidden ("parked"): it still owns the
/// recording hotkeys and is shown later with [`open_recorder`].
pub fn open_launcher(cx: &mut App, show: bool) {
    let size = size(px(392.), px(700.));
    let bounds = Bounds::centered(None, size, cx);
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions { title: Some("Kinora".into()), appears_transparent: true, traffic_light_position: NATIVE_WINDOW_BUTTONS.then(|| point(px(14.), px(14.))) }),
                is_resizable: false,
                window_min_size: Some(size),
                app_id: Some("kinora".into()),
                show,
                focus: show,
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| Launcher::new(!show, window, cx));
                // Closing the recorder sends it to the tray instead of quitting Kinora.
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    let _ = weak.update(cx, |l, cx| l.park(window, cx));
                    cx.defer(crate::recorder_closed);
                    false
                });
                view
            },
        )
        .expect("open launcher window");
    let _ = handle.update(cx, |l, window, _| {
        l.window = Some(window.window_handle());
        l.hwnd = crate::theme::native_handle(window);
    });
    cx.set_global(LauncherWindow(handle));
}

struct LauncherWindow(WindowHandle<Launcher>);

/// Show the recorder window (from the hub, tray or `open_tool("record")`); `audio` switches it
/// to sound-only mode.
pub fn open_recorder(cx: &mut App, audio: bool) {
    let Some(h) = cx.try_global::<LauncherWindow>().map(|g| g.0) else {
        open_launcher(cx, true);
        return;
    };
    let r = h.update(cx, |l, window, cx| {
        if audio && l.settings.mode != SourceMode::Audio && l.phase == Phase::Idle {
            l.settings.mode = SourceMode::Audio;
            l.picker = None;
            l.close_camera(cx);
            l.save();
        }
        let was_invisible = l.invisible();
        l.parked = false;
        l.hidden = false;
        if let Some(hwnd) = crate::theme::native_handle(window) {
            kinora_capture::set_window_shown(hwnd, true);
        }
        window.activate_window();
        if was_invisible && l.phase == Phase::Idle {
            if l.settings.camera_on && l.settings.mode != SourceMode::Audio {
                l.open_camera(cx);
            }
            l.restart_meter();
            l.load_recents(cx);
        }
        cx.notify();
    });
    if r.is_err() {
        open_launcher(cx, true);
    }
}
impl Global for LauncherWindow {}

/// Number of open editor windows; the launcher comes back when it hits 0.
pub static OPEN_EDITORS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Hide the launcher while the studio is open (it keeps running for hotkeys).
pub fn hide_launcher(cx: &mut App) {
    let Some(h) = cx.try_global::<LauncherWindow>().map(|g| g.0) else {
        log::warn!("hide_launcher: no launcher");
        return;
    };
    let r = h.update(cx, |l, window, cx| {
        if l.phase != Phase::Idle || l.hidden {
            return;
        }
        l.hidden = true;
        l.picker = None;
        l.meter = None;
        l.close_camera(cx);
        if let Some(hwnd) = crate::theme::native_handle(window) {
            kinora_capture::set_window_shown(hwnd, false);
        }
    });
    if let Err(e) = r {
        log::warn!("hide_launcher: {e}");
    }
}

/// Bring the launcher back once the last editor closes.
pub fn show_launcher(cx: &mut App) {
    if OPEN_EDITORS.load(std::sync::atomic::Ordering::SeqCst) > 0 {
        return;
    }
    let Some(h) = cx.try_global::<LauncherWindow>().map(|g| g.0) else { return };
    let _ = h.update(cx, |l, window, cx| {
        if !l.hidden {
            return;
        }
        l.hidden = false;
        if l.parked {
            return;
        }
        if let Some(hwnd) = crate::theme::native_handle(window) {
            kinora_capture::set_window_shown(hwnd, true);
            window.activate_window();
        }
        if l.phase == Phase::Idle {
            if l.settings.camera_on && l.settings.mode != SourceMode::Audio {
                l.open_camera(cx);
            }
            l.restart_meter();
        }
        l.load_recents(cx);
        cx.notify();
    });
}

impl Launcher {
    fn new(parked: bool, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::settings::migrate();
        let prefs_rx = store::subscribe();
        let settings = Settings::load();
        let mut me = Self {
            displays: kinora_capture::list_displays(),
            windows: vec![],
            cameras: vec![],
            mics: list_mics(),
            camera_feed: None,
            camera_opening: false,
            cam_img: None,
            cam_seq: 0,
            meter: None,
            level: 0.0,
            picker: None,
            recents: vec![],
            session: None,
            importing: false,
            phase: Phase::Idle,
            cd_sent: None,
            prefs_rx,
            hidden: false,
            parked,
            top_tick: 0,
            hwnd: None,
            error: None,
            hotkeys: kinora_capture::spawn_hotkeys(),
            window: None,
            ffmpeg_ok: kinora_project::ffmpeg_available(),
            ffmpeg_installing: false,
            settings,
        };
        me.fix_display();
        if me.settings.mode == SourceMode::Window {
            me.windows = kinora_capture::list_windows();
        }
        if !me.parked {
            me.load_recents(cx);
            me.restart_meter();
        }
        // cameras are slow to enumerate: do it off the UI thread
        cx.spawn(async move |this, cx| {
            let cams = cx.background_executor().spawn(async move { list_cameras() }).await;
            let _ = this.update(cx, |l, cx| {
                l.cameras = cams;
                if l.settings.camera.as_ref().map(|c| !l.cameras.contains(c)).unwrap_or(true) {
                    l.settings.camera = l.cameras.first().cloned();
                    l.save();
                }
                if l.settings.camera_on && l.settings.mode != SourceMode::Audio && !l.invisible() {
                    l.open_camera(cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            if this.update(cx, |l, cx| l.tick(cx)).is_err() {
                break;
            }
        })
        .detach();
        me
    }

    fn save(&self) {
        self.settings.save();
    }

    /// Saved display gone (or none yet): use the primary display.
    fn fix_display(&mut self) {
        if self.settings.display_id.is_none() || !self.displays.iter().any(|d| Some(d.id) == self.settings.display_id) {
            self.settings.display_id = self.displays.iter().find(|d| d.primary).or(self.displays.first()).map(|d| d.id);
            if self.settings.display_id.is_some() {
                self.save();
            }
        }
    }

    /// `rec.*` settings changed elsewhere (the notch's Record panel): follow them.
    fn reload_prefs(&mut self, cx: &mut Context<Self>) {
        let new = Settings::load();
        if new == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, new);
        if self.phase != Phase::Idle || self.invisible() {
            cx.notify();
            return;
        }
        let cam_wanted = self.settings.camera_on && self.settings.mode != SourceMode::Audio;
        if !cam_wanted || old.camera != self.settings.camera {
            self.close_camera(cx);
        }
        if cam_wanted {
            self.open_camera(cx);
        }
        if old.mic_on != self.settings.mic_on || old.mic != self.settings.mic {
            self.restart_meter();
        }
        if self.settings.mode == SourceMode::Window && old.mode != SourceMode::Window {
            self.windows = kinora_capture::list_windows();
        }
        cx.notify();
    }

    /// Not on screen (editor open, or parked in the tray).
    fn invisible(&self) -> bool {
        self.hidden || self.parked
    }

    fn park(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.parked = true;
        if self.phase == Phase::Idle {
            self.picker = None;
            self.meter = None;
            self.close_camera(cx);
        }
        if let Some(hwnd) = crate::theme::native_handle(window) {
            kinora_capture::set_window_shown(hwnd, false);
        }
    }

    fn load_recents(&mut self, cx: &mut Context<Self>) {
        self.recents = kinora_project::list_recordings()
            .into_iter()
            .take(4)
            .filter_map(|d| {
                if d.is_audio() {
                    let meta = d.read_audio_meta().ok()?;
                    let p = d.read_audio_project().ok();
                    let name = p.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| d.name());
                    let dur = p.map(|p| kinora_project::output_duration(&p.clips)).unwrap_or(meta.duration);
                    return Some(Recent { dir: d, name, duration: dur, thumb: None, audio: true });
                }
                let meta = d.read_meta().ok()?;
                let name = d.read_project().map(|p| p.name).unwrap_or_else(|_| d.name());
                let thumb = d.file("thumb.jpg");
                let dur = d
                    .read_project()
                    .map(|p| kinora_project::output_duration(&p.clips))
                    .unwrap_or(meta.duration);
                Some(Recent { dir: d, name, duration: dur, thumb: thumb.exists().then_some(thumb), audio: false })
            })
            .collect();
        // make missing thumbnails in the background
        let missing: Vec<ProjectDir> = self.recents.iter().filter(|r| r.thumb.is_none() && !r.audio).map(|r| r.dir.clone()).collect();
        if !missing.is_empty() {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async move {
                        for d in missing {
                            let _ = kinora_media::decode::thumbnail(&d.file("screen.mp4"), &d.file("thumb.jpg"), 240);
                        }
                    })
                    .await;
                let _ = this.update(cx, |l, cx| {
                    for r in l.recents.iter_mut() {
                        let t = r.dir.file("thumb.jpg");
                        if t.exists() {
                            r.thumb = Some(t);
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn restart_meter(&mut self) {
        self.meter = None;
        if self.settings.mic_on && self.session.is_none() && !self.invisible() {
            self.meter = MicMeter::start(self.settings.mic.clone()).ok();
        }
    }

    fn open_camera(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.settings.camera.clone() else { return };
        if self.camera_opening {
            return;
        }
        if let Some(f) = &self.camera_feed {
            if f.name == name {
                return;
            }
        }
        self.camera_feed = None;
        self.camera_opening = true;
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { CameraFeed::open(&name) }).await;
            let _ = this.update(cx, |l, cx| {
                l.camera_opening = false;
                match res {
                    Ok(f) => {
                        if l.settings.camera_on {
                            l.camera_feed = Some(f);
                        }
                    }
                    Err(e) => l.error = Some(format!("Camera: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close_camera(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = self.camera_feed.take() {
            cx.background_executor().spawn(async move { drop(f) }).detach();
        }
        if let Some(img) = self.cam_img.take() {
            cx.drop_image(img, None);
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        self.top_tick = self.top_tick.wrapping_add(1);
        if self.invisible() && self.top_tick % 20 == 0 {
            if let Some(h) = self.hwnd {
                kinora_capture::set_window_shown(h, false);
            }
        }
        // preferences changed in the notch
        let mut prefs_changed = false;
        while let Ok(k) = self.prefs_rx.try_recv() {
            prefs_changed |= k.starts_with("rec.") || k == store::ALL;
        }
        if prefs_changed {
            self.reload_prefs(cx);
        }
        // hotkeys
        while let Ok(a) = self.hotkeys.try_recv() {
            match a {
                HotkeyAction::ToggleRecording => match self.phase {
                    Phase::Idle => self.start(cx),
                    Phase::Recording | Phase::Countdown(_) => self.stop(cx),
                    Phase::Stopping => {}
                },
                HotkeyAction::TogglePause => self.toggle_pause(cx),
            }
        }
        if let Phase::Countdown(until) = self.phase {
            if self.settings.countdown {
                let left = until.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u32;
                if self.cd_sent != Some(left) {
                    self.cd_sent = Some(left);
                    rec_event(&format!("countdown {left}"));
                }
            }
            let waiting_cam = self.settings.mode != SourceMode::Audio && self.settings.camera_on && self.camera_opening && Instant::now() < until + Duration::from_secs(6);
            if Instant::now() >= until && !waiting_cam {
                self.begin_session(cx);
            }
        }
        // camera preview (only while the launcher is visible / idle)
        if self.phase == Phase::Idle && !self.invisible() {
            if let Some(feed) = &self.camera_feed {
                if let Some(f) = feed.latest() {
                    if f.seq != self.cam_seq {
                        self.cam_seq = f.seq;
                        let step = ((f.width / 360).max(1)) as usize;
                        let (w, h) = (f.width as usize / step, f.height as usize / step);
                        let mut bgra = Vec::with_capacity(w * h * 4);
                        for y in 0..h {
                            for x in 0..w {
                                let i = ((y * step) * f.width as usize + x * step) * 3;
                                bgra.extend_from_slice(&[f.rgb[i + 2], f.rgb[i + 1], f.rgb[i], 255]);
                            }
                        }
                        if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bgra) {
                            let new = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
                            if let Some(old) = self.cam_img.replace(new) {
                                cx.drop_image(old, None);
                            }
                        }
                    }
                }
            }
            self.level = self.meter.as_ref().map(|m| m.level()).unwrap_or(0.0);
            cx.notify();
        }
    }

    // ------------------------------------------------------------ recording

    fn target(&self) -> Result<Target, String> {
        match self.settings.mode {
            SourceMode::Display => self.settings.display_id.map(Target::Display).ok_or_else(|| tr("Pick a display")),
            SourceMode::Window => {
                let id = self.settings.window_id.ok_or_else(|| tr("Pick a window to record"))?;
                if kinora_capture::window_rect(id).is_none() {
                    return Err(tr("That window is gone. Pick another one."));
                }
                Ok(Target::Window(id))
            }
            SourceMode::Area => {
                let (d, x, y, w, h) = self.settings.area.ok_or_else(|| tr("Select an area first"))?;
                if !self.displays.iter().any(|x| x.id == d) {
                    return Err(tr("The display of that area is gone. Select the area again."));
                }
                Ok(Target::Area { display: d, x, y, w, h })
            }
            // audio mode records no screen (the target is not used)
            SourceMode::Audio => self
                .displays
                .iter()
                .find(|d| d.primary)
                .or(self.displays.first())
                .map(|d| Target::Display(d.id))
                .ok_or_else(|| tr("No display")),
        }
    }

    /// Could not start: tell the user (notch toast / inline error) and go back to idle.
    fn start_failed(&mut self, msg: String, cx: &mut Context<Self>) {
        report_failure(&msg);
        self.error = Some(msg);
        self.restart_meter();
        cx.notify();
    }

    /// Open the winget install window and wait (up to 20 minutes) for ffmpeg to show up.
    fn install_ffmpeg(&mut self, cx: &mut Context<Self>) {
        if self.ffmpeg_installing {
            return;
        }
        if !kinora_project::tools::start_ffmpeg_install() {
            self.error = Some(tr("Could not open the installer. Install ffmpeg from https://www.gyan.dev/ffmpeg/builds/"));
            cx.notify();
            return;
        }
        self.ffmpeg_installing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let t0 = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let ok = cx.background_executor().spawn(async { kinora_project::ffmpeg_available() }).await;
                let give_up = t0.elapsed() > Duration::from_secs(20 * 60);
                if ok || give_up {
                    let _ = this.update(cx, |l, cx| {
                        l.ffmpeg_installing = false;
                        l.ffmpeg_ok = ok;
                        if ok {
                            l.error = None;
                            services::notch_toast("\u{E7C8}", &tr("Recorder"), &tr("ffmpeg is installed: you can record now"), 4000);
                        }
                        cx.notify();
                    });
                    break;
                }
            }
        })
        .detach();
    }

    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.phase != Phase::Idle {
            return;
        }
        // The notch may have changed the preferences since the last tick.
        self.settings = Settings::load();
        if !self.ffmpeg_ok {
            self.ffmpeg_ok = kinora_project::ffmpeg_available();
            if !self.ffmpeg_ok {
                // The notch toast explains; the recorder window shows the install button.
                report_failure(&ffmpeg_missing());
                cx.notify();
                return;
            }
        }
        self.displays = kinora_capture::list_displays();
        self.fix_display();
        if let Err(e) = self.target() {
            self.start_failed(e, cx);
            return;
        }
        if self.settings.mode == SourceMode::Audio && !self.settings.mic_on && !self.settings.system_audio {
            self.start_failed(tr("Turn on the microphone or system audio to record sound."), cx);
            return;
        }
        self.error = None;
        self.meter = None;
        if !self.invisible() {
            if let Some(w) = self.window {
                let _ = w.update(cx, |_, window, _| window.minimize_window());
            }
        }
        if self.settings.camera_on && self.camera_feed.is_none() && self.settings.mode != SourceMode::Audio {
            self.open_camera(cx);
        }
        let delay = if self.settings.countdown { 3.0 } else { 0.25 };
        self.phase = Phase::Countdown(Instant::now() + Duration::from_secs_f64(delay));
        self.cd_sent = None;
        if self.settings.countdown {
            self.cd_sent = Some(3);
            rec_event("countdown 3");
        }
        cx.notify();
    }

    fn begin_session(&mut self, cx: &mut Context<Self>) {
        self.cd_sent = None;
        if self.settings.mode == SourceMode::Audio {
            match AudioSession::start(self.settings.mic_on.then(|| self.settings.mic.clone()), self.settings.system_audio) {
                Ok(s) => {
                    if !s.warnings.is_empty() {
                        log::warn!("recording warnings: {:?}", s.warnings);
                    }
                    self.session = Some(Active::Audio(s));
                    self.phase = Phase::Recording;
                    rec_event("start 0");
                }
                Err(e) => self.fail(format!("{}: {e:#}", tr("Could not start recording")), cx),
            }
            cx.notify();
            return;
        }
        let target = match self.target() {
            Ok(t) => t,
            Err(e) => {
                self.fail(e, cx);
                return;
            }
        };
        let opts = SessionOptions {
            target,
            mic: self.settings.mic_on.then(|| self.settings.mic.clone()),
            system_audio: self.settings.system_audio,
            camera: if self.settings.camera_on { self.camera_feed.clone() } else { None },
            fps: self.settings.fps,
            record_keys: self.settings.record_keys,
            record_clicks: self.settings.record_clicks,
        };
        match Session::start(opts) {
            Ok(s) => {
                if !s.warnings.is_empty() {
                    log::warn!("recording warnings: {:?}", s.warnings);
                }
                kinora_capture::set_app_windows_excluded(true);
                self.session = Some(Active::Screen(s));
                self.phase = Phase::Recording;
                rec_event("start 0");
            }
            Err(e) => self.fail(format!("{}: {e:#}", tr("Could not start recording")), cx),
        }
        cx.notify();
    }

    fn fail(&mut self, msg: String, cx: &mut Context<Self>) {
        report_failure(&msg);
        self.error = Some(msg);
        self.phase = Phase::Idle;
        self.cd_sent = None;
        self.restore(cx);
        self.restart_meter();
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        if self.invisible() {
            return;
        }
        if let Some(w) = self.window {
            let _ = w.update(cx, |_, window, _| window.activate_window());
        }
    }

    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = self.session.as_mut() {
            if s.is_paused() {
                s.resume();
                rec_event(&format!("start {}", s.elapsed() as u64));
            } else {
                s.pause();
                rec_event(&format!("pause {}", s.elapsed() as u64));
            }
            cx.notify();
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Countdown(_) => {
                self.phase = Phase::Idle;
                self.cd_sent = None;
                rec_event("cancel");
                self.restore(cx);
                self.restart_meter();
                cx.notify();
                return;
            }
            Phase::Recording => {}
            _ => return,
        }
        let Some(session) = self.session.take() else { return };
        self.phase = Phase::Stopping;
        rec_event("stop");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { session.stop().map_err(|e| format!("{e:#}")) }).await;
            let _ = this.update(cx, |l, cx| {
                l.phase = Phase::Idle;
                match res {
                    Ok((dir, true)) => {
                        l.load_recents(cx);
                        crate::audio_editor::open_audio_editor(dir, cx);
                    }
                    Ok((dir, false)) => {
                        let _ = kinora_media::decode::thumbnail(&dir.file("screen.mp4"), &dir.file("thumb.jpg"), 240);
                        l.load_recents(cx);
                        // "Kinora can help": offer captions when they are on and a model is ready.
                        let captions_ready = kinora_captions::enabled() && kinora_captions::models::is_ready(&kinora_captions::model());
                        #[cfg(windows)]
                        kinora_hints::recording_saved(&dir.path, captions_ready);
                        #[cfg(not(windows))]
                        let _ = captions_ready;
                        crate::editor::open_editor(dir, cx);
                    }
                    Err(e) => {
                        let msg = format!("{}: {e}", tr("The recording could not be saved"));
                        report_failure(&msg);
                        l.error = Some(msg);
                        l.restore(cx);
                    }
                }
                l.restart_meter();
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_area(&mut self, area: Option<(u64, i32, i32, u32, u32)>, record_now: bool, cx: &mut Context<Self>) {
        if let Some(a) = area {
            self.settings.area = Some(a);
            self.settings.mode = SourceMode::Area;
            self.save();
        }
        self.restore(cx);
        cx.notify();
        if record_now && area.is_some() {
            self.start(cx);
        }
    }

    // ------------------------------------------------------------ UI pieces

    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(42.))
            .flex()
            .items_center()
            .pl(px(TITLEBAR_PAD_LEFT))
            .pr(px(14.))
            .gap(px(8.))
            .child(div().flex().items_center().gap(px(8.)).flex_1().h_full().title_drag().child(
                img(crate::theme::logo()).size(px(20.)),
            ).child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child("Kinora")))
            // macOS draws its own traffic lights (closing parks the window, see `open_launcher`).
            .when(!NATIVE_WINDOW_BUTTONS, |d| {
                d.child(
                    icon_button("min", "minus", 14.)
                        .window_control_area(WindowControlArea::Min)
                        .on_click(cx.listener(|_, _, window, _| window.minimize_window())),
                )
                .child(
                    icon_button("close", "x", 14.)
                        .window_control_area(WindowControlArea::Close)
                        .on_click(cx.listener(|l, _, window, cx| {
                            l.park(window, cx);
                            cx.defer(crate::recorder_closed);
                        })),
                )
            })
    }

    fn mode_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |mode: SourceMode, name: &'static str, ic: &'static str, cx: &mut Context<Self>| {
            let sel = self.settings.mode == mode;
            div()
                .id(name)
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .py(px(8.))
                .rounded(px(9.))
                .cursor_pointer()
                .text_size(px(12.5))
                .when(sel, |d| d.bg(rgb(RAISE2)).text_color(rgb(FG)).font_weight(FontWeight::SEMIBOLD))
                .when(!sel, |d| d.text_color(rgb(MUTED)).hover(|s| s.text_color(rgb(FG))))
                .child(icon(ic, 14., if sel { FG } else { MUTED }))
                .child(name)
                .on_click(cx.listener(move |l, _, window, cx| {
                    let was_audio = l.settings.mode == SourceMode::Audio;
                    l.settings.mode = mode;
                    // the webcam is not used for sound-only recordings: release it
                    if mode == SourceMode::Audio && !was_audio {
                        l.picker = None;
                        l.close_camera(cx);
                    } else if was_audio && mode != SourceMode::Audio && l.settings.camera_on {
                        l.open_camera(cx);
                    }
                    if mode == SourceMode::Window {
                        l.windows = kinora_capture::list_windows();
                    }
                    if mode == SourceMode::Area && l.settings.area.is_none() {
                        l.select_area(window, cx);
                    }
                    l.save();
                    cx.notify();
                }))
        };
        div()
            .flex()
            .p(px(3.))
            .gap(px(3.))
            .rounded(px(11.))
            .bg(rgb(BG))
            .child(tab(SourceMode::Display, "Display", "monitor", cx))
            .child(tab(SourceMode::Window, "Window", "window", cx))
            .child(tab(SourceMode::Area, "Area", "area", cx))
            .child(tab(SourceMode::Audio, "Audio", "wave", cx))
    }

    fn import_audio(&mut self, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Open audio or video".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(src) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |l, cx| {
                l.importing = true;
                cx.notify();
            });
            let res = cx.background_executor().spawn(async move { kinora_media::audio_studio::import_file(&src).map_err(|e| format!("{e:#}")) }).await;
            let _ = this.update(cx, |l, cx| {
                l.importing = false;
                match res {
                    Ok(dir) => {
                        l.load_recents(cx);
                        crate::audio_editor::open_audio_editor(dir, cx);
                    }
                    Err(e) => l.error = Some(format!("Import failed: {e}")),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select_area(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let d = self
            .settings
            .display_id
            .and_then(|id| self.displays.iter().find(|d| d.id == id).cloned())
            .or_else(|| self.displays.first().cloned());
        if let Some(d) = d {
            window.minimize_window();
            crate::area::open_area_selector(cx.entity().downgrade(), d, cx);
        }
    }

    fn source_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.settings.mode {
            SourceMode::Display => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .children(self.displays.iter().enumerate().map(|(i, d)| {
                    let sel = Some(d.id) == self.settings.display_id;
                    let id = d.id;
                    row_select(SharedString::from(format!("disp-{i}")), "monitor", d.name.clone(), if d.primary { "Main".into() } else { String::new() }, sel)
                        .on_click(cx.listener(move |l, _, _, cx| {
                            l.settings.display_id = Some(id);
                            l.save();
                            cx.notify();
                        }))
                }))
                .into_any_element(),
            SourceMode::Window => div()
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .items_center()
                        .child(label(format!("{} windows", self.windows.len())))
                        .child(icon_button("refresh-win", "refresh", 13.).on_click(cx.listener(|l, _, _, cx| {
                            l.windows = kinora_capture::list_windows();
                            cx.notify();
                        }))),
                )
                .child(
                    div()
                        .id("win-list")
                        .max_h(px(168.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .children(self.windows.iter().enumerate().map(|(i, w)| {
                            let sel = Some(w.id) == self.settings.window_id;
                            let id = w.id;
                            row_select(SharedString::from(format!("win-{i}")), "window", w.title.clone(), format!("{}×{}", w.width, w.height), sel)
                                .on_click(cx.listener(move |l, _, _, cx| {
                                    l.settings.window_id = Some(id);
                                    l.save();
                                    cx.notify();
                                }))
                        })),
                )
                .into_any_element(),
            SourceMode::Audio => div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .p(px(10.))
                        .rounded(px(10.))
                        .bg(rgb(RAISE))
                        .child(div().size(px(34.)).rounded(px(9.)).bg(rgb(0x123b2f)).flex().items_center().justify_center().child(icon("wave", 17., OK)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(div().text_size(px(13.)).text_color(rgb(FG)).child("Sound only"))
                                .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child("Record your voice and/or computer sound, then polish it in the audio studio.")),
                        ),
                )
                .child(
                    button("import-audio", if self.importing { "Opening…" } else { "Open audio or video file…" })
                        .child(icon("file-in", 13., FG))
                        .when(self.importing, |d| d.opacity(0.6))
                        .on_click(cx.listener(|l, _, _, cx| l.import_audio(cx))),
                )
                .into_any_element(),
            SourceMode::Area => {
                let text = match self.settings.area {
                    Some((d, _, _, w, h)) => {
                        let dn = self.displays.iter().find(|x| x.id == d).map(|x| x.name.clone()).unwrap_or_default();
                        format!("{w}×{h} on {}", dn.split(" · ").next().unwrap_or(""))
                    }
                    None => "No area selected yet".into(),
                };
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p(px(10.))
                    .rounded(px(10.))
                    .bg(rgb(RAISE))
                    .child(div().flex().items_center().gap(px(8.)).child(icon("area", 15., FG)).child(div().text_size(px(13.)).text_color(rgb(FG)).child(v(text))))
                    .child(button("pick-area", "Select area").on_click(cx.listener(|l, _, window, cx| l.select_area(window, cx))))
                    .into_any_element()
            }
        }
    }

    fn device_row(
        &self,
        id: &'static str,
        ic: &'static str,
        title: &'static str,
        value: String,
        on: bool,
        picker: Option<Picker>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = picker.is_some() && self.picker == picker;
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .p(px(8.))
            .rounded(px(10.))
            .bg(rgb(RAISE))
            .child(div().size(px(28.)).rounded(px(8.)).bg(rgb(RAISE2)).flex().items_center().justify_center().child(icon(ic, 15., if on { FG } else { MUTED })))
            .child(
                div()
                    .id(SharedString::from(format!("{id}-pick")))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .cursor_pointer()
                    .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(title))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(value)))
                            .when(picker.is_some(), |d| d.child(icon("chevron", 12., if open { FG } else { MUTED }))),
                    )
                    .on_click(cx.listener(move |l, _, _, cx| {
                        if picker.is_some() {
                            l.picker = if l.picker == picker { None } else { picker };
                            if l.picker == Some(Picker::Camera) && l.cameras.is_empty() {
                                l.cameras = list_cameras();
                            }
                            if l.picker == Some(Picker::Mic) {
                                l.mics = list_mics();
                            }
                            cx.notify();
                        }
                    })),
            )
            .when(id == "mic" && on, |d| d.child(level_meter(self.level)))
            .child(div().id(SharedString::from(format!("{id}-toggle"))).cursor_pointer().child(toggle(on)).on_click(cx.listener(move |l, _, _, cx| {
                match id {
                    "camera" => {
                        l.settings.camera_on = !l.settings.camera_on;
                        if l.settings.camera_on {
                            if l.settings.camera.is_none() {
                                l.cameras = list_cameras();
                                l.settings.camera = l.cameras.first().cloned();
                            }
                            l.open_camera(cx);
                        } else {
                            l.close_camera(cx);
                        }
                    }
                    "mic" => {
                        l.settings.mic_on = !l.settings.mic_on;
                        l.restart_meter();
                    }
                    _ => l.settings.system_audio = !l.settings.system_audio,
                }
                l.save();
                cx.notify();
            })))
    }

    fn picker_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = self.picker?;
        let (items, current) = match p {
            Picker::Camera => (self.cameras.clone(), self.settings.camera.clone()),
            Picker::Mic => {
                let mut v = vec!["System default".to_string()];
                v.extend(self.mics.clone());
                (v, Some(self.settings.mic.clone().unwrap_or_else(|| "System default".into())))
            }
        };
        Some(
            div()
                .flex_none()
                .flex()
                .flex_col()
                .gap(px(2.))
                .p(px(4.))
                .rounded(px(10.))
                .bg(rgb(BG))
                .border_1()
                .border_color(rgb(LINE))
                .when(items.is_empty(), |d| d.child(div().p(px(8.)).text_size(px(12.)).text_color(rgb(MUTED)).child("No devices found")))
                .children(items.into_iter().enumerate().map(|(i, name)| {
                    let sel = current.as_deref() == Some(name.as_str());
                    let n2 = name.clone();
                    div()
                        .id(SharedString::from(format!("pick-{i}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .px(px(10.))
                        .py(px(7.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgb(if sel { FG } else { MUTED }))
                        .hover(|s| s.bg(rgb(RAISE)).text_color(rgb(FG)))
                        .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(name)))
                        .when(sel, |d| d.child(icon("check", 13., ZOOM)))
                        .on_click(cx.listener(move |l, _, _, cx| {
                            match p {
                                Picker::Camera => {
                                    l.settings.camera = Some(n2.clone());
                                    l.close_camera(cx);
                                    l.settings.camera_on = true;
                                    l.open_camera(cx);
                                }
                                Picker::Mic => {
                                    l.settings.mic = if n2 == "System default" { None } else { Some(n2.clone()) };
                                    l.settings.mic_on = true;
                                    l.restart_meter();
                                }
                            }
                            l.picker = None;
                            l.save();
                            cx.notify();
                        }))
                }))
                .into_any_element(),
        )
    }
}

fn level_meter(level: f32) -> impl IntoElement {
    let l = (level.sqrt() * 1.4).min(1.0);
    div().flex().items_end().gap(px(2.)).h(px(14.)).children((0..6).map(move |i| {
        let th = (i as f32 + 1.0) / 6.0;
        div()
            .w(px(3.))
            .h(px(4. + i as f32 * 2.))
            .rounded(px(1.))
            .bg(rgb(if l >= th { OK } else { LINE }))
    }))
}

fn row_select(id: SharedString, ic: &'static str, title: String, meta: String, sel: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .py(px(8.))
        .rounded(px(9.))
        .cursor_pointer()
        .border_1()
        .border_color(rgb(if sel { ZOOM } else { PANEL }))
        .bg(rgb(if sel { 0x1d1a2e } else { RAISE }))
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(icon(ic, 15., if sel { FG } else { MUTED }))
        .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(title)))
        .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(v(meta)))
}

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cam_value = if self.camera_opening {
            "Starting…".to_string()
        } else {
            self.settings.camera.clone().unwrap_or_else(|| if self.cameras.is_empty() { "No camera".into() } else { "Choose camera".into() })
        };
        let mic_value = self.settings.mic.clone().unwrap_or_else(|| "System default".into());
        let recording = self.phase != Phase::Idle;
        let no_ffmpeg = !self.ffmpeg_ok && !recording;
        let audio_mode = self.settings.mode == SourceMode::Audio;
        let record_label = match self.phase {
            Phase::Idle if audio_mode => "Record audio",
            Phase::Idle => "Start recording",
            Phase::Countdown(_) => "Starting…",
            Phase::Recording => "Recording…",
            Phase::Stopping => "Saving…",
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(PANEL))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .child(self.titlebar(cx))
            .child(
                div()
                    .id("launcher-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(14.))
                    .pb(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .when(no_ffmpeg, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .p(px(10.))
                                .rounded(px(10.))
                                .bg(rgb(0x3a2a12))
                                .text_size(px(12.))
                                .text_color(rgb(0xffd08a))
                                .child(crate::rtl_text::para(tr(if self.ffmpeg_installing {
                                    "Finish the install in the window that opened. Recording becomes available here by itself."
                                } else {
                                    "Recording needs ffmpeg (free). Press \"Install ffmpeg\" below; it takes about a minute."
                                }))),
                        )
                    })
                    .child(div().flex_none().child(self.mode_tabs(cx)))
                    .child(div().flex_none().child(self.source_panel(cx)))
                    .child(label("DEVICES"))
                    .when(!audio_mode, |d| d.child(self.device_row("camera", "camera", "Camera", cam_value, self.settings.camera_on, Some(Picker::Camera), cx)))
                    .when(!audio_mode && self.picker == Some(Picker::Camera), |d| d.children(self.picker_list(cx)))
                    .when(!audio_mode && self.settings.camera_on, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .w_full()
                                .h(px(170.))
                                .rounded(px(12.))
                                .overflow_hidden()
                                .bg(rgb(BG))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(match &self.cam_img {
                                    Some(i) => img(ImageSource::Render(i.clone())).size_full().object_fit(ObjectFit::Cover).into_any_element(),
                                    None => div().text_size(px(12.)).text_color(rgb(MUTED)).child("Camera preview").into_any_element(),
                                }),
                        )
                    })
                    .child(self.device_row("mic", "mic", "Microphone", mic_value, self.settings.mic_on, Some(Picker::Mic), cx))
                    .when(self.picker == Some(Picker::Mic), |d| d.children(self.picker_list(cx)))
                    .child(self.device_row("sys", "speaker", "System audio", "Everything you hear".into(), self.settings.system_audio, None, cx))
                    .child(
                        div()
                            .id("record")
                            .mt(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(10.))
                            .py(px(12.))
                            .rounded(px(12.))
                            .bg(rgb(REC))
                            .when(recording || self.ffmpeg_installing, |d| d.opacity(0.6))
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.92))
                            .when(no_ffmpeg, |d| {
                                // Without ffmpeg the main button installs it (the reason is in the
                                // banner at the top), instead of failing on press.
                                d.child(icon("package", 14., 0xffffff))
                                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xffffff)).child(v(tr(if self.ffmpeg_installing {
                                        "Installing ffmpeg…"
                                    } else {
                                        "Install ffmpeg"
                                    }))))
                                    .on_click(cx.listener(|l, _, _, cx| l.install_ffmpeg(cx)))
                            })
                            .when(!no_ffmpeg, |d| {
                                d.child(icon("record", 14., 0xffffff))
                                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xffffff)).child(record_label))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(5.))
                                            .bg(rgba(0x00000033))
                                            .text_color(rgb(0xffffff))
                                            .child(if cfg!(target_os = "macos") { "⌘⇧R" } else { "Ctrl Shift R" }),
                                    )
                                    .on_click(cx.listener(|l, _, _, cx| l.start(cx)))
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(px(11.))
                            .text_color(rgb(FAINT))
                            .child(if audio_mode {
                                format!("countdown {}", if self.settings.countdown { "on" } else { "off" })
                            } else {
                                format!("{} fps · countdown {}", self.settings.fps, if self.settings.countdown { "on" } else { "off" })
                            })
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .when(!audio_mode, |d| {
                                        d.child(div().id("fps").cursor_pointer().hover(|s| s.text_color(rgb(FG))).child("fps").on_click(cx.listener(|l, _, _, cx| {
                                            l.settings.fps = if l.settings.fps == 60 { 30 } else { 60 };
                                            l.save();
                                            cx.notify();
                                        })))
                                        // Record clicks and scrolling / keyboard shortcuts (crossed out = off).
                                        .child(
                                            div()
                                                .id("rec-clicks")
                                                .cursor_pointer()
                                                .hover(|s| s.text_color(rgb(FG)))
                                                .when(!self.settings.record_clicks, |d| d.line_through())
                                                .child(v(tr("clicks")))
                                                .on_click(cx.listener(|l, _, _, cx| {
                                                    l.settings.record_clicks = !l.settings.record_clicks;
                                                    l.save();
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("rec-keys")
                                                .cursor_pointer()
                                                .hover(|s| s.text_color(rgb(FG)))
                                                .when(!self.settings.record_keys, |d| d.line_through())
                                                .child(v(tr("shortcuts")))
                                                .on_click(cx.listener(|l, _, _, cx| {
                                                    l.settings.record_keys = !l.settings.record_keys;
                                                    l.save();
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .child(div().id("cd").cursor_pointer().hover(|s| s.text_color(rgb(FG))).child("countdown").on_click(cx.listener(|l, _, _, cx| {
                                        l.settings.countdown = !l.settings.countdown;
                                        l.save();
                                        cx.notify();
                                    }))),
                            ),
                    )
                    .when_some(self.error.clone(), |d, e| {
                        d.child(
                            div()
                                .id("err")
                                .p(px(10.))
                                .rounded(px(10.))
                                .bg(rgb(0x3a1c17))
                                .text_size(px(12.))
                                .text_color(rgb(0xffb4a8))
                                .cursor_pointer()
                                .child(crate::rtl_text::para(e))
                                .on_click(cx.listener(|l, _, _, cx| {
                                    l.error = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .mt(px(4.))
                            .flex()
                            .justify_between()
                            .items_center()
                            .child(label("RECENT"))
                            .child(
                                div()
                                    .id("open-folder")
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(rgb(MUTED))
                                    .hover(|s| s.text_color(rgb(FG)))
                                    .child(icon("folder", 12., MUTED))
                                    .child("Open folder")
                                    .on_click(|_, _, _cx| {
                                        let root = kinora_project::recordings_root();
                                        let _ = std::fs::create_dir_all(&root);
                                        { let _ = kinora_shell_core::util::reveal(&root); };
                                    }),
                            ),
                    )
                    .when(self.recents.is_empty(), |d| {
                        d.child(div().text_size(px(12.)).text_color(rgb(FAINT)).child("Your recordings will show up here."))
                    })
                    .children(self.recents.iter().enumerate().map(|(i, r)| {
                        let dir = r.dir.clone();
                        div()
                            .id(SharedString::from(format!("recent-{i}")))
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .p(px(6.))
                            .rounded(px(10.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISE)))
                            .child(
                                div()
                                    .w(px(64.))
                                    .h(px(40.))
                                    .rounded(px(6.))
                                    .overflow_hidden()
                                    .bg(rgb(BG))
                                    .when_some(r.thumb.clone(), |d, t| d.child(img(t).size_full().object_fit(ObjectFit::Cover)))
                                    .when(r.audio, |d| d.bg(rgb(0x123b2f)).flex().items_center().justify_center().child(icon("wave", 18., OK))),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(12.5)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(r.name.clone())))
                                    .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(fmt_clock(r.duration))),
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if dir.is_audio() {
                                    crate::audio_editor::open_audio_editor(dir.clone(), cx)
                                } else {
                                    crate::editor::open_editor(dir.clone(), cx)
                                }
                            }))
                    })),
            )
    }
}

/// Start or stop a recording with the recorder's last settings, from anywhere (notch, tray).
/// Same as Ctrl+Shift+R. Opens the recorder when it was never created.
pub fn toggle_recording(cx: &mut App) {
    let Some(h) = cx.try_global::<LauncherWindow>().map(|g| g.0) else {
        open_recorder(cx, false);
        return;
    };
    let _ = h.update(cx, |l, _window, cx| match l.phase {
        Phase::Idle => l.start(cx),
        Phase::Recording | Phase::Countdown(_) => l.stop(cx),
        Phase::Stopping => {}
    });
}

/// Pause or resume the running recording (same as Ctrl+Shift+P).
pub fn toggle_recording_pause(cx: &mut App) {
    if let Some(h) = cx.try_global::<LauncherWindow>().map(|g| g.0) {
        let _ = h.update(cx, |l, _window, cx| l.toggle_pause(cx));
    }
}

/// The recorder (created hidden, "parked", when it does not exist yet).
fn launcher_handle(cx: &mut App) -> Option<WindowHandle<Launcher>> {
    if cx.try_global::<LauncherWindow>().is_none() {
        open_launcher(cx, false);
    }
    cx.try_global::<LauncherWindow>().map(|g| g.0)
}

/// Start a recording with the shared `rec.*` settings without showing any window (the notch's
/// Record panel "Start"; wire it to `open_tool("record-start")`). The countdown, the recording
/// and any error show in the notch. Does nothing while a recording runs.
pub fn start_recording(cx: &mut App) {
    let Some(h) = launcher_handle(cx) else { return };
    let _ = h.update(cx, |l, _window, cx| l.start(cx));
}

/// Open the area selector on the display under the mouse (wire it to
/// `open_tool("record-area")`). "Record this area" saves the area and starts recording it;
/// "Use area" only saves it (mode Area); Esc / Cancel does nothing.
pub fn pick_area_and_record(cx: &mut App) {
    let Some(h) = launcher_handle(cx) else { return };
    let _ = h.update(cx, |l, window, cx| {
        if l.phase != Phase::Idle {
            return;
        }
        l.settings = Settings::load();
        l.displays = kinora_capture::list_displays();
        #[cfg(windows)]
        let (px_, py_) = {
            let p = kinora_shell_core::shell::cursor();
            (p.x, p.y)
        };
        #[cfg(not(windows))]
        let (px_, py_) = kinora_capture::cursor_position();
        let under = |d: &&DisplayInfo| px_ >= d.x && px_ < d.x + d.width as i32 && py_ >= d.y && py_ < d.y + d.height as i32;
        let d = l.displays.iter().find(under).or_else(|| l.displays.iter().find(|d| d.primary)).or(l.displays.first()).cloned();
        let Some(d) = d else {
            l.start_failed(tr("No display"), cx);
            return;
        };
        if !l.invisible() {
            window.minimize_window();
        }
        crate::area::open_area_selector(cx.entity().downgrade(), d, cx);
    });
}
