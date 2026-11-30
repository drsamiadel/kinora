//! The shell thread: hidden host window + Win32 message loop that runs every [`Module`].
//!
//! ```text
//!  any thread ──post(FnOnce+Send)──┐        ┌── after/every/cancel (WM_TIMER)
//!  any thread ──emit(name, payload)┤        ├── animate(FnMut(dt)->bool)  ◄── DwmFlush worker
//!  any thread ──quit()─────────────┤ shell  ├── defer(FnOnce)            (wakes it while
//!  settings::set_* ──on_setting────┘ thread └── WinEvent / LL keyboard hooks  something animates)
//! ```
//!
//! * [`spawn`] / [`spawn_with`] start the thread, sort modules by [`Module::order`] and call
//!   [`Module::start`]. [`ShellHandle::stop`] (or [`quit`]) stops them in reverse order, saves
//!   settings, tells the [`watchdog`] the exit was clean and joins.
//! * Closures passed to [`after`], [`every`], [`animate`], [`defer`] and [`on`] run on the
//!   shell thread and may be `!Send` (they are stored thread-locally), so these functions
//!   **must be called on the shell thread** (module code always is). Off-thread calls are
//!   logged and ignored. Use [`post`] to get onto the shell thread from anywhere.
//! * The frame clock costs nothing when idle: the worker thread parks until [`animate`] is
//!   called and stops as soon as every step returned `false`.
//! * Crash safety: every entry point from Windows into Rust (window procs, hooks, timers)
//!   catches panics. On the first panic, or an SEH exception reaching
//!   `SetUnhandledExceptionFilter`, every module's [`Module::stop`] is called once (restoring
//!   Windows), then the shell thread quits. The rest of the app (GPUI) keeps running;
//!   [`ShellHandle::crashed`] tells you it happened.
//!
//! Core events emitted on the shell thread (`on(name, ..)`): `"theme"` (light/dark/accent
//! changed), `"workarea"`, `"display"`, `"power"`, `"taskbarcreated"` (Explorer restarted; the
//! [`tray`](crate::tray) icon re-adds itself).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Once;
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_POINTERS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{hotkeys, i18n, settings, shell, util, watchdog};

// ---- public types ---------------------------------------------------------------------------

/// A feature that lives on the shell thread. Register modules explicitly by passing them to
/// [`spawn`] / [`spawn_with`] (no static constructors).
pub trait Module {
    /// Stable id, also the settings key prefix (`"game"`, `"cleaner"`).
    fn id(&self) -> &'static str;
    /// Start order, lower first (core-ish < 50, features 100+). Stopped in reverse.
    fn order(&self) -> i32 {
        100
    }
    /// Create windows, hooks, register settings pages…
    fn start(&mut self);
    /// Undo **every** change made to Windows (power plan, priorities, system parameters,
    /// hooks…). Called exactly once, possibly from the crash path.
    fn stop(&mut self);
    /// A setting changed (`key`, or [`settings::ALL`] after a reload). Delivered on the shell
    /// thread on the next loop turn after the change.
    fn on_setting(&mut self, _key: &str) {}
}

/// Identifies a timer from [`after`] / [`every`]; pass to [`cancel`]. `TimerId::default()`
/// (0) is "no timer" and is ignored by `cancel`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TimerId(pub usize);

/// Identifies an event listener from [`on`]; pass to [`off`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ListenerId(pub u64);

/// Owner of the running shell thread (returned by [`spawn`]).
///
/// Dropping it stops the shell like [`ShellHandle::stop`].
pub struct ShellHandle {
    join: Option<JoinHandle<()>>,
}

impl ShellHandle {
    /// Ask the shell to quit, stop modules (reverse order) and wait for the thread to end.
    pub fn stop(mut self) {
        self.stop_inner();
    }
    /// Wait until the shell thread ends by itself (after [`quit`] or a crash).
    pub fn wait(mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
    /// Has the shell thread ended?
    pub fn is_finished(&self) -> bool {
        self.join.as_ref().map(|j| j.is_finished()).unwrap_or(true)
    }
    /// Did a module panic / crash (modules were emergency-stopped)?
    pub fn crashed(&self) -> bool {
        CRASHED.load(Ordering::SeqCst)
    }
    fn stop_inner(&mut self) {
        if let Some(j) = self.join.take() {
            if is_shell_thread() {
                quit();
                return;
            }
            quit();
            let _ = j.join();
        }
    }
}

impl Drop for ShellHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

// ---- process-wide state ---------------------------------------------------------------------

const WM_APP_POST: u32 = WM_APP + 1;
const WM_APP_FRAME: u32 = WM_APP + 2;
const WM_APP_QUIT: u32 = WM_APP + 3;
const WM_APP_EMERGENCY: u32 = WM_APP + 4;
const WM_APP_LOCAL: u32 = WM_APP + 5;

/// Window class of the hidden host window.
pub const HOST_CLASS: &str = "Kinora.ShellHost";
/// Env var: comma-separated module ids to start (others are skipped), for development.
pub const ONLY_ENV: &str = "KINORA_ONLY";

static HOST: AtomicIsize = AtomicIsize::new(0);
static SHELL_TID: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static QUIT_EARLY: AtomicBool = AtomicBool::new(false);
static CRASHED: AtomicBool = AtomicBool::new(false);
static EMERGENCY_DONE: AtomicBool = AtomicBool::new(false);

type Posted = Box<dyn FnOnce() + Send>;
static POSTED: Mutex<VecDeque<Posted>> = Mutex::new(VecDeque::new());
static PENDING_KEYS: Mutex<Vec<String>> = Mutex::new(Vec::new());

static FRAME_WANTED: AtomicBool = AtomicBool::new(false);
static FRAME_PENDING: AtomicBool = AtomicBool::new(false);
static FRAME_QUIT: AtomicBool = AtomicBool::new(false);
static FRAME_THREAD: Mutex<Option<Thread>> = Mutex::new(None);

// ---- shell-thread state ---------------------------------------------------------------------

enum Timer {
    Once(Box<dyn FnOnce()>),
    Every(Rc<RefCell<Box<dyn FnMut()>>>),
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
    timers: RefCell<HashMap<usize, Timer>>,
    next_timer: Cell<usize>,
    anims: RefCell<Vec<AnimFn>>,
    last_frame: Cell<f64>,
    listeners: RefCell<HashMap<String, Vec<(u64, Listener)>>>,
    next_listener: Cell<u64>,
    local: RefCell<VecDeque<Box<dyn FnOnce()>>>,
    modules: RefCell<Vec<Rc<ModuleSlot>>>,
    taskbar_created: Cell<u32>,
}

thread_local! {
    static RT: Rt = Rt::default();
}

// ---- API usable from any thread ---------------------------------------------------------------

/// Is the calling thread the shell thread?
pub fn is_shell_thread() -> bool {
    let t = SHELL_TID.load(Ordering::SeqCst);
    t != 0 && t == unsafe { GetCurrentThreadId() }
}

/// Is a shell thread running?
pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// The hidden host window (null when not running). Useful as an owner / message target.
pub fn host() -> HWND {
    HWND(HOST.load(Ordering::SeqCst) as *mut _)
}

fn post_msg(msg: u32) -> bool {
    let h = host();
    !h.0.is_null() && unsafe { PostMessageW(Some(h), msg, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Run `f` on the shell thread (safe from any thread, including the shell thread itself,
/// where it runs on the next loop turn). Queued if the shell is not running yet.
pub fn post(f: impl FnOnce() + Send + 'static) {
    POSTED.lock().push_back(Box::new(f));
    post_msg(WM_APP_POST);
}

/// Ask the shell thread to quit (modules are stopped in reverse order). Any thread.
pub fn quit() {
    if !post_msg(WM_APP_QUIT) {
        QUIT_EARLY.store(true, Ordering::SeqCst);
    }
}

/// Broadcast an app-wide event to every [`on`] listener. Any thread: off the shell thread the
/// event is posted and delivered asynchronously.
pub fn emit(name: &str, payload: &str) {
    if is_shell_thread() {
        let list: Vec<Listener> = RT.with(|rt| {
            rt.listeners.borrow().get(name).map(|v| v.iter().map(|(_, f)| f.clone()).collect()).unwrap_or_default()
        });
        for f in list {
            f(payload);
        }
    } else {
        let (n, p) = (name.to_owned(), payload.to_owned());
        post(move || emit(&n, &p));
    }
}

// ---- shell-thread API -------------------------------------------------------------------------

fn require_shell(what: &str) -> bool {
    if is_shell_thread() {
        true
    } else {
        util::log(format!("runtime::{what} called off the shell thread; ignored"));
        debug_assert!(false, "runtime::{what} must be called on the shell thread");
        false
    }
}

/// Run `f` on the next loop turn (shell thread only; `f` may be `!Send`).
pub fn defer(f: impl FnOnce() + 'static) {
    if !require_shell("defer") {
        return;
    }
    RT.with(|rt| rt.local.borrow_mut().push_back(Box::new(f)));
    post_msg(WM_APP_LOCAL);
}

fn add_timer(ms: u32, t: Timer) -> TimerId {
    if !require_shell("after/every") {
        return TimerId(0);
    }
    RT.with(|rt| {
        let id = rt.next_timer.get().max(100) + 1;
        rt.next_timer.set(id);
        rt.timers.borrow_mut().insert(id, t);
        unsafe { SetTimer(Some(host()), id, ms.max(USER_TIMER_MINIMUM), None) };
        TimerId(id)
    })
}

/// Run `f` once after `ms` milliseconds (shell thread only).
pub fn after(ms: u32, f: impl FnOnce() + 'static) -> TimerId {
    add_timer(ms, Timer::Once(Box::new(f)))
}

/// Run `f` every `ms` milliseconds until [`cancel`]led (shell thread only). Prefer events;
/// only keep repeating timers while something is visible/active.
pub fn every(ms: u32, f: impl FnMut() + 'static) -> TimerId {
    add_timer(ms, Timer::Every(Rc::new(RefCell::new(Box::new(f)))))
}

/// Cancel a timer (no-op for an unknown / fired / default id). Shell thread only.
pub fn cancel(id: TimerId) {
    if id.0 == 0 || !is_shell_thread() {
        return;
    }
    unsafe {
        let _ = KillTimer(Some(host()), id.0);
    }
    RT.with(|rt| rt.timers.borrow_mut().remove(&id.0));
}

/// Frame clock: `step(dt_seconds)` runs once per display frame (vblank, via `DwmFlush`) while
/// it returns `true`. When no step is active the clock stops completely. Shell thread only.
pub fn animate(step: impl FnMut(f64) -> bool + 'static) {
    if !require_shell("animate") {
        return;
    }
    RT.with(|rt| rt.anims.borrow_mut().push(Box::new(step)));
    if !FRAME_WANTED.swap(true, Ordering::SeqCst) {
        if let Some(t) = FRAME_THREAD.lock().as_ref() {
            t.unpark();
        }
    }
}

/// Listen to an app-wide event (shell thread only). Returns an id for [`off`].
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

/// Remove a listener added with [`on`].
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

/// Ids of the running modules, in start order (shell thread only; empty elsewhere).
pub fn module_ids() -> Vec<&'static str> {
    if !is_shell_thread() {
        return Vec::new();
    }
    RT.with(|rt| rt.modules.borrow().iter().map(|m| m.id).collect())
}

// ---- settings change delivery ---------------------------------------------------------------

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

fn is_theme_key(k: &str) -> bool {
    k == settings::ALL || k == "general.theme"
}

fn is_hotkey_key(k: &str) -> bool {
    k == settings::ALL || k.starts_with("hotkey.") || k.to_ascii_lowercase().contains("hotkey") || k.starts_with("wintools.minimizeAll") || k.starts_with("wintools.moveMonitor") || k.starts_with("wintools.pin") || k.starts_with("voice.next") || k.starts_with("voice.fav") || k.starts_with("voice.pushToTalk")
}

fn deliver_settings() {
    let keys = std::mem::take(&mut *PENDING_KEYS.lock());
    if keys.iter().any(|k| is_hotkey_key(k)) {
        hotkeys::reload();
    }
    if keys.iter().any(|k| is_theme_key(k)) {
        crate::gfx::refresh_theme();
        emit("theme", "");
    }
    let mods: Vec<Rc<ModuleSlot>> = RT.with(|rt| rt.modules.borrow().clone());
    for key in &keys {
        for m in &mods {
            if m.stopped.get() {
                continue;
            }
            match m.module.try_borrow_mut() {
                Ok(mut mm) => mm.on_setting(key),
                Err(_) => util::log(format!("on_setting({key}) skipped for busy module {}", m.id)),
            }
        }
    }
}

// ---- crash safety -----------------------------------------------------------------------------

/// Run `f`, catching panics. A panic triggers the crash path (emergency stop + quit) and
/// returns `None`. Used at every Win32 → Rust boundary on the shell thread.
pub(crate) fn guard<R>(what: &str, f: impl FnOnce() -> R) -> Option<R> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => Some(r),
        Err(e) => {
            let msg = e
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| e.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "?".into());
            util::log(format!("PANIC in {what}: {msg} — stopping modules"));
            crash();
            None
        }
    }
}

fn crash() {
    CRASHED.store(true, Ordering::SeqCst);
    emergency_stop(false);
    unsafe { PostQuitMessage(1) };
}

/// Stop every not-yet-stopped module once (reverse order). `force` (SEH path, process dying)
/// also stops modules that are currently borrowed by the faulting code.
fn emergency_stop(force: bool) {
    if !is_shell_thread() || EMERGENCY_DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let mods: Vec<Rc<ModuleSlot>> = RT.with(|rt| match rt.modules.try_borrow() {
        Ok(m) => m.clone(),
        Err(_) => Vec::new(),
    });
    for m in mods.iter().rev() {
        if m.stopped.get() {
            continue;
        }
        match m.module.try_borrow_mut() {
            Ok(mut mm) => {
                m.stopped.set(true);
                let _ = catch_unwind(AssertUnwindSafe(|| mm.stop()));
            }
            Err(_) if force => {
                m.stopped.set(true);
                // SAFETY: not sound in general (the faulting frame holds a &mut), but the
                // process is about to die from an SEH exception and restoring Windows matters
                // more; this mirrors the C++ crash filter.
                let _ = catch_unwind(AssertUnwindSafe(|| unsafe { (*m.module.as_ptr()).stop() }));
            }
            Err(_) => util::log(format!("emergency stop: module {} busy, stopped later", m.id)),
        }
    }
    util::log("emergency stop done");
}

unsafe extern "system" fn crash_filter(_info: *const EXCEPTION_POINTERS) -> i32 {
    CRASHED.store(true, Ordering::SeqCst);
    if is_shell_thread() {
        emergency_stop(true);
    } else {
        let h = host();
        if !h.0.is_null() {
            unsafe {
                SendMessageTimeoutW(h, WM_APP_EMERGENCY, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, None);
            }
        }
    }
    0 // EXCEPTION_CONTINUE_SEARCH
}

fn install_crash_handlers() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let th = std::thread::current();
            let name = th.name().unwrap_or("?").to_owned();
            util::log(format!("panic on thread '{name}': {info}"));
            // The shell thread is covered by `guard`. A panic on the process main thread ends
            // the process: restore Windows first.
            if !is_shell_thread() && name == "main" && is_running() {
                let h = host();
                if !h.0.is_null() {
                    unsafe {
                        SendMessageTimeoutW(h, WM_APP_EMERGENCY, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 2000, None);
                    }
                }
            }
            prev(info);
        }));
        unsafe { SetUnhandledExceptionFilter(Some(crash_filter)) };
    });
}

// ---- frame clock ------------------------------------------------------------------------------

fn frame_thread_main() {
    let mut fast = 0u32;
    loop {
        if FRAME_QUIT.load(Ordering::SeqCst) {
            break;
        }
        if !FRAME_WANTED.load(Ordering::SeqCst) {
            std::thread::park();
            continue;
        }
        let t0 = Instant::now();
        let ok = unsafe { DwmFlush() }.is_ok();
        let el = t0.elapsed();
        // DwmFlush returns immediately when composition is unavailable (display off…):
        // fall back to ~60 Hz sleeping instead of spinning.
        if !ok || el < Duration::from_millis(1) {
            fast += 1;
            if !ok || fast >= 2 {
                std::thread::sleep(Duration::from_millis(16));
            }
        } else {
            fast = 0;
        }
        if !FRAME_PENDING.swap(true, Ordering::SeqCst) && !post_msg(WM_APP_FRAME) {
            FRAME_PENDING.store(false, Ordering::SeqCst);
        }
    }
}

fn run_frame() {
    FRAME_PENDING.store(false, Ordering::SeqCst);
    let t = util::now();
    let (list, dt) = RT.with(|rt| {
        let last = rt.last_frame.get();
        rt.last_frame.set(t);
        (std::mem::take(&mut *rt.anims.borrow_mut()), if last > 0.0 { t - last } else { 1.0 / 60.0 })
    });
    let mut keep = Vec::with_capacity(list.len());
    for mut f in list {
        if f(dt) {
            keep.push(f);
        }
    }
    RT.with(|rt| {
        let mut a = rt.anims.borrow_mut();
        a.extend(keep);
        if a.is_empty() {
            FRAME_WANTED.store(false, Ordering::SeqCst);
            rt.last_frame.set(0.0);
        }
    });
}

// ---- host window --------------------------------------------------------------------------------

fn on_timer(id: usize) {
    let t = RT.with(|rt| {
        let mut timers = rt.timers.borrow_mut();
        match timers.get(&id) {
            None => None,
            Some(Timer::Every(f)) => Some(Timer::Every(f.clone())),
            Some(Timer::Once(_)) => timers.remove(&id),
        }
    });
    match t {
        None => unsafe {
            let _ = KillTimer(Some(host()), id);
        },
        Some(Timer::Once(f)) => {
            unsafe {
                let _ = KillTimer(Some(host()), id);
            }
            f();
        }
        Some(Timer::Every(f)) => {
            if let Ok(mut f) = f.try_borrow_mut() {
                f();
            }
        }
    }
}

fn drain_posted() {
    let q = std::mem::take(&mut *POSTED.lock());
    for f in q {
        f();
    }
}

fn drain_local() {
    let q = RT.with(|rt| std::mem::take(&mut *rt.local.borrow_mut()));
    for f in q {
        f();
    }
}

fn host_proc_inner(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_APP_POST => {
            drain_posted();
            return LRESULT(0);
        }
        WM_APP_LOCAL => {
            drain_local();
            return LRESULT(0);
        }
        WM_APP_FRAME => {
            run_frame();
            return LRESULT(0);
        }
        WM_APP_QUIT => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        WM_APP_EMERGENCY => {
            CRASHED.store(true, Ordering::SeqCst);
            emergency_stop(false);
            unsafe { PostQuitMessage(1) };
            return LRESULT(0);
        }
        WM_TIMER => {
            on_timer(w.0);
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            if l.0 != 0 && unsafe { util::from_pwstr(l.0 as *const u16) } == "ImmersiveColorSet" {
                crate::gfx::refresh_theme();
                emit("theme", "");
            }
            if w.0 as u32 == SPI_SETWORKAREA.0 {
                emit("workarea", "");
            }
            return LRESULT(0);
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            crate::gfx::refresh_theme();
            emit("theme", "");
            return LRESULT(0);
        }
        WM_DISPLAYCHANGE => {
            emit("display", "");
            return LRESULT(0);
        }
        WM_POWERBROADCAST => {
            emit("power", "");
            return LRESULT(1);
        }
        WM_ENDSESSION => {
            if w.0 != 0 {
                unsafe { PostQuitMessage(0) };
            }
            return LRESULT(0);
        }
        _ => {}
    }
    let tc = RT.with(|rt| rt.taskbar_created.get());
    if tc != 0 && m == tc {
        crate::tray::taskbar_created();
        emit("taskbarcreated", "");
        return LRESULT(0);
    }
    if let Some(r) = shell::host_message(m, w, l) {
        return r;
    }
    if let Some(r) = crate::tray::host_message(m, w, l) {
        return r;
    }
    unsafe { DefWindowProcW(h, m, w, l) }
}

unsafe extern "system" fn host_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    guard("host window", || host_proc_inner(h, m, w, l)).unwrap_or(LRESULT(0))
}

fn create_host() -> Option<HWND> {
    unsafe {
        let inst = GetModuleHandleW(None).ok()?;
        let cls = util::wide(HOST_CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(host_proc),
            hInstance: inst.into(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc); // fails harmlessly when already registered (restart)
        let title = util::wide("Kinora Shell");
        // A hidden top-level (not message-only) so it receives broadcasts (WM_SETTINGCHANGE…).
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(inst.into()),
            None,
        )
        .ok()
    }
}

// ---- spawn ----------------------------------------------------------------------------------------

/// Start the shell thread with these modules. Modules cross to the shell thread, so they must
/// be `Send` here: construct them "empty" and create their `!Send` state (surfaces, `Rc`s)
/// in [`Module::start`]. If your module struct holds `!Send` fields, use [`spawn_with`].
pub fn spawn(modules: Vec<Box<dyn Module + Send>>) -> ShellHandle {
    spawn_with(move || modules.into_iter().map(|m| m as Box<dyn Module>).collect())
}

/// Start the shell thread; `make` runs **on** the shell thread and builds the modules, so they
/// may hold `!Send` state.
pub fn spawn_with(make: impl FnOnce() -> Vec<Box<dyn Module>> + Send + 'static) -> ShellHandle {
    let join = std::thread::Builder::new()
        .name("kinora-shell".into())
        .spawn(move || {
            if guard("shell thread", || shell_main(make)).is_none() {
                shutdown();
            }
        })
        .expect("spawn shell thread");
    ShellHandle { join: Some(join) }
}

fn shell_main(make: impl FnOnce() -> Vec<Box<dyn Module>>) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        util::log("runtime::spawn: a shell thread is already running; ignored");
        return;
    }
    SHELL_TID.store(unsafe { GetCurrentThreadId() }, Ordering::SeqCst);
    CRASHED.store(false, Ordering::SeqCst);
    EMERGENCY_DONE.store(false, Ordering::SeqCst);
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
    }
    install_crash_handlers();

    let Some(h) = create_host() else {
        util::log("runtime: could not create the host window");
        shutdown();
        return;
    };
    HOST.store(h.0 as isize, Ordering::SeqCst);
    let tc = unsafe { RegisterWindowMessageW(PCWSTR(util::wide("TaskbarCreated").as_ptr())) };
    RT.with(|rt| rt.taskbar_created.set(tc));

    FRAME_QUIT.store(false, Ordering::SeqCst);
    FRAME_WANTED.store(false, Ordering::SeqCst);
    FRAME_PENDING.store(false, Ordering::SeqCst);
    if let Ok(j) = std::thread::Builder::new().name("kinora-frame".into()).spawn(frame_thread_main) {
        *FRAME_THREAD.lock() = Some(j.thread().clone());
    }

    let _ = settings::has(""); // load the store now, not inside a module
    i18n::load();
    shell::start();

    let mut mods = make();
    mods.sort_by_key(|m| m.order()); // stable
    if let Some(only) = std::env::var_os(ONLY_ENV) {
        let only = only.to_string_lossy().to_string();
        let ids: Vec<&str> = only.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        mods.retain(|m| ids.contains(&m.id()));
    }
    let slots: Vec<Rc<ModuleSlot>> = mods
        .into_iter()
        .map(|m| Rc::new(ModuleSlot { id: m.id(), module: RefCell::new(m), stopped: Cell::new(false) }))
        .collect();
    RT.with(|rt| *rt.modules.borrow_mut() = slots.clone());

    for m in &slots {
        if CRASHED.load(Ordering::SeqCst) {
            break;
        }
        util::log(format!("start {}", m.id));
        guard(m.id, || m.module.borrow_mut().start());
    }
    drain_posted(); // anything queued before the host existed
    if QUIT_EARLY.swap(false, Ordering::SeqCst) {
        unsafe { PostQuitMessage(0) };
    }

    let mut msg = MSG::default();
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    shutdown();
}

/// Orderly teardown on the shell thread (also after a crash).
fn shutdown() {
    let mods: Vec<Rc<ModuleSlot>> = RT.with(|rt| rt.modules.borrow().clone());
    for m in mods.iter().rev() {
        if m.stopped.replace(true) {
            continue;
        }
        util::log(format!("stop {}", m.id));
        let r = catch_unwind(AssertUnwindSafe(|| match m.module.try_borrow_mut() {
            Ok(mut mm) => mm.stop(),
            Err(_) => util::log(format!("stop {}: module busy", m.id)),
        }));
        if r.is_err() {
            util::log(format!("stop {} panicked", m.id));
        }
    }
    if !CRASHED.load(Ordering::SeqCst) {
        watchdog::clean_exit();
    }
    let _ = catch_unwind(crate::tray::shutdown);
    let _ = catch_unwind(hotkeys::shutdown);
    let _ = catch_unwind(shell::stop);
    settings::save();

    FRAME_QUIT.store(true, Ordering::SeqCst);
    if let Some(t) = FRAME_THREAD.lock().take() {
        t.unpark();
    }
    let h = host();
    RT.with(|rt| {
        for id in rt.timers.borrow().keys() {
            unsafe {
                let _ = KillTimer(Some(h), *id);
            }
        }
        rt.timers.borrow_mut().clear();
        rt.anims.borrow_mut().clear();
        rt.listeners.borrow_mut().clear();
        rt.local.borrow_mut().clear();
    });
    // Drop modules (their surfaces destroy their windows) while the thread is still alive.
    let _ = catch_unwind(AssertUnwindSafe(|| RT.with(|rt| rt.modules.borrow_mut().clear())));
    drop(mods);
    crate::gfx::release_thread_resources();
    if !h.0.is_null() {
        unsafe {
            let _ = DestroyWindow(h);
        }
    }
    HOST.store(0, Ordering::SeqCst);
    SHELL_TID.store(0, Ordering::SeqCst);
    PENDING_KEYS.lock().clear();
    unsafe { OleUninitialize() };
    RUNNING.store(false, Ordering::SeqCst);
    util::log("shell thread ended");
}
