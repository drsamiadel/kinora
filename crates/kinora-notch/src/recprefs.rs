//! Recorder preferences shared by the notch's Record panel and Kinora's recorder window: the
//! `rec.*` keys of the shell settings store (`kinora_shell_core::settings`, any thread).
//!
//! | key | value |
//! |---|---|
//! | `rec.mode` | `"screen"`, `"window"`, `"area"` or `"audio"` |
//! | `rec.displayId` / `rec.windowId` | decimal string (HMONITOR / HWND value), absent = none |
//! | `rec.area` | `"display,x,y,w,h"` (physical px, relative to the display), absent = none |
//! | `rec.camera` / `rec.mic` | device name, `""` = none / system default microphone |
//! | `rec.cameraOn` / `rec.micOn` / `rec.systemAudio` / `rec.countdown` | bool |
//! | `rec.fps` | 30 or 60 |
//! | `rec.keys` | bool: record keyboard shortcuts (never plain typing), default on |
//! | `rec.clicks` | bool: record mouse clicks and wheel scrolling, default on |
//!
//! The field names and the [`RecMode`] variant names match the old recorder file
//! (`%APPDATA%\Kinora\settings.json`), so that file deserializes straight into [`RecPrefs`]
//! for the one-time migration.

use kinora_shell_core::settings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `rec.mode`
pub const MODE: &str = "rec.mode";
/// `rec.displayId`
pub const DISPLAY: &str = "rec.displayId";
/// `rec.windowId`
pub const WINDOW: &str = "rec.windowId";
/// `rec.area`
pub const AREA: &str = "rec.area";
/// `rec.camera`
pub const CAMERA: &str = "rec.camera";
/// `rec.cameraOn`
pub const CAMERA_ON: &str = "rec.cameraOn";
/// `rec.mic`
pub const MIC: &str = "rec.mic";
/// `rec.micOn`
pub const MIC_ON: &str = "rec.micOn";
/// `rec.systemAudio`
pub const SYSTEM_AUDIO: &str = "rec.systemAudio";
/// `rec.fps`
pub const FPS: &str = "rec.fps";
/// `rec.countdown`
pub const COUNTDOWN: &str = "rec.countdown";
/// `rec.keys`
pub const RECORD_KEYS: &str = "rec.keys";
/// `rec.clicks`
pub const RECORD_CLICKS: &str = "rec.clicks";

/// What gets recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RecMode {
    /// A whole display.
    #[default]
    Display,
    /// One window.
    Window,
    /// A rectangle of a display.
    Area,
    /// Sound only (microphone and/or system audio).
    Audio,
}

impl RecMode {
    /// Value stored in `rec.mode`.
    pub fn key(self) -> &'static str {
        match self {
            RecMode::Display => "screen",
            RecMode::Window => "window",
            RecMode::Area => "area",
            RecMode::Audio => "audio",
        }
    }
    /// Parse a `rec.mode` value (also accepts the old enum names).
    pub fn from_key(s: &str) -> Option<RecMode> {
        match s.trim().to_ascii_lowercase().as_str() {
            "screen" | "display" => Some(RecMode::Display),
            "window" => Some(RecMode::Window),
            "area" => Some(RecMode::Area),
            "audio" => Some(RecMode::Audio),
            _ => None,
        }
    }
}

/// A recording area: display id, x, y, width, height (physical px, relative to the display).
pub type Area = (u64, i32, i32, u32, u32);

/// Every recorder preference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecPrefs {
    pub mode: RecMode,
    pub display_id: Option<u64>,
    pub window_id: Option<u64>,
    pub area: Option<Area>,
    pub camera: Option<String>,
    pub camera_on: bool,
    /// None = system default microphone.
    pub mic: Option<String>,
    pub mic_on: bool,
    pub system_audio: bool,
    pub fps: u32,
    pub countdown: bool,
    /// Record keyboard shortcuts.
    pub record_keys: bool,
    /// Record mouse clicks and scrolling.
    pub record_clicks: bool,
}

impl Default for RecPrefs {
    fn default() -> Self {
        RecPrefs {
            mode: RecMode::Display,
            display_id: None,
            window_id: None,
            area: None,
            camera: None,
            camera_on: false,
            mic: None,
            mic_on: true,
            system_audio: true,
            fps: 60,
            countdown: true,
            record_keys: true,
            record_clicks: true,
        }
    }
}

/// `"id,x,y,w,h"` → area (w and h must be > 0).
pub fn area_from_str(s: &str) -> Option<Area> {
    let p: Vec<&str> = s.split(',').map(str::trim).collect();
    if p.len() != 5 {
        return None;
    }
    let a = (p[0].parse().ok()?, p[1].parse().ok()?, p[2].parse().ok()?, p[3].parse().ok()?, p[4].parse().ok()?);
    (a.3 > 0 && a.4 > 0).then_some(a)
}

/// Area → `"id,x,y,w,h"`.
pub fn area_to_str(a: Area) -> String {
    format!("{},{},{},{},{}", a.0, a.1, a.2, a.3, a.4)
}

/// An id stored as a decimal string (or, tolerated, a JSON integer).
pub fn id_from_value(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

/// Non-empty string.
fn name_from_value(v: &Value) -> Option<String> {
    settings::value_str(v).filter(|s| !s.trim().is_empty())
}

impl RecPrefs {
    /// Preferences from a settings map (missing / broken keys keep their defaults).
    pub fn from_lookup(get: impl Fn(&str) -> Option<Value>) -> RecPrefs {
        let mut p = RecPrefs::default();
        if let Some(m) = get(MODE).and_then(|v| settings::value_str(&v)).and_then(|s| RecMode::from_key(&s)) {
            p.mode = m;
        }
        p.display_id = get(DISPLAY).as_ref().and_then(id_from_value);
        p.window_id = get(WINDOW).as_ref().and_then(id_from_value);
        p.area = get(AREA).and_then(|v| settings::value_str(&v)).and_then(|s| area_from_str(&s));
        p.camera = get(CAMERA).as_ref().and_then(name_from_value);
        p.mic = get(MIC).as_ref().and_then(name_from_value);
        let b = |k: &str, d: bool| get(k).as_ref().and_then(settings::value_bool).unwrap_or(d);
        p.camera_on = b(CAMERA_ON, p.camera_on);
        p.mic_on = b(MIC_ON, p.mic_on);
        p.system_audio = b(SYSTEM_AUDIO, p.system_audio);
        p.countdown = b(COUNTDOWN, p.countdown);
        p.record_keys = b(RECORD_KEYS, p.record_keys);
        p.record_clicks = b(RECORD_CLICKS, p.record_clicks);
        if let Some(f) = get(FPS).as_ref().and_then(settings::value_int) {
            p.fps = if f <= 30 { 30 } else { 60 };
        }
        p
    }

    /// Read from the shell settings store.
    pub fn load() -> RecPrefs {
        RecPrefs::from_lookup(settings::get_value)
    }

    /// Have the `rec.*` keys ever been written?
    pub fn stored() -> bool {
        settings::has(MODE)
    }

    /// Write every key (unchanged values notify nobody).
    pub fn save(&self) {
        settings::set_str(MODE, self.mode.key());
        let id = |k: &str, v: Option<u64>| match v {
            Some(v) => settings::set_str(k, &v.to_string()),
            None => settings::remove(k),
        };
        id(DISPLAY, self.display_id);
        id(WINDOW, self.window_id);
        match self.area {
            Some(a) => settings::set_str(AREA, &area_to_str(a)),
            None => settings::remove(AREA),
        }
        settings::set_str(CAMERA, self.camera.as_deref().unwrap_or(""));
        settings::set_str(MIC, self.mic.as_deref().unwrap_or(""));
        settings::set_bool(CAMERA_ON, self.camera_on);
        settings::set_bool(MIC_ON, self.mic_on);
        settings::set_bool(SYSTEM_AUDIO, self.system_audio);
        settings::set_int(FPS, if self.fps <= 30 { 30 } else { 60 });
        settings::set_bool(COUNTDOWN, self.countdown);
        settings::set_bool(RECORD_KEYS, self.record_keys);
        settings::set_bool(RECORD_CLICKS, self.record_clicks);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn areas() {
        assert_eq!(area_from_str("65537,10,-20,1280,720"), Some((65537, 10, -20, 1280, 720)));
        assert_eq!(area_from_str(" 1, 2, 3, 4, 5 "), Some((1, 2, 3, 4, 5)));
        assert_eq!(area_from_str("1,2,3,0,5"), None);
        assert_eq!(area_from_str("1,2,3,4"), None);
        assert_eq!(area_from_str("x,2,3,4,5"), None);
        let a = (u64::MAX, -5, 7, 640, 480);
        assert_eq!(area_from_str(&area_to_str(a)), Some(a));
    }

    #[test]
    fn modes() {
        for m in [RecMode::Display, RecMode::Window, RecMode::Area, RecMode::Audio] {
            assert_eq!(RecMode::from_key(m.key()), Some(m));
        }
        assert_eq!(RecMode::from_key("Display"), Some(RecMode::Display));
        assert_eq!(RecMode::from_key("?"), None);
    }

    #[test]
    fn lookup() {
        let mut m: BTreeMap<String, Value> = BTreeMap::new();
        let get = |m: &BTreeMap<String, Value>| {
            let m = m.clone();
            RecPrefs::from_lookup(move |k| m.get(k).cloned())
        };
        assert_eq!(get(&m), RecPrefs::default());
        m.insert(MODE.into(), "window".into());
        m.insert(WINDOW.into(), "18446744073709551615".into());
        m.insert(DISPLAY.into(), Value::from(42u64));
        m.insert(AREA.into(), "1,2,3,4,5".into());
        m.insert(MIC.into(), "".into());
        m.insert(CAMERA.into(), "Cam".into());
        m.insert(CAMERA_ON.into(), true.into());
        m.insert(FPS.into(), Value::from(25));
        m.insert(COUNTDOWN.into(), false.into());
        let p = get(&m);
        assert_eq!(p.mode, RecMode::Window);
        assert_eq!(p.window_id, Some(u64::MAX));
        assert_eq!(p.display_id, Some(42));
        assert_eq!(p.area, Some((1, 2, 3, 4, 5)));
        assert_eq!(p.mic, None);
        assert_eq!(p.camera.as_deref(), Some("Cam"));
        assert!(p.camera_on && p.mic_on && p.system_audio && !p.countdown);
        assert_eq!(p.fps, 30);
        assert!(p.record_keys && p.record_clicks, "default on");
        m.insert(RECORD_KEYS.into(), false.into());
        let p = get(&m);
        assert!(!p.record_keys && p.record_clicks);
    }

    #[test]
    fn old_file() {
        let old = r#"{"mode":"Area","display_id":7,"window_id":null,"area":[7,1,2,300,200],"camera":null,
            "camera_on":false,"mic":"Mic (USB)","mic_on":true,"system_audio":false,"fps":30,"countdown":true}"#;
        let p: RecPrefs = serde_json::from_str(old).unwrap();
        assert_eq!(p.mode, RecMode::Area);
        assert_eq!(p.area, Some((7, 1, 2, 300, 200)));
        assert_eq!(p.mic.as_deref(), Some("Mic (USB)"));
        assert!(!p.system_audio);
        assert_eq!(p.fps, 30);
        assert!(p.record_keys && p.record_clicks);
    }
}
