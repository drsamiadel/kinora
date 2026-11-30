//! Input visuals of a screen recording: wheel events, and the project style of the click
//! ripples / mouse graphic, the scroll badge and the keyboard-shortcut keycaps.
//!
//! Every field has a serde default, so projects and presets saved before these options existed
//! load with the defaults.

use crate::Corner;
use serde::{Deserialize, Serialize};

/// One mouse-wheel tick (or a fraction of one with smooth-scrolling mice).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct WheelEvent {
    pub t: f64,
    /// Pointer position, normalized to the full video frame like [`crate::MoveEvent`].
    pub x: f64,
    pub y: f64,
    /// Horizontal notches (WHEEL_DELTA 120 = 1.0); positive = to the right.
    #[serde(default)]
    pub dx: f32,
    /// Vertical notches; positive = away from the user (scroll up).
    #[serde(default)]
    pub dy: f32,
}

/// Place of the keyboard-shortcut overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KeyPosition {
    TopLeft,
    TopCenter,
    TopRight,
    BottomLeft,
    #[default]
    BottomCenter,
    BottomRight,
}

impl KeyPosition {
    pub const ALL: [KeyPosition; 6] = [
        KeyPosition::BottomCenter,
        KeyPosition::BottomLeft,
        KeyPosition::BottomRight,
        KeyPosition::TopCenter,
        KeyPosition::TopLeft,
        KeyPosition::TopRight,
    ];
    pub fn label(self) -> &'static str {
        match self {
            KeyPosition::TopLeft => "Top left",
            KeyPosition::TopCenter => "Top centre",
            KeyPosition::TopRight => "Top right",
            KeyPosition::BottomLeft => "Bottom left",
            KeyPosition::BottomCenter => "Bottom centre",
            KeyPosition::BottomRight => "Bottom right",
        }
    }
    /// (horizontal anchor: 0 = left, 0.5 = centre, 1 = right; at the top?)
    pub fn anchor(self) -> (f32, bool) {
        match self {
            KeyPosition::TopLeft => (0.0, true),
            KeyPosition::TopCenter => (0.5, true),
            KeyPosition::TopRight => (1.0, true),
            KeyPosition::BottomLeft => (0.0, false),
            KeyPosition::BottomCenter => (0.5, false),
            KeyPosition::BottomRight => (1.0, false),
        }
    }
}

/// Keycap colours of the shortcut overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum KeyTheme {
    #[default]
    Dark,
    Light,
}

impl KeyTheme {
    pub const ALL: [KeyTheme; 2] = [KeyTheme::Dark, KeyTheme::Light];
    pub fn label(self) -> &'static str {
        match self {
            KeyTheme::Dark => "Dark",
            KeyTheme::Light => "Light",
        }
    }
}

/// How a mouse click is shown on the video.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ClickVisual {
    /// An expanding ring at the click point.
    #[default]
    Ripple,
    /// A mouse graphic whose pressed button lights up.
    Mouse,
    /// Ring and mouse graphic.
    Both,
}

impl ClickVisual {
    pub const ALL: [ClickVisual; 3] = [ClickVisual::Ripple, ClickVisual::Mouse, ClickVisual::Both];
    pub fn label(self) -> &'static str {
        match self {
            ClickVisual::Ripple => "Ripple circle",
            ClickVisual::Mouse => "Mouse icon",
            ClickVisual::Both => "Both",
        }
    }
    pub fn ripple(self) -> bool {
        matches!(self, ClickVisual::Ripple | ClickVisual::Both)
    }
    pub fn mouse(self) -> bool {
        matches!(self, ClickVisual::Mouse | ClickVisual::Both)
    }
}

/// Where the mouse graphic sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MousePlacement {
    /// Bottom-right of the pointer, flipped to the other side near the frame edges.
    #[default]
    NextToCursor,
    /// A fixed corner of the frame.
    Corner(Corner),
}

/// Look of the mouse graphic's body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum MouseBody {
    #[default]
    Light,
    Dark,
    Outline,
}

impl MouseBody {
    pub const ALL: [MouseBody; 3] = [MouseBody::Light, MouseBody::Dark, MouseBody::Outline];
    pub fn label(self) -> &'static str {
        match self {
            MouseBody::Light => "Light",
            MouseBody::Dark => "Dark",
            MouseBody::Outline => "Outline",
        }
    }
}

/// Click visuals. On / off is [`crate::CursorSettings::click_effect`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClickSettings {
    pub visual: ClickVisual,
    /// Ripple size multiplier.
    pub size: f32,
    /// Ripple colour of left (and middle / side-button) clicks, 0xRRGGBB.
    pub left_color: u32,
    /// Ripple colour of right clicks (their ring has a notch).
    pub right_color: u32,
    /// Soft halo around the cursor while a button is held.
    pub hold_halo: bool,
    /// Mouse graphic size multiplier.
    pub mouse_size: f32,
    pub mouse_place: MousePlacement,
    pub mouse_body: MouseBody,
    /// 0..1
    pub mouse_opacity: f32,
    /// Highlight colours of the mouse graphic's left / right button and wheel.
    pub mouse_left: u32,
    pub mouse_right: u32,
    pub mouse_wheel: u32,
    /// Fixed-corner mouse: always visible (false = only while clicking / scrolling).
    pub mouse_always: bool,
}

impl Default for ClickSettings {
    fn default() -> Self {
        Self {
            visual: ClickVisual::Ripple,
            size: 1.0,
            left_color: 0xFFFFFF,
            right_color: 0xFF9F1C,
            hold_halo: true,
            mouse_size: 1.0,
            mouse_place: MousePlacement::NextToCursor,
            mouse_body: MouseBody::Light,
            mouse_opacity: 0.95,
            mouse_left: 0x8B6CFF,
            mouse_right: 0xFF9F1C,
            mouse_wheel: 0x2EC4B6,
            mouse_always: false,
        }
    }
}

/// Mouse-wheel badge next to the cursor. Used with the ripple click style; the mouse graphic
/// lights its wheel instead.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollSettings {
    pub enabled: bool,
    pub size: f32,
}

impl Default for ScrollSettings {
    fn default() -> Self {
        Self { enabled: true, size: 1.0 }
    }
}

/// Colours offered for click highlights.
pub const CLICK_COLORS: [u32; 8] = [0xFFFFFF, 0x8B6CFF, 0x1FA2FF, 0x2EC4B6, 0x7BD34F, 0xFFD23F, 0xFF9F1C, 0xFF4D6D];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::*;

    #[test]
    fn old_events_load_without_wheels() {
        let old = r#"{"moves":[{"t":0.0,"x":0.5,"y":0.5}],"clicks":[{"t":1.0,"x":0.5,"y":0.5,"button":"Left","down":true}],
            "keys":[{"t":2.0,"label":"Ctrl + S"}],"shapes":[],"images":[]}"#;
        let e: InputEvents = serde_json::from_str(old).unwrap();
        assert!(e.wheels.is_empty());
        assert_eq!(e.clicks.len(), 1);
        let e2: InputEvents = serde_json::from_str("{}").unwrap();
        assert!(e2.moves.is_empty());
        // new events round-trip
        let mut e3 = e.clone();
        e3.wheels.push(WheelEvent { t: 3.0, x: 0.1, y: 0.2, dx: 0.0, dy: -2.0 });
        e3.clicks.push(ClickEvent { t: 4.0, x: 0.0, y: 0.0, button: MouseButton::X2, down: true });
        let back: InputEvents = serde_json::from_str(&serde_json::to_string(&e3).unwrap()).unwrap();
        assert_eq!(back.wheels, e3.wheels);
        assert_eq!(back.clicks[1].button, MouseButton::X2);
    }

    #[test]
    fn old_project_and_preset_get_defaults() {
        let meta: RecordingMeta = serde_json::from_str(
            r#"{"version":1,"app_version":"0","created_unix":0,"platform":"windows",
            "screen":{"file":"screen.mp4","width":1920,"height":1080,"fps":60,"crop":{"x":0,"y":0,"w":1,"h":1},"scale":1.0},
            "camera":null,"mic":null,"system_audio":null,"duration":10.0,"pauses":[]}"#,
        )
        .unwrap();
        let p = ProjectConfig::new_for(&meta, "x".into());
        let mut v = serde_json::to_value(&p).unwrap();
        let o = v.as_object_mut().unwrap();
        o.remove("clicks");
        o.remove("scroll");
        o.insert("keystrokes".into(), serde_json::json!({"enabled": true, "size": 1.3}));
        let old: ProjectConfig = serde_json::from_value(v).unwrap();
        assert_eq!(old.clicks, ClickSettings::default());
        assert_eq!(old.scroll, ScrollSettings::default());
        assert_eq!(old.keystrokes.position, KeyPosition::BottomCenter);
        assert_eq!(old.keystrokes.theme, KeyTheme::Dark);
        assert_eq!(old.keystrokes.size, 1.3);
        // partial click settings keep the other defaults
        let c: ClickSettings = serde_json::from_str(r#"{"visual":"Mouse","mouse_place":{"Corner":"TopLeft"}}"#).unwrap();
        assert_eq!(c.visual, ClickVisual::Mouse);
        assert_eq!(c.mouse_place, MousePlacement::Corner(Corner::TopLeft));
        assert_eq!(c.right_color, 0xFF9F1C);
        assert!(!c.mouse_always);
        // presets: old ones leave the project's click style alone
        let mut sp = StylePreset::from_project(&p);
        sp.clicks = None;
        sp.scroll = None;
        let mut q = p.clone();
        q.clicks.visual = ClickVisual::Both;
        sp.apply(&mut q);
        assert_eq!(q.clicks.visual, ClickVisual::Both);
        let mut sp2 = StylePreset::from_project(&q);
        sp2.clicks.as_mut().unwrap().mouse_body = MouseBody::Outline;
        let json = serde_json::to_string(&sp2).unwrap();
        let back: StylePreset = serde_json::from_str(&json).unwrap();
        back.apply(&mut q);
        assert_eq!(q.clicks.mouse_body, MouseBody::Outline);
    }
}
