//! The browser extension's files, embedded in kinora.exe so "Open the extension folder" works
//! wherever Kinora is installed: they are written to `%APPDATA%\Kinora\browser-extension`
//! (a stable folder for Chrome's "Load unpacked"; refreshed when Kinora is updated) and that
//! folder is opened in Explorer. Kinora never installs the extension itself.

use std::path::{Path, PathBuf};

macro_rules! files {
    ($($p:literal),* $(,)?) => {
        /// (relative path, contents) of every file of the extension.
        pub const FILES: &[(&str, &[u8])] = &[$(($p, include_bytes!(concat!("../../../browser-extension/", $p)))),*];
    };
}

files!(
    "manifest.json",
    "background.js",
    "youtube_audio.js",
    "popup.html",
    "popup.css",
    "popup.js",
    "gallery.html",
    "gallery.css",
    "gallery.js",
    "focus.html",
    "focus.css",
    "focus.js",
    "focus_sites.js",
    "lib/audio_url.js",
    "lib/bridge.js",
    "lib/capture.js",
    "lib/config.js",
    "lib/focus.js",
    "lib/inject.js",
    "lib/sync.js",
    "_locales/en/messages.json",
    "_locales/ar/messages.json",
    "icons/icon16.png",
    "icons/icon32.png",
    "icons/icon48.png",
    "icons/icon128.png",
);

/// `<data>\browser-extension`.
pub fn folder_in(data: &Path) -> PathBuf {
    data.join("browser-extension")
}

/// Write the extension into `dir` (only files whose contents differ). Returns `dir`.
pub fn write_to(dir: &Path) -> std::io::Result<PathBuf> {
    for (rel, data) in FILES {
        let p = dir.join(rel.replace('/', "\\"));
        if std::fs::read(&p).is_ok_and(|cur| cur == *data) {
            continue;
        }
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&p, data)?;
    }
    Ok(dir.to_path_buf())
}

/// Write the extension to `%APPDATA%\Kinora\browser-extension` and open the folder.
#[cfg(windows)]
pub fn open_folder() -> Result<PathBuf, String> {
    let dir = write_to(&folder_in(&kinora_shell_core::util::data_dir())).map_err(|e| e.to_string())?;
    kinora_shell_core::util::open(&dir.display().to_string(), "", false);
    Ok(dir)
}

/// Keep an already written copy up to date (Kinora was updated). Never creates the folder.
pub fn refresh_existing() {
    let dir = folder_in(&kinora_shell_core::util::data_dir());
    if dir.join("manifest.json").is_file() {
        let _ = write_to(&dir);
    }
}
