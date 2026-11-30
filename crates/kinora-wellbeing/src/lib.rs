//! # kinora-wellbeing
//!
//! **Screen time & activity** and **eye care & posture breaks**. Everything is local
//! (`%APPDATA%\Kinora\activity`), event-driven, and never runs while nothing happens.
//!
//! | Module | What |
//! |---|---|
//! | [`clock`] | pure presence / recording state machine: focus, idle (split at the last input), lock, pause, sleep gaps |
//! | [`entry`] | stored unit (seconds per app/site per local hour), hour / day splitting, JSON lines, compaction |
//! | [`category`] | Work & Dev / Communication / Games / Media / Browsing / Other, default table, user mapping, site from a browser title |
//! | [`report`] | day aggregation (hours × categories, top apps, sites), week, focus vs gaming, CSV |
//! | [`goals`] | "Games ≤ 2 h on workdays": parse, evaluate, weekend choice |
//! | [`breaks`] | 20-20-20 / stand-up / water scheduler on active time, natural breaks, snooze, stats, tips |
//! | [`store`] | today in memory, background writer thread (append, compact, retention, names, stats) |
//! | [`api`] | thread-safe API for the GPUI views (`app/src/tools/screentime.rs`, `eyecare.rs`) |
//! | [`module`] | shell-thread module: settings pages "Screen time" / "Eye care & breaks", events, timers, notch notices |
//! | [`win`] | last-input time, microphone-in-use (ConsentStore), session lock window |
#![cfg(windows)]
#![warn(missing_docs)]

pub mod api;
pub mod breaks;
pub mod category;
pub mod clock;
pub mod entry;
pub mod goals;
pub mod keys;
pub mod module;
pub mod report;
pub mod store;
pub mod win;

pub use category::Category;
/// The `chrono` version used in this crate's API (dates in reports).
pub use chrono;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::WellbeingModule::default())]
}
