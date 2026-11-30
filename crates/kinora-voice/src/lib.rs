//! # kinora-voice — microphone & audio-device tools
//!
//! See `docs/specs/2026-11-26-kinora-shell-design.md` (Audio). Phase 1:
//!
//! | Feature | Where |
//! |---|---|
//! | Mic mute hotkey (`voice.muteHotkey`, default **Ctrl+Alt+M**), optional "mute every mic" | `mic` (shell thread) |
//! | Push-to-talk (`voice.pushToTalk`: mic rests muted, held key = live) | `mic` |
//! | Click-through "muted" badge in a screen corner, never over a full-screen game unless allowed | `indicator` |
//! | Mute / unmute cues, `"voice.micmute"` runtime event (`"1"` / `"0"`) for the notch | `mic`, `sound` |
//! | Tracks mute changes made by other apps (`IAudioEndpointVolumeCallback`) and device changes | `notify` |
//! | Restores the original mute state on stop; watchdog entry `voice.mic` while it differs | `mic` |
//! | Next output / input device hotkeys, 3 pinned favourites each with hotkeys, notch toast | `devices`, [`policy`] |
//! | Per-app volume (sessions on the default output) for the tool view | [`sessions`], [`set_session_volume`] |
//! | Noise cancellation: physical mic → RNNoise → VB-CABLE (`voice.denoise*`, off by default) | [`denoise`] |
//!
//! The GPUI tool view (`app/src/tools/audio.rs`) only uses the public functions below; they are
//! thread-safe. Slow-ish COM work ([`snapshot`], [`app_icon`]) should run on a background task;
//! setters are queued to an internal low-priority worker and return at once.
//!
//! ## App wiring
//! * `kinora_voice::modules()` inside `runtime::spawn_with`.
//! * `kinora.exe --voice-restore <args>` → [`restore_main`] (the watchdog runs it after a crash
//!   to put muted microphones / the default communications mic back).
#![cfg(windows)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::LazyLock;

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::{runtime, services, settings, Module};
use parking_lot::RwLock;

mod com;
pub mod denoise;
mod devices;
mod indicator;
mod mic;
mod notify;
pub mod policy;
mod sound;
mod worker;

pub use com::{AppIcon, Device, Flow, Session, SYSTEM_KEY};
pub use devices::{favourites, toggle_favourite, MAX_FAVOURITES};

/// Settings keys (all `voice.*`) and default hotkeys.
pub mod keys {
    /// Mute / unmute hotkey.
    pub const MUTE_HOTKEY: &str = "voice.muteHotkey";
    /// Default mute hotkey (Kinora's recorder uses Ctrl+Shift+R / Ctrl+Shift+P).
    pub const DEF_MUTE_HOTKEY: &str = "Ctrl+Alt+M";
    /// Push-to-talk hotkey (`""` = off). While set the mic rests muted.
    pub const PUSH_TO_TALK: &str = "voice.pushToTalk";
    /// Mute every active microphone instead of just the default one(s).
    pub const MUTE_ALL: &str = "voice.muteAll";
    /// Play a cue on mute / unmute.
    pub const SOUNDS: &str = "voice.sounds";
    /// Put changed microphones back when Kinora closes.
    pub const RESTORE_ON_EXIT: &str = "voice.restoreOnExit";
    /// Show the muted badge.
    pub const INDICATOR: &str = "voice.indicator";
    /// Badge corner: 0 top-left, 1 top-right, 2 bottom-left, 3 bottom-right.
    pub const INDICATOR_CORNER: &str = "voice.indicatorCorner";
    /// Allow the badge over a full-screen game's monitor.
    pub const INDICATOR_OVER_GAMES: &str = "voice.indicatorOverGames";
    /// Next output device hotkey.
    pub const NEXT_OUTPUT: &str = "voice.nextOutput";
    /// Default next-output hotkey.
    pub const DEF_NEXT_OUTPUT: &str = "Ctrl+Alt+O";
    /// Next input device hotkey (off by default).
    pub const NEXT_INPUT: &str = "voice.nextInput";
    /// Pinned output endpoint ids (list).
    pub const FAV_OUTPUTS: &str = "voice.favOutputs";
    /// Pinned input endpoint ids (list).
    pub const FAV_INPUTS: &str = "voice.favInputs";
    /// Favourite output hotkeys (slots 1-3, off by default).
    pub const FAV_OUTPUT_HOTKEYS: [&str; 3] = ["voice.favOutput1", "voice.favOutput2", "voice.favOutput3"];
    /// Favourite input hotkeys (slots 1-3, off by default).
    pub const FAV_INPUT_HOTKEYS: [&str; 3] = ["voice.favInput1", "voice.favInput2", "voice.favInput3"];
    /// Toast the new device in the notch.
    pub const TOAST: &str = "voice.toast";
}

/// Command-line switch handled by [`restore_main`].
pub const RESTORE_ARG: &str = "--voice-restore";

/// English title of the Settings page (for `services::open_settings`).
pub const SETTINGS_PAGE: &str = "Mic & audio";

// ---- shared state -----------------------------------------------------------------------------

/// The microphone as the hotkey sees it (the default recording device).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MicStatus {
    /// A recording device exists.
    pub available: bool,
    /// It is muted.
    pub muted: bool,
    /// Its name.
    pub device: String,
    /// Push-to-talk is armed.
    pub push_to_talk: bool,
    /// The push-to-talk key is held right now.
    pub talking: bool,
}

static STATUS: LazyLock<RwLock<MicStatus>> = LazyLock::new(|| RwLock::new(MicStatus::default()));
static CHANGES: AtomicU64 = AtomicU64::new(1);
static RUNNING: AtomicBool = AtomicBool::new(false);

pub(crate) fn bump() {
    CHANGES.fetch_add(1, Ordering::Relaxed);
}

/// Increases whenever something audio-related changed (mute, devices, volumes, favourites).
/// A view compares it with the last value it rendered to know when to refresh.
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

/// Is the shell module running (hotkeys, indicator, event)?
pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

// ---- public API (any thread) --------------------------------------------------------------------

/// Current microphone state. Cheap when the module runs; otherwise queries Windows (COM).
pub fn mic_status() -> MicStatus {
    if is_running() {
        return STATUS.read().clone();
    }
    let Some(id) = com::default_id(Flow::Input) else { return MicStatus::default() };
    let muted = com::endpoint_muted(&id);
    let device = com::devices(Flow::Input).into_iter().find(|d| d.id == id).map(|d| d.name).unwrap_or_default();
    MicStatus { available: muted.is_some(), muted: muted.unwrap_or(false), device, ..Default::default() }
}

/// Toggle the microphone mute (same as the hotkey: cue, indicator, event).
pub fn toggle_mute() {
    if is_running() {
        runtime::post(mic::toggle);
    } else {
        worker::send(worker::Cmd::MicMuted(None));
    }
}

/// Mute / unmute the microphone.
pub fn set_mic_muted(muted: bool) {
    if is_running() {
        runtime::post(move || mic::set_muted(Some(muted)));
    } else {
        worker::send(worker::Cmd::MicMuted(Some(muted)));
    }
}

/// Active devices of `flow` (blocking COM, a few ms).
pub fn devices(flow: Flow) -> Vec<Device> {
    com::devices(flow)
}

/// Make `id` the default device for every role (queued; returns at once).
pub fn set_default_device(id: &str) {
    worker::send(worker::Cmd::SetDefault(id.to_owned()));
}

/// Apps with audio sessions on the default output (blocking COM).
pub fn sessions() -> Vec<Session> {
    com::sessions()
}

/// Set an app's volume 0..1 (queued + coalesced; >0 also unmutes it).
pub fn set_session_volume(key: &str, volume: f32) {
    worker::send(worker::Cmd::Volume(key.to_owned(), volume));
}

/// Mute / unmute an app (queued).
pub fn set_session_muted(key: &str, muted: bool) {
    worker::send(worker::Cmd::Mute(key.to_owned(), muted));
}

/// Icon of an exe as BGRA pixels (blocking; cache it).
pub fn app_icon(exe: &str, size: u32) -> Option<AppIcon> {
    com::app_icon(exe, size)
}

/// Everything the tool view shows, in one blocking call (run it on a background task).
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Microphone.
    pub mic: MicStatus,
    /// Output devices.
    pub outputs: Vec<Device>,
    /// Input devices.
    pub inputs: Vec<Device>,
    /// Per-app volumes.
    pub sessions: Vec<Session>,
    /// [`changes`] when the snapshot was taken.
    pub changes: u64,
}

/// Take a [`Snapshot`] (blocking COM; background task).
pub fn snapshot() -> Snapshot {
    com::ensure_com();
    let changes = changes();
    Snapshot { mic: mic_status(), outputs: com::devices(Flow::Output), inputs: com::devices(Flow::Input), sessions: com::sessions(), changes }
}

/// Watchdog side: `kinora.exe --voice-restore <args>` → call this with `<args>` and exit with
/// the returned code (0 = every microphone was put back).
pub fn restore_main(args: &str) -> i32 {
    com::ensure_com();
    mic::restore_cli(args) + denoise::restore_cli(args)
}

// ---- the shell module -------------------------------------------------------------------------

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(Voice::default()), Box::new(denoise::Denoise)]
}

#[derive(Default)]
struct Voice {
    hotkeys: Vec<HotkeyId>,
}

fn settings_page() {
    use kinora_shell_core::settings::*;
    use keys::*;
    let fav_hint = "Pin favourites in the Mic & audio tool";
    let mut items = vec![
        header("Microphone"),
        hotkey(MUTE_HOTKEY, "Mute / unmute the microphone", DEF_MUTE_HOTKEY),
        hotkey(PUSH_TO_TALK, "Push to talk", "").hint("While set, the mic stays muted except while you hold this key"),
        toggle(MUTE_ALL, "Mute every microphone, not only the default one", false),
        toggle(SOUNDS, "Play a sound on mute / unmute", true),
        toggle(RESTORE_ON_EXIT, "Put microphones back as they were when Kinora closes", true),
        header("Mute indicator"),
        toggle(INDICATOR, "Show a badge while the mic is muted", true),
        choice(INDICATOR_CORNER, "Corner", &["Top left", "Top right", "Bottom left", "Bottom right"], 1).visible_if(|| get_bool(INDICATOR, true)),
        toggle(INDICATOR_OVER_GAMES, "Also over full-screen games", false).visible_if(|| get_bool(INDICATOR, true)),
        header("Audio devices"),
        hotkey(NEXT_OUTPUT, "Next output device", DEF_NEXT_OUTPUT),
        hotkey(NEXT_INPUT, "Next input device", ""),
    ];
    for (i, k) in FAV_OUTPUT_HOTKEYS.iter().enumerate() {
        let label = ["Favourite output 1", "Favourite output 2", "Favourite output 3"][i];
        items.push(hotkey(k, label, "").hint(fav_hint));
    }
    for (i, k) in FAV_INPUT_HOTKEYS.iter().enumerate() {
        let label = ["Favourite input 1", "Favourite input 2", "Favourite input 3"][i];
        items.push(hotkey(k, label, "").hint(fav_hint));
    }
    items.push(toggle(TOAST, "Show the new device in the notch", true));
    items.push(button("Open Mic & audio", || services::open_tool("audio")));
    page(SETTINGS_PAGE, "\u{E720}", 160, items);
}

impl Module for Voice {
    fn id(&self) -> &'static str {
        "voice"
    }
    fn order(&self) -> i32 {
        140
    }
    fn start(&mut self) {
        settings_page();
        mic::start();
        let b = |key: &str, def: &str, f: Box<dyn Fn()>| hotkeys::bind(key, def, f);
        self.hotkeys.push(b(keys::MUTE_HOTKEY, keys::DEF_MUTE_HOTKEY, Box::new(mic::toggle)));
        self.hotkeys.push(b(keys::NEXT_OUTPUT, keys::DEF_NEXT_OUTPUT, Box::new(|| devices::cycle(Flow::Output))));
        self.hotkeys.push(b(keys::NEXT_INPUT, "", Box::new(|| devices::cycle(Flow::Input))));
        for (i, k) in keys::FAV_OUTPUT_HOTKEYS.iter().enumerate() {
            self.hotkeys.push(b(k, "", Box::new(move || devices::favourite(Flow::Output, i))));
        }
        for (i, k) in keys::FAV_INPUT_HOTKEYS.iter().enumerate() {
            self.hotkeys.push(b(k, "", Box::new(move || devices::favourite(Flow::Input, i))));
        }
        RUNNING.store(true, Ordering::SeqCst);
        bump();
    }
    fn stop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
        for id in self.hotkeys.drain(..) {
            hotkeys::unbind(id);
        }
        mic::stop();
    }
    fn on_setting(&mut self, key: &str) {
        if key == settings::ALL || key.starts_with("voice.") {
            // Our hotkey keys don't contain ".hotkey", so the runtime doesn't reload them for us.
            hotkeys::reload();
            mic::on_setting(key);
            bump();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kinora_shell_core::hotkeys::Combo;

    #[test]
    fn default_hotkeys_parse_and_dont_collide() {
        let mute = Combo::parse(keys::DEF_MUTE_HOTKEY);
        let next = Combo::parse(keys::DEF_NEXT_OUTPUT);
        assert!(mute.valid() && next.valid());
        assert_eq!(mute.to_string(), "Ctrl+Alt+M");
        assert_eq!(next.to_string(), "Ctrl+Alt+O");
        // Kinora's recorder hotkeys.
        for taken in ["Ctrl+Shift+R", "Ctrl+Shift+P"] {
            assert_ne!(mute, Combo::parse(taken));
            assert_ne!(next, Combo::parse(taken));
        }
    }

    #[test]
    fn keys_are_prefixed() {
        let mut all = vec![
            keys::MUTE_HOTKEY,
            keys::PUSH_TO_TALK,
            keys::MUTE_ALL,
            keys::SOUNDS,
            keys::RESTORE_ON_EXIT,
            keys::INDICATOR,
            keys::INDICATOR_CORNER,
            keys::INDICATOR_OVER_GAMES,
            keys::NEXT_OUTPUT,
            keys::NEXT_INPUT,
            keys::FAV_OUTPUTS,
            keys::FAV_INPUTS,
            keys::TOAST,
        ];
        all.extend(keys::FAV_OUTPUT_HOTKEYS);
        all.extend(keys::FAV_INPUT_HOTKEYS);
        assert!(all.iter().all(|k| k.starts_with("voice.")));
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n);
    }
}
