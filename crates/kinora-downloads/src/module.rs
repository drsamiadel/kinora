//! Shell module: Settings › Downloads, the engine's settings, resume at start, notch toast
//! on completion, a clean stop at exit.

use std::time::Duration;

use kinora_shell_core::settings::{self, choice, folder, header, note, slider, toggle};
use kinora_shell_core::{services, tr, Module};

use crate::{keys, PAGE};

/// Registers the settings page and owns the engine's lifetime.
pub struct DownloadsModule;

fn page() {
    settings::page(
        PAGE,
        "\u{E896}",
        49,
        vec![
            note("Kinora downloads files with several connections at once, resumes after pauses, restarts and lost connections, and never overwrites a file."),
            header("Files"),
            folder(keys::FOLDER, "Save downloads to", "Your Downloads folder"),
            toggle(keys::CATEGORIES, "Sort into folders by type (Video, Music, Documents…)", false),
            header("Speed"),
            slider(keys::CONNECTIONS, "Connections per download", 1.0, 16.0, 1.0, 8.0),
            slider(keys::MAX_ACTIVE, "Downloads at the same time", 1.0, 10.0, 1.0, 3.0),
            toggle(keys::LIMIT, "Limit download speed", false),
            slider(keys::LIMIT_KB, "Speed limit (all downloads)", 64.0, 102_400.0, 64.0, 2048.0).unit("KB/s").visible_if(|| settings::get_bool(keys::LIMIT, false)),
            header("Behaviour"),
            toggle(keys::RESUME, "Resume unfinished downloads when Kinora starts", true),
            toggle(keys::TOAST, "Show a notch toast when a download completes", true),
            toggle(keys::SHA256, "Compute SHA-256 after each download", false),
            toggle(keys::CLIPBOARD, "Offer copied links in Add download", true),
            toggle(keys::PROXY, "Use Windows proxy settings", true),
            header("Video downloads (yt-dlp)"),
            note(crate::video::RIGHTS_NOTE),
            choice(keys::VIDEO_QUALITY, "Default video quality", &["Best quality", "1080p", "720p", "480p", "Audio only (M4A)"], 0)
                .hint("For videos you download from the notch or the browser without opening Downloads"),
            choice(keys::COOKIES, "Use my browser's cookies", &["Off", "Chrome", "Edge", "Firefox"], 0)
                .hint("For sites that need a login (private Facebook / Instagram videos). yt-dlp reads your browser's cookies on this PC; nothing is sent to Kinora."),
        ],
    );
}

impl Module for DownloadsModule {
    fn id(&self) -> &'static str {
        "downloads"
    }

    fn start(&mut self) {
        page();
        let e = crate::engine();
        e.set_on_complete(|s| {
            // The notch's Downloads activity shows its own notice (with Open / Show in folder).
            if settings::get_bool(keys::TOAST, true) && !crate::quick::has_presenter() {
                let name = if s.name.is_empty() { s.url.clone() } else { s.name.clone() };
                services::notch_toast("\u{E896}", &tr("Download complete"), &name, 4000);
            }
        });
        e.kick();
    }

    fn stop(&mut self) {
        crate::engine().shutdown(Duration::from_millis(1500));
    }

    fn on_setting(&mut self, key: &str) {
        if key.starts_with("downloads.") || key == settings::ALL || key == "general.videoFolder" {
            crate::engine().set_config(crate::config_from_settings());
        }
    }
}
