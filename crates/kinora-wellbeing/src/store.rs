//! The shared activity store and its writer thread.
//!
//! * Today's entries live in memory ([`today_entries`]), aggregated per hour / app / site, so
//!   views read them without touching the disk.
//! * New entries are queued and handed to a background-priority **writer thread** in batches
//!   ([`flush`]): the shell thread never does file I/O (it also runs the keyboard hook).
//! * The writer appends JSON lines to `activity\YYYY-MM-DD.jsonl`, rewrites finished days
//!   aggregated (compaction), applies the retention setting, resolves friendly app names
//!   (`activity\apps.json`) and saves break stats (`activity\breaks.json`).

use std::collections::{BTreeMap, HashMap};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};

use chrono::{Local, NaiveDate};
use crossbeam_channel::{unbounded, Sender};
use kinora_shell_core::{settings, shell, util};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::breaks::{self, DayStats, Stats};
use crate::entry::{self, local_date, Entry};
use crate::keys;

/// What Kinora knows about an app id.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AppMeta {
    /// Friendly name ("Visual Studio Code").
    pub name: String,
    /// Exe path of the process (Store apps / AUMIDs too), may be empty.
    #[serde(default)]
    pub exe: String,
}

struct Store {
    today: NaiveDate,
    entries: Vec<Entry>,
    unsent: Vec<Entry>,
    apps: HashMap<String, AppMeta>,
    stats: Stats,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| {
    Mutex::new(Store { today: Local::now().date_naive(), entries: Vec::new(), unsent: Vec::new(), apps: HashMap::new(), stats: Stats::new() })
});
static GEN: AtomicU64 = AtomicU64::new(1);
static TX: OnceLock<Sender<Msg>> = OnceLock::new();

enum Msg {
    Startup,
    Append(Vec<Entry>),
    Compact(NaiveDate),
    Resolve(String, String),
    SaveStats,
    DeleteAll,
}

/// `<data_dir>\activity`.
pub fn dir() -> PathBuf {
    util::data_dir().join("activity")
}

/// Changes whenever stored data changes (views redraw on a new value).
pub fn generation() -> u64 {
    GEN.load(Ordering::Relaxed)
}

fn bump() {
    GEN.fetch_add(1, Ordering::Relaxed);
}

/// Mark data as changed (e.g. a category edit) so views reload.
pub fn touch() {
    bump();
}

fn send(m: Msg) {
    let tx = TX.get_or_init(|| {
        let (tx, rx) = unbounded::<Msg>();
        let _ = std::thread::Builder::new().name("kinora-wellbeing-writer".into()).spawn(move || writer(rx));
        tx
    });
    let _ = tx.send(m);
}

/// Start the writer (loads today's file, names, stats; compacts and prunes old days).
pub fn start() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !STARTED.swap(true, Ordering::SeqCst) {
        send(Msg::Startup);
    }
}

fn merge(into: &mut Vec<Entry>, e: &Entry) {
    match into.iter_mut().find(|x| x.h == e.h && x.a == e.a && x.s == e.s) {
        Some(x) => x.d = x.d.saturating_add(e.d),
        None => into.push(e.clone()),
    }
}

/// Add new entries (shell thread). Handles day rollover: the finished day is flushed and
/// queued for compaction.
pub fn add(entries: Vec<Entry>) {
    if entries.is_empty() {
        return;
    }
    let today = Local::now().date_naive();
    let rolled = {
        let mut s = STORE.lock();
        let rolled = (s.today != today).then_some(s.today);
        if rolled.is_some() {
            s.today = today;
            s.entries.clear();
        }
        for e in &entries {
            if local_date(e.h, &Local) == s.today {
                merge(&mut s.entries, e);
            }
            s.unsent.push(e.clone());
        }
        rolled
    };
    bump();
    if let Some(old) = rolled {
        flush();
        send(Msg::Compact(old));
    }
}

/// Hand queued entries to the writer.
pub fn flush() {
    let batch = std::mem::take(&mut STORE.lock().unsent);
    if !batch.is_empty() {
        send(Msg::Append(batch));
    }
}

/// Remember an app id (and its exe); its friendly name is resolved in the background once.
pub fn note_app(app: &str, exe: &str) {
    {
        let mut s = STORE.lock();
        match s.apps.get_mut(app) {
            Some(m) => {
                if m.exe.is_empty() && !exe.is_empty() {
                    m.exe = exe.to_owned();
                }
                return;
            }
            None => {
                s.apps.insert(app.to_owned(), AppMeta { name: fallback_name(app), exe: exe.to_owned() });
            }
        }
    }
    send(Msg::Resolve(app.to_owned(), exe.to_owned()));
}

/// A readable name without the shell: exe file stem, or the AUMID's app part.
pub fn fallback_name(app: &str) -> String {
    let last = app.rsplit(['\\', '/']).next().unwrap_or(app);
    let stem = last.strip_suffix(".exe").or_else(|| last.strip_suffix(".EXE")).unwrap_or(last);
    if app.contains('\\') {
        let mut c = stem.chars();
        return match c.next() {
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
            None => app.to_owned(),
        };
    }
    // "Publisher.App_hash!Entry" → "App"
    let family = stem.split('!').next().unwrap_or(stem);
    let family = family.split('_').next().unwrap_or(family);
    family.rsplit('.').next().filter(|s| !s.is_empty()).unwrap_or(family).to_owned()
}

/// Metadata of an app id.
pub fn app_meta(app: &str) -> AppMeta {
    STORE.lock().apps.get(app).cloned().unwrap_or_else(|| AppMeta { name: fallback_name(app), exe: String::new() })
}

/// Today's date as the store sees it.
pub fn today() -> NaiveDate {
    STORE.lock().today
}

/// Today's entries (aggregated, in memory).
pub fn today_entries() -> Vec<Entry> {
    let s = STORE.lock();
    if s.today == Local::now().date_naive() {
        s.entries.clone()
    } else {
        Vec::new()
    }
}

/// Entries of a day: memory for today, the day file otherwise (call off the UI thread).
pub fn load_day(date: NaiveDate) -> Vec<Entry> {
    if date == Local::now().date_naive() && STORE.lock().today == date {
        return today_entries();
    }
    let mut v = util::read_text(&dir().join(entry::file_name(date))).map(|t| entry::parse_lines(&t)).unwrap_or_default();
    v.extend(STORE.lock().unsent.iter().filter(|e| local_date(e.h, &Local) == date).cloned());
    entry::coalesce(&v)
}

/// Dates that have a day file (newest first).
pub fn days_with_data() -> Vec<NaiveDate> {
    let mut v: Vec<NaiveDate> = std::fs::read_dir(dir())
        .map(|rd| rd.flatten().filter_map(|e| entry::parse_file_name(&e.file_name().to_string_lossy())).collect())
        .unwrap_or_default();
    v.sort_by(|a, b| b.cmp(a));
    v
}

/// Break stats of a day.
pub fn day_stats(date: NaiveDate) -> DayStats {
    STORE.lock().stats.get(&date.format("%Y-%m-%d").to_string()).copied().unwrap_or_default()
}

/// Count a reminder shown / break taken today and save.
pub fn count_break(kind: breaks::Kind, taken: bool) {
    {
        let mut s = STORE.lock();
        let key = Local::now().date_naive().format("%Y-%m-%d").to_string();
        let d = s.stats.entry(key).or_default();
        if taken {
            d.taken[kind.index()] += 1;
        } else {
            d.shown[kind.index()] += 1;
        }
        breaks::prune(&mut s.stats, 120);
    }
    bump();
    send(Msg::SaveStats);
}

/// Delete all history (day files, names, break stats) and clear memory.
pub fn delete_all() {
    {
        let mut s = STORE.lock();
        s.entries.clear();
        s.unsent.clear();
        s.apps.clear();
        s.stats.clear();
    }
    bump();
    send(Msg::DeleteAll);
}

// ---- writer thread -------------------------------------------------------------------------------

fn keep_days() -> Option<i64> {
    match settings::get_int(keys::KEEP, 2) {
        0 => Some(30),
        1 => Some(90),
        3 => None,
        _ => Some(366),
    }
}

fn background() {
    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

fn append(batch: Vec<Entry>) {
    let mut by_day: BTreeMap<NaiveDate, Vec<Entry>> = BTreeMap::new();
    for e in batch {
        by_day.entry(local_date(e.h, &Local)).or_default().push(e);
    }
    let d = dir();
    let _ = std::fs::create_dir_all(&d);
    for (day, es) in by_day {
        let text = entry::to_lines(&entry::coalesce(&es));
        let r = std::fs::OpenOptions::new().create(true).append(true).open(d.join(entry::file_name(day))).and_then(|mut f| f.write_all(text.as_bytes()));
        if let Err(e) = r {
            util::log(format!("wellbeing: cannot write activity: {e}"));
        }
    }
}

fn compact(day: NaiveDate) {
    let p = dir().join(entry::file_name(day));
    let Some(text) = util::read_text(&p) else { return };
    if text.starts_with(entry::COMPACT_HEADER) && text.lines().count() <= 1 + entry::coalesce(&entry::parse_lines(&text)).len() {
        return;
    }
    let es = entry::parse_lines(&text);
    if let Err(e) = util::write_atomic(&p, entry::compact_text(&es).as_bytes()) {
        util::log(format!("wellbeing: cannot compact {}: {e}", p.display()));
    }
}

fn prune_and_compact() {
    let today = Local::now().date_naive();
    let keep = keep_days();
    for day in days_with_data() {
        if day >= today {
            continue;
        }
        if keep.is_some_and(|k| (today - day).num_days() > k) {
            let _ = std::fs::remove_file(dir().join(entry::file_name(day)));
        } else {
            compact(day);
        }
    }
}

fn save_apps() {
    let apps: BTreeMap<String, AppMeta> = STORE.lock().apps.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    if let Ok(j) = serde_json::to_vec_pretty(&apps) {
        let _ = std::fs::create_dir_all(dir());
        let _ = util::write_atomic(&dir().join("apps.json"), &j);
    }
}

fn save_stats() {
    let stats = STORE.lock().stats.clone();
    if let Ok(j) = serde_json::to_vec(&stats) {
        let _ = std::fs::create_dir_all(dir());
        let _ = util::write_atomic(&dir().join("breaks.json"), &j);
    }
}

fn startup() {
    let today = Local::now().date_naive();
    let file = util::read_text(&dir().join(entry::file_name(today))).map(|t| entry::parse_lines(&t)).unwrap_or_default();
    let apps: HashMap<String, AppMeta> = util::read_text(&dir().join("apps.json")).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let stats: Stats = util::read_text(&dir().join("breaks.json")).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    {
        let mut s = STORE.lock();
        if s.today == today {
            for e in &file {
                merge(&mut s.entries, e);
            }
        }
        for (k, v) in apps {
            s.apps.entry(k).or_insert(v);
        }
        for (k, v) in stats {
            let d = s.stats.entry(k).or_default();
            for i in 0..3 {
                d.shown[i] += v.shown[i];
                d.taken[i] += v.taken[i];
            }
        }
    }
    bump();
    prune_and_compact();
}

fn resolve(app: &str, exe: &str) {
    let mut name = shell::display_name_for(app);
    if (name.is_empty() || name == app || name.contains('!')) && !exe.is_empty() {
        name = shell::display_name_for(&util::lower(exe));
    }
    if name.trim().is_empty() || name.contains('\\') {
        name = fallback_name(if exe.is_empty() { app } else { exe });
    }
    {
        let mut s = STORE.lock();
        let m = s.apps.entry(app.to_owned()).or_default();
        m.name = name;
        if m.exe.is_empty() {
            m.exe = exe.to_owned();
        }
    }
    bump();
    save_apps();
}

fn delete_files() {
    if let Ok(rd) = std::fs::read_dir(dir()) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(".jsonl") || n == "apps.json" || n == "breaks.json" || n.ends_with(".tmp") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

fn writer(rx: crossbeam_channel::Receiver<Msg>) {
    background();
    unsafe {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    for m in rx.iter() {
        let r = std::panic::catch_unwind(|| match m {
            Msg::Startup => startup(),
            Msg::Append(b) => append(b),
            Msg::Compact(d) => {
                compact(d);
                prune_and_compact();
            }
            Msg::Resolve(a, e) => resolve(&a, &e),
            Msg::SaveStats => save_stats(),
            Msg::DeleteAll => delete_files(),
        });
        if r.is_err() {
            util::log("wellbeing: writer task panicked");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_names() {
        assert_eq!(fallback_name(r"c:\program files\x\code.exe"), "Code");
        assert_eq!(fallback_name("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"), "WindowsTerminal");
        assert_eq!(fallback_name("MSEdge"), "MSEdge");
        let mut v = vec![Entry { h: 1, d: 2, a: "a".into(), s: None }];
        merge(&mut v, &Entry { h: 1, d: 3, a: "a".into(), s: None });
        merge(&mut v, &Entry { h: 1, d: 3, a: "a".into(), s: Some("x".into()) });
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].d, 5);
    }
}
