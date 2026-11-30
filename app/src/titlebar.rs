//! Dragging / maximizing windows by their custom (GPUI-drawn) title bars.
//!
//! GPUI 0.2.2 on Windows answers `WM_NCHITTEST` from the hit test of the *previous* mouse event and
//! through a window update that silently fails (→ `HTCLIENT`) whenever the app is busy; and when the
//! resulting `WM_NCLBUTTONDOWN` is dispatched to the element tree, any handler that stops propagation
//! or calls `prevent_default` (a focus-tracking root does: it focuses itself and prevents default)
//! makes GPUI swallow the message, so `DefWindowProc` never starts the move. `start_window_move` is a
//! no-op on Windows and `zoom_window` only maximizes. Result: dragging worked on some parts / some
//! of the time only.
//!
//! [`TitleDrag::title_drag`] keeps the native `Drag` control area (snap layouts, system menu) and
//! adds a left-button handler that runs whichever way the press arrives (client or non-client):
//! it stops propagation and *posts* `WM_SYSCOMMAND(SC_MOVE | HTCAPTION)` so the OS move loop starts
//! after GPUI's dispatch has returned. A double click toggles maximize / restore.

use gpui::{InteractiveElement, MouseButton, Window, WindowControlArea};

#[cfg(windows)]
mod win {
    pub const WM_SYSCOMMAND: u32 = 0x0112;
    pub const SC_MOVE: usize = 0xF010;
    pub const SC_MAXIMIZE: usize = 0xF030;
    pub const SC_RESTORE: usize = 0xF120;
    pub const HTCAPTION: usize = 2;

    #[link(name = "user32")]
    extern "system" {
        pub fn ReleaseCapture() -> i32;
        pub fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
        pub fn IsZoomed(hwnd: isize) -> i32;
    }
}

/// Start moving the window with the mouse (the left button must be down).
pub fn begin_move(window: &Window) {
    #[cfg(windows)]
    if let Some(h) = crate::theme::native_handle(window) {
        // SAFETY: plain Win32 calls on our own window handle; the message is posted, so the modal
        // move loop runs from the message loop, not inside GPUI's event dispatch.
        unsafe {
            win::ReleaseCapture();
            win::PostMessageW(h, win::WM_SYSCOMMAND, win::SC_MOVE | win::HTCAPTION, 0);
        }
        return;
    }
    window.start_window_move();
}

/// Maximize, or restore if already maximized.
pub fn toggle_maximize(window: &Window) {
    #[cfg(windows)]
    if let Some(h) = crate::theme::native_handle(window) {
        // SAFETY: as above.
        unsafe {
            let cmd = if win::IsZoomed(h) != 0 { win::SC_RESTORE } else { win::SC_MAXIMIZE };
            win::PostMessageW(h, win::WM_SYSCOMMAND, cmd, 0);
        }
        return;
    }
    window.zoom_window();
}

/// Makes an element a title-bar drag region. Put it on a container whose children are only
/// decoration (logo, title text); window buttons must be *siblings*, not children.
pub trait TitleDrag: InteractiveElement + Sized {
    fn title_drag(self) -> Self {
        self.window_control_area(WindowControlArea::Drag).on_mouse_down(MouseButton::Left, |e, window, cx| {
            cx.stop_propagation();
            if e.click_count == 2 {
                toggle_maximize(window);
            } else {
                begin_move(window);
            }
        })
    }
}

impl<T: InteractiveElement> TitleDrag for T {}
