//! Text overlays (titles, notes, auto captions) placed on the video timeline.
//!
//! A [`TextItem`] lives in source time like zooms and effects. Its look is a [`TextStyle`]
//! (shared by "restyle all captions"); its place is an anchor point in the output frame plus a
//! horizontal / vertical alignment of the text box on that point. Sizes are in pixels of a
//! 1080-pixel short side, so the preview (720p) and every export resolution look the same.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum HAlign {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum VAlign {
    Top,
    Middle,
    #[default]
    Bottom,
}

impl HAlign {
    pub const ALL: [HAlign; 3] = [HAlign::Left, HAlign::Center, HAlign::Right];
    /// Anchor x of the preset spot (fraction of the output width).
    pub fn preset_x(self) -> f32 {
        match self {
            HAlign::Left => 0.05,
            HAlign::Center => 0.5,
            HAlign::Right => 0.95,
        }
    }
    /// Fraction of the box width left of the anchor.
    pub fn frac(self) -> f32 {
        match self {
            HAlign::Left => 0.0,
            HAlign::Center => 0.5,
            HAlign::Right => 1.0,
        }
    }
}

impl VAlign {
    pub const ALL: [VAlign; 3] = [VAlign::Top, VAlign::Middle, VAlign::Bottom];
    pub fn preset_y(self) -> f32 {
        match self {
            VAlign::Top => 0.07,
            VAlign::Middle => 0.5,
            VAlign::Bottom => 0.93,
        }
    }
    pub fn frac(self) -> f32 {
        match self {
            VAlign::Top => 0.0,
            VAlign::Middle => 0.5,
            VAlign::Bottom => 1.0,
        }
    }
}

/// Everything about how a text looks and where it sits (not what it says or when).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TextStyle {
    /// Font size in pixels at a 1080-pixel short side.
    #[serde(default = "d_size")]
    pub size: f32,
    /// Text colour 0xRRGGBB.
    #[serde(default = "d_white")]
    pub color: u32,
    #[serde(default)]
    pub bold: bool,
    /// Draw a rounded box behind the text.
    #[serde(default = "d_true")]
    pub boxed: bool,
    #[serde(default)]
    pub box_color: u32,
    /// 0..1
    #[serde(default = "d_box_opacity")]
    pub box_opacity: f32,
    #[serde(default)]
    pub halign: HAlign,
    #[serde(default)]
    pub valign: VAlign,
    /// Anchor point, fraction of the output frame (0..1).
    #[serde(default = "d_half")]
    pub x: f32,
    #[serde(default = "d_bottom")]
    pub y: f32,
    /// Fade in and out (0.3 s each).
    #[serde(default = "d_true")]
    pub fade: bool,
}

fn d_size() -> f32 {
    56.0
}
fn d_white() -> u32 {
    0xFFFFFF
}
fn d_true() -> bool {
    true
}
fn d_box_opacity() -> f32 {
    0.6
}
fn d_half() -> f32 {
    0.5
}
fn d_bottom() -> f32 {
    0.93
}

impl Default for TextStyle {
    fn default() -> Self {
        Self::title()
    }
}

impl TextStyle {
    /// A title: bold, centred, on a soft dark box.
    pub fn title() -> Self {
        Self {
            size: 64.0,
            color: 0xFFFFFF,
            bold: true,
            boxed: true,
            box_color: 0x111115,
            box_opacity: 0.55,
            halign: HAlign::Center,
            valign: VAlign::Middle,
            x: 0.5,
            y: 0.5,
            fade: true,
        }
    }
    /// The "Captions" preset: bottom centre, white text on a dark box.
    pub fn captions() -> Self {
        Self {
            size: 44.0,
            color: 0xFFFFFF,
            bold: false,
            boxed: true,
            box_color: 0x000000,
            box_opacity: 0.62,
            halign: HAlign::Center,
            valign: VAlign::Bottom,
            x: 0.5,
            y: 0.92,
            fade: false,
        }
    }
    /// Move to one of the 9 preset spots.
    pub fn place(&mut self, h: HAlign, v: VAlign) {
        self.halign = h;
        self.valign = v;
        self.x = h.preset_x();
        self.y = v.preset_y();
    }
}

/// One text on the timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextItem {
    pub id: u64,
    /// Source time, seconds.
    pub start: f64,
    pub end: f64,
    /// The text (may contain `\n`). Arabic is shaped and laid out right-to-left when drawn.
    pub text: String,
    #[serde(default)]
    pub style: TextStyle,
    /// Made by "Auto captions" (restyled / removed together).
    #[serde(default)]
    pub caption: bool,
}

impl TextItem {
    /// 0..1 opacity at source time `t` (fades at the edges when `style.fade`).
    pub fn opacity(&self, t: f64) -> f32 {
        if t < self.start || t > self.end {
            return 0.0;
        }
        if !self.style.fade {
            return 1.0;
        }
        let f = (0.3f64).min((self.end - self.start) / 3.0).max(0.01);
        let a = ((t - self.start) / f).clamp(0.0, 1.0);
        let b = ((self.end - t) / f).clamp(0.0, 1.0);
        a.min(b) as f32
    }
}

/// Palette offered for text and box colours.
pub const TEXT_COLORS: [u32; 8] = [0xFFFFFF, 0x111115, 0xFACC15, 0xF97316, 0xEF4444, 0x22C55E, 0x3B82F6, 0xA855F7];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_json_without_style_loads() {
        let t: TextItem = serde_json::from_str(r#"{"id":1,"start":0.0,"end":2.0,"text":"hi"}"#).unwrap();
        assert_eq!(t.style, TextStyle::default());
        assert!(!t.caption);
        let s: TextStyle = serde_json::from_str("{}").unwrap();
        assert_eq!(s.size, 56.0);
    }

    #[test]
    fn old_project_without_texts_or_rate_loads() {
        let meta = crate::RecordingMeta {
            version: 1,
            app_version: "0".into(),
            created_unix: 0,
            platform: "windows".into(),
            screen: crate::ScreenMeta { file: "screen.mp4".into(), width: 1920, height: 1080, fps: 30, crop: crate::RectF::UNIT, scale: 1.0, times_file: None },
            camera: None,
            mic: None,
            system_audio: None,
            duration: 10.0,
            pauses: vec![],
        };
        let p = crate::ProjectConfig::new_for(&meta, "x".into());
        let mut v = serde_json::to_value(&p).unwrap();
        v.as_object_mut().unwrap().remove("texts");
        let ex = v["export"].as_object_mut().unwrap();
        ex.remove("rate");
        ex.remove("burn_captions");
        ex.remove("subtitle_files");
        let back: crate::ProjectConfig = serde_json::from_value(v).unwrap();
        assert!(back.texts.is_empty());
        assert!(back.export.burn_captions && back.export.subtitle_files);
    }

    #[test]
    fn fades() {
        let mut t = TextItem { id: 1, start: 1.0, end: 4.0, text: "x".into(), style: TextStyle::title(), caption: false };
        assert_eq!(t.opacity(0.5), 0.0);
        assert!(t.opacity(1.05) < 0.5);
        assert_eq!(t.opacity(2.0), 1.0);
        t.style.fade = false;
        assert_eq!(t.opacity(1.0), 1.0);
    }
}
