//! "Now playing" for the notch: Music and Spotify through AppleScript. An app is only asked
//! when it is already running (checked in-process), so Kinora never launches it. The first
//! question makes macOS ask once whether Kinora may control that app.

use std::process::Command;

/// What a player is doing.
#[derive(Clone, Debug, PartialEq)]
pub struct NowPlaying {
    /// `"Music"` or `"Spotify"` (the AppleScript application name).
    pub app: &'static str,
    pub playing: bool,
    pub title: String,
    pub artist: String,
}

const PLAYERS: &[(&str, &str)] = &[("Spotify", "com.spotify.client"), ("Music", "com.apple.Music")];

fn osascript(script: &str) -> Option<String> {
    let out = Command::new("/usr/bin/osascript").arg("-e").arg(script).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Ask the running players; a playing one wins over a paused one. Off the main thread is fine
/// except for the running-app check, which the caller does ([`running_players`]).
pub fn query(running: &[&'static str]) -> Option<NowPlaying> {
    let mut paused = None;
    for app in running {
        let script = format!(
            "tell application \"{app}\"\n\
               set s to player state as string\n\
               if s is \"playing\" or s is \"paused\" then\n\
                 return s & linefeed & (name of current track) & linefeed & (artist of current track)\n\
               end if\n\
             end tell\n\
             return \"\""
        );
        let Some(out) = osascript(&script) else { continue };
        let mut lines = out.lines();
        let state = lines.next().unwrap_or("");
        if state.is_empty() {
            continue;
        }
        let np = NowPlaying {
            app,
            playing: state == "playing",
            title: lines.next().unwrap_or("").to_owned(),
            artist: lines.next().unwrap_or("").to_owned(),
        };
        if np.playing {
            return Some(np);
        }
        paused.get_or_insert(np);
    }
    paused
}

/// Players that are running now (main thread: uses NSRunningApplication).
pub fn running_players() -> Vec<&'static str> {
    PLAYERS.iter().filter(|(_, id)| super::native::app_running(id)).map(|(n, _)| *n).collect()
}

/// Play / pause, next or previous track on `app` (in the background).
pub fn control(app: &'static str, cmd: &'static str) {
    let verb = match cmd {
        "next" => "next track",
        "prev" => "previous track",
        _ => "playpause",
    };
    std::thread::spawn(move || {
        let _ = osascript(&format!("tell application \"{app}\" to {verb}"));
    });
}
