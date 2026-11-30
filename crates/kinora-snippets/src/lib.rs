//! # kinora-snippets
//!
//! Text expander (logic; the GPUI view is `app/src/tools/snippets.rs`): type a trigger such as
//! `;sig` anywhere and it is replaced by your text — multi-line, Arabic, with `{date}`,
//! `{time}`, `{clipboard}` and `{cursor}` placeholders.
//!
//! | Module | What |
//! |---|---|
//! | [`store`] | the snippet list (`snippets.json`), import / export, revision counter |
//! | [`matcher`] | rolling buffer of typed characters, trigger matching |
//! | [`expand`] | placeholders |
//! | [`engine`] | shell thread: keyboard listener (`hotkeys::listen`), layout-aware translation, replacement |
//! | [`clip`] | clipboard save / set / restore for pasting long snippets |
//! | [`module`] | shell-thread module: the "Text expander" settings page |
//!
//! Never active in games (`services::game_active`), password fields (best effort) or excluded
//! apps; pausable with a hotkey.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod clip;
pub mod engine;
pub mod expand;
pub mod matcher;
pub mod module;
pub mod store;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::SnippetsModule)]
}
