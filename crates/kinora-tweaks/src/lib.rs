//! # kinora-tweaks
//!
//! Windows 11 tweaks with exact undo, and an uninstaller with leftover cleanup (see
//! `docs/specs/2026-11-26-kinora-shell-design.md`, rule 7, and `docs/PHASE2_BRIEF.md`).
//!
//! | Module | What |
//! |---|---|
//! | [`catalog`] | the curated tweak catalogue (registry values, risk, recommended preset) |
//! | [`tweaks`] | state detection, plans, batches, the journal, the Tweaks view state |
//! | [`journal`] | `tweaks-journal.json`: exact previous values (type + bytes) per applied tweak |
//! | [`reg`] | registry layer (real + in-memory for tests), enumeration helpers |
//! | [`programs`] | installed desktop programs (Uninstall keys) and Store apps (PackageManager) |
//! | [`runner`] | runs an official uninstaller and waits for it (and its temp copies); Store removal |
//! | [`leftovers`] | leftover scan, safety rules, Recycle Bin / `.reg` backups |
//! | [`uninstall`] | Uninstaller view state + jobs, removal history |
//! | [`admin`] | the elevated helper `kinora.exe --tweaks-admin …` ([`cli`]) |
//! | [`sys`] | Explorer restart, mouse values, restore point, known folders, shortcuts |
//! | [`module`] | shell-thread module: the "Tweaks & apps" Settings page |
//!
//! Every change is previewed, confirmed by a click, journaled before it happens and undoable.
//! Workers run in background mode; nothing runs while the views are closed.
//!
//! Dropped from the catalogue as uncertain on 24H2/25H2: the File Explorer "Show recommended
//! section" switch (no documented value), the global background-apps policy
//! (`LetAppsRunInBackground`, breaks notifications for every Store app), removing Recall as a
//! feature (`AllowRecallEnablement`, needs a reboot and removes a component).
#![cfg(windows)]
#![warn(missing_docs)]

pub mod admin;
pub mod catalog;
pub mod journal;
pub mod leftovers;
pub mod module;
pub mod programs;
pub mod reg;
pub mod runner;
pub mod sys;
pub mod tweaks;
pub mod uninstall;

pub use admin::cli;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::TweaksModule)]
}
