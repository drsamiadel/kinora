//! Thread-safe API for the GPUI views (`app/src/tools/game.rs`, `profiles.rs`).
//!
//! * Read: [`status`] (cheap clone) and [`version`] (bumped on every change — poll it while the
//!   view is open and re-read [`status`] when it moved), [`libraries`].
//! * Commands are posted to the shell thread: [`toggle_game_mode`], [`end_session`],
//!   [`toggle_hud`], [`apply_profile_now`], [`stop_profile`], [`refresh_libraries`].
//! * Settings (`game.*`, profiles via [`crate::profiles::load`] / [`crate::profiles::save`]) are
//!   written directly with `kinora_shell_core::settings`; the module reacts by itself.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use kinora_shell_core::runtime;

use crate::boost::AppliedInfo;

/// The running game.
#[derive(Clone, Debug, Default)]
pub struct GameInfo {
    /// Display name.
    pub name: String,
    /// Exe path.
    pub exe: String,
    /// Process id.
    pub pid: u32,
    /// Why it counts as a game (English label, translate with `tr`).
    pub why: &'static str,
    /// Started with the shortcut.
    pub manual: bool,
    /// Seconds since the session started (at the time of the snapshot).
    pub secs: f64,
}

/// One finished game session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Game name.
    pub name: String,
    /// Length in seconds.
    pub secs: f64,
    /// Average FPS (only measured while the HUD was on).
    pub avg_fps: Option<f64>,
    /// Bytes freed by the RAM step.
    pub freed: u64,
}

/// The app profile in effect.
#[derive(Clone, Debug, Default)]
pub struct ProfileState {
    /// Profile id.
    pub id: u64,
    /// Display name.
    pub name: String,
    /// Process it follows (0 = applied by hand without the app running).
    pub pid: u32,
    /// Applied with "Apply now".
    pub manual: bool,
}

/// Everything the views show.
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// Current game session.
    pub game: Option<GameInfo>,
    /// What Game Mode changed for it.
    pub game_applied: AppliedInfo,
    /// Current app profile.
    pub profile: Option<ProfileState>,
    /// What the profile changed.
    pub profile_applied: AppliedInfo,
    /// Last finished session.
    pub last: Option<SessionSummary>,
    /// Sessions since Kinora started.
    pub sessions: u32,
    /// Seconds played since Kinora started.
    pub played_secs: f64,
    /// HUD visible.
    pub hud: bool,
    /// Kinora runs as administrator (FPS, standby purge).
    pub elevated: bool,
    /// The shell module is running.
    pub running: bool,
    /// Active power plan name (refreshed on changes).
    pub power_plan: String,
}

static STATUS: LazyLock<Mutex<Status>> = LazyLock::new(|| Mutex::new(Status::default()));
static VERSION: AtomicU64 = AtomicU64::new(1);

/// Snapshot of the current status.
pub fn status() -> Status {
    STATUS.lock().clone()
}

/// Change counter; re-read [`status`] when it moved.
pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

pub(crate) fn bump() {
    VERSION.fetch_add(1, Ordering::SeqCst);
}

pub(crate) fn update(f: impl FnOnce(&mut Status)) {
    f(&mut STATUS.lock());
    bump();
}

pub(crate) fn set_hud(on: bool) {
    update(|s| s.hud = on);
}

/// Detected game libraries: (kind, folder).
pub fn libraries() -> Vec<(&'static str, String)> {
    crate::detect::roots().into_iter().map(|r| (crate::lists::library_kind(&r), r)).collect()
}

/// Re-scan the game libraries (background thread).
pub fn refresh_libraries() {
    crate::detect::refresh_libraries_async();
}

/// Like the Game Mode shortcut: start for the foreground app, or end the running session.
pub fn toggle_game_mode() {
    runtime::post(|| crate::module::with_or_defer(|e| e.toggle_manual()));
}

/// End the running game session (with summary).
pub fn end_session() {
    runtime::post(|| crate::module::with_or_defer(|e| e.end_by_user()));
}

/// Show / hide the HUD.
pub fn toggle_hud() {
    runtime::post(|| crate::module::with_or_defer(|e| e.toggle_overlay()));
}

/// Apply profile `id` now ("test"). It follows the app's process if it runs (restored when it
/// exits), otherwise it stays until [`stop_profile`].
pub fn apply_profile_now(id: u64) {
    runtime::post(move || crate::module::with_or_defer(move |e| e.test_profile(id)));
}

/// Restore the profile in effect.
pub fn stop_profile() {
    runtime::post(|| crate::module::with_or_defer(|e| e.end_profile()));
}

/// A running app (for the profile picker).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    /// Display name.
    pub name: String,
    /// Full exe path.
    pub exe: String,
}

/// Apps with a visible window, one per exe, sorted by name. Blocking (a few ms to ~100 ms):
/// call from a background thread.
pub fn running_apps() -> Vec<RunningApp> {
    use std::collections::BTreeMap;
    // Start-menu names need COM; pool threads may not have it yet (kept for the thread's life).
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    let mut by_exe: BTreeMap<String, RunningApp> = BTreeMap::new();
    for pid in crate::module::pids_with_windows() {
        let exe = kinora_shell_core::shell::exe_of(pid);
        if exe.is_empty() {
            continue;
        }
        let key = exe.to_lowercase();
        let name = crate::lists::exe_name(&key);
        if pid == std::process::id() || crate::lists::is_system(&name) || by_exe.contains_key(&key) {
            continue;
        }
        let display = crate::detect::friendly_name(None, &exe);
        by_exe.insert(key, RunningApp { name: display, exe });
    }
    let mut v: Vec<RunningApp> = by_exe.into_values().collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}
