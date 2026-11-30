//! # kinora-startup
//!
//! Startup manager and "What's slowing my PC" (see `docs/PHASE2_BRIEF.md`).
//!
//! | Module | What |
//! |---|---|
//! | [`entries`] | everything that starts with Windows (Run / RunOnce, Startup folders, logon / boot tasks, automatic non-Microsoft services, Store startup tasks), Task Manager's StartupApproved flags, impact |
//! | [`boot`] | last boot time, boot duration and measured slow starters (Diagnostics-Performance log, when readable) |
//! | [`tasks`] / [`svc`] / [`packaged`] | Task Scheduler, services, packaged-app sources |
//! | [`fileinfo`] | command → program, publisher (version info / signer), shortcuts, icons |
//! | [`ops`] | changes + exact undo records, the journal (`startup-journal.json` in the data dir) |
//! | [`admin`] | `--startup-admin` elevated helper ([`cli`]) and [`admin::run_op`] |
//! | [`engine`] | state + jobs of the Startup apps view |
//! | [`procs`] / [`monitor`] | per-app CPU / RAM / disk / GPU sampler and its view-scoped worker |
//! | [`actions`] | close / end / suspend / resume / lower priority, with the lock list ([`protected`]) |
//! | [`module`] | shell-thread module: Settings page, busy-app notch alert, restore on exit |
//!
//! Nothing changes on the machine except from an explicit click in a view; every startup change
//! is journalled with its undo; workers run in background mode and the process sampler only
//! runs while its view is shown.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod actions;
pub mod admin;
pub mod boot;
pub mod engine;
pub mod entries;
pub mod fileinfo;
pub mod module;
pub mod monitor;
pub mod ops;
pub mod packaged;
pub mod procs;
pub mod protected;
pub mod signal;
pub mod svc;
pub mod tasks;
pub mod util;

pub use admin::cli;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::StartupModule::default())]
}
