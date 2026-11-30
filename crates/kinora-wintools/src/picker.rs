//! The snap-layouts picker's shared state. The hotkey (shell thread) records the target window
//! and asks the app to open the GPUI popup (`services::open_tool("snap-layouts")`); the popup
//! reads [`target`] for its placement and calls [`choose`] when a zone is clicked.

use parking_lot::Mutex;

use kinora_shell_core::windows::Win32::Foundation::RECT;
use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use kinora_shell_core::{gfx, runtime, services, shell, tr};

use crate::layout::{self, picker, Rect, LAYOUTS};
use crate::win;

/// Tool id the app routes to the picker popup.
pub const TOOL_ID: &str = "snap-layouts";

/// The window the picker arranges.
#[derive(Clone, Debug)]
pub struct Target {
    /// Window handle (`HWND.0 as isize`).
    pub hwnd: isize,
    /// Its visible frame (physical px).
    pub frame: Rect,
    /// Work area of its monitor (physical px).
    pub work: Rect,
    /// DPI scale of that monitor.
    pub scale: f32,
}

static TARGET: Mutex<Option<Target>> = Mutex::new(None);

/// The current target (None when the picker was not opened by the hotkey).
pub fn target() -> Option<Target> {
    TARGET.lock().clone()
}

/// Physical rectangle `[x, y, w, h]` for a picker window of `w_dip` × `h_dip` (incl. any
/// shadow margin) next to the target, or centred on the cursor's monitor without one.
pub fn window_rect(w_dip: f32, h_dip: f32) -> ([i32; 4], f32) {
    let (frame, work, scale) = match target() {
        Some(t) => (t.frame, t.work, t.scale),
        None => {
            let m = gfx::monitor_at(shell::cursor());
            let w = Rect::new(m.work.left, m.work.top, m.work.right, m.work.bottom);
            (w, w, m.scale.max(0.5))
        }
    };
    let (w, h) = ((w_dip * scale).round() as i32, (h_dip * scale).round() as i32);
    let (x, y) = layout::picker_origin(frame, work, w, h, scale);
    ([x, y, w, h], scale)
}

/// Panel size of the picker (DIPs, without shadow margin).
pub fn panel_size() -> (f32, f32) {
    picker::panel_size(LAYOUTS.len())
}

/// Hotkey: open the picker for the foreground window (shell thread).
pub fn open_for_foreground() {
    let h = shell::foreground();
    let why = win::refuse_reason(h);
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if why.is_some() && pid == std::process::id() {
        // The picker itself (or another Kinora popup) has the focus: the shortcut closes it.
        services::open_tool(TOOL_ID);
        return;
    }
    if let Some(why) = why {
        services::notch_toast("\u{E737}", &tr("Snap layouts"), &tr(why), 1800);
        return;
    }
    let f = win::frame(h);
    let m = gfx::monitor_for_rect(&RECT { left: f.left, top: f.top, right: f.right, bottom: f.bottom });
    let work = Rect::new(m.work.left, m.work.top, m.work.right, m.work.bottom);
    *TARGET.lock() = Some(Target { hwnd: h.0 as isize, frame: f, work, scale: m.scale.max(0.5) });
    services::open_tool(TOOL_ID);
}

/// A zone was picked (any thread): snap the target there and give it the focus back.
pub fn choose(layout_index: usize, zone: usize) {
    let Some(z) = LAYOUTS.get(layout_index).and_then(|l| l.zones.get(zone)).copied() else { return };
    let Some(t) = TARGET.lock().take() else { return };
    runtime::post(move || {
        let h = win::hwnd(t.hwnd);
        match win::snap(h, z) {
            Ok(()) => {
                runtime::after(40, move || shell::activate(win::hwnd(t.hwnd)));
            }
            Err(why) => services::notch_toast("\u{E737}", &tr("Snap layouts"), &tr(why), 1800),
        }
    });
}

/// The picker closed without a choice.
pub fn cancel() {
    TARGET.lock().take();
}
