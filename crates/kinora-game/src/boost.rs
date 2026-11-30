//! Apply / restore machinery shared by Game Mode and app profiles.
//!
//! A [`Plan`] (what to change) is applied for an **owner** (`"game"`, `"profile.<id>"`) to one
//! process and returns an [`Applied`] that knows how to put everything back:
//!
//! | Step | Where | Restore |
//! |---|---|---|
//! | power plan | background worker, [`power`] stack | `power::release(owner)`; watchdog `game.power` |
//! | priority (above/below normal) | worker | old class if still ours; watchdog `<owner>.priority` |
//! | Do Not Disturb | shell thread, ref-counted | off when the last owner leaves (only if we turned it on) |
//! | hide notch | shell thread, ref-counted `"shell.hide"` / `"shell.show"` | `"shell.show"` |
//! | close apps | shell thread (`WM_CLOSE`) | reopened (optional) |
//! | timer resolution (games) | shell thread | `timeEndPeriod` |
//! | RAM trim / standby purge (games, **off by default**) | worker, 5 s after start | – |
//!
//! Rules: the game priority is never raised above ABOVE_NORMAL; Windows core processes,
//! anti-cheat and launchers are never touched ([`lists::never_touch`]).

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use parking_lot::Mutex;
use windows::core::BOOL;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONULL};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LookupPrivilegeValueW, TokenElevation, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES,
    TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY,
};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{SetProcessWorkingSetSizeEx, SETPROCESSWORKINGSETSIZEEX_FLAGS};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetPriorityClass, OpenProcess, OpenProcessToken, SetPriorityClass, SetThreadPriority,
    ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE,
};

use kinora_shell_core::{runtime, services, settings, shell, util, watchdog};

use crate::lists;
use crate::power;
use crate::profiles::{PowerChoice, PriorityChoice, Profile};

/// What to change while an app runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Power plan.
    pub power: PowerChoice,
    /// Process priority.
    pub priority: PriorityChoice,
    /// Do Not Disturb.
    pub dnd: bool,
    /// Hide the notch.
    pub hide_notch: bool,
    /// Exe names to close.
    pub close_apps: Vec<String>,
    /// Reopen them afterwards.
    pub reopen_apps: bool,
    /// 1 ms timer resolution (games).
    pub timer: bool,
    /// Trim background working sets (games, off by default).
    pub trim: bool,
    /// Purge the standby list (games, admin, off by default).
    pub purge: bool,
    /// Auto steps must also skip helpers (Game Mode); a user profile may target a helper.
    pub strict: bool,
}

impl Plan {
    /// Plan of a user profile.
    pub fn from_profile(p: &Profile) -> Plan {
        Plan {
            power: p.power,
            priority: p.priority,
            dnd: p.dnd,
            hide_notch: p.hide_notch,
            close_apps: p.close_apps.clone(),
            reopen_apps: p.reopen_apps,
            ..Default::default()
        }
    }

    /// The built-in "games" profile, from the `game.*` settings.
    pub fn games() -> Plan {
        Plan {
            power: if settings::get_bool("game.powerPlan", true) { PowerChoice::Best } else { PowerChoice::Keep },
            priority: if settings::get_bool("game.highPriority", true) { PriorityChoice::AboveNormal } else { PriorityChoice::Keep },
            dnd: settings::get_bool("game.dnd", true),
            hide_notch: settings::get_bool("game.hideShell", true),
            close_apps: if settings::get_bool("game.closeApps", false) { settings::get_list("game.closeList") } else { Vec::new() },
            reopen_apps: settings::get_bool("game.reopenApps", true),
            timer: settings::get_bool("game.timer", true),
            trim: settings::get_bool("game.trimRam", false),
            purge: settings::get_bool("game.purgeStandby", false),
            strict: true,
        }
    }

    /// The "games" plan as a profile (for the profiles list).
    pub fn games_profile() -> Profile {
        let g = Plan::games();
        Profile {
            id: crate::profiles::GAMES_ID,
            name: "Games".into(),
            exe: String::new(),
            enabled: settings::get_bool("game.enabled", true),
            power: g.power,
            priority: g.priority,
            dnd: g.dnd,
            hide_notch: g.hide_notch,
            close_apps: g.close_apps,
            reopen_apps: g.reopen_apps,
        }
    }
}

/// What a session changed (for the UI).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppliedInfo {
    /// Name of the power plan switched to ("" = unchanged).
    pub power: String,
    /// Priority set on the app ("Keep" = unchanged).
    pub priority: PriorityChoice,
    /// We turned Do Not Disturb on (or it was already on and is held).
    pub dnd: bool,
    /// The notch is hidden.
    pub notch_hidden: bool,
    /// 1 ms timer resolution.
    pub timer: bool,
    /// Apps closed (exe paths).
    pub closed: Vec<String>,
    /// Bytes trimmed from background apps.
    pub freed: u64,
}

#[derive(Default)]
struct WorkerOut {
    prio: Option<(u32, String, u32, u32)>, // pid, exe lower, old class, new class
    power: String,
    freed: u64,
}

/// Changes made for one owner; give it back to [`restore`].
pub struct Applied {
    owner: String,
    pid: u32,
    plan: Plan,
    dnd: bool,
    hidden: bool,
    timer: bool,
    closed: Vec<String>,
    cancel: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    out: Arc<Mutex<WorkerOut>>,
}

impl Applied {
    /// Owner id.
    pub fn owner(&self) -> &str {
        &self.owner
    }
    /// Target process.
    pub fn pid(&self) -> u32 {
        self.pid
    }
    /// Snapshot for the UI.
    pub fn info(&self) -> AppliedInfo {
        let o = self.out.lock();
        AppliedInfo {
            power: o.power.clone(),
            priority: match o.prio {
                Some((_, _, _, c)) if c == ABOVE_NORMAL_PRIORITY_CLASS.0 => PriorityChoice::AboveNormal,
                Some((_, _, _, c)) if c == BELOW_NORMAL_PRIORITY_CLASS.0 => PriorityChoice::BelowNormal,
                _ => PriorityChoice::Keep,
            },
            dnd: self.dnd,
            notch_hidden: self.hidden,
            timer: self.timer,
            closed: self.closed.clone(),
            freed: o.freed,
        }
    }
}

// ---- small helpers ------------------------------------------------------------------------------------

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Switch the calling thread in / out of background mode (low CPU + I/O priority).
pub fn background_thread(on: bool) {
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), if on { THREAD_MODE_BACKGROUND_BEGIN } else { THREAD_MODE_BACKGROUND_END });
    }
}

/// Does Kinora run as administrator?
pub fn elevated() -> bool {
    static E: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let tok = Handle(tok);
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0u32;
        GetTokenInformation(tok.0, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok()
            && e.TokenIsElevated != 0
    });
    *E
}

fn sleep_cancellable(cancel: &AtomicBool, ms: u64) -> bool {
    let mut t = 0;
    while t < ms {
        if cancel.load(Ordering::SeqCst) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
        t += 50;
    }
    !cancel.load(Ordering::SeqCst)
}

fn restore_id(owner: &str) -> String {
    format!("{owner}.priority")
}

// ---- ref-counted shell-thread steps -------------------------------------------------------------------------

thread_local! {
    static DND_REFS: Cell<u32> = const { Cell::new(0) };
    static DND_OURS: Cell<bool> = const { Cell::new(false) };
    static HIDE_REFS: Cell<u32> = const { Cell::new(0) };
}

fn dnd_acquire() -> bool {
    if !services::has_set_dnd() {
        return false;
    }
    DND_REFS.with(|r| {
        if r.get() == 0 && !services::dnd_active() {
            services::set_dnd(true);
            DND_OURS.with(|o| o.set(true));
        }
        r.set(r.get() + 1);
    });
    true
}

fn dnd_release() {
    DND_REFS.with(|r| {
        if r.get() == 0 {
            return;
        }
        r.set(r.get() - 1);
        if r.get() == 0 && DND_OURS.with(|o| o.replace(false)) {
            services::set_dnd(false);
        }
    });
}

fn hide_acquire() {
    HIDE_REFS.with(|r| {
        if r.get() == 0 {
            runtime::emit("shell.hide", "");
        }
        r.set(r.get() + 1);
    });
}

fn hide_release() {
    HIDE_REFS.with(|r| {
        if r.get() == 0 {
            return;
        }
        r.set(r.get() - 1);
        if r.get() == 0 {
            runtime::emit("shell.show", "");
        }
    });
}

// ---- priority ------------------------------------------------------------------------------------------

fn image_path(h: HANDLE) -> String {
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    let ok = unsafe {
        windows::Win32::System::Threading::QueryFullProcessImageNameW(
            h,
            windows::Win32::System::Threading::PROCESS_NAME_WIN32,
            windows::core::PWSTR(b.as_mut_ptr()),
            &mut n,
        )
    }
    .is_ok();
    if ok {
        String::from_utf16_lossy(&b[..n as usize]).to_lowercase()
    } else {
        String::new()
    }
}

/// Set ABOVE / BELOW normal on `pid` when it is NORMAL now. Returns (exe, old, new).
fn set_priority(owner: &str, pid: u32, choice: PriorityChoice, strict: bool) -> Option<(u32, String, u32, u32)> {
    let want = match choice {
        PriorityChoice::Keep => return None,
        PriorityChoice::AboveNormal => ABOVE_NORMAL_PRIORITY_CLASS.0,
        PriorityChoice::BelowNormal => BELOW_NORMAL_PRIORITY_CLASS.0,
    };
    unsafe {
        let h = Handle(OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let path = image_path(h.0);
        let name = lists::exe_name(&path);
        if path.is_empty() || lists::never_touch(&name) || (strict && lists::is_protected_helper(&name)) {
            return None;
        }
        let old = GetPriorityClass(h.0);
        if old != NORMAL_PRIORITY_CLASS.0 {
            return None;
        }
        watchdog::set_restore(&restore_id(owner), watchdog::Restore::Priority { pid, exe: path.clone(), class: old });
        if SetPriorityClass(h.0, PROCESS_CREATION_FLAGS(want)).is_ok() {
            Some((pid, path, old, want))
        } else {
            watchdog::clear_restore(&restore_id(owner));
            None
        }
    }
}

fn restore_priority(owner: &str, p: Option<(u32, String, u32, u32)>) {
    if let Some((pid, _exe, old, new)) = p {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let h = Handle(h);
                if GetPriorityClass(h.0) == new {
                    let _ = SetPriorityClass(h.0, PROCESS_CREATION_FLAGS(old));
                }
            }
        }
    }
    watchdog::clear_restore(&restore_id(owner));
}

// ---- RAM (off by default) -----------------------------------------------------------------------------------

/// Processes owning a visible, non-minimised, non-cloaked top-level window.
fn pids_with_visible_windows() -> BTreeSet<u32> {
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
            if cloaked != 0 || MonitorFromWindow(h, MONITOR_DEFAULTTONULL).is_invalid() {
                return BOOL(1);
            }
            let mut r = Default::default();
            if GetWindowRect(h, &mut r).is_err() || r.right - r.left < 2 || r.bottom - r.top < 2 {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            (*(lp.0 as *mut BTreeSet<u32>)).insert(pid);
        }
        BOOL(1)
    }
    let mut s = BTreeSet::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut s as *mut _ as isize));
    }
    s
}

/// (pid, parent pid, lower-case exe name) of every process.
pub fn process_list() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let snap = Handle(snap);
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(snap.0, &mut pe).is_ok() {
            loop {
                out.push((pe.th32ProcessID, pe.th32ParentProcessID, util::from_wide(&pe.szExeFile).to_lowercase()));
                if Process32NextW(snap.0, &mut pe).is_err() {
                    break;
                }
            }
        }
    }
    out
}

fn trim_background(game_pid: u32, game_root: &str, cancel: &AtomicBool) -> u64 {
    let me = std::process::id();
    let mut session = 0u32;
    unsafe {
        let _ = ProcessIdToSessionId(me, &mut session);
    }
    let visible = pids_with_visible_windows();
    let mut freed = 0u64;
    for (pid, parent, name) in process_list() {
        if cancel.load(Ordering::SeqCst) {
            break;
        }
        if pid <= 4 || pid == me || pid == game_pid || parent == game_pid || lists::never_trim(&name) || visible.contains(&pid) {
            continue;
        }
        let mut s = 0u32;
        if unsafe { ProcessIdToSessionId(pid, &mut s) }.is_err() || s != session {
            continue;
        }
        unsafe {
            let Ok(h) = OpenProcess(PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { continue };
            let h = Handle(h);
            let path = image_path(h.0);
            if path.is_empty() || (!game_root.is_empty() && path.starts_with(game_root)) {
                continue;
            }
            let sz = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mut a = PROCESS_MEMORY_COUNTERS { cb: sz, ..Default::default() };
            let mut b = a;
            let ok = GetProcessMemoryInfo(h.0, &mut a, sz).is_ok();
            if SetProcessWorkingSetSizeEx(h.0, usize::MAX, usize::MAX, SETPROCESSWORKINGSETSIZEEX_FLAGS(0)).is_ok()
                && ok
                && GetProcessMemoryInfo(h.0, &mut b, sz).is_ok()
                && a.WorkingSetSize > b.WorkingSetSize
            {
                freed += (a.WorkingSetSize - b.WorkingSetSize) as u64;
            }
        }
        if !sleep_cancellable(cancel, 30) {
            break; // stagger: never a burst of page-outs
        }
    }
    freed
}

fn enable_privilege(name: &str) -> bool {
    unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let tok = Handle(tok);
        let mut tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        tp.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        let n = util::wide(name);
        if LookupPrivilegeValueW(None, windows::core::PCWSTR(n.as_ptr()), &mut tp.Privileges[0].Luid).is_err() {
            return false;
        }
        AdjustTokenPrivileges(tok.0, false, Some(&tp), 0, None, None).is_ok()
            && windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_SUCCESS
    }
}

/// Purge the standby list (administrator only). Silently does nothing otherwise.
fn purge_standby() {
    if !elevated() || !enable_privilege("SeProfileSingleProcessPrivilege") {
        return;
    }
    type NtSet = unsafe extern "system" fn(i32, *mut core::ffi::c_void, u32) -> i32;
    unsafe {
        let Ok(nt) = GetModuleHandleW(windows::core::w!("ntdll.dll")) else { return };
        let Some(f) = GetProcAddress(nt, windows::core::s!("NtSetSystemInformation")) else { return };
        let f: NtSet = std::mem::transmute(f);
        let mut cmd: i32 = 4; // MemoryPurgeStandbyList
        f(80, &mut cmd as *mut i32 as *mut _, 4); // SystemMemoryListInformation
    }
}

// ---- close apps -----------------------------------------------------------------------------------------

fn close_listed_apps(list: &[String], keep_pid: u32) -> Vec<String> {
    let want: BTreeSet<String> = list.iter().filter_map(|e| lists::close_name(e)).filter(|n| !lists::never_touch(n)).collect();
    if want.is_empty() {
        return Vec::new();
    }
    struct Ctx {
        want: BTreeSet<String>,
        keep: u32,
        paths: BTreeSet<String>,
    }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        unsafe {
            let c = &mut *(lp.0 as *mut Ctx);
            if !IsWindowVisible(h).as_bool() || GetWindow(h, GW_OWNER).map(|o| !o.0.is_null()).unwrap_or(false) {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == 0 || pid == c.keep || pid == std::process::id() {
                return BOOL(1);
            }
            let path = shell::exe_of(pid);
            if path.is_empty() || !c.want.contains(&lists::exe_name(&path)) {
                return BOOL(1);
            }
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)); // graceful, never blocks
            c.paths.insert(path);
        }
        BOOL(1)
    }
    let mut ctx = Ctx { want, keep: keep_pid, paths: BTreeSet::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.paths.into_iter().collect()
}

// ---- apply / restore ------------------------------------------------------------------------------------------

/// Apply `plan` for `owner` to process `pid` (`exe` = its path). Shell thread. Cheap steps run
/// now; power plan, priority and the optional RAM steps run on a background-mode worker.
/// `done(freed_bytes)` runs on the shell thread when the worker finished (not after a cancel).
pub fn apply(owner: &str, plan: &Plan, pid: u32, exe: &str, done: impl FnOnce(u64) + Send + 'static) -> Applied {
    let mut a = Applied {
        owner: owner.to_owned(),
        pid,
        plan: plan.clone(),
        dnd: false,
        hidden: false,
        timer: false,
        closed: Vec::new(),
        cancel: Arc::new(AtomicBool::new(false)),
        worker: None,
        out: Arc::new(Mutex::new(WorkerOut::default())),
    };
    if plan.dnd {
        a.dnd = dnd_acquire();
    }
    if plan.hide_notch {
        hide_acquire();
        a.hidden = true;
    }
    if plan.timer {
        unsafe { timeBeginPeriod(1) };
        a.timer = true;
    }
    if !plan.close_apps.is_empty() {
        a.closed = close_listed_apps(&plan.close_apps, pid);
    }
    let needs_worker = plan.priority != PriorityChoice::Keep || plan.power != PowerChoice::Keep || plan.trim || plan.purge;
    if !needs_worker {
        done(0);
        return a;
    }
    let (owner_s, plan_c, cancel, out) = (owner.to_owned(), plan.clone(), a.cancel.clone(), a.out.clone());
    let root = if plan.trim { crate::detect::install_root(&util::lower(exe)) } else { String::new() };
    let spawned = std::thread::Builder::new().name("kinora-game-boost".into()).spawn(move || {
        background_thread(true);
        if !cancel.load(Ordering::SeqCst) {
            let p = set_priority(&owner_s, pid, plan_c.priority, plan_c.strict);
            out.lock().prio = p;
        }
        if plan_c.power != PowerChoice::Keep && !cancel.load(Ordering::SeqCst) {
            if let Some(t) = power::resolve(plan_c.power) {
                if power::request(&owner_s, t) {
                    out.lock().power = match t {
                        power::Target::Scheme(g) => power::scheme_name(&g),
                        power::Target::Overlay(_) => "Best performance".into(),
                    };
                }
            }
        }
        let mut freed = 0;
        if (plan_c.trim || plan_c.purge) && sleep_cancellable(&cancel, 5000) {
            // let the game finish starting first
            if plan_c.trim {
                freed = trim_background(pid, &root, &cancel);
            }
            if plan_c.purge && !cancel.load(Ordering::SeqCst) {
                purge_standby();
            }
        }
        out.lock().freed = freed;
        background_thread(false);
        if !cancel.load(Ordering::SeqCst) {
            let cancel2 = cancel.clone();
            runtime::post(move || {
                if !cancel2.load(Ordering::SeqCst) {
                    done(freed)
                }
            });
        }
    });
    match spawned {
        Ok(j) => a.worker = Some(j),
        Err(_) => util::log("game: could not start the boost worker"),
    }
    a
}

fn join_worker(a: &mut Applied) {
    a.cancel.store(true, Ordering::SeqCst);
    if let Some(j) = a.worker.take() {
        let _ = j.join();
    }
}

/// The app's process changed (launcher → game): move the priority step to `pid`. Shell thread.
pub fn retarget(a: &mut Applied, pid: u32) {
    if pid == a.pid {
        return;
    }
    join_worker(a); // stops any trimming; the worker part is not repeated
    let p = a.out.lock().prio.take();
    restore_priority(&a.owner, p);
    a.pid = pid;
    a.cancel = Arc::new(AtomicBool::new(false));
    let p = set_priority(&a.owner, pid, a.plan.priority, a.plan.strict);
    a.out.lock().prio = p;
}

/// Undo everything `a` changed. `reopen`: reopen closed apps (if the plan says so). Shell
/// thread; safe on the crash path.
pub fn restore(mut a: Applied, reopen: bool) -> AppliedInfo {
    join_worker(&mut a);
    let info = a.info();
    let p = a.out.lock().prio.take();
    restore_priority(&a.owner, p);
    power::release(&a.owner);
    if a.dnd {
        dnd_release();
    }
    if a.hidden {
        hide_release();
    }
    if a.timer {
        unsafe { timeEndPeriod(1) };
    }
    if reopen && a.plan.reopen_apps {
        for p in &a.closed {
            util::open(p, "", false);
        }
    }
    info
}
