//! Capture side of Kinora: displays/windows, screen video, input events,
//! audio and camera, orchestrated by [`Session`].

pub mod audio;
pub mod camera;
pub mod session;
pub mod audio_session;
pub mod keys;

#[cfg(windows)]
mod win;
#[cfg(target_os = "macos")]
mod mac;

#[cfg(windows)]
pub use win::*;
#[cfg(target_os = "macos")]
pub use mac::*;

pub use session::{Session, SessionOptions, Target};
pub use audio_session::AudioSession;

use serde::{Deserialize, Serialize};
use std::time::Instant;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    /// Platform handle (HMONITOR on Windows, CGDirectDisplayID on macOS).
    pub id: u64,
    pub name: String,
    /// Physical pixels in virtual-desktop coordinates.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u64,
    pub title: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Raw input captured during a session, in physical screen pixels.
#[derive(Debug, Default)]
pub struct RawInput {
    pub moves: Vec<(Instant, i32, i32)>,
    pub buttons: Vec<(Instant, i32, i32, kinora_project::MouseButton, bool)>,
    pub keys: Vec<(Instant, String)>,
    /// Wheel ticks: time, x, y, horizontal notches, vertical notches.
    pub wheels: Vec<(Instant, i32, i32, f32, f32)>,
    pub shapes: Vec<(Instant, String)>,
    /// id, png bytes, width, height, hotspot x, hotspot y, kind
    pub images: Vec<CursorBitmap>,
}

#[derive(Debug, Clone)]
pub struct CursorBitmap {
    pub id: String,
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub hotspot_x: u32,
    pub hotspot_y: u32,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    ToggleRecording,
    TogglePause,
}
