//! The automations and their run log in memory (any thread), saved atomically to
//! `%APPDATA%\Kinora\automations.json` / `automation-runs.json`.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::LazyLock;

use kinora_shell_core::util;
use parking_lot::Mutex;

use crate::model::{Automation, File, RunRecord, RunsFile, VERSION};

/// In-memory state.
pub struct Store {
    /// The automations.
    pub file: File,
    /// Their runs.
    pub runs: RunsFile,
    /// The file could not be used as is (newer version): never overwritten.
    pub read_only: bool,
    /// Why loading failed (English), shown in the view.
    pub error: Option<String>,
}

static STORE: LazyLock<Mutex<Store>> = LazyLock::new(|| Mutex::new(load()));
static SAVE: Mutex<()> = Mutex::new(());
static VER: AtomicU64 = AtomicU64::new(1);
/// Automations whose actions are running now.
pub(crate) static RUNNING: Mutex<Option<HashSet<u64>>> = Mutex::new(None);

/// `automations.json`.
pub fn path() -> PathBuf {
    util::data_dir().join("automations.json")
}

/// `automation-runs.json`.
pub fn runs_path() -> PathBuf {
    util::data_dir().join("automation-runs.json")
}

fn load() -> Store {
    let mut s = Store { file: File { version: VERSION, automations: Vec::new() }, runs: RunsFile { version: VERSION, ..Default::default() }, read_only: false, error: None };
    if let Some(text) = util::read_text(&path()) {
        match File::parse(&text) {
            Ok(f) => s.file = f,
            Err(e) if e.contains("this Kinora reads") => {
                util::log(format!("automations: {e}; not touching it"));
                s.read_only = true;
                s.error = Some(e);
            }
            Err(e) => {
                let bad = util::data_dir().join("automations.broken.json");
                let _ = std::fs::rename(path(), &bad);
                util::log(format!("automations: {e}; moved to {}", bad.display()));
                s.error = Some(format!("{e} (kept as automations.broken.json)"));
            }
        }
    }
    if let Some(text) = util::read_text(&runs_path()) {
        if let Ok(r) = serde_json::from_str::<RunsFile>(&text) {
            s.runs = r;
        }
    }
    s.file.version = VERSION;
    s
}

/// Lock the store.
pub fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    f(&mut STORE.lock())
}

/// Bumped on every change (the view polls it).
pub fn version() -> u64 {
    VER.load(Ordering::SeqCst)
}

fn bump() {
    VER.fetch_add(1, Ordering::SeqCst);
}

/// Write `automations.json` (and the log when `runs`) as they are now.
pub fn save(runs: bool) {
    bump();
    let _g = SAVE.lock();
    let (ro, file, log) = with(|s| (s.read_only, s.file.to_json(), runs.then(|| serde_json::to_string(&s.runs).unwrap_or_default())));
    if ro {
        return;
    }
    if let Err(e) = util::write_atomic(&path(), file.as_bytes()) {
        util::log(format!("automations: could not save: {e}"));
    }
    if let Some(log) = log {
        if let Err(e) = util::write_atomic(&runs_path(), log.as_bytes()) {
            util::log(format!("automations: could not save the run log: {e}"));
        }
    }
}

/// A copy of one automation.
pub fn get(id: u64) -> Option<Automation> {
    with(|s| s.file.automations.iter().find(|a| a.id == id).cloned())
}

/// Change one automation in place (saved). False when it is gone.
pub fn update(id: u64, f: impl FnOnce(&mut Automation)) -> bool {
    let found = with(|s| match s.file.automations.iter_mut().find(|a| a.id == id) {
        Some(a) => {
            f(a);
            true
        }
        None => false,
    });
    if found {
        save(false);
    }
    found
}

/// Add an automation (id and creation time assigned). Returns the id.
pub fn insert(mut a: Automation) -> u64 {
    let id = with(|s| {
        let id = s.file.automations.iter().map(|a| a.id).max().unwrap_or(0) + 1;
        a.id = id;
        if a.created == 0 {
            a.created = crate::time::now();
        }
        a.last_run = None;
        a.last_result = None;
        a.next_due = None;
        s.file.automations.push(a);
        id
    });
    save(false);
    id
}

/// Remove an automation and its log.
pub fn remove(id: u64) {
    with(|s| {
        s.file.automations.retain(|a| a.id != id);
        s.runs.runs.remove(&id.to_string());
    });
    save(true);
}

/// Append a run to the log. A skip with the same reason as the last record only refreshes its
/// time (a frequent trigger whose condition does not hold fills nothing).
pub fn log_run(id: u64, r: RunRecord) {
    with(|s| {
        let list = s.runs.runs.entry(id.to_string()).or_default();
        if !r.skipped.is_empty() {
            if let Some(last) = list.last_mut() {
                if last.skipped == r.skipped && last.cause == r.cause {
                    last.at = r.at;
                    return;
                }
            }
        }
        s.runs.push(id, r);
    });
    save(true);
}

/// Mark an automation as running; false when it already runs.
pub fn begin(id: u64) -> bool {
    RUNNING.lock().get_or_insert_with(HashSet::new).insert(id)
}

/// Its run ended.
pub fn end(id: u64) {
    if let Some(s) = RUNNING.lock().as_mut() {
        s.remove(&id);
    }
    bump();
}

/// Are its actions running now?
pub fn is_running(id: u64) -> bool {
    RUNNING.lock().as_ref().is_some_and(|s| s.contains(&id))
}
