//! Record panel: recording setup inside the notch (opened by the red button on the home page).
//! Mode chips (Screen / Window / Area / Audio only), the target (display list, window list with
//! app icons, or the saved area + "Pick area…"), microphone / system audio / camera toggles
//! with device pickers, FPS, countdown, and a big Start button.
//!
//! Choices are the recorder's own preferences (`rec.*`, [`RecPrefs`]), so the GPUI recorder
//! and the notch always agree. Start asks the app to record (`services::open_tool`:
//! `"record-start"`, or `"record-area"` to select an area first); the countdown and the
//! recording then show in [`crate::rec`]. Displays, windows (+ app ids for icons) and
//! microphones are listed on a worker thread each time the panel opens; cameras (slow) at most
//! every 20 s. Results come back with `runtime::post` + [`with`].
//!
//! With Camera on, "Preview" grows the panel and shows the selected camera live and mirrored
//! (circle or rounded rectangle, like the bubble in the video; see [`crate::campreview`]). The
//! camera is held only while the preview is on screen and is released before the recorder is
//! asked to start, so it can open the same camera. Preview choices: `notch.rec.preview` (bool)
//! and `notch.rec.previewShape` (0 circle, 1 rounded rectangle).

use kinora_capture::DisplayInfo;
use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime;
use kinora_shell_core::{services, settings, shell, tr, trf, util};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::campreview::{self, Preview, Status};
use crate::island::with;
use crate::recprefs::{RecMode, RecPrefs};
use crate::view::*;

const RED: u32 = 0xFF453A;
const WIDTH: f32 = 460.0;
const ROW: f32 = 30.0;
const CAMERAS_TTL: f64 = 20.0;
/// Height of the camera preview block.
const PREV_H: f32 = 150.0;

const MODES: [(RecMode, &str, &str); 4] = [
    (RecMode::Display, "\u{E7F4}", "Screen"),
    (RecMode::Window, "\u{E7C4}", "Window"),
    (RecMode::Area, "\u{E7A8}", "Area"),
    (RecMode::Audio, "\u{E8D6}", "Audio only"),
];

// Region ids.
const ID_CLOSE: i32 = 1;
const ID_MODE: i32 = 10; // ..=13
const ID_TARGET: i32 = 20;
const ID_PICK_AREA: i32 = 21;
const ID_MIC: i32 = 30;
const ID_MIC_DEV: i32 = 31;
const ID_CAM: i32 = 40;
const ID_CAM_DEV: i32 = 41;
const ID_PREVIEW: i32 = 42;
const ID_SHAPE_ROUND: i32 = 43;
const ID_SHAPE_RECT: i32 = 44;
const ID_RETRY: i32 = 45;
const ID_SYS: i32 = 50;
const ID_FPS30: i32 = 51;
const ID_FPS60: i32 = 52;
const ID_COUNTDOWN: i32 = 53;
const ID_START: i32 = 60;
const ID_BACK: i32 = 70;
const ID_REFRESH: i32 = 71;
const ID_LIST: i32 = 97;
const ID_ITEM: i32 = 100; // + index

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Main,
    Targets,
    Mics,
    Cameras,
}

/// A window that can be recorded.
#[derive(Clone, Debug)]
pub struct WinItem {
    id: u64,
    title: String,
    /// AUMID or exe path (icon).
    app: String,
}

/// Device lists from the worker.
pub struct Lists {
    displays: Vec<DisplayInfo>,
    windows: Vec<WinItem>,
    mics: Vec<String>,
}

#[derive(Default)]
pub struct Record {
    open: bool,
    page: Page,
    scroll: usize,
    prefs: RecPrefs,
    displays: Vec<DisplayInfo>,
    windows: Vec<WinItem>,
    mics: Vec<String>,
    cameras: Vec<String>,
    loading: bool,
    cams_loading: bool,
    cams_at: f64,
    pub(crate) preview: Preview,
}

/// Open the panel (home page's record button).
pub fn open(c: &mut Ctl) {
    c.run(|n, c| {
        if n.acts.rec.busy() {
            // A recording is running: show it instead of the setup.
            c.select(Act::Rec);
            c.stick(true);
            return;
        }
        n.acts.record.show(c);
    });
}

fn spawn_worker(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            f()
        })
        .is_ok()
}

/// Recordable windows with their app ids (worker thread; COM for the window property store).
fn list_windows() -> Vec<WinItem> {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let v = kinora_capture::list_windows()
        .into_iter()
        .map(|w| WinItem { id: w.id, app: shell::app_id_for(HWND(w.id as usize as *mut _)), title: w.title })
        .collect();
    if com {
        unsafe { CoUninitialize() };
    }
    v
}

fn preview_on() -> bool {
    settings::get_bool("notch.rec.preview", false)
}

fn preview_round() -> bool {
    settings::get_int("notch.rec.previewShape", 0) == 0
}

fn display_label(i: usize, d: &DisplayInfo) -> String {
    format!("{} · {}×{}", trf!("Display %d", i + 1), d.width, d.height)
}

impl Record {
    fn show(&mut self, c: &mut Ctl) {
        if !settings::get_bool("notch.recording", true) {
            return;
        }
        self.open = true;
        self.page = Page::Main;
        self.scroll = 0;
        self.prefs = RecPrefs::load();
        self.refresh();
        self.preview.retry();
        c.stick(true); // expanded first, so the panel never shows up collapsed
        c.select(Act::Record);
        c.update();
        self.sync_preview();
    }

    fn close(&mut self, c: &mut Ctl) {
        if !self.open {
            return;
        }
        self.open = false;
        self.page = Page::Main;
        self.sync_preview();
        c.update();
    }

    pub fn stop(&mut self) {
        self.open = false;
        self.preview.stop_all();
    }

    /// A recording started (from anywhere): the camera belongs to the recorder now.
    pub fn recording_started(&mut self, c: &mut Ctl) {
        if self.open {
            self.close(c);
        }
        self.sync_preview();
    }

    /// The preview area is part of the layout.
    fn preview_shown(&self) -> bool {
        !self.audio() && self.prefs.camera_on && preview_on() && self.page == Page::Main
    }

    /// Open / close / switch the preview camera to match what is on screen.
    fn sync_preview(&mut self) {
        let want = if self.open && self.preview_shown() { self.prefs.camera.clone() } else { None };
        self.preview.sync(want.as_deref());
    }

    /// A message from the preview worker.
    pub fn preview_msg(&mut self, id: u64, m: campreview::Msg, c: &mut Ctl) {
        if self.preview.on_msg(id, m) {
            self.sync_preview();
            c.redraw();
        }
    }

    /// `rec.*` settings changed (here or in the recorder window).
    pub fn reload(&mut self, c: &mut Ctl) {
        if self.open {
            self.prefs = RecPrefs::load();
            self.sync_preview();
            c.update();
            c.redraw();
        }
    }

    fn save(&self) {
        self.prefs.save();
    }

    fn refresh(&mut self) {
        if !self.loading {
            self.loading = spawn_worker("kinora-notch-rec-list", || {
                let lists = std::panic::catch_unwind(|| Lists {
                    displays: kinora_capture::list_displays(),
                    windows: list_windows(),
                    mics: kinora_capture::audio::list_mics(),
                })
                .ok();
                runtime::post(move || with(move |n, c| n.acts.record.lists_ready(lists, c)));
            });
        }
        if !self.cams_loading && util::now() - self.cams_at > CAMERAS_TTL {
            self.cams_loading = spawn_worker("kinora-notch-rec-cams", || {
                let cams = std::panic::catch_unwind(kinora_capture::camera::list_cameras).ok();
                runtime::post(move || with(move |n, c| n.acts.record.cameras_ready(cams, c)));
            });
        }
    }

    fn lists_ready(&mut self, l: Option<Lists>, c: &mut Ctl) {
        self.loading = false;
        if let Some(l) = l {
            self.displays = l.displays;
            self.windows = l.windows;
            self.mics = l.mics;
        }
        c.redraw();
    }

    fn cameras_ready(&mut self, cams: Option<Vec<String>>, c: &mut Ctl) {
        self.cams_loading = false;
        if let Some(v) = cams {
            self.cameras = v;
            self.cams_at = util::now();
        }
        c.redraw();
    }

    fn audio(&self) -> bool {
        self.prefs.mode == RecMode::Audio
    }

    /// Selected display index (saved id, else the primary display).
    fn display_index(&self) -> Option<usize> {
        self.prefs
            .display_id
            .and_then(|id| self.displays.iter().position(|d| d.id == id))
            .or_else(|| self.displays.iter().position(|d| d.primary))
            .or(if self.displays.is_empty() { None } else { Some(0) })
    }

    fn target_text(&self) -> String {
        match self.prefs.mode {
            RecMode::Display => match self.display_index() {
                Some(i) => display_label(i, &self.displays[i]),
                None if self.loading => tr("Looking for displays…"),
                None => tr("No display found"),
            },
            RecMode::Window => match self.prefs.window_id.and_then(|id| self.windows.iter().find(|w| w.id == id)) {
                Some(w) => w.title.clone(),
                None => tr("Choose a window"),
            },
            RecMode::Area => match self.prefs.area {
                Some((d, _, _, w, h)) => match self.displays.iter().position(|x| x.id == d) {
                    Some(i) => format!("{w}×{h} · {}", trf!("Display %d", i + 1)),
                    None => format!("{w}×{h}"),
                },
                None => tr("No area selected yet"),
            },
            RecMode::Audio => String::new(),
        }
    }

    fn list_len(&self) -> usize {
        match self.page {
            Page::Main => 0,
            Page::Targets if self.prefs.mode == RecMode::Window => self.windows.len(),
            Page::Targets => self.displays.len(),
            Page::Mics => self.mics.len() + 1,
            Page::Cameras => self.cameras.len(),
        }
    }

    fn rows_visible(&self) -> usize {
        let (_, h) = self.expanded_size();
        (((h - 22.0) - 34.0) / ROW).floor().max(1.0) as usize
    }

    fn start(&mut self, c: &mut Ctl) {
        let mode = self.prefs.mode;
        let gone = |id: u64| !self.loading && !self.windows.iter().any(|w| w.id == id);
        if mode == RecMode::Window && self.prefs.window_id.is_none_or(gone) {
            // Nothing to record yet: pick a window first.
            self.page = Page::Targets;
            self.scroll = 0;
            c.update();
            return;
        }
        if mode == RecMode::Audio && !self.prefs.mic_on && !self.prefs.system_audio {
            self.prefs.mic_on = true;
        }
        if mode == RecMode::Display {
            if let Some(i) = self.display_index() {
                self.prefs.display_id = Some(self.displays[i].id);
            }
        }
        self.save();
        let tool = if self.prefs.mode == RecMode::Area && self.prefs.area.is_none() { "record-area" } else { "record-start" };
        c.stick(false);
        self.close(c); // releases the preview camera…
        self.preview.when_closed(move || services::open_tool(tool)); // …before the recorder opens it
    }

    fn pick(&mut self, i: usize, c: &mut Ctl) {
        match self.page {
            Page::Main => return,
            Page::Targets if self.prefs.mode == RecMode::Window => {
                let Some(w) = self.windows.get(i) else { return };
                self.prefs.window_id = Some(w.id);
            }
            Page::Targets => {
                let Some(d) = self.displays.get(i) else { return };
                self.prefs.display_id = Some(d.id);
            }
            Page::Mics => {
                self.prefs.mic = if i == 0 { None } else { self.mics.get(i - 1).cloned() };
                self.prefs.mic_on = true;
            }
            Page::Cameras => {
                let Some(cam) = self.cameras.get(i) else { return };
                self.prefs.camera = Some(cam.clone());
                self.prefs.camera_on = true;
                self.preview.retry();
            }
        }
        self.save();
        self.page = Page::Main;
        self.sync_preview();
        c.update();
    }

    // ---- painting -----------------------------------------------------------------------------

    fn paint_main(&mut self, v: &mut View, r: Rect, a: f32) {
        let (w, x0) = (r.right - r.left, r.left);
        let at = |x: f32, y: f32, ww: f32, h: f32| rc(x0 + x, r.top + y, x0 + x + ww, r.top + y + h);
        // Mode chips + close.
        let cw = (w - 28.0 - 6.0 - 3.0 * 6.0) / 4.0;
        for (i, (m, g, t)) in MODES.iter().enumerate() {
            let cr = v.mir(at(i as f32 * (cw + 6.0), 0.0, cw, 28.0), r);
            v.chip(ID_MODE + i as i32, cr, Some(g), &tr(t), a, self.prefs.mode == *m);
        }
        v.button(ID_CLOSE, v.mir(at(w - 28.0, 0.0, 28.0, 28.0), r), "\u{E711}", 10.0, a, false);

        let dim = v.dim(a);
        let y = if self.audio() {
            v.label(&tr("Sound only: your voice and/or what the computer plays"), v.mir(at(4.0, 36.0, w - 8.0, ROW), r), dim, 12.0);
            72.0
        } else {
            // Target.
            let text = self.target_text();
            match self.prefs.mode {
                RecMode::Area => {
                    let fr = v.mir(at(0.0, 36.0, w - 124.0, ROW), r);
                    let fill = v.fill(a);
                    v.fill_round(fr, 10.0, fill);
                    let fg = v.fg(a);
                    v.icon("\u{E7A8}", v.mir(rc(fr.left + 8.0, fr.top, fr.left + 28.0, fr.bottom), fr), dim, 12.0);
                    v.label(&text, v.mir(rc(fr.left + 34.0, fr.top, fr.right - 8.0, fr.bottom), fr), fg, 12.0);
                    v.chip(ID_PICK_AREA, v.mir(at(w - 118.0, 36.0, 118.0, ROW), r), Some("\u{E7A8}"), &tr("Pick area…"), a, false);
                }
                RecMode::Window => {
                    let app = self.prefs.window_id.and_then(|id| self.windows.iter().find(|w| w.id == id)).map(|w| w.app.clone());
                    let sr = v.mir(at(0.0, 36.0, w, ROW), r);
                    select(v, ID_TARGET, sr, Icon::App(app.as_deref(), "\u{E7C4}"), &text, a);
                }
                _ => {
                    let sr = v.mir(at(0.0, 36.0, w, ROW), r);
                    select(v, ID_TARGET, sr, Icon::Glyph("\u{E7F4}"), &text, a);
                }
            }
            74.0
        };
        // Microphone.
        let p = self.prefs.clone();
        v.chip(ID_MIC, v.mir(at(0.0, y, 150.0, 28.0), r), Some("\u{E720}"), &tr("Microphone"), a, p.mic_on);
        let mic = p.mic.clone().unwrap_or_else(|| tr("System default"));
        select(v, ID_MIC_DEV, v.mir(at(156.0, y, w - 156.0, 28.0), r), Icon::None, &mic, a);
        let mut y = y + 34.0;
        if !self.audio() {
            // Camera (+ Preview while it is on).
            v.chip(ID_CAM, v.mir(at(0.0, y, 150.0, 28.0), r), Some("\u{E714}"), &tr("Camera"), a, p.camera_on);
            let cam = match &p.camera {
                Some(n) => n.clone(),
                None if self.cams_loading => tr("Looking for cameras…"),
                None if self.cameras.is_empty() => tr("No camera found"),
                None => tr("Choose a camera"),
            };
            let pw = 104.0;
            let sel_w = if p.camera_on { w - 156.0 - pw - 6.0 } else { w - 156.0 };
            select(v, ID_CAM_DEV, v.mir(at(156.0, y, sel_w, 28.0), r), Icon::None, &cam, a);
            if p.camera_on {
                v.chip(ID_PREVIEW, v.mir(at(w - pw, y, pw, 28.0), r), Some("\u{E890}"), &tr("Preview"), a, preview_on());
            }
            y += 34.0;
            if self.preview_shown() {
                self.paint_preview(v, at(0.0, y, w, PREV_H), r, a);
                y += PREV_H + 6.0;
            }
        }
        // System audio, FPS, countdown.
        v.chip(ID_SYS, v.mir(at(0.0, y, 150.0, 28.0), r), Some("\u{E767}"), &tr("System audio"), a, p.system_audio);
        let cd_x = if self.audio() {
            156.0
        } else {
            v.chip(ID_FPS30, v.mir(at(156.0, y, 62.0, 28.0), r), None, &tr("30 fps"), a, p.fps <= 30);
            v.chip(ID_FPS60, v.mir(at(222.0, y, 62.0, 28.0), r), None, &tr("60 fps"), a, p.fps > 30);
            290.0
        };
        v.chip(ID_COUNTDOWN, v.mir(at(cd_x, y, (w - cd_x).min(150.0), 28.0), r), Some("\u{E916}"), &tr("Countdown"), a, p.countdown);
        y += 38.0;
        // Start.
        let sr = at(0.0, y, w, 36.0);
        v.region(ID_START, sr, Hit::Button);
        let k = if v.pressed(ID_START) { 0.75 } else if v.hover(sr) { 0.9 } else { 1.0 };
        v.fill_round(sr, 18.0, gfx::rgba(RED, a * k));
        let label = if self.audio() { tr("Record audio") } else { tr("Start recording") };
        let tw = text_width(&label, 13.0, true) + 2.0;
        let cx = (sr.left + sr.right) / 2.0;
        let bx = cx - (14.0 + 8.0 + tw) / 2.0;
        let white = gfx::rgba(0xFFFFFF, a);
        let dot = v.mir(rc(bx, sr.top, bx + 14.0, sr.bottom), sr);
        let cy = (sr.top + sr.bottom) / 2.0;
        v.stroke_round(rc((dot.left + dot.right) / 2.0 - 7.0, cy - 7.0, (dot.left + dot.right) / 2.0 + 7.0, cy + 7.0), 7.0, white, 1.5);
        v.dot((dot.left + dot.right) / 2.0, cy, 4.0, white);
        v.label_b(&label, v.mir(rc(bx + 22.0, sr.top, bx + 22.0 + tw, sr.bottom), sr), white, 13.0);
    }

    /// The live camera preview block (`b` unmirrored, inside the content rect `r`).
    fn paint_preview(&mut self, v: &mut View, b: Rect, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        let cx = (b.left + b.right) / 2.0;
        let Some(cam) = self.prefs.camera.clone() else {
            let bg = v.fill(a * 0.5);
            v.fill_round(b, 14.0, bg);
            v.icon("\u{E714}", rc(cx - 12.0, b.top + 44.0, cx + 12.0, b.top + 68.0), dim, 16.0);
            v.label_ex(&tr("Choose a camera"), rc(b.left, b.top + 72.0, b.right, b.top + 96.0), dim, 12.0, false, Align::Center, false);
            return;
        };
        let status = self.preview.status(&cam);
        if matches!(status, Status::Failed | Status::NotFound) {
            let bg = v.fill(a * 0.5);
            v.fill_round(b, 14.0, bg);
            v.icon("\u{E7BA}", rc(cx - 12.0, b.top + 14.0, cx + 12.0, b.top + 38.0), gfx::rgba(0xFF9F0A, a), 16.0);
            let (title, hint) = if status == Status::NotFound {
                (tr("Camera not found"), tr("Plug it in or choose another camera."))
            } else {
                (tr("Couldn't start the camera"), tr("It may be in use by another app. Close that app, then try again."))
            };
            v.label_ex(&title, rc(b.left + 16.0, b.top + 42.0, b.right - 16.0, b.top + 62.0), fg, 12.0, true, Align::Center, false);
            v.label_ex(&hint, rc(b.left + 24.0, b.top + 62.0, b.right - 24.0, b.top + 96.0), dim, 11.0, false, Align::Center, true);
            let rr = rc(cx - 56.0, b.bottom - 40.0, cx + 56.0, b.bottom - 12.0);
            v.chip(ID_RETRY, rr, Some("\u{E72C}"), &tr("Try again"), a, false);
            return;
        }
        // Shape choice (trailing edge).
        let round = preview_round();
        let s1 = v.mir(rc(b.right - 28.0, b.top, b.right, b.top + 28.0), r);
        let s2 = v.mir(rc(b.right - 28.0, b.top + 34.0, b.right, b.top + 62.0), r);
        shape_button(v, ID_SHAPE_ROUND, s1, true, round, a);
        shape_button(v, ID_SHAPE_RECT, s2, false, !round, a);
        // The bubble.
        let h = b.bottom - b.top;
        let bw = if round { h } else { (h * 16.0 / 9.0).round() };
        let bub = rc(cx - bw / 2.0, b.top, cx + bw / 2.0, b.bottom);
        let rad = if round { h / 2.0 } else { 18.0 };
        let bitmap = if status == Status::Live { self.preview.bitmap(v) } else { None };
        match bitmap {
            Some(bmp) => {
                v.image(&bmp, bub, rad, a);
                v.stroke_round(bub, rad, gfx::rgba(0xFFFFFF, 0.16 * a), 1.0);
            }
            None => {
                let bg = v.fill(a * 0.6);
                v.fill_round(bub, rad, bg);
                let cy = (bub.top + bub.bottom) / 2.0;
                v.icon("\u{E714}", rc(cx - 12.0, cy - 26.0, cx + 12.0, cy - 2.0), dim, 16.0);
                v.label_ex(&tr("Starting camera…"), rc(bub.left + 8.0, cy + 2.0, bub.right - 8.0, cy + 22.0), dim, 11.0, false, Align::Center, false);
            }
        }
    }

    fn paint_list(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let title = match self.page {
            Page::Targets if self.prefs.mode == RecMode::Window => tr("Open windows"),
            Page::Targets => tr("Displays"),
            Page::Mics => tr("Microphones"),
            _ => tr("Cameras"),
        };
        v.button(ID_BACK, v.mir(rc(r.left, r.top, r.left + 28.0, r.top + 28.0), r), "\u{E72B}", 11.0, a, true);
        v.label_b(&title, v.mir(rc(r.left + 38.0, r.top, r.right - 40.0, r.top + 28.0), r), fg, 13.0);
        let busy = self.loading || (self.page == Page::Cameras && self.cams_loading);
        v.button(ID_REFRESH, v.mir(rc(r.right - 28.0, r.top, r.right, r.top + 28.0), r), if busy { "\u{E895}" } else { "\u{E72C}" }, 11.0, a, false);

        let n = self.list_len();
        let vis = self.rows_visible();
        self.scroll = self.scroll.min(n.saturating_sub(vis));
        let top = r.top + 34.0;
        v.region(ID_LIST, rc(r.left, top, r.right, r.bottom), Hit::Button);
        if n == 0 {
            let t = if busy {
                tr("Looking for devices…")
            } else {
                match self.page {
                    Page::Targets if self.prefs.mode == RecMode::Window => tr("No windows to record"),
                    Page::Targets => tr("No display found"),
                    Page::Cameras => tr("No camera found"),
                    _ => tr("No microphone found"),
                }
            };
            v.label_ex(&t, rc(r.left, top, r.right, top + 3.0 * ROW), dim, 12.0, false, Align::Center, false);
            return;
        }
        let px = (18.0 * v.c.scale() * ui()).round() as i32;
        for k in 0..vis {
            let i = self.scroll + k;
            if i >= n {
                break;
            }
            let row = rc(r.left, top + k as f32 * ROW, r.right, top + k as f32 * ROW + ROW - 2.0);
            v.region(ID_ITEM + i as i32, row, Hit::Button);
            let (text, tag, sel, icon): (String, String, bool, Icon) = match self.page {
                Page::Targets if self.prefs.mode == RecMode::Window => {
                    let w = &self.windows[i];
                    (w.title.clone(), String::new(), self.prefs.window_id == Some(w.id), Icon::App(Some(w.app.as_str()), "\u{E7C4}"))
                }
                Page::Targets => {
                    let d = &self.displays[i];
                    let tag = if d.primary { tr("Main") } else { String::new() };
                    (display_label(i, d), tag, self.display_index() == Some(i), Icon::Glyph("\u{E7F4}"))
                }
                Page::Mics if i == 0 => (tr("System default"), String::new(), self.prefs.mic.is_none(), Icon::Glyph("\u{E720}")),
                Page::Mics => {
                    let m = &self.mics[i - 1];
                    (m.clone(), String::new(), self.prefs.mic.as_deref() == Some(m.as_str()), Icon::Glyph("\u{E720}"))
                }
                _ => {
                    let cam = &self.cameras[i];
                    (cam.clone(), String::new(), self.prefs.camera.as_deref() == Some(cam.as_str()), Icon::Glyph("\u{E714}"))
                }
            };
            let hov = v.hover(row) || v.pressed(ID_ITEM + i as i32);
            if sel {
                let f = v.accent(a * 0.28);
                v.fill_round(row, 9.0, f);
            } else if hov {
                let f = v.fill(a);
                v.fill_round(row, 9.0, f);
            }
            let ir = v.mir(rc(row.left + 8.0, row.top + 5.0, row.left + 26.0, row.bottom - 5.0), row);
            draw_icon(v, icon, ir, px, dim, a);
            let tag_w = if tag.is_empty() { 0.0 } else { text_width(&tag, 11.0, false) + 12.0 };
            v.label(&text, v.mir(rc(row.left + 34.0, row.top, row.right - 30.0 - tag_w, row.bottom), row), fg, 12.0);
            if !tag.is_empty() {
                v.label(&tag, v.mir(rc(row.right - 26.0 - tag_w, row.top, row.right - 26.0, row.bottom), row), faint, 11.0);
            }
            if sel {
                let ac = v.accent(a);
                v.icon("\u{E73E}", v.mir(rc(row.right - 24.0, row.top, row.right - 6.0, row.bottom), row), ac, 11.0);
            }
        }
        if self.scroll > 0 {
            v.icon("\u{E70E}", rc((r.left + r.right) / 2.0 - 8.0, top - 10.0, (r.left + r.right) / 2.0 + 8.0, top - 1.0), faint, 8.0);
        }
        if self.scroll + vis < n {
            v.icon("\u{E70D}", rc((r.left + r.right) / 2.0 - 8.0, r.bottom - 2.0, (r.left + r.right) / 2.0 + 8.0, r.bottom + 8.0), faint, 8.0);
        }
    }
}

#[derive(Clone, Copy)]
enum Icon<'a> {
    None,
    Glyph(&'a str),
    /// App icon (AUMID or exe), glyph fallback.
    App(Option<&'a str>, &'a str),
}

fn draw_icon(v: &mut View, icon: Icon, r: Rect, px: i32, c: gfx::Color, a: f32) {
    match icon {
        Icon::None => {}
        Icon::Glyph(g) => v.icon(g, r, c, 12.0),
        Icon::App(app, g) => match app.filter(|s| !s.is_empty()).and_then(|p| v.c.icon_for_path(p, px)) {
            Some(b) => {
                let s = (r.right - r.left).min(r.bottom - r.top);
                let (cx, cy) = ((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                v.c.draw_bitmap(&b, rc(cx - s / 2.0, cy - s / 2.0, cx + s / 2.0, cy + s / 2.0), a);
            }
            None => v.icon(g, r, c, 12.0),
        },
    }
}

/// Circle / rounded-rectangle choice for the preview. `m` is already mirrored.
fn shape_button(v: &mut View, id: i32, m: Rect, round: bool, sel: bool, a: f32) {
    v.region(id, m, Hit::Button);
    let k = if v.pressed(id) { 2.2 } else if v.hover(m) { 1.6 } else { 1.0 };
    let bg = if sel { v.accent(a * 0.45) } else { v.fill(a * k) };
    v.fill_round(m, (m.bottom - m.top) / 2.0, bg);
    let c = if sel { v.fg(a) } else { v.dim(a) };
    let (cx, cy) = ((m.left + m.right) / 2.0, (m.top + m.bottom) / 2.0);
    if round {
        v.stroke_round(rc(cx - 6.5, cy - 6.5, cx + 6.5, cy + 6.5), 6.5, c, 1.5);
    } else {
        v.stroke_round(rc(cx - 8.5, cy - 5.5, cx + 8.5, cy + 5.5), 3.0, c, 1.5);
    }
}

/// Drop-down-like field: optional icon, text, chevron. `m` is already mirrored.
fn select(v: &mut View, id: i32, m: Rect, icon: Icon, text: &str, a: f32) {
    v.region(id, m, Hit::Button);
    let k = if v.pressed(id) { 2.2 } else if v.hover(m) { 1.6 } else { 1.0 };
    let bg = v.fill(a * k);
    v.fill_round(m, 10.0, bg);
    let (fg, dim) = (v.fg(a), v.dim(a));
    let mut x = m.left + 10.0;
    if !matches!(icon, Icon::None) {
        let px = (16.0 * v.c.scale() * ui()).round() as i32;
        let ir = v.mir(rc(x, m.top + 6.0, x + 18.0, m.bottom - 6.0), m);
        draw_icon(v, icon, ir, px, dim, a);
        x += 26.0;
    }
    v.label(text, v.mir(rc(x, m.top, m.right - 28.0, m.bottom), m), fg, 12.0);
    v.icon("\u{E70D}", v.mir(rc(m.right - 26.0, m.top, m.right - 8.0, m.bottom), m), dim, 9.0);
}

impl Activity for Record {
    fn active(&self) -> bool {
        self.open && settings::get_bool("notch.recording", true)
    }
    fn compact_width(&self) -> f32 {
        150.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let cy = (r.top + r.bottom) / 2.0;
        let d = v.mir(rc(r.left + 6.0, cy - 5.0, r.left + 16.0, cy + 5.0), r);
        v.dot((d.left + d.right) / 2.0, cy, 5.0, gfx::rgba(RED, a));
        let fg = v.fg(a);
        v.label(&tr("Record"), v.mir(rc(r.left + 26.0, r.top, r.right, r.bottom), r), fg, 12.0);
    }
    fn expanded_size(&self) -> (f32, f32) {
        let h = if self.audio() { 208.0 } else { 242.0 };
        (WIDTH, h + if self.preview_shown() { PREV_H + 6.0 } else { 0.0 })
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.page == Page::Main {
            self.paint_main(v, r, a);
        } else {
            self.paint_list(v, r, a);
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_CLOSE => {
                c.stick(false);
                self.close(c);
                return;
            }
            ID_MODE..=13 => {
                let m = MODES[(id - ID_MODE) as usize].0;
                if m != self.prefs.mode {
                    self.prefs.mode = m;
                    self.save();
                    if m == RecMode::Window {
                        self.refresh(); // windows come and go
                    }
                }
            }
            ID_TARGET => {
                self.page = Page::Targets;
                self.scroll = 0;
                if self.prefs.mode == RecMode::Window {
                    self.refresh();
                }
            }
            ID_PICK_AREA => {
                self.save();
                c.stick(false);
                self.close(c);
                self.preview.when_closed(|| services::open_tool("record-area"));
                return;
            }
            ID_MIC => {
                self.prefs.mic_on = !self.prefs.mic_on;
                self.save();
            }
            ID_MIC_DEV => {
                self.page = Page::Mics;
                self.scroll = 0;
            }
            ID_CAM => {
                self.prefs.camera_on = !self.prefs.camera_on;
                if self.prefs.camera_on && self.prefs.camera.is_none() {
                    match self.cameras.first() {
                        Some(cam) => self.prefs.camera = Some(cam.clone()),
                        None => {
                            self.page = Page::Cameras;
                            self.scroll = 0;
                        }
                    }
                }
                self.save();
            }
            ID_CAM_DEV => {
                self.page = Page::Cameras;
                self.scroll = 0;
                self.refresh();
            }
            ID_PREVIEW => {
                let on = !preview_on();
                settings::set_bool("notch.rec.preview", on);
                if on {
                    self.preview.retry();
                }
            }
            ID_SHAPE_ROUND | ID_SHAPE_RECT => settings::set_int("notch.rec.previewShape", if id == ID_SHAPE_ROUND { 0 } else { 1 }),
            ID_RETRY => {
                self.preview.retry();
                self.cams_at = 0.0;
                self.refresh();
            }
            ID_SYS => {
                self.prefs.system_audio = !self.prefs.system_audio;
                self.save();
            }
            ID_FPS30 | ID_FPS60 => {
                self.prefs.fps = if id == ID_FPS30 { 30 } else { 60 };
                self.save();
            }
            ID_COUNTDOWN => {
                self.prefs.countdown = !self.prefs.countdown;
                self.save();
            }
            ID_START => {
                self.start(c);
                return;
            }
            ID_BACK => self.page = Page::Main,
            ID_REFRESH => {
                self.cams_at = 0.0;
                self.refresh();
            }
            i if i >= ID_ITEM => {
                self.pick((i - ID_ITEM) as usize, c);
                return;
            }
            _ => return,
        }
        self.sync_preview();
        c.update();
        c.redraw();
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, d: f32) -> bool {
        if self.page == Page::Main || (id != ID_LIST && id < ID_ITEM) {
            return false;
        }
        let max = self.list_len().saturating_sub(self.rows_visible()) as i32;
        if max <= 0 {
            return true; // don't cycle activities while over the list
        }
        self.scroll = (self.scroll as i32 - d as i32).clamp(0, max) as usize;
        c.redraw();
        true
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        if self.open && (!shown || !expanded) {
            self.close(c);
        }
        self.sync_preview();
    }
}
