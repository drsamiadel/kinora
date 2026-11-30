//! # kinora-wintools
//!
//! Window tools (logic; the GPUI view and the picker popup are `app/src/tools/wintools.rs`).
//!
//! | Module | What |
//! |---|---|
//! | [`layout`] | snap layouts (halves, thirds, 2/3 + 1/3, quarters, centred 60 %) and the rectangle math (gaps, invisible borders, other monitor, picker placement) |
//! | [`win`] | window operations on the shell thread: snap, move to the other monitor, minimize all / bring back, always on top |
//! | [`picker`] | the picker's target window, shared between the hotkey and the GPUI popup |
//! | [`sysmon`] | CPU / memory / GPU / network sampler, running only while the view shows it |
//! | [`module`] | shell-thread module: "Window tools" settings page, hotkeys, un-pin on exit / crash ([`cli`]) |
//!
//! Elevated windows (when Kinora is not elevated), full-screen windows and anything while a game
//! runs are never touched.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod layout;
pub mod module;
pub mod picker;
pub mod sysmon;
pub mod win;

pub use module::cli;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::WinToolsModule::default())]
}
