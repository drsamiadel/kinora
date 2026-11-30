//! # kinora-devtools
//!
//! Developer tools (logic; the GPUI view is `app/src/tools/devtools.rs`).
//!
//! | Module | What |
//! |---|---|
//! | [`ports`] | listening TCP / UDP ports with their program (name, path, command line, start time), filter, dev-server detection and project folder |
//! | [`procinfo`] | command line, current folder and start time of a process (user-mode calls only) |
//! | [`stop`] | stop the program behind a port: politely (close / Ctrl+C), then by force after a confirm; protected list |
//! | [`hosts`] | line-preserving hosts-file parser / writer |
//! | [`envvars`] | user + system environment variables, PATH rows, `WM_SETTINGCHANGE` broadcast |
//! | [`changes`] | backup → change → journal (`devtools-journal.json`) → undo, for hosts and variables |
//! | [`admin`] | `--devtools-admin` elevated helper and `--devtools-ctrlc` helper ([`cli`]) |
//! | [`module`] | shell-thread module: the "Developer tools" settings page |
//!
//! Nothing is sampled while the view is closed; nothing on the machine changes except from an
//! explicit, confirmed click in the view.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod admin;
pub mod changes;
pub mod envvars;
pub mod hosts;
pub mod module;
pub mod ports;
pub mod procinfo;
pub mod stop;

pub use admin::cli;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::DevModule)]
}
