//! Settings page "Send to phone" (no background work: the server only runs while a share
//! window is open).

use kinora_shell_core::settings::{self, button, header, note, slider, text, toggle};
use kinora_shell_core::{services, tr, Module};

use crate::{firewall, keys, PAGE};

/// Registers the Settings page.
pub struct ShareModule;

fn firewall_action(add: bool) {
    // Elevation waits for the UAC prompt: never on the shell thread.
    let _ = std::thread::Builder::new().name("kinora-share-fw".into()).spawn(move || {
        let r = firewall::request(add);
        let title = tr(PAGE);
        match (r, add) {
            (Ok(()), true) => services::notify(&title, &tr("Firewall rule added: phones on your private network can connect.")),
            (Ok(()), false) => services::notify(&title, &tr("Kinora's firewall rule was removed.")),
            (Err(e), _) => services::notify_important(&title, &tr(&e)),
        }
    });
}

impl Module for ShareModule {
    fn id(&self) -> &'static str {
        "share"
    }

    fn start(&mut self) {
        settings::page(
            PAGE,
            "\u{E8EA}",
            48,
            vec![
                note("Send files to a phone on the same Wi-Fi: right-click files → Kinora → Send to phone, or open the tool in the hub, then scan the QR code."),
                header("Sharing"),
                slider(keys::MINUTES, "Stop sharing after", 1.0, 60.0, 1.0, 10.0).unit("min"),
                toggle(keys::UPLOAD, "Let the phone send files to this PC", false),
                slider(keys::MAX_UPLOAD_MB, "Largest file from the phone", 10.0, 8192.0, 10.0, 2048.0).unit("MB").visible_if(|| settings::get_bool(keys::UPLOAD, false)),
                text(keys::FOLDER, "Folder for received files", "").hint("Empty: Downloads\\From phone"),
                header("Windows Firewall"),
                note("If the phone cannot open the page, Windows Firewall is blocking it. Kinora can add one rule for kinora.exe on private networks only (asks for administrator permission once)."),
                button("Allow Kinora on private networks", || firewall_action(true)),
                button("Remove Kinora's firewall rule", || firewall_action(false)).visible_if(firewall::has_our_rule),
            ],
        );
    }

    fn stop(&mut self) {}
}
