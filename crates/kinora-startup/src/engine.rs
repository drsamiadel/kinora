//! State of the "Startup apps" view and its jobs. The view renders [`snapshot`] and re-renders
//! when [`SIGNAL`] changes; scans and changes run on background-mode worker threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

use kinora_shell_core::{settings, tr, trf};
use parking_lot::Mutex;

use crate::admin::{self, Outcome};
use crate::boot::{self, BootInfo};
use crate::entries::{self, Entry, Source};
use crate::ops::{self, JournalEntry, Op};
use crate::signal::Signal;
use crate::util::Background;

/// Bumped whenever [`snapshot`] changes.
pub static SIGNAL: Signal = Signal::new();

/// Settings key: list Windows' own scheduled tasks too.
pub const KEY_WINDOWS_TASKS: &str = "startup.showWindowsTasks";

/// What the Startup apps view shows.
#[derive(Clone, Debug, Default)]
pub struct StartupState {
    /// Entries, enabled + highest impact first.
    pub entries: Vec<Entry>,
    /// Last boot facts.
    pub boot: BootInfo,
    /// A scan finished at least once.
    pub scanned: bool,
    /// A scan is running.
    pub scanning: bool,
    /// Id of the entry being changed.
    pub busy: Option<String>,
    /// Last status line (translated, logical order).
    pub status: String,
    /// Recorded changes, newest first.
    pub journal: Vec<JournalEntry>,
}

impl StartupState {
    /// Entry by id.
    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id() == id)
    }
    /// Is any job running?
    pub fn working(&self) -> bool {
        self.scanning || self.busy.is_some()
    }
}

static STATE: LazyLock<Mutex<StartupState>> = LazyLock::new(Default::default);
static BUSY: AtomicBool = AtomicBool::new(false);

/// Current state (cloned).
pub fn snapshot() -> StartupState {
    STATE.lock().clone()
}

fn update(f: impl FnOnce(&mut StartupState)) {
    f(&mut STATE.lock());
    SIGNAL.bump();
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if std::thread::Builder::new().name(name.into()).spawn(f).is_err() {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// (Re)scan every startup source.
pub fn scan() {
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    update(|s| {
        s.scanning = true;
        s.status = tr("Looking for startup apps…");
    });
    spawn("kinora-startup-scan", || {
        let (entries, boot) = {
            let _bg = Background::enter();
            let boot = boot::read();
            (entries::collect(settings::get_bool(KEY_WINDOWS_TASKS, false), &boot), boot)
        };
        let journal = ops::journal();
        update(|s| {
            s.entries = entries;
            s.boot = boot;
            s.journal = journal;
            s.scanned = true;
            s.scanning = false;
            if s.status == tr("Looking for startup apps…") {
                s.status.clear();
            }
        });
        BUSY.store(false, Ordering::SeqCst);
    });
}

fn run(id: &str, op: Op, action: &'static str, after: impl FnOnce(&mut StartupState, &str) + Send + 'static) {
    let Some(e) = snapshot().entry(id).cloned() else { return };
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let id = id.to_string();
    update(|s| {
        s.busy = Some(id.clone());
        s.status = tr("Working…");
    });
    spawn("kinora-startup-op", move || {
        let out = {
            let _bg = Background::enter();
            admin::run_op(&op)
        };
        let status = match &out {
            Outcome::Done(undo) => {
                ops::record(action, &e.name, &e.source.location(), undo.clone());
                trf!("%ls: %ls", tr(action), e.name)
            }
            Outcome::Declined => tr("Cancelled"),
            Outcome::Failed(err) => trf!("Could not change %ls: %ls", e.name, tr(err)),
        };
        let journal = ops::journal();
        update(|s| {
            if matches!(out, Outcome::Done(_)) {
                after(s, &id);
                let boot = s.boot.clone();
                entries::rate(&mut s.entries, &boot);
            }
            s.journal = journal;
            s.busy = None;
            s.status = status;
        });
        BUSY.store(false, Ordering::SeqCst);
    });
}

/// Enable / disable an entry (Task Manager compatible for Run keys and Startup folders).
pub fn set_enabled(id: &str, enabled: bool) {
    let Some(e) = snapshot().entry(id).cloned() else { return };
    if !e.can_toggle {
        return;
    }
    run(id, Op::SetEnabled { source: e.source, enabled }, if enabled { "Enabled" } else { "Disabled" }, move |s, id| {
        if let Some(x) = s.entries.iter_mut().find(|x| x.id() == id) {
            x.enabled = enabled;
        }
    });
}

/// Delete an entry (registry value, Startup-folder file, scheduled task). The view confirms first.
pub fn delete(id: &str) {
    let Some(e) = snapshot().entry(id).cloned() else { return };
    if !e.can_delete {
        return;
    }
    run(id, Op::Delete { source: e.source }, "Deleted", |s, id| s.entries.retain(|x| x.id() != id));
}

/// Set an automatic service to Manual (elevated).
pub fn service_manual(id: &str) {
    let Some(e) = snapshot().entry(id).cloned() else { return };
    let Source::Service { name } = &e.source else { return };
    run(id, Op::ServiceStart { name: name.clone(), auto: false, delayed: false }, "Set to Manual", |s, id| s.entries.retain(|x| x.id() != id));
}

/// Undo a recorded change, then rescan.
pub fn undo(journal_id: u64) {
    let Some(j) = snapshot().journal.into_iter().find(|j| j.id == journal_id && !j.undone) else { return };
    if BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    update(|s| s.status = tr("Undoing…"));
    spawn("kinora-startup-undo", move || {
        let out = {
            let _bg = Background::enter();
            admin::run_op(&Op::Undo { steps: j.undo.clone() })
        };
        let status = match &out {
            Outcome::Done(_) => {
                ops::mark_undone(j.id);
                trf!("Undone: %ls", j.name)
            }
            Outcome::Declined => tr("Cancelled"),
            Outcome::Failed(err) => trf!("Could not undo: %ls", tr(err)),
        };
        BUSY.store(false, Ordering::SeqCst);
        scan();
        update(|s| s.status = status);
    });
}
