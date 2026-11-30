//! The Game Mode shell module: event-driven game detection, session lifetime, app profiles,
//! hotkeys and the settings page.
//!
//! * Detection runs only on window events (`shell::listen`: created / activated) plus two
//!   one-shot re-checks for games that go full screen a moment after starting.
//! * **While a game runs nothing is done** except waiting for its process to exit (a thread-pool
//!   wait, no polling) and remembering its window; app profiles are not evaluated either.
//! * A session applies the built-in "games" profile ([`Plan::games`]); app profiles apply
//!   [`Plan::from_profile`] — both through [`boost`], restored on exit, stop or crash.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM};
use windows::Win32::System::Threading::{
    OpenProcess, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    WT_EXECUTEONLYONCE,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible};

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::runtime::{self, Module, TimerId};
use kinora_shell_core::{services, settings, shell, tr, trf, util};

use crate::boost::{self, Applied, Plan};
use crate::detect::{self, Why};
use crate::profiles::{self, Profile};
use crate::{api, fps, hud, intro, lists, power};

const GAME_GLYPH: &str = "\u{E7FC}";
const PROFILE_GLYPH: &str = "\u{E9F5}";

static GAME_ACTIVE: AtomicBool = AtomicBool::new(false);

// ---- process exit waits -------------------------------------------------------------------------------

/// A thread-pool wait on a process handle; the callback posts the token to the shell thread.
struct ProcWatch {
    proc_: HANDLE,
    wait: HANDLE,
}

unsafe extern "system" fn on_exit_cb(ctx: *mut core::ffi::c_void, _timeout: bool) {
    let tok = ctx as usize as u64;
    runtime::post(move || with_or_defer(move |e| e.on_exit(tok)));
}

impl ProcWatch {
    fn new(pid: u32, tok: u64) -> Option<ProcWatch> {
        unsafe {
            let p = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut wait = HANDLE::default();
            if RegisterWaitForSingleObject(&mut wait, p, Some(on_exit_cb), Some(tok as usize as *const _), INFINITE, WT_EXECUTEONLYONCE).is_err() {
                let _ = CloseHandle(p);
                return None;
            }
            Some(ProcWatch { proc_: p, wait })
        }
    }
}

impl Drop for ProcWatch {
    fn drop(&mut self) {
        unsafe {
            // Waits for a running callback (it only posts) so the handle is never used after close.
            let _ = UnregisterWaitEx(self.wait, Some(INVALID_HANDLE_VALUE));
            let _ = CloseHandle(self.proc_);
        }
    }
}

/// Processes owning a visible top-level window (any thread).
pub(crate) fn pids_with_windows() -> Vec<u32> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let v = &mut *(lp.0 as *mut Vec<u32>);
                if pid != 0 && !v.contains(&pid) {
                    v.push(pid);
                }
            }
        }
        BOOL(1)
    }
    let mut v: Vec<u32> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// Running processes whose exe matches a profile rule (newest pid last).
fn running_matches(rule: &str, skip: u32) -> Vec<(u32, String)> {
    let by_name = !lists::norm_path(rule).contains('\\');
    let want = lists::exe_name(rule);
    let me = std::process::id();
    let mut out = Vec::new();
    for (pid, _, name) in boost::process_list() {
        if pid <= 4 || pid == me || pid == skip {
            continue;
        }
        if by_name && name != want && name != format!("{want}.exe") {
            continue;
        }
        let exe = util::lower(&shell::exe_of(pid));
        if lists::entry_matches(rule, &exe) {
            out.push((pid, exe));
        }
    }
    out
}

// ---- engine ---------------------------------------------------------------------------------------------

struct Session {
    pid: u32,
    exe: String,
    hwnd: HWND,
    t0: f64,
    why: Why,
    manual: bool,
    name: String,
    applied: Option<Applied>,
    watch: Option<ProcWatch>,
    tok: u64,
    freed: u64,
}

struct ProfSession {
    profile: Profile,
    pid: u32,
    manual: bool,
    applied: Option<Applied>,
    watch: Option<ProcWatch>,
    tok: u64,
}

pub(crate) struct Engine {
    game: Option<Session>,
    prof: Option<ProfSession>,
    dismissed: VecDeque<u32>,
    last_intro: HashMap<String, f64>,
    recheck: TimerId,
    lib_time: f64,
    profiles: Vec<Profile>,
    next_tok: u64,
    sessions: u32,
    played: f64,
    stopping: bool,
}

thread_local! {
    static ENGINE: RefCell<Option<Rc<RefCell<Engine>>>> = const { RefCell::new(None) };
}

/// Run `f` on the engine now, or on the next loop turn if it is busy (re-entrant event).
/// Shell thread; no-op when the module is not running.
pub(crate) fn with_or_defer(f: impl FnOnce(&mut Engine) + 'static) {
    let Some(e) = ENGINE.with(|e| e.borrow().clone()) else { return };
    let busy = match e.try_borrow_mut() {
        Ok(mut g) => {
            f(&mut g);
            return;
        }
        Err(_) => true,
    };
    if busy {
        runtime::defer(move || with_or_defer(f));
    }
}

fn enabled() -> bool {
    settings::get_bool("game.enabled", true)
}

fn auto_detect() -> bool {
    enabled() && settings::get_bool("game.autoDetect", true)
}

fn profiles_on() -> bool {
    settings::get_bool(profiles::ENABLED_KEY, true)
}

fn toast(glyph: &str, title: &str, text: &str, ms: u32) {
    services::notch_toast(glyph, title, text, ms);
}

impl Engine {
    fn new() -> Engine {
        Engine {
            game: None,
            prof: None,
            dismissed: VecDeque::new(),
            last_intro: HashMap::new(),
            recheck: TimerId::default(),
            lib_time: util::now(),
            profiles: profiles::load(),
            next_tok: 1,
            sessions: 0,
            played: 0.0,
            stopping: false,
        }
    }

    fn token(&mut self) -> u64 {
        self.next_tok += 1;
        self.next_tok
    }

    // ---- status for the views ----

    fn publish(&self) {
        let now = util::now();
        let game = self.game.as_ref().map(|s| api::GameInfo {
            name: s.name.clone(),
            exe: s.exe.clone(),
            pid: s.pid,
            why: s.why.label(),
            manual: s.manual,
            secs: now - s.t0,
        });
        let game_applied = self.game.as_ref().and_then(|s| s.applied.as_ref()).map(|a| a.info()).unwrap_or_default();
        let profile = self.prof.as_ref().map(|p| api::ProfileState { id: p.profile.id, name: p.profile.display_name(), pid: p.pid, manual: p.manual });
        let profile_applied = self.prof.as_ref().and_then(|p| p.applied.as_ref()).map(|a| a.info()).unwrap_or_default();
        let (sessions, played) = (self.sessions, self.played);
        let plan = power::active_name();
        api::update(move |st| {
            st.game = game;
            st.game_applied = game_applied;
            st.profile = profile;
            st.profile_applied = profile_applied;
            st.sessions = sessions;
            st.played_secs = played;
            st.elevated = boost::elevated();
            st.running = true;
            st.power_plan = plan;
            st.hud = hud::visible();
        });
    }

    // ---- window events ----

    fn on_window(&mut self, ev: shell::Event, h: HWND) {
        if let Some(s) = self.game.as_mut() {
            // While gaming: no detection work at all, only remember the game's window.
            if ev == shell::Event::Activated && !h.0.is_null() && detect::pid_of(h) == s.pid {
                s.hwnd = h;
            }
            return;
        }
        let started = match ev {
            shell::Event::Activated => self.on_activated(h),
            shell::Event::Created => self.on_created(h),
            _ => return,
        };
        if !started {
            self.check_profile(h);
        }
    }

    fn candidate(&self, h: HWND) -> Option<(u32, String)> {
        if h.0.is_null() {
            return None;
        }
        let pid = detect::pid_of(h);
        if pid == 0 || pid == std::process::id() || self.dismissed.contains(&pid) {
            return None;
        }
        let exe = util::lower(&shell::exe_of(pid));
        (!exe.is_empty()).then_some((pid, exe))
    }

    /// A new window of a library / listed game: start right away, before it is activated and
    /// goes full screen, so the entrance effect never covers the game itself.
    fn on_created(&mut self, h: HWND) -> bool {
        if !auto_detect() {
            return false;
        }
        if h == unsafe { GetForegroundWindow() } {
            return self.on_activated(h);
        }
        let Some((pid, exe)) = self.candidate(h) else { return false };
        if detect::is_excluded(&exe) {
            return false;
        }
        let why = if detect::is_user_game(&exe) {
            Why::User
        } else if !lists::is_non_game(&exe) && detect::in_library(&exe) {
            Why::Library
        } else {
            return false;
        };
        self.begin(pid, &exe, h, why, false);
        true
    }

    fn on_activated(&mut self, h: HWND) -> bool {
        if !auto_detect() {
            return false;
        }
        let Some((pid, exe)) = self.candidate(h) else { return false };
        if util::now() - self.lib_time > 600.0 {
            self.lib_time = util::now();
            detect::refresh_libraries_async();
        }
        let why = detect::classify(h, pid, &exe);
        if why != Why::None {
            self.begin(pid, &exe, h, why, false);
            return true;
        }
        if lists::is_non_game(&exe) || detect::is_excluded(&exe) {
            return false;
        }
        // Games often start windowed and switch to full screen a moment later: look again twice.
        runtime::cancel(self.recheck);
        self.recheck = runtime::after(2500, move || {
            with_or_defer(move |e| {
                e.recheck = TimerId::default();
                if e.recheck_once(h, pid, &exe) {
                    return;
                }
                let exe2 = exe.clone();
                e.recheck = runtime::after(4500, move || {
                    with_or_defer(move |e| {
                        e.recheck = TimerId::default();
                        e.recheck_once(h, pid, &exe2);
                    })
                });
            })
        });
        false
    }

    fn recheck_once(&mut self, h: HWND, pid: u32, exe: &str) -> bool {
        if self.game.is_some() {
            return true;
        }
        if unsafe { GetForegroundWindow() } != h || !auto_detect() {
            return false;
        }
        let why = detect::classify(h, pid, exe);
        if why == Why::None {
            return false;
        }
        self.begin(pid, exe, h, why, false);
        true
    }

    // ---- game session ----

    fn begin(&mut self, pid: u32, exe_lower: &str, h: HWND, why: Why, manual: bool) {
        if self.game.is_some() {
            return;
        }
        runtime::cancel(self.recheck);
        self.recheck = TimerId::default();
        let mut exe = shell::exe_of(pid);
        if exe.is_empty() {
            exe = exe_lower.to_owned();
        }
        let name = detect::friendly_name(Some(h), &exe);
        let tok = self.token();
        let t0 = util::now();
        GAME_ACTIVE.store(true, Ordering::SeqCst);
        util::log(format!("game: start {exe} ({})", why.label()));
        runtime::emit("game.start", &exe);

        let key = util::lower(&exe);
        let last = self.last_intro.get(&key).copied().unwrap_or(0.0);
        let intro = last == 0.0 || t0 - last > 60.0;
        self.last_intro.insert(key, t0);
        if intro && !intro::play(h, &exe, &name) {
            // Normal toast (never forced over the game).
            toast(GAME_GLYPH, &name, &tr("Game Mode on"), 2500);
        }
        fps::session_reset();
        let applied = boost::apply("game", &Plan::games(), pid, &exe, move |freed| {
            with_or_defer(move |e| {
                if let Some(s) = e.game.as_mut() {
                    if s.pid == pid {
                        s.freed = freed;
                        intro::set_freed(freed);
                    }
                }
                e.publish();
            })
        });
        self.game = Some(Session { pid, exe, hwnd: h, t0, why, manual, name, applied: Some(applied), watch: ProcWatch::new(pid, tok), tok, freed: 0 });
        if settings::get_bool("game.overlayAuto", false) {
            hud::show(true, pid, h, t0);
        } else {
            hud::set_game(pid, h, t0);
        }
        self.publish();
    }

    fn transfer(&mut self, pid: u32, exe_lower: &str, h: HWND) {
        let tok = self.token();
        let Some(s) = self.game.as_mut() else { return };
        let exe = shell::exe_of(pid);
        s.pid = pid;
        s.exe = if exe.is_empty() { exe_lower.to_owned() } else { exe };
        s.hwnd = h;
        s.tok = tok;
        s.watch = ProcWatch::new(pid, tok);
        if let Some(a) = s.applied.as_mut() {
            boost::retarget(a, pid);
        }
        hud::set_game(pid, h, s.t0);
        util::log(format!("game: follows {}", s.exe));
        runtime::emit("game.start", &s.exe);
        self.publish();
    }

    /// `important`: the game may still be full screen (manual toggle), so the toast must not be
    /// suppressed.
    fn end_session(&mut self, summary: bool, important: bool) {
        let Some(mut s) = self.game.take() else { return };
        let avg = fps::session_average();
        let dur = util::now() - s.t0;
        s.watch = None;
        intro::stop();
        let mut freed = s.freed;
        if let Some(a) = s.applied.take() {
            freed = freed.max(boost::restore(a, summary).freed);
        }
        if hud::visible() && settings::get_bool("game.overlayAuto", false) {
            hud::show(false, 0, HWND::default(), 0.0);
        } else {
            hud::set_game(0, HWND::default(), 0.0);
        }
        GAME_ACTIVE.store(false, Ordering::SeqCst);
        util::log("game: stop");
        runtime::emit("game.stop", "");
        self.sessions += 1;
        self.played += dur;
        let last = api::SessionSummary { name: s.name.clone(), secs: dur, avg_fps: avg, freed };
        if let Ok(v) = serde_json::to_value(&last) {
            settings::set_value("game.lastSession", v);
        }
        api::update(|st| st.last = Some(last));
        if summary && settings::get_bool("game.summary", true) {
            let mins = (dur / 60.0) as i32;
            let mut text = if mins >= 60 { trf!("%dh %dm played", mins / 60, mins % 60) } else { trf!("%d min played", mins.max(1)) };
            if let Some(a) = avg {
                text += &format!(" · {}", trf!("avg %.0f FPS", a));
            }
            if freed > 0 {
                text += &format!(" · {}", trf!("%ls freed", lists::fmt_mb(freed)));
            }
            // Sent after the restore: our DND is already off, so a normal toast is not swallowed.
            let glyph = if important { format!("!{GAME_GLYPH}") } else { GAME_GLYPH.to_owned() };
            toast(&glyph, &tr("Game session ended"), &text, 5000);
        }
        self.publish();
        // An app profile may apply to whatever is in front now.
        let fg = unsafe { GetForegroundWindow() };
        self.check_profile(fg);
    }

    pub(crate) fn end_by_user(&mut self) {
        if let Some(pid) = self.game.as_ref().map(|s| s.pid) {
            self.dismiss(pid);
            self.end_session(true, true);
        }
    }

    fn dismiss(&mut self, pid: u32) {
        self.dismissed.push_back(pid);
        while self.dismissed.len() > 64 {
            self.dismissed.pop_front();
        }
    }

    pub(crate) fn toggle_manual(&mut self) {
        if self.game.is_some() {
            self.end_by_user();
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        let pid = detect::pid_of(fg);
        let exe = util::lower(&shell::exe_of(pid));
        if pid == 0 || pid == std::process::id() || exe.is_empty() || lists::exe_name(&exe) == "explorer.exe" {
            toast(&format!("!{GAME_GLYPH}"), &tr("Game Mode"), &tr("Open a game first, then press the shortcut"), 2500);
            return;
        }
        self.dismissed.retain(|p| *p != pid);
        self.begin(pid, &exe, fg, Why::Manual, true);
    }

    pub(crate) fn toggle_overlay(&mut self) {
        if hud::visible() {
            hud::show(false, 0, HWND::default(), 0.0);
            self.publish();
            return;
        }
        let (pid, h, t0) = match self.game.as_ref() {
            Some(s) => (s.pid, s.hwnd, s.t0),
            None => {
                let fg = unsafe { GetForegroundWindow() };
                let p = detect::pid_of(fg);
                (if p == std::process::id() { 0 } else { p }, fg, 0.0)
            }
        };
        hud::show(true, pid, h, t0);
        self.publish();
    }

    // ---- process exits ----

    fn on_exit(&mut self, tok: u64) {
        if let Some(s) = self.game.as_ref() {
            if s.tok == tok {
                let pid = s.pid;
                self.dismissed.retain(|p| *p != pid);
                // Launchers often hand over to the real game: give it a moment, then follow it.
                runtime::after(3500, move || {
                    with_or_defer(move |e| {
                        if e.game.as_ref().map(|s| s.pid) != Some(pid) {
                            return;
                        }
                        // The wait can fire although the game still runs (protected anti-cheat
                        // processes, handle quirks). Only end when the process really exited;
                        // otherwise keep the session and watch it again.
                        if process_alive(pid) {
                            util::log("game: exit signal but the game still runs; keeping the session");
                            if let Some(s) = e.game.as_mut() {
                                s.watch = ProcWatch::new(pid, s.tok);
                            }
                            return;
                        }
                        let fg = unsafe { GetForegroundWindow() };
                        let p2 = detect::pid_of(fg);
                        let exe = util::lower(&shell::exe_of(p2));
                        if p2 != 0 && p2 != pid && p2 != std::process::id() && detect::classify(fg, p2, &exe) != Why::None {
                            e.transfer(p2, &exe, fg);
                        } else {
                            e.end_session(true, false);
                        }
                    })
                });
                return;
            }
        }
        let is_prof = self.prof.as_ref().map(|p| p.tok == tok).unwrap_or(false);
        if is_prof {
            self.on_profile_exit();
        }
    }

    // ---- app profiles ----

    fn check_profile(&mut self, h: HWND) {
        if self.stopping || self.game.is_some() || !profiles_on() || h.0.is_null() {
            return;
        }
        let pid = detect::pid_of(h);
        if pid == 0 || pid == std::process::id() {
            return;
        }
        if let Some(p) = self.prof.as_ref() {
            if p.pid == pid || p.manual {
                return;
            }
        }
        let exe = util::lower(&shell::exe_of(pid));
        if exe.is_empty() {
            return;
        }
        let Some(p) = profiles::best_match(&self.profiles, &exe).cloned() else { return };
        if self.prof.is_some() {
            // One app profile at a time: the first one stays until its app exits.
            return;
        }
        self.apply_profile(p, pid, &exe, false);
    }

    fn apply_profile(&mut self, p: Profile, pid: u32, exe: &str, manual: bool) {
        let owner = format!("profile.{}", p.id);
        let tok = self.token();
        util::log(format!("game: profile '{}' for {exe}", p.display_name()));
        let applied = boost::apply(&owner, &Plan::from_profile(&p), pid, exe, |_| with_or_defer(|e| e.publish()));
        let watch = if pid != 0 { ProcWatch::new(pid, tok) } else { None };
        if manual {
            toast(PROFILE_GLYPH, &p.display_name(), &tr("Profile applied"), 2500);
        }
        self.prof = Some(ProfSession { profile: p, pid, manual, applied: Some(applied), watch, tok });
        self.publish();
    }

    fn on_profile_exit(&mut self) {
        let Some((rule, old)) = self.prof.as_ref().map(|p| (p.profile.exe.clone(), p.pid)) else { return };
        // Another process of the same app still runs? Follow it; restore after the last one.
        if let Some((pid, _)) = running_matches(&rule, old).pop() {
            let tok = self.token();
            if let Some(p) = self.prof.as_mut() {
                p.pid = pid;
                p.tok = tok;
                p.watch = ProcWatch::new(pid, tok);
                if let Some(a) = p.applied.as_mut() {
                    boost::retarget(a, pid);
                }
                if p.watch.is_some() {
                    self.publish();
                    return;
                }
            }
        }
        self.end_profile();
    }

    pub(crate) fn end_profile(&mut self) {
        let Some(mut p) = self.prof.take() else { return };
        p.watch = None;
        if let Some(a) = p.applied.take() {
            boost::restore(a, true);
        }
        util::log(format!("game: profile '{}' restored", p.profile.display_name()));
        self.publish();
    }

    pub(crate) fn test_profile(&mut self, id: u64) {
        if self.game.is_some() {
            toast(&format!("!{PROFILE_GLYPH}"), &tr("App profiles"), &tr("Game Mode is running"), 2500);
            return;
        }
        self.profiles = profiles::load();
        let Some(p) = self.profiles.iter().find(|p| p.id == id).cloned() else { return };
        self.end_profile();
        let (pid, exe) = running_matches(&p.exe, 0).pop().unwrap_or((0, String::new()));
        self.apply_profile(p, pid, &exe, true);
    }

    fn profiles_changed(&mut self) {
        self.profiles = profiles::load();
        let stale = match self.prof.as_ref() {
            Some(p) => (!profiles_on() && !p.manual) || self.profiles.iter().find(|x| x.id == p.profile.id) != Some(&p.profile),
            None => false,
        };
        if stale {
            self.end_profile();
        }
        if self.prof.is_none() {
            let fg = unsafe { GetForegroundWindow() };
            self.check_profile(fg);
        }
    }

    // ---- lifetime ----

    fn on_setting(&mut self, key: &str) {
        let all = key == settings::ALL;
        if all || (key.starts_with("game.overlay") && key != "game.overlayHotkey") || key == "game.fps" {
            hud::reload();
        }
        if all || key == "game.enabled" || key == "game.autoDetect" {
            let manual = self.game.as_ref().map(|s| s.manual).unwrap_or(true);
            if !auto_detect() && !manual {
                self.end_session(true, false);
            }
        }
        if all || key == "game.list" {
            detect::refresh_libraries_async();
        }
        if all || key == profiles::KEY || key == profiles::ENABLED_KEY {
            self.profiles_changed();
        }
    }

    fn shutdown(&mut self) {
        self.stopping = true;
        runtime::cancel(self.recheck);
        self.end_session(false, false);
        if let Some(mut p) = self.prof.take() {
            p.watch = None;
            if let Some(a) = p.applied.take() {
                boost::restore(a, false);
            }
        }
    }
}

// ---- settings page --------------------------------------------------------------------------------------

fn register_page() {
    use settings::*;
    let custom = || settings::get_int("game.introColor", 0) == 2;
    let closing = || settings::get_bool("game.closeApps", false);
    let open_game = || services::open_tool("game");
    page(
        "Game Mode",
        GAME_GLYPH,
        50,
        vec![
            header("Game Mode"),
            toggle("game.enabled", "Game Mode", true).hint("Boost the PC and show an entrance animation when a game starts"),
            toggle("game.autoDetect", "Detect games automatically", true).hint("Steam, Epic, Xbox / Game Pass, GOG, Ubisoft and EA libraries"),
            toggle("game.detectFullscreen", "Treat other full-screen apps as games", true)
                .hint("Browsers, video players and File Explorer are never treated as games"),
            list("game.list", "Extra games", open_game).hint("Exe names or folders"),
            list("game.exclude", "Never treat as games", open_game).hint("Exe names or folders"),
            hotkey("game.hotkey", "Turn Game Mode on / off", "Ctrl+Alt+G"),
            header("Entrance animation"),
            choice("game.introStyle", "Style", &["Sweep", "Pulse", "Off"], 0),
            choice("game.introColor", "Colour", &["Accent", "Rainbow", "Custom"], 0),
            choice("game.introWhere", "Show on", &["Game screen", "All screens", "Other screens"], 0),
            text("game.introHex", "Custom colour", "#7C5CFF").hint("Hex colour, for example #FF3366").visible_if(custom),
            note("Shown for about a second, then removed completely so it never stays over the game"),
            header("Boost"),
            toggle("game.highPriority", "Raise game priority (above normal)", true).hint("Launchers and anti-cheat are never touched"),
            toggle("game.powerPlan", "High performance power plan", true)
                .hint("Ultimate or High performance plan, or the Best performance power mode; restored afterwards"),
            toggle("game.dnd", "Do Not Disturb while playing", true),
            toggle("game.hideShell", "Hide the notch while playing", true),
            toggle("game.timer", "Higher timer resolution", true),
            toggle("game.closeApps", "Close selected apps while playing", false),
            list("game.closeList", "Apps to close", open_game).visible_if(closing),
            toggle("game.reopenApps", "Reopen them after the game", true).visible_if(closing),
            toggle("game.trimRam", "Free RAM from background apps", false).hint(
                "Only apps with no visible window, slowly in the background. The game, anti-cheat, launchers, Windows shell, audio and voice chat are never touched",
            ),
            toggle("game.purgeStandby", "Clear the standby memory list", false).hint("Only when Kinora runs as administrator"),
            header("Overlay"),
            toggle("game.overlayAuto", "Show the overlay when a game starts", false),
            hotkey("game.overlayHotkey", "Show / hide overlay", "Ctrl+Shift+O"),
            choice("game.overlayCorner", "Corner", &["Top left", "Top right", "Bottom left", "Bottom right"], 0),
            choice("game.overlayLayout", "Layout", &["Compact", "Detailed"], 1),
            slider("game.overlayOpacity", "Opacity", 0.2, 1.0, 0.05, 0.9),
            toggle("game.fps", "Measure FPS", true).hint("Needs Kinora to run as administrator (DirectX games)"),
            note("Overlays can't draw over exclusive full-screen games. Choose Borderless or Windowed full screen in the game's display settings."),
            header("Summary"),
            toggle("game.summary", "Show a session summary when the game closes", true),
            header("App profiles"),
            toggle(profiles::ENABLED_KEY, "Apply app profiles automatically", true)
                .hint("Power plan, priority, Do Not Disturb and more while a chosen app runs; restored when it closes"),
            button("Edit app profiles", || services::open_tool("profiles")),
        ],
    );
}

// ---- the module -----------------------------------------------------------------------------------------

/// Game Mode + app profiles (shell thread).
#[derive(Default)]
pub struct GameModule {
    engine: Option<Rc<RefCell<Engine>>>,
    listener: Option<shell::ListenerId>,
    keys: Vec<HotkeyId>,
}

impl Module for GameModule {
    fn id(&self) -> &'static str {
        "game"
    }

    fn order(&self) -> i32 {
        150
    }

    fn start(&mut self) {
        register_page();
        power::recover_leftovers();
        detect::refresh_libraries_async();
        let e = Rc::new(RefCell::new(Engine::new()));
        ENGINE.with(|g| *g.borrow_mut() = Some(e.clone()));
        self.engine = Some(e);
        if let Some(v) = settings::get_value("game.lastSession") {
            if let Ok(last) = serde_json::from_value::<api::SessionSummary>(v) {
                api::update(|s| s.last = Some(last));
            }
        }
        self.listener = Some(shell::listen(|ev, h| {
            if matches!(ev, shell::Event::Activated | shell::Event::Created) {
                with_or_defer(move |e| e.on_window(ev, h));
            }
            if matches!(ev, shell::Event::Activated) && hud::visible() {
                for ms in [0u32, 300, 1200] {
                    runtime::after(ms, hud::raise);
                }
            }
        }));
        self.keys.push(hotkeys::bind("game.hotkey", "Ctrl+Alt+G", || with_or_defer(|e| e.toggle_manual())));
        self.keys.push(hotkeys::bind("game.overlayHotkey", "Ctrl+Shift+O", || with_or_defer(|e| e.toggle_overlay())));
        services::set_game_active(|| GAME_ACTIVE.load(Ordering::SeqCst));
        // A named mutex lets out-of-process jobs (the elevated scheduled cleaner) see a game is on.
        runtime::on("game.start", |_| game_mutex(true));
        runtime::on("game.stop", |_| game_mutex(false));
        with_or_defer(|e| {
            e.publish();
            let fg = unsafe { GetForegroundWindow() };
            e.check_profile(fg);
        });
    }

    fn stop(&mut self) {
        services::clear_game_active();
        game_mutex(false);
        if let Some(id) = self.listener.take() {
            shell::unlisten(id);
        }
        for k in self.keys.drain(..) {
            hotkeys::unbind(k);
        }
        if let Some(e) = self.engine.take() {
            match e.try_borrow_mut() {
                Ok(mut g) => g.shutdown(),
                Err(_) => util::log("game: engine busy at stop; the watchdog restores the rest"),
            }
        }
        ENGINE.with(|g| g.borrow_mut().take());
        intro::stop();
        hud::show(false, 0, HWND::default(), 0.0);
        power::release_all();
        GAME_ACTIVE.store(false, Ordering::SeqCst);
        api::update(|s| {
            s.running = false;
            s.game = None;
            s.profile = None;
        });
    }

    fn on_setting(&mut self, key: &str) {
        let key = key.to_owned();
        with_or_defer(move |e| e.on_setting(&key));
    }
}

thread_local! {
    static GAME_MUTEX: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// Hold `Local\Kinora.GameActive` while a game session runs (checked by the elevated cleaner task).
fn game_mutex(on: bool) {
    GAME_MUTEX.with(|m| {
        let cur = m.get();
        if on && cur == 0 {
            let h = unsafe {
                windows::Win32::System::Threading::CreateMutexW(None, false, windows::core::w!(r"Local\Kinora.GameActive"))
            };
            if let Ok(h) = h {
                m.set(h.0 as isize);
            }
        } else if !on && cur != 0 {
            unsafe {
                let _ = CloseHandle(HANDLE(cur as *mut core::ffi::c_void));
            }
            m.set(0);
        }
    });
}

/// True while `pid` is still running (exit code STILL_ACTIVE). Unknown → assume alive if the
/// process still owns a visible window.
fn process_alive(pid: u32) -> bool {
    use windows::Win32::System::Threading::GetExitCodeProcess;
    unsafe {
        match OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
            Ok(h) => {
                let mut code = 0u32;
                let ok = GetExitCodeProcess(h, &mut code).is_ok();
                let _ = CloseHandle(h);
                ok && code == 259 // STILL_ACTIVE
            }
            Err(_) => pids_with_windows().contains(&pid),
        }
    }
}
