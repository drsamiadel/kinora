//! Shell-thread module: the "Tweaks & apps" Settings page. Nothing runs in the background;
//! tweaks are persistent by design (undone from the Tweaks view, never automatically).
//!
//! Settings keys: `tweaks.restorePoint` (false) — offer a restore point before applying;
//! `uninstall.scanLeftovers` (true) — look for leftovers after an uninstaller finished.

use kinora_shell_core::runtime::Module;
use kinora_shell_core::settings::{self, button, header, note, toggle};
use kinora_shell_core::{services, util};

fn register_page() {
    settings::page(
        "Tweaks & apps",
        "\u{E90F}",
        65,
        vec![
            header("Windows tweaks"),
            button("Open Windows tweaks", || services::open_tool("tweaks")).hint("Privacy, ads, Copilot and Recall, background apps, File Explorer and gaming, each with undo"),
            toggle("tweaks.restorePoint", "Create a restore point before applying tweaks", false)
                .hint("Needs administrator rights (one UAC prompt). Windows makes at most one restore point a day."),
            note("Every tweak saves the exact previous values first, so Undo restores your settings, not just the Windows defaults."),
            header("Uninstaller"),
            button("Open Uninstaller", || services::open_tool("uninstall")).hint("Desktop programs and Store apps, with leftover cleanup"),
            toggle("uninstall.scanLeftovers", "Look for leftovers after uninstalling", true)
                .hint("Shows leftover folders, shortcuts and registry keys as a checklist; nothing is removed until you confirm"),
            button("Open registry backups folder", || {
                let d = crate::leftovers::backup_root();
                let _ = std::fs::create_dir_all(&d);
                util::open(&d.to_string_lossy(), "", false);
            })
            .hint("Registry keys removed as leftovers are saved here as .reg files"),
            note("Leftover files and folders go to the Recycle Bin."),
        ],
    );
}

/// The module (Settings page only).
#[derive(Default)]
pub struct TweaksModule;

impl Module for TweaksModule {
    fn id(&self) -> &'static str {
        "tweaks"
    }
    fn order(&self) -> i32 {
        170
    }
    fn start(&mut self) {
        register_page();
    }
    fn stop(&mut self) {}
}
