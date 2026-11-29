//! Audio studio: edit and polish audio-only recordings (or any imported audio / video file).

use crate::theme::*;
use crate::titlebar::{self, TitleDrag};
use crate::*;
use gpui::prelude::*;
use gpui::*;
use kinora_media::audio_preview::AudioPreview;
use kinora_media::audio_studio;
use kinora_project::{
    clip_out_starts, keep_range, output_duration, remove_range, split_at, AudioFormat, AudioProject, AudioRecordingMeta,
    Character, EqPreset, Loudness, Marker, ProjectDir, Reverb, VoiceFx, VoicePreset, EQ_FREQS,
};
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PEAKS_PER_SEC: u32 = 100;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ATab {
    Voice,
    Effects,
    Mix,
    Export,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ASl {
    MicVol,
    SysVol,
    Noise,
    Compress,
    Gain,
    Balance,
    Width,
    Pitch,
    ReverbMix,
    Echo,
    FadeIn,
    FadeOut,
    Band(usize),
}

const BAND_KEYS: [&str; 10] = ["b0", "b1", "b2", "b3", "b4", "b5", "b6", "b7", "b8", "b9"];

impl ASl {
    fn key(self) -> &'static str {
        match self {
            ASl::MicVol => "a-mv",
            ASl::SysVol => "a-sv",
            ASl::Noise => "a-nr",
            ASl::Compress => "a-cmp",
            ASl::Gain => "a-gain",
            ASl::Balance => "a-bal",
            ASl::Width => "a-wid",
            ASl::Pitch => "a-pit",
            ASl::ReverbMix => "a-rev",
            ASl::Echo => "a-echo",
            ASl::FadeIn => "a-fi",
            ASl::FadeOut => "a-fo",
            ASl::Band(i) => BAND_KEYS[i.min(9)],
        }
    }
    fn range(self) -> (f32, f32) {
        match self {
            ASl::MicVol | ASl::SysVol => (0.0, 2.0),
            ASl::Noise | ASl::Compress | ASl::ReverbMix | ASl::Echo => (0.0, 1.0),
            ASl::Gain | ASl::Pitch | ASl::Band(_) => (-12.0, 12.0),
            ASl::Balance => (-1.0, 1.0),
            ASl::Width => (0.0, 3.0),
            ASl::FadeIn | ASl::FadeOut => (0.0, 10.0),
        }
    }
    fn get(self, p: &AudioProject) -> f32 {
        let f = &p.fx;
        match self {
            ASl::MicVol => p.mic_volume,
            ASl::SysVol => p.system_volume,
            ASl::Noise => f.noise,
            ASl::Compress => f.compress,
            ASl::Gain => f.gain_db,
            ASl::Balance => f.balance,
            ASl::Width => f.width,
            ASl::Pitch => f.pitch,
            ASl::ReverbMix => f.reverb_mix,
            ASl::Echo => f.echo,
            ASl::FadeIn => f.fade_in,
            ASl::FadeOut => f.fade_out,
            ASl::Band(i) => f.eq_bands()[i.min(9)],
        }
    }
    fn set(self, p: &mut AudioProject, v: f32) {
        let f = &mut p.fx;
        match self {
            ASl::MicVol => p.mic_volume = (v * 20.0).round() / 20.0,
            ASl::SysVol => p.system_volume = (v * 20.0).round() / 20.0,
            ASl::Noise => f.noise = (v * 20.0).round() / 20.0,
            ASl::Compress => f.compress = (v * 20.0).round() / 20.0,
            ASl::Gain => f.gain_db = v.round(),
            ASl::Balance => f.balance = (v * 10.0).round() / 10.0,
            ASl::Width => f.width = (v * 10.0).round() / 10.0,
            ASl::Pitch => f.pitch = v.round(),
            ASl::ReverbMix => f.reverb_mix = (v * 20.0).round() / 20.0,
            ASl::Echo => f.echo = (v * 20.0).round() / 20.0,
            ASl::FadeIn => f.fade_in = (v * 2.0).round() / 2.0,
            ASl::FadeOut => f.fade_out = (v * 2.0).round() / 2.0,
            ASl::Band(i) => {
                if f.eq != EqPreset::Custom {
                    f.bands = f.eq_bands();
                    f.eq = EqPreset::Custom;
                }
                f.bands[i.min(9)] = v.round();
            }
        }
    }
    fn fmt(self, v: f32) -> String {
        match self {
            ASl::Gain | ASl::Band(_) => format!("{}{v:.0} dB", if v > 0.0 { "+" } else { "" }),
            ASl::Pitch => format!("{}{v:.0} st", if v > 0.0 { "+" } else { "" }),
            ASl::Balance => {
                if v.abs() < 0.05 {
                    "Center".into()
                } else if v < 0.0 {
                    format!("L {:.0}%", -v * 100.0)
                } else {
                    format!("R {:.0}%", v * 100.0)
                }
            }
            ASl::Width => format!("{v:.1}×"),
            ASl::FadeIn | ASl::FadeOut => {
                if v < 0.05 {
                    "Off".into()
                } else {
                    format!("{v:.1} s")
                }
            }
            _ => format!("{:.0}%", v * 100.0),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ADrag {
    Slider(ASl),
    Select { anchor: f64 },
    Scrub,
}

struct AExport {
    running: bool,
    path: PathBuf,
    result: Arc<Mutex<Option<Result<PathBuf, String>>>>,
}

pub struct AudioEditor {
    dir: ProjectDir,
    meta: AudioRecordingMeta,
    project: AudioProject,
    history: Vec<AudioProject>,
    future: Vec<AudioProject>,
    preview: Option<AudioPreview>,
    peaks: Arc<Vec<f32>>,
    render_gen: u64,
    rendering: bool,
    render_due: Option<Instant>,
    tab: ATab,
    sel_clip: Option<usize>,
    selection: Option<(f64, f64)>,
    drag: Option<ADrag>,
    bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    focus: FocusHandle,
    dirty_save: bool,
    export: Option<AExport>,
    copied: bool,
    busy: Option<&'static str>,
    defaults_saved: bool,
}

/// Open an audio project in the studio (one studio window at a time, see `crate::studio`).
/// Deferred so it never runs inside the update of the studio window it may close.
pub fn open_audio_editor(dir: ProjectDir, cx: &mut App) {
    cx.defer(move |cx| open_audio_editor_now(dir, cx));
}

fn open_audio_editor_now(dir: ProjectDir, cx: &mut App) {
    if crate::studio::is_current(&dir.path, cx) {
        let _ = crate::studio::prepare(&dir.path, cx);
        return;
    }
    let meta = match dir.read_audio_meta() {
        Ok(m) => m,
        Err(e) => {
            log::error!("cannot open audio {}: {e:#}", dir.path.display());
            return;
        }
    };
    let project = match dir.audio_project_or_default() {
        Ok(p) => p,
        Err(e) => {
            log::error!("audio project: {e:#}");
            return;
        }
    };
    let prev = match crate::studio::prepare(&dir.path, cx) {
        crate::studio::Prepare::Stop => return,
        crate::studio::Prepare::Open(b) => b,
    };
    let path = dir.path.clone();
    let bounds = crate::studio::bounds(prev, size(px(1240.), px(800.)), cx);
    let title = project.name.clone();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(bounds),
            titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: true, traffic_light_position: NATIVE_WINDOW_BUTTONS.then(|| point(px(16.), px(16.))) }),
            window_min_size: Some(size(px(980.), px(620.))),
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                crate::launcher::OPEN_EDITORS.fetch_add(1, Ordering::SeqCst);
                cx.on_release(|_: &mut AudioEditor, cx| {
                    crate::launcher::OPEN_EDITORS.fetch_sub(1, Ordering::SeqCst);
                    cx.defer(crate::launcher::show_launcher);
                })
                .detach();
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_millis(16)).await;
                    if this.update(cx, |e: &mut AudioEditor, cx| e.tick(cx)).is_err() {
                        break;
                    }
                })
                .detach();
                let mut me = AudioEditor {
                    dir,
                    meta,
                    project,
                    history: vec![],
                    future: vec![],
                    preview: AudioPreview::new(vec![]),
                    peaks: Arc::new(vec![]),
                    render_gen: 0,
                    rendering: false,
                    render_due: None,
                    tab: ATab::Voice,
                    sel_clip: None,
                    selection: None,
                    drag: None,
                    bounds: Rc::new(RefCell::new(HashMap::new())),
                    focus,
                    dirty_save: false,
                    export: None,
                    copied: false,
                    busy: None,
                    defaults_saved: false,
                };
                me.render_now(cx);
                me
            })
        },
    );
    match opened {
        Ok(h) => crate::studio::register(h.into(), crate::studio::Kind::Audio, &path, cx),
        Err(e) => log::error!("open audio editor window: {e:#}"),
    }
    cx.defer(crate::launcher::hide_launcher);
}

fn measure(store: &Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>, key: &'static str) -> impl IntoElement {
    let s = store.clone();
    canvas(
        move |b, _, _| {
            s.borrow_mut().insert(key, b);
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

impl AudioEditor {
    /// Save and close for `crate::studio`; returns the window bounds, or `None` while an export
    /// runs (the window then stays open).
    pub(crate) fn leave(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> Option<WindowBounds> {
        if self.export.as_ref().is_some_and(|e| e.running) {
            return None;
        }
        if self.dirty_save {
            self.dirty_save = false;
            if let Err(e) = self.dir.write_audio_project(&self.project) {
                log::error!("save audio project: {e}");
            }
        }
        let b = window.window_bounds();
        window.remove_window();
        Some(b)
    }

    fn duration(&self) -> f64 {
        output_duration(&self.project.clips).max(0.01)
    }

    fn position(&self) -> f64 {
        self.preview.as_ref().map(|p| *p.shared.pos.lock()).unwrap_or(0.0)
    }

    fn playing(&self) -> bool {
        self.preview.as_ref().map(|p| p.shared.playing.load(Ordering::Relaxed)).unwrap_or(false)
    }

    fn seek(&mut self, t: f64) {
        if let Some(p) = &self.preview {
            *p.shared.pos.lock() = t.clamp(0.0, self.duration());
        }
    }

    fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = &self.preview {
            let now = !p.shared.playing.load(Ordering::Relaxed);
            if now {
                let d = output_duration(&self.project.clips);
                let mut pos = p.shared.pos.lock();
                if let Some((a, b)) = self.selection {
                    if *pos < a || *pos >= b - 0.02 {
                        *pos = a;
                    }
                } else if *pos >= d - 0.05 {
                    *pos = 0.0;
                }
            }
            p.shared.playing.store(now, Ordering::Relaxed);
        }
        cx.notify();
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        let mut notify = false;
        if self.playing() {
            notify = true;
            let pos = self.position();
            let end = self.selection.map(|s| s.1).unwrap_or(self.duration());
            if pos >= end {
                if let Some(p) = &self.preview {
                    p.shared.playing.store(false, Ordering::Relaxed);
                    *p.shared.pos.lock() = end;
                }
            }
        }
        if let Some(due) = self.render_due {
            if Instant::now() >= due && self.drag.is_none() {
                self.render_due = None;
                self.render_now(cx);
            }
        }
        if let Some(ex) = &mut self.export {
            if ex.running {
                notify = true;
                if ex.result.lock().is_some() {
                    ex.running = false;
                }
            }
        }
        if self.dirty_save && self.drag.is_none() {
            self.dirty_save = false;
            if let Err(e) = self.dir.write_audio_project(&self.project) {
                log::error!("save audio project: {e}");
            }
        }
        if notify {
            cx.notify();
        }
    }

    /// Render the processed result in the background, then swap it in.
    fn render_now(&mut self, cx: &mut Context<Self>) {
        self.render_gen += 1;
        let gen = self.render_gen;
        self.rendering = true;
        let (dir, meta, project) = (self.dir.clone(), self.meta.clone(), self.project.clone());
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let s = audio_studio::render_output(&dir, &meta, &project, true)?;
                    let pk = audio_studio::peaks(&s, PEAKS_PER_SEC);
                    Some((Arc::new(s), Arc::new(pk)))
                })
                .await;
            let _ = this.update(cx, |e: &mut AudioEditor, cx| {
                if e.render_gen != gen {
                    return;
                }
                e.rendering = false;
                if let Some((s, pk)) = res {
                    if let Some(p) = &e.preview {
                        *p.shared.samples.lock() = Some(s);
                    }
                    e.peaks = pk;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut AudioProject)) {
        self.history.push(self.project.clone());
        if self.history.len() > 200 {
            self.history.remove(0);
        }
        self.future.clear();
        f(&mut self.project);
        self.changed(cx);
    }

    fn apply(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut AudioProject)) {
        f(&mut self.project);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if let Some(i) = self.sel_clip {
            if i >= self.project.clips.len() {
                self.sel_clip = None;
            }
        }
        let d = self.duration();
        if let Some((a, b)) = self.selection {
            if a >= d {
                self.selection = None;
            } else {
                self.selection = Some((a, b.min(d)));
            }
        }
        if self.position() > d {
            self.seek(d);
        }
        self.render_due = Some(Instant::now() + Duration::from_millis(220));
        self.dirty_save = true;
        self.defaults_saved = false;
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.history.pop() {
            self.future.push(std::mem::replace(&mut self.project, p));
            self.changed(cx);
        }
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        if let Some(p) = self.future.pop() {
            self.history.push(std::mem::replace(&mut self.project, p));
            self.changed(cx);
        }
    }

    fn x_time(&self, key: &'static str, x: Pixels) -> Option<f64> {
        let b = *self.bounds.borrow().get(key)?;
        let f = (f32::from(x - b.origin.x) / f32::from(b.size.width)).clamp(0.0, 1.0);
        Some(f as f64 * self.duration())
    }

    fn slider_value(&self, sl: ASl, x: Pixels) -> Option<f32> {
        let b = *self.bounds.borrow().get(sl.key())?;
        let f = (f32::from(x - b.origin.x) / f32::from(b.size.width)).clamp(0.0, 1.0);
        let (lo, hi) = sl.range();
        Some(lo + (hi - lo) * f)
    }

    fn split(&mut self, cx: &mut Context<Self>) {
        let t = self.position();
        self.edit(cx, |p| {
            split_at(&mut p.clips, t);
        });
    }

    fn delete(&mut self, cx: &mut Context<Self>) {
        if let Some((a, b)) = self.selection {
            self.edit(cx, |p| remove_range(&mut p.clips, a, b));
            self.selection = None;
            self.seek(a);
        } else if let Some(i) = self.sel_clip {
            if self.project.clips.len() > 1 {
                self.edit(cx, |p| {
                    p.clips.remove(i);
                });
                self.sel_clip = None;
            }
        }
    }

    fn keep_selection(&mut self, cx: &mut Context<Self>) {
        if let Some((a, b)) = self.selection {
            self.edit(cx, |p| keep_range(&mut p.clips, a, b));
            self.selection = None;
            self.seek(0.0);
        }
    }

    fn add_marker(&mut self, cx: &mut Context<Self>) {
        let t = self.position();
        let n = self.project.markers.len() + 1;
        self.edit(cx, |p| {
            let id = p.next_marker_id();
            p.markers.push(Marker { id, t, label: format!("Marker {n}") });
            p.markers.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap());
        });
    }

    /// `ends_only`: trim silence at the start / end only.
    fn silence(&mut self, ends_only: bool, cx: &mut Context<Self>) {
        let Some(track) = self.meta.mic.clone().or(self.meta.system_audio.clone()) else { return };
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(if ends_only { "Trimming…" } else { "Finding silences…" });
        cx.notify();
        let dir = self.dir.clone();
        let dur = self.meta.duration;
        let clips = self.project.clips.clone();
        cx.spawn(async move |this, cx| {
            let new = cx
                .background_executor()
                .spawn(async move {
                    let mono = audio_studio::decode_main_mono(&dir, &track, 16000, dur)?;
                    let speech = audio_studio::speech_clips(&mono, 16000, &clips, 0.5);
                    if !ends_only {
                        return Some(speech);
                    }
                    let (first, last) = (speech.first()?.start, speech.last()?.end);
                    let v: Vec<_> = clips
                        .iter()
                        .filter_map(|c| {
                            let (a, b) = (c.start.max(first), c.end.min(last));
                            (b - a > 0.05).then_some(kinora_project::Clip { start: a, end: b, speed: c.speed })
                        })
                        .collect();
                    (!v.is_empty()).then_some(v)
                })
                .await;
            let _ = this.update(cx, |e: &mut AudioEditor, cx| {
                e.busy = None;
                if let Some(c) = new {
                    e.edit(cx, |p| p.clips = c);
                    e.sel_clip = None;
                    e.selection = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        let out = audio_studio::default_audio_export_path(&self.project.name, self.project.export.format);
        let result = Arc::new(Mutex::new(None));
        let r2 = result.clone();
        let (dir, meta, project) = (self.dir.clone(), self.meta.clone(), self.project.clone());
        let _ = self.dir.write_audio_project(&project);
        let o2 = out.clone();
        std::thread::Builder::new()
            .name("kinora-audio-export".into())
            .spawn(move || {
                let r = audio_studio::export_audio(&dir, &meta, &project, &o2).map_err(|e| format!("{e:#}"));
                *r2.lock() = Some(r);
            })
            .ok();
        self.copied = false;
        self.export = Some(AExport { running: true, path: out, result });
        cx.notify();
    }

    // ------------------------------------------------------------------ mouse

    fn on_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(d) = self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            cx.notify();
            return;
        }
        match d {
            ADrag::Slider(sl) => {
                if let Some(v) = self.slider_value(sl, e.position.x) {
                    self.apply(cx, |p| sl.set(p, v));
                }
            }
            ADrag::Select { anchor } => {
                if let Some(t) = self.x_time("wave", e.position.x) {
                    if (t - anchor).abs() > self.duration() * 0.004 {
                        self.selection = Some((anchor.min(t), anchor.max(t)));
                        self.sel_clip = None;
                    }
                    cx.notify();
                }
            }
            ADrag::Scrub => {
                if let Some(t) = self.x_time("wave", e.position.x) {
                    self.seek(t);
                    cx.notify();
                }
            }
        }
    }

    fn begin_slider(&mut self, sl: ASl, x: Pixels, cx: &mut Context<Self>) {
        self.history.push(self.project.clone());
        self.future.clear();
        self.drag = Some(ADrag::Slider(sl));
        if let Some(v) = self.slider_value(sl, x) {
            self.apply(cx, |p| sl.set(p, v));
        }
    }

    // ------------------------------------------------------------------ views

    fn slider(&self, sl: ASl, title: impl Into<SharedString>, cx: &mut Context<Self>) -> impl IntoElement {
        let v = sl.get(&self.project);
        let (lo, hi) = sl.range();
        let title: SharedString = title.into();
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(12.5))
                    .child(div().text_color(rgb(FG)).child(title))
                    .child(div().text_color(rgb(MUTED)).child(sl.fmt(v))),
            )
            .child(
                div()
                    .id(sl.key())
                    .relative()
                    .cursor_pointer()
                    .child(slider_visual((v - lo) / (hi - lo)))
                    .child(measure(&self.bounds, sl.key()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            e.begin_slider(sl, ev.position.x, cx);
                        }),
                    ),
            )
    }

    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let src = match &self.meta.imported_from {
            Some(f) => format!("Imported from {f}"),
            None => {
                let mut v = vec![];
                if self.meta.mic.is_some() {
                    v.push("Microphone");
                }
                if self.meta.system_audio.is_some() {
                    v.push("System audio");
                }
                v.join(" + ")
            }
        };
        div()
            .h(px(46.))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .pr(px(6.))
            .border_b_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                // Everything left of the toolbar drags the window (double click: maximize/restore).
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .pl(px(TITLEBAR_PAD_LEFT))
                    .title_drag()
                    .child(img(crate::theme::logo()).size(px(20.)))
                    .child(div().px(px(7.)).py(px(2.)).rounded(px(6.)).bg(rgb(0x123b2f)).text_size(px(10.5)).text_color(rgb(OK)).child("AUDIO"))
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(crate::rtl_text::v(self.project.name.clone())))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(format!("{} · {src}", fmt_clock(self.duration())))),
            )
            .child(icon_button("a-undo", "undo", 15.).when(self.history.is_empty(), |d| d.opacity(0.4)).on_click(cx.listener(|e, _, _, cx| e.undo(cx))))
            .child(icon_button("a-redo", "redo", 15.).when(self.future.is_empty(), |d| d.opacity(0.4)).on_click(cx.listener(|e, _, _, cx| e.redo(cx))))
            .child(div().w(px(1.)).h(px(20.)).bg(rgb(LINE)))
            .child(primary_button("a-export-btn", "Export").child(icon("export", 13., BG)).on_click(cx.listener(|e, _, _, cx| {
                e.tab = ATab::Export;
                cx.notify();
            })))
            .when(!NATIVE_WINDOW_BUTTONS, |d| {
                d
                    .child(icon_button("a-wmin", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, w, _| w.minimize_window())))
                    .child(icon_button("a-wmax", "area", 13.).window_control_area(WindowControlArea::Max).on_click(cx.listener(|_, _, w, _| titlebar::toggle_maximize(w))))
                    .child(icon_button("a-wclose", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|_, _, w, _| w.remove_window())))
            })
    }

    fn waveform(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let peaks = self.peaks.clone();
        let dur = self.duration();
        let pos = self.position();
        let sel = self.selection;
        let starts = clip_out_starts(&self.project.clips);
        let markers: Vec<f64> = self.project.markers.iter().map(|m| m.t).collect();
        let sel_clip = self.sel_clip.and_then(|i| Some((starts.get(i).copied()?, self.project.clips.get(i)?.out_len())));
        let wave = canvas(
            |_, _, _| {},
            move |b: Bounds<Pixels>, _, window: &mut Window, _| {
                let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
                let ox = f32::from(b.origin.x);
                let oy = f32::from(b.origin.y);
                let tx = |t: f64| ox + (t / dur) as f32 * w;
                // selection / selected clip background
                if let Some((a, c)) = sel {
                    window.paint_quad(fill(Bounds::new(point(px(tx(a)), b.origin.y), size(px(tx(c) - tx(a)), b.size.height)), rgba(0x8b6cff2e)));
                } else if let Some((s, l)) = sel_clip {
                    window.paint_quad(fill(Bounds::new(point(px(tx(s)), b.origin.y), size(px(tx(s + l) - tx(s)), b.size.height)), rgba(0x3d7bff1f)));
                }
                // center line
                window.paint_quad(fill(Bounds::new(point(b.origin.x, px(oy + h / 2.0)), size(b.size.width, px(1.))), rgb(LINE)));
                if !peaks.is_empty() {
                    let bar = 2.0f32;
                    let gap = 1.0f32;
                    let n = (w / (bar + gap)).floor().max(1.0) as usize;
                    for i in 0..n {
                        let t0 = i as f64 / n as f64 * dur;
                        let t1 = (i + 1) as f64 / n as f64 * dur;
                        let a = (t0 * PEAKS_PER_SEC as f64) as usize;
                        let z = ((t1 * PEAKS_PER_SEC as f64).ceil() as usize).max(a + 1).min(peaks.len());
                        if a >= peaks.len() {
                            break;
                        }
                        let pk = peaks[a..z].iter().fold(0.0f32, |m, v| m.max(*v)).min(1.0);
                        let bh = (pk.powf(0.7) * h * 0.92).max(1.5);
                        let x = ox + i as f32 * (bar + gap);
                        let tm = (t0 + t1) / 2.0;
                        let in_sel = sel.map(|(s, e)| tm >= s && tm <= e).unwrap_or(false);
                        let color = if in_sel {
                            rgb(0xb7a5ff)
                        } else if tm <= pos {
                            rgb(0x6fd3b0)
                        } else {
                            rgb(0x4b4a5a)
                        };
                        window.paint_quad(fill(Bounds::new(point(px(x), px(oy + (h - bh) / 2.0)), size(px(bar), px(bh))), color));
                    }
                }
                // clip boundaries
                for s in starts.iter().skip(1) {
                    window.paint_quad(fill(Bounds::new(point(px(tx(*s)), b.origin.y), size(px(1.), b.size.height)), rgba(0xffffff40)));
                }
                // markers
                for m in &markers {
                    window.paint_quad(fill(Bounds::new(point(px(tx(*m)), b.origin.y), size(px(2.), b.size.height)), rgba(0xfacc15cc)));
                }
                // playhead
                window.paint_quad(fill(Bounds::new(point(px(tx(pos) - 1.0), b.origin.y), size(px(2.), b.size.height)), rgb(REC)));
            },
        )
        .size_full();
        div()
            .id("wave")
            .relative()
            .flex_1()
            .min_h(px(120.))
            .rounded(px(12.))
            .bg(rgb(BG))
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .child(wave)
            .child(measure(&self.bounds, "wave"))
            .when(self.peaks.is_empty(), |d| {
                d.child(div().absolute().inset_0().flex().items_center().justify_center().text_size(px(13.)).text_color(rgb(MUTED)).child("Preparing audio…"))
            })
            .when(self.rendering && !self.peaks.is_empty(), |d| {
                d.child(div().absolute().top(px(8.)).right(px(10.)).px(px(8.)).py(px(3.)).rounded(px(6.)).bg(rgba(0x000000aa)).text_size(px(11.)).text_color(rgb(MUTED)).child("Applying changes…"))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                    if let Some(t) = e.x_time("wave", ev.position.x) {
                        if ev.modifiers.shift {
                            let a = e.selection.map(|s| s.0).unwrap_or(e.position());
                            e.selection = Some((a.min(t), a.max(t)));
                        } else {
                            e.selection = None;
                            e.seek(t);
                            e.drag = Some(ADrag::Select { anchor: t });
                        }
                    }
                    cx.notify();
                }),
            )
    }

    fn clip_lane(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dur = self.duration();
        let starts = clip_out_starts(&self.project.clips);
        let steps = [0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0];
        let step = steps.iter().copied().find(|s| dur / s <= 14.0).unwrap_or(1200.0);
        let n_ticks = (dur / step).floor() as usize;
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .id("a-ruler")
                    .relative()
                    .h(px(18.))
                    .cursor_pointer()
                    .children((0..=n_ticks).map(|i| {
                        let t = i as f64 * step;
                        div()
                            .absolute()
                            .left(relative((t / dur) as f32))
                            .top_0()
                            .h_full()
                            .flex()
                            .items_end()
                            .child(div().w(px(1.)).h(px(5.)).bg(rgb(FAINT)))
                            .child(div().pl(px(3.)).text_size(px(10.)).text_color(rgb(MUTED)).child(fmt_clock(t)))
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                            e.drag = Some(ADrag::Scrub);
                            if let Some(t) = e.x_time("wave", ev.position.x) {
                                e.seek(t);
                            }
                            cx.notify();
                        }),
                    ),
            )
            .child(
                div().id("a-clips").relative().h(px(30.)).rounded(px(8.)).bg(rgb(BG)).children(self.project.clips.iter().enumerate().map(|(i, c)| {
                    let l = (starts[i] / dur) as f32;
                    let w = (c.out_len() / dur) as f32;
                    let sel = self.sel_clip == Some(i);
                    div()
                        .id(SharedString::from(format!("a-clip-{i}")))
                        .absolute()
                        .top(px(2.))
                        .bottom(px(2.))
                        .left(relative(l))
                        .w(relative(w))
                        .px(px(1.))
                        .child(
                            div()
                                .size_full()
                                .rounded(px(6.))
                                .bg(rgb(if c.speed == 1.0 { 0x1f8a6a } else { 0x2f9e8f }))
                                .when(sel, |d| d.border_2().border_color(rgb(0xffffff)))
                                .flex()
                                .items_center()
                                .px(px(8.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(rgb(0xffffff))
                                .child(if c.speed == 1.0 { fmt_clock(c.out_len()) } else { format!("{}× · {}", c.speed, fmt_clock(c.out_len())) }),
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                                e.sel_clip = Some(i);
                                e.selection = None;
                                if let Some(t) = e.x_time("wave", ev.position.x) {
                                    e.seek(t);
                                }
                                cx.notify();
                            }),
                        )
                })),
            )
    }

    fn transport(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let playing = self.playing();
        let level = self.preview.as_ref().map(|p| *p.shared.level.lock()).unwrap_or(0.0);
        let has_sel = self.selection.is_some();
        let sel_text = self.selection.map(|(a, b)| format!("Selected {} → {} ({})", fmt_time(a), fmt_time(b), fmt_time(b - a)));
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .id("a-play")
                    .size(px(38.))
                    .rounded_full()
                    .bg(rgb(FG))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .child(icon(if playing { "pause" } else { "play" }, 15., BG))
                    .on_click(cx.listener(|e, _, _, cx| e.toggle_play(cx))),
            )
            .child(div().text_size(px(13.)).text_color(rgb(FG)).child(fmt_time(self.position())))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(format!("/ {}", fmt_time(self.duration()))))
            .child(
                div().w(px(90.)).h(px(6.)).rounded_full().bg(rgb(LINE)).child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(rgb(if level > 0.98 { REC } else { OK }))
                        .w(relative(level.sqrt().min(1.0))),
                ),
            )
            .when_some(sel_text, |d, t| d.child(div().text_size(px(11.5)).text_color(rgb(0xb7a5ff)).child(t)))
            .child(div().flex_1())
            .child(button("a-split", "Split").child(icon("scissors", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.split(cx))))
            .when(has_sel, |d| {
                d.child(button("a-cut", "Delete selection").child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete(cx))))
                    .child(button("a-keep", "Keep only this").on_click(cx.listener(|e, _, _, cx| e.keep_selection(cx))))
            })
            .when(!has_sel && self.sel_clip.is_some(), |d| {
                d.child(button("a-del", "Delete clip").child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete(cx))))
            })
            .child(button("a-mark", "Marker").child(icon("flag", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.add_marker(cx))))
    }

    fn tools_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.busy;
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .flex_wrap()
            .child(
                button("a-rmsil", busy.unwrap_or("Remove silences"))
                    .child(icon("sparkle", 13., FG))
                    .when(busy.is_some(), |d| d.opacity(0.6))
                    .on_click(cx.listener(|e, _, _, cx| e.silence(false, cx))),
            )
            .child(button("a-trimends", "Trim silent start & end").on_click(cx.listener(|e, _, _, cx| e.silence(true, cx))))
            .when_some(self.sel_clip, |d, i| {
                let cur = self.project.clips.get(i).map(|c| c.speed).unwrap_or(1.0);
                d.child(div().flex().items_center().gap(px(4.)).child(icon("speed", 14., MUTED)).children([0.5, 0.75, 1.0, 1.25, 1.5, 2.0].into_iter().map(move |s| {
                    chip(SharedString::from(format!("a-spd-{s}")), format!("{s}×"), (cur - s).abs() < 1e-6).on_click(cx.listener(move |e, _, _, cx| {
                        e.edit(cx, |p| {
                            if let Some(c) = p.clips.get_mut(i) {
                                c.speed = s;
                            }
                        })
                    }))
                })))
            })
            .child(div().flex_1())
            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child("Drag on the waveform to select · Shift+click extends · S split · Del delete · M marker"))
    }

    fn inspector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.tab;
        let tab_btn = |t: ATab, name: &'static str, ic: &'static str, cx: &mut Context<Self>| {
            let sel = t == tab;
            div()
                .id(name)
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.))
                .py(px(8.))
                .cursor_pointer()
                .border_b_2()
                .border_color(rgb(if sel { OK } else { PANEL }))
                .text_size(px(10.5))
                .text_color(rgb(if sel { FG } else { MUTED }))
                .hover(|s| s.text_color(rgb(FG)))
                .child(icon(ic, 15., if sel { FG } else { MUTED }))
                .child(name)
                .on_click(cx.listener(move |e, _, _, cx| {
                    e.tab = t;
                    cx.notify();
                }))
        };
        let body: AnyElement = match tab {
            ATab::Voice => self.voice_tab(cx).into_any_element(),
            ATab::Effects => self.effects_tab(cx).into_any_element(),
            ATab::Mix => self.mix_tab(cx).into_any_element(),
            ATab::Export => self.export_tab(cx).into_any_element(),
        };
        div()
            .w(px(340.))
            .flex_none()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                div()
                    .flex()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(tab_btn(ATab::Voice, "Voice", "mic", cx))
                    .child(tab_btn(ATab::Effects, "Effects", "sparkle", cx))
                    .child(tab_btn(ATab::Mix, "Mix", "sliders", cx))
                    .child(tab_btn(ATab::Export, "Export", "export", cx)),
            )
            .child(div().id("a-insp").flex_1().overflow_y_scroll().p(px(16.)).flex().flex_col().gap(px(16.)).child(body))
    }

    fn voice_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.project.fx;
        let same = |a: &VoiceFx, b: &VoiceFx| {
            let n = |x: &VoiceFx| VoiceFx { fade_in: 0.0, fade_out: 0.0, gain_db: 0.0, balance: 0.0, width: 1.0, ..*x };
            n(a) == n(b)
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(label("ONE-CLICK SOUND"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(VoicePreset::ALL.into_iter().map(|vp| {
                chip(SharedString::from(format!("a-vp-{}", vp.label())), vp.label(), same(&vp.fx(), &v)).on_click(cx.listener(move |e, _, _, cx| {
                    e.edit(cx, |p| {
                        let k = p.fx;
                        p.fx = VoiceFx { fade_in: k.fade_in, fade_out: k.fade_out, gain_db: k.gain_db, balance: k.balance, width: k.width, ..vp.fx() };
                    })
                }))
            })))
            .child(label("CLEAN UP"))
            .child(toggle_row("a-enh", "Enhance voice", v.enhance).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.fx.enhance = !p.fx.enhance))))
            .child(self.slider(ASl::Noise, "Remove background noise", cx))
            .child(self.slider(ASl::Compress, "Even out volume (compressor)", cx))
            .child(toggle_row("a-rum", "Cut low rumble", v.rumble).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.fx.rumble = !p.fx.rumble))))
            .child(toggle_row("a-dess", "Soften harsh \"s\" sounds", v.deess).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.fx.deess = !p.fx.deess))))
            .child(label("EQUALIZER"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(EqPreset::ALL.into_iter().map(|q| {
                chip(SharedString::from(format!("a-eq-{}", q.label())), q.label(), v.eq == q).on_click(cx.listener(move |e, _, _, cx| {
                    e.edit(cx, |p| {
                        if q == EqPreset::Custom {
                            p.fx.bands = p.fx.eq_bands();
                        }
                        p.fx.eq = q;
                    })
                }))
            })))
            .child(self.eq_curve())
            .when(v.eq == EqPreset::Custom, |d| {
                d.children((0..10).map(|i| {
                    let f = EQ_FREQS[i];
                    let name = if f >= 1000 { format!("{} kHz", f / 1000) } else { format!("{f} Hz") };
                    self.slider(ASl::Band(i), name, cx)
                }))
            })
            .child(label("LOUDNESS"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(Loudness::ALL.into_iter().map(|l| {
                chip(SharedString::from(format!("a-ld-{}", l.label())), l.label(), v.loudness == l).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.fx.loudness = l)))
            })))
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("-14 LUFS suits YouTube and Spotify, -16 LUFS suits podcasts."))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button("a-def", "Use for new recordings").on_click(cx.listener(|e, _, _, cx| {
                        e.defaults_saved = kinora_project::save_default_voice(&e.project.fx).is_ok();
                        cx.notify();
                    })))
                    .when(self.defaults_saved, |d| d.child(icon("check", 14., OK))),
            )
    }

    /// Small bar chart of the current EQ curve.
    fn eq_curve(&self) -> impl IntoElement {
        let bands = self.project.fx.eq_bands();
        div().h(px(44.)).flex().items_center().gap(px(3.)).px(px(4.)).rounded(px(8.)).bg(rgb(BG)).children(bands.into_iter().map(|g| {
            let hgt = (g.abs() / 12.0).min(1.0) * 18.0 + 1.0;
            div().flex_1().h_full().flex().flex_col().justify_center().child(
                div()
                    .h(px(hgt))
                    .rounded(px(2.))
                    .bg(rgb(if g >= 0.0 { OK } else { 0xd9467a }))
                    .when(g >= 0.0, |d| d.mb(px(hgt)))
                    .when(g < 0.0, |d| d.mt(px(hgt))),
            )
        }))
    }

    fn effects_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let v = self.project.fx;
        let voices: [(&'static str, f32); 6] = [("Monster", -12.0), ("Deep", -6.0), ("Lower", -3.0), ("Normal", 0.0), ("Higher", 4.0), ("Chipmunk", 10.0)];
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(label("PITCH"))
            .child(self.slider(ASl::Pitch, "Pitch", cx))
            .child(div().flex().flex_wrap().gap(px(6.)).children(voices.into_iter().map(|(n, st)| {
                chip(SharedString::from(format!("a-pv-{n}")), n, (v.pitch - st).abs() < 0.5).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.fx.pitch = st)))
            })))
            .child(label("ROOM"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(Reverb::ALL.into_iter().map(|r| {
                chip(SharedString::from(format!("a-rv-{}", r.label())), r.label(), v.reverb == r).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.fx.reverb = r)))
            })))
            .when(v.reverb != Reverb::None, |d| d.child(self.slider(ASl::ReverbMix, "Reverb amount", cx)))
            .child(self.slider(ASl::Echo, "Echo", cx))
            .child(label("CHARACTER"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(Character::ALL.into_iter().map(|c| {
                chip(SharedString::from(format!("a-ch-{}", c.label())), c.label(), v.character == c).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.fx.character = c)))
            })))
            .child(label("STEREO"))
            .child(self.slider(ASl::Width, "Stereo width", cx))
            .child(self.slider(ASl::Balance, "Balance", cx))
    }

    fn mix_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.project;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .when(self.meta.mic.is_some(), |d| {
                d.child(label(if self.meta.imported_from.is_some() { "AUDIO" } else { "MICROPHONE" }))
                    .child(toggle_row("a-mic-on", "Include", !p.mute_mic).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.mute_mic = !p.mute_mic))))
                    .child(self.slider(ASl::MicVol, "Volume", cx))
            })
            .when(self.meta.system_audio.is_some(), |d| {
                d.child(label("SYSTEM AUDIO"))
                    .child(toggle_row("a-sys-on", "Include", !p.mute_system).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.mute_system = !p.mute_system))))
                    .child(self.slider(ASl::SysVol, "Volume", cx))
            })
            .child(label("MASTER"))
            .child(self.slider(ASl::Gain, "Gain", cx))
            .child(self.slider(ASl::FadeIn, "Fade in", cx))
            .child(self.slider(ASl::FadeOut, "Fade out", cx))
            .child(label("MARKERS"))
            .when(p.markers.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("Press M or the Marker button to mark a moment (chapters, mistakes to fix later).")))
            .children(p.markers.iter().map(|m| {
                let (id, t) = (m.id, m.t);
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id(SharedString::from(format!("a-mk-{id}")))
                            .flex_1()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(6.))
                            .rounded(px(8.))
                            .bg(rgb(RAISE))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISE2)))
                            .child(icon("flag", 12., 0xfacc15))
                            .child(div().text_size(px(12.)).text_color(rgb(FG)).child(m.label.clone()))
                            .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(fmt_time(t)))
                            .on_click(cx.listener(move |e, _, _, cx| {
                                e.seek(t);
                                cx.notify();
                            })),
                    )
                    .child(icon_button(SharedString::from(format!("a-mkx-{id}")), "x", 12.).on_click(cx.listener(move |e, _, _, cx| {
                        e.edit(cx, |p| p.markers.retain(|m| m.id != id))
                    })))
            }))
    }

    fn export_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let es = self.project.export.clone();
        let row = |title: &'static str| div().flex().flex_col().gap(px(6.)).child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(title));
        let status: Option<AnyElement> = self.export.as_ref().map(|ex| {
            let res = ex.result.lock().clone();
            match res {
                None => div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.5))
                    .text_color(rgb(FG))
                    .child(icon("export", 14., OK))
                    .child(crate::rtl_text::v(format!("Exporting {}…", ex.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default())))
                    .into_any_element(),
                Some(Ok(path)) => {
                    let (p1, p2, p3) = (path.clone(), path.clone(), path.clone());
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(10.))
                        .p(px(12.))
                        .rounded(px(10.))
                        .bg(rgb(RAISE))
                        .child(div().flex().items_center().gap(px(8.)).child(icon("check", 15., OK)).child(div().text_size(px(13.)).text_color(rgb(FG)).child("Export finished")))
                        .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(path.display().to_string()))
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(primary_button("a-ex-open", "Play").on_click(move |_, _, cx| cx.open_with_system(&p1)))
                                .child(button("a-ex-show", "Show in folder").on_click(move |_, _, _cx| { let _ = kinora_shell_core::util::reveal(&p2); }))
                                .child(
                                    button("a-ex-copy", if self.copied { "Copied" } else { "Copy" })
                                        .child(icon(if self.copied { "check" } else { "copy" }, 13., FG))
                                        .on_click(cx.listener(move |e, _, _, cx| {
                                            e.copied = kinora_capture::copy_file_to_clipboard(&p3).is_ok();
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element()
                }
                Some(Err(err)) => div().text_size(px(12.)).text_color(rgb(0xffb4a8)).child(format!("Export failed: {err}")).into_any_element(),
            }
        });
        let running = self.export.as_ref().map(|e| e.running).unwrap_or(false);
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(row("Format").child(div().flex().flex_wrap().gap(px(6.)).children(AudioFormat::ALL.into_iter().map(|f| {
                chip(SharedString::from(format!("a-fmt-{}", f.label())), f.label(), es.format == f).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.export.format = f)))
            }))))
            .when(!es.format.lossless(), |d| {
                d.child(row("Quality").child(div().flex().flex_wrap().gap(px(6.)).children([96u32, 128, 192, 256, 320].into_iter().map(|b| {
                    chip(SharedString::from(format!("a-br-{b}")), format!("{b} kbps"), es.bitrate == b).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.export.bitrate = b)))
                }))))
            })
            .child(row("Sample rate").child(div().flex().flex_wrap().gap(px(6.)).children([44100u32, 48000].into_iter().map(|r| {
                chip(SharedString::from(format!("a-sr-{r}")), format!("{:.1} kHz", r as f32 / 1000.0), es.sample_rate == r).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.export.sample_rate = r)))
            }))))
            .child(toggle_row("a-mono", "Mono (smaller, fine for voice)", es.mono).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.export.mono = !p.export.mono))))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(MUTED))
                    .pt(px(4.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(crate::rtl_text::v(format!("{} · {} · title \"{}\"", es.format.label(), fmt_clock(self.duration()), self.project.name))),
            )
            .child(
                primary_button("a-ex-go", if running { "Exporting…" } else { "Export audio" })
                    .child(icon("export", 13., BG))
                    .when(running, |d| d.opacity(0.6))
                    .on_click(cx.listener(|e, _, _, cx| {
                        if !e.export.as_ref().map(|x| x.running).unwrap_or(false) {
                            e.start_export(cx)
                        }
                    })),
            )
            .children(status)
    }
}

impl Render for AudioEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("audio-editor")
            .key_context("AudioEditor")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .on_action(cx.listener(|e, _: &TogglePlay, _, cx| e.toggle_play(cx)))
            .on_action(cx.listener(|e, _: &Split, _, cx| e.split(cx)))
            .on_action(cx.listener(|e, _: &DeleteSelected, _, cx| e.delete(cx)))
            .on_action(cx.listener(|e, _: &AddMarker, _, cx| e.add_marker(cx)))
            .on_action(cx.listener(|e, _: &Undo, _, cx| e.undo(cx)))
            .on_action(cx.listener(|e, _: &Redo, _, cx| e.redo(cx)))
            .on_action(cx.listener(|e, _: &StepBack, _, cx| {
                let t = (e.position() - 1.0).max(0.0);
                e.seek(t);
                cx.notify();
            }))
            .on_action(cx.listener(|e, _: &StepForward, _, cx| {
                let t = e.position() + 1.0;
                e.seek(t);
                cx.notify();
            }))
            .on_action(cx.listener(|e, _: &CloseOverlay, _, cx| {
                e.selection = None;
                e.sel_clip = None;
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|e, ev: &MouseMoveEvent, _, cx| e.on_move(ev, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|e, _: &MouseUpEvent, _, cx| {
                    if let Some(d) = e.drag.take() {
                        if matches!(d, ADrag::Slider(_)) {
                            e.dirty_save = true;
                            e.render_due = Some(Instant::now());
                        }
                        cx.notify();
                    }
                }),
            )
            .child(self.top_bar(cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .p(px(16.))
                            .gap(px(12.))
                            .child(self.waveform(cx))
                            .child(self.clip_lane(cx))
                            .child(self.transport(cx))
                            .child(self.tools_row(cx)),
                    )
                    .child(self.inspector(cx)),
            )
    }
}
