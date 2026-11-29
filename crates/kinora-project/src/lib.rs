//! Data model for Kinora recordings and projects.
//!
//! A recording folder contains:
//! - `recording.json`  — immutable facts about what was captured ([`RecordingMeta`])
//! - `events.json`     — cursor / click / key stream ([`InputEvents`])
//! - `project.json`    — everything the user can edit ([`ProjectConfig`])
//! - media files (`screen.mp4`, `camera.mp4`, `mic.wav`, `system.wav`, `cursors/*.png`)

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub mod timeline;
pub use timeline::*;
pub mod audiofx;
pub use audiofx::*;
pub mod audio_project;
pub use audio_project::*;
pub mod tools;
pub mod text;
pub use text::*;
pub mod encode;
pub use encode::RateMode;
pub mod compress;
pub mod captions;
pub mod inputfx;
pub use inputfx::*;

pub const RECORDING_FILE: &str = "recording.json";
pub const EVENTS_FILE: &str = "events.json";
pub const PROJECT_FILE: &str = "project.json";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct RectF {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl RectF {
    pub const UNIT: RectF = RectF { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };
}

// ---------------------------------------------------------------- recording

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenMeta {
    pub file: String,
    /// Encoded video size in pixels.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Region of the video that is the actual content (area / window mode), normalized 0..1.
    pub crop: RectF,
    /// Display scale factor at record time (1.0 = 96 dpi).
    pub scale: f64,
    /// JSON array with the real capture time of each encoded frame (the file itself is CFR).
    #[serde(default)]
    pub times_file: Option<String>,
}

impl ScreenMeta {
    /// Load per-frame times, if present.
    pub fn load_times(&self, dir: &ProjectDir) -> Option<Vec<f64>> {
        let f = self.times_file.as_ref()?;
        read_json(&dir.file(f)).ok()
    }
}

/// Maps real (source) time to the index of the encoded frame to show.
#[derive(Debug, Clone)]
pub struct FrameIndex {
    times: Option<Vec<f64>>,
    fps: f64,
}

impl FrameIndex {
    pub fn new(times: Option<Vec<f64>>, fps: f64) -> Self {
        Self { times: times.filter(|t| !t.is_empty()), fps }
    }
    pub fn frame_at(&self, t: f64) -> u64 {
        match &self.times {
            Some(ts) => ts.partition_point(|x| *x <= t + 1e-6).saturating_sub(1) as u64,
            None => (t.max(0.0) * self.fps).floor() as u64,
        }
    }
    /// Timestamp of frame `i` inside the encoded (CFR) file.
    pub fn file_time(&self, i: u64) -> f64 {
        i as f64 / self.fps
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraMeta {
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Seconds after screen t=0 at which camera t=0 happens.
    pub offset: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioMeta {
    pub file: String,
    /// Seconds after screen t=0 at which the first audio sample was captured.
    pub offset: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingMeta {
    pub version: u32,
    pub app_version: String,
    pub created_unix: u64,
    pub platform: String,
    pub screen: ScreenMeta,
    pub camera: Option<CameraMeta>,
    pub mic: Option<AudioMeta>,
    pub system_audio: Option<AudioMeta>,
    pub duration: f64,
    /// Paused intervals in screen time (seconds). These become cuts in the default project.
    pub pauses: Vec<(f64, f64)>,
}

// ---------------------------------------------------------------- events

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct MoveEvent {
    pub t: f64,
    /// Position normalized to the full video frame (may be outside 0..1).
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    /// Side button "back" (XBUTTON1).
    X1,
    /// Side button "forward" (XBUTTON2).
    X2,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ClickEvent {
    pub t: f64,
    pub x: f64,
    pub y: f64,
    pub button: MouseButton,
    pub down: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyEvent {
    pub t: f64,
    /// Human label like "Ctrl + Shift + P".
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorShapeEvent {
    pub t: f64,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorImage {
    pub id: String,
    pub file: String,
    pub width: u32,
    pub height: u32,
    pub hotspot_x: f64,
    pub hotspot_y: f64,
    /// Known system shape ("arrow", "hand", "ibeam", ...) — lets the renderer swap in a crisp vector cursor.
    pub kind: Option<String>,
    /// Pixels-per-logical-pixel of the captured bitmap (cursor size on screen = width / scale * display scale).
    pub scale: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct InputEvents {
    #[serde(default)]
    pub moves: Vec<MoveEvent>,
    /// Button downs and ups of every mouse button.
    #[serde(default)]
    pub clicks: Vec<ClickEvent>,
    /// Keyboard shortcuts only — plain typing is never recorded.
    #[serde(default)]
    pub keys: Vec<KeyEvent>,
    #[serde(default)]
    pub shapes: Vec<CursorShapeEvent>,
    #[serde(default)]
    pub images: Vec<CursorImage>,
    /// Mouse-wheel ticks (none in recordings made before Kinora recorded them).
    #[serde(default)]
    pub wheels: Vec<WheelEvent>,
}

// ---------------------------------------------------------------- project

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Aspect {
    #[default]
    Auto,
    Wide,     // 16:9
    Vertical, // 9:16
    Square,   // 1:1
    Classic,  // 4:3
    Portrait, // 3:4
}

impl Aspect {
    pub const ALL: [Aspect; 6] = [
        Aspect::Auto,
        Aspect::Wide,
        Aspect::Vertical,
        Aspect::Square,
        Aspect::Classic,
        Aspect::Portrait,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Aspect::Auto => "Auto",
            Aspect::Wide => "16:9",
            Aspect::Vertical => "9:16",
            Aspect::Square => "1:1",
            Aspect::Classic => "4:3",
            Aspect::Portrait => "3:4",
        }
    }
    /// width / height. `content` is the content's own aspect, used for Auto.
    pub fn ratio(self, content: f64) -> f64 {
        match self {
            Aspect::Auto => content,
            Aspect::Wide => 16.0 / 9.0,
            Aspect::Vertical => 9.0 / 16.0,
            Aspect::Square => 1.0,
            Aspect::Classic => 4.0 / 3.0,
            Aspect::Portrait => 3.0 / 4.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BackgroundKind {
    Gradient { from: u32, to: u32, angle: f32 },
    Solid { color: u32 },
}

pub const GRADIENT_PRESETS: [(u32, u32, f32); 8] = [
    (0xFF8A5C, 0x7A3CFF, 135.0),
    (0x1FA2FF, 0x12D8A0, 135.0),
    (0xF7D06B, 0xF0716A, 135.0),
    (0x2B2152, 0x0D0B15, 160.0),
    (0xD9D4FF, 0xFFD9EC, 135.0),
    (0x0F2027, 0x2C5364, 135.0),
    (0xFF5F6D, 0xFFC371, 135.0),
    (0x434343, 0x000000, 180.0),
];

pub const SOLID_PRESETS: [u32; 6] = [0x111115, 0xF5F4F7, 0x1E3A8A, 0x0F766E, 0x7C2D12, 0xFFFFFF];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Background {
    pub kind: BackgroundKind,
    /// Padding as fraction of the shorter output side (0 .. 0.25).
    pub padding: f32,
    /// Corner radius as fraction of the shorter output side.
    pub radius: f32,
    /// Shadow strength 0..1.
    pub shadow: f32,
}

impl Default for Background {
    fn default() -> Self {
        let (from, to, angle) = GRADIENT_PRESETS[0];
        Self {
            kind: BackgroundKind::Gradient { from, to, angle },
            padding: 0.07,
            radius: 0.018,
            shadow: 0.6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Smoothing {
    None,
    Rapid,
    #[default]
    Medium,
    Smooth,
}

impl Smoothing {
    pub const ALL: [Smoothing; 4] = [Smoothing::Rapid, Smoothing::Medium, Smoothing::Smooth, Smoothing::None];
    pub fn label(self) -> &'static str {
        match self {
            Smoothing::None => "None",
            Smoothing::Rapid => "Rapid",
            Smoothing::Medium => "Medium",
            Smoothing::Smooth => "Smooth",
        }
    }
    /// (tension k, friction c, mass m)
    pub fn spring(self) -> Option<(f64, f64, f64)> {
        match self {
            Smoothing::None => None,
            Smoothing::Rapid => Some((420.0, 36.0, 1.0)),
            Smoothing::Medium => Some((200.0, 26.0, 1.0)),
            Smoothing::Smooth => Some((120.0, 21.0, 1.0)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CursorSettings {
    pub hidden: bool,
    /// Multiplier over the natural on-screen size.
    pub size: f32,
    pub smoothing: Smoothing,
    pub hide_when_idle: bool,
    pub click_effect: bool,
    /// Prefer crisp vector cursors for known shapes.
    pub vector_cursors: bool,
    pub motion_blur: f32,
    /// Play a soft click sound on every mouse click.
    #[serde(default)]
    pub click_sound: bool,
    #[serde(default = "d_click_volume")]
    pub click_volume: f32,
}

fn d_click_volume() -> f32 {
    0.6
}
fn d_true() -> bool {
    true
}

impl Default for CursorSettings {
    fn default() -> Self {
        Self {
            hidden: false,
            size: 1.4,
            smoothing: Smoothing::Medium,
            hide_when_idle: true,
            click_effect: true,
            vector_cursors: true,
            motion_blur: 0.4,
            click_sound: false,
            click_volume: 0.6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];
    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => "Top left",
            Corner::TopRight => "Top right",
            Corner::BottomLeft => "Bottom left",
            Corner::BottomRight => "Bottom right",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraSettings {
    pub hidden: bool,
    pub corner: Corner,
    /// Diameter as fraction of the output's shorter side.
    pub size: f32,
    /// 0 = square corners, 1 = circle.
    pub roundness: f32,
    pub mirror: bool,
    /// Camera scale when fully zoomed in (1 = no shrink).
    pub zoom_scale: f32,
    pub shadow: f32,
    /// Move the bubble out of the way when the cursor goes under it.
    #[serde(default = "d_true")]
    pub smart_framing: bool,
}

impl Default for CameraSettings {
    fn default() -> Self {
        Self {
            hidden: false,
            corner: Corner::BottomRight,
            size: 0.26,
            roundness: 1.0,
            mirror: true,
            zoom_scale: 0.7,
            shadow: 0.5,
            smart_framing: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ZoomMode {
    /// Follows clicks / cursor.
    Auto,
    /// Fixed focus point in content coordinates.
    Manual { x: f64, y: f64 },
    /// Glide: the view keeps following the cursor.
    Follow,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ZoomSegment {
    pub id: u64,
    /// Source time, seconds.
    pub start: f64,
    pub end: f64,
    pub amount: f64,
    pub mode: ZoomMode,
    pub instant: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayoutKind {
    /// Webcam fills the frame.
    CameraOnly,
    /// Webcam hidden.
    ScreenOnly,
    /// Screen and webcam next to each other.
    SideBySide,
}

impl LayoutKind {
    pub const ALL: [LayoutKind; 3] = [LayoutKind::CameraOnly, LayoutKind::SideBySide, LayoutKind::ScreenOnly];
    pub fn label(self) -> &'static str {
        match self {
            LayoutKind::CameraOnly => "Camera only",
            LayoutKind::ScreenOnly => "Screen only",
            LayoutKind::SideBySide => "Side by side",
        }
    }
    /// Layouts that need the camera decoded even when the bubble is hidden.
    pub fn shows_camera(self) -> bool {
        matches!(self, LayoutKind::CameraOnly | LayoutKind::SideBySide)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LayoutSegment {
    pub id: u64,
    /// Source time, seconds.
    pub start: f64,
    pub end: f64,
    pub kind: LayoutKind,
}

/// Eased layout transition weights at a point in time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LayoutWeights {
    pub camera: f64,
    pub screen: f64,
    pub side: f64,
}

/// Transition weights at source time t, eased.
pub fn layout_weights(layouts: &[LayoutSegment], t: f64) -> LayoutWeights {
    const RAMP: f64 = 0.4;
    let ease = |x: f64| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    let mut out = LayoutWeights::default();
    for l in layouts {
        let w = ease((t - l.start + RAMP / 2.0) / RAMP).min(ease((l.end - t + RAMP / 2.0) / RAMP));
        match l.kind {
            LayoutKind::CameraOnly => out.camera = out.camera.max(w),
            LayoutKind::ScreenOnly => out.screen = out.screen.max(w),
            LayoutKind::SideBySide => out.side = out.side.max(w),
        }
    }
    out
}

// ---------------------------------------------------------------- effects (masks, highlight...)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EffectKind {
    /// Blur a region (passwords, emails...).
    Blur,
    /// Pixelate a region.
    Pixelate,
    /// Dim everything except a region.
    Highlight,
    /// Show the raw cursor (no smoothing) — for menus and precise work.
    RawCursor,
}

impl EffectKind {
    pub const ALL: [EffectKind; 4] = [EffectKind::Blur, EffectKind::Pixelate, EffectKind::Highlight, EffectKind::RawCursor];
    pub fn label(self) -> &'static str {
        match self {
            EffectKind::Blur => "Blur",
            EffectKind::Pixelate => "Pixelate",
            EffectKind::Highlight => "Highlight",
            EffectKind::RawCursor => "Raw cursor",
        }
    }
    pub fn has_rect(self) -> bool {
        !matches!(self, EffectKind::RawCursor)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EffectSegment {
    pub id: u64,
    /// Source time, seconds.
    pub start: f64,
    pub end: f64,
    pub kind: EffectKind,
    /// Region in content coordinates (0..1 of the captured area).
    pub rect: RectF,
    /// Blur radius / pixel size / dim amount, 0..1.
    pub strength: f32,
}

impl EffectSegment {
    /// 0..1 fade at the segment edges.
    pub fn weight(&self, t: f64) -> f32 {
        const F: f64 = 0.2;
        let a = ((t - self.start) / F).clamp(0.0, 1.0);
        let b = ((self.end - t) / F).clamp(0.0, 1.0);
        a.min(b) as f32
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ZoomSettings {
    pub smoothing: Smoothing,
    pub default_amount: f64,
    pub motion_blur: f32,
}

impl Default for ZoomSettings {
    fn default() -> Self {
        Self { smoothing: Smoothing::Medium, default_amount: 1.8, motion_blur: 0.5 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct KeystrokeSettings {
    pub enabled: bool,
    pub size: f32,
    /// Where the shortcut keycaps sit in the frame.
    #[serde(default)]
    pub position: KeyPosition,
    #[serde(default)]
    pub theme: KeyTheme,
}

impl Default for KeystrokeSettings {
    fn default() -> Self {
        Self { enabled: true, size: 1.0, position: KeyPosition::BottomCenter, theme: KeyTheme::Dark }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AudioSettings {
    pub mic_volume: f32,
    pub system_volume: f32,
    pub mute_mic: bool,
    pub mute_system: bool,
    pub noise_reduction: bool,
    /// Voice processing for the microphone track.
    #[serde(default)]
    pub voice: VoiceFx,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self { mic_volume: 1.0, system_volume: 0.8, mute_mic: false, mute_system: false, noise_reduction: true, voice: VoiceFx::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ExportFormat {
    #[default]
    Mp4,
    Gif,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ExportQuality {
    Web,
    Social,
    #[default]
    Studio,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ExportSettings {
    pub format: ExportFormat,
    /// Output height for landscape (shorter side), e.g. 720, 1080, 2160.
    pub resolution: u32,
    pub fps: u32,
    pub quality: ExportQuality,
    /// Bitrate / quality choice of the export panel (old projects: the last choice made).
    #[serde(default = "RateMode::last")]
    pub rate: RateMode,
    /// Draw caption text items into the video.
    #[serde(default = "d_true")]
    pub burn_captions: bool,
    /// Also write `.srt` and `.vtt` next to the video when the project has captions.
    #[serde(default = "d_true")]
    pub subtitle_files: bool,
}

impl Default for ExportSettings {
    fn default() -> Self {
        Self {
            format: ExportFormat::Mp4,
            resolution: 1080,
            fps: 60,
            quality: ExportQuality::Studio,
            rate: RateMode::Original,
            burn_captions: true,
            subtitle_files: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectConfig {
    pub version: u32,
    pub name: String,
    pub aspect: Aspect,
    pub background: Background,
    pub cursor: CursorSettings,
    pub camera: CameraSettings,
    pub zoom: ZoomSettings,
    pub zooms: Vec<ZoomSegment>,
    #[serde(default)]
    pub layouts: Vec<LayoutSegment>,
    #[serde(default)]
    pub effects: Vec<EffectSegment>,
    /// Text overlays and captions.
    #[serde(default)]
    pub texts: Vec<TextItem>,
    pub clips: Vec<Clip>,
    pub keystrokes: KeystrokeSettings,
    /// Click ripple / mouse graphic look (on / off: `cursor.click_effect`).
    #[serde(default)]
    pub clicks: ClickSettings,
    /// Mouse-wheel badge.
    #[serde(default)]
    pub scroll: ScrollSettings,
    pub audio: AudioSettings,
    pub export: ExportSettings,
}

impl ProjectConfig {
    pub fn new_for(meta: &RecordingMeta, name: String) -> Self {
        let mut p = Self {
            version: 1,
            name,
            aspect: Aspect::Auto,
            background: Background::default(),
            cursor: CursorSettings::default(),
            camera: CameraSettings::default(),
            zoom: ZoomSettings::default(),
            zooms: vec![],
            layouts: vec![],
            effects: vec![],
            texts: vec![],
            clips: clips_without_pauses(meta.duration, &meta.pauses),
            keystrokes: KeystrokeSettings::default(),
            clicks: ClickSettings::default(),
            scroll: ScrollSettings::default(),
            audio: AudioSettings::default(),
            export: ExportSettings::default(),
        };
        if let Some(s) = StylePreset::load_default() {
            s.apply(&mut p);
        }
        p.export.rate = RateMode::last();
        p
    }

    pub fn next_text_id(&self) -> u64 {
        self.texts.iter().map(|z| z.id).max().unwrap_or(0) + 1
    }

    pub fn next_zoom_id(&self) -> u64 {
        self.zooms.iter().map(|z| z.id).max().unwrap_or(0) + 1
    }

    pub fn next_layout_id(&self) -> u64 {
        self.layouts.iter().map(|z| z.id).max().unwrap_or(0) + 1
    }

    pub fn next_effect_id(&self) -> u64 {
        self.effects.iter().map(|z| z.id).max().unwrap_or(0) + 1
    }
}

// ---------------------------------------------------------------- style preset

/// The "look" of a project, reusable across recordings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StylePreset {
    pub aspect: Aspect,
    pub background: Background,
    pub cursor: CursorSettings,
    pub camera: CameraSettings,
    pub zoom: ZoomSettings,
    pub keystrokes: KeystrokeSettings,
    pub export: ExportSettings,
    #[serde(default)]
    pub voice: Option<VoiceFx>,
    #[serde(default)]
    pub clicks: Option<ClickSettings>,
    #[serde(default)]
    pub scroll: Option<ScrollSettings>,
}

/// Per-user config folder (%APPDATA%\Kinora or ~/Library/Application Support/Kinora).
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Kinora")
}

impl StylePreset {
    pub fn from_project(p: &ProjectConfig) -> Self {
        Self {
            aspect: p.aspect,
            background: p.background,
            cursor: p.cursor,
            camera: p.camera,
            zoom: p.zoom,
            keystrokes: p.keystrokes,
            export: p.export,
            voice: Some(p.audio.voice),
            clicks: Some(p.clicks),
            scroll: Some(p.scroll),
        }
    }
    pub fn apply(&self, p: &mut ProjectConfig) {
        p.aspect = self.aspect;
        p.background = self.background;
        p.cursor = self.cursor;
        p.camera = CameraSettings { hidden: p.camera.hidden, ..self.camera };
        p.zoom = self.zoom;
        p.keystrokes = self.keystrokes;
        p.export = self.export;
        if let Some(v) = self.voice {
            p.audio.voice = v;
        }
        if let Some(c) = self.clicks {
            p.clicks = c;
        }
        if let Some(s) = self.scroll {
            p.scroll = s;
        }
    }
    pub fn load_default() -> Option<Self> {
        read_json(&config_dir().join("style.json")).ok()
    }
    pub fn save_default(&self) -> Result<()> {
        std::fs::create_dir_all(config_dir())?;
        write_json(&config_dir().join("style.json"), self)
    }

    fn presets_dir() -> PathBuf {
        config_dir().join("presets")
    }

    /// Named presets saved by the user, sorted by name.
    pub fn list_named() -> Vec<(String, StylePreset)> {
        let mut v: Vec<(String, StylePreset)> = std::fs::read_dir(Self::presets_dir())
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().map(|x| x == "json").unwrap_or(false))
            .filter_map(|e| {
                let name = e.path().file_stem()?.to_string_lossy().to_string();
                Some((name, read_json(&e.path()).ok()?))
            })
            .collect();
        v.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        v
    }

    pub fn save_named(&self, name: &str) -> Result<PathBuf> {
        let clean: String = name.chars().filter(|c| !"\\/:*?\"<>|".contains(*c)).collect();
        let clean = clean.trim();
        let clean = if clean.is_empty() { "Preset" } else { clean };
        std::fs::create_dir_all(Self::presets_dir())?;
        let p = Self::presets_dir().join(format!("{clean}.json"));
        write_json(&p, self)?;
        Ok(p)
    }

    pub fn delete_named(name: &str) {
        let _ = std::fs::remove_file(Self::presets_dir().join(format!("{name}.json")));
    }

    /// Next free "Preset N" name.
    pub fn next_name() -> String {
        let have: Vec<String> = Self::list_named().into_iter().map(|x| x.0).collect();
        (1..).map(|i| format!("Preset {i}")).find(|n| !have.contains(n)).unwrap()
    }

    pub fn export_to(&self, path: &Path) -> Result<()> {
        write_json(path, self)
    }

    pub fn import_from(path: &Path) -> Result<StylePreset> {
        read_json(path)
    }
}

// ---------------------------------------------------------------- folder

/// A recording folder on disk.
#[derive(Debug, Clone)]
pub struct ProjectDir {
    pub path: PathBuf,
}

impl ProjectDir {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
    pub fn read_meta(&self) -> Result<RecordingMeta> {
        read_json(&self.file(RECORDING_FILE))
    }
    pub fn write_meta(&self, m: &RecordingMeta) -> Result<()> {
        write_json(&self.file(RECORDING_FILE), m)
    }
    pub fn read_events(&self) -> Result<InputEvents> {
        let p = self.file(EVENTS_FILE);
        if !p.exists() {
            return Ok(InputEvents::default());
        }
        read_json(&p)
    }
    pub fn write_events(&self, e: &InputEvents) -> Result<()> {
        write_json(&self.file(EVENTS_FILE), e)
    }
    pub fn read_project(&self) -> Result<ProjectConfig> {
        read_json(&self.file(PROJECT_FILE))
    }
    pub fn write_project(&self, p: &ProjectConfig) -> Result<()> {
        write_json(&self.file(PROJECT_FILE), p)
    }
    pub fn name(&self) -> String {
        self.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    }
}

pub fn read_json<T: for<'de> Deserialize<'de>>(p: &Path) -> Result<T> {
    let s = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
    serde_json::from_str(&s).with_context(|| format!("parsing {}", p.display()))
}

pub fn write_json<T: Serialize>(p: &Path, v: &T) -> Result<()> {
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(v)?)?;
    std::fs::rename(&tmp, p)?;
    Ok(())
}

static VIDEOS_DIR_PROVIDER: std::sync::OnceLock<fn() -> Option<PathBuf>> = std::sync::OnceLock::new();

/// Let the app supply the user's chosen videos folder (read live on every call; `None` = the
/// default). Set once at startup.
pub fn set_videos_dir_provider(f: fn() -> Option<PathBuf>) {
    let _ = VIDEOS_DIR_PROVIDER.set(f);
}

/// Folder for recordings, exports and compressed videos: the user's choice, else
/// [`default_recordings_root`].
pub fn recordings_root() -> PathBuf {
    VIDEOS_DIR_PROVIDER.get().and_then(|f| f()).unwrap_or_else(default_recordings_root)
}

/// Default folder for recordings: ~/Videos/Kinora
pub fn default_recordings_root() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let videos = if cfg!(target_os = "macos") { home.join("Movies") } else { home.join("Videos") };
    videos.join("Kinora")
}

/// List recording folders, newest first.
pub fn list_recordings() -> Vec<ProjectDir> {
    // The chosen folder and the default one: recordings made before the user changed the
    // folder stay listed.
    let mut roots = vec![recordings_root()];
    let def = default_recordings_root();
    if !roots.iter().any(|r| r.as_os_str().eq_ignore_ascii_case(def.as_os_str())) {
        roots.push(def);
    }
    let mut v: Vec<(std::time::SystemTime, ProjectDir)> = roots
        .iter()
        .flat_map(|root| std::fs::read_dir(root).into_iter().flatten().flatten())
        .filter(|e| e.path().join(RECORDING_FILE).exists() || e.path().join(AUDIO_FILE).exists())
        .map(|e| {
            let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
            (t, ProjectDir::new(e.path()))
        })
        .collect();
    v.sort_by(|a, b| b.0.cmp(&a.0));
    v.into_iter().map(|x| x.1).collect()
}

// ---------------------------------------------------------------- external tools

/// Locate an external tool (ffmpeg / ffprobe); see [`tools`] for the search order. Falls back to
/// the bare executable name (resolved by the OS against the process PATH) when nothing is found.
pub fn tool_path(name: &str) -> PathBuf {
    tools::locate(name).unwrap_or_else(|| PathBuf::from(tools::exe_name(name)))
}

/// A `Command` for an external tool that never flashes a console window.
pub fn tool_command(name: &str) -> std::process::Command {
    #[allow(unused_mut)]
    let mut c = std::process::Command::new(tool_path(name));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// Best available H.264 encoder for ffmpeg, probed once: (codec, extra args).
pub fn h264_encoder() -> &'static (String, Vec<String>) {
    static ENC: std::sync::OnceLock<(String, Vec<String>)> = std::sync::OnceLock::new();
    ENC.get_or_init(|| {
        let candidates: [(&str, &[&str]); 5] = [
            ("h264_videotoolbox", &["-q:v", "65", "-realtime", "1", "-allow_sw", "1"]),
            ("h264_nvenc", &["-preset", "p4", "-rc", "vbr", "-cq", "19", "-b:v", "0"]),
            ("h264_qsv", &["-preset", "fast", "-global_quality", "20"]),
            ("h264_amf", &["-quality", "speed", "-rc", "cqp", "-qp_i", "19", "-qp_p", "21"]),
            ("h264_mf", &["-quality", "100", "-rate_control", "quality"]),
        ];
        // VideoToolbox exists only on macOS: skip its probe elsewhere.
        for (codec, args) in candidates.into_iter().filter(|(c, _)| cfg!(target_os = "macos") || *c != "h264_videotoolbox") {
            let ok = tool_command("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=640x360:d=0.2", "-c:v", codec])
                .args(args)
                .args(["-f", "null", "-"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                return (codec.to_string(), args.iter().map(|s| s.to_string()).collect());
            }
        }
        ("libx264".to_string(), ["-preset", "veryfast", "-crf", "18"].iter().map(|s| s.to_string()).collect())
    })
}

/// True if ffmpeg can be executed. Re-searches (no stale negative cache) so an install made while
/// Kinora runs is picked up.
pub fn ffmpeg_available() -> bool {
    // "Not found" only when there is no ffmpeg.exe anywhere. A copy that exists but fails the
    // `-version` probe (antivirus scan in progress, a slow first start of the 200 MB build…) is
    // still used: the recording reports ffmpeg's own error if it really cannot run.
    let Some(path) = tools::locate("ffmpeg") else {
        log::warn!("ffmpeg: not found in any known folder");
        return false;
    };
    match tool_command("ffmpeg")
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        Ok(s) if s.success() => {}
        Ok(s) => log::warn!("ffmpeg: {} -version exited with {s}", path.display()),
        Err(e) => log::warn!("ffmpeg: could not start {}: {e}", path.display()),
    }
    true
}
