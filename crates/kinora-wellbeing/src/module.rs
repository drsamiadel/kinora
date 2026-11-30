//! Shell-thread module: settings pages, the activity clock (focus events, idle checks, session
//! lock), goal notices, and the break reminders.
//!
//! Event-driven: `shell::listen` (Activated, and title changes of the foreground browser),
//! `WM_WTSSESSION_CHANGE`, `"power"`, `"game.start"` / `"game.stop"`, `"kinora.recording"`.
//! The only timer is the presence check: every 60 s while the user is present, every 20 s
//! while idle (to notice the return), none while the session is locked. The foreground window
//! is never polled.

use std::cell::RefCell;
use std::collections::HashSet;

use chrono::{Local, NaiveTime, Timelike};
use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::runtime::{self, ListenerId, TimerId};
use kinora_shell_core::settings::{self, button, choice, header, hotkey, list, note, slider, text, toggle};
use kinora_shell_core::windows::Win32::Foundation::HWND;
use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use kinora_shell_core::{i18n, services, shell, tr, trf, util, Module};

use crate::api::{self, Live};
use crate::breaks::{self, Breaks, Kind};
use crate::category::{is_browser, site_from_title};
use crate::clock::{Clock, Key, Span};
use crate::goals::{self, WEEKENDS};
use crate::{entry, keys, store, win};

/// Presence check interval while present (s).
const TICK: i64 = 60;
/// Presence check interval while idle (ms).
const IDLE_TICK_MS: u32 = 20_000;
/// Flush to disk every N ticks.
const FLUSH_EVERY: u32 = 5;

const GLYPH_GOAL: &str = "\u{E916}";
const GLYPH_EYE: &str = "\u{E7B3}";
const GLYPH_STAND: &str = "\u{E805}";
const GLYPH_WATER: &str = "\u{EB42}";
const GLYPH_NIGHT: &str = "\u{E708}";

#[derive(Default)]
struct Countdown {
    timer: TimerId,
    left: u32,
}

struct State {
    clock: Clock,
    breaks: Breaks,
    timer: TimerId,
    ticks: u32,
    last_tick: i64,
    game: bool,
    recording: bool,
    waiting: Option<&'static str>,
    pending_goals: Vec<String>,
    countdown: Option<Countdown>,
    tip: usize,
    night_timer: TimerId,
    night_fired: Option<chrono::NaiveDate>,
    excluded: HashSet<String>,
}

thread_local! {
    static ST: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    ST.with(|s| s.borrow_mut().as_mut().map(f))
}

/// The wellbeing module (see the crate docs).
#[derive(Default)]
pub struct WellbeingModule {
    shell_l: Option<shell::ListenerId>,
    listeners: Vec<ListenerId>,
    hk: Option<HotkeyId>,
    session: Option<win::SessionWatch>,
}

// ---- settings pages ------------------------------------------------------------------------------

fn pages() {
    let on = |k: &'static str, d: bool| move || settings::get_bool(k, d);
    settings::page(
        keys::PAGE_SCREEN,
        "\u{E823}",
        47,
        vec![
            header("Tracking"),
            toggle(keys::ENABLED, "Track screen time", true).hint("Time per app and site, counted only while you use the PC. Everything stays on this PC."),
            toggle(keys::PAUSED, "Pause tracking", false).visible_if(on(keys::ENABLED, true)),
            toggle(keys::SITES, "Track websites in browsers", true)
                .hint("Only the site name is kept (from the window title), never the page or the address")
                .visible_if(on(keys::ENABLED, true)),
            slider(keys::IDLE_MIN, "Stop counting after no input for", 1.0, 15.0, 1.0, 3.0)
                .unit("min")
                .hint("Games and full-screen videos keep counting without input"),
            list(keys::EXCLUDE, "Apps not tracked", || services::open_tool("screentime")),
            choice(keys::KEEP, "Keep history", &keys::KEEP_CHOICES, 2),
            header("Goals"),
            choice(keys::WEEKEND, "Weekend", &WEEKENDS, default_weekend()),
            toggle(keys::GOAL_TOASTS, "Tell me when I go over a goal", true).hint("A small notch notice. Never during a game: it waits until the game ends."),
            button("Edit goals and categories…", || services::open_tool("screentime")),
            header("Privacy"),
            note("Screen time never leaves this PC. Delete it any time in the Screen time tool."),
            button("Open Screen time", || services::open_tool("screentime")),
        ],
    );
    settings::page(
        keys::PAGE_EYES,
        "\u{E7B3}",
        48,
        vec![
            header("Eye care (20-20-20)"),
            toggle(keys::EYE_ON, "Remind me to rest my eyes", true).hint("Look at something 6 m (20 ft) away for 20 seconds"),
            slider(keys::EYE_EVERY, "Every", 10.0, 60.0, 5.0, 20.0).unit("min").hint("Minutes of active use").visible_if(on(keys::EYE_ON, true)),
            header("Stand up & stretch"),
            toggle(keys::STAND_ON, "Remind me to stand up", true).hint("With a short stretching tip"),
            slider(keys::STAND_EVERY, "Every", 20.0, 120.0, 5.0, 50.0).unit("min").visible_if(on(keys::STAND_ON, true)),
            header("Water"),
            toggle(keys::WATER_ON, "Remind me to drink water", false),
            slider(keys::WATER_EVERY, "Every", 30.0, 180.0, 15.0, 60.0).unit("min").visible_if(on(keys::WATER_ON, false)),
            toggle(keys::SOUND, "Play a sound with reminders", true).hint("The Windows notification sound, once per reminder"),
            header("Quiet times"),
            note("Reminders never show during games, full-screen apps or recordings, and wait while you are away. Time away counts as a break."),
            toggle(keys::QUIET_CALLS, "Hold reminders during calls", true).hint("While another app uses the microphone"),
            hotkey(keys::SKIP_HOTKEY, "Skip the current break", ""),
            header("Night light"),
            toggle(keys::NIGHT_ON, "Evening reminder to turn on Night light", false).hint("Windows has no public switch for Night light, so Kinora reminds you and opens its settings"),
            text(keys::NIGHT_AT, "At (HH:MM)", "19:00").visible_if(on(keys::NIGHT_ON, false)),
            button("Open Night light settings", open_night_light),
        ],
    );
}

fn default_weekend() -> i32 {
    if i18n::code() == "ar" {
        1
    } else {
        0
    }
}

/// Open Windows' Night light settings.
pub fn open_night_light() {
    util::open("ms-settings:nightlight", "", false);
}

fn ensure_defaults() {
    if !settings::has(keys::GOALS) {
        settings::set_list(keys::GOALS, &[goals::default_goal().to_setting()]);
    }
    if !settings::has(keys::WEEKEND) {
        settings::set_int(keys::WEEKEND, default_weekend());
    }
}

// ---- helpers -------------------------------------------------------------------------------------

fn idle_after() -> i64 {
    (settings::get_num(keys::IDLE_MIN, 3.0).clamp(1.0, 60.0) * 60.0) as i64
}

fn tracking_off() -> bool {
    !settings::get_bool(keys::ENABLED, true) || settings::get_bool(keys::PAUSED, false)
}

fn break_config() -> breaks::Config {
    let iv = |on: &str, def_on: bool, every: &str, def: f64| settings::get_bool(on, def_on).then(|| (settings::get_num(every, def).max(1.0) * 60.0) as u32);
    breaks::Config {
        eye: iv(keys::EYE_ON, true, keys::EYE_EVERY, 20.0),
        stand: iv(keys::STAND_ON, true, keys::STAND_EVERY, 50.0),
        water: iv(keys::WATER_ON, false, keys::WATER_EVERY, 60.0),
    }
}

fn load_excluded() -> HashSet<String> {
    api::excluded()
}

fn commit(spans: Vec<Span>) {
    let entries: Vec<entry::Entry> = spans.iter().flat_map(|s| entry::split(s, &Local)).collect();
    store::add(entries);
}

fn in_game() -> bool {
    services::game_active() || with(|s| s.game).unwrap_or(false)
}

fn toast(glyph: &str, title: &str, text: &str, ms: u32) {
    if services::has_notch_toast() {
        services::notch_toast(glyph, title, text, ms);
    } else {
        services::notify(title, text);
    }
}

/// What the foreground window is: (key, exe), `None` = not counted.
fn key_for(h: HWND, excluded: &HashSet<String>) -> Option<Option<(Key, String)>> {
    if h.0.is_null() {
        return Some(None);
    }
    let cls = util::class_name(h);
    if cls == "Progman" || cls == "WorkerW" {
        return Some(None); // the desktop: nothing is used
    }
    let (app, exe, title) = match shell::find(h) {
        Some(w) => (w.app_id, w.exe, w.title),
        None => {
            if !shell::is_app_window(h) {
                return None; // taskbar, Start, a menu…: keep the current app
            }
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            let mut b = [0u16; 512];
            let n = unsafe { kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut b) };
            (shell::app_id_for(h), shell::exe_of(pid), util::from_wide(&b[..n.max(0) as usize]))
        }
    };
    if app.is_empty() || excluded.contains(&app.to_lowercase()) {
        return Some(None);
    }
    let site = if settings::get_bool(keys::SITES, true) && is_browser(&app, &exe) { site_from_title(&title) } else { None };
    Some(Some((Key { app, site }, exe)))
}

fn on_focus(h: HWND) {
    let Some(ex) = with(|s| s.excluded.clone()) else { return };
    let Some(k) = key_for(h, &ex) else { return };
    if let Some((key, exe)) = &k {
        store::note_app(&key.app, exe);
    }
    let now = win::now();
    let spans = with(|s| {
        s.clock.wake(now);
        s.clock.focus(now, k.map(|(key, _)| key))
    });
    if let Some(sp) = spans {
        commit(sp);
    }
    update_live();
}

fn refocus() {
    on_focus(shell::foreground());
}

// ---- the presence check --------------------------------------------------------------------------

fn schedule(ms: u32) {
    with(|s| {
        runtime::cancel(std::mem::take(&mut s.timer));
        s.timer = runtime::after(ms, tick);
    });
}

fn tick() {
    let now = win::now();
    let idle = win::idle_secs();
    let hold = in_game() || util::foreground_is_fullscreen(None);
    let Some((spans, returned, flush, locked, idle_now)) = with(|s| {
        s.timer = TimerId(0);
        let was_present = s.clock.present();
        let dt = (now - s.last_tick).clamp(0, TICK * 2) as u32;
        s.last_tick = now;
        let spans = s.clock.tick(now, idle, hold);
        let returned = s.clock.take_returned();
        if s.clock.present() && was_present {
            s.breaks.active(dt);
        }
        s.ticks += 1;
        let flush = s.ticks % FLUSH_EVERY == 0 || !s.clock.present();
        (spans, returned, flush, s.clock.locked(), s.clock.idle())
    }) else {
        return;
    };
    commit(spans);
    if let Some(away) = returned {
        came_back(away, now);
    }
    if with(|s| s.breaks.observe(now, idle)).unwrap_or(false) {
        store::count_break(Kind::Stand, true);
    }
    if flush {
        store::flush();
    }
    if !idle_now && !locked {
        check_goals();
    }
    maybe_remind(now);
    update_live();
    if !locked {
        schedule(if idle_now { IDLE_TICK_MS } else { (TICK * 1000) as u32 });
    }
}

fn came_back(away: i64, now: i64) {
    if let Some(taken) = with(|s| s.breaks.away(away, now)) {
        for k in taken {
            store::count_break(k, true);
        }
    }
}

fn check_now() {
    with(|s| runtime::cancel(std::mem::take(&mut s.timer)));
    tick();
}

fn on_session(locked: bool) {
    let now = win::now();
    let Some((spans, returned)) = with(|s| {
        let sp = s.clock.set_locked(now, locked);
        s.last_tick = now;
        (sp, s.clock.take_returned())
    }) else {
        return;
    };
    commit(spans);
    if locked {
        stop_countdown(false);
        store::flush();
        with(|s| runtime::cancel(std::mem::take(&mut s.timer)));
    } else {
        if let Some(away) = returned {
            came_back(away, now);
        }
        refocus();
        schedule((TICK * 1000) as u32);
    }
    update_live();
}

// ---- goals ---------------------------------------------------------------------------------------

fn notified_today() -> (String, Vec<String>) {
    let today = Local::now().date_naive().format("%Y-%m-%d").to_string();
    let mut l = settings::get_list(keys::GOALS_NOTIFIED);
    if l.first().map(String::as_str) != Some(today.as_str()) {
        l = vec![today.clone()];
    }
    (today, l)
}

fn check_goals() {
    if !settings::get_bool(keys::GOAL_TOASTS, true) || tracking_off() {
        return;
    }
    let gs = api::goals();
    if gs.is_empty() {
        return;
    }
    let today = Local::now().date_naive();
    let r = api::report(today);
    let (_, mut notified) = notified_today();
    let mut new = Vec::new();
    for g in gs {
        let key = g.to_setting();
        if api::goal_status(&g, &r).exceeded() && !notified.contains(&key) {
            notified.push(key.clone());
            new.push(key);
        }
    }
    if !new.is_empty() {
        settings::set_list(keys::GOALS_NOTIFIED, &notified);
        with(|s| s.pending_goals.extend(new));
    }
    deliver_goals();
}

fn deliver_goals() {
    if in_game() || util::foreground_is_fullscreen(None) {
        return; // after the game (game.stop) or on a later check
    }
    let Some(pending) = with(|s| std::mem::take(&mut s.pending_goals)) else { return };
    if pending.is_empty() {
        return;
    }
    let r = api::report(Local::now().date_naive());
    for p in pending {
        let Some(g) = goals::Goal::parse(&p) else { continue };
        let st = api::goal_status(&g, &r);
        toast(
            GLYPH_GOAL,
            &tr("Screen time goal"),
            &trf!("%ls today: %ls (your goal: %ls)", api::target_label(&g.target), api::fmt_dur(st.used), api::fmt_dur(st.limit)),
            6000,
        );
    }
}

// ---- breaks --------------------------------------------------------------------------------------

/// Why a due reminder must wait (English), if it must.
fn quiet_reason() -> Option<&'static str> {
    if in_game() {
        return Some("a game");
    }
    if util::foreground_is_fullscreen(None) {
        return Some("a full-screen app");
    }
    if with(|s| s.recording).unwrap_or(false) {
        return Some("a recording");
    }
    if services::dnd_active() {
        return Some("Do not disturb");
    }
    if settings::get_bool(keys::QUIET_CALLS, true) && win::mic_in_use() {
        return Some("a call");
    }
    None
}

fn maybe_remind(now: i64) {
    let cfg = break_config();
    let due = with(|s| if s.countdown.is_none() && s.clock.present() { s.breaks.due(&cfg, now) } else { None }).flatten();
    let Some(kind) = due else {
        with(|s| s.waiting = None);
        return;
    };
    if let Some(r) = quiet_reason() {
        with(|s| s.waiting = Some(r));
        return;
    }
    with(|s| s.waiting = None);
    show(kind, now);
}

fn show(kind: Kind, now: i64) {
    with(|s| s.breaks.reset(kind));
    store::count_break(kind, false);
    if settings::get_bool(keys::SOUND, true) {
        win::chime();
    }
    match kind {
        Kind::Eye => start_countdown(),
        Kind::Stand => {
            let tip = with(|s| {
                s.breaks.watch_stand(now);
                s.tip = (s.tip + 1) % breaks::TIPS.len();
                s.tip
            })
            .unwrap_or(0);
            toast(GLYPH_STAND, &tr("Time to stand up"), &tr(breaks::TIPS[tip]), 12_000);
        }
        Kind::Water => {
            store::count_break(Kind::Water, true);
            toast(GLYPH_WATER, &tr("Drink some water"), &tr("A few sips now keep you fresh and focused."), 6000);
        }
    }
    update_live();
}

fn countdown_toast(left: u32) {
    toast(GLYPH_EYE, &tr("Eye break"), &trf!("Look at something 6 m (20 ft) away · %d s", left), 1600);
}

fn start_countdown() {
    stop_countdown(false);
    let left = breaks::EYE_BREAK_SECS;
    countdown_toast(left);
    let timer = runtime::every(1000, || {
        let Some(left) = with(|s| s.countdown.as_mut().map(|c| {
            c.left = c.left.saturating_sub(1);
            c.left
        }))
        .flatten() else {
            return;
        };
        if in_game() || util::foreground_is_fullscreen(None) {
            stop_countdown(false);
            return;
        }
        if left == 0 {
            stop_countdown(true);
        } else {
            countdown_toast(left);
            update_live();
        }
    });
    with(|s| s.countdown = Some(Countdown { timer, left }));
    update_live();
}

/// End the countdown; `finished`: it ran to the end (count it taken if the user stayed away
/// from the keyboard and mouse for most of it).
fn stop_countdown(finished: bool) {
    let Some(c) = with(|s| s.countdown.take()).flatten() else { return };
    runtime::cancel(c.timer);
    if finished {
        let rested = win::idle_secs() >= (breaks::EYE_BREAK_SECS as i64 * 3 / 4);
        if rested {
            store::count_break(Kind::Eye, true);
            toast(GLYPH_EYE, &tr("Eye break"), &tr("Nice, your eyes thank you."), 2000);
        } else {
            toast(GLYPH_EYE, &tr("Eye break"), &tr("Done. Try looking away from the screen next time."), 2500);
        }
    }
    update_live();
}

/// Start a break now (from the view).
pub(crate) fn break_now(kind: Kind) {
    if ST.with(|s| s.borrow().is_none()) {
        return;
    }
    show(kind, win::now());
}

/// Snooze reminders (0 = end the snooze).
pub(crate) fn snooze(mins: u32) {
    let now = win::now();
    with(|s| {
        if mins == 0 {
            s.breaks.unsnooze()
        } else {
            s.breaks.snooze(now, mins)
        }
    });
    if mins > 0 {
        stop_countdown(false);
    }
    update_live();
}

/// Skip the running countdown, or the next due break.
pub(crate) fn skip() {
    if with(|s| s.countdown.is_some()).unwrap_or(false) {
        stop_countdown(false);
        return;
    }
    let cfg = break_config();
    let now = win::now();
    with(|s| {
        let next = s.breaks.due(&cfg, now).or_else(|| Kind::ALL.into_iter().filter_map(|k| s.breaks.remaining(&cfg, k).map(|r| (r, k))).min().map(|(_, k)| k));
        if let Some(k) = next {
            s.breaks.reset(k);
        }
    });
    update_live();
}

/// History was deleted: drop goal notices of today.
pub(crate) fn after_delete() {
    settings::remove(keys::GOALS_NOTIFIED);
    update_live();
}

// ---- night light ---------------------------------------------------------------------------------

fn night_time() -> Option<NaiveTime> {
    let t = settings::get_str(keys::NIGHT_AT, "19:00");
    NaiveTime::parse_from_str(t.trim(), "%H:%M").ok()
}

fn night_schedule() {
    with(|s| runtime::cancel(std::mem::take(&mut s.night_timer)));
    if !settings::get_bool(keys::NIGHT_ON, false) {
        return;
    }
    let Some(at) = night_time() else { return };
    let now = Local::now();
    let today_at = now.date_naive().and_time(at);
    let fired_today = with(|s| s.night_fired == Some(now.date_naive())).unwrap_or(false);
    let local_now = now.naive_local();
    let wait = if local_now < today_at {
        (today_at - local_now).num_seconds()
    } else if !fired_today && (local_now - today_at).num_minutes() < 30 {
        0
    } else {
        (today_at + chrono::Duration::days(1) - local_now).num_seconds()
    };
    let ms = (wait.clamp(1, 15 * 60) * 1000) as u32;
    with(|s| s.night_timer = runtime::after(ms, night_check));
}

fn night_check() {
    with(|s| s.night_timer = TimerId(0));
    if let Some(at) = night_time() {
        let now = Local::now();
        let mins = now.hour() as i64 * 60 + now.minute() as i64 - (at.hour() as i64 * 60 + at.minute() as i64);
        let fired = with(|s| s.night_fired == Some(now.date_naive())).unwrap_or(true);
        if (0..30).contains(&mins) && !fired && settings::get_bool(keys::NIGHT_ON, false) && !in_game() && !util::foreground_is_fullscreen(None) {
            with(|s| s.night_fired = Some(now.date_naive()));
            toast(GLYPH_NIGHT, &tr("Evening"), &tr("Turn on Night light to rest your eyes: Kinora > Eye care > Night light."), 8000);
        }
    }
    night_schedule();
}

// ---- live state ----------------------------------------------------------------------------------

fn update_live() {
    let cfg = break_config();
    let now = win::now();
    let l = with(|s| Live {
        running: true,
        recording: s.clock.recording(),
        present: s.clock.present(),
        current: s.clock.focused().filter(|_| s.clock.recording()).map(|k| k.app.clone()),
        next: [Kind::Eye, Kind::Stand, Kind::Water].map(|k| s.breaks.remaining(&cfg, k)),
        snoozed_until: s.breaks.snoozed_until(now),
        waiting: s.waiting,
        countdown: s.countdown.as_ref().map(|c| c.left),
    })
    .unwrap_or_default();
    api::set_live(l);
}

// ---- events --------------------------------------------------------------------------------------

fn game_start(exe: &str) {
    with(|s| s.game = true);
    stop_countdown(false);
    let n = exe.trim().to_lowercase();
    if !n.is_empty() {
        let mut l = settings::get_list(keys::LEARNED_GAMES);
        if !l.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
            l.push(n);
            if l.len() > 200 {
                l.remove(0);
            }
            settings::set_list(keys::LEARNED_GAMES, &l);
        }
    }
}

fn game_stop() {
    with(|s| s.game = false);
    runtime::after(8000, deliver_goals);
}

fn recording(payload: &str) {
    let head = payload.trim().split([' ', ':', ',', ';', '|']).next().unwrap_or("").to_ascii_lowercase();
    let on = match head.as_str() {
        "start" | "resume" | "recording" | "record" | "countdown" | "pause" | "paused" => Some(true),
        "stop" | "stopped" | "done" | "end" | "cancel" | "cancelled" | "canceled" | "failed" => Some(false),
        _ => None,
    };
    if let Some(on) = on {
        with(|s| s.recording = on);
        if on {
            stop_countdown(false);
        }
    }
}

impl Module for WellbeingModule {
    fn id(&self) -> &'static str {
        "wellbeing"
    }

    fn start(&mut self) {
        pages();
        ensure_defaults();
        store::start();
        let now = win::now();
        let mut clock = Clock::new(now, idle_after(), TICK);
        let _ = clock.set_paused(now, tracking_off());
        ST.with(|s| {
            *s.borrow_mut() = Some(State {
                clock,
                breaks: Breaks::default(),
                timer: TimerId(0),
                ticks: 0,
                last_tick: now,
                game: false,
                recording: false,
                waiting: None,
                pending_goals: Vec::new(),
                countdown: None,
                tip: (now / 3600) as usize % breaks::TIPS.len(),
                night_timer: TimerId(0),
                night_fired: None,
                excluded: load_excluded(),
            })
        });
        self.shell_l = Some(shell::listen(|e, h| match e {
            shell::Event::Activated => on_focus(h),
            shell::Event::Changed if h == shell::foreground() => {
                // Title change of the foreground window: a browser may have switched sites.
                let site_tracking = settings::get_bool(keys::SITES, true);
                let browser = site_tracking && with(|s| s.clock.focused().is_some_and(|k| is_browser(&k.app, &store::app_meta(&k.app).exe))).unwrap_or(false);
                if browser {
                    on_focus(h);
                }
            }
            _ => {}
        }));
        self.listeners = vec![
            runtime::on("power", |_| check_now()),
            runtime::on("game.start", game_start),
            runtime::on("game.stop", |_| game_stop()),
            runtime::on("kinora.recording", recording),
        ];
        self.session = win::SessionWatch::start(on_session);
        self.hk = Some(hotkeys::bind(keys::SKIP_HOTKEY, "", skip));
        refocus();
        schedule((TICK * 1000) as u32);
        night_schedule();
        update_live();
    }

    fn stop(&mut self) {
        if let Some(l) = self.shell_l.take() {
            shell::unlisten(l);
        }
        for l in self.listeners.drain(..) {
            runtime::off(l);
        }
        if let Some(h) = self.hk.take() {
            hotkeys::unbind(h);
        }
        self.session = None;
        stop_countdown(false);
        let now = win::now();
        if let Some(sp) = with(|s| {
            runtime::cancel(std::mem::take(&mut s.timer));
            runtime::cancel(std::mem::take(&mut s.night_timer));
            s.clock.finish(now)
        }) {
            commit(sp);
        }
        store::flush();
        ST.with(|s| *s.borrow_mut() = None);
        api::set_live(Live::default());
    }

    fn on_setting(&mut self, key: &str) {
        let all = key == settings::ALL;
        if !all && !key.starts_with("wellbeing.") {
            return;
        }
        let now = win::now();
        if all || key == keys::ENABLED || key == keys::PAUSED {
            if let Some(sp) = with(|s| s.clock.set_paused(now, tracking_off())) {
                commit(sp);
                store::flush();
            }
        }
        if all || key == keys::IDLE_MIN {
            with(|s| s.clock.idle_after = idle_after());
        }
        if all || key == keys::EXCLUDE || key == keys::SITES {
            with(|s| s.excluded = load_excluded());
            refocus();
        }
        if all || key == keys::NIGHT_ON || key == keys::NIGHT_AT {
            night_schedule();
        }
        update_live();
    }
}
