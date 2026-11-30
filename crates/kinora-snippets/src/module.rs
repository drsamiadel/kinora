//! Shell-thread module: the "Text expander" settings page and the engine's lifetime.

use kinora_shell_core::settings::{self, button, header, hotkey, list, note, slider, toggle};
use kinora_shell_core::{services, Module};

use crate::engine::{self, KEY_ENABLED, KEY_EXCLUDE, KEY_PASTE_OVER, KEY_PAUSE};

/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Text expander";
/// Settings key: put the clipboard back after pasting a snippet.
pub const KEY_RESTORE: &str = "snippets.restoreClipboard";

/// The module.
pub struct SnippetsModule;

impl Module for SnippetsModule {
    fn id(&self) -> &'static str {
        "snippets"
    }
    fn start(&mut self) {
        if !settings::has(KEY_EXCLUDE) {
            settings::set_list(KEY_EXCLUDE, engine::EXCLUDE_DEFAULT);
        }
        settings::page(
            PAGE,
            "\u{E8D2}",
            76,
            vec![
                toggle(KEY_ENABLED, "Expand snippets as I type", true).hint("Type a trigger such as ;sig anywhere and it becomes your text"),
                button("Edit snippets", || services::open_tool("snippets")),
                hotkey(KEY_PAUSE, "Pause or resume", ""),
                header("Inserting"),
                slider(KEY_PASTE_OVER, "Paste through the clipboard above", 10.0, 200.0, 10.0, 40.0)
                    .unit("characters")
                    .hint("Shorter single-line text is typed; longer or multi-line text is pasted"),
                toggle(KEY_RESTORE, "Put the clipboard back after pasting", true),
                header("Where it stays off"),
                list(KEY_EXCLUDE, "Excluded apps", || services::open_tool("snippets")),
                note("Never in games, in password boxes (when the app marks them) or in the excluded apps."),
            ],
        );
        engine::sync();
    }
    fn stop(&mut self) {
        engine::shutdown();
    }
    fn on_setting(&mut self, key: &str) {
        if key == settings::ALL || key.starts_with("snippets.") {
            engine::sync();
        }
    }
}
