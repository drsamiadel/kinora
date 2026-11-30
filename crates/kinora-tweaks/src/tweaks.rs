//! Tweak engine: state detection, plans (exact registry writes), batches with the journal, the
//! elevated helper for administrator values, and the state the Tweaks view renders.
//!
//! A batch: (1) capture every previous value and save the journal, (2) one elevated helper call
//! for the administrator values (+ optional restore point first), (3) user values in-process,
//! (4) drop journal entries of tweaks whose writes all failed. Declining UAC cancels the whole
//! batch before anything changes.

use std::collections::{BTreeMap, HashMap, HashSet};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use kinora_clean::proc;
use kinora_clean::signal::Signal;
use kinora_shell_core::{tr, trf};

use crate::catalog::{tweak, Effect, Hive, Op, Tweak, TWEAKS};
use crate::journal::{self, Entry, Journal, Prev};
use crate::reg::{Raw, Root, Store, WinReg};
use crate::sys::{self, RestorePoint};

/// Bumped whenever [`snapshot`] changes.
pub static SIGNAL: Signal = Signal::new();

/// Apply or undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    /// Write the tweak values.
    Apply,
    /// Restore the previous values.
    Revert,
}

impl Action {
    /// Helper argument.
    pub fn arg(self) -> &'static str {
        match self {
            Action::Apply => "apply",
            Action::Revert => "revert",
        }
    }
}

/// Current state of a tweak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TState {
    /// Every value is in effect.
    Applied,
    /// None of the values is in effect (Windows default or the user's own choice).
    Off,
    /// Some values are in effect.
    Partial,
    /// Information entry: `Some(on)` / `None` unknown.
    Info(Option<bool>),
}

/// One exact registry write.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Write {
    /// Tweak id.
    pub tweak: String,
    /// Root (`HKU\<sid>` inside the elevated helper).
    pub root: Root,
    /// Key path.
    pub path: String,
    /// Value name.
    pub name: String,
    /// New value, `None` = delete the value.
    pub value: Option<Raw>,
    /// Keys to remove afterwards when empty (deepest first; undo of keys Kinora created).
    #[serde(default)]
    pub cleanup: Vec<String>,
    /// Needs administrator rights.
    pub admin: bool,
}

/// Root of an op from the user's point of view.
pub fn op_root(op: &Op) -> Root {
    if op.hive == Hive::Lm {
        Root::Hklm
    } else {
        Root::Hkcu
    }
}

fn is_admin_path(root: &Root, path: &str) -> bool {
    *root == Root::Hklm || path.to_ascii_lowercase().starts_with("software\\policies\\")
}

/// State of a tweak in `store`.
pub fn tweak_state(store: &dyn Store, t: &Tweak) -> TState {
    if t.info_only {
        return TState::Info(if t.id == "gaming.gpu-scheduling" { sys::gpu_scheduling() } else { None });
    }
    let on = t.ops.iter().filter(|o| o.is_on(store.get(&op_root(o), o.path, o.name).as_ref())).count();
    match on {
        0 => TState::Off,
        n if n == t.ops.len() => TState::Applied,
        _ => TState::Partial,
    }
}

/// Keys along `path` that do not exist yet (deepest first; never shallower than
/// `Software\<x>\<y>`).
fn missing_keys(store: &dyn Store, root: &Root, path: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut p = path.to_string();
    while p.split('\\').count() >= 3 && !store.key_exists(root, &p) {
        out.push(p.clone());
        match p.rfind('\\') {
            Some(i) if i > 0 => p.truncate(i),
            _ => break,
        }
    }
    out
}

/// Writes that apply `t`, and the journal entry with the values they replace. When the tweak
/// already has an entry (applied before), its original previous values are kept.
pub fn plan_apply(store: &dyn Store, t: &Tweak, existing: Option<&Entry>) -> (Vec<Write>, Entry) {
    let mut writes = Vec::new();
    let mut values = Vec::new();
    for o in t.ops {
        let root = op_root(o);
        let old = existing.and_then(|e| e.values.iter().find(|p| p.root == root && p.path.eq_ignore_ascii_case(o.path) && p.name.eq_ignore_ascii_case(o.name)));
        let prev = match old {
            Some(p) => p.clone(),
            None => Prev {
                root: root.clone(),
                path: o.path.into(),
                name: o.name.into(),
                prev: store.get(&root, o.path, o.name),
                created: if o.on.raw().is_some() { missing_keys(store, &root, o.path) } else { Vec::new() },
            },
        };
        values.push(prev);
        writes.push(Write { tweak: t.id.into(), root, path: o.path.into(), name: o.name.into(), value: o.on.raw(), cleanup: Vec::new(), admin: o.admin() });
    }
    (writes, Entry { at: existing.map(|e| e.at).unwrap_or_else(journal::now), values })
}

/// Writes that undo `t`: the journal's previous values, or the Windows defaults without one.
pub fn plan_revert(t: &Tweak, entry: Option<&Entry>) -> Vec<Write> {
    match entry {
        Some(e) => e
            .values
            .iter()
            .map(|p| Write {
                tweak: t.id.into(),
                root: p.root.clone(),
                path: p.path.clone(),
                name: p.name.clone(),
                value: p.prev.clone(),
                cleanup: p.created.clone(),
                admin: is_admin_path(&p.root, &p.path),
            })
            .collect(),
        None => t
            .ops
            .iter()
            .map(|o| Write { tweak: t.id.into(), root: op_root(o), path: o.path.into(), name: o.name.into(), value: o.off.raw(), cleanup: Vec::new(), admin: o.admin() })
            .collect(),
    }
}

/// Perform one write.
pub fn execute(store: &mut dyn Store, w: &Write) -> Result<(), String> {
    match &w.value {
        Some(v) => store.set(&w.root, &w.path, &w.name, v)?,
        None => store.delete_value(&w.root, &w.path, &w.name)?,
    }
    for k in &w.cleanup {
        if !store.delete_key_if_empty(&w.root, k) {
            break;
        }
    }
    Ok(())
}

/// Check a plan received by the elevated helper: only administrator values of the catalogue
/// for the listed tweaks; applying writes exactly the catalogue value; cleanup only removes the
/// value's own key or its parents below `Software\<x>\<y>`.
pub fn validate(action: Action, ids: &[String], writes: &[Write]) -> Result<(), String> {
    for w in writes {
        if !ids.contains(&w.tweak) {
            return Err(format!("{} not requested", w.tweak));
        }
        let t = tweak(&w.tweak).ok_or_else(|| format!("unknown tweak {}", w.tweak))?;
        let root_ok = |o: &Op| match (&w.root, o.hive) {
            (Root::Hklm, Hive::Lm) => true,
            (Root::Hku(sid), Hive::Cu) => crate::reg::valid_sid(sid),
            (Root::Hkcu, Hive::Cu) => true,
            _ => false,
        };
        let op = t
            .ops
            .iter()
            .find(|o| o.admin() && root_ok(o) && o.path.eq_ignore_ascii_case(&w.path) && o.name.eq_ignore_ascii_case(&w.name))
            .ok_or_else(|| format!("{}: value not in the catalogue", w.tweak))?;
        match action {
            Action::Apply => {
                let ok = match (&w.value, op.on.raw()) {
                    (None, None) => true,
                    (Some(a), Some(b)) => a == &b,
                    _ => false,
                };
                if !ok || !w.cleanup.is_empty() {
                    return Err(format!("{}: value differs from the catalogue", w.tweak));
                }
            }
            Action::Revert => {
                if w.value.as_ref().is_some_and(|v| !v.writable()) {
                    return Err("bad value".into());
                }
                for c in &w.cleanup {
                    let lc = c.to_ascii_lowercase();
                    let lp = op.path.to_ascii_lowercase();
                    let ancestor = lp == lc || lp.starts_with(&format!("{lc}\\"));
                    if !ancestor || c.split('\\').count() < 3 {
                        return Err(format!("{}: refusing to remove {c}", w.tweak));
                    }
                }
            }
        }
    }
    Ok(())
}

/// What the elevated part of a batch did.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AdminOutcome {
    /// One result per administrator write (`None` = ok, `Some(error)`).
    pub results: Vec<Option<String>>,
    /// UAC was declined: nothing ran.
    #[serde(default)]
    pub declined: bool,
    /// Restore point: 0 created, 1 skipped by Windows, 2 failed; `None` not requested.
    #[serde(default)]
    pub restore: Option<u8>,
}

/// Performs the administrator writes of a batch (+ restore point): one result per write.
pub type AdminRunner = dyn FnMut(&mut dyn Store, &[Write], bool) -> AdminOutcome;

/// Result of a batch.
#[derive(Clone, Debug, Default)]
pub struct BatchResult {
    /// Tweaks changed.
    pub done: Vec<&'static str>,
    /// Tweaks with at least one failed write.
    pub failed: Vec<(&'static str, String)>,
    /// UAC declined (nothing changed).
    pub declined: bool,
    /// Restore point outcome.
    pub restore: Option<RestorePoint>,
}

/// Run a batch against `store` (the real registry, or a test store). `admin` performs the
/// administrator writes (and the restore point) and returns one result per write.
pub fn run_batch(
    store: &mut dyn Store,
    jr: &mut Journal,
    action: Action,
    ids: &[&'static str],
    restore_point: bool,
    admin: &mut AdminRunner,
    save: &mut dyn FnMut(&Journal),
) -> BatchResult {
    let mut res = BatchResult::default();
    let mut writes: Vec<Write> = Vec::new();
    let mut old_entries: BTreeMap<&'static str, Option<Entry>> = BTreeMap::new();
    let mut touched: Vec<&'static Tweak> = Vec::new();
    for id in ids {
        let Some(t) = tweak(id) else { continue };
        if t.info_only || touched.iter().any(|x| x.id == t.id) {
            continue;
        }
        let entry = jr.tweaks.get(t.id).cloned();
        match action {
            Action::Apply => {
                if entry.is_none() && tweak_state(store, t) == TState::Applied {
                    continue; // already in effect, nothing to own
                }
                let (w, e) = plan_apply(store, t, entry.as_ref());
                old_entries.insert(t.id, entry);
                jr.tweaks.insert(t.id.to_string(), e);
                writes.extend(w);
            }
            Action::Revert => writes.extend(plan_revert(t, entry.as_ref())),
        }
        touched.push(t);
    }
    if touched.is_empty() {
        return res;
    }
    if action == Action::Apply {
        save(jr); // previous values are on disk before anything changes
    }
    let restore_back = |jr: &mut Journal, id: &'static str, old: &BTreeMap<&'static str, Option<Entry>>| match old.get(id).cloned().flatten() {
        Some(e) => {
            jr.tweaks.insert(id.to_string(), e);
        }
        None => {
            jr.tweaks.remove(id);
        }
    };

    let admin_idx: Vec<usize> = (0..writes.len()).filter(|&i| writes[i].admin).collect();
    let mut results: Vec<Option<String>> = vec![None; writes.len()];
    if !admin_idx.is_empty() || (restore_point && action == Action::Apply) {
        let aw: Vec<Write> = admin_idx.iter().map(|&i| writes[i].clone()).collect();
        let out = admin(store, &aw, restore_point && action == Action::Apply);
        if out.declined {
            if action == Action::Apply {
                for t in &touched {
                    restore_back(jr, t.id, &old_entries);
                }
                save(jr);
            }
            res.declined = true;
            return res;
        }
        res.restore = out.restore.map(|c| match c {
            0 => RestorePoint::Created,
            1 => RestorePoint::Skipped,
            _ => RestorePoint::Failed,
        });
        for (k, &i) in admin_idx.iter().enumerate() {
            results[i] = out.results.get(k).cloned().unwrap_or_else(|| Some("no result".into()));
        }
    }
    for (i, w) in writes.iter().enumerate() {
        if !w.admin {
            results[i] = execute(store, w).err();
        }
    }
    for t in &touched {
        let mine: Vec<&Option<String>> = writes.iter().zip(&results).filter(|(w, _)| w.tweak == t.id).map(|(_, r)| r).collect();
        let errors: Vec<&String> = mine.iter().filter_map(|r| r.as_ref()).collect();
        if errors.is_empty() {
            res.done.push(t.id);
            if action == Action::Revert {
                jr.tweaks.remove(t.id);
            }
        } else {
            res.failed.push((t.id, errors[0].clone()));
            if action == Action::Apply && errors.len() == mine.len() {
                restore_back(jr, t.id, &old_entries); // nothing changed
            }
        }
    }
    save(jr);
    res
}

// ---- the real thing ----------------------------------------------------------------------------------

/// Administrator writes for real: in-process when Kinora is elevated, otherwise one
/// `kinora.exe --tweaks-admin …` UAC prompt.
type AdminFn = Box<AdminRunner>;

fn real_admin(action: Action, ids: Vec<&'static str>) -> AdminFn {
    Box::new(move |store: &mut dyn Store, writes: &[Write], restore: bool| {
        if proc::elevated() {
            let restore = restore.then(|| restore_code(sys::create_restore_point()));
            let results = writes.iter().map(|w| execute(store, w).err()).collect();
            return AdminOutcome { results, declined: false, restore };
        }
        crate::admin::run_helper(action, &ids, writes, restore)
    })
}

/// Restore point outcome as the helper's code.
pub fn restore_code(r: RestorePoint) -> u8 {
    match r {
        RestorePoint::Created => 0,
        RestorePoint::Skipped => 1,
        RestorePoint::Failed => 2,
    }
}

/// What the Tweaks view shows.
#[derive(Clone, Debug, Default)]
pub struct View {
    /// State per tweak id.
    pub states: HashMap<&'static str, TState>,
    /// Tweaks applied by Kinora (have a journal entry).
    pub journaled: HashSet<String>,
    /// A batch is running.
    pub busy: bool,
    /// Last message (translated).
    pub status: String,
    /// File Explorer should restart to show a change.
    pub explorer_restart: bool,
}

static VIEW: Mutex<Option<View>> = Mutex::new(None);

/// Current view state (detects states on first use).
pub fn snapshot() -> View {
    if VIEW.lock().is_none() {
        refresh_now();
    }
    VIEW.lock().clone().unwrap_or_default()
}

fn update(f: impl FnOnce(&mut View)) {
    {
        let mut g = VIEW.lock();
        f(g.get_or_insert_with(View::default));
    }
    SIGNAL.bump();
}

fn refresh_now() {
    let store = WinReg;
    let states: HashMap<&'static str, TState> = TWEAKS.iter().map(|t| (t.id, tweak_state(&store, t))).collect();
    let journaled = journal::load().tweaks.into_keys().collect();
    update(|v| {
        v.states = states;
        v.journaled = journaled;
    });
}

/// Re-read every tweak's state (cheap: a few dozen registry reads).
pub fn refresh() {
    refresh_now();
}

/// Preview line: where, current value, value after the change.
#[derive(Clone, Debug)]
pub struct PreviewLine {
    /// `HKCU\…\Name`.
    pub location: String,
    /// Current value text (`(not set)` when missing).
    pub current: String,
    /// Value after the change.
    pub new: String,
}

/// The exact changes applying (or undoing) `t` would make right now.
pub fn preview(t: &Tweak, action: Action) -> Vec<PreviewLine> {
    let store = WinReg;
    let cur = |root: &Root, path: &str, name: &str| store.get(root, path, name).map(|r| r.display()).unwrap_or_else(|| tr("(not set)"));
    let show = |v: &Option<Raw>| v.as_ref().map(|r| r.display()).unwrap_or_else(|| tr("(deleted)"));
    let writes = match action {
        Action::Apply => plan_apply(&store, t, None).0,
        Action::Revert => plan_revert(t, journal::load().tweaks.get(t.id)),
    };
    writes
        .iter()
        .map(|w| {
            let n = if w.name.is_empty() { "(Default)" } else { &w.name };
            PreviewLine { location: format!("{}\\{}\\{n}", w.root.name(), w.path), current: cur(&w.root, &w.path, &w.name), new: show(&w.value) }
        })
        .collect()
}

fn start(action: Action, ids: Vec<&'static str>, restore_point: bool) {
    {
        let mut g = VIEW.lock();
        let v = g.get_or_insert_with(View::default);
        if v.busy || ids.is_empty() {
            return;
        }
        v.busy = true;
        v.status = if restore_point { tr("Creating a restore point…") } else { tr("Working…") };
    }
    SIGNAL.bump();
    let spawned = std::thread::Builder::new().name("kinora-tweaks".into()).spawn(move || {
        let _bg = proc::Background::enter();
        let mut store = WinReg;
        let mut jr = journal::load();
        let mut admin = real_admin(action, ids.clone());
        let r = run_batch(&mut store, &mut jr, action, &ids, restore_point, &mut *admin, &mut |j| {
            journal::save(j);
        });
        let changed: Vec<&Tweak> = r.done.iter().chain(r.failed.iter().map(|(id, _)| id)).filter_map(|id| tweak(id)).collect();
        if changed.iter().any(|t| t.effect == Effect::Mouse) {
            sys::apply_mouse_from_registry();
        }
        if !changed.is_empty() {
            sys::broadcast_settings();
        }
        let explorer = r.done.iter().filter_map(|id| tweak(id)).any(|t| t.restart_explorer);
        let mut msg = if r.declined {
            tr("Cancelled: nothing was changed")
        } else if !r.failed.is_empty() {
            let (id, e) = &r.failed[0];
            trf!("%d of %d changed; %ls failed (%ls)", r.done.len(), r.done.len() + r.failed.len(), tweak(id).map(|t| tr(t.title)).unwrap_or_default(), e)
        } else if action == Action::Apply {
            trf!("Applied %d tweaks", r.done.len())
        } else {
            trf!("Undid %d tweaks", r.done.len())
        };
        match r.restore {
            Some(RestorePoint::Created) => msg = format!("{}  ·  {msg}", tr("Restore point created")),
            Some(RestorePoint::Skipped) => msg = format!("{}  ·  {msg}", tr("No new restore point (Windows allows one a day, or System Protection is off)")),
            Some(RestorePoint::Failed) => msg = format!("{}  ·  {msg}", tr("Restore point failed")),
            None => {}
        }
        kinora_shell_core::util::log(format!("tweaks: {} {:?} done {:?} failed {:?} declined {}", action.arg(), ids, r.done, r.failed, r.declined));
        update(|v| {
            v.busy = false;
            v.status = msg;
            if explorer {
                v.explorer_restart = true;
            }
        });
        refresh_now();
    });
    if spawned.is_err() {
        update(|v| v.busy = false);
    }
}

/// Apply tweaks (one UAC prompt when any needs administrator rights or a restore point is
/// requested). Any thread.
pub fn apply(ids: Vec<&'static str>, restore_point: bool) {
    start(Action::Apply, ids, restore_point);
}

/// Undo tweaks (exact previous values from the journal; Windows defaults without one).
pub fn revert(ids: Vec<&'static str>) {
    start(Action::Revert, ids, false);
}

/// Undo every tweak Kinora applied.
pub fn undo_all() {
    let ids: Vec<&'static str> = journal::load().tweaks.keys().filter_map(|k| tweak(k).map(|t| t.id)).collect();
    revert(ids);
}

/// Restart File Explorer (after a confirmed click) in the background.
pub fn restart_explorer() {
    update(|v| v.status = tr("Restarting File Explorer…"));
    std::thread::spawn(|| {
        let ok = sys::restart_explorer();
        update(|v| {
            v.status = if ok {
                v.explorer_restart = false;
                tr("File Explorer restarted")
            } else {
                tr("Could not restart File Explorer; sign out and back in to finish")
            };
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::MemReg;

    fn ok_admin() -> impl FnMut(&mut dyn Store, &[Write], bool) -> AdminOutcome {
        |s: &mut dyn Store, w: &[Write], restore: bool| AdminOutcome {
            results: w.iter().map(|w| execute(s, w).err()).collect(),
            declined: false,
            restore: restore.then_some(0),
        }
    }

    #[test]
    fn apply_then_undo_restores_exact_values() {
        let mut m = MemReg::default();
        // the user had their own value: advertising id on, extensions hidden
        m.set(&Root::Hkcu, "Software\\Microsoft\\Windows\\CurrentVersion\\AdvertisingInfo", "Enabled", &Raw::dword(1)).unwrap();
        m.set(&Root::Hkcu, "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced", "HideFileExt", &Raw::dword(1)).unwrap();
        // a QWORD that "Feedback: Never" deletes
        let q = Raw { ty: crate::reg::QWORD, data: 864000000000u64.to_le_bytes().to_vec() };
        m.set(&Root::Hkcu, "Software\\Microsoft\\Siuf\\Rules", "PeriodInNanoSeconds", &q).unwrap();
        m.set(&Root::Hklm, "SOFTWARE\\Policies\\Microsoft\\Windows", "x", &Raw::dword(1)).unwrap();
        let before = format!("{:?}", m.keys);

        let mut jr = Journal::default();
        let ids = ["privacy.advertising-id", "explorer.extensions", "privacy.feedback", "ai.recall"];
        let mut saves = 0;
        let r = run_batch(&mut m, &mut jr, Action::Apply, &ids, false, &mut ok_admin(), &mut |_| saves += 1);
        assert_eq!(r.done.len(), 4, "{r:?}");
        assert!(saves >= 2);
        for id in ids {
            assert_eq!(tweak_state(&m, tweak(id).unwrap()), TState::Applied, "{id}");
        }
        assert!(m.get(&Root::Hkcu, "Software\\Microsoft\\Siuf\\Rules", "PeriodInNanoSeconds").is_none());
        // applying again keeps the original previous values
        let first = jr.clone();
        run_batch(&mut m, &mut jr, Action::Apply, &ids, false, &mut ok_admin(), &mut |_| {});
        assert_eq!(first.tweaks["privacy.feedback"].values, jr.tweaks["privacy.feedback"].values);

        let r = run_batch(&mut m, &mut jr, Action::Revert, &ids, false, &mut ok_admin(), &mut |_| {});
        assert_eq!(r.done.len(), 4);
        assert!(jr.tweaks.is_empty());
        // byte for byte, and the policy keys Kinora created are gone again
        assert_eq!(format!("{:?}", m.keys), before);
    }

    #[test]
    fn declined_uac_changes_nothing() {
        let mut m = MemReg::default();
        let mut jr = Journal::default();
        let before = format!("{:?}", m.keys);
        let mut decline = |_: &mut dyn Store, _: &[Write], _: bool| AdminOutcome { declined: true, ..Default::default() };
        let r = run_batch(&mut m, &mut jr, Action::Apply, &["ai.web-search", "explorer.extensions"], true, &mut decline, &mut |_| {});
        assert!(r.declined && r.done.is_empty());
        assert!(jr.tweaks.is_empty());
        assert_eq!(format!("{:?}", m.keys), before);
    }

    #[test]
    fn failed_writes_keep_nothing_in_journal() {
        let mut m = MemReg { deny: vec!["software\\microsoft\\windows\\currentversion\\explorer\\advanced".into()], ..Default::default() };
        let mut jr = Journal::default();
        let r = run_batch(&mut m, &mut jr, Action::Apply, &["explorer.hidden-files"], false, &mut ok_admin(), &mut |_| {});
        assert_eq!(r.failed.len(), 1);
        assert!(jr.tweaks.is_empty());
    }

    #[test]
    fn undo_without_journal_uses_windows_defaults() {
        let mut m = MemReg::default();
        m.set(&Root::Hkcu, "Control Panel\\Mouse", "MouseSpeed", &Raw::sz("0")).unwrap();
        m.set(&Root::Hkcu, "Control Panel\\Mouse", "MouseThreshold1", &Raw::sz("0")).unwrap();
        m.set(&Root::Hkcu, "Control Panel\\Mouse", "MouseThreshold2", &Raw::sz("0")).unwrap();
        let t = tweak("gaming.mouse-acceleration").unwrap();
        assert_eq!(tweak_state(&m, t), TState::Applied);
        let mut jr = Journal::default();
        run_batch(&mut m, &mut jr, Action::Revert, &[t.id], false, &mut ok_admin(), &mut |_| {});
        assert_eq!(m.get(&Root::Hkcu, "Control Panel\\Mouse", "MouseThreshold2"), Some(Raw::sz("10")));
        assert_eq!(tweak_state(&m, t), TState::Off);
    }

    #[test]
    fn game_mode_missing_counts_as_on() {
        let m = MemReg::default();
        assert_eq!(tweak_state(&m, tweak("gaming.game-mode").unwrap()), TState::Applied);
    }

    #[test]
    fn classic_menu_creates_and_removes_keys() {
        let mut m = MemReg::default();
        m.set(&Root::Hkcu, "Software\\Classes\\CLSID", "x", &Raw::dword(1)).unwrap();
        let mut jr = Journal::default();
        run_batch(&mut m, &mut jr, Action::Apply, &["explorer.classic-menu"], false, &mut ok_admin(), &mut |_| {});
        let p = "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32";
        assert_eq!(m.get(&Root::Hkcu, p, ""), Some(Raw::sz("")));
        assert_eq!(jr.tweaks["explorer.classic-menu"].values[0].created.len(), 2);
        run_batch(&mut m, &mut jr, Action::Revert, &["explorer.classic-menu"], false, &mut ok_admin(), &mut |_| {});
        assert!(!m.key_exists(&Root::Hkcu, "Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}"));
        assert!(m.key_exists(&Root::Hkcu, "Software\\Classes\\CLSID"));
    }

    #[test]
    fn helper_validation() {
        let t = tweak("ai.recall").unwrap();
        let (w, _) = plan_apply(&MemReg::default(), t, None);
        let ids = vec!["ai.recall".to_string()];
        assert!(validate(Action::Apply, &ids, &w).is_ok());
        // a value that is not the catalogue's
        let mut bad = w.clone();
        bad[0].value = Some(Raw::dword(0));
        assert!(validate(Action::Apply, &ids, &bad).is_err());
        // another key entirely
        let mut bad = w.clone();
        bad[0].path = "SYSTEM\\CurrentControlSet\\Services\\x".into();
        assert!(validate(Action::Revert, &ids, &bad).is_err());
        // a tweak that was not requested
        assert!(validate(Action::Apply, &["ai.copilot".to_string()], &w).is_err());
        // user values never go through the helper
        let (w2, _) = plan_apply(&MemReg::default(), tweak("explorer.extensions").unwrap(), None);
        assert!(validate(Action::Apply, &["explorer.extensions".to_string()], &w2).is_err());
        // HKCU policy value through HKU\<sid>
        let (mut w3, _) = plan_apply(&MemReg::default(), tweak("ai.web-search").unwrap(), None);
        w3.retain(|w| w.admin);
        w3[0].root = Root::Hku("S-1-5-21-1-2-3-1001".into());
        assert!(validate(Action::Apply, &["ai.web-search".to_string()], &w3).is_ok());
        // cleanup above the key is refused
        let mut w4 = plan_revert(t, None);
        w4[0].cleanup = vec!["SOFTWARE\\Policies".into()];
        assert!(validate(Action::Revert, &ids, &w4).is_err());
    }
}
