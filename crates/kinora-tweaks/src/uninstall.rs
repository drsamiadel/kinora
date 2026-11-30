//! Uninstaller engine: the program list, the running uninstaller, the leftover checklist and the
//! removal history (with `.reg` backups). One background-mode worker at a time; the view renders
//! [`snapshot`] and re-renders on [`SIGNAL`].

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use kinora_clean::fsutil::{self, fmt_size};
use kinora_clean::proc;
use kinora_clean::signal::Signal;
use kinora_shell_core::{tr, trf, util};

use crate::leftovers::{self, LKind, Leftover};
use crate::programs::{self, Kind, Program};
use crate::reg::Root;
use crate::runner::{self, RunOutcome};

/// Bumped whenever [`snapshot`] changes.
pub static SIGNAL: Signal = Signal::new();

/// Where the uninstaller is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// The program list.
    #[default]
    List,
    /// The program's uninstaller runs; Kinora waits for it.
    Running,
    /// Looking for leftovers.
    Scanning,
    /// The leftover checklist.
    Leftovers,
    /// Deleting the ticked leftovers.
    Deleting,
}

/// A past leftover cleanup (`uninstall-journal.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Unix seconds.
    pub at: i64,
    /// Program name.
    pub program: String,
    /// What was removed (display text).
    pub removed: Vec<String>,
    /// Folder holding the `.reg` backups (empty when no key was removed).
    pub backup_dir: String,
    /// Some removed keys were machine-wide (restoring needs administrator rights).
    #[serde(default)]
    pub machine_keys: bool,
}

/// What the Uninstaller view shows.
#[derive(Clone, Debug, Default)]
pub struct UView {
    /// Installed programs.
    pub programs: Vec<Program>,
    /// The list is being read.
    pub listing: bool,
    /// The list has been read at least once.
    pub listed: bool,
    /// Phase.
    pub phase: Phase,
    /// The program being removed.
    pub current: Option<Program>,
    /// After the uninstaller: the program still appears installed.
    pub still_installed: bool,
    /// Leftover checklist.
    pub leftovers: Vec<Leftover>,
    /// Status line (translated).
    pub status: String,
    /// Past cleanups, newest first.
    pub history: Vec<HistoryEntry>,
}

impl UView {
    /// (count, bytes) of ticked leftovers.
    pub fn selected(&self) -> (usize, u64) {
        self.leftovers.iter().filter(|l| l.checked).fold((0, 0), |(n, b), l| (n + 1, b + l.bytes))
    }
}

struct Inner {
    view: UView,
    /// Programs as they were before the current removal (shared-item checks).
    before: Vec<Program>,
    stop: Arc<AtomicBool>,
    busy: bool,
}

static STATE: Mutex<Option<Inner>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Inner) -> R) -> R {
    let mut g = STATE.lock();
    let inner = g.get_or_insert_with(|| Inner { view: UView { history: load_history(), ..Default::default() }, before: Vec::new(), stop: Arc::default(), busy: false });
    f(inner)
}

fn update(f: impl FnOnce(&mut UView)) {
    with(|i| f(&mut i.view));
    SIGNAL.bump();
}

/// Current state.
pub fn snapshot() -> UView {
    with(|i| i.view.clone())
}

fn worker(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    if !with(|i| !std::mem::replace(&mut i.busy, true)) {
        return false;
    }
    let ok = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            {
                let _bg = proc::Background::enter();
                f();
            }
            with(|i| i.busy = false);
            SIGNAL.bump();
        })
        .is_ok();
    if !ok {
        with(|i| i.busy = false);
    }
    ok
}

/// (Re)read the installed programs, then measure Store apps' folders in the background.
pub fn list() {
    update(|v| v.listing = true);
    let started = worker("kinora-uninstall-list", || {
        let progs = programs::list_all();
        update(|v| {
            v.programs = progs.clone();
            v.listing = false;
            v.listed = true;
        });
        // Store app sizes (not in the registry), measured without blocking other tasks
        let _ = std::thread::Builder::new().name("kinora-uninstall-sizes".into()).spawn(move || {
            let _bg = proc::Background::enter();
            let mut sizes: HashMap<String, u64> = HashMap::new();
            for p in progs.iter().filter(|p| p.kind == Kind::Store && !p.location.is_empty()) {
                sizes.insert(p.id.clone(), fsutil::tree_size(std::path::Path::new(&p.location), None).0);
            }
            update(|v| {
                for p in v.programs.iter_mut() {
                    if let Some(s) = sizes.get(&p.id) {
                        p.size = *s;
                    }
                }
            });
        });
    });
    if !started {
        update(|v| v.listing = false);
    }
}

/// The real state after an uninstaller ran (decided from the program's entry, not from the
/// launcher's exit: NSIS / Inno / Squirrel launchers exit with 0 while a copy keeps working).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The uninstall entry (or Store package) is gone. `restart`: the uninstaller asked for one.
    Removed {
        /// Windows needs a restart to finish.
        restart: bool,
    },
    /// Cancelled in the uninstaller (MSI 1602, `ERROR_CANCELLED`).
    Cancelled,
    /// The uninstaller reported an error; the program is still installed.
    Failed(u32),
    /// Still listed; the uninstaller asked for a restart to finish (3010 / 1641).
    RestartNeeded,
    /// Windows Installer says the product is not installed, but its entry is still there (1605).
    StaleEntry,
    /// Another installation was in progress (MSI 1618).
    Busy,
    /// The user stopped waiting while an uninstaller process was still running.
    StillRunning,
    /// Still installed, no error reported (cancelled in a launcher that hides it, handed over to
    /// another program, or it needs a restart).
    StillInstalled,
}

/// Decide the [`Verdict`] from how the run ended and whether the entry is still there. Pure.
pub fn verdict(msi: bool, outcome: &RunOutcome, entry_present: bool) -> Verdict {
    let exit = match outcome {
        RunOutcome::Finished { exit } => *exit,
        _ => None,
    };
    let restart = matches!(exit, Some(3010) | Some(1641));
    if !entry_present {
        return Verdict::Removed { restart };
    }
    if matches!(outcome, RunOutcome::Stopped { running: true }) {
        return Verdict::StillRunning;
    }
    match exit {
        None | Some(0) => Verdict::StillInstalled,
        Some(3010) | Some(1641) => Verdict::RestartNeeded,
        Some(1602) | Some(1223) => Verdict::Cancelled,
        Some(1605) if msi => Verdict::StaleEntry,
        Some(1618) => Verdict::Busy,
        Some(c) => Verdict::Failed(c),
    }
}

/// Status line for a verdict where the program is still installed.
fn still_message(v: &Verdict, name: &str, store: bool) -> String {
    match v {
        Verdict::Cancelled => trf!("The uninstaller was cancelled. %ls is still installed.", name),
        Verdict::Failed(c) => trf!("The uninstaller failed (exit code %d). %ls is still installed.", c, name),
        Verdict::RestartNeeded => trf!("%ls is still installed: Windows needs a restart to finish removing it.", name),
        Verdict::StaleEntry => trf!("Windows Installer says %ls is not installed, but its entry is still in the list.", name),
        Verdict::Busy => tr("Another installation is in progress. Wait until it finishes, then try again."),
        Verdict::StillRunning => trf!("The uninstaller of %ls is still running. Finish it, then press Check again.", name),
        _ if store => trf!("Windows still lists %ls as installed for your account.", name),
        _ => trf!("%ls is still installed. The uninstaller may have been cancelled, may still be working, or may need a restart.", name),
    }
}

/// The entry is still there right now (registry key / Store package of the current user).
fn entry_present(p: &Program) -> bool {
    match p.kind {
        Kind::Desktop => p.still_installed(),
        Kind::Store if !p.family.is_empty() => match runner::store_packages(&p.family) {
            Ok(v) => !v.is_empty(),
            Err(e) => {
                util::log(format!("uninstall: package query failed ({e})"));
                p.still_installed()
            }
        },
        Kind::Store => p.still_installed(),
    }
}

/// Wait up to `max` for the entry to disappear (Windows Installer and some uninstallers remove it
/// a moment after their window closed). Returns whether it is still there.
fn settle(p: &Program, max: Duration) -> bool {
    let until = Instant::now() + max;
    loop {
        if !entry_present(p) {
            return false;
        }
        if Instant::now() >= until {
            return true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Desktop programs read now, plus the Store apps of the last list.
fn fresh_all(cached: &[Program]) -> Vec<Program> {
    let mut v = programs::list_desktop();
    v.extend(cached.iter().filter(|p| p.kind == Kind::Store).cloned());
    v
}

fn back_to_list(msg: String) {
    update(|v| {
        v.phase = Phase::List;
        v.current = None;
        v.status = msg;
    });
}

/// Run the official uninstaller of program `id` (`quiet` = its silent command, only when the
/// user explicitly picked it), wait for it and every copy it started, check that the program is
/// really gone, then scan for leftovers. Called after a confirmed click.
pub fn uninstall(id: &str, quiet: bool) {
    let Some(p) = with(|i| i.view.programs.iter().find(|p| p.id == id).cloned()) else { return };
    let stop = Arc::new(AtomicBool::new(false));
    let cached = with(|i| {
        i.stop = stop.clone();
        i.view.programs.clone()
    });
    let started = worker("kinora-uninstall", move || {
        update(|v| {
            v.phase = Phase::Running;
            v.current = Some(p.clone());
            v.leftovers.clear();
            v.still_installed = false;
            v.status = trf!("Waiting for the uninstaller of %ls…", p.name);
        });
        // The list may be hours old: read the entry again (an update can change the key or the
        // package full name; the program may be gone already).
        let all = fresh_all(&cached);
        let p2 = match p.kind {
            Kind::Desktop => match programs::locate(&p, &all) {
                programs::Located::Found(x) => x,
                programs::Located::Ambiguous => {
                    util::log(format!("uninstall: {} ({}) has several entries now", p.name, p.id));
                    back_to_list(trf!("%ls has several entries now. The list was refreshed: pick the one to remove.", p.name));
                    relist_after();
                    return;
                }
                programs::Located::Gone => {
                    util::log(format!("uninstall: {} ({}) is not installed any more", p.name, p.id));
                    back_to_list(trf!("%ls is no longer installed (the list was out of date).", p.name));
                    relist_after();
                    return;
                }
            },
            Kind::Store if !p.family.is_empty() => match runner::store_packages(&p.family) {
                Ok(v) if v.is_empty() => {
                    back_to_list(trf!("%ls is no longer installed (the list was out of date).", p.name));
                    relist_after();
                    return;
                }
                Ok(v) if !v.contains(&p.full_name) => Program { full_name: v[0].clone(), ..p.clone() },
                _ => p.clone(),
            },
            Kind::Store => p.clone(),
        };
        with(|i| i.before = all.clone());
        update(|v| v.current = Some(p2.clone()));
        util::log(format!("uninstall: {} ({}) quiet={quiet}", p2.name, p2.id));
        let outcome = match p2.kind {
            Kind::Store => match runner::remove_store(&p2.full_name) {
                Ok(()) => RunOutcome::Finished { exit: Some(0) },
                Err(e) => RunOutcome::Failed(e),
            },
            Kind::Desktop => match runner::uninstall_command(&p2, quiet) {
                Some((exe, args)) => runner::run_and_wait(&exe, &args, &stop),
                None => RunOutcome::Failed(tr("No uninstall command")),
            },
        };
        util::log(format!("uninstall: {} → {outcome:?}", p2.name));
        match outcome {
            RunOutcome::Declined => back_to_list(trf!("Administrator rights were declined. %ls was not changed.", p2.name)),
            RunOutcome::Failed(e) => back_to_list(trf!("Could not run the uninstaller: %ls", e)),
            RunOutcome::Finished { .. } | RunOutcome::Stopped { .. } => {
                update(|v| v.status = trf!("Checking whether %ls was removed…", p2.name));
                // A launcher that reported success (or nothing) may leave the key to a process
                // that finishes a moment later; errors and "still running" are not waited for.
                let grace = match &outcome {
                    RunOutcome::Finished { exit: None | Some(0) | Some(3010) | Some(1641) } => 10,
                    RunOutcome::Stopped { running: false } => 3,
                    _ => 0,
                };
                let present = settle(&p2, Duration::from_secs(grace));
                let v = verdict(p2.msi, &outcome, present);
                util::log(format!("uninstall: {} verdict {v:?}", p2.name));
                conclude(&p2, v, &stop);
            }
        }
    });
    if !started {
        update(|v| v.status = tr("Another task is running"));
    }
}

/// Re-read the list once the current worker has finished (it holds the one worker slot).
fn relist_after() {
    let _ = std::thread::Builder::new().name("kinora-uninstall-relist".into()).spawn(|| {
        for _ in 0..50 {
            if !with(|i| i.busy) {
                list();
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

/// Show the verdict: the leftover scan only when the program is really gone.
fn conclude(p: &Program, v: Verdict, stop: &AtomicBool) {
    match v {
        Verdict::Removed { restart } => {
            let all = fresh_all(&with(|i| i.view.programs.clone()));
            with(|i| i.before = all.clone());
            let mut msg = trf!("%ls was removed.", p.name);
            if restart {
                msg = format!("{msg} {}", tr("Restart Windows to finish."));
            }
            let others: Vec<String> = programs::other_entries(p, &all).iter().map(|o| format!("{} {}", o.name, o.version).trim().to_string()).collect();
            if !others.is_empty() {
                msg = format!("{msg} {}", trf!("Another entry with the same name is still installed: %ls.", others.join(", ")));
            }
            if kinora_shell_core::settings::get_bool("uninstall.scanLeftovers", true) {
                scan_now(p, &all, stop, &msg, false);
            } else {
                update(|v| {
                    v.phase = Phase::List;
                    v.current = None;
                    v.status = msg;
                    v.programs.retain(|x| x.id != p.id);
                });
            }
        }
        other => {
            let msg = still_message(&other, &p.name, p.kind == Kind::Store);
            update(|v| {
                v.phase = Phase::Leftovers;
                v.leftovers.clear();
                v.still_installed = true;
                v.status = msg;
            });
        }
    }
}

/// Look for leftovers. `prefix` goes before the result in the status line; `untick` leaves every
/// item unticked and the program in the list (it is still installed).
fn scan_now(p: &Program, all: &[Program], stop: &AtomicBool, prefix: &str, untick: bool) {
    update(|v| {
        v.phase = Phase::Scanning;
        v.status = format!("{prefix} {}", tr("Looking for leftovers…")).trim().to_string();
    });
    stop.store(false, Ordering::SeqCst);
    let mut found = leftovers::scan(p, all, stop);
    if untick {
        for l in found.iter_mut() {
            l.checked = false;
        }
    }
    let n = found.len();
    let result = if n == 0 { tr("No leftovers found") } else { trf!("%d leftovers found", n) };
    let id = p.id.clone();
    update(|v| {
        v.phase = Phase::Leftovers;
        v.leftovers = found;
        v.still_installed = false;
        v.status = format!("{prefix} {result}").trim().to_string();
        if !untick {
            // the removed program leaves the list
            v.programs.retain(|x| x.id != id);
        }
    });
}

/// The user says the uninstaller has finished (stop waiting, then check whether it is gone).
pub fn finished_waiting() {
    with(|i| i.stop.store(true, Ordering::SeqCst));
}

/// Check again whether the program is gone (after finishing an uninstaller that was handed over
/// to another program such as Steam or the Riot Client, or after a restart).
pub fn recheck() {
    let Some(p) = with(|i| i.view.current.clone()) else { return };
    let stop = with(|i| i.stop.clone());
    worker("kinora-uninstall-check", move || {
        update(|v| v.status = trf!("Checking whether %ls was removed…", p.name));
        let present = entry_present(&p);
        let v = verdict(p.msi, &RunOutcome::Finished { exit: None }, present);
        util::log(format!("uninstall: recheck {} → {v:?}", p.name));
        conclude(&p, v, &stop);
    });
}

/// Scan for leftovers even though the program still appears installed (nothing is pre-ticked).
pub fn scan_anyway() {
    let Some(p) = with(|i| i.view.current.clone()) else { return };
    let all = with(|i| i.before.clone());
    let stop = with(|i| i.stop.clone());
    worker("kinora-uninstall-scan", move || scan_now(&p, &all, &stop, &trf!("%ls is still installed: nothing is ticked.", p.name), true));
}

/// Tick / untick a leftover.
pub fn toggle(i: usize) {
    update(|v| {
        if let Some(l) = v.leftovers.get_mut(i) {
            l.checked = !l.checked;
        }
    });
}

/// Leave the checklist (nothing deleted) and go back to the list.
pub fn close() {
    update(|v| {
        v.phase = Phase::List;
        v.leftovers.clear();
        v.current = None;
        v.still_installed = false;
    });
    list();
}

fn sanitize(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == ' ' { c } else { '_' }).collect();
    t.trim().chars().take(40).collect()
}

/// Delete the ticked leftovers (after the user confirmed): registry keys are backed up first,
/// files and folders go to the Recycle Bin. Machine-wide items go through one UAC prompt.
pub fn delete_selected() {
    let items: Vec<Leftover> = with(|i| i.view.leftovers.iter().filter(|l| l.checked).cloned().collect());
    let program = with(|i| i.view.current.as_ref().map(|p| p.name.clone()).unwrap_or_default());
    if items.is_empty() {
        return;
    }
    worker("kinora-uninstall-delete", move || {
        update(|v| {
            v.phase = Phase::Deleting;
            v.status = tr("Removing leftovers…");
        });
        let stamp = crate::journal::now();
        let dir = leftovers::backup_root().join(format!("{stamp}-{}", sanitize(&program)));
        let mut ready: Vec<Leftover> = Vec::new();
        let mut failed: Vec<String> = Vec::new();
        for (n, l) in items.iter().enumerate() {
            if l.kind == LKind::Key {
                let _ = std::fs::create_dir_all(&dir);
                let file = dir.join(format!("{n:02}.reg"));
                if !leftovers::export_key(l.root.as_ref().unwrap_or(&Root::Hkcu), &l.path, &file) {
                    failed.push(trf!("%ls (could not back it up, kept)", l.display()));
                    continue;
                }
            }
            ready.push(l.clone());
        }
        let (admin, user): (Vec<Leftover>, Vec<Leftover>) = ready.into_iter().partition(|l| l.admin && !proc::elevated());
        let mut removed: Vec<String> = Vec::new();
        let mut freed = 0u64;
        for l in &user {
            match leftovers::delete_one(l) {
                Ok(()) => {
                    removed.push(l.display());
                    freed += l.bytes;
                }
                Err(e) => failed.push(format!("{} ({e})", l.display())),
            }
        }
        let mut declined = false;
        if !admin.is_empty() {
            match crate::admin::run_leftovers_helper(&admin) {
                Some(results) => {
                    for (l, r) in admin.iter().zip(results) {
                        match r {
                            None => {
                                removed.push(l.display());
                                freed += l.bytes;
                            }
                            Some(e) => failed.push(format!("{} ({e})", l.display())),
                        }
                    }
                }
                None => declined = true,
            }
        }
        let machine_keys = items.iter().any(|l| l.kind == LKind::Key && l.root == Some(Root::Hklm));
        if !removed.is_empty() {
            let has_reg = dir.exists();
            let e = HistoryEntry { at: stamp, program: program.clone(), removed: removed.clone(), backup_dir: if has_reg { dir.to_string_lossy().into_owned() } else { String::new() }, machine_keys };
            let mut h = load_history();
            h.insert(0, e);
            h.truncate(50);
            save_history(&h);
        } else if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        util::log(format!("uninstall: leftovers of {program}: removed {} failed {:?} declined {declined}", removed.len(), failed));
        let mut msg = trf!("Removed %d leftovers (%ls) to the Recycle Bin", removed.len(), fmt_size(freed));
        if declined {
            msg = format!("{msg}  ·  {}", tr("Administrator items were skipped (UAC declined)"));
        }
        if !failed.is_empty() {
            msg = format!("{msg}  ·  {}", trf!("Not removed: %ls", failed.join("; ")));
        }
        update(|v| {
            v.phase = Phase::Leftovers;
            v.leftovers.retain(|l| !removed.contains(&l.display()));
            v.status = msg;
            v.history = load_history();
        });
    });
}

/// History file.
fn history_path() -> PathBuf {
    util::data_dir().join("uninstall-journal.json")
}

/// Past cleanups (newest first).
pub fn load_history() -> Vec<HistoryEntry> {
    util::read_text(&history_path()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_history(h: &[HistoryEntry]) {
    if let Ok(t) = serde_json::to_string_pretty(h) {
        let _ = util::write_atomic(&history_path(), t.as_bytes());
    }
}

/// Import the `.reg` backups of history entry `i` again (machine keys through one UAC prompt).
pub fn restore_registry(i: usize) {
    let Some(e) = load_history().get(i).cloned() else { return };
    if e.backup_dir.is_empty() {
        return;
    }
    worker("kinora-uninstall-restore", move || {
        let ok = if e.machine_keys && !proc::elevated() {
            crate::admin::run_reg_import_helper(&e.backup_dir)
        } else {
            crate::admin::import_backups(std::path::Path::new(&e.backup_dir))
        };
        update(|v| v.status = if ok { trf!("Registry keys of %ls restored", e.program) } else { tr("Could not restore the registry keys") });
    });
}

/// Open the Recycle Bin (files and folders are restored from there).
pub fn open_recycle_bin() {
    util::open("shell:RecycleBinFolder", "", false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fin(code: u32) -> RunOutcome {
        RunOutcome::Finished { exit: Some(code) }
    }

    #[test]
    fn removed_only_when_the_entry_is_gone() {
        // a launcher exiting with 0 proves nothing: the entry decides
        assert_eq!(verdict(false, &fin(0), true), Verdict::StillInstalled);
        assert_eq!(verdict(false, &RunOutcome::Finished { exit: None }, true), Verdict::StillInstalled);
        assert_eq!(verdict(false, &fin(0), false), Verdict::Removed { restart: false });
        // gone even though the launcher reported an error (some do)
        assert_eq!(verdict(false, &fin(2), false), Verdict::Removed { restart: false });
        assert_eq!(verdict(true, &fin(3010), false), Verdict::Removed { restart: true });
        assert_eq!(verdict(true, &fin(1641), false), Verdict::Removed { restart: true });
    }

    #[test]
    fn msi_codes() {
        assert_eq!(verdict(true, &fin(1602), true), Verdict::Cancelled);
        assert_eq!(verdict(true, &fin(1605), true), Verdict::StaleEntry);
        assert_eq!(verdict(true, &fin(1618), true), Verdict::Busy);
        assert_eq!(verdict(true, &fin(3010), true), Verdict::RestartNeeded);
        assert_eq!(verdict(true, &fin(1603), true), Verdict::Failed(1603));
        // 1605 from a non-MSI uninstaller is just an error code
        assert_eq!(verdict(false, &fin(1605), true), Verdict::Failed(1605));
    }

    #[test]
    fn exe_codes_and_stopping() {
        assert_eq!(verdict(false, &fin(1223), true), Verdict::Cancelled);
        assert_eq!(verdict(false, &fin(1), true), Verdict::Failed(1));
        assert_eq!(verdict(false, &RunOutcome::Stopped { running: true }, true), Verdict::StillRunning);
        assert_eq!(verdict(false, &RunOutcome::Stopped { running: false }, true), Verdict::StillInstalled);
        assert_eq!(verdict(false, &RunOutcome::Stopped { running: true }, false), Verdict::Removed { restart: false });
    }

    #[test]
    fn still_messages_name_the_program() {
        for v in [Verdict::Cancelled, Verdict::Failed(5), Verdict::RestartNeeded, Verdict::StaleEntry, Verdict::StillRunning, Verdict::StillInstalled] {
            assert!(still_message(&v, "Foo", false).contains("Foo"), "{v:?}");
        }
        assert!(still_message(&Verdict::Failed(1603), "Foo", false).contains("1603"));
        assert!(still_message(&Verdict::StillInstalled, "Foo", true).contains("your account"));
    }
}
