//! Shell-thread module: the "Quran" Settings page, optional global hotkeys, the `"quran.cmd"`
//! command listener and "pause when Game Mode starts".

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::runtime::{self, ListenerId, Module};
use kinora_shell_core::settings::{self, button, choice, header, hotkey, note, slider, toggle};

use crate::player::{enforce_cache_cap, player, player_started};
use crate::{keys, library, RECITERS, TRANSLATIONS};

/// Settings page title (also the `services::open_settings` id).
pub const PAGE: &str = "Quran";

/// The Quran module (see the crate docs).
#[derive(Default)]
pub struct QuranModule {
    hotkeys: Vec<HotkeyId>,
    listeners: Vec<ListenerId>,
}

fn page() {
    let reciters: Vec<&str> = RECITERS.iter().map(|r| r.1).collect();
    let translations: Vec<&str> = TRANSLATIONS.iter().map(|t| t.1).collect();
    settings::page(
        PAGE,
        "\u{E736}",
        65,
        vec![
            header("Playback"),
            choice(keys::RECITER_IDX, "Reciter", &reciters, 0).hint("More reciters are in the Quran tool."),
            choice(keys::TRANSLATION_IDX, "Translation", &translations, 1),
            choice(keys::REPEAT_AYAH, "Repeat each ayah", &["Off", "2 times", "3 times", "5 times", "10 times", "Forever"], 0),
            toggle(keys::REPEAT_RANGE, "Repeat the surah or range", false),
            choice(keys::SPEED, "Speed", &["0.75×", "0.9×", "1×", "1.1×", "1.25×", "1.5×"], 2),
            slider(keys::VOLUME, "Volume", 0.0, 100.0, 5.0, 80.0).unit("%"),
            toggle(keys::AUTO_NEXT, "Continue to the next surah", true),
            toggle(keys::BASMALA, "Recite the basmala before each surah", true),
            toggle(keys::PAUSE_IN_GAMES, "Pause when Game Mode starts", false),
            toggle(keys::MEDIA_CONTROLS, "Control with media keys", true)
                .hint("Play/Pause, Next and Previous keys control the recitation, and Windows shows it with other media"),
            header("Notch"),
            toggle(keys::NOTCH_AYAH, "Show the playing ayah in the notch", true),
            toggle(keys::NOTCH_TRANSLATION, "Show the translation in the notch", false),
            slider(keys::NOTCH_SIZE, "Notch text size", 12.0, 28.0, 1.0, 16.0).unit("px"),
            header("Reader"),
            toggle(keys::SHOW_TRANSLATION, "Show the translation under each ayah", true),
            slider(keys::READER_SIZE, "Reader text size", 20.0, 44.0, 2.0, 28.0).unit("px"),
            header("Shortcuts"),
            hotkey(keys::HOTKEY_PLAY, "Play / pause", ""),
            hotkey(keys::HOTKEY_NEXT, "Next ayah", ""),
            hotkey(keys::HOTKEY_PREV, "Previous ayah", ""),
            header("Storage"),
            choice(keys::CACHE_MB, "Audio cache size", &["250 MB", "500 MB", "1 GB", "2 GB", "5 GB", "Unlimited"], 2)
                .hint("Surahs downloaded for offline listening are always kept."),
            button("Clear Quran cache", clear_cache),
            note("Text and recitations: alquran.cloud (free API)."),
        ],
    );
}

/// Stop playback and delete every cached text and recitation (background thread).
pub fn clear_cache() {
    if player_started() {
        player().stop();
    }
    let _ = std::thread::Builder::new().name("kinora-quran-clear".into()).spawn(|| {
        crate::background_thread();
        if let Err(e) = library::cache().clear() {
            log::warn!("quran: clear cache: {e}");
        }
        library::reset();
        kinora_shell_core::services::notify("Quran", &kinora_shell_core::tr("Quran cache cleared"));
    });
}

impl Module for QuranModule {
    fn id(&self) -> &'static str {
        "quran"
    }

    fn start(&mut self) {
        page();
        self.hotkeys = vec![
            hotkeys::bind(keys::HOTKEY_PLAY, "", || player().toggle()),
            hotkeys::bind(keys::HOTKEY_NEXT, "", || player().next()),
            hotkeys::bind(keys::HOTKEY_PREV, "", || player().prev()),
        ];
        self.listeners = vec![
            runtime::on("quran.cmd", |p| {
                if !player().command(p) {
                    log::warn!("quran.cmd: unknown command {p:?}");
                }
            }),
            runtime::on("game.start", |_| {
                if settings::get_bool(keys::PAUSE_IN_GAMES, false) && player_started() && player().snapshot().playing {
                    player().pause();
                }
            }),
        ];
    }

    fn stop(&mut self) {
        for h in self.hotkeys.drain(..) {
            hotkeys::unbind(h);
        }
        for l in self.listeners.drain(..) {
            runtime::off(l);
        }
        if player_started() {
            player().stop();
        }
    }

    fn on_setting(&mut self, key: &str) {
        let all = key == settings::ALL;
        if key == keys::RECITER_IDX || all {
            let i = settings::get_int(keys::RECITER_IDX, 0).clamp(0, RECITERS.len() as i32 - 1) as usize;
            if settings::has(keys::RECITER_IDX) && crate::reciter() != RECITERS[i].0 && (!all || !settings::has(keys::RECITER)) {
                settings::set_str(keys::RECITER, RECITERS[i].0);
            }
        }
        if key == keys::TRANSLATION_IDX || all {
            let i = settings::get_int(keys::TRANSLATION_IDX, 1).clamp(0, TRANSLATIONS.len() as i32 - 1) as usize;
            if settings::has(keys::TRANSLATION_IDX) && crate::translation() != TRANSLATIONS[i].0 && (!all || !settings::has(keys::TRANSLATION)) {
                settings::set_str(keys::TRANSLATION, TRANSLATIONS[i].0);
            }
        }
        if key == keys::CACHE_MB {
            enforce_cache_cap();
        }
        if key == keys::MEDIA_CONTROLS || all {
            crate::smtc::refresh();
        }
        if (all || (key.starts_with("quran.") && key != keys::LAST)) && player_started() {
            player().apply_settings();
        }
    }
}
