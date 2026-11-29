//! Editor window: live preview, inspector, timeline (clips + zooms), export.

use crate::theme::*;
use crate::titlebar::{self, TitleDrag};
use crate::*;
use gpui::prelude::*;
use gpui::*;
use kinora_media::{LoadedProject, Player};
use kinora_project::{
    clip_out_starts, out_to_src, output_duration, split_at, src_to_out_clamped, Aspect, BackgroundKind, EffectKind, EffectSegment,
    EqPreset, ExportFormat, HAlign, LayoutKind, LayoutSegment, Loudness, ProjectConfig, ProjectDir, RateMode, RectF, Smoothing,
    StylePreset, TextItem, TextStyle, VAlign, VoicePreset, ZoomMode, ZoomSegment, GRADIENT_PRESETS, SOLID_PRESETS, TEXT_COLORS,
};
use crate::rtl_text::{t, tf};
use crate::settings_ui::{TextEvent, TextField};
use crate::text_area::TextArea;
use kinora_project::encode::fmt_size;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Style,
    Cursor,
    Camera,
    Audio,
    Zoom,
    Effects,
    Text,
}

#[derive(Clone, Copy, PartialEq)]
enum Sel {
    None,
    Zoom(u64),
    Clip(usize),
    Layout(u64),
    Effect(u64),
    Text(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sl {
    Padding,
    Radius,
    Shadow,
    CursorSize,
    CursorBlur,
    ClickVol,
    CamSize,
    CamRound,
    CamShrink,
    MicVol,
    SysVol,
    Noise,
    Compress,
    Gain,
    ZoomAmount,
    ZoomBlur,
    KeySize,
    ClickSize,
    MouseSize,
    MouseOpacity,
    ScrollSize,
    FxStrength,
    TextSize,
    BoxOpacity,
}

impl Sl {
    fn key(self) -> &'static str {
        match self {
            Sl::Padding => "sl-pad",
            Sl::Radius => "sl-rad",
            Sl::Shadow => "sl-sh",
            Sl::CursorSize => "sl-cs",
            Sl::CursorBlur => "sl-cb",
            Sl::ClickVol => "sl-cv",
            Sl::CamSize => "sl-cz",
            Sl::CamRound => "sl-cr",
            Sl::CamShrink => "sl-ck",
            Sl::MicVol => "sl-mv",
            Sl::SysVol => "sl-sv",
            Sl::Noise => "sl-nr",
            Sl::Compress => "sl-cmp",
            Sl::Gain => "sl-gain",
            Sl::ZoomAmount => "sl-za",
            Sl::ZoomBlur => "sl-zb",
            Sl::KeySize => "sl-ks",
            Sl::ClickSize => "sl-clk",
            Sl::MouseSize => "sl-msz",
            Sl::MouseOpacity => "sl-mop",
            Sl::ScrollSize => "sl-scz",
            Sl::FxStrength => "sl-fx",
            Sl::TextSize => "sl-ts",
            Sl::BoxOpacity => "sl-bo",
        }
    }
    fn range(self) -> (f32, f32) {
        match self {
            Sl::Padding => (0.0, 0.2),
            Sl::Radius => (0.0, 0.06),
            Sl::Shadow | Sl::CursorBlur | Sl::ZoomBlur | Sl::CamRound | Sl::ClickVol | Sl::Noise | Sl::Compress | Sl::FxStrength => (0.0, 1.0),
            Sl::CursorSize => (0.5, 4.0),
            Sl::CamSize => (0.1, 0.5),
            Sl::CamShrink => (0.3, 1.0),
            Sl::MicVol | Sl::SysVol => (0.0, 2.0),
            Sl::Gain => (-12.0, 12.0),
            Sl::ZoomAmount => (1.1, 4.0),
            Sl::KeySize => (0.5, 2.0),
            Sl::ClickSize | Sl::MouseSize => (0.5, 2.5),
            Sl::MouseOpacity => (0.2, 1.0),
            Sl::ScrollSize => (0.5, 2.0),
            Sl::TextSize => (16.0, 160.0),
            Sl::BoxOpacity => (0.0, 1.0),
        }
    }
    fn get(self, p: &ProjectConfig, sel: Sel) -> f32 {
        match self {
            Sl::Padding => p.background.padding,
            Sl::Radius => p.background.radius,
            Sl::Shadow => p.background.shadow,
            Sl::CursorSize => p.cursor.size,
            Sl::CursorBlur => p.cursor.motion_blur,
            Sl::ClickVol => p.cursor.click_volume,
            Sl::CamSize => p.camera.size,
            Sl::CamRound => p.camera.roundness,
            Sl::CamShrink => p.camera.zoom_scale,
            Sl::MicVol => p.audio.mic_volume,
            Sl::SysVol => p.audio.system_volume,
            Sl::Noise => p.audio.voice.noise,
            Sl::Compress => p.audio.voice.compress,
            Sl::Gain => p.audio.voice.gain_db,
            Sl::ZoomAmount => match sel {
                Sel::Zoom(id) => p.zooms.iter().find(|z| z.id == id).map(|z| z.amount as f32).unwrap_or(p.zoom.default_amount as f32),
                _ => p.zoom.default_amount as f32,
            },
            Sl::ZoomBlur => p.zoom.motion_blur,
            Sl::KeySize => p.keystrokes.size,
            Sl::ClickSize => p.clicks.size,
            Sl::MouseSize => p.clicks.mouse_size,
            Sl::MouseOpacity => p.clicks.mouse_opacity,
            Sl::ScrollSize => p.scroll.size,
            Sl::FxStrength => match sel {
                Sel::Effect(id) => p.effects.iter().find(|e| e.id == id).map(|e| e.strength).unwrap_or(0.5),
                _ => 0.5,
            },
            Sl::TextSize => sel_text(p, sel).map(|t| t.style.size).unwrap_or(56.0),
            Sl::BoxOpacity => sel_text(p, sel).map(|t| t.style.box_opacity).unwrap_or(0.6),
        }
    }
    fn set(self, p: &mut ProjectConfig, sel: Sel, v: f32) {
        match self {
            Sl::Padding => p.background.padding = v,
            Sl::Radius => p.background.radius = v,
            Sl::Shadow => p.background.shadow = v,
            Sl::CursorSize => p.cursor.size = v,
            Sl::CursorBlur => p.cursor.motion_blur = v,
            Sl::ClickVol => p.cursor.click_volume = v,
            Sl::CamSize => p.camera.size = v,
            Sl::CamRound => p.camera.roundness = v,
            Sl::CamShrink => p.camera.zoom_scale = v,
            Sl::MicVol => p.audio.mic_volume = v,
            Sl::SysVol => p.audio.system_volume = v,
            Sl::Noise => {
                p.audio.voice.noise = (v * 20.0).round() / 20.0;
                p.audio.noise_reduction = false;
            }
            Sl::Compress => p.audio.voice.compress = (v * 20.0).round() / 20.0,
            Sl::Gain => p.audio.voice.gain_db = v.round(),
            Sl::ZoomAmount => {
                let v = (v * 10.0).round() / 10.0;
                let id = match sel {
                    Sel::Zoom(id) => Some(id),
                    _ => None,
                };
                match id.and_then(|id| p.zooms.iter_mut().find(|z| z.id == id)) {
                    Some(z) => z.amount = v as f64,
                    None => p.zoom.default_amount = v as f64,
                }
            }
            Sl::ZoomBlur => p.zoom.motion_blur = v,
            Sl::KeySize => p.keystrokes.size = v,
            Sl::ClickSize => p.clicks.size = (v * 20.0).round() / 20.0,
            Sl::MouseSize => p.clicks.mouse_size = (v * 20.0).round() / 20.0,
            Sl::MouseOpacity => p.clicks.mouse_opacity = (v * 20.0).round() / 20.0,
            Sl::ScrollSize => p.scroll.size = (v * 20.0).round() / 20.0,
            Sl::FxStrength => {
                if let Sel::Effect(id) = sel {
                    if let Some(e) = p.effects.iter_mut().find(|e| e.id == id) {
                        e.strength = v;
                    }
                }
            }
            Sl::TextSize | Sl::BoxOpacity => {
                if let Sel::Text(id) = sel {
                    if let Some(t) = p.texts.iter_mut().find(|t| t.id == id) {
                        if self == Sl::TextSize {
                            t.style.size = v.round();
                        } else {
                            t.style.box_opacity = (v * 20.0).round() / 20.0;
                        }
                    }
                }
            }
        }
    }
    fn fmt(self, v: f32) -> String {
        match self {
            Sl::CursorSize | Sl::ZoomAmount | Sl::KeySize | Sl::ClickSize | Sl::MouseSize | Sl::ScrollSize => format!("{v:.1}×"),
            Sl::Padding | Sl::Radius => format!("{:.0}", v * 1000.0),
            Sl::Gain => format!("{}{v:.0} dB", if v > 0.0 { "+" } else { "" }),
            Sl::TextSize => format!("{v:.0}"),
            _ => format!("{:.0}%", v * 100.0),
        }
    }
}

fn sel_text(p: &ProjectConfig, sel: Sel) -> Option<&TextItem> {
    match sel {
        Sel::Text(id) => p.texts.iter().find(|t| t.id == id),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq)]
enum ZoomPart {
    Move,
    Start,
    End,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Scrub,
    Slider(Sl),
    Zoom { id: u64, part: ZoomPart, grab: f64, start: f64, end: f64 },
    Layout { id: u64, part: ZoomPart, grab: f64, start: f64, end: f64 },
    Effect { id: u64, part: ZoomPart, grab: f64, start: f64, end: f64 },
    Text { id: u64, part: ZoomPart, grab: f64, start: f64, end: f64 },
    /// Moving a text on the preview: anchor = pointer + (dx, dy) output pixels.
    TextPos { id: u64, dx: f32, dy: f32 },
    Focus,
    /// Drawing an effect region on the mini map, anchored at (x, y).
    Rect { id: u64, x: f64, y: f64 },
}

struct ExportState {
    running: bool,
    progress: Arc<Mutex<(u64, u64, &'static str)>>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<PathBuf, String>>>>,
}

pub struct Editor {
    lp: Arc<LoadedProject>,
    project: ProjectConfig,
    history: Vec<ProjectConfig>,
    future: Vec<ProjectConfig>,
    player: Player,
    frame: Option<Arc<RenderImage>>,
    frame_seq: u64,
    tab: Tab,
    sel: Sel,
    drag: Option<Drag>,
    bounds: Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>,
    export_open: bool,
    export: Option<ExportState>,
    focus: FocusHandle,
    thumb: Option<PathBuf>,
    dirty_save: bool,
    style_saved: bool,
    presets: Vec<(String, StylePreset)>,
    copied: bool,
    silence_busy: bool,
    /// Multi-line editor of the selected text item.
    text_area: Entity<TextArea>,
    /// Text item whose typing already recorded an undo step.
    text_typing: Option<u64>,
    rate_mbps: Entity<TextField>,
    rate_mb: Entity<TextField>,
    captions: Option<CaptionRun>,
    caption_lang: kinora_captions::Lang,
    caption_msg: Option<(String, bool)>,
    _subs: Vec<Subscription>,
}

/// A running "Auto captions" job.
struct CaptionRun {
    job: kinora_captions::Job,
    /// Source time of the audio file's first sample.
    offset: f64,
    shown: f32,
}

impl Drop for CaptionRun {
    /// Closing the editor (or a finished job being replaced) stops the transcription.
    fn drop(&mut self) {
        self.job.cancel.store(true, Ordering::Relaxed);
    }
}

/// Open a recording in the studio (one studio window at a time, see `crate::studio`). Deferred so
/// it never runs inside the update of the studio window it may close.
pub fn open_editor(dir: ProjectDir, cx: &mut App) {
    cx.defer(move |cx| open_editor_now(dir, cx));
}

/// "Add captions" asked for this project (the "Kinora can help" card after a recording); the
/// editor of that project starts auto captions on its next tick.
static CAPTIONS_REQUEST: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Open (or focus) a recording's editor and start auto captions in it (`captions:<dir>` route).
pub fn open_with_captions(dir: PathBuf, cx: &mut App) {
    *CAPTIONS_REQUEST.lock() = Some(dir.clone());
    open_editor(ProjectDir::new(dir), cx);
}

fn open_editor_now(dir: ProjectDir, cx: &mut App) {
    if crate::studio::is_current(&dir.path, cx) {
        let _ = crate::studio::prepare(&dir.path, cx);
        return;
    }
    let lp = match LoadedProject::load(&dir) {
        Ok(lp) => Arc::new(lp),
        Err(e) => {
            log::error!("cannot open {}: {e:#}", dir.path.display());
            return;
        }
    };
    let mut project = match lp.load_or_create_project() {
        Ok(p) => p,
        Err(e) => {
            log::error!("project: {e:#}");
            return;
        }
    };
    // old projects: the on/off noise filter becomes the noise slider
    if project.audio.noise_reduction && project.audio.voice.noise < 0.01 {
        project.audio.noise_reduction = false;
        project.audio.voice.noise = 0.3;
    }
    let prev = match crate::studio::prepare(&dir.path, cx) {
        crate::studio::Prepare::Stop => return,
        crate::studio::Prepare::Open(b) => b,
    };
    let path = dir.path.clone();
    let bounds = crate::studio::bounds(prev, size(px(1320.), px(860.)), cx);
    let title = project.name.clone();
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(bounds),
            titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: true, traffic_light_position: NATIVE_WINDOW_BUTTONS.then(|| point(px(16.), px(16.))) }),
            window_min_size: Some(size(px(980.), px(640.))),
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        |window, cx| {
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                crate::launcher::OPEN_EDITORS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                cx.on_release(|_: &mut Editor, cx| {
                    crate::launcher::OPEN_EDITORS.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    cx.defer(crate::launcher::show_launcher);
                })
                .detach();
                let player = Player::new(lp.clone(), project.clone(), 720);
                cx.spawn(async move |this, cx| loop {
                    cx.background_executor().timer(Duration::from_millis(15)).await;
                    if this.update(cx, |e: &mut Editor, cx| e.tick(cx)).is_err() {
                        break;
                    }
                })
                .detach();
                let thumb = Some(lp.dir.file("thumb.jpg")).filter(|p| p.exists());
                let text_area = cx.new(|cx| TextArea::new("Type the text", cx));
                let (mb0, size0) = match project.export.rate {
                    RateMode::Bitrate { mbps } => (format!("{mbps}"), "50".to_string()),
                    RateMode::TargetSize { mb } => ("8".to_string(), format!("{mb}")),
                    _ => ("8".to_string(), "50".to_string()),
                };
                let rate_mbps = cx.new(|cx| TextField::new(mb0, "Mbps", window, cx));
                let rate_mb = cx.new(|cx| TextField::new(size0, "MB", window, cx));
                let subs = vec![
                    cx.subscribe(&text_area, |e: &mut Editor, area, ev: &TextEvent, cx| {
                        if *ev == TextEvent::Changed {
                            let text = area.read(cx).text().to_string();
                            e.on_text_typed(text, cx);
                        }
                    }),
                    cx.subscribe(&rate_mbps, |e: &mut Editor, f, ev: &TextEvent, cx| {
                        if *ev == TextEvent::Changed {
                            if let Some(v) = parse_pos(f.read(cx).text()) {
                                e.set_rate(RateMode::Bitrate { mbps: v.min(500.0) }, false, cx);
                            }
                        }
                    }),
                    cx.subscribe(&rate_mb, |e: &mut Editor, f, ev: &TextEvent, cx| {
                        if *ev == TextEvent::Changed {
                            if let Some(v) = parse_pos(f.read(cx).text()) {
                                e.set_rate(RateMode::TargetSize { mb: v.min(100_000.0) }, false, cx);
                            }
                        }
                    }),
                ];
                Editor {
                    lp,
                    project,
                    history: vec![],
                    future: vec![],
                    player,
                    frame: None,
                    frame_seq: 0,
                    tab: Tab::Style,
                    sel: Sel::None,
                    drag: None,
                    bounds: Rc::new(RefCell::new(HashMap::new())),
                    export_open: false,
                    export: None,
                    focus,
                    thumb,
                    dirty_save: false,
                    style_saved: false,
                    presets: StylePreset::list_named(),
                    copied: false,
                    silence_busy: false,
                    text_area,
                    text_typing: None,
                    rate_mbps,
                    rate_mb,
                    captions: None,
                    caption_lang: kinora_captions::language(),
                    caption_msg: None,
                    _subs: subs,
                }
            })
        },
    );
    match opened {
        Ok(h) => crate::studio::register(h.into(), crate::studio::Kind::Video, &path, cx),
        Err(e) => log::error!("open editor window: {e:#}"),
    }
    cx.defer(crate::launcher::hide_launcher);
}

fn parse_pos(s: &str) -> Option<f32> {
    s.trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite() && *v > 0.0)
}

fn measure(store: &Rc<RefCell<HashMap<&'static str, Bounds<Pixels>>>>, key: &'static str) -> impl IntoElement {
    let s = store.clone();
    canvas(move |b, _, _| {
        s.borrow_mut().insert(key, b);
    }, |_, _, _, _| {})
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

impl Editor {
    /// Save and close for `crate::studio`; returns the window bounds, or `None` while an export
    /// runs (the window then stays open).
    pub(crate) fn leave(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> Option<WindowBounds> {
        if self.export.as_ref().is_some_and(|e| e.running) {
            return None;
        }
        if self.dirty_save {
            self.dirty_save = false;
            if let Err(e) = self.lp.dir.write_project(&self.project) {
                log::error!("save: {e}");
            }
        }
        let b = window.window_bounds();
        window.remove_window();
        Some(b)
    }

    fn duration(&self) -> f64 {
        output_duration(&self.project.clips).max(0.01)
    }

    fn selected_zoom(&self) -> Option<&ZoomSegment> {
        match self.sel {
            Sel::Zoom(id) => self.project.zooms.iter().find(|z| z.id == id),
            _ => None,
        }
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if let Some(f) = self.player.latest() {
            if f.seq != self.frame_seq {
                self.frame_seq = f.seq;
                if let Some(buf) = image::RgbaImage::from_raw(f.width, f.height, f.bgra.clone()) {
                    let img = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
                    if let Some(old) = self.frame.replace(img) {
                        cx.drop_image(old, None);
                    }
                }
                cx.notify();
            }
        }
        if let Some(ex) = &mut self.export {
            if ex.running {
                if ex.result.lock().is_some() {
                    ex.running = false;
                }
                cx.notify();
            }
        }
        let asked = {
            let mut req = CAPTIONS_REQUEST.lock();
            let mine = req.as_ref().is_some_and(|p| *p == self.lp.dir.path);
            if mine {
                *req = None;
            }
            mine
        };
        if asked {
            self.start_captions(cx);
        }
        self.poll_captions(cx);
        if self.dirty_save && self.drag.is_none() {
            self.dirty_save = false;
            if let Err(e) = self.lp.dir.write_project(&self.project) {
                log::error!("save: {e}");
            }
        }
    }

    /// Record an undo step, then change the project.
    fn edit(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ProjectConfig)) {
        self.text_typing = None;
        self.history.push(self.project.clone());
        if self.history.len() > 200 {
            self.history.remove(0);
        }
        self.future.clear();
        f(&mut self.project);
        self.changed(cx);
    }

    /// Change without an undo step (used during drags; the step was recorded at drag start).
    fn apply(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut ProjectConfig)) {
        f(&mut self.project);
        self.changed(cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.project.zooms.retain(|z| z.end - z.start > 0.05);
        self.project.layouts.retain(|z| z.end - z.start > 0.05);
        self.project.effects.retain(|z| z.end - z.start > 0.05);
        self.project.texts.retain(|z| z.end - z.start > 0.05);
        if let Sel::Text(id) = self.sel {
            if !self.project.texts.iter().any(|z| z.id == id) {
                self.sel = Sel::None;
            }
        }
        self.sync_text_area(cx);
        if let Sel::Effect(id) = self.sel {
            if !self.project.effects.iter().any(|z| z.id == id) {
                self.sel = Sel::None;
            }
        }
        if let Sel::Layout(id) = self.sel {
            if !self.project.layouts.iter().any(|z| z.id == id) {
                self.sel = Sel::None;
            }
        }
        if let Sel::Zoom(id) = self.sel {
            if !self.project.zooms.iter().any(|z| z.id == id) {
                self.sel = Sel::None;
            }
        }
        if let Sel::Clip(i) = self.sel {
            if i >= self.project.clips.len() {
                self.sel = Sel::None;
            }
        }
        self.player.set_project(&self.project);
        let d = self.duration();
        if self.player.position() > d {
            self.player.seek(d);
        }
        self.dirty_save = true;
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.text_typing = None;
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

    fn lane_time(&self, x: Pixels) -> Option<f64> {
        let b = *self.bounds.borrow().get("lanes")?;
        let f = (f32::from(x - b.origin.x) / f32::from(b.size.width)).clamp(0.0, 1.0);
        Some(f as f64 * self.duration())
    }

    fn slider_value(&self, sl: Sl, x: Pixels) -> Option<f32> {
        let b = *self.bounds.borrow().get(sl.key())?;
        let f = (f32::from(x - b.origin.x) / f32::from(b.size.width)).clamp(0.0, 1.0);
        let (lo, hi) = sl.range();
        Some(lo + (hi - lo) * f)
    }

    fn add_zoom_at(&mut self, t_out: f64, cx: &mut Context<Self>) {
        let (_, s) = out_to_src(&self.project.clips, t_out);
        let e = out_to_src(&self.project.clips, (t_out + 2.5).min(self.duration())).1.max(s + 0.5);
        let id = self.project.next_zoom_id();
        let amount = self.project.zoom.default_amount;
        self.edit(cx, |p| {
            // don't overlap neighbours
            let mut start = s;
            let mut end = e.min(p.zooms.iter().filter(|z| z.start > s).map(|z| z.start).fold(f64::MAX, f64::min) - 0.05);
            if let Some(prev) = p.zooms.iter().filter(|z| z.start <= s && z.end > s).map(|z| z.end).reduce(f64::max) {
                start = prev + 0.05;
                end = end.max(start + 0.5);
            }
            p.zooms.push(ZoomSegment { id, start, end, amount, mode: ZoomMode::Auto, instant: false });
        });
        self.sel = Sel::Zoom(id);
        self.tab = Tab::Zoom;
    }

    fn add_layout_at(&mut self, t_out: f64, cx: &mut Context<Self>) {
        let (_, s) = out_to_src(&self.project.clips, t_out);
        let e = out_to_src(&self.project.clips, (t_out + 3.0).min(self.duration())).1.max(s + 0.5);
        let id = self.project.next_layout_id();
        self.edit(cx, |p| {
            let mut start = s;
            let mut end = e.min(p.layouts.iter().filter(|z| z.start > s).map(|z| z.start).fold(f64::MAX, f64::min) - 0.05);
            if let Some(prev) = p.layouts.iter().filter(|z| z.start <= s && z.end > s).map(|z| z.end).reduce(f64::max) {
                start = prev + 0.05;
                end = end.max(start + 0.5);
            }
            p.layouts.push(LayoutSegment { id, start, end, kind: LayoutKind::CameraOnly });
        });
        self.sel = Sel::Layout(id);
        self.tab = Tab::Camera;
    }

    fn add_effect_at(&mut self, t_out: f64, kind: EffectKind, cx: &mut Context<Self>) {
        let (_, s) = out_to_src(&self.project.clips, t_out);
        let e = out_to_src(&self.project.clips, (t_out + 3.0).min(self.duration())).1.max(s + 0.5);
        let id = self.project.next_effect_id();
        let rect = match kind {
            EffectKind::Highlight => RectF { x: 0.3, y: 0.3, w: 0.4, h: 0.4 },
            _ => RectF { x: 0.35, y: 0.42, w: 0.3, h: 0.16 },
        };
        self.edit(cx, |p| {
            let mut start = s;
            let mut end = e.min(p.effects.iter().filter(|z| z.start > s).map(|z| z.start).fold(f64::MAX, f64::min) - 0.05);
            if let Some(prev) = p.effects.iter().filter(|z| z.start <= s && z.end > s).map(|z| z.end).reduce(f64::max) {
                start = prev + 0.05;
                end = end.max(start + 0.5);
            }
            p.effects.push(EffectSegment { id, start, end, kind, rect, strength: 0.5 });
        });
        self.sel = Sel::Effect(id);
        self.tab = Tab::Effects;
    }

    // ------------------------------------------------------------------ text overlays

    fn add_text_at(&mut self, t_out: f64, cx: &mut Context<Self>) {
        let (_, s) = out_to_src(&self.project.clips, t_out);
        let e = out_to_src(&self.project.clips, (t_out + 3.0).min(self.duration())).1.max(s + 0.5);
        let id = self.project.next_text_id();
        let text = kinora_shell_core::tr("Your text");
        self.edit(cx, |p| {
            let mine = |z: &&TextItem| !z.caption;
            let mut start = s;
            let mut end = e.min(p.texts.iter().filter(mine).filter(|z| z.start > s).map(|z| z.start).fold(f64::MAX, f64::min) - 0.05);
            if let Some(prev) = p.texts.iter().filter(mine).filter(|z| z.start <= s && z.end > s).map(|z| z.end).reduce(f64::max) {
                start = prev + 0.05;
                end = end.max(start + 0.5);
            }
            p.texts.push(TextItem { id, start, end, text, style: TextStyle::title(), caption: false });
        });
        self.select_text(id, cx);
    }

    fn select_text(&mut self, id: u64, cx: &mut Context<Self>) {
        self.sel = Sel::Text(id);
        self.tab = Tab::Text;
        self.text_typing = None;
        self.sync_text_area(cx);
        cx.notify();
    }

    /// Put the selected item's text into the text box (when it differs: typing keeps the caret).
    fn sync_text_area(&mut self, cx: &mut Context<Self>) {
        if let Some(want) = sel_text(&self.project, self.sel).map(|t| t.text.clone()) {
            self.text_area.update(cx, |a, cx| {
                if a.text() != want {
                    a.set_text(want, cx);
                }
            });
        }
    }

    fn on_text_typed(&mut self, text: String, cx: &mut Context<Self>) {
        let Sel::Text(id) = self.sel else { return };
        if sel_text(&self.project, self.sel).is_some_and(|t| t.text == text) {
            return;
        }
        if self.text_typing != Some(id) {
            self.history.push(self.project.clone());
            self.future.clear();
            self.text_typing = Some(id);
        }
        self.apply(cx, |p| {
            if let Some(x) = p.texts.iter_mut().find(|x| x.id == id) {
                x.text = text;
            }
        });
    }

    fn edit_text_style(&mut self, id: u64, cx: &mut Context<Self>, f: impl FnOnce(&mut TextStyle)) {
        self.edit(cx, |p| {
            if let Some(x) = p.texts.iter_mut().find(|x| x.id == id) {
                f(&mut x.style);
            }
        });
    }

    fn set_rate(&mut self, m: RateMode, undo: bool, cx: &mut Context<Self>) {
        if self.project.export.rate == m {
            return;
        }
        if undo {
            self.edit(cx, |p| p.export.rate = m);
        } else {
            self.apply(cx, |p| p.export.rate = m);
        }
        m.save_last();
    }

    /// Output frame size of the preview and the rectangle the picture occupies inside the
    /// measured preview box (object-fit: contain).
    fn preview_geometry(&self) -> Option<((u32, u32), Bounds<Pixels>)> {
        let b = *self.bounds.borrow().get("preview")?;
        let (w, h) = kinora_render::output_size(&self.lp.meta, self.project.aspect, 720);
        let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
        let k = (bw / w as f32).min(bh / h as f32);
        let (dw, dh) = (w as f32 * k, h as f32 * k);
        let origin = point(b.origin.x + px((bw - dw) / 2.0), b.origin.y + px((bh - dh) / 2.0));
        Some(((w, h), Bounds { origin, size: size(px(dw), px(dh)) }))
    }

    /// Pointer -> output pixels of the preview frame.
    fn preview_point(&self, pos: Point<Pixels>) -> Option<((u32, u32), f32, f32)> {
        let ((w, h), r) = self.preview_geometry()?;
        let fx = f32::from(pos.x - r.origin.x) / f32::from(r.size.width) * w as f32;
        let fy = f32::from(pos.y - r.origin.y) / f32::from(r.size.height) * h as f32;
        Some(((w, h), fx, fy))
    }

    /// Texts visible at the playhead with their rectangles (output pixels), topmost last.
    fn visible_texts(&self, w: u32, h: u32) -> Vec<(u64, [f32; 4])> {
        let t = out_to_src(&self.project.clips, self.player.position()).1;
        self.project
            .texts
            .iter()
            .filter(|x| t >= x.start && t <= x.end)
            .filter_map(|x| self.lp.texts.place(x, w, h).map(|(r, _, _)| (x.id, r)))
            .collect()
    }

    fn preview_mouse_down(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(((w, h), x, y)) = self.preview_point(pos) else { return };
        let hit = self.visible_texts(w, h).into_iter().rev().find(|(_, r)| x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3]);
        if let Some((id, _)) = hit {
            let Some(st) = self.project.texts.iter().find(|t| t.id == id).map(|t| t.style) else { return };
            self.history.push(self.project.clone());
            self.future.clear();
            self.select_text(id, cx);
            self.drag = Some(Drag::TextPos { id, dx: st.x * w as f32 - x, dy: st.y * h as f32 - y });
        }
    }

    // ------------------------------------------------------------------ auto captions

    /// The recording's audio to transcribe (microphone first) and its start in source time.
    fn caption_source(&self) -> Option<(PathBuf, f64)> {
        let m = &self.lp.meta;
        let pick = |a: &Option<kinora_project::AudioMeta>, muted: bool| a.as_ref().filter(|_| !muted).map(|a| (self.lp.dir.file(&a.file), a.offset));
        pick(&m.mic, self.project.audio.mute_mic)
            .or_else(|| pick(&m.system_audio, self.project.audio.mute_system))
            .or_else(|| pick(&m.mic, false))
            .or_else(|| pick(&m.system_audio, false))
            .filter(|(p, _)| p.exists())
    }

    fn start_captions(&mut self, cx: &mut Context<Self>) {
        if self.captions.is_some() || !kinora_captions::enabled() {
            return;
        }
        let Some((path, offset)) = self.caption_source() else { return };
        let model = kinora_captions::model();
        if !kinora_captions::models::is_ready(&model) {
            return;
        }
        self.caption_msg = None;
        self.captions = Some(CaptionRun { job: kinora_captions::start(path, model, self.caption_lang), offset, shown: -1.0 });
        cx.notify();
    }

    fn poll_captions(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.captions else { return };
        let f = run.job.progress.lock().0;
        if (f - run.shown).abs() >= 0.01 {
            run.shown = f;
            cx.notify();
        }
        let Some(result) = run.job.result.lock().take() else { return };
        let offset = run.offset;
        self.captions = None;
        match result {
            Ok(words) => {
                let words: Vec<kinora_captions::Word> =
                    words.into_iter().map(|w| kinora_captions::Word { start: w.start + offset, end: w.end + offset, ..w }).collect();
                let cues = kinora_captions::cues_from_words(&words);
                if cues.is_empty() {
                    self.caption_msg = Some((kinora_shell_core::tr("No speech was found in this recording."), true));
                } else {
                    let style = self.project.texts.iter().find(|x| x.caption).map(|x| x.style).unwrap_or_else(TextStyle::captions);
                    let n = cues.len() as i32;
                    self.edit(cx, |p| {
                        p.texts.retain(|x| !x.caption);
                        let first = p.next_text_id();
                        p.texts.extend(kinora_project::captions::cues_to_items(&cues, first, style));
                    });
                    self.caption_msg = Some((kinora_shell_core::trf!("%d captions added. Edit them like any text.", n), false));
                }
            }
            Err(e) if e == "cancelled" => self.caption_msg = None,
            Err(e) => self.caption_msg = Some((kinora_shell_core::trf!("Captions failed: %ls", e), true)),
        }
        cx.notify();
    }


    fn remove_silences(&mut self, cx: &mut Context<Self>) {
        let Some(mic) = self.lp.meta.mic.clone() else { return };
        if self.silence_busy {
            return;
        }
        self.silence_busy = true;
        cx.notify();
        let dir = self.lp.dir.clone();
        let dur = self.lp.meta.duration;
        let clips = self.project.clips.clone();
        cx.spawn(async move |this, cx| {
            let new = cx
                .background_executor()
                .spawn(async move {
                    let mono = kinora_media::audio_studio::decode_main_mono(&dir, &mic, 16000, dur)?;
                    Some(kinora_media::audio_studio::speech_clips(&mono, 16000, &clips, 0.5))
                })
                .await;
            let _ = this.update(cx, |e: &mut Editor, cx| {
                e.silence_busy = false;
                if let Some(c) = new {
                    e.edit(cx, |p| p.clips = c);
                    e.sel = Sel::None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn split(&mut self, cx: &mut Context<Self>) {
        let t = self.player.position();
        self.edit(cx, |p| {
            split_at(&mut p.clips, t);
        });
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        match self.sel {
            Sel::Zoom(id) => {
                self.edit(cx, |p| p.zooms.retain(|z| z.id != id));
                self.sel = Sel::None;
            }
            Sel::Layout(id) => {
                self.edit(cx, |p| p.layouts.retain(|z| z.id != id));
                self.sel = Sel::None;
            }
            Sel::Effect(id) => {
                self.edit(cx, |p| p.effects.retain(|z| z.id != id));
                self.sel = Sel::None;
            }
            Sel::Text(id) => {
                self.edit(cx, |p| p.texts.retain(|z| z.id != id));
                self.sel = Sel::None;
            }
            Sel::Clip(i) => {
                if self.project.clips.len() > 1 {
                    self.edit(cx, |p| {
                        p.clips.remove(i);
                    });
                    self.sel = Sel::None;
                }
            }
            Sel::None => {}
        }
    }

    fn start_export(&mut self, cx: &mut Context<Self>) {
        let progress = Arc::new(Mutex::new((0u64, 1u64, "Starting")));
        let cancel = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let (p2, c2, r2) = (progress.clone(), cancel.clone(), result.clone());
        let dir = self.lp.dir.clone();
        let project = self.project.clone();
        let _ = dir.write_project(&project);
        let out = kinora_media::export::default_export_path(&project.name, project.export.format);
        std::thread::Builder::new()
            .name("kinora-export".into())
            .spawn(move || {
                let r = kinora_media::export(&dir, &project, &out, &c2, |pr| {
                    *p2.lock() = (pr.done, pr.total, pr.stage);
                })
                .map_err(|e| format!("{e:#}"));
                *r2.lock() = Some(r);
            })
            .ok();
        self.export = Some(ExportState { running: true, progress, cancel, result });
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
            Drag::Scrub => {
                if let Some(t) = self.lane_time(e.position.x) {
                    self.player.seek(t);
                    cx.notify();
                }
            }
            Drag::Slider(sl) => {
                if let Some(v) = self.slider_value(sl, e.position.x) {
                    let sel = self.sel;
                    self.apply(cx, |p| sl.set(p, sel, v));
                }
            }
            Drag::Effect { id, part, grab, start, end } => {
                if let Some(t) = self.lane_time(e.position.x) {
                    let s_now = out_to_src(&self.project.clips, t).1;
                    let dur_src = self.lp.meta.duration;
                    let others: Vec<(f64, f64)> =
                        self.project.effects.iter().filter(|z| z.id != id).map(|z| (z.start, z.end)).collect();
                    let lo = others.iter().filter(|o| o.1 <= start + 1e-6).map(|o| o.1).fold(0.0, f64::max);
                    let hi = others.iter().filter(|o| o.0 >= end - 1e-6).map(|o| o.0).fold(dur_src, f64::min);
                    self.apply(cx, |p| {
                        if let Some(z) = p.effects.iter_mut().find(|z| z.id == id) {
                            match part {
                                ZoomPart::Start => z.start = s_now.clamp(lo, end - 0.3),
                                ZoomPart::End => z.end = s_now.clamp(start + 0.3, hi),
                                ZoomPart::Move => {
                                    let len = end - start;
                                    let ns = (start + (s_now - grab)).clamp(lo, (hi - len).max(lo));
                                    z.start = ns;
                                    z.end = ns + len;
                                }
                            }
                        }
                    });
                }
            }
            Drag::Rect { id, x, y } => {
                if let Some((fx, fy)) = self.map_point("fxmap", e.position) {
                    let r = RectF { x: x.min(fx), y: y.min(fy), w: (fx - x).abs().max(0.02), h: (fy - y).abs().max(0.02) };
                    self.apply(cx, |p| {
                        if let Some(z) = p.effects.iter_mut().find(|z| z.id == id) {
                            z.rect = r;
                        }
                    });
                }
            }
            Drag::Zoom { id, part, grab, start, end } => {
                if let Some(t) = self.lane_time(e.position.x) {
                    let s_now = out_to_src(&self.project.clips, t).1;
                    let dur_src = self.lp.meta.duration;
                    let others: Vec<(f64, f64)> =
                        self.project.zooms.iter().filter(|z| z.id != id).map(|z| (z.start, z.end)).collect();
                    let lo = others.iter().filter(|o| o.1 <= start + 1e-6).map(|o| o.1).fold(0.0, f64::max);
                    let hi = others.iter().filter(|o| o.0 >= end - 1e-6).map(|o| o.0).fold(dur_src, f64::min);
                    self.apply(cx, |p| {
                        if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                            match part {
                                ZoomPart::Start => z.start = s_now.clamp(lo, end - 0.3),
                                ZoomPart::End => z.end = s_now.clamp(start + 0.3, hi),
                                ZoomPart::Move => {
                                    let len = end - start;
                                    let ns = (start + (s_now - grab)).clamp(lo, (hi - len).max(lo));
                                    z.start = ns;
                                    z.end = ns + len;
                                }
                            }
                        }
                    });
                }
            }
            Drag::Layout { id, part, grab, start, end } => {
                if let Some(t) = self.lane_time(e.position.x) {
                    let s_now = out_to_src(&self.project.clips, t).1;
                    let dur_src = self.lp.meta.duration;
                    let others: Vec<(f64, f64)> =
                        self.project.layouts.iter().filter(|z| z.id != id).map(|z| (z.start, z.end)).collect();
                    let lo = others.iter().filter(|o| o.1 <= start + 1e-6).map(|o| o.1).fold(0.0, f64::max);
                    let hi = others.iter().filter(|o| o.0 >= end - 1e-6).map(|o| o.0).fold(dur_src, f64::min);
                    self.apply(cx, |p| {
                        if let Some(z) = p.layouts.iter_mut().find(|z| z.id == id) {
                            match part {
                                ZoomPart::Start => z.start = s_now.clamp(lo, end - 0.3),
                                ZoomPart::End => z.end = s_now.clamp(start + 0.3, hi),
                                ZoomPart::Move => {
                                    let len = end - start;
                                    let ns = (start + (s_now - grab)).clamp(lo, (hi - len).max(lo));
                                    z.start = ns;
                                    z.end = ns + len;
                                }
                            }
                        }
                    });
                }
            }
            Drag::Text { id, part, grab, start, end } => {
                if let Some(t) = self.lane_time(e.position.x) {
                    let s_now = out_to_src(&self.project.clips, t).1;
                    let dur_src = self.lp.meta.duration;
                    let cap = self.project.texts.iter().find(|z| z.id == id).map(|z| z.caption).unwrap_or(false);
                    let others: Vec<(f64, f64)> =
                        self.project.texts.iter().filter(|z| z.id != id && z.caption == cap).map(|z| (z.start, z.end)).collect();
                    let lo = others.iter().filter(|o| o.1 <= start + 1e-6).map(|o| o.1).fold(0.0, f64::max);
                    let hi = others.iter().filter(|o| o.0 >= end - 1e-6).map(|o| o.0).fold(dur_src, f64::min);
                    self.apply(cx, |p| {
                        if let Some(z) = p.texts.iter_mut().find(|z| z.id == id) {
                            match part {
                                ZoomPart::Start => z.start = s_now.clamp(lo, end - 0.3),
                                ZoomPart::End => z.end = s_now.clamp(start + 0.3, hi),
                                ZoomPart::Move => {
                                    let len = end - start;
                                    let ns = (start + (s_now - grab)).clamp(lo, (hi - len).max(lo));
                                    z.start = ns;
                                    z.end = ns + len;
                                }
                            }
                        }
                    });
                }
            }
            Drag::TextPos { id, dx, dy } => {
                if let Some(((w, h), x, y)) = self.preview_point(e.position) {
                    let (nx, ny) = (((x + dx) / w as f32).clamp(0.0, 1.0), ((y + dy) / h as f32).clamp(0.0, 1.0));
                    self.apply(cx, |p| {
                        if let Some(z) = p.texts.iter_mut().find(|z| z.id == id) {
                            z.style.x = nx;
                            z.style.y = ny;
                        }
                    });
                }
            }
            Drag::Focus => self.set_focus_from(e.position, cx),
        }
    }

    /// Normalized (0..1) position of `pos` inside the measured element `key`.
    fn map_point(&self, key: &'static str, pos: Point<Pixels>) -> Option<(f64, f64)> {
        let b = self.bounds.borrow().get(key).copied()?;
        let fx = (f32::from(pos.x - b.origin.x) / f32::from(b.size.width)).clamp(0.0, 1.0) as f64;
        let fy = (f32::from(pos.y - b.origin.y) / f32::from(b.size.height)).clamp(0.0, 1.0) as f64;
        Some((fx, fy))
    }

    fn set_focus_from(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(b) = self.bounds.borrow().get("minimap").copied() else { return };
        let fx = (f32::from(pos.x - b.origin.x) / f32::from(b.size.width)).clamp(0.0, 1.0) as f64;
        let fy = (f32::from(pos.y - b.origin.y) / f32::from(b.size.height)).clamp(0.0, 1.0) as f64;
        if let Sel::Zoom(id) = self.sel {
            self.apply(cx, |p| {
                if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                    z.mode = ZoomMode::Manual { x: fx, y: fy };
                }
            });
        }
    }

    fn begin_slider(&mut self, sl: Sl, x: Pixels, cx: &mut Context<Self>) {
        self.history.push(self.project.clone());
        self.future.clear();
        self.drag = Some(Drag::Slider(sl));
        if let Some(v) = self.slider_value(sl, x) {
            let sel = self.sel;
            self.apply(cx, |p| sl.set(p, sel, v));
        }
    }

    // ------------------------------------------------------------------ views

    fn slider(&self, sl: Sl, title: &'static str, cx: &mut Context<Self>) -> impl IntoElement {
        let v = sl.get(&self.project, self.sel);
        let (lo, hi) = sl.range();
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_size(px(12.5))
                    .child(div().text_color(rgb(FG)).child(t(title)))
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
        let aspect = self.project.aspect;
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
                    .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(crate::rtl_text::v(self.project.name.clone())))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child(format!("{} · {}×{}", fmt_clock(self.duration()), self.lp.meta.screen.width, self.lp.meta.screen.height)),
                    ),
            )
            .child(icon_button("undo", "undo", 15.).when(self.history.is_empty(), |d| d.opacity(0.4)).on_click(cx.listener(|e, _, _, cx| e.undo(cx))))
            .child(icon_button("redo", "redo", 15.).when(self.future.is_empty(), |d| d.opacity(0.4)).on_click(cx.listener(|e, _, _, cx| e.redo(cx))))
            .child(div().w(px(1.)).h(px(20.)).bg(rgb(LINE)))
            .child(div().flex().gap(px(4.)).children(Aspect::ALL.iter().map(|a| {
                let a = *a;
                chip(SharedString::from(format!("asp-{}", a.label())), a.label(), a == aspect)
                    .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.aspect = a)))
            })))
            .child(div().w(px(1.)).h(px(20.)).bg(rgb(LINE)))
            .child(
                primary_button("export-btn", "Export")
                    .child(icon("export", 13., BG))
                    .on_click(cx.listener(|e, _, _, cx| {
                        e.export_open = true;
                        cx.notify();
                    })),
            )
            .when(!NATIVE_WINDOW_BUTTONS, |d| {
                d
                    .child(icon_button("wmin", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, w, _| w.minimize_window())))
                    .child(icon_button("wmax", "area", 13.).window_control_area(WindowControlArea::Max).on_click(cx.listener(|_, _, w, _| titlebar::toggle_maximize(w))))
                    .child(icon_button("wclose", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|_, _, w, _| w.remove_window())))
            })
    }

    fn preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pos = self.player.position();
        let playing = self.player.is_playing();
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(match &self.frame {
                        Some(f) => img(ImageSource::Render(f.clone())).size_full().object_fit(ObjectFit::Contain).into_any_element(),
                        None => div()
                            .text_size(px(13.))
                            .text_color(rgb(MUTED))
                            .child(self.player.error().unwrap_or_else(|| "Loading preview…".into()))
                            .into_any_element(),
                    })
                    .child(measure(&self.bounds, "preview"))
                    .children(self.text_outline())
                    .on_mouse_down(MouseButton::Left, cx.listener(|e, ev: &MouseDownEvent, _, cx| e.preview_mouse_down(ev.position, cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("play")
                            .size(px(36.))
                            .rounded_full()
                            .bg(rgb(FG))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.9))
                            .child(icon(if playing { "pause" } else { "play" }, 15., BG))
                            .on_click(cx.listener(|e, _, _, cx| {
                                e.player.toggle();
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(MUTED))
                            .child(format!("{} / {}", fmt_time(pos), fmt_time(self.duration()))),
                    )
                    .child(div().flex_1())
                    .child(button("split", "Split").child(icon("scissors", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.split(cx))))
                    .child(
                        button("addzoom", "Zoom")
                            .child(icon("plus", 13., FG))
                            .on_click(cx.listener(|e, _, _, cx| e.add_zoom_at(e.player.position(), cx))),
                    )
                    .child(
                        button("addtext", t("Text"))
                            .child(icon("plus", 13., FG))
                            .on_click(cx.listener(|e, _, _, cx| e.add_text_at(e.player.position(), cx))),
                    )
                    .when(self.sel != Sel::None, |d| {
                        d.child(button("del", "Delete").child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete_selected(cx))))
                    })
                    .when_some(
                        match self.sel {
                            Sel::Clip(i) => Some(i),
                            _ => None,
                        },
                        |d, i| {
                            let cur = self.project.clips.get(i).map(|c| c.speed).unwrap_or(1.0);
                            d.child(div().flex().items_center().gap(px(4.)).child(icon("speed", 14., MUTED)).children(
                                [0.5, 1.0, 1.5, 2.0, 4.0].into_iter().map(move |s| {
                                    chip(SharedString::from(format!("spd-{s}")), format!("{s}×"), (cur - s).abs() < 1e-6).on_click(cx.listener(
                                        move |e, _, _, cx| {
                                            e.edit(cx, |p| {
                                                if let Some(c) = p.clips.get_mut(i) {
                                                    c.speed = s;
                                                }
                                            })
                                        },
                                    ))
                                }),
                            ))
                        },
                    ),
            )
    }

    /// Dashed frame around the selected text on the preview (absolute, in the preview box).
    fn text_outline(&self) -> Option<Div> {
        let Sel::Text(id) = self.sel else { return None };
        let ((w, h), r) = self.preview_geometry()?;
        let b = *self.bounds.borrow().get("preview")?;
        let (_, q) = self.visible_texts(w, h).into_iter().find(|(i, _)| *i == id)?;
        let k = f32::from(r.size.width) / w as f32;
        let (ox, oy) = (f32::from(r.origin.x - b.origin.x), f32::from(r.origin.y - b.origin.y));
        Some(
            div()
                .absolute()
                .left(px(ox + q[0] * k - 3.0))
                .top(px(oy + q[1] * k - 3.0))
                .w(px(q[2] * k + 6.0))
                .h(px(q[3] * k + 6.0))
                .border_1()
                .border_dashed()
                .border_color(rgb(0xffffff))
                .rounded(px(4.))
                .cursor(CursorStyle::OpenHand),
        )
    }

    fn timeline(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dur = self.duration();
        let pos = (self.player.position() / dur).clamp(0.0, 1.0) as f32;
        let steps = [0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0];
        let step = steps.iter().copied().find(|s| dur / s <= 12.0).unwrap_or(600.0);
        let n_ticks = (dur / step).floor() as usize;
        let starts = clip_out_starts(&self.project.clips);

        let ruler = div()
            .id("ruler")
            .relative()
            .h(px(22.))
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
                    .child(div().w(px(1.)).h(px(6.)).bg(rgb(FAINT)))
                    .child(div().pl(px(3.)).text_size(px(10.)).text_color(rgb(MUTED)).child(fmt_clock(t)))
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                    e.drag = Some(Drag::Scrub);
                    if let Some(t) = e.lane_time(ev.position.x) {
                        e.player.seek(t);
                    }
                    cx.notify();
                }),
            );

        let clips = div()
            .id("clip-lane")
            .relative()
            .h(px(40.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .children(self.project.clips.iter().enumerate().map(|(i, c)| {
                let l = (starts[i] / dur) as f32;
                let w = (c.out_len() / dur) as f32;
                let sel = self.sel == Sel::Clip(i);
                div()
                    .id(SharedString::from(format!("clip-{i}")))
                    .absolute()
                    .top(px(2.))
                    .bottom(px(2.))
                    .left(relative(l))
                    .w(relative(w))
                    .px(px(1.))
                    .child(
                        div()
                            .size_full()
                            .rounded(px(7.))
                            .bg(rgb(if c.speed == 1.0 { CLIP } else { 0x2f9e8f }))
                            .when(sel, |d| d.border_2().border_color(rgb(0xffffff)))
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .overflow_hidden()
                            .text_size(px(11.))
                            .text_color(rgb(0xffffff))
                            .child(if c.speed == 1.0 { "Clip".to_string() } else { format!("{}× speed", c.speed) }),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                            e.sel = Sel::Clip(i);
                            e.drag = Some(Drag::Scrub);
                            if let Some(t) = e.lane_time(ev.position.x) {
                                e.player.seek(t);
                            }
                            cx.notify();
                        }),
                    )
            }));

        let zooms = div()
            .id("zoom-lane")
            .relative()
            .h(px(34.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(rgb(FAINT))
                    .when(self.project.zooms.is_empty(), |d| d.child("Click here to add a zoom")),
            )
            .children(self.project.zooms.iter().filter_map(|z| {
                let s = src_to_out_clamped(&self.project.clips, z.start);
                let e = src_to_out_clamped(&self.project.clips, z.end);
                if e - s < 0.02 {
                    return None;
                }
                let sel = self.sel == Sel::Zoom(z.id);
                let id = z.id;
                let (zs, ze) = (z.start, z.end);
                let mode = match z.mode {
                    ZoomMode::Auto => "Auto",
                    ZoomMode::Manual { .. } => "Manual",
                    ZoomMode::Follow => "Follow",
                };
                let handle = |part: ZoomPart, cx: &mut Context<Self>| {
                    div()
                        .id(SharedString::from(format!("zh-{id}-{}", part == ZoomPart::Start)))
                        .w(px(8.))
                        .h_full()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(div().w(px(2.)).h(px(12.)).rounded_full().bg(rgba(0xffffffaa)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.sel = Sel::Zoom(id);
                                e.tab = Tab::Zoom;
                                e.drag = Some(Drag::Zoom { id, part, grab: 0.0, start: zs, end: ze });
                                cx.notify();
                            }),
                        )
                };
                Some(
                    div()
                        .id(SharedString::from(format!("zoom-{id}")))
                        .absolute()
                        .top(px(2.))
                        .bottom(px(2.))
                        .left(relative((s / dur) as f32))
                        .w(relative(((e - s) / dur) as f32))
                        .rounded(px(7.))
                        .bg(rgb(ZOOM))
                        .when(sel, |d| d.border_2().border_color(rgb(0xffffff)))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(handle(ZoomPart::Start, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(rgb(0xffffff))
                                .child(format!("{:.1}× {mode}", z.amount)),
                        )
                        .child(handle(ZoomPart::End, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let grab = e.lane_time(ev.position.x).map(|t| out_to_src(&e.project.clips, t).1).unwrap_or(zs);
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.sel = Sel::Zoom(id);
                                e.tab = Tab::Zoom;
                                e.drag = Some(Drag::Zoom { id, part: ZoomPart::Move, grab, start: zs, end: ze });
                                cx.notify();
                            }),
                        ),
                )
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                    if let Some(t) = e.lane_time(ev.position.x) {
                        e.add_zoom_at(t, cx);
                    }
                }),
            );

        let has_cam = self.lp.meta.camera.is_some();
        let layouts = div()
            .id("layout-lane")
            .relative()
            .h(px(30.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .when(has_cam, |d| d.cursor_pointer())
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(rgb(FAINT))
                    .when(self.project.layouts.is_empty(), |d| {
                        d.child(if has_cam { "Click to add a layout: camera only, side by side or screen only" } else { "No camera in this recording" })
                    }),
            )
            .children(self.project.layouts.iter().filter_map(|z| {
                let s = src_to_out_clamped(&self.project.clips, z.start);
                let e = src_to_out_clamped(&self.project.clips, z.end);
                if e - s < 0.02 {
                    return None;
                }
                let sel = self.sel == Sel::Layout(z.id);
                let id = z.id;
                let (zs, ze) = (z.start, z.end);
                let handle = |part: ZoomPart, cx: &mut Context<Self>| {
                    div()
                        .id(SharedString::from(format!("lh-{id}-{}", part == ZoomPart::Start)))
                        .w(px(8.))
                        .h_full()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(div().w(px(2.)).h(px(10.)).rounded_full().bg(rgba(0xffffffaa)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.sel = Sel::Layout(id);
                                e.tab = Tab::Camera;
                                e.drag = Some(Drag::Layout { id, part, grab: 0.0, start: zs, end: ze });
                                cx.notify();
                            }),
                        )
                };
                Some(
                    div()
                        .id(SharedString::from(format!("layout-{id}")))
                        .absolute()
                        .top(px(2.))
                        .bottom(px(2.))
                        .left(relative((s / dur) as f32))
                        .w(relative(((e - s) / dur) as f32))
                        .rounded(px(7.))
                        .bg(rgb(match z.kind {
                            LayoutKind::CameraOnly => 0x20b486,
                            LayoutKind::SideBySide => 0x2f7fb5,
                            LayoutKind::ScreenOnly => 0x5d5b6b,
                        }))
                        .when(sel, |d| d.border_2().border_color(rgb(0xffffff)))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(handle(ZoomPart::Start, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(rgb(0xffffff))
                                .child(z.kind.label()),
                        )
                        .child(handle(ZoomPart::End, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let grab = e.lane_time(ev.position.x).map(|t| out_to_src(&e.project.clips, t).1).unwrap_or(zs);
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.sel = Sel::Layout(id);
                                e.tab = Tab::Camera;
                                e.drag = Some(Drag::Layout { id, part: ZoomPart::Move, grab, start: zs, end: ze });
                                cx.notify();
                            }),
                        ),
                )
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                    if !has_cam {
                        return;
                    }
                    if let Some(t) = e.lane_time(ev.position.x) {
                        e.add_layout_at(t, cx);
                    }
                }),
            );

        let effects = div()
            .id("fx-lane")
            .relative()
            .h(px(28.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(rgb(FAINT))
                    .when(self.project.effects.is_empty(), |d| d.child("Click to blur, pixelate or highlight part of the screen")),
            )
            .children(self.project.effects.iter().filter_map(|z| {
                let s = src_to_out_clamped(&self.project.clips, z.start);
                let e = src_to_out_clamped(&self.project.clips, z.end);
                if e - s < 0.02 {
                    return None;
                }
                let sel = self.sel == Sel::Effect(z.id);
                let id = z.id;
                let (zs, ze) = (z.start, z.end);
                let handle = |part: ZoomPart, cx: &mut Context<Self>| {
                    div()
                        .id(SharedString::from(format!("fh-{id}-{}", part == ZoomPart::Start)))
                        .w(px(8.))
                        .h_full()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(div().w(px(2.)).h(px(10.)).rounded_full().bg(rgba(0xffffffaa)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.sel = Sel::Effect(id);
                                e.tab = Tab::Effects;
                                e.drag = Some(Drag::Effect { id, part, grab: 0.0, start: zs, end: ze });
                                cx.notify();
                            }),
                        )
                };
                Some(
                    div()
                        .id(SharedString::from(format!("fx-{id}")))
                        .absolute()
                        .top(px(2.))
                        .bottom(px(2.))
                        .left(relative((s / dur) as f32))
                        .w(relative(((e - s) / dur) as f32))
                        .rounded(px(7.))
                        .bg(rgb(match z.kind {
                            EffectKind::Blur => 0xd9467a,
                            EffectKind::Pixelate => 0xc2410c,
                            EffectKind::Highlight => 0xca8a04,
                            EffectKind::RawCursor => 0x52525b,
                        }))
                        .when(sel, |d| d.border_2().border_color(rgb(0xffffff)))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(handle(ZoomPart::Start, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(11.))
                                .text_color(rgb(0xffffff))
                                .child(z.kind.label()),
                        )
                        .child(handle(ZoomPart::End, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let grab = e.lane_time(ev.position.x).map(|t| out_to_src(&e.project.clips, t).1).unwrap_or(zs);
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.sel = Sel::Effect(id);
                                e.tab = Tab::Effects;
                                e.drag = Some(Drag::Effect { id, part: ZoomPart::Move, grab, start: zs, end: ze });
                                cx.notify();
                            }),
                        ),
                )
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                    if let Some(t) = e.lane_time(ev.position.x) {
                        e.add_effect_at(t, EffectKind::Blur, cx);
                    }
                }),
            );

        // Texts: titles on top, captions below when both exist (each kind never overlaps itself).
        let split = self.project.texts.iter().any(|x| x.caption) && self.project.texts.iter().any(|x| !x.caption);
        let texts = div()
            .id("text-lane")
            .relative()
            .h(px(30.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(11.))
                    .text_color(rgb(FAINT))
                    .when(self.project.texts.is_empty(), |d| d.child(t("Click to add a text"))),
            )
            .children(self.project.texts.iter().filter_map(|z| {
                let s = src_to_out_clamped(&self.project.clips, z.start);
                let e = src_to_out_clamped(&self.project.clips, z.end);
                if e - s < 0.02 {
                    return None;
                }
                let sel = self.sel == Sel::Text(z.id);
                let id = z.id;
                let (zs, ze) = (z.start, z.end);
                let (top, bottom) = match (split, z.caption) {
                    (false, _) => (2., 2.),
                    (true, false) => (2., 16.),
                    (true, true) => (16., 2.),
                };
                let handle = |part: ZoomPart, cx: &mut Context<Self>| {
                    div()
                        .id(SharedString::from(format!("th-{id}-{}", part == ZoomPart::Start)))
                        .w(px(6.))
                        .h_full()
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor(CursorStyle::ResizeLeftRight)
                        .child(div().w(px(2.)).h(px(8.)).rounded_full().bg(rgba(0xffffffaa)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, _: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.select_text(id, cx);
                                e.drag = Some(Drag::Text { id, part, grab: 0.0, start: zs, end: ze });
                                cx.notify();
                            }),
                        )
                };
                let first_line = z.text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
                Some(
                    div()
                        .id(SharedString::from(format!("txt-{id}")))
                        .absolute()
                        .top(px(top))
                        .bottom(px(bottom))
                        .left(relative((s / dur) as f32))
                        .w(relative(((e - s) / dur) as f32))
                        .rounded(px(6.))
                        .bg(rgb(if z.caption { 0x0e7490 } else { 0x9333ea }))
                        .when(sel, |d| d.border_2().border_color(rgb(0xffffff)))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(handle(ZoomPart::Start, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(10.5))
                                .text_color(rgb(0xffffff))
                                .child(crate::rtl_text::v_auto(first_line)),
                        )
                        .child(handle(ZoomPart::End, cx))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                let grab = e.lane_time(ev.position.x).map(|t| out_to_src(&e.project.clips, t).1).unwrap_or(zs);
                                e.history.push(e.project.clone());
                                e.future.clear();
                                e.select_text(id, cx);
                                e.drag = Some(Drag::Text { id, part: ZoomPart::Move, grab, start: zs, end: ze });
                                cx.notify();
                            }),
                        ),
                )
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                    if let Some(t) = e.lane_time(ev.position.x) {
                        e.add_text_at(t, cx);
                    }
                }),
            );

        let track_label = |ic: &'static str, color: u32| {
            div().w(px(34.)).flex_none().flex().items_center().justify_center().child(icon(ic, 15., color))
        };

        div()
            .flex_none()
            .h(px(256.))
            .border_t_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .px(px(12.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().flex().child(div().w(px(34.)).flex_none()).child(div().flex_1().child(ruler)))
            .child(div().flex().items_center().child(track_label("scissors", MUTED)).child(div().flex_1().child(clips)))
            .child(div().flex().items_center().child(track_label("zoom", MUTED)).child(div().flex_1().child(zooms)))
            .child(div().flex().items_center().child(track_label("camera", MUTED)).child(div().flex_1().child(layouts)))
            .child(div().flex().items_center().child(track_label("eye-off", MUTED)).child(div().flex_1().child(effects)))
            .child(div().flex().items_center().child(track_label("type", MUTED)).child(div().flex_1().child(texts)))
            .child(
                // playhead overlay + lane measurement (aligned with the lanes column)
                div().absolute().top(px(8.)).bottom(px(8.)).left(px(46.)).right(px(12.)).child(measure(&self.bounds, "lanes")).child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(relative(pos))
                        .w(px(2.))
                        .ml(px(-1.))
                        .bg(rgb(REC))
                        .child(div().absolute().top_0().left(px(-4.)).size(px(10.)).rounded(px(3.)).bg(rgb(REC))),
                ),
            )
            .relative()
    }

    fn inspector(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.tab;
        let tab_btn = |t: Tab, name: &'static str, ic: &'static str, cx: &mut Context<Self>| {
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
                .border_color(rgb(if sel { ZOOM } else { PANEL }))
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
            Tab::Style => self.style_tab(cx).into_any_element(),
            Tab::Cursor => self.cursor_tab(cx).into_any_element(),
            Tab::Camera => self.camera_tab(cx).into_any_element(),
            Tab::Audio => self.audio_tab(cx).into_any_element(),
            Tab::Zoom => self.zoom_tab(cx).into_any_element(),
            Tab::Effects => self.effects_tab(cx).into_any_element(),
            Tab::Text => self.text_tab(cx).into_any_element(),
        };
        div()
            .w(px(320.))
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
                    .child(tab_btn(Tab::Style, "Style", "style", cx))
                    .child(tab_btn(Tab::Zoom, "Zoom", "zoom", cx))
                    .child(tab_btn(Tab::Cursor, "Cursor", "cursor", cx))
                    .child(tab_btn(Tab::Camera, "Camera", "camera", cx))
                    .child(tab_btn(Tab::Effects, "Effects", "eye-off", cx))
                    .child(tab_btn(Tab::Text, "Text", "type", cx))
                    .child(tab_btn(Tab::Audio, "Audio", "speaker", cx)),
            )
            .child(div().id("insp-body").flex_1().overflow_y_scroll().p(px(16.)).flex().flex_col().gap(px(16.)).child(body))
    }

    fn style_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let bg = self.project.background.kind;
        let swatch = |id: String, kind: BackgroundKind, cx: &mut Context<Self>| {
            let sel = bg == kind;
            let fill: Fill = match kind {
                BackgroundKind::Gradient { from, to, angle } => {
                    linear_gradient(angle, linear_color_stop(rgb(from), 0.0), linear_color_stop(rgb(to), 1.0)).into()
                }
                BackgroundKind::Solid { color } => rgb(color).into(),
            };
            div()
                .id(SharedString::from(id))
                .size(px(42.))
                .rounded(px(9.))
                .bg(fill)
                .cursor_pointer()
                .border_2()
                .border_color(rgb(if sel { 0xffffff } else { PANEL }))
                .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.background.kind = kind)))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(label("BACKGROUND"))
            .child(div().flex().flex_wrap().gap(px(8.)).children(GRADIENT_PRESETS.iter().enumerate().map(|(i, (f, t, a))| {
                swatch(format!("g{i}"), BackgroundKind::Gradient { from: *f, to: *t, angle: *a }, cx)
            })))
            .child(div().flex().flex_wrap().gap(px(8.)).children(SOLID_PRESETS.iter().enumerate().map(|(i, c)| {
                swatch(format!("s{i}"), BackgroundKind::Solid { color: *c }, cx)
            })))
            .child(label("FRAME"))
            .child(self.slider(Sl::Padding, "Padding", cx))
            .child(self.slider(Sl::Radius, "Rounded corners", cx))
            .child(self.slider(Sl::Shadow, "Shadow", cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button("style-save", "Use this style for new recordings").on_click(cx.listener(|e, _, _, cx| {
                        let ok = kinora_project::StylePreset::from_project(&e.project).save_default().is_ok();
                        e.style_saved = ok;
                        cx.notify();
                    })))
                    .when(self.style_saved, |d| d.child(icon("check", 14., OK))),
            )
            .child(label("PRESETS"))
            .child(self.presets_section(cx))
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(t("Clicks, scrolling and keyboard shortcuts: Cursor tab → Clicks & keys.")))
    }

    fn cursor_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.project.cursor;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(toggle_row("cur-show", "Show cursor", !c.hidden).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.cursor.hidden = !p.cursor.hidden))))
            .child(self.slider(Sl::CursorSize, "Size", cx))
            .child(label("MOVEMENT"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(Smoothing::ALL.iter().map(|s| {
                let s = *s;
                chip(SharedString::from(format!("cs-{}", s.label())), s.label(), c.smoothing == s)
                    .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.cursor.smoothing = s)))
            })))
            .child(self.slider(Sl::CursorBlur, "Motion blur", cx))
            .child(label("BEHAVIOR"))
            .child(toggle_row("cur-idle", "Hide when idle", c.hide_when_idle).on_click(cx.listener(|e, _, _, cx| {
                e.edit(cx, |p| p.cursor.hide_when_idle = !p.cursor.hide_when_idle)
            })))
            .child(toggle_row("cur-vec", "High-res arrow cursor", c.vector_cursors).on_click(cx.listener(|e, _, _, cx| {
                e.edit(cx, |p| p.cursor.vector_cursors = !p.cursor.vector_cursors)
            })))
            .child(toggle_row("cur-snd", "Click sound", c.click_sound).on_click(cx.listener(|e, _, _, cx| {
                e.edit(cx, |p| p.cursor.click_sound = !p.cursor.click_sound)
            })))
            .when(c.click_sound, |d| d.child(self.slider(Sl::ClickVol, "Click volume", cx)))
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("Need exact cursor movement somewhere (menus)? Add a \"Raw cursor\" block in the Effects tab."))
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(FAINT))
                    .child(format!("{} clicks · {} moves recorded", self.lp.events.clicks.iter().filter(|c| c.down).count(), self.lp.events.moves.len())),
            )
            .child(self.clicks_keys_section(cx))
    }

    /// "Clicks & keys": click ripples / mouse graphic, scroll badge, keyboard-shortcut keycaps.
    fn clicks_keys_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use kinora_project::{ClickVisual, Corner, KeyPosition, KeyTheme, MouseBody, MousePlacement, CLICK_COLORS};
        let on = self.project.cursor.click_effect;
        let f = self.project.clicks;
        let sc = self.project.scroll;
        let k = self.project.keystrokes;
        let swatches = |key: &'static str, cur: u32, cx: &mut Context<Self>, set: fn(&mut ProjectConfig, u32)| {
            div().flex().flex_wrap().gap(px(6.)).children(CLICK_COLORS.iter().map(move |&c| {
                div()
                    .id(SharedString::from(format!("{key}-{c:06x}")))
                    .size(px(20.))
                    .rounded(px(6.))
                    .bg(rgb(c))
                    .cursor_pointer()
                    .border_2()
                    .border_color(rgb(if cur == c { ZOOM } else { LINE }))
                    .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| set(p, c))))
            }))
        };
        let small = |s: SharedString| div().text_size(px(12.)).text_color(rgb(MUTED)).child(s);
        let places: [(MousePlacement, &'static str); 5] = [
            (MousePlacement::NextToCursor, "Next to the cursor"),
            (MousePlacement::Corner(Corner::BottomLeft), "Bottom left"),
            (MousePlacement::Corner(Corner::BottomRight), "Bottom right"),
            (MousePlacement::Corner(Corner::TopLeft), "Top left"),
            (MousePlacement::Corner(Corner::TopRight), "Top right"),
        ];
        let downs = self.lp.events.clicks.iter().filter(|c| c.down).count();
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(label(t("CLICKS & KEYS")))
            .child(toggle_row("ck-clicks", t("Show clicks"), on).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.cursor.click_effect = !p.cursor.click_effect))))
            .when(on, |d| {
                d.child(div().flex().flex_wrap().gap(px(6.)).children(ClickVisual::ALL.into_iter().map(|v| {
                    chip(SharedString::from(format!("ck-v-{}", v.label())), t(v.label()), f.visual == v)
                        .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.clicks.visual = v)))
                })))
                .when(f.visual.ripple(), |d| {
                    d.child(self.slider(Sl::ClickSize, "Ripple size", cx))
                        .child(small(t("Left click")))
                        .child(swatches("ck-lc", f.left_color, cx, |p, c| p.clicks.left_color = c))
                        .child(small(t("Right click")))
                        .child(swatches("ck-rc", f.right_color, cx, |p, c| p.clicks.right_color = c))
                })
                .child(toggle_row("ck-halo", t("Highlight the cursor while a button is held"), f.hold_halo).on_click(cx.listener(|e, _, _, cx| {
                    e.edit(cx, |p| p.clicks.hold_halo = !p.clicks.hold_halo)
                })))
                .when(f.visual.mouse(), |d| {
                    let corner = matches!(f.mouse_place, MousePlacement::Corner(_));
                    d.child(small(t("Mouse icon")))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(places.into_iter().map(|(pl, name)| {
                            chip(SharedString::from(format!("ck-mp-{name}")), t(name), f.mouse_place == pl)
                                .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.clicks.mouse_place = pl)))
                        })))
                        .when(corner, |d| {
                            d.child(toggle_row("ck-always", t("Always show the mouse (off: only while clicking or scrolling)"), f.mouse_always).on_click(
                                cx.listener(|e, _, _, cx| e.edit(cx, |p| p.clicks.mouse_always = !p.clicks.mouse_always)),
                            ))
                        })
                        .child(div().flex().flex_wrap().gap(px(6.)).children(MouseBody::ALL.into_iter().map(|b| {
                            chip(SharedString::from(format!("ck-mb-{}", b.label())), t(b.label()), f.mouse_body == b)
                                .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.clicks.mouse_body = b)))
                        })))
                        .child(self.slider(Sl::MouseSize, "Mouse size", cx))
                        .child(self.slider(Sl::MouseOpacity, "Mouse opacity", cx))
                        .child(small(t("Left button")))
                        .child(swatches("ck-ml", f.mouse_left, cx, |p, c| p.clicks.mouse_left = c))
                        .child(small(t("Right button")))
                        .child(swatches("ck-mr", f.mouse_right, cx, |p, c| p.clicks.mouse_right = c))
                        .child(small(t("Wheel")))
                        .child(swatches("ck-mw", f.mouse_wheel, cx, |p, c| p.clicks.mouse_wheel = c))
                })
            })
            .child(toggle_row("ck-scroll", t("Show scrolling"), sc.enabled).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.scroll.enabled = !p.scroll.enabled))))
            .when(sc.enabled && !(on && f.visual.mouse()), |d| d.child(self.slider(Sl::ScrollSize, "Scroll badge size", cx)))
            .child(toggle_row("keys-on", t("Show keyboard shortcuts"), k.enabled).on_click(cx.listener(|e, _, _, cx| {
                e.edit(cx, |p| p.keystrokes.enabled = !p.keystrokes.enabled)
            })))
            .when(k.enabled, |d| {
                d.child(div().flex().flex_wrap().gap(px(6.)).children(KeyPosition::ALL.into_iter().map(|pos| {
                    chip(SharedString::from(format!("ck-kp-{}", pos.label())), t(pos.label()), k.position == pos)
                        .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.keystrokes.position = pos)))
                })))
                .child(div().flex().flex_wrap().gap(px(6.)).children(KeyTheme::ALL.into_iter().map(|th| {
                    chip(SharedString::from(format!("ck-kt-{}", th.label())), t(th.label()), k.theme == th)
                        .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.keystrokes.theme = th)))
                })))
                .child(self.slider(Sl::KeySize, "Shortcut size", cx))
            })
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(FAINT))
                    .child(tf!("%d clicks · %d scrolls · %d shortcuts recorded", downs, self.lp.events.wheels.len(), self.lp.events.keys.len())),
            )
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(crate::rtl_text::tpara("Only shortcuts are recorded (keys pressed with Ctrl, Alt or Win, and F-keys), never what you type.")))
    }

    fn camera_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = self.project.camera;
        if self.lp.meta.camera.is_none() {
            return div().text_size(px(12.5)).text_color(rgb(MUTED)).child("This recording has no camera. Turn on the camera in the recorder to add one.");
        }
        let sel_layout = match self.sel {
            Sel::Layout(id) => self.project.layouts.iter().find(|l| l.id == id).copied(),
            _ => None,
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .when_some(sel_layout, |d, l| {
                let id = l.id;
                d.child(label("SELECTED LAYOUT"))
                    .child(div().flex().flex_wrap().gap(px(6.)).children(LayoutKind::ALL.into_iter().map(|k| {
                        chip(SharedString::from(format!("lk-{}", k.label())), k.label(), l.kind == k).on_click(cx.listener(move |e, _, _, cx| {
                            e.edit(cx, |p| {
                                if let Some(x) = p.layouts.iter_mut().find(|x| x.id == id) {
                                    x.kind = k;
                                }
                            })
                        }))
                    })))
                    .child(button("lk-del", "Remove layout").child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete_selected(cx))))
                    .child(div().h(px(1.)).bg(rgb(LINE)))
            })
            .child(toggle_row("cam-show", "Show camera", !c.hidden).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.camera.hidden = !p.camera.hidden))))
            .child(label("POSITION"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(kinora_project::Corner::ALL.iter().map(|k| {
                let k = *k;
                chip(SharedString::from(format!("cc-{}", k.label())), k.label(), c.corner == k)
                    .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.camera.corner = k)))
            })))
            .child(self.slider(Sl::CamSize, "Size", cx))
            .child(self.slider(Sl::CamRound, "Roundness", cx))
            .child(self.slider(Sl::CamShrink, "Size while zoomed", cx))
            .child(toggle_row("cam-mirror", "Mirror", c.mirror).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.camera.mirror = !p.camera.mirror))))
            .child(toggle_row("cam-smart", "Smart framing (move away from the cursor)", c.smart_framing).on_click(cx.listener(|e, _, _, cx| {
                e.edit(cx, |p| p.camera.smart_framing = !p.camera.smart_framing)
            })))
            .child(label("LAYOUTS"))
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("Click the camera track under the timeline to switch to camera only, side by side, or screen only for a moment."))
    }

    fn audio_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = self.project.audio;
        let v = a.voice;
        let has_mic = self.lp.meta.mic.is_some();
        let has_sys = self.lp.meta.system_audio.is_some();
        let busy = self.silence_busy;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(label("MICROPHONE"))
            .when(!has_mic, |d| d.child(div().text_size(px(12.)).text_color(rgb(FAINT)).child("No microphone in this recording")))
            .when(has_mic, |d| {
                d.child(toggle_row("mic-mute", "Include microphone", !a.mute_mic).on_click(cx.listener(|e, _, _, cx| {
                    e.edit(cx, |p| p.audio.mute_mic = !p.audio.mute_mic)
                })))
                .child(self.slider(Sl::MicVol, "Volume", cx))
                .child(label("VOICE"))
                .child(div().flex().flex_wrap().gap(px(6.)).children(VoicePreset::ALL.into_iter().map(|vp| {
                    let on = VoiceFx_eq(&vp.fx(), &v);
                    chip(SharedString::from(format!("vp-{}", vp.label())), vp.label(), on).on_click(cx.listener(move |e, _, _, cx| {
                        e.edit(cx, |p| {
                            let keep = p.audio.voice;
                            p.audio.voice = kinora_project::VoiceFx { fade_in: keep.fade_in, fade_out: keep.fade_out, ..vp.fx() };
                        })
                    }))
                })))
                .child(toggle_row("v-enh", "Enhance voice", v.enhance).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.audio.voice.enhance = !p.audio.voice.enhance))))
                .child(self.slider(Sl::Noise, "Remove background noise", cx))
                .child(self.slider(Sl::Compress, "Even out volume (compressor)", cx))
                .child(toggle_row("v-rum", "Cut low rumble", v.rumble).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.audio.voice.rumble = !p.audio.voice.rumble))))
                .child(toggle_row("v-dess", "Soften harsh \"s\" sounds", v.deess).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.audio.voice.deess = !p.audio.voice.deess))))
                .child(div().text_size(px(12.5)).text_color(rgb(FG)).child("Equalizer"))
                .child(div().flex().flex_wrap().gap(px(6.)).children(EqPreset::ALL.into_iter().filter(|q| *q != EqPreset::Custom).map(|q| {
                    chip(SharedString::from(format!("veq-{}", q.label())), q.label(), v.eq == q).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.audio.voice.eq = q)))
                })))
                .child(label("SILENCE"))
                .child(
                    button("rm-silence", if busy { "Finding silences…" } else { "Remove silent parts" })
                        .child(icon("scissors", 13., FG))
                        .when(busy, |d| d.opacity(0.6))
                        .on_click(cx.listener(|e, _, _, cx| e.remove_silences(cx))),
                )
                .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("Cuts pauses where nobody talks. Undo brings them back."))
            })
            .child(label("SYSTEM AUDIO"))
            .when(!has_sys, |d| d.child(div().text_size(px(12.)).text_color(rgb(FAINT)).child("No system audio in this recording")))
            .when(has_sys, |d| {
                d.child(toggle_row("sys-mute", "Include system audio", !a.mute_system).on_click(cx.listener(|e, _, _, cx| {
                    e.edit(cx, |p| p.audio.mute_system = !p.audio.mute_system)
                })))
                .child(self.slider(Sl::SysVol, "Volume", cx))
            })
            .child(label("MASTER"))
            .child(self.slider(Sl::Gain, "Gain", cx))
            .child(div().text_size(px(12.5)).text_color(rgb(FG)).child("Loudness"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(Loudness::ALL.into_iter().map(|l| {
                chip(SharedString::from(format!("ld-{}", l.label())), l.label(), v.loudness == l).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.audio.voice.loudness = l)))
            })))
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("You hear these changes in the preview a moment after you make them."))
    }

    fn effects_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sel = match self.sel {
            Sel::Effect(id) => self.project.effects.iter().find(|e| e.id == id).copied(),
            _ => None,
        };
        let content_aspect = (self.lp.meta.screen.width as f64 * self.lp.meta.screen.crop.w)
            / (self.lp.meta.screen.height as f64 * self.lp.meta.screen.crop.h).max(1.0);
        let add = |id: &'static str, title: &'static str, kind: EffectKind, cx: &mut Context<Self>| {
            button(id, title).child(icon("plus", 13., FG)).on_click(cx.listener(move |e, _, _, cx| {
                let t = e.player.position();
                e.add_effect_at(t, kind, cx)
            }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(match sel {
                None => div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child("Hide private things, point attention to one area, or keep the cursor exact during a part. Effects are added at the playhead."))
                    .child(div().flex().flex_wrap().gap(px(6.))
                        .child(add("fx-add-blur", "Blur", EffectKind::Blur, cx))
                        .child(add("fx-add-pix", "Pixelate", EffectKind::Pixelate, cx))
                        .child(add("fx-add-hl", "Highlight", EffectKind::Highlight, cx))
                        .child(add("fx-add-raw", "Raw cursor", EffectKind::RawCursor, cx)))
                    .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(format!("{} effects in this video", self.project.effects.len())))
                    .into_any_element(),
                Some(fxs) => {
                    let id = fxs.id;
                    let r = fxs.rect;
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .child(label("SELECTED EFFECT"))
                        .child(div().flex().flex_wrap().gap(px(6.)).children(EffectKind::ALL.into_iter().map(|k| {
                            chip(SharedString::from(format!("fk-{}", k.label())), k.label(), fxs.kind == k).on_click(cx.listener(move |e, _, _, cx| {
                                e.edit(cx, |p| {
                                    if let Some(x) = p.effects.iter_mut().find(|x| x.id == id) {
                                        x.kind = k;
                                    }
                                })
                            }))
                        })))
                        .when(fxs.kind.has_rect(), |d| {
                            d.child(self.slider(Sl::FxStrength, if fxs.kind == EffectKind::Highlight { "Darkness" } else { "Strength" }, cx))
                                .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child("Drag on the picture to choose the area"))
                                .child(
                                    div()
                                        .id("fxmap")
                                        .relative()
                                        .w_full()
                                        .h(px((288.0 / content_aspect) as f32))
                                        .rounded(px(6.))
                                        .overflow_hidden()
                                        .bg(rgb(BG))
                                        .cursor(CursorStyle::Crosshair)
                                        .when_some(self.thumb.clone(), |d, t| d.child(img(t).size_full().object_fit(ObjectFit::Fill)))
                                        .child(
                                            div()
                                                .absolute()
                                                .left(relative(r.x as f32))
                                                .top(relative(r.y as f32))
                                                .w(relative(r.w as f32))
                                                .h(relative(r.h as f32))
                                                .border_2()
                                                .border_color(rgb(0xffffff))
                                                .bg(rgba(if fxs.kind == EffectKind::Highlight { 0xfacc1533 } else { 0xd9467a55 })),
                                        )
                                        .child(measure(&self.bounds, "fxmap"))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(move |e, ev: &MouseDownEvent, _, cx| {
                                                if let Some((x, y)) = e.map_point("fxmap", ev.position) {
                                                    e.history.push(e.project.clone());
                                                    e.future.clear();
                                                    e.drag = Some(Drag::Rect { id, x, y });
                                                }
                                                cx.notify();
                                            }),
                                        ),
                                )
                        })
                        .when(fxs.kind == EffectKind::RawCursor, |d| {
                            d.child(div().text_size(px(12.)).text_color(rgb(MUTED)).child("During this block the cursor follows your real movement exactly, without smoothing. Useful for dropdown menus and small targets."))
                        })
                        .child(button("fx-del", "Remove effect").child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete_selected(cx))))
                        .into_any_element()
                }
            })
    }

    fn text_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = |s: SharedString| div().text_size(px(11.5)).text_color(rgb(FAINT)).child(s);
        let body: AnyElement = match sel_text(&self.project, self.sel).cloned() {
            None => {
                let n = self.project.texts.iter().filter(|x| !x.caption).count() as i32;
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(crate::rtl_text::tpara("Add a title or a note at the playhead. Drag it on the timeline to change when it shows, and on the picture to move it.")))
                    .child(div().flex().child(button("txt-add", t("Add text")).child(icon("plus", 13., FG)).on_click(cx.listener(|e, _, _, cx| {
                        let t = e.player.position();
                        e.add_text_at(t, cx)
                    }))))
                    .child(muted(tf!("%d texts in this video", n)))
                    .into_any_element()
            }
            Some(it) => {
                let id = it.id;
                let st = it.style;
                let swatches = |key: &'static str, cur: u32, cx: &mut Context<Self>, set: fn(&mut TextStyle, u32)| {
                    div().flex().flex_wrap().gap(px(6.)).children(TEXT_COLORS.iter().map(move |&c| {
                        div()
                            .id(SharedString::from(format!("{key}-{c:06x}")))
                            .size(px(22.))
                            .rounded(px(6.))
                            .bg(rgb(c))
                            .cursor_pointer()
                            .border_2()
                            .border_color(rgb(if cur == c { ZOOM } else { LINE }))
                            .on_click(cx.listener(move |e, _, _, cx| e.edit_text_style(id, cx, |s| set(s, c))))
                    }))
                };
                let mut grid = div().flex().flex_col().gap(px(4.));
                for v in VAlign::ALL {
                    let mut row = div().flex().gap(px(4.));
                    for h in HAlign::ALL {
                        let on = st.halign == h && st.valign == v && (st.x - h.preset_x()).abs() < 0.005 && (st.y - v.preset_y()).abs() < 0.005;
                        row = row.child(
                            div()
                                .id(SharedString::from(format!("tp-{}-{}", h as u8, v as u8)))
                                .w(px(34.))
                                .h(px(22.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .bg(rgb(if on { ZOOM } else { RAISE }))
                                .hover(|s| s.bg(rgb(if on { ZOOM } else { RAISE2 })))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(div().w(px(12.)).h(px(4.)).rounded_full().bg(rgb(if on { 0xffffff } else { MUTED })))
                                .on_click(cx.listener(move |e, _, _, cx| e.edit_text_style(id, cx, |s| s.place(h, v)))),
                        );
                    }
                    grid = grid.child(row);
                }
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .child(label(if it.caption { t("SELECTED CAPTION") } else { t("SELECTED TEXT") }))
                    .child(self.text_area.clone())
                    .child(muted(t("Enter starts a new line. Arabic is written right to left in the video.")))
                    .child(self.slider(Sl::TextSize, "Size", cx))
                    .child(toggle_row("txt-bold", t("Bold"), st.bold).on_click(cx.listener(move |e, _, _, cx| e.edit_text_style(id, cx, |s| s.bold = !s.bold))))
                    .child(label(t("COLOUR")))
                    .child(swatches("tc", st.color, cx, |s, c| s.color = c))
                    .child(toggle_row("txt-box", t("Background box"), st.boxed).on_click(cx.listener(move |e, _, _, cx| e.edit_text_style(id, cx, |s| s.boxed = !s.boxed))))
                    .when(st.boxed, |d| d.child(swatches("tb", st.box_color, cx, |s, c| s.box_color = c)).child(self.slider(Sl::BoxOpacity, "Box opacity", cx)))
                    .child(label(t("POSITION")))
                    .child(grid)
                    .child(muted(t("Or drag the text on the picture.")))
                    .child(toggle_row("txt-fade", t("Fade in and out"), st.fade).on_click(cx.listener(move |e, _, _, cx| e.edit_text_style(id, cx, |s| s.fade = !s.fade))))
                    .when(it.caption, |d| {
                        d.child(button("cap-style-all", t("Use this style for all captions")).on_click(cx.listener(move |e, _, _, cx| {
                            e.edit(cx, |p| {
                                for x in p.texts.iter_mut().filter(|x| x.caption) {
                                    x.style = st;
                                }
                            })
                        })))
                    })
                    .child(button("txt-del", if it.caption { t("Remove caption") } else { t("Remove text") }).child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete_selected(cx))))
                    .into_any_element()
            }
        };
        div().flex().flex_col().gap(px(16.)).child(body).child(div().h(px(1.)).bg(rgb(LINE))).child(self.captions_section(cx))
    }

    fn captions_section(&self, cx: &mut Context<Self>) -> AnyElement {
        if !kinora_captions::enabled() {
            return div()
                .id("cap-setup")
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(rgb(FAINT))
                .hover(|s| s.text_color(rgb(FG)))
                .child(icon("captions", 13., MUTED))
                .child(t("Auto captions — set up…"))
                .on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_captions::PAGE))
                .into_any_element();
        }
        let model = kinora_captions::model();
        let ready = kinora_captions::models::is_ready(&model);
        let has_audio = self.caption_source().is_some();
        let n_caps = self.project.texts.iter().filter(|x| x.caption).count() as i32;
        let lang = self.caption_lang;
        let muted = |s: SharedString| div().text_size(px(11.5)).text_color(rgb(FAINT)).child(s);
        let mut col = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(label(t("AUTO CAPTIONS")))
            .child(div().flex().flex_wrap().gap(px(6.)).children(kinora_captions::Lang::ALL.into_iter().map(|l| {
                chip(SharedString::from(format!("cap-l-{}", l.code())), t(l.label()), lang == l).on_click(cx.listener(move |e, _, _, cx| {
                    e.caption_lang = l;
                    cx.notify();
                }))
            })))
            .child(muted(tf!("Model: %ls", kinora_shell_core::tr(model.name))));
        if let Some(run) = &self.captions {
            let (f, stage) = *run.job.progress.lock();
            col = col
                .child(div().flex().justify_between().text_size(px(12.)).child(div().text_color(rgb(FG)).child(t(stage))).child(div().text_color(rgb(MUTED)).child(format!("{:.0}%", f * 100.0))))
                .child(div().h(px(6.)).rounded_full().bg(rgb(LINE)).child(div().h_full().rounded_full().bg(rgb(ZOOM)).w(relative(f))))
                .child(div().flex().child(button("cap-cancel", t("Cancel")).on_click(cx.listener(|e, _, _, cx| {
                    if let Some(r) = &e.captions {
                        r.job.cancel.store(true, Ordering::Relaxed);
                    }
                    cx.notify();
                }))));
        } else if !has_audio {
            col = col.child(muted(t("This recording has no sound to make captions from.")));
        } else if !ready {
            col = col.child(muted(t("The speech model is not downloaded yet."))).child(div().flex().child(
                button("cap-get-model", t("Download it in Settings…")).on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_captions::PAGE)),
            ));
        } else {
            col = col.child(div().flex().child(
                primary_button("cap-go", if n_caps > 0 { t("Make captions again") } else { t("Make captions") })
                    .child(icon("captions", 13., BG))
                    .on_click(cx.listener(|e, _, _, cx| e.start_captions(cx))),
            ));
            if n_caps > 0 {
                col = col.child(muted(t("Making them again replaces the current captions (Undo brings them back).")));
            }
        }
        if let Some((m, err)) = &self.caption_msg {
            col = col.child(div().text_size(px(12.)).text_color(rgb(if *err { REC } else { OK })).child(crate::rtl_text::para(m.clone())));
        }
        if n_caps > 0 {
            col = col
                .child(muted(tf!("%d captions in this video", n_caps)))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .child(button("cap-reset-style", t("Caption style: reset")).on_click(cx.listener(|e, _, _, cx| {
                            e.edit(cx, |p| {
                                for x in p.texts.iter_mut().filter(|x| x.caption) {
                                    x.style = TextStyle::captions();
                                }
                            })
                        })))
                        .child(button("cap-del-all", t("Delete all captions")).child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| {
                            e.edit(cx, |p| p.texts.retain(|x| !x.caption));
                            if sel_text(&e.project, e.sel).is_none() && matches!(e.sel, Sel::Text(_)) {
                                e.sel = Sel::None;
                            }
                        }))),
                )
                .child(muted(t("Click a caption on the timeline to fix its words or timing.")));
        }
        col.into_any_element()
    }


    fn presets_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(div().flex().flex_wrap().gap(px(6.)).children(self.presets.iter().enumerate().map(|(i, (name, preset))| {
                let preset = preset.clone();
                let n2 = name.clone();
                div()
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .bg(rgb(RAISE))
                    .child(
                        div()
                            .id(SharedString::from(format!("pr-{i}")))
                            .px(px(10.))
                            .py(px(6.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(rgb(FG))
                            .hover(|s| s.bg(rgb(RAISE2)))
                            .rounded(px(8.))
                            .child(crate::rtl_text::v(name.clone()))
                            .on_click(cx.listener(move |e, _, _, cx| {
                                let pr = preset.clone();
                                e.edit(cx, |p| pr.apply(p));
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("prx-{i}")))
                            .px(px(6.))
                            .cursor_pointer()
                            .child(icon("x", 11., MUTED))
                            .on_click(cx.listener(move |e, _, _, cx| {
                                StylePreset::delete_named(&n2);
                                e.presets = StylePreset::list_named();
                                cx.notify();
                            })),
                    )
            })))
            .when(self.presets.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child("Save the current look (background, frame, cursor, camera, zoom, voice) to reuse it with one click.")))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(button("pr-save", "Save as preset").child(icon("plus", 13., FG)).on_click(cx.listener(|e, _, _, cx| {
                        let name = StylePreset::next_name();
                        let _ = StylePreset::from_project(&e.project).save_named(&name);
                        e.presets = StylePreset::list_named();
                        cx.notify();
                    })))
                    .child(button("pr-import", "Import…").on_click(cx.listener(|_, _, _, cx| {
                        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some("Import preset".into()) });
                        cx.spawn(async move |this, cx| {
                            if let Ok(Ok(Some(paths))) = rx.await {
                                if let Some(p) = paths.first() {
                                    if let Ok(pr) = StylePreset::import_from(p) {
                                        let name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(StylePreset::next_name);
                                        let _ = pr.save_named(&name);
                                        let _ = this.update(cx, |e: &mut Editor, cx| {
                                            e.presets = StylePreset::list_named();
                                            e.edit(cx, |p| pr.apply(p));
                                        });
                                    }
                                }
                            }
                        })
                        .detach();
                    })))
                    .child(button("pr-export", "Share…").on_click(cx.listener(|e, _, _, cx| {
                        let preset = StylePreset::from_project(&e.project);
                        let dir = kinora_project::recordings_root();
                        let rx = cx.prompt_for_new_path(&dir, Some("Kinora preset.json"));
                        cx.spawn(async move |_, _| {
                            if let Ok(Ok(Some(path))) = rx.await {
                                let path = if path.extension().is_none() { path.with_extension("json") } else { path };
                                let _ = preset.export_to(&path);
                            }
                        })
                        .detach();
                    }))),
            )
    }

    fn zoom_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let z = self.selected_zoom().copied();
        let zs = self.project.zoom;
        let content_aspect = (self.lp.meta.screen.width as f64 * self.lp.meta.screen.crop.w)
            / (self.lp.meta.screen.height as f64 * self.lp.meta.screen.crop.h).max(1.0);
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(match z {
                None => div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child("Select a zoom on the timeline to edit it, or click the zoom track to add one."))
                    .child(self.slider(Sl::ZoomAmount, "Default zoom level", cx))
                    .into_any_element(),
                Some(z) => {
                    let id = z.id;
                    let manual = matches!(z.mode, ZoomMode::Manual { .. });
                    let follow = z.mode == ZoomMode::Follow;
                    let (fx, fy) = match z.mode {
                        ZoomMode::Manual { x, y } => (x, y),
                        _ => (0.5, 0.5),
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .child(label("SELECTED ZOOM"))
                        .child(self.slider(Sl::ZoomAmount, "Zoom level", cx))
                        .child(div().flex().flex_wrap().gap(px(6.)).child(
                            chip("zm-auto", "Follow clicks", !manual && !follow).on_click(cx.listener(move |e, _, _, cx| {
                                e.edit(cx, |p| {
                                    if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                                        z.mode = ZoomMode::Auto;
                                    }
                                })
                            })),
                        ).child(chip("zm-follow", "Follow cursor", follow).on_click(cx.listener(move |e, _, _, cx| {
                            e.edit(cx, |p| {
                                if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                                    z.mode = ZoomMode::Follow;
                                }
                            })
                        }))).child(chip("zm-man", "Fixed point", manual).on_click(cx.listener(move |e, _, _, cx| {
                            e.edit(cx, |p| {
                                if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                                    if !matches!(z.mode, ZoomMode::Manual { .. }) {
                                        z.mode = ZoomMode::Manual { x: 0.5, y: 0.5 };
                                    }
                                }
                            })
                        }))))
                        .when(follow, |d| d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child("The camera glides along with the cursor for the whole zoom.")))
                        .when(manual, |d| {
                            d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child("Click or drag to choose where to zoom"))
                                .child(
                                    div()
                                        .id("minimap")
                                        .relative()
                                        .w_full()
                                        .h(px((268.0 / content_aspect) as f32))
                                        .rounded(px(6.))
                                        .overflow_hidden()
                                        .bg(rgb(BG))
                                        .cursor(CursorStyle::Crosshair)
                                        .when_some(self.thumb.clone(), |d, t| d.child(img(t).size_full().object_fit(ObjectFit::Fill)))
                                        .child(
                                            div()
                                                .absolute()
                                                .left(relative(fx as f32))
                                                .top(relative(fy as f32))
                                                .ml(px(-8.))
                                                .mt(px(-8.))
                                                .size(px(16.))
                                                .rounded_full()
                                                .border_2()
                                                .border_color(rgb(0xffffff))
                                                .bg(rgba(0x8b6cff99)),
                                        )
                                        .child(measure(&self.bounds, "minimap"))
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(|e, ev: &MouseDownEvent, _, cx| {
                                                e.history.push(e.project.clone());
                                                e.drag = Some(Drag::Focus);
                                                e.set_focus_from(ev.position, cx);
                                            }),
                                        ),
                                )
                        })
                        .child(toggle_row("zm-inst", "Instant (no animation)", z.instant).on_click(cx.listener(move |e, _, _, cx| {
                            e.edit(cx, |p| {
                                if let Some(z) = p.zooms.iter_mut().find(|z| z.id == id) {
                                    z.instant = !z.instant;
                                }
                            })
                        })))
                        .child(button("zm-del", "Remove zoom").child(icon("trash", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.delete_selected(cx))))
                        .into_any_element()
                }
            })
            .child(label("ANIMATION"))
            .child(div().flex().flex_wrap().gap(px(6.)).children(Smoothing::ALL.iter().map(|s| {
                let s = *s;
                chip(SharedString::from(format!("zsm-{}", s.label())), s.label(), zs.smoothing == s)
                    .on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.zoom.smoothing = s)))
            })))
            .child(self.slider(Sl::ZoomBlur, "Motion blur", cx))
            .child(label("AUTO ZOOM"))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(button("zm-regen", "Rebuild from clicks").on_click(cx.listener(|e, _, _, cx| {
                        let (_, clicks) = kinora_motion::to_content_space(&e.lp.events, e.lp.meta.screen.crop);
                        let amount = e.project.zoom.default_amount;
                        let dur = e.lp.meta.duration;
                        e.edit(cx, |p| {
                            let first = p.next_zoom_id();
                            p.zooms = kinora_motion::auto_zoom_segments(&clicks, dur, amount, first);
                        });
                        e.sel = Sel::None;
                    })))
                    .child(button("zm-clear", "Remove all").on_click(cx.listener(|e, _, _, cx| {
                        e.edit(cx, |p| p.zooms.clear());
                        e.sel = Sel::None;
                    }))),
            )
    }

    fn export_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let es = self.project.export;
        let (w, h) = kinora_render::output_size(&self.lp.meta, self.project.aspect, es.resolution);
        let row = |title: &'static str| div().flex().items_center().justify_between().gap(px(10.)).child(div().flex_none().text_size(px(12.5)).text_color(rgb(MUTED)).child(t(title)));
        let body: AnyElement = match &self.export {
            Some(ex) => {
                let (done, total, stage) = *ex.progress.lock();
                let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
                let result = ex.result.lock().clone();
                match result {
                    None => div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(div().flex().justify_between().text_size(px(12.5)).child(div().text_color(rgb(FG)).child(stage)).child(div().text_color(rgb(MUTED)).child(format!("{:.0}%", frac * 100.0))))
                        .child(div().h(px(6.)).rounded_full().bg(rgb(LINE)).child(div().h_full().rounded_full().bg(rgb(ZOOM)).w(relative(frac))))
                        .child(button("ex-cancel", "Cancel").on_click(cx.listener(|e, _, _, cx| {
                            if let Some(ex) = &e.export {
                                ex.cancel.store(true, Ordering::Relaxed);
                            }
                            cx.notify();
                        })))
                        .into_any_element(),
                    Some(Ok(path)) => {
                        let (p1, p2) = (path.clone(), path.clone());
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(div().flex().items_center().gap(px(8.)).child(icon("check", 16., OK)).child(div().text_size(px(13.)).text_color(rgb(FG)).child("Export finished")))
                            .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(path.display().to_string()))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(primary_button("ex-open", "Open video").on_click(move |_, _, cx| cx.open_with_system(&p1)))
                                    .child(button("ex-reveal", "Show in folder").on_click(move |_, _, _cx| { let _ = kinora_shell_core::util::reveal(&p2); }))
                                    .child({
                                        let p3 = path.clone();
                                        button("ex-copy", if self.copied { "Copied" } else { "Copy" })
                                            .child(icon(if self.copied { "check" } else { "copy" }, 13., FG))
                                            .on_click(cx.listener(move |e, _, _, cx| {
                                                e.copied = kinora_capture::copy_file_to_clipboard(&p3).is_ok();
                                                cx.notify();
                                            }))
                                    })
                                    .child(button("ex-again", "Done").on_click(cx.listener(|e, _, _, cx| {
                                        e.copied = false;
                                        e.export = None;
                                        e.export_open = false;
                                        cx.notify();
                                    }))),
                            )
                            .into_any_element()
                    }
                    Some(Err(err)) => div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .child(div().text_size(px(13.)).text_color(rgb(0xffb4a8)).child(if err == "cancelled" { "Export cancelled".to_string() } else { format!("Export failed: {err}") }))
                        .child(button("ex-back", "Back").on_click(cx.listener(|e, _, _, cx| {
                            e.export = None;
                            cx.notify();
                        })))
                        .into_any_element(),
                }
            }
            None => div()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(row("Format").child(div().flex().gap(px(4.)).children([(ExportFormat::Mp4, "MP4"), (ExportFormat::Gif, "GIF")].into_iter().map(|(f, n)| {
                    chip(SharedString::from(format!("ef-{n}")), n, es.format == f).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.export.format = f)))
                }))))
                .child(row("Resolution").child(div().flex().gap(px(4.)).children([720u32, 1080, 1440, 2160].into_iter().map(|r| {
                    let n = if r == 2160 { "4K".to_string() } else { format!("{r}p") };
                    chip(SharedString::from(format!("er-{r}")), n, es.resolution == r).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.export.resolution = r)))
                }))))
                .child(row("Frame rate").child(div().flex().gap(px(4.)).children([30u32, 60].into_iter().map(|f| {
                    chip(SharedString::from(format!("efps-{f}")), format!("{f} fps"), es.fps == f).on_click(cx.listener(move |e, _, _, cx| e.edit(cx, |p| p.export.fps = f)))
                }))))
                .when(es.format == ExportFormat::Mp4, |d| {
                    let rate = es.rate;
                    let presets = [RateMode::Original, RateMode::High, RateMode::Medium, RateMode::Small];
                    let is_b = matches!(rate, RateMode::Bitrate { .. });
                    let is_s = matches!(rate, RateMode::TargetSize { .. });
                    let audio_bps = if self.lp.meta.mic.is_some() || self.lp.meta.system_audio.is_some() { 192_000 } else { 0 };
                    let est = rate.estimate_bytes(w, h, es.fps, self.duration(), audio_bps);
                    let exact = is_b || is_s;
                    d.child(row("Quality").child(
                        div().flex().flex_wrap().justify_end().gap(px(4.)).children(presets.into_iter().map(|m| {
                            chip(SharedString::from(format!("eq-{}", m.label())), t(m.label()), rate == m).on_click(cx.listener(move |e, _, _, cx| e.set_rate(m, true, cx)))
                        }))
                        .child(chip("eq-bitrate", t("Custom bitrate"), is_b).on_click(cx.listener(|e, _, _, cx| {
                            let v = parse_pos(e.rate_mbps.read(cx).text()).unwrap_or(8.0);
                            e.set_rate(RateMode::Bitrate { mbps: v }, true, cx)
                        })))
                        .child(chip("eq-size", t("Target size"), is_s).on_click(cx.listener(|e, _, _, cx| {
                            let v = parse_pos(e.rate_mb.read(cx).text()).unwrap_or(50.0);
                            e.set_rate(RateMode::TargetSize { mb: v }, true, cx)
                        }))),
                    ))
                    .when(is_b, |d| d.child(row("Video bitrate (Mbps)").child(div().w(px(110.)).child(self.rate_mbps.clone()))))
                    .when(is_s, |d| d.child(row("File size (MB)").child(div().w(px(110.)).child(self.rate_mb.clone()))))
                    .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(if exact {
                        tf!("Expected size: about %ls", fmt_size(est))
                    } else {
                        tf!("Estimated size: about %ls (depends on the picture)", fmt_size(est))
                    }))
                })
                .when(self.project.texts.iter().any(|x| x.caption), |d| {
                    d.child(toggle_row("ex-burn", t("Show captions in the video"), es.burn_captions).on_click(cx.listener(|e, _, _, cx| e.edit(cx, |p| p.export.burn_captions = !p.export.burn_captions))))
                        .when(es.format == ExportFormat::Mp4, |d| {
                            d.child(toggle_row("ex-srt", t("Also save subtitles (.srt and .vtt) next to the video"), es.subtitle_files).on_click(cx.listener(|e, _, _, cx| {
                                e.edit(cx, |p| p.export.subtitle_files = !p.export.subtitle_files)
                            })))
                        })
                })
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .text_size(px(11.5))
                        .text_color(rgb(MUTED))
                        .pt(px(4.))
                        .border_t_1()
                        .border_color(rgb(LINE))
                        .child(format!("{w}×{h} · {} · encoder {}", fmt_clock(self.duration()), h264_encoder_label()))
                        .child(if es.format == ExportFormat::Gif { "GIF 15 fps" } else { "H.264 + AAC" }),
                )
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .justify_end()
                        .child(button("ex-close", "Close").on_click(cx.listener(|e, _, _, cx| {
                            e.export_open = false;
                            cx.notify();
                        })))
                        .child(primary_button("ex-go", "Export video").child(icon("export", 13., BG)).on_click(cx.listener(|e, _, _, cx| e.start_export(cx)))),
                )
                .into_any_element(),
        };
        div()
            .id("export-overlay")
            .absolute()
            .inset_0()
            .bg(rgba(0x07070acc))
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            .child(
                div()
                    .w(px(460.))
                    .p(px(20.))
                    .rounded(px(16.))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(LINE))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child("Export"))
                    .child(body),
            )
    }
}

fn h264_encoder_label() -> String {
    // the probe runs at startup; avoid blocking the UI if it has not finished
    static LABEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    LABEL.get_or_init(|| kinora_project::h264_encoder().0.replace("h264_", "").to_uppercase()).clone()
}

impl Render for Editor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("editor")
            .key_context("Editor")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .on_action(cx.listener(|e, _: &TogglePlay, _, cx| {
                e.player.toggle();
                cx.notify();
            }))
            .on_action(cx.listener(|e, _: &Split, _, cx| e.split(cx)))
            .on_action(cx.listener(|e, _: &DeleteSelected, _, cx| e.delete_selected(cx)))
            .on_action(cx.listener(|e, _: &AddZoom, _, cx| e.add_zoom_at(e.player.position(), cx)))
            .on_action(cx.listener(|e, _: &Undo, _, cx| e.undo(cx)))
            .on_action(cx.listener(|e, _: &Redo, _, cx| e.redo(cx)))
            .on_action(cx.listener(|e, _: &StepBack, _, cx| {
                let t = (e.player.position() - 1.0 / 30.0).max(0.0);
                e.player.seek(t);
                cx.notify();
            }))
            .on_action(cx.listener(|e, _: &StepForward, _, cx| {
                let t = (e.player.position() + 1.0 / 30.0).min(e.duration());
                e.player.seek(t);
                cx.notify();
            }))
            .on_action(cx.listener(|e, _: &CloseOverlay, _, cx| {
                if e.export.as_ref().map(|x| x.running).unwrap_or(false) {
                    return;
                }
                if e.export_open {
                    e.export_open = false;
                    e.export = None;
                } else {
                    e.sel = Sel::None;
                }
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|e, ev: &MouseMoveEvent, _, cx| e.on_move(ev, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|e, _: &MouseUpEvent, _, cx| {
                    if e.drag.take().is_some() {
                        e.dirty_save = true;
                        cx.notify();
                    }
                }),
            )
            .child(self.top_bar(cx))
            .child(div().flex_1().min_h_0().flex().child(self.preview(cx)).child(self.inspector(cx)))
            .child(self.timeline(cx))
            .when(self.export_open, |d| d.child(self.export_dialog(cx)))
    }
}


#[allow(non_snake_case)]
fn VoiceFx_eq(a: &kinora_project::VoiceFx, b: &kinora_project::VoiceFx) -> bool {
    kinora_project::VoiceFx { fade_in: 0.0, fade_out: 0.0, ..*a } == kinora_project::VoiceFx { fade_in: 0.0, fade_out: 0.0, ..*b }
}
