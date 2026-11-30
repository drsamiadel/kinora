//! The shell-thread module: schedules time triggers (one `runtime::after` timer for the earliest
//! due time, capped at five minutes so a sleep / clock change is noticed), subscribes to the
//! events the enabled automations need, and runs actions on worker threads.
//!
//! Rules every run goes through ([`fire`]):
//! * Settings → Automations → "Run automations" must be on (Run now included);
//! * one run at a time per automation, at least [`MIN_GAP_SECS`] between runs (no loops);
//! * never while a game runs, unless the trigger is a game / app trigger or the automation
//!   says "also during games" — time triggers then wait for the game to end (within the
//!   grace period), event triggers are skipped;
//! * conditions are checked on the worker thread (the process list can take a few ms);
//! * "Run now" skips the conditions and the game rule, never the Confirm handling.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use kinora_shell_core::runtime::{self, ListenerId, Module, TimerId};
use kinora_shell_core::settings::{self, button, choice, header, live_note, toggle};
use kinora_shell_core::{services, shell, tr, trf, util};

use crate::matching::{self, Event, Facts, IdleTracker};
use crate::model::{Automation, LastResult, RunRecord, StepResult, Trigger};
use crate::runner::{self, AgentExecutor, Vars};
use crate::schedule::{self, Due, GRACE_SECS, MIN_GAP_SECS};
use crate::sensors::{self, Watch};
use crate::time::{self, System};
use crate::{keys, store, PAGE};

/// Longest single wait of the schedule timer (ms).
const MAX_WAIT_MS: i64 = 5 * 60 * 1000;
/// Idle check period (ms).
const IDLE_MS: u32 = 15_000;
/// Network check period (ms).
const NET_MS: u32 = 30_000;

#[derive(Default)]
struct Engine {
    timer: Option<TimerId>,
    master: bool,
    listeners: Vec<ListenerId>,
    // apps
    app_listener: Option<shell::ListenerId>,
    app_debounce: Option<TimerId>,
    apps: HashSet<String>,
    game_only: HashSet<String>,
    // game / focus / power
    game: Option<String>,
    focus: Option<bool>,
    power: Option<bool>,
    deferred: Vec<(u64, i64)>,
    // idle
    idle_timer: Option<TimerId>,
    idle: IdleTracker,
    // network
    net_timer: Option<TimerId>,
    net: Option<(bool, String)>,
    net_busy: bool,
    // watchers
    downloads: Option<Watch>,
    folders: HashMap<String, Watch>,
}

thread_local! {
    static E: RefCell<Engine> = RefCell::new(Engine::default());
}

fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> R {
    E.with(|e| f(&mut e.borrow_mut()))
}

/// Settings → Automations → "Run automations".
pub fn master_on() -> bool {
    settings::get_bool(keys::ENABLED, true)
}

fn enabled() -> Vec<Automation> {
    if !master_on() {
        return Vec::new();
    }
    store::with(|s| s.file.automations.iter().filter(|a| a.enabled).cloned().collect())
}

/// Prayer times of the local date of `at` (+ `plus` days) at the user's location.
pub fn prayer_days(at: i64, plus: i64) -> Option<[i64; 6]> {
    let loc = kinora_faith::location();
    let (d, _) = kinora_faith::tz::local_parts(&loc.tz, at);
    let day = kinora_faith::prayer::days_from_civil(d.0, d.1, d.2) + plus;
    Some(kinora_faith::day_at(&loc, kinora_faith::prayer::civil_from_days(day)).times)
}

/// The next due time of a time trigger after `after`.
pub fn next_due(t: &Trigger, after: i64, anchor: Option<i64>) -> Option<i64> {
    schedule::next_due(t, after, anchor, &System, &prayer_days)
}

// ---- reload: sensors + schedule -------------------------------------------------------------

/// Re-read the automations: start / stop the watchers and reschedule (shell thread).
pub fn reload() {
    if !runtime::is_shell_thread() {
        runtime::post(reload);
        return;
    }
    let list = enabled();
    let needs = |f: fn(&Trigger) -> bool| list.iter().any(|a| f(&a.trigger));
    let apps = needs(|t| matches!(t, Trigger::AppStart { .. } | Trigger::AppExit { .. }));
    let idle = needs(|t| matches!(t, Trigger::Idle { .. } | Trigger::BackFromIdle { .. }));
    let net = needs(|t| matches!(t, Trigger::NetworkConnected { .. } | Trigger::NetworkDisconnected));
    let downloads = needs(|t| matches!(t, Trigger::DownloadFinished { .. }));
    let folders: HashSet<String> = list
        .iter()
        .filter_map(|a| match &a.trigger {
            Trigger::FileAdded { folder, .. } => Some(resolve_folder(folder)),
            _ => None,
        })
        .collect();
    set_app_watch(apps);
    set_idle_watch(idle);
    set_net_watch(net);
    with(|e| {
        if downloads && e.downloads.is_none() {
            e.downloads = sensors::watch_downloads(|p| post_event(Event::Download(p.display().to_string())));
        } else if !downloads {
            e.downloads = None;
        }
        e.folders.retain(|k, _| folders.contains(k));
    });
    for f in folders {
        if with(|e| e.folders.contains_key(&f)) {
            continue;
        }
        let norm = f.clone();
        if let Some(w) = sensors::watch_folder(PathBuf::from(&f), move |p| post_event(Event::File { folder: norm.clone(), path: p.display().to_string() })) {
            with(|e| e.folders.insert(f, w));
        }
    }
    tick();
}

/// `""` = the Downloads folder; normalised.
fn resolve_folder(folder: &str) -> String {
    let f = folder.trim();
    if f.is_empty() {
        matching::norm_folder(&kinora_downloads::download_dir().to_string_lossy())
    } else {
        matching::norm_folder(f)
    }
}

fn post_event(e: Event) {
    runtime::post(move || on_event(e));
}

fn set_app_watch(on: bool) {
    let running = with(|e| e.app_listener.is_some());
    if on && !running {
        let set = window_apps();
        let id = shell::listen(|ev, _| {
            if matches!(ev, shell::Event::Created | shell::Event::Destroyed) {
                // a burst of window changes → one diff
                let old = with(|e| e.app_debounce.take());
                if let Some(t) = old {
                    runtime::cancel(t);
                }
                let t = runtime::after(800, || {
                    with(|e| e.app_debounce = None);
                    diff_apps();
                });
                with(|e| e.app_debounce = Some(t));
            }
        });
        with(|e| {
            e.apps = set;
            e.app_listener = Some(id);
        });
    } else if !on && running {
        if let Some(id) = with(|e| e.app_listener.take()) {
            shell::unlisten(id);
        }
        if let Some(t) = with(|e| e.app_debounce.take()) {
            runtime::cancel(t);
        }
        with(|e| e.apps.clear());
    }
}

/// Lower-case exe paths of the apps with a window.
fn window_apps() -> HashSet<String> {
    shell::windows().into_iter().filter(|w| !w.exe.is_empty()).map(|w| w.exe.to_lowercase()).collect()
}

fn diff_apps() {
    let now = window_apps();
    let old = with(|e| std::mem::replace(&mut e.apps, now.clone()));
    for x in now.difference(&old) {
        on_event(Event::AppStart(x.clone()));
    }
    for x in old.difference(&now) {
        on_event(Event::AppExit(x.clone()));
    }
}

fn set_idle_watch(on: bool) {
    let running = with(|e| e.idle_timer.is_some());
    if on && !running {
        with(|e| e.idle.update(sensors::idle_secs()));
        let t = runtime::every(IDLE_MS, || {
            let evs = with(|e| e.idle.update(sensors::idle_secs()));
            for ev in evs {
                on_event(ev);
            }
        });
        with(|e| e.idle_timer = Some(t));
    } else if !on && running {
        if let Some(t) = with(|e| e.idle_timer.take()) {
            runtime::cancel(t);
        }
        with(|e| e.idle = IdleTracker::default());
    }
}

fn set_net_watch(on: bool) {
    let running = with(|e| e.net_timer.is_some());
    if on && !running {
        check_net();
        let t = runtime::every(NET_MS, check_net);
        with(|e| e.net_timer = Some(t));
    } else if !on && running {
        if let Some(t) = with(|e| e.net_timer.take()) {
            runtime::cancel(t);
        }
        with(|e| e.net = None);
    }
}

fn check_net() {
    if with(|e| std::mem::replace(&mut e.net_busy, true)) {
        return;
    }
    let r = std::thread::Builder::new().name("kinora-automations-net".into()).spawn(|| {
        let now = sensors::network();
        runtime::post(move || {
            let old = with(|e| {
                e.net_busy = false;
                if e.net_timer.is_none() {
                    return None;
                }
                Some(e.net.replace(now.clone()))
            });
            // the first reading is the baseline; then only changes (or another Wi-Fi) count
            if let Some(Some(old)) = old {
                if old.0 != now.0 || (now.0 && old.1 != now.1) {
                    on_event(Event::Net { connected: now.0, wifi: now.1 });
                }
            }
        });
    });
    if r.is_err() {
        with(|e| e.net_busy = false);
    }
}

// ---- the schedule ---------------------------------------------------------------------------

/// Check the time triggers now and set the timer for the next one (shell thread).
pub fn tick() {
    if let Some(t) = with(|e| e.timer.take()) {
        runtime::cancel(t);
    }
    let now = time::now();
    let missed_on = settings::get_bool(keys::RUN_MISSED, true);
    let mut fire_list: Vec<(u64, &'static str)> = Vec::new();
    let mut skipped: Vec<(u64, i64)> = Vec::new();
    let mut changed = false;
    let mut earliest: Option<i64> = None;
    let on = master_on();
    store::with(|s| {
        for a in s.file.automations.iter_mut().filter(|a| on && a.enabled && a.trigger.is_timed()) {
            let due = match a.next_due {
                Some(d) => d,
                None => {
                    let anchor = if matches!(a.trigger, Trigger::Every { .. }) { Some(a.last_run.unwrap_or(now)) } else { None };
                    a.next_due = next_due(&a.trigger, now, anchor);
                    changed = true;
                    match a.next_due {
                        Some(d) => d,
                        None => continue,
                    }
                }
            };
            let d = schedule::classify(due, now, a.run_if_missed, missed_on);
            match d {
                Due::Wait => {}
                Due::Run => fire_list.push((a.id, "schedule")),
                Due::RunMissed => fire_list.push((a.id, "missed")),
                Due::Skip => skipped.push((a.id, due)),
            }
            if d != Due::Wait {
                a.next_due = next_due(&a.trigger, now, Some(due));
                changed = true;
            }
            if let Some(n) = a.next_due {
                earliest = Some(earliest.map_or(n, |e: i64| e.min(n)));
            }
        }
    });
    if changed {
        store::save(false);
    }
    for (id, due) in skipped {
        store::log_run(id, RunRecord { at: now, cause: "missed".into(), detail: time::fmt_hm(time::to_local(due, &System).minute), ok: false, skipped: "Missed while the PC was asleep or Kinora was closed".into(), steps: vec![] });
    }
    for (id, cause) in fire_list {
        fire(id, cause, Vars::default(), String::new());
    }
    let wait = earliest.map(|n| ((n - now) * 1000 + 500).clamp(1000, MAX_WAIT_MS)).unwrap_or(MAX_WAIT_MS);
    if on {
        let t = runtime::after(wait as u32, tick);
        with(|e| e.timer = Some(t));
    }
}

// ---- events ---------------------------------------------------------------------------------

fn on_event(ev: Event) {
    let dl = kinora_downloads::download_dir().to_string_lossy().into_owned();
    let (game_only_hit, app_known) = match &ev {
        Event::GameStart(x) | Event::GameExit(x) => {
            let base = matching::exe_base(x);
            with(|e| (e.game_only.contains(&base), e.apps.iter().any(|a| matching::exe_base(a) == base)))
        }
        _ => (false, false),
    };
    for a in enabled() {
        if !matching::matches(&a.trigger, &ev, &dl) {
            continue;
        }
        // App triggers also hear Game Mode, but only for games the window tracker did not
        // report (no double runs).
        match (&a.trigger, &ev) {
            (Trigger::AppStart { .. }, Event::GameStart(_)) if app_known => continue,
            (Trigger::AppExit { .. }, Event::GameExit(_)) if !game_only_hit => continue,
            _ => {}
        }
        let detail = ev.detail();
        let vars = match &ev {
            Event::Download(p) | Event::File { path: p, .. } => Vars { file: p.clone(), app: String::new() },
            Event::AppStart(x) | Event::AppExit(x) | Event::GameStart(x) | Event::GameExit(x) => Vars { file: String::new(), app: matching::exe_base(x) },
            _ => Vars::default(),
        };
        fire(a.id, "event", vars, detail);
    }
}

fn on_game_start(exe: &str) {
    let base = matching::exe_base(exe);
    let known = with(|e| {
        e.game = Some(exe.to_owned());
        e.apps.iter().any(|a| matching::exe_base(a) == base)
    });
    on_event(Event::GameStart(exe.to_owned()));
    if !known {
        with(|e| e.game_only.insert(base));
    }
}

fn on_game_stop() {
    let exe = with(|e| e.game.take()).unwrap_or_default();
    on_event(Event::GameExit(exe.clone()));
    with(|e| e.game_only.remove(&matching::exe_base(&exe)));
    // time triggers that waited for the game
    let now = time::now();
    for (id, at) in with(|e| std::mem::take(&mut e.deferred)) {
        if now - at <= GRACE_SECS {
            fire(id, "after_game", Vars::default(), String::new());
        }
    }
}

fn on_power() {
    let now = sensors::on_battery();
    let old = with(|e| std::mem::replace(&mut e.power, now));
    if let (Some(o), Some(n)) = (old, now) {
        if o != n {
            on_event(Event::Power { on_battery: n });
        }
    }
    // a resume from sleep also arrives here: check missed times now
    tick();
}

fn on_focus(payload: &str) {
    let on = !payload.trim().is_empty();
    let old = with(|e| e.focus.replace(on));
    if old.is_some_and(|o| o != on) || (old.is_none() && on) {
        on_event(Event::Focus(on));
    }
}

// ---- running ------------------------------------------------------------------------------

fn skip(id: u64, cause: &str, detail: String, why: &str) {
    store::log_run(id, RunRecord { at: time::now(), cause: cause.into(), detail, ok: false, skipped: why.into(), steps: vec![] });
}

/// Run automation `id` (shell thread). `cause`: `schedule`, `missed`, `event`, `startup`,
/// `after_game` or `manual` (Run now).
pub fn fire(id: u64, cause: &'static str, vars: Vars, detail: String) {
    if !runtime::is_shell_thread() {
        runtime::post(move || fire(id, cause, vars, detail));
        return;
    }
    if !master_on() {
        if cause == "manual" {
            services::notify(&tr("Automations"), &tr("Automations are turned off in Settings → Automations"));
        }
        return;
    }
    let Some(a) = store::get(id) else { return };
    let manual = cause == "manual";
    if !manual && !a.enabled {
        return;
    }
    let now = time::now();
    if !manual && !schedule::rate_ok(a.last_run, now) {
        util::log(format!("automations: {} ran less than {MIN_GAP_SECS} s ago; skipped", a.id));
        return;
    }
    let game = with(|e| e.game.clone());
    let in_game = services::game_active() || game.is_some();
    if !manual && in_game && !a.during_games {
        // game triggers may run; an app trigger only for the game itself
        let game_ok = match &a.trigger {
            Trigger::GameStart { .. } | Trigger::GameExit { .. } => true,
            Trigger::AppStart { name } | Trigger::AppExit { name } => game.as_deref().map_or(true, |g| matching::name_matches(name, g)),
            _ => false,
        };
        if !game_ok {
            if a.trigger.is_timed() {
                with(|e| {
                    if !e.deferred.iter().any(|d| d.0 == id) {
                        e.deferred.push((id, now));
                    }
                });
                util::log(format!("automations: {} waits for the game to end", a.id));
            } else {
                skip(id, cause, detail, "A game was running");
            }
            return;
        }
    }
    if !store::begin(id) {
        return;
    }
    let facts_game = game.or_else(|| in_game.then(String::new));
    let spawned = std::thread::Builder::new().name("kinora-automation-run".into()).spawn(move || run_worker(a, cause, vars, detail, facts_game, manual));
    if spawned.is_err() {
        store::end(id);
        util::log("automations: could not start a worker thread");
    }
}

fn run_worker(a: Automation, cause: &'static str, vars: Vars, detail: String, game: Option<String>, manual: bool) {
    let now = time::now();
    if !manual && !a.conditions.is_empty() {
        let l = time::to_local(now, &System);
        let running = if a.conditions.iter().any(|c| c.needs_processes()) { sensors::process_names() } else { Vec::new() };
        let facts = Facts { minute: l.minute, wday: l.wday, on_battery: sensors::on_battery(), game, running };
        if let Err(i) = matching::check_all(&a.conditions, &facts) {
            let why = format!("{}: {}", tr("Condition not met"), crate::text::condition_text(&a.conditions[i]));
            skip(a.id, cause, detail, &why);
            store::end(a.id);
            return;
        }
    }
    store::update(a.id, |x| x.last_run = Some(now));
    let steps = runner::run_actions(&a.name, &a.actions, &vars, &AgentExecutor);
    finish(&a, cause, detail, now, steps);
}

fn finish(a: &Automation, cause: &str, detail: String, at: i64, steps: Vec<StepResult>) {
    let ok = steps.iter().all(|s| s.ok);
    let summary = runner::steps_summary(&steps);
    store::update(a.id, |x| x.last_result = Some(LastResult { ok, text: summary.clone() }));
    store::log_run(a.id, RunRecord { at, cause: cause.into(), detail, ok, skipped: String::new(), steps });
    store::end(a.id);
    let mode = settings::get_int(keys::NOTIFY, 1);
    if mode == 2 || (mode == 1 && !ok) {
        let title = trf!("Automation: %ls", a.name);
        if ok {
            services::notify(&title, &summary);
        } else {
            services::notify_important(&title, &summary);
        }
    }
}

// ---- the module ---------------------------------------------------------------------------

fn summary_note() -> String {
    let (n, on) = store::with(|s| (s.file.automations.len(), s.file.automations.iter().filter(|a| a.enabled).count()));
    trf!("%d automations, %d switched on", n, on)
}

fn register_page() {
    settings::page(
        PAGE,
        "\u{E945}",
        66,
        vec![
            header("Automations"),
            toggle(keys::ENABLED, "Run automations", true).hint("Off: no automation runs, not even with Run now"),
            toggle(keys::RUN_MISSED, "Run missed automations after wake", true)
                .hint("A time that passed while the PC slept or Kinora was closed runs once when it is back (within 6 hours), for automations that allow it"),
            choice(keys::NOTIFY, "Notify me when an automation runs", &["Never", "Only when something fails", "Every run"], 1),
            live_note("Automations", summary_note),
            button("Open Automations", || services::open_tool(crate::TOOL_ID)),
        ],
    );
}

/// The automations module (`"automations"`).
#[derive(Default)]
pub struct AutomationsModule;

impl Module for AutomationsModule {
    fn id(&self) -> &'static str {
        "automations"
    }
    fn order(&self) -> i32 {
        // after the modules whose events / services it uses
        190
    }
    fn start(&mut self) {
        register_page();
        let ls = vec![
            runtime::on("power", |_| on_power()),
            runtime::on("game.start", |p| on_game_start(p)),
            runtime::on("game.stop", |_| on_game_stop()),
            runtime::on("focus.state", on_focus),
        ];
        with(|e| {
            e.listeners = ls;
            e.power = sensors::on_battery();
            e.master = master_on();
        });
        // "When Kinora starts" (once per start)
        for a in enabled() {
            if let Trigger::Startup { delay_secs } = a.trigger {
                let id = a.id;
                runtime::after((delay_secs.min(3600) * 1000).max(3000), move || fire(id, "startup", Vars::default(), String::new()));
            }
        }
        reload();
    }
    fn stop(&mut self) {
        set_app_watch(false);
        set_idle_watch(false);
        set_net_watch(false);
        let (ls, t) = with(|e| {
            e.downloads = None;
            e.folders.clear();
            (std::mem::take(&mut e.listeners), e.timer.take())
        });
        for l in ls {
            runtime::off(l);
        }
        if let Some(t) = t {
            runtime::cancel(t);
        }
    }
    fn on_setting(&mut self, key: &str) {
        if key == keys::ENABLED || key == settings::ALL {
            let on = master_on();
            if on && !with(|e| std::mem::replace(&mut e.master, on)) {
                // switched back on: times that passed while it was off are not "missed"
                store::with(|s| s.file.automations.iter_mut().for_each(|a| a.next_due = None));
                store::save(false);
            }
            with(|e| e.master = on);
            reload();
        } else if key.starts_with("downloads.folder") {
            reload();
        }
    }
}
