//! The shell thread on macOS (and other non-Windows targets): the same API as the Win32
//! runtime, driven by a channel and a timer queue instead of a hidden window.
//!
//! ```text
//!  any thread ──post(FnOnce+Send)──┐        ┌── after/every/cancel (timer queue)
//!  any thread ──emit(name, payload)┤ shell  ├── animate(FnMut(dt)->bool)   (~60 Hz while busy)
//!  any thread ──quit()─────────────┤ thread └── defer(FnOnce)
//!  settings::set_* ──on_setting────┘
//! ```
//!
//! Rules are the same as on Windows: closures given to [`after`], [`every`], [`animate`],
//! [`defer`] and [`on`] run on the shell thread and may be `!Send`, so those functions must be
//! called on the shell thread; [`post`] gets there from anywhere. A panicking module is caught,
//! every module is stopped once, and the shell thread ends ([`ShellHandle::crashed`]).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::thread::{JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender};
use parking_lot::Mutex;

use crate::{i18n, settings, util};

// ---- public types ---------------------------------------------------------------------------

/// A feature that lives on the shell thread (see the Windows runtime for the contract).
pub trait Module {
    /// Stable id, also the settings key prefix.
    fn id(&self) -> &'static str;
    /// Start order, lower first. Stopped in reverse.
    fn order(&self) -> i32 {
        100
    }
    /// Create windows, register settings pages…
    fn start(&mut self);
    /// Undo every change made to the system. Called exactly once.
    fn stop(&mut self);
    /// A setting changed (`key`, or [`settings::ALL`] after a reload).
    fn on_setting(&mut self, _key: &str) {}
}

/// Identifies a timer from [`after`] / [`every`]; `TimerId::default()` is "no timer".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TimerId(pub usize);

/// Identifies an event listener from [`on`]; pass to [`off`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ListenerId(pub u64);

/// Owner of the running shell thread. Dropping it stops the shell.
pub struct ShellHandle {
    join: Option<JoinHandle<()>>,
}

impl ShellHandle {
    /// Ask the shell to quit, stop modules (reverse order) and wait for the thread to end.
    pub fn stop(mut self) {
        self.stop_inner();
    }
    /// Wait until the shell thread ends by itself.
    pub fn wait(mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
    /// Has the shell thread ended?
    pub fn is_finished(&self) -> bool {
        self.join.as_ref().map(|j| j.is_finished()).unwrap_or(true)
    }
    /// Did a module panic (modules were emergency-stopped)?
    pub fn crashed(&self) -> bool {
        CRASHED.load(Ordering::SeqCst)
    }
    fn stop_inner(&mut self) {
        if let Some(j) = self.join.take() {
            quit();
            if !is_shell_thread() {
                let _ = j.join();
            }
        }
    }
}

impl Drop for ShellHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Env var: comma-separated module ids to start (others are skipped), for development.
pub const ONLY_ENV: &str = "KINORA_ONLY";

// ---- process-wide state ---------------------------------------------------------------------

enum Msg {
    Run(Box<dyn FnOnce() + Send>),
    Quit,
}

static TX: OnceLock<Sender<Msg>> = OnceLock::new();
static RX: OnceLock<Receiver<Msg>> = OnceLock::new();
static SHELL_TID: OnceLock<ThreadId> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static QUIT_EARLY: AtomicBool = AtomicBool::new(false);
static CRASHED: AtomicBool = AtomicBool::new(false);
static PENDING_KEYS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Work posted before the shell thread exists (delivered once it starts).
static EARLY: Mutex<Vec<Box<dyn FnOnce() + Send>>> = Mutex::new(Vec::new());

/// Frame interval while something animates.
const FRAME: Duration = Duration::from_millis(16);

enum Timer {
    Once(Box<dyn FnOnce()>),
    Every(Rc<RefCell<Box<dyn FnMut()>>>),
}

struct TimerSlot {
    due: Instant,
    interval: Option<Duration>,
    timer: Timer,
}

struct ModuleSlot {
    id: &'static str,
    module: RefCell<Box<dyn Module>>,
    stopped: Cell<bool>,
}

type Listener = Rc<dyn Fn(&str)>;
type AnimFn = Box<dyn FnMut(f64) -> bool>;

#[derive(Default)]
struct Rt {
    timers: RefCell<HashMap<usize, TimerSlot>>,
    next_timer: Cell<usize>,
    anims: RefCell<Vec<AnimFn>>,
    last_frame: Cell<Option<Instant>>,
    listeners: RefCell<HashMap<String, Vec<(u64, Listener)>>>,
    next_listener: Cell<u64>,
    local: RefCell<VecDeque<Box<dyn FnOnce()>>>,
    modules: RefCell<Vec<Rc<ModuleSlot>>>,
    quit: Cell<bool>,
}

thread_local! {
    static RT: Rt = Rt::default();
}

// ---- public API -----------------------------------------------------------------------------

/// Is the caller the shell thread?
pub fn is_shell_thread() -> bool {
    SHELL_TID.get().is_some_and(|t| *t == std::thread::current().id())
}

/// Is the shell thread running (started and not yet stopped)?
pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// Run `f` on the shell thread (any thread). Before the shell starts it is queued.
pub fn post(f: impl FnOnce() + Send + 'static) {
    match TX.get() {
        Some(tx) if is_running() => {
            let _ = tx.send(Msg::Run(Box::new(f)));
        }
        _ => EARLY.lock().push(Box::new(f)),
    }
}

/// Ask the shell thread to quit (modules are stopped in reverse order). Any thread.
pub fn quit() {
    match TX.get() {
        Some(tx) if is_running() => {
            let _ = tx.send(Msg::Quit);
        }
        _ => QUIT_EARLY.store(true, Ordering::SeqCst),
    }
}

/// Broadcast an app-wide event to every [`on`] listener. Any thread.
pub fn emit(name: &str, payload: &str) {
    if is_shell_thread() {
        let list: Vec<Listener> = RT.with(|rt| {
            rt.listeners.borrow().get(name).map(|v| v.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default()
        });
        for f in list {
            guard("listener", || f(payload));
        }
    } else {
        let (n, p) = (name.to_owned(), payload.to_owned());
        post(move || emit(&n, &p));
    }
}

fn require_shell(what: &str) -> bool {
    if is_shell_thread() {
        true
    } else {
        util::log(format!("runtime::{what} called off the shell thread; ignored"));
        false
    }
}

/// Run `f` on the next loop turn (shell thread only; `f` may be `!Send`).
pub fn defer(f: impl FnOnce() + 'static) {
    if require_shell("defer") {
        RT.with(|rt| rt.local.borrow_mut().push_back(Box::new(f)));
    }
}

fn add_timer(ms: u32, interval: bool, timer: Timer) -> TimerId {
    if !require_shell("after/every") {
        return TimerId(0);
    }
    let d = Duration::from_millis(ms.max(1) as u64);
    RT.with(|rt| {
        let id = rt.next_timer.get().max(100) + 1;
        rt.next_timer.set(id);
        rt.timers.borrow_mut().insert(id, TimerSlot { due: Instant::now() + d, interval: interval.then_some(d), timer });
        TimerId(id)
    })
}

/// Run `f` once after `ms` milliseconds (shell thread only).
pub fn after(ms: u32, f: impl FnOnce() + 'static) -> TimerId {
    add_timer(ms, false, Timer::Once(Box::new(f)))
}

/// Run `f` every `ms` milliseconds until [`cancel`] (shell thread only).
pub fn every(ms: u32, f: impl FnMut() + 'static) -> TimerId {
    add_timer(ms, true, Timer::Every(Rc::new(RefCell::new(Box::new(f)))))
}

/// Stop a timer (shell thread only; unknown / finished ids are ignored).
pub fn cancel(id: TimerId) {
    if id.0 == 0 || !is_shell_thread() {
        return;
    }
    RT.with(|rt| rt.timers.borrow_mut().remove(&id.0));
}

/// Call `step(dt)` about 60 times a second until it returns false (shell thread only).
pub fn animate(step: impl FnMut(f64) -> bool + 'static) {
    if require_shell("animate") {
        RT.with(|rt| rt.anims.borrow_mut().push(Box::new(step)));
    }
}

/// Listen to an event (shell thread only).
pub fn on(name: &str, f: impl Fn(&str) + 'static) -> ListenerId {
    if !require_shell("on") {
        return ListenerId(0);
    }
    RT.with(|rt| {
        let id = rt.next_listener.get() + 1;
        rt.next_listener.set(id);
        rt.listeners.borrow_mut().entry(name.to_owned()).or_default().push((id, Rc::new(f)));
        ListenerId(id)
    })
}

/// Remove a listener (shell thread only).
pub fn off(id: ListenerId) {
    if id.0 == 0 || !is_shell_thread() {
        return;
    }
    RT.with(|rt| {
        for v in rt.listeners.borrow_mut().values_mut() {
            v.retain(|(i, _)| *i != id.0);
        }
    });
}

/// Ids of the started modules (shell thread only, empty elsewhere).
pub fn module_ids() -> Vec<&'static str> {
    if !is_shell_thread() {
        return Vec::new();
    }
    RT.with(|rt| rt.modules.borrow().iter().map(|m| m.id).collect())
}

/// A setting changed: deliver `on_setting` to every module on the next loop turn (batched).
pub(crate) fn notify_setting(key: &str) {
    if !is_running() {
        return;
    }
    let first = {
        let mut p = PENDING_KEYS.lock();
        let first = p.is_empty();
        if !p.iter().any(|k| k == key) {
            p.push(key.to_owned());
        }
        first
    };
    if first {
        post(deliver_settings);
    }
}

fn deliver_settings() {
    let keys = std::mem::take(&mut *PENDING_KEYS.lock());
    if keys.iter().any(|k| k == settings::ALL || k == "general.theme") {
        emit("theme", "");
    }
    let mods: Vec<Rc<ModuleSlot>> = RT.with(|rt| rt.modules.borrow().clone());
    for key in &keys {
        for m in &mods {
            if m.stopped.get() {
                continue;
            }
            if let Ok(mut mm) = m.module.try_borrow_mut() {
                guard("on_setting", || mm.on_setting(key));
            }
        }
    }
}

/// Run `f`, catching a panic: logs it, stops every module once and ends the shell loop.
pub(crate) fn guard<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(e) => {
            let msg = e.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| e.downcast_ref::<String>().cloned()).unwrap_or_default();
            util::log(format!("panic in {what}: {msg}"));
            CRASHED.store(true, Ordering::SeqCst);
            if is_shell_thread() {
                stop_modules();
                RT.with(|rt| rt.quit.set(true));
            }
            None
        }
    }
}

/// Start the shell thread with modules built on the caller's thread.
pub fn spawn(modules: Vec<Box<dyn Module + Send>>) -> ShellHandle {
    spawn_with(move || modules.into_iter().map(|m| m as Box<dyn Module>).collect())
}

/// Start the shell thread; `make` builds the modules on the shell thread (they may be `!Send`).
pub fn spawn_with(make: impl FnOnce() -> Vec<Box<dyn Module>> + Send + 'static) -> ShellHandle {
    let (tx, rx) = crossbeam_channel::unbounded();
    let _ = TX.set(tx);
    let _ = RX.set(rx);
    let join = std::thread::Builder::new()
        .name("kinora-shell".into())
        .spawn(move || {
            let _ = SHELL_TID.set(std::thread::current().id());
            let _ = settings::has(""); // load the store now, not inside a module
            i18n::load();
            RUNNING.store(true, Ordering::SeqCst);
            for f in std::mem::take(&mut *EARLY.lock()) {
                guard("post", f);
            }
            start_modules(make);
            if !QUIT_EARLY.load(Ordering::SeqCst) {
                run_loop();
            }
            stop_modules();
            RUNNING.store(false, Ordering::SeqCst);
            settings::save();
            util::log("shell thread ended");
        })
        .expect("spawn shell thread");
    ShellHandle { join: Some(join) }
}

// ---- loop -----------------------------------------------------------------------------------

fn start_modules(make: impl FnOnce() -> Vec<Box<dyn Module>>) {
    let only: Option<Vec<String>> =
        std::env::var(ONLY_ENV).ok().filter(|v| !v.trim().is_empty()).map(|v| v.split(',').map(|s| s.trim().to_owned()).collect());
    let Some(mut mods) = guard("module construction", make) else { return };
    mods.sort_by_key(|m| m.order());
    for m in mods {
        let id = m.id();
        if only.as_ref().is_some_and(|o| !o.iter().any(|x| x == id)) {
            continue;
        }
        let slot = Rc::new(ModuleSlot { id, module: RefCell::new(m), stopped: Cell::new(false) });
        RT.with(|rt| rt.modules.borrow_mut().push(slot.clone()));
        let t = Instant::now();
        guard(id, || slot.module.borrow_mut().start());
        util::log(format!("module {id} started in {} ms", t.elapsed().as_millis()));
        if CRASHED.load(Ordering::SeqCst) {
            break;
        }
    }
}

fn stop_modules() {
    let mods: Vec<Rc<ModuleSlot>> = RT.with(|rt| rt.modules.borrow().clone());
    for m in mods.iter().rev() {
        if m.stopped.replace(true) {
            continue;
        }
        if let Ok(mut mm) = m.module.try_borrow_mut() {
            let _ = catch_unwind(AssertUnwindSafe(|| mm.stop()));
        }
    }
}

fn run_loop() {
    let rx = RX.get().expect("shell channel").clone();
    loop {
        if RT.with(|rt| rt.quit.get()) {
            return;
        }
        // Run work deferred by the last turn first.
        let local: Vec<Box<dyn FnOnce()>> = RT.with(|rt| rt.local.borrow_mut().drain(..).collect());
        for f in local {
            guard("defer", f);
        }
        run_timers();
        run_frame();

        let animating = RT.with(|rt| !rt.anims.borrow().is_empty());
        let pending_local = RT.with(|rt| !rt.local.borrow().is_empty());
        let next_timer = RT.with(|rt| rt.timers.borrow().values().map(|t| t.due).min());
        let now = Instant::now();
        let mut wait = Duration::from_secs(3600);
        if let Some(d) = next_timer {
            wait = wait.min(d.saturating_duration_since(now));
        }
        if animating {
            wait = wait.min(FRAME);
        }
        if pending_local {
            wait = Duration::ZERO;
        }
        match rx.recv_timeout(wait) {
            Ok(m) => {
                if !handle(m) {
                    return;
                }
                // Drain what else is queued without sleeping.
                while let Ok(m) = rx.try_recv() {
                    if !handle(m) {
                        return;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn handle(m: Msg) -> bool {
    match m {
        Msg::Run(f) => {
            guard("post", f);
            true
        }
        Msg::Quit => false,
    }
}

fn run_timers() {
    let now = Instant::now();
    let due: Vec<usize> = RT.with(|rt| rt.timers.borrow().iter().filter(|(_, t)| t.due <= now).map(|(id, _)| *id).collect());
    for id in due {
        // Take one-shots out before running; keep repeating ones in place (they may cancel themselves).
        let job = RT.with(|rt| {
            let mut timers = rt.timers.borrow_mut();
            let slot = timers.get_mut(&id)?;
            match slot.interval {
                Some(iv) => {
                    slot.due = now + iv;
                    match &slot.timer {
                        Timer::Every(f) => Some(Job::Every(f.clone())),
                        Timer::Once(_) => None,
                    }
                }
                None => match timers.remove(&id)?.timer {
                    Timer::Once(f) => Some(Job::Once(f)),
                    Timer::Every(f) => Some(Job::Every(f)),
                },
            }
        });
        match job {
            Some(Job::Once(f)) => {
                guard("timer", f);
            }
            Some(Job::Every(f)) => {
                if let Ok(mut f) = f.try_borrow_mut() {
                    guard("timer", || f());
                }
            }
            None => {}
        }
    }
}

enum Job {
    Once(Box<dyn FnOnce()>),
    Every(Rc<RefCell<Box<dyn FnMut()>>>),
}

fn run_frame() {
    let animating = RT.with(|rt| !rt.anims.borrow().is_empty());
    if !animating {
        RT.with(|rt| rt.last_frame.set(None));
        return;
    }
    let now = Instant::now();
    let last = RT.with(|rt| rt.last_frame.get());
    if let Some(l) = last {
        if now.duration_since(l) < FRAME {
            return;
        }
    }
    let dt = last.map(|l| now.duration_since(l).as_secs_f64()).unwrap_or(1.0 / 60.0).min(0.1);
    RT.with(|rt| rt.last_frame.set(Some(now)));
    // Steps may add new animations while running: take the list, then merge.
    let mut anims: Vec<AnimFn> = RT.with(|rt| std::mem::take(&mut *rt.anims.borrow_mut()));
    anims.retain_mut(|f| guard("animate", || f(dt)).unwrap_or(false));
    RT.with(|rt| {
        let mut cur = rt.anims.borrow_mut();
        anims.append(&mut cur);
        *cur = anims;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    struct Probe(Arc<AtomicU32>);
    impl Module for Probe {
        fn id(&self) -> &'static str {
            "probe"
        }
        fn start(&mut self) {
            let n = self.0.clone();
            after(10, move || {
                n.fetch_add(1, Ordering::SeqCst);
            });
            let n = self.0.clone();
            let mut ticks = 0;
            let id = Rc::new(Cell::new(TimerId(0)));
            let id2 = id.clone();
            id.set(every(5, move || {
                ticks += 1;
                if ticks == 3 {
                    n.fetch_add(10, Ordering::SeqCst);
                    cancel(id2.get());
                }
            }));
            let n = self.0.clone();
            on("ping", move |p| {
                if p == "x" {
                    n.fetch_add(100, Ordering::SeqCst);
                }
            });
        }
        fn stop(&mut self) {
            self.0.fetch_add(1000, Ordering::SeqCst);
        }
    }

    #[test]
    fn timers_events_and_stop() {
        // Keep the real settings and shell.log out of it.
        std::env::set_var(crate::util::DATA_ENV, std::env::temp_dir().join(format!("kinora-rt-test-{}", std::process::id())));
        let n = Arc::new(AtomicU32::new(0));
        let n2 = n.clone();
        let h = spawn_with(move || vec![Box::new(Probe(n2)) as Box<dyn Module>]);
        std::thread::sleep(Duration::from_millis(80));
        emit("ping", "x");
        std::thread::sleep(Duration::from_millis(40));
        h.stop();
        assert_eq!(n.load(Ordering::SeqCst), 1111);
    }
}
