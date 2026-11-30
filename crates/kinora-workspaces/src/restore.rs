//! Restoring a workspace (worker thread, one at a time):
//!
//! 1. map the saved monitors onto today's ([`crate::monitors::remap`]) and work out every item's
//!    target rectangle;
//! 2. windows already open are matched ([`crate::matching::assign`]) and placed right away
//!    ("already running → just place it");
//! 3. the rest are launched in list order, each after its own delay;
//! 4. new windows are matched as they appear (until the timeout), given a moment to settle (apps
//!    restore their own last position first) and placed; placed windows are checked once more;
//! 5. the chosen main window is focused, a notch toast tells the result, and — only when the
//!    user turned "close other apps" on — the ticked apps are offered for closing, which needs a
//!    confirmation click in the Workspaces view.
//!
//! Windows of elevated / protected apps are never touched (reported instead).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kinora_shell_core::{services, settings, shell, tr, trf, util};
use parking_lot::Mutex;

use crate::cmdline::quote_arg;
use crate::geom;
use crate::matching::{self, Cand};
use crate::model::{IRect, Item, Kind, MonitorSig, Workspace};
use crate::sys::{self, ComGuard, DpiGuard, PlaceError};
use crate::{monitors, store};

/// Settings key: notch toast when a workspace is ready (default true).
pub const KEY_TOAST: &str = "workspaces.toast";
/// Settings key: seconds to wait for launched apps' windows (default 25).
pub const KEY_TIMEOUT: &str = "workspaces.timeout";
/// Segoe Fluent "Task View" glyph used for toasts and the settings page.
pub const GLYPH: &str = "\u{E7C4}";

const POLL: Duration = Duration::from_millis(300);
const SETTLE: Duration = Duration::from_millis(700);
const RECHECK: Duration = Duration::from_millis(1500);

/// Who asked for the restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The Workspaces view.
    View,
    /// A workspace shortcut.
    Hotkey,
    /// The tray menu.
    Tray,
    /// Automatic restore when Kinora starts with Windows.
    Startup,
}

/// Why an item did not end up in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    /// Runs as administrator: Windows does not let Kinora move it.
    Elevated,
    /// Launched, but no matching window appeared in time.
    Timeout,
    /// The app / file / website could not be opened.
    LaunchFailed,
    /// The window is not responding.
    Hung,
    /// Not running and "open when missing" is off.
    NotRunning,
    /// Windows refused to move it.
    Failed,
}

impl ProblemKind {
    /// English explanation.
    pub fn label(self) -> &'static str {
        match self {
            ProblemKind::Elevated => "Runs as administrator, so Windows does not let Kinora move it",
            ProblemKind::Timeout => "Opened, but its window did not appear in time",
            ProblemKind::LaunchFailed => "Could not be opened",
            ProblemKind::Hung => "Not responding",
            ProblemKind::NotRunning => "Not running (opening it is off)",
            ProblemKind::Failed => "Windows did not let Kinora move it",
        }
    }
}

/// One problem of a restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// Item name.
    pub name: String,
    /// What happened.
    pub kind: ProblemKind,
}

/// Live state of the current / last restore.
#[derive(Clone, Debug, Default)]
pub struct Progress {
    /// A restore is running.
    pub running: bool,
    /// Workspace id.
    pub ws_id: u64,
    /// Workspace name.
    pub name: String,
    /// Enabled items.
    pub total: usize,
    /// Items placed or opened.
    pub ready: usize,
    /// Names still being waited for.
    pub waiting: Vec<String>,
    /// Problems so far.
    pub problems: Vec<Problem>,
    /// The monitors differ from when it was saved (positions were remapped).
    pub remapped: bool,
    /// Finished (`util::now()` seconds), 0 while running / never.
    pub finished_at: f64,
}

/// An app offered for closing after a restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloseApp {
    /// Friendly name.
    pub name: String,
    /// Its windows.
    pub hwnds: Vec<isize>,
    /// Runs as administrator (left alone).
    pub elevated: bool,
}

/// "Close these apps?" waiting for the user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingClose {
    /// Workspace id.
    pub ws_id: u64,
    /// Workspace name.
    pub name: String,
    /// Apps to close.
    pub apps: Vec<CloseApp>,
}

static PROGRESS: Mutex<Option<Progress>> = Mutex::new(None);
static PENDING: Mutex<Option<PendingClose>> = Mutex::new(None);
static VERSION: AtomicU64 = AtomicU64::new(1);
static RUNNING: AtomicBool = AtomicBool::new(false);
static CANCEL: AtomicBool = AtomicBool::new(false);

fn bump() {
    VERSION.fetch_add(1, Ordering::SeqCst);
}

/// Changes whenever [`progress`] or [`pending_close`] changes.
pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

/// Current / last restore.
pub fn progress() -> Option<Progress> {
    PROGRESS.lock().clone()
}

/// Is a restore running?
pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Stop waiting for windows (what is placed stays placed).
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

/// Forget the last result (the view's "dismiss").
pub fn clear_progress() {
    if !is_running() {
        *PROGRESS.lock() = None;
        bump();
    }
}

/// Apps waiting for the close confirmation.
pub fn pending_close() -> Option<PendingClose> {
    PENDING.lock().clone()
}

/// Answer the close confirmation: `true` sends `WM_CLOSE` to every listed (non-elevated) window.
pub fn confirm_close(yes: bool) {
    let p = PENDING.lock().take();
    bump();
    if let (true, Some(p)) = (yes, p) {
        for a in p.apps.iter().filter(|a| !a.elevated) {
            for &h in &a.hwnds {
                if sys::alive(h) {
                    sys::close(h);
                }
            }
        }
    }
}

fn set(f: impl FnOnce(&mut Progress)) {
    let mut g = PROGRESS.lock();
    if let Some(p) = g.as_mut() {
        f(p);
    }
    drop(g);
    bump();
}

/// Restore workspace `id` in the background. False when another restore is running or the
/// workspace does not exist.
pub fn restore(id: u64, source: Source) -> bool {
    let Some(ws) = store::get(id) else { return false };
    if RUNNING.swap(true, Ordering::SeqCst) {
        return false;
    }
    CANCEL.store(false, Ordering::SeqCst);
    *PROGRESS.lock() = Some(Progress { running: true, ws_id: ws.id, name: ws.name.clone(), total: ws.enabled().count(), ..Progress::default() });
    bump();
    let spawned = std::thread::Builder::new().name("kinora-workspace-restore".into()).spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&ws, source)));
        if r.is_err() {
            util::log("workspaces: restore panicked");
        }
        set(|p| {
            p.running = false;
            p.waiting.clear();
            p.finished_at = util::now();
        });
        RUNNING.store(false, Ordering::SeqCst);
        bump();
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
        *PROGRESS.lock() = None;
        return false;
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum St {
    Pending,
    Launched(Instant),
    Placed(isize, Instant, bool),
    Opened,
    Failed,
}

fn is_packaged(exe: &str) -> bool {
    exe.to_lowercase().contains("\\windowsapps\\")
}

/// The exe to start for an item ("" = launch by app id).
fn exe_for(it: &Item) -> String {
    if it.exe.is_empty() || is_packaged(&it.exe) {
        return String::new();
    }
    if std::path::Path::new(&it.exe).exists() {
        return it.exe.clone();
    }
    sys::relocate_exe(&it.exe).unwrap_or_default()
}

/// Open an item (never elevated).
pub fn launch(it: &Item) -> bool {
    let exe = exe_for(it);
    let join = |a: &str, b: &str| if a.trim().is_empty() { b.to_owned() } else { format!("{} {}", a.trim(), b) };
    match it.kind {
        Kind::Url => {
            if it.target.trim().is_empty() {
                return if exe.is_empty() { shell::launch(&it.app_id, &it.args, false) } else { util::open(&exe, &it.args, false) };
            }
            if !exe.is_empty() {
                util::open(&exe, &join(&it.args, &quote_arg(it.target.trim())), false)
            } else {
                util::open(it.target.trim(), "", false)
            }
        }
        Kind::Folder => util::open(it.target.trim(), "", false),
        Kind::Project => {
            let a = format!("{} {}", quote_arg(it.target.trim()), it.args.trim()).trim().to_owned();
            if !exe.is_empty() {
                util::open(&exe, &a, false)
            } else {
                shell::launch(&it.app_id, &a, false)
            }
        }
        Kind::App => {
            if !exe.is_empty() {
                util::open(&exe, it.args.trim(), false)
            } else {
                shell::launch(&it.app_id, it.args.trim(), false)
            }
        }
    }
}

struct Run<'a> {
    items: Vec<&'a Item>,
    targets: Vec<IRect>,
    st: Vec<St>,
    taken: HashSet<isize>,
    first_seen: HashMap<isize, Instant>,
    existing: HashSet<isize>,
    problems: Vec<Problem>,
    cache: HashMap<isize, sys::WinInfo>,
}

impl Run<'_> {
    fn problem(&mut self, i: usize, kind: ProblemKind) {
        let name = self.items[i].name.clone();
        if !self.problems.iter().any(|p| p.name == name && p.kind == kind) {
            self.problems.push(Problem { name, kind });
        }
    }

    fn publish(&self) {
        let ready = self.st.iter().filter(|s| matches!(s, St::Placed(..) | St::Opened)).count();
        let waiting: Vec<String> =
            self.st.iter().enumerate().filter(|(_, s)| matches!(s, St::Pending | St::Launched(_))).map(|(i, _)| self.items[i].name.clone()).collect();
        let problems = self.problems.clone();
        set(move |p| {
            p.ready = ready;
            p.waiting = waiting;
            p.problems = problems;
        });
    }

    fn place(&mut self, i: usize, w: &sys::WinInfo) {
        self.taken.insert(w.hwnd);
        let it = self.items[i];
        match sys::place(w.hwnd, &self.targets[i], it.state, w.elevated) {
            Ok(()) => self.st[i] = St::Placed(w.hwnd, Instant::now(), false),
            Err(e) => {
                self.st[i] = St::Failed;
                self.problem(
                    i,
                    match e {
                        PlaceError::Elevated => ProblemKind::Elevated,
                        PlaceError::Hung => ProblemKind::Hung,
                        PlaceError::Gone | PlaceError::Failed => ProblemKind::Failed,
                    },
                );
            }
        }
    }

    /// Match open windows to the items still looking for one; place those that settled.
    fn poll(&mut self, settle: bool) {
        let wins = sys::app_windows_cached(&mut self.cache);
        let now = Instant::now();
        for w in &wins {
            self.first_seen.entry(w.hwnd).or_insert(now);
        }
        let cands: Vec<Cand> = wins.iter().map(|w| Cand { hwnd: w.hwnd, app_id: w.app_id.clone(), exe: w.exe.clone(), title: w.title.clone() }).collect();
        let taken: Vec<bool> = wins.iter().map(|w| self.taken.contains(&w.hwnd)).collect();
        let want: Vec<usize> = (0..self.items.len())
            .filter(|&i| {
                let it = self.items[i];
                matches!(self.st[i], St::Pending | St::Launched(_)) && (!it.app_id.is_empty() || !it.exe.is_empty())
            })
            .collect();
        let refs: Vec<&Item> = want.iter().map(|&i| self.items[i]).collect();
        let got = matching::assign(&refs, &cands, &taken);
        for (k, g) in got.into_iter().enumerate() {
            let Some(ci) = g else { continue };
            let i = want[k];
            let w = &wins[ci];
            let fresh = !self.existing.contains(&w.hwnd);
            if settle && fresh && now.duration_since(self.first_seen[&w.hwnd]) < SETTLE {
                continue; // let the app finish showing itself first
            }
            if !self.items[i].place {
                self.taken.insert(w.hwnd);
                self.st[i] = St::Opened;
                continue;
            }
            self.place(i, w);
        }
        // Windows placed right after they appeared: put them back once if the app moved them.
        for i in 0..self.items.len() {
            if let St::Placed(h, at, false) = self.st[i] {
                if !self.existing.contains(&h) && now.duration_since(at) >= RECHECK {
                    if sys::alive(h) && !sys::is_placed(h, &self.targets[i], self.items[i].state, 12) {
                        let _ = sys::place(h, &self.targets[i], self.items[i].state, false);
                    }
                    self.st[i] = St::Placed(h, at, true);
                }
            }
        }
        self.publish();
    }

    fn rechecks_due(&self) -> bool {
        self.st.iter().any(|s| matches!(s, St::Placed(h, _, false) if !self.existing.contains(h)))
    }

    fn waiting(&self) -> bool {
        self.st.iter().enumerate().any(|(i, s)| matches!(s, St::Launched(_)) && self.items[i].placeable())
    }
}

fn sleep_polling(run: &mut Run, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end && !CANCEL.load(Ordering::SeqCst) {
        std::thread::sleep(POLL.min(end.saturating_duration_since(Instant::now())));
        run.poll(true);
    }
}

fn run(ws: &Workspace, source: Source) {
    let _com = ComGuard::new();
    let _dpi = DpiGuard::new();
    let mons = sys::monitors();
    let current: Vec<MonitorSig> = mons.iter().map(|(_, s)| s.clone()).collect();
    let map = monitors::remap(&ws.monitors, &current);
    let remapped = !ws.monitors.is_empty() && !monitors::same_layout(&ws.monitors, &current);
    set(|p| p.remapped = remapped);
    let items: Vec<&Item> = ws.enabled().collect();
    let targets: Vec<IRect> = items
        .iter()
        .map(|it| {
            let ci = map.get(it.monitor).copied().unwrap_or(0);
            let work = current.get(ci).or(current.first()).map(|m| m.work).unwrap_or_default();
            geom::place(&it.rect, &work)
        })
        .collect();
    let wins = sys::app_windows();
    let mut run = Run {
        st: vec![St::Pending; items.len()],
        items,
        targets,
        taken: HashSet::new(),
        first_seen: HashMap::new(),
        existing: wins.iter().map(|w| w.hwnd).collect(),
        problems: Vec::new(),
        cache: HashMap::new(),
    };
    // Already running → just place it.
    run.poll(false);

    // Launch what is missing, in order, with each item's delay.
    let timeout = Duration::from_secs_f64(settings::get_num(KEY_TIMEOUT, 25.0).clamp(5.0, 120.0));
    let mut last_launch = None;
    for i in 0..run.items.len() {
        if CANCEL.load(Ordering::SeqCst) {
            break;
        }
        let it = run.items[i];
        if run.st[i] != St::Pending {
            // A website still opens its page in the browser window that was just placed.
            if it.kind == Kind::Url && !it.target.trim().is_empty() && matches!(run.st[i], St::Placed(..)) && !launch(it) {
                run.problem(i, ProblemKind::LaunchFailed);
            }
            continue;
        }
        if it.delay_ms > 0 {
            sleep_polling(&mut run, Duration::from_millis(it.delay_ms.min(120_000) as u64));
            if run.st[i] != St::Pending {
                continue; // its window turned up meanwhile
            }
        }
        if !it.launch {
            run.st[i] = St::Failed;
            run.problem(i, ProblemKind::NotRunning);
            continue;
        }
        if launch(it) {
            run.st[i] = if it.placeable() { St::Launched(Instant::now()) } else { St::Opened };
            last_launch = Some(Instant::now());
        } else {
            run.st[i] = St::Failed;
            run.problem(i, ProblemKind::LaunchFailed);
        }
        run.poll(true);
    }

    // Wait for the launched apps' windows.
    let start = last_launch.unwrap_or_else(Instant::now);
    while (run.waiting() || run.rechecks_due()) && !CANCEL.load(Ordering::SeqCst) {
        if start.elapsed() > timeout + RECHECK {
            break;
        }
        std::thread::sleep(POLL);
        run.poll(true);
    }
    for i in 0..run.items.len() {
        if matches!(run.st[i], St::Launched(_)) {
            if run.items[i].kind == Kind::Url {
                // The page opened as a tab in a browser window that was already placed.
                run.st[i] = St::Opened;
            } else {
                run.st[i] = St::Failed;
                run.problem(i, ProblemKind::Timeout);
            }
        }
    }
    run.publish();

    // Focus the main window.
    if let Some(fid) = ws.focus {
        if let Some(i) = run.items.iter().position(|it| it.id == fid) {
            if let St::Placed(h, ..) = run.st[i] {
                if sys::alive(h) && run.items[i].state != crate::model::WinState::Minimized {
                    sys::focus(h);
                }
            }
        }
    }

    let ready = run.st.iter().filter(|s| matches!(s, St::Placed(..) | St::Opened)).count();
    if settings::get_bool(KEY_TOAST, true) {
        let mut text = if ready == 1 { tr("1 app") } else { trf!("%d apps", ready) };
        let admin = run.problems.iter().filter(|p| p.kind == ProblemKind::Elevated).count();
        let other = run.problems.len() - admin;
        if admin > 0 {
            text = format!("{text} · {}", trf!("%d need administrator", admin));
        }
        if other > 0 {
            text = format!("{text} · {}", trf!("%d not ready", other));
        }
        services::notch_toast(GLYPH, &trf!("%ls ready", ws.name), &text, 4000);
    }

    // Close other apps (only ticked ones, only after a confirmation click).
    if ws.close_others && !ws.close_apps.is_empty() && source != Source::Startup {
        let keep: HashSet<isize> = run.st.iter().filter_map(|s| if let St::Placed(h, ..) = s { Some(*h) } else { None }).collect();
        let apps = close_candidates(ws, &keep);
        if !apps.is_empty() {
            *PENDING.lock() = Some(PendingClose { ws_id: ws.id, name: ws.name.clone(), apps });
            bump();
            if source != Source::View {
                services::open_tool("workspaces");
            }
        }
    }
}

/// Windows of the ticked apps that are not part of the workspace, grouped by app.
pub fn close_candidates(ws: &Workspace, keep: &HashSet<isize>) -> Vec<CloseApp> {
    let mut out: Vec<(String, CloseApp)> = Vec::new();
    for w in sys::app_windows() {
        if keep.contains(&w.hwnd) {
            continue;
        }
        let c = Cand { hwnd: w.hwnd, app_id: w.app_id.clone(), exe: w.exe.clone(), title: w.title.clone() };
        let ticked = ws.close_apps.iter().any(|a| {
            a.eq_ignore_ascii_case(&w.app_id) || (!a.contains('\\') && a.to_lowercase().ends_with(".exe") && matching::file_name(&w.exe) == a.to_lowercase())
        });
        if !ticked || ws.items.iter().any(|it| it.enabled && matching::same_app(it, &c)) {
            continue;
        }
        match out.iter_mut().find(|(id, _)| id.eq_ignore_ascii_case(&w.app_id)) {
            Some((_, a)) => {
                a.hwnds.push(w.hwnd);
                a.elevated |= w.elevated;
            }
            None => out.push((w.app_id.clone(), CloseApp { name: shell::display_name_for(&w.app_id), hwnds: vec![w.hwnd], elevated: w.elevated })),
        }
    }
    out.into_iter().map(|(_, a)| a).collect()
}
