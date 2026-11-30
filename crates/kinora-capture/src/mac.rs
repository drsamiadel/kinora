//! macOS backend (ScreenCaptureKit). Not yet implemented — the development
//! machine is Windows-only, so this compiles to clear runtime errors.

use crate::{DisplayInfo, HotkeyAction, RawInput, WindowInfo};
use anyhow::{anyhow, Result};
use std::path::PathBuf;
use std::time::Instant;

pub fn init_platform() {}
pub fn set_app_windows_excluded(_excluded: bool) {}
pub fn set_window_topmost(_hwnd: isize) {}
pub fn set_window_shown(_hwnd: isize, _show: bool) {}
pub fn copy_file_to_clipboard(_p: &std::path::Path) -> anyhow::Result<()> {
    Err(anyhow::anyhow!("not supported on this platform yet"))
}
pub fn permissions_ok() -> bool {
    false
}
pub fn list_displays() -> Vec<DisplayInfo> {
    vec![]
}
pub fn list_windows() -> Vec<WindowInfo> {
    vec![]
}
pub fn window_rect(_id: u64) -> Option<(i32, i32, u32, u32)> {
    None
}
pub fn focus_window(_id: u64) {}
pub fn spawn_hotkeys() -> crossbeam_channel::Receiver<HotkeyAction> {
    crossbeam_channel::unbounded().1
}

pub struct ScreenRecorder {
    pub width: u32,
    pub height: u32,
}
impl ScreenRecorder {
    pub fn start(_id: u64, _w: u32, _h: u32, _fps: u32, _path: PathBuf) -> Result<Self> {
        Err(anyhow!("macOS screen capture is not implemented yet"))
    }
    pub fn first_frame(&self) -> Option<Instant> {
        None
    }
    pub fn frame_count(&self) -> u64 {
        0
    }
    pub fn frame_times(&self) -> Vec<f64> {
        vec![]
    }
    pub fn stop(self) -> Result<()> {
        Ok(())
    }
    pub fn stop_and_times(self) -> Result<(u64, Vec<f64>)> {
        Ok((0, vec![]))
    }
}

pub struct InputRecorder;
impl InputRecorder {
    pub fn start(_keys: bool, _clicks: bool) -> Result<Self> {
        Ok(Self)
    }
    pub fn stop(self) -> RawInput {
        RawInput::default()
    }
}
