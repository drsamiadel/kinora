//! Thread-safe API for the GPUI views: reports, goals, categories, exclusions, privacy actions
//! and the live state of the tracker and the break scheduler. Data reads may touch day files:
//! call [`report`] / [`week`] / [`export_csv`] from a background executor.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{Datelike, Duration, Local, NaiveDate};
use kinora_shell_core::{runtime, settings, tr, trf};
use parking_lot::Mutex;

use crate::breaks::{DayStats, Kind};
use crate::category::{Category, Mapping};
use crate::entry::Entry;
use crate::goals::{self, Goal};
use crate::report::{self, Cats, DayReport};
use crate::{keys, module, store};

/// Live state for the views (updated by the shell-thread module).
#[derive(Clone, Debug, Default)]
pub struct Live {
    /// The module runs.
    pub running: bool,
    /// Screen time is being recorded (enabled, not paused, user present).
    pub recording: bool,
    /// The user is present (not idle, not locked).
    pub present: bool,
    /// App id in the foreground (when counted).
    pub current: Option<String>,
    /// Active seconds until the next break of each [`Kind`] (`None` = off).
    pub next: [Option<u32>; 3],
    /// Reminders snoozed until (unix s), 0 = no.
    pub snoozed_until: i64,
    /// Why a due reminder waits (English: "a game", "a call", …).
    pub waiting: Option<&'static str>,
    /// Seconds left in a running 20-20-20 countdown.
    pub countdown: Option<u32>,
}

static LIVE: Mutex<Live> = Mutex::new(Live {
    running: false,
    recording: false,
    present: false,
    current: None,
    next: [None; 3],
    snoozed_until: 0,
    waiting: None,
    countdown: None,
});

/// Snapshot of the live state.
pub fn live() -> Live {
    LIVE.lock().clone()
}

static LIVE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Changes whenever the live state changes.
pub fn live_generation() -> u64 {
    LIVE_GEN.load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn set_live(l: Live) {
    *LIVE.lock() = l;
    LIVE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Changes when stored data or the live state changes.
pub fn generation() -> u64 {
    store::generation()
}

// ---- categories, exclusions ----------------------------------------------------------------------

/// The user's category mapping (settings).
pub fn mapping() -> Mapping {
    Mapping::parse(&settings::get_list(keys::CATEGORY_MAP), &settings::get_list(keys::LEARNED_GAMES))
}

/// Apps not tracked.
pub fn excluded() -> HashSet<String> {
    settings::get_list(keys::EXCLUDE).into_iter().map(|s| s.to_lowercase()).collect()
}

/// Is an app excluded?
pub fn is_excluded(app: &str) -> bool {
    let a = app.to_lowercase();
    settings::get_list(keys::EXCLUDE).iter().any(|s| s.to_lowercase() == a)
}

/// Category of an app (with its known exe) or a site.
pub fn classify(m: &Mapping, app: &str, site: Option<&str>) -> Category {
    let meta = store::app_meta(app);
    m.classify(app, &meta.exe, site)
}

/// Set the category of an app id (or `site:<name>`); `None` = back to the default.
pub fn set_category(key: &str, cat: Option<Category>) {
    let mut m = mapping();
    m.set(key, cat);
    settings::set_list(keys::CATEGORY_MAP, &m.to_list());
    store_bump();
}

/// Exclude / include an app.
pub fn set_excluded(app: &str, on: bool) {
    let mut list = settings::get_list(keys::EXCLUDE);
    list.retain(|s| !s.eq_ignore_ascii_case(app));
    if on {
        list.push(app.to_owned());
    }
    settings::set_list(keys::EXCLUDE, &list);
    store_bump();
}

fn store_bump() {
    // Re-classifies every day: views reload on the new generation.
    store::touch();
}

// ---- reports -------------------------------------------------------------------------------------

static CACHE: Mutex<Option<HashMap<NaiveDate, Vec<Entry>>>> = Mutex::new(None);

fn day_entries(date: NaiveDate) -> Vec<Entry> {
    let today = Local::now().date_naive();
    if date >= today {
        return store::load_day(date);
    }
    if let Some(v) = CACHE.lock().as_ref().and_then(|c| c.get(&date).cloned()) {
        return v;
    }
    let v = store::load_day(date);
    let mut c = CACHE.lock();
    let c = c.get_or_insert_with(HashMap::new);
    if c.len() > 64 {
        c.clear();
    }
    c.insert(date, v.clone());
    v
}

/// The report of one day (excluded apps removed).
pub fn report(date: NaiveDate) -> DayReport {
    let m = mapping();
    let ex = excluded();
    let es: Vec<Entry> = day_entries(date).into_iter().filter(|e| !ex.contains(&e.a.to_lowercase())).collect();
    let classify = |a: &str, s: Option<&str>| classify(&m, a, s);
    report::day_report(date, &es, &Local, &classify)
}

/// Category totals for the 7 days ending on `end` (oldest first).
pub fn week(end: NaiveDate) -> Vec<(NaiveDate, Cats)> {
    (0..7).rev().map(|i| end - Duration::days(i)).map(|d| (d, report(d).cats)).collect()
}

/// Write a CSV of `from..=to` to `path`; returns the number of rows.
pub fn export_csv(path: &Path, from: NaiveDate, to: NaiveDate) -> std::io::Result<usize> {
    let m = mapping();
    let ex = excluded();
    let mut all = Vec::new();
    let mut d = from;
    while d <= to {
        all.extend(day_entries(d).into_iter().filter(|e| !ex.contains(&e.a.to_lowercase())));
        d += Duration::days(1);
    }
    let classify = |a: &str, s: Option<&str>| classify(&m, a, s);
    let name = |a: &str| store::app_meta(a).name;
    let text = report::csv(&all, &Local, &name, &classify);
    // BOM so Excel opens UTF-8 (Arabic app names) correctly.
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(text.as_bytes());
    std::fs::write(path, bytes)?;
    Ok(all.len())
}

/// First day with data (for "export all").
pub fn first_day() -> Option<NaiveDate> {
    store::days_with_data().last().copied()
}

/// Friendly app name.
pub fn app_name(app: &str) -> String {
    store::app_meta(app).name
}

/// Exe path of an app (for its icon), or the app id itself.
pub fn icon_key(app: &str) -> String {
    let m = store::app_meta(app);
    if app.contains('\\') || m.exe.is_empty() {
        app.to_owned()
    } else {
        m.exe
    }
}

// ---- goals ---------------------------------------------------------------------------------------

/// Goals from settings.
pub fn goals() -> Vec<Goal> {
    goals::parse_list(&settings::get_list(keys::GOALS))
}

/// Save goals.
pub fn set_goals(g: &[Goal]) {
    let v: Vec<String> = g.iter().map(Goal::to_setting).collect();
    settings::set_list(keys::GOALS, &v);
}

/// Weekend days from settings.
pub fn weekend() -> &'static [chrono::Weekday] {
    goals::weekend_days(settings::get_int(keys::WEEKEND, 0))
}

/// Goal progress for a day report.
pub fn goal_status(g: &Goal, r: &DayReport) -> goals::Status {
    g.status(r, r.date.weekday(), weekend())
}

/// English-source label of a goal target, translated.
pub fn target_label(t: &goals::Target) -> String {
    match t {
        goals::Target::Total => tr("Total screen time"),
        goals::Target::Cat(c) => tr(c.label()),
        goals::Target::App(a) => app_name(a),
    }
}

// ---- privacy & control ---------------------------------------------------------------------------

/// Pause / resume tracking.
pub fn set_paused(p: bool) {
    settings::set_bool(keys::PAUSED, p);
}

/// Is tracking paused (or off)?
pub fn paused() -> bool {
    settings::get_bool(keys::PAUSED, false) || !settings::get_bool(keys::ENABLED, true)
}

/// Delete all history (screen time + break stats). Irreversible: views confirm first.
pub fn delete_history() {
    *CACHE.lock() = None;
    store::delete_all();
    runtime::post(module::after_delete);
}

// ---- breaks --------------------------------------------------------------------------------------

/// Break stats of a day.
pub fn break_stats(date: NaiveDate) -> DayStats {
    store::day_stats(date)
}

/// Start a break of this kind now.
pub fn take_break(kind: Kind) {
    runtime::post(move || module::break_now(kind));
}

/// Snooze reminders for `mins` minutes (0 = end the snooze).
pub fn snooze(mins: u32) {
    runtime::post(move || module::snooze(mins));
}

/// Skip the running / next break.
pub fn skip() {
    runtime::post(module::skip);
}

// ---- formatting ----------------------------------------------------------------------------------

/// "2 h 05 min" / "45 min" / "< 1 min", translated.
pub fn fmt_dur(secs: u32) -> String {
    let (h, m) = report::hm(secs);
    if secs > 0 && h == 0 && m == 0 {
        tr("< 1 min")
    } else if h == 0 {
        trf!("%d min", m)
    } else if m == 0 {
        trf!("%d h", h)
    } else {
        trf!("%d h %d min", h, m)
    }
}

/// Short "2.5 h" / "40 m" for chart axes.
pub fn fmt_short(secs: u32) -> String {
    if secs >= 3600 {
        let h = secs as f64 / 3600.0;
        if h >= 10.0 {
            trf!("%d h", h.round() as u32)
        } else {
            trf!("%.1f h", h)
        }
    } else {
        trf!("%d min", (secs + 30) / 60)
    }
}
