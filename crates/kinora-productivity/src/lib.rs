//! # kinora-productivity
//!
//! Logic of Kinora's productivity tools (spec: `docs/specs/2026-11-26-kinora-shell-design.md`).
//! Port of FluidWinPlus `src/center/clipboard.cpp` and `src/windows/launcher_*.cpp`; the GPUI
//! views live in `app/src/tools/clipboard.rs` and `app/src/tools/search.rs`.
//!
//! | Module | What |
//! |---|---|
//! | [`clipboard`] | clipboard history: listener (shell thread), text / images (PNG) / file lists, pins, search, smart content, paste into the previous window |
//! | [`search`] | quick search: apps (fuzzy + frecency, hidden / favourites), open windows, Settings pages, calculator, unit conversions, indexed files, web |
//! | [`popup`] | where the popups go (caret / mouse anchor, centred) and how they are shown (top-most, focused) |
//!
//! ## Popups opened by hotkey
//!
//! Hotkeys fire on the shell thread, so the modules ask the app to open the GPUI popups with
//! [`services::open_tool`](kinora_shell_core::services::open_tool):
//!
//! | `open_tool` id | Hotkey setting (default) | App calls (main thread) |
//! |---|---|---|
//! | [`clipboard::POPUP_TOOL`] = `"clipboard-popup"` | `clipboard.hotkey` (`Win+V`) | `tools::clipboard::open_popup(cx)` |
//! | [`search::POPUP_TOOL`] = `"search-popup"` | `search.hotkey` (`Alt+Space`) | `tools::search::open_popup(cx)` |
//!
//! Both `open_popup` functions toggle: a second call closes the open popup.
#![cfg(windows)]

pub mod clipboard;
pub mod popup;
pub mod search;
mod text;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(clipboard::ClipboardModule::default()), Box::new(search::SearchModule::default())]
}

/// Lower the calling worker thread to background priority (I/O and CPU), per the "never lag
/// the PC" rule.
pub(crate) fn background_thread() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

/// Unix time in seconds.
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
