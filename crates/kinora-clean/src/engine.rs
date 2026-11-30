//! Shared state of the Cleaner window and its jobs (thread-safe; the GPUI view renders a
//! [`snapshot`] and calls the command functions). Jobs run on one background-mode worker at a
//! time; results stream into the state and every change bumps [`SIGNAL`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

use crate::bigitems::{self, BigItem, DupGroup};
use crate::categories::{self, categories};
use crate::devscan::{self, DevCallbacks, DevItem, Worktree};
use crate::fsutil::{self, fmt_size, log_flush, log_line, Cancel, Stats};
use crate::proc;
use crate::signal::Signal;
use kinora_shell_core::{runtime, services, settings, tr, trf};

/// Bumped on every state change.
pub static SIGNAL: Signal = Signal::new();

/// Kind of the running job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    /// Measuring categories.
    Scan,
    /// Cleaning categories.
    Clean,
    /// Looking for big items.
    Big,
    /// A big-item action.
    BigAction,
    /// Duplicate finder.
    Dups,
    /// Developer folder scan.
    DevScan,
    /// Deleting developer folders.
    DevDelete,
    /// Removing a worktree.
    Worktree,
}

/// Everything the Cleaner window shows.
#[derive(Clone, Debug, Default)]
pub struct CleanState {
    /// Running job.
    pub job: Option<Job>,
    /// 0..1, or negative when indeterminate.
    pub progress: f32,
    /// Status line (translated).
    pub status: String,
    /// Category sizes from the last scan / clean.
    pub stats: BTreeMap<String, Stats>,
    /// Categories cleaned in the last run.
    pub cleaned: BTreeSet<String>,
    /// A category scan finished.
    pub scanned: bool,
    /// Big items.
    pub big: Vec<BigItem>,
    /// Big-item scan finished.
    pub big_scanned: bool,
    /// Duplicate groups.
    pub dups: Vec<DupGroup>,
    /// Duplicate scan finished.
    pub dup_scanned: bool,
    /// Developer build folders, in scan order (grouped by project).
    pub dev: Vec<DevItem>,
    /// Linked git worktrees.
    pub worktrees: Vec<Worktree>,
    /// A developer scan ran.
    pub dev_scanned: bool,
    /// It finished (not cancelled).
    pub dev_complete: bool,
}

impl CleanState {
    /// Is a job running?
    pub fn working(&self) -> bool {
        self.job.is_some()
    }
    /// Bytes of the switched-on categories not cleaned yet.
    pub fn selected_bytes(&self) -> u64 {
        categories().iter().filter(|c| c.enabled() && !self.cleaned.contains(c.id)).filter_map(|c| self.stats.get(c.id)).map(|s| s.bytes).sum()
    }
    /// (count, bytes) of ticked developer folders.
    pub fn dev_selected(&self) -> (usize, u64) {
        self.dev.iter().filter(|d| d.checked && !d.done).fold((0, 0), |(n, b), d| (n + 1, b + d.bytes))
    }
}

static STATE: LazyLock<Mutex<CleanState>> = LazyLock::new(|| Mutex::new(CleanState::default()));
static CANCEL: LazyLock<Arc<Cancel>> = LazyLock::new(|| Arc::new(Cancel::new(false)));

/// Copy of the current state.
pub fn snapshot() -> CleanState {
    STATE.lock().clone()
}

fn update(f: impl FnOnce(&mut CleanState)) {
    f(&mut STATE.lock());
    SIGNAL.bump();
}

/// Cancel the running job.
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
    update(|s| {
        if s.job.is_some() {
            s.status = tr("Cancelling…");
        }
    });
}

/// Stop: cancel any job and stop waiting for elevated helpers (app quitting).
pub fn shutdown() {
    CANCEL.store(true, Ordering::SeqCst);
    proc::abort_waits();
}

/// Start a job on a background-mode worker. False when another cleanup is running.
fn start(job: Job, what: &str, f: impl FnOnce(&Cancel) + Send + 'static) -> bool {
    if STATE.lock().job.is_some() {
        return false;
    }
    if !categories::try_busy() {
        update(|s| s.status = tr("Another cleanup is running"));
        return false;
    }
    CANCEL.store(false, Ordering::SeqCst);
    let what = what.to_string();
    update(|s| {
        s.job = Some(job);
        s.progress = -1.0;
        s.status = what;
    });
    let cancel = CANCEL.clone();
    let spawned = std::thread::Builder::new().name("kinora-cleaner".into()).spawn(move || {
        let _bg = proc::Background::enter();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&cancel)));
        if r.is_err() {
            log_line("cleaner job panicked");
        }
        log_flush();
        categories::end_busy();
        update(|s| {
            s.job = None;
            s.progress = -1.0;
        });
    });
    if spawned.is_err() {
        categories::end_busy();
        update(|s| s.job = None);
        return false;
    }
    true
}

/// Notch toast + `"cleaner.done"` event for a finished run.
pub fn announce(freed: u64, admin_skipped: bool) {
    let mut text = trf!("Freed %ls", fmt_size(freed));
    if admin_skipped {
        text.push_str(" · ");
        text.push_str(&tr("administrator items skipped"));
    }
    services::notch_toast("\u{E74D}", &tr("Cleaner"), &text, 4000);
    runtime::emit("cleaner.done", &text);
}

/// Days of "Old downloads".
pub fn download_days() -> u32 {
    settings::get_int("cleaner.downloadsDays", 60).clamp(1, 3650) as u32
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Remember the time of the last cleanup (`cleaner.lastRun`, unix seconds).
pub fn mark_run() {
    settings::set_str("cleaner.lastRun", &now_secs().to_string());
}

// ---- Cleanup tab ---------------------------------------------------------------------------------

/// Measure every category.
pub fn scan_categories() -> bool {
    update(|s| {
        if s.job.is_none() {
            s.stats.clear();
            s.cleaned.clear();
            s.scanned = false;
        }
    });
    let days = download_days();
    start(Job::Scan, &tr("Scanning…"), move |c| {
        let ids: Vec<&str> = categories().iter().map(|c| c.id).collect();
        let total = ids.len() as f32;
        let mut done = 0;
        categories::run_categories(&ids, true, false, days, Some(c), |id, st| {
            done += 1;
            let (id, st) = (id.to_string(), *st);
            update(|s| {
                s.stats.insert(id, st);
                s.progress = done as f32 / total;
            });
        });
        update(|s| {
            s.scanned = true;
            s.status.clear();
        });
    })
}

/// Clean the switched-on categories (admin ones through one UAC prompt).
pub fn clean_now() -> bool {
    let ids: Vec<&'static str> = categories().iter().filter(|c| c.enabled()).map(|c| c.id).collect();
    if ids.is_empty() {
        update(|s| s.status = tr("Nothing selected"));
        return false;
    }
    let days = download_days();
    update(|s| {
        if s.job.is_none() {
            s.cleaned.clear();
        }
    });
    start(Job::Clean, &tr("Cleaning…"), move |c| {
        log_line("manual cleanup");
        let total = ids.len() as f32;
        let mut done = 0;
        let r = categories::run_categories(&ids, false, true, days, Some(c), |id, st| {
            done += 1;
            let (id, st) = (id.to_string(), *st);
            update(|s| {
                s.stats.insert(id.clone(), st);
                s.cleaned.insert(id);
                s.progress = done as f32 / total;
            });
        });
        log_line(format!("manual cleanup freed {}", fmt_size(r.total)));
        let mut status = if r.cancelled { tr("Cancelled") } else { trf!("Freed %ls", fmt_size(r.total)) };
        if r.admin_declined {
            status.push_str("  ·  ");
            status.push_str(&tr("Administrator items skipped"));
        }
        update(|s| s.status = status);
        mark_run();
        announce(r.total, r.admin_declined || r.admin_skipped);
    })
}

// ---- Big items tab -------------------------------------------------------------------------------

/// Look for big items.
pub fn scan_big() -> bool {
    update(|s| {
        if s.job.is_none() {
            s.big.clear();
            s.big_scanned = false;
        }
    });
    start(Job::Big, &tr("Looking for big items…"), |c| {
        bigitems::scan_big_items(Some(c), &mut |it| update(|s| s.big.push(it)));
        update(|s| {
            s.big_scanned = true;
            s.status = if s.big.is_empty() { tr("Nothing big found") } else { String::new() };
        });
    })
}

/// Run big item `idx`'s action (the view confirms first).
pub fn act_big(idx: usize) -> bool {
    let Some(item) = STATE.lock().big.get(idx).cloned() else { return false };
    if item.done {
        return false;
    }
    start(Job::BigAction, &tr("Working…"), move |c| {
        let mut it = item;
        bigitems::act_big_item(&mut it, Some(c));
        let freed_now = matches!(it.kind, bigitems::BigKind::Ai) && it.done;
        let status = it.status.clone();
        let path = it.path.clone();
        let bytes = it.bytes;
        update(|s| {
            if let Some(slot) = s.big.iter_mut().find(|b| b.path == path && b.kind == it.kind) {
                *slot = it;
            }
            s.status = status;
        });
        if freed_now {
            announce(bytes, false);
        }
    })
}

/// Duplicate roots: the developer roots, or the user folder.
pub fn dup_roots() -> Vec<PathBuf> {
    let r = dev_roots();
    if r.is_empty() {
        vec![fsutil::user_profile()]
    } else {
        r
    }
}

/// Find duplicate files ≥ 50 MB (report only).
pub fn scan_dups() -> bool {
    update(|s| {
        if s.job.is_none() {
            s.dups.clear();
            s.dup_scanned = false;
        }
    });
    let roots = dup_roots();
    start(Job::Dups, &tr("Finding duplicates…"), move |c| {
        bigitems::find_duplicates(
            &roots,
            Some(c),
            &mut |g| update(|s| s.dups.push(g)),
            &mut |p: &Path| {
                let p = p.display().to_string();
                update(|s| s.status = p)
            },
        );
        update(|s| {
            s.dup_scanned = true;
            s.status = if s.dups.is_empty() { tr("No duplicates found") } else { String::new() };
        });
    })
}

// ---- Developer tab -------------------------------------------------------------------------------

/// Developer roots from `cleaner.devRoots` (`|`-separated).
pub fn dev_roots() -> Vec<PathBuf> {
    settings::get_list("cleaner.devRoots").into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).map(PathBuf::from).collect()
}

/// Save developer roots.
pub fn set_dev_roots(roots: &[PathBuf]) {
    let s: Vec<String> = roots.iter().map(|p| p.display().to_string()).collect();
    settings::set_str("cleaner.devRoots", &s.join("|"));
}

/// Scan the developer roots for build folders and worktrees.
pub fn scan_dev() -> bool {
    let roots = dev_roots();
    if roots.is_empty() {
        update(|s| s.status = tr("Add folders to scan in Settings → Cleaner"));
        return false;
    }
    update(|s| {
        if s.job.is_none() {
            s.dev.clear();
            s.worktrees.clear();
            s.dev_scanned = true;
            s.dev_complete = false;
        }
    });
    start(Job::DevScan, &tr("Scanning folders…"), move |c| {
        let mut cb = DevCallbacks {
            item: &mut |it| update(|s| s.dev.push(it)),
            tracked: &mut |p: &Path| {
                let p = p.to_path_buf();
                update(|s| s.dev.retain(|d| d.path != p))
            },
            worktree: &mut |w| update(|s| s.worktrees.push(w)),
            progress: &mut |p: &Path| {
                let p = p.display().to_string();
                update(|s| s.status = p)
            },
        };
        devscan::dev_scan(&roots, Some(c), &mut cb);
        let was_cancelled = c.load(Ordering::SeqCst);
        update(|s| {
            s.dev_complete = !was_cancelled;
            let (_, sel) = s.dev_selected();
            s.status = if was_cancelled { tr("Cancelled") } else { trf!("Found %d folders, %ls", s.dev.len(), fmt_size(sel)) };
        });
    })
}

/// Tick / untick a developer folder.
pub fn set_dev_checked(idx: usize, on: bool) {
    update(|s| {
        if s.job.is_none() {
            if let Some(d) = s.dev.get_mut(idx) {
                if !d.done {
                    d.checked = on;
                }
            }
        }
    });
}

/// Tick / untick every developer folder of a project.
pub fn set_project_checked(project: &Path, on: bool) {
    update(|s| {
        if s.job.is_none() {
            for d in s.dev.iter_mut().filter(|d| d.project == project && !d.done) {
                d.checked = on;
            }
        }
    });
}

/// Delete the ticked developer folders (the view confirms first).
pub fn delete_dev_selected() -> bool {
    let todo: Vec<DevItem> = STATE.lock().dev.iter().filter(|d| d.checked && !d.done).cloned().collect();
    if todo.is_empty() {
        return false;
    }
    let recycle_small = settings::get_bool("cleaner.devRecycle", true);
    start(Job::DevDelete, &tr("Deleting…"), move |c| {
        let mut freed = 0u64;
        let n = todo.len() as f32;
        for (k, mut it) in todo.into_iter().enumerate() {
            if c.load(Ordering::SeqCst) {
                break;
            }
            let p = it.path.display().to_string();
            update(|s| {
                s.status = p;
                s.progress = k as f32 / n;
            });
            devscan::delete_dev_item(&mut it, recycle_small, Some(c));
            if it.done {
                freed += it.bytes;
            }
            update(|s| {
                if let Some(d) = s.dev.iter_mut().find(|d| d.path == it.path) {
                    d.done = it.done;
                    d.status = it.status.clone();
                    d.checked = false;
                }
            });
        }
        update(|s| s.status = trf!("Freed %ls", fmt_size(freed)));
        announce(freed, false);
    })
}

/// Remove / prune worktree `idx` (the view confirms first).
pub fn remove_worktree(idx: usize) -> bool {
    let Some(w) = STATE.lock().worktrees.get(idx).cloned() else { return false };
    if w.done || w.locked {
        return false;
    }
    start(Job::Worktree, &tr("Removing worktree…"), move |c| {
        let mut x = w;
        devscan::remove_worktree(&mut x, Some(c));
        let status = x.status.clone();
        update(|s| {
            if let Some(slot) = s.worktrees.iter_mut().find(|t| t.path == x.path) {
                *slot = x;
            }
            s.status = status;
        });
    })
}
