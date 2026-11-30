//! Shell-thread module: the "Explorer menu" Settings page, the listener for menu requests and
//! keeping the registry in step with the settings (`explorer.*`, language changes).
//!
//! `stop()` leaves the menu in place on purpose: it is a persistent, user-chosen integration
//! that starts Kinora when needed (removed by turning it off or `kinora.exe --explorer-uninstall`).

use kinora_shell_core::runtime::Module;
use kinora_shell_core::services;
use kinora_shell_core::settings::{self, button, header, note, toggle};

use crate::actions::ALL;
use crate::{ipc, menu, modern, openwith};

/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Explorer menu";

fn register_page() {
    let mut items = vec![
        header("File Explorer"),
        toggle(menu::KEY, "Add Kinora to the right-click menu", false)
            .hint("Files, folders, folder background and drives. Only for your account; no administrator rights needed."),
        toggle(openwith::KEY, "Offer Kinora in \"Open with\" for PDF files", true)
            .hint("Shows on the first level of the Windows 11 right-click menu. Your default PDF app does not change.")
            .visible_if(menu::wanted),
        toggle(openwith::ARCHIVE_KEY, "Offer Kinora in \"Open with\" for archives (ZIP, 7z, RAR, TAR)", false)
            .hint("Your default app for these files does not change.")
            .visible_if(menu::wanted),
        header("Actions"),
    ];
    for a in ALL {
        items.push(toggle(&a.key(), a.label(), true).hint(a.hint()).visible_if(menu::wanted));
    }
    items.extend([
        note("On Windows 11 the Kinora item is under \"Show more options\" (or Shift+F10). With the classic right-click menu it shows at the top."),
        note("To have Kinora on the first level of the Windows 11 menu, turn on \"Show Kinora in the new Windows 11 menu\" in the Explorer menu tool."),
        button("Use the classic menu", || services::open_tool("tweaks")).hint("Opens Windows tweaks: \"Classic right-click menu\""),
        button("Open Explorer menu", || services::open_tool("explorer-menu")),
    ]);
    settings::page(PAGE, "\u{E8B7}", 62, items);
}

/// The module.
#[derive(Default)]
pub struct ExplorerModule {
    listener: Option<ipc::Listener>,
}

impl Module for ExplorerModule {
    fn id(&self) -> &'static str {
        "explorer"
    }
    fn order(&self) -> i32 {
        175
    }
    fn start(&mut self) {
        register_page();
        self.listener = ipc::Listener::start(ipc::dispatch);
        // Refresh the exe path / labels (written only when something differs).
        let _ = menu::apply();
        crate::cli::sweep_lists(&ipc::dir());
        // Windows 11 menu: follow a moved / updated kinora.exe (worker thread, no prompt).
        modern::maintain();
    }
    fn stop(&mut self) {
        if let Some(l) = self.listener.take() {
            l.stop();
        }
    }
    fn on_setting(&mut self, key: &str) {
        if key.starts_with("explorer.") || key == "general.language" || key == settings::ALL {
            let _ = menu::apply();
        }
    }
}
