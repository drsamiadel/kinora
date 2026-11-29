//! # kinora-explorer
//!
//! A "Kinora" cascading item in File Explorer's classic right-click menu (files, PDFs, images,
//! folders, folder background, drives), per user under `HKCU\Software\Classes` — no
//! administrator rights. See `docs/specs/2026-11-26-kinora-shell-design.md` ("Explorer").
//!
//! | Module | What |
//! |---|---|
//! | [`actions`] | the actions, their labels, selection model and the hub tool ids they open |
//! | [`layout`] | registry layout as data, `Store` (real `WinReg` / in-memory `MemReg`), install / uninstall |
//! | [`menu`] | settings → registry (`explorer.menu`, `explorer.action.<id>`), status |
//! | [`openwith`] | "Open with → Kinora" for PDFs (Applications, ProgID, default-apps registration) |
//! | [`cli`] | `kinora.exe --explorer <action> <paths…>`, `--explorer-uninstall`, `--explorer-install` |
//! | [`ipc`] | request files + wake event to the running Kinora |
//! | [`module`] | shell-thread module: Settings page, request listener, re-register on changes |
//! | [`modern`] | opt-in entry in the new Windows 11 menu: signed sparse package for `kinora_shellext.dll` |
//! | [`selection`], [`shellext_ids`] | shared with the `kinora-shellext` DLL (same source files) |
//!
//! On Windows 11 the classic items sit under "Show more options" (top level when the user turned
//! on the classic menu in the Tweaks tool). The first level of the new menu needs a packaged
//! `IExplorerCommand` handler: [`modern`] (off by default).
#![warn(missing_docs)]

// Only the route format ([`actions`]) is platform-neutral; the menu itself is Windows-only.
pub mod actions;
#[cfg(windows)]
pub mod cli;
#[cfg(windows)]
pub mod ipc;
#[cfg(windows)]
pub mod layout;
#[cfg(windows)]
pub mod menu;
#[cfg(windows)]
pub mod modern;
#[cfg(windows)]
pub mod module;
#[cfg(windows)]
pub mod openwith;
#[cfg(windows)]
#[path = "../../kinora-shellext/src/selection.rs"]
pub mod selection;
#[cfg(windows)]
#[path = "../../kinora-shellext/src/ids.rs"]
pub mod shellext_ids;

#[cfg(windows)]
pub use cli::cli;

#[cfg(windows)]
use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
#[cfg(windows)]
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::ExplorerModule::default())]
}
