//! # kinora-listen
//!
//! **Listen in Kinora**: play only the audio of a YouTube video (or any page yt-dlp supports)
//! inside Kinora — about a tenth of the data of the video, and it keeps playing without a
//! browser. The notch shows it as the "Now listening" activity (`kinora-notch/src/listen.rs`).
//!
//! | Module | What |
//! |---|---|
//! | [`resolve`] | yt-dlp → audio stream address, title, channel, thumbnail, chapters, playlist; expiry |
//! | [`proc`] | hidden, below-normal-priority children in a kill-on-close job; the ffmpeg command line |
//! | [`output`] | cpal shared-mode output on the default device, own volume |
//! | [`player`] | the engine thread, [`player()`] handle, [`Snapshot`], the `"listen.state"` event |
//! | [`smtc`] | media keys + the Windows media flyout |
//! | [`store`] | `%APPDATA%\Kinora\listen.json`: last item + position, volume, speed, queue |
//!
//! yt-dlp and ffmpeg are found (and offered for installation) exactly like the Downloads tool
//! does (`kinora_downloads::video`). Starting to listen pauses the Quran recitation and the
//! Quran starting pauses this player, so the two never play over each other.
//!
//! ## Ways in
//!
//! * `kinora.exe --listen <url>` ([`take_cli`]; a running Kinora gets it through its instance
//!   channel), the browser extension's `play_audio` (kinora-bridge emits `"listen.cmd"`), the
//!   Downloads tool's "Listen (audio only)", a link pasted into the notch panel.
//! * Commands as the shell event `"listen.cmd"` (any thread; [`module`] forwards them):
//!   `play:<url>`, `toggle`, `pause`, `resume`, `close`, `seek:<s>`, `skip:<±s>`, `speed:<x>`,
//!   `volume:<0..1>`, `chapter:<i>`, `next`, `prev`, `playlist`, `continue`, `retry`.
//! * State as the shell event `"listen.state"` (the [`Snapshot`] as JSON, without chapters).
#![warn(missing_docs)]

mod module;
pub mod output;
pub mod player;
pub mod proc;
pub mod resolve;
#[cfg(windows)]
pub mod smtc;
#[cfg(not(windows))]
#[path = "smtc_other.rs"]
pub mod smtc;
pub mod store;

use std::sync::atomic::{AtomicBool, Ordering};

pub use player::{player, Player, Snapshot, State};

use kinora_shell_core::Module;

/// `kinora.exe --listen <url>`.
pub const ARG: &str = "--listen";
/// Hub / `services::open_tool` request: `listen:<url>`.
pub const PREFIX: &str = "listen:";
/// Command event (see the crate docs).
pub const CMD_EVENT: &str = "listen.cmd";
/// Speed choices (the notch cycles through them).
pub const SPEEDS: [f32; 6] = [0.75, 1.0, 1.25, 1.5, 1.75, 2.0];

/// A safe speed (0.75–2, 1 when invalid).
pub fn clamp_speed(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(SPEEDS[0], SPEEDS[SPEEDS.len() - 1])
    } else {
        1.0
    }
}

/// The speed after `cur` in [`SPEEDS`] (wraps around).
pub fn next_speed(cur: f32) -> f32 {
    SPEEDS.iter().copied().find(|s| *s > cur + 0.01).unwrap_or(SPEEDS[0])
}

static QURAN_PLAYING: AtomicBool = AtomicBool::new(false);

/// Is the Quran recitation playing (last `"quran.state"`)?
pub(crate) fn quran_playing() -> bool {
    QURAN_PLAYING.load(Ordering::Relaxed)
}

/// An address this player accepts (http/https, no spaces or control characters).
pub fn is_page_url(s: &str) -> bool {
    kinora_downloads::naming::is_http_url(s.trim())
}

/// Play a page (any thread; errors show in the notch).
pub fn play_url(url: &str) {
    if is_page_url(url) {
        player().play_url(url.trim(), None);
    }
}

/// Open the console that installs yt-dlp (the Downloads tool's flow: the user reads and accepts
/// winget there). False when it could not start: open [`YTDLP_RELEASES`] instead.
pub fn install_ytdlp() -> bool {
    kinora_downloads::video::start_ytdlp_install()
}

/// Open the console that installs ffmpeg (Kinora's recorder uses the same command).
pub fn install_ffmpeg() -> bool {
    kinora_downloads::video::start_ffmpeg_install()
}

/// yt-dlp's releases page (fallback when winget is missing).
pub const YTDLP_RELEASES: &str = kinora_downloads::video::RELEASES_URL;

/// `listen:<url>` requests (from `services::open_tool` / the instance channel). False for other
/// ids or an invalid address.
pub fn handle_request(id: &str) -> bool {
    match id.strip_prefix(PREFIX) {
        Some(u) if is_page_url(u) => {
            play_url(u);
            true
        }
        _ => false,
    }
}

/// Take `--listen <url>` (also `--listen=<url>`) out of the command line (`args` without the
/// program name). Returns the other arguments and the address when it is valid (the value is
/// taken either way, so it is never mistaken for a project path).
pub fn take_cli(args: Vec<String>) -> (Vec<String>, Option<String>) {
    let mut rest = Vec::with_capacity(args.len());
    let mut url = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let value = if a == ARG {
            it.next()
        } else if let Some(v) = a.strip_prefix("--listen=") {
            Some(v.to_owned())
        } else {
            rest.push(a);
            continue;
        };
        if let Some(v) = value {
            let v = v.trim().trim_matches('"').trim().to_owned();
            if url.is_none() && is_page_url(&v) {
                url = Some(v);
            }
        }
    }
    (rest, url)
}

/// Shell-thread modules of this crate (started by the app inside `runtime::spawn_with`).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::ListenModule::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_hand_over() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (rest, u) = take_cli(a(&["--startup", "--listen", "https://www.youtube.com/watch?v=x&list=y"]));
        assert_eq!(rest, a(&["--startup"]));
        assert_eq!(u.as_deref(), Some("https://www.youtube.com/watch?v=x&list=y"));
        let (rest, u) = take_cli(a(&["--listen=\"https://youtu.be/x\"", "C:\\proj"]));
        assert_eq!(rest, a(&["C:\\proj"]));
        assert_eq!(u.as_deref(), Some("https://youtu.be/x"));
        let (rest, u) = take_cli(a(&["--listen", "file:///C:/x.mp3"]));
        assert!(rest.is_empty() && u.is_none(), "invalid address dropped, never a project path");
        let (rest, u) = take_cli(a(&["--listen"]));
        assert!(rest.is_empty() && u.is_none());
        assert!(!handle_request("listen:javascript:alert(1)"));
        assert!(!handle_request("download:https://x"));
    }

    #[test]
    fn speeds() {
        assert_eq!(next_speed(1.0), 1.25);
        assert_eq!(next_speed(2.0), 0.75);
        assert_eq!(next_speed(0.9), 1.0);
        assert_eq!(clamp_speed(5.0), 2.0);
        assert_eq!(clamp_speed(f32::NAN), 1.0);
        assert_eq!(clamp_speed(0.1), 0.75);
    }
}
