//! # kinora-downloads
//!
//! Kinora's download manager:
//!
//! * HTTP / HTTPS downloads with up to 16 connections into one pre-allocated sparse
//!   `<name>.kpart` file, dynamic splitting when a connection finishes early, a single
//!   connection when the server has no ranges ([`engine`], [`segment`]);
//! * resume after pause, app restart and network loss (backoff retries), validated with
//!   ETag / Last-Modified / size; "Refresh address" for expired links ([`state`]);
//! * queue with a maximum of simultaneous downloads, one global speed limit ([`limiter`]);
//! * names from `Content-Disposition` (RFC 6266 / 5987, Arabic names) or the URL, sanitized,
//!   never overwriting (" (2)"), optional category subfolders ([`naming`]);
//! * optional SHA-256 ([`checksum`]);
//! * video pages (YouTube, Facebook, …) through an installed yt-dlp ([`video`]);
//! * `kinora.exe --download <url>` / `--download-video <url>` hand-over ([`take_cli`]);
//! * silent starts from the notch / browser / a second launch, shown in the notch ([`quick`]).
//!
//! The GPUI page lives in `app/src/tools/downloads.rs`; it talks to [`engine()`] and waits on
//! [`SIGNAL`]. Nothing here blocks the caller: network, disk and yt-dlp run on the engine's
//! own low-priority threads.
#![warn(missing_docs)]

pub mod checksum;
pub mod engine;
pub mod http;
pub mod limiter;
pub mod module;
pub mod naming;
pub mod quick;
pub mod segment;
pub mod signal;
pub mod state;
pub mod video;

use std::path::PathBuf;
use std::sync::OnceLock;

use kinora_shell_core::{settings, Module};

pub use engine::{Config, Engine, NewDownload, Phase, Snapshot};
pub use state::{Kind, Status};

/// Bumped whenever the list or a download's state changes (the view awaits it).
pub static SIGNAL: signal::Signal = signal::Signal::new();

/// Settings page title.
pub const PAGE: &str = "Downloads";

/// Settings keys.
pub mod keys {
    /// Folder for downloads (`""` = the user's Downloads folder).
    pub const FOLDER: &str = "downloads.folder";
    /// Category subfolders (default off).
    pub const CATEGORIES: &str = "downloads.categories";
    /// Connections per download (1–16, default 8).
    pub const CONNECTIONS: &str = "downloads.connections";
    /// Simultaneous downloads (1–10, default 3).
    pub const MAX_ACTIVE: &str = "downloads.maxActive";
    /// Speed limit on (default off).
    pub const LIMIT: &str = "downloads.limit";
    /// Speed limit, KB/s (default 2048).
    pub const LIMIT_KB: &str = "downloads.limitKb";
    /// Resume unfinished downloads at start (default on).
    pub const RESUME: &str = "downloads.resumeAtStart";
    /// Notch toast on completion (default on).
    pub const TOAST: &str = "downloads.toast";
    /// SHA-256 after each download (default off).
    pub const SHA256: &str = "downloads.sha256";
    /// Offer copied links (default on).
    pub const CLIPBOARD: &str = "downloads.clipboard";
    /// Use Windows proxy settings (default on).
    pub const PROXY: &str = "downloads.systemProxy";
    /// yt-dlp `--cookies-from-browser` (0 off, 1 Chrome, 2 Edge, 3 Firefox).
    pub const COOKIES: &str = "downloads.videoCookies";
    /// Quality of videos started from the notch / browser without the Downloads page
    /// (index into [`crate::quick::QUALITY_CHOICES`]: Best, 1080p, 720p, 480p, Audio M4A).
    pub const VIDEO_QUALITY: &str = "downloads.videoQuality";
}

/// The user's Downloads folder (known folder, else `%USERPROFILE%\Downloads`).
#[cfg(not(windows))]
pub fn default_download_dir() -> PathBuf {
    kinora_shell_core::util::downloads_dir()
}

/// The user's Downloads folder (known folder, else `%USERPROFILE%\Downloads`).
#[cfg(windows)]
pub fn default_download_dir() -> PathBuf {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is freed after copying.
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None) {
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as *const _));
            if let Some(s) = s {
                return PathBuf::from(s);
            }
        }
    }
    std::env::var("USERPROFILE").map(|h| PathBuf::from(h).join("Downloads")).unwrap_or_else(|_| std::env::temp_dir())
}

/// Folder for new downloads (Settings › Downloads, else the Downloads folder).
pub fn download_dir() -> PathBuf {
    let s = settings::get_str(keys::FOLDER, "");
    let s = s.trim();
    if s.is_empty() {
        default_download_dir()
    } else {
        PathBuf::from(s)
    }
}

/// Kinora's videos folder (Settings › General), for "Save to: Videos folder".
pub fn videos_dir() -> PathBuf {
    kinora_project::recordings_root()
}

/// `%APPDATA%\Kinora\downloads`.
pub fn state_dir() -> PathBuf {
    kinora_shell_core::util::data_dir().join("downloads")
}

/// Engine settings from Settings › Downloads.
pub fn config_from_settings() -> Config {
    let limit = if settings::get_bool(keys::LIMIT, false) { (settings::get_num(keys::LIMIT_KB, 2048.0).clamp(16.0, 10_000_000.0) * 1024.0) as u64 } else { 0 };
    Config {
        state_dir: state_dir(),
        download_dir: download_dir(),
        connections: settings::get_num(keys::CONNECTIONS, 8.0).round().clamp(1.0, 16.0) as usize,
        max_active: settings::get_num(keys::MAX_ACTIVE, 3.0).round().clamp(1.0, 10.0) as usize,
        speed_limit: limit,
        categories: settings::get_bool(keys::CATEGORIES, false),
        system_proxy: settings::get_bool(keys::PROXY, true),
        sha256: settings::get_bool(keys::SHA256, false),
        resume_at_start: settings::get_bool(keys::RESUME, true),
        ..Config::default()
    }
}

/// yt-dlp cookies choice from Settings.
pub fn video_cookies() -> video::Cookies {
    video::Cookies::from_index(settings::get_int(keys::COOKIES, 0))
}

/// The app's engine (created on first use from the settings; saved downloads are loaded and
/// queued ones start).
pub fn engine() -> &'static Engine {
    static E: OnceLock<Engine> = OnceLock::new();
    E.get_or_init(|| {
        let e = Engine::new(config_from_settings());
        e.kick();
        e
    })
}

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::DownloadsModule)]
}

/// `kinora.exe --download <url>`: queue a file.
pub const ARG: &str = "--download";
/// `kinora.exe --download-video <url>`: open "Download video" for a page.
pub const VIDEO_ARG: &str = "--download-video";

/// Hub tool request for a file hand-over: `download:<url>`.
pub const FILE_PREFIX: &str = "download:";
/// Hub tool request for a video hand-over: `download-video:<url>`.
pub const VIDEO_PREFIX: &str = "download-video:";

/// Take `--download <url>` / `--download-video <url>` (also `--download=<url>`) out of the
/// command line (`args` without the program name). Returns the remaining arguments and the
/// hub request (`download:<url>` / `download-video:<url>`) when the address is valid.
pub fn take_cli(args: Vec<String>) -> (Vec<String>, Option<String>) {
    let mut rest = Vec::with_capacity(args.len());
    let mut req = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let (prefix, value) = if a == ARG || a == VIDEO_ARG {
            (if a == ARG { FILE_PREFIX } else { VIDEO_PREFIX }, it.next())
        } else if let Some(v) = a.strip_prefix("--download=") {
            (FILE_PREFIX, Some(v.to_owned()))
        } else if let Some(v) = a.strip_prefix("--download-video=") {
            (VIDEO_PREFIX, Some(v.to_owned()))
        } else {
            rest.push(a);
            continue;
        };
        if let Some(v) = value {
            let v = v.trim().trim_matches('"').to_owned();
            if req.is_none() && naming::is_http_url(&v) {
                req = Some(format!("{prefix}{v}"));
            }
        }
    }
    (rest, req)
}

/// Split a hub request from [`take_cli`]: `(is_video, url)`.
pub fn parse_request(id: &str) -> Option<(bool, String)> {
    let (video, url) = if let Some(u) = id.strip_prefix(VIDEO_PREFIX) {
        (true, u)
    } else {
        (false, id.strip_prefix(FILE_PREFIX)?)
    };
    naming::is_http_url(url).then(|| (video, url.trim().to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_hand_over() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (rest, r) = take_cli(a(&["--startup", "--download", "https://x.org/a b.zip"]));
        assert_eq!(rest, a(&["--startup"]));
        assert_eq!(r.as_deref(), Some("download:https://x.org/a b.zip"));
        let (rest, r) = take_cli(a(&["--download-video", "https://youtu.be/x", "C:\\proj"]));
        assert_eq!(rest, a(&["C:\\proj"]));
        assert_eq!(parse_request(&r.unwrap()), Some((true, "https://youtu.be/x".into())));
        let (_, r) = take_cli(a(&["--download=https://x.org/f"]));
        assert_eq!(parse_request(&r.unwrap()), Some((false, "https://x.org/f".into())));
        // invalid addresses are dropped, but the value is still not taken as a project path
        let (rest, r) = take_cli(a(&["--download", "file:///C:/x"]));
        assert!(rest.is_empty() && r.is_none());
        assert_eq!(parse_request("download:javascript:x"), None);
        assert_eq!(parse_request("other"), None);
    }
}
