//! Recorder preferences. They live in the shared shell settings store (`rec.*` keys, see
//! [`kinora_notch::recprefs`]) so the notch's Record panel and the recorder window share them.
//! The old `%APPDATA%\Kinora\settings.json` is migrated once.

use kinora_shell_core::settings as store;
use std::path::PathBuf;

pub use kinora_notch::recprefs::{RecMode as SourceMode, RecPrefs as Settings};

/// `%APPDATA%\Kinora` (log file, old settings file).
pub fn config_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Kinora")
}

/// Move the old recorder file into the shell store (once: only while no `rec.*` key exists).
/// The old file is renamed to `settings.json.migrated`.
pub fn migrate() {
    if Settings::stored() {
        return;
    }
    let old = config_dir().join("settings.json");
    let Ok(text) = std::fs::read_to_string(&old) else { return };
    match serde_json::from_str::<Settings>(&text) {
        Ok(s) => {
            s.save();
            store::save();
            let _ = std::fs::rename(&old, config_dir().join("settings.json.migrated"));
            log::info!("recorder settings migrated to {}", store::path().display());
        }
        Err(e) => log::warn!("old recorder settings unreadable: {e}"),
    }
}
