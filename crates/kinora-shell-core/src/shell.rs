//! Window tracking and app identity.
//!
//! The tracker (shell thread) keeps a live list of "app windows" — the ones the Windows
//! taskbar would show — fed by WinEvent hooks, and fires [`Event`]s to [`listen`]ers. Each
//! window maps to an app id: its AppUserModelID when it has one (Store apps, Chrome profiles,
//! packaged desktop apps), otherwise the lower-cased exe path. `ApplicationFrameHost` windows
//! (Settings, Calculator…) resolve to the real UWP app behind them.
//!
//! Thread rules: [`listen`], [`unlisten`], [`windows`], [`find`], [`windows_of`] read the
//! tracker and are shell-thread only (they return empty results elsewhere). Everything else
//! is plain Win32/COM and works on any thread that initialised COM (GPUI's main thread does).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWM_CLOAKED_SHELL};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{CLSIDFromString, CoTaskMemFree};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, SHCreateItemFromParsingName, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG,
    SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{runtime, util};

/// One tracked app window.
#[derive(Clone, Debug)]
pub struct Win {
    /// Window handle.
    pub hwnd: HWND,
    /// Title.
    pub title: String,
    /// AUMID or lower-case exe path.
    pub app_id: String,
    /// Full exe path of the real app process (also for UWP apps).
    pub exe: String,
    /// Process id of the real app process.
    pub pid: u32,
    /// Minimized?
    pub minimized: bool,
    /// Cloaked by the shell (another virtual desktop).
    pub cloaked: bool,
    /// Runs elevated while we don't (we cannot move/inject into it).
    pub elevated: bool,
    /// Increasing activation counter; higher = more recently focused (MRU order).
    pub last_active: u64,
}

/// Tracker events (the `HWND` is the window concerned).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A new app window appeared.
    Created,
    /// An app window disappeared (destroyed, hidden or no longer an app window).
    Destroyed,
    /// Title / minimized / cloaked state changed.
    Changed,
    /// Became the foreground window (fired for every foreground change, tracked or not).
    Activated,
    /// Minimize animation started.
    MinimizeStart,
    /// Restored from minimized.
    MinimizeEnd,
    /// User started moving/resizing.
    MoveSizeStart,
    /// User finished moving/resizing.
    MoveSizeEnd,
    /// Taskbar "attention" flash (`HSHELL_FLASH`).
    Flash,
}

/// Listener id from [`listen`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListenerId(pub u64);

type ListenFn = Rc<RefCell<Box<dyn FnMut(Event, HWND)>>>;

#[derive(Default)]
struct Tracker {
    wins: HashMap<isize, Win>,
    listeners: Vec<(u64, ListenFn)>,
    hooks: Vec<HWINEVENTHOOK>,
    counter: u64,
    next_id: u64,
    shell_msg: u32,
    running: bool,
}

thread_local! {
    static T: RefCell<Tracker> = RefCell::new(Tracker::default());
}

// ---- small Win32 helpers -------------------------------------------------------------------------

fn key(h: HWND) -> isize {
    h.0 as isize
}

fn cloak_state(h: HWND) -> u32 {
    let mut c = 0u32;
    unsafe {
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut u32 as *mut _, 4);
    }
    c
}

fn title_of(h: HWND) -> String {
    let mut b = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut b) };
    util::from_wide(&b[..n.max(0) as usize])
}

fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

struct Proc(HANDLE);
impl Drop for Proc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
fn open_proc(pid: u32) -> Option<Proc> {
    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok().map(Proc)
}

fn token_elevated(process: HANDLE) -> Option<bool> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut tok).ok()?;
        let tok = Proc(tok);
        let mut e = TOKEN_ELEVATION::default();
        let mut sz = 0u32;
        GetTokenInformation(tok.0, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut sz).ok()?;
        Some(e.TokenIsElevated != 0)
    }
}

fn self_elevated() -> bool {
    static S: LazyLock<bool> = LazyLock::new(|| token_elevated(unsafe { GetCurrentProcess() }).unwrap_or(false));
    *S
}

/// Does process `pid` run elevated while Kinora does not? (Unopenable processes count as
/// elevated / protected.)
pub fn is_elevated(pid: u32) -> bool {
    match open_proc(pid) {
        None => true,
        Some(p) => token_elevated(p.0).unwrap_or(false) && !self_elevated(),
    }
}

/// Full exe path of a process (empty if inaccessible).
pub fn exe_of(pid: u32) -> String {
    let Some(p) = open_proc(pid) else { return String::new() };
    let mut b = [0u16; 1024];
    let mut n = b.len() as u32;
    if unsafe { QueryFullProcessImageNameW(p.0, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n) }.is_ok() {
        String::from_utf16_lossy(&b[..n as usize])
    } else {
        String::new()
    }
}

fn aumid_of_pid(pid: u32) -> Option<String> {
    let p = open_proc(pid)?;
    let mut b = [0u16; 512];
    let mut len = b.len() as u32;
    let r = unsafe { GetApplicationUserModelId(p.0, &mut len, Some(PWSTR(b.as_mut_ptr()))) };
    (r.0 == 0).then(|| util::from_wide(&b)).filter(|s| !s.is_empty())
}

/// For `ApplicationFrameHost` windows the real app lives in a child window of another process.
fn uwp_core(h: HWND) -> Option<HWND> {
    struct Ctx {
        host_pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(c: HWND, lp: LPARAM) -> windows::core::BOOL {
        let x = unsafe { &mut *(lp.0 as *mut Ctx) };
        if pid_of(c) != x.host_pid {
            x.found = Some(c);
            return false.into();
        }
        true.into()
    }
    let mut ctx = Ctx { host_pid: pid_of(h), found: None };
    unsafe {
        let _ = EnumChildWindows(Some(h), Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.found
}

/// Is `h` a window the taskbar would show (visible, top-level, not a tool window, not owned,
/// not cloaked by its app, not one of the shell's own windows)?
pub fn is_app_window(h: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool() || GetAncestor(h, GA_ROOT) != h {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32);
        if ex.contains(WS_EX_TOOLWINDOW) {
            return false;
        }
        let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
        if !owner.0.is_null() && !ex.contains(WS_EX_APPWINDOW) {
            return false;
        }
        if ex.contains(WS_EX_NOACTIVATE) && !ex.contains(WS_EX_APPWINDOW) {
            return false;
        }
        let c = cloak_state(h);
        // Cloaked by the shell = other virtual desktop: still an app window.
        if c != 0 && c != DWM_CLOAKED_SHELL {
            return false;
        }
        let cls = util::class_name(h);
        const SKIP: &[&str] = &[
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "Progman",
            "WorkerW",
            crate::gfx::surface::CLASS,
            runtime::HOST_CLASS,
            "Windows.UI.Core.CoreWindow",
            "XamlExplorerHostIslandWindow",
        ];
        if SKIP.contains(&cls.as_str()) {
            return false;
        }
        if cls == "ApplicationFrameWindow" && uwp_core(h).is_none() {
            return false; // suspended / hidden UWP frame
        }
        if GetWindowTextLengthW(h) == 0 {
            let st = WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32);
            if !st.contains(WS_CAPTION) && !ex.contains(WS_EX_APPWINDOW) {
                return false;
            }
        }
        true
    }
}

/// App id of a window: AUMID (window property, UWP core process, packaged process) or the
/// lower-cased exe path.
pub fn app_id_for(h: HWND) -> String {
    unsafe {
        if let Ok(ps) = SHGetPropertyStoreForWindow::<IPropertyStore>(h) {
            if let Ok(v) = ps.GetValue(&PKEY_AppUserModel_ID) {
                if let Ok(p) = PropVariantToStringAlloc(&v) {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    if !s.is_empty() {
                        return s;
                    }
                }
            }
        }
    }
    let mut pid = pid_of(h);
    if util::class_name(h) == "ApplicationFrameWindow" {
        if let Some(core) = uwp_core(h) {
            pid = pid_of(core);
        }
    }
    if let Some(id) = aumid_of_pid(pid) {
        return id;
    }
    util::lower(&exe_of(pid))
}

fn fill(w: &mut Win) {
    let h = w.hwnd;
    w.title = title_of(h);
    w.minimized = unsafe { IsIconic(h).as_bool() };
    w.cloaked = cloak_state(h) != 0;
    let mut pid = pid_of(h);
    let mut exe = exe_of(pid);
    if util::lower(&exe).ends_with("applicationframehost.exe") {
        if let Some(core) = uwp_core(h) {
            pid = pid_of(core);
            exe = exe_of(pid);
        }
    }
    w.pid = pid;
    w.exe = exe;
    w.app_id = app_id_for(h);
    w.elevated = is_elevated(pid);
}

fn fire(e: Event, h: HWND) {
    let list: Vec<ListenFn> = T.with(|t| t.borrow().listeners.iter().map(|(_, f)| f.clone()).collect());
    for f in list {
        if let Ok(mut f) = f.try_borrow_mut() {
            f(e, h);
        }
    }
}

fn track(h: HWND) {
    if !is_app_window(h) {
        if T.with(|t| t.borrow_mut().wins.remove(&key(h)).is_some()) {
            fire(Event::Destroyed, h);
        }
        return;
    }
    let exists = T.with(|t| t.borrow().wins.contains_key(&key(h)));
    if !exists {
        let mut w = Win {
            hwnd: h,
            title: String::new(),
            app_id: String::new(),
            exe: String::new(),
            pid: 0,
            minimized: false,
            cloaked: false,
            elevated: false,
            last_active: 0,
        };
        fill(&mut w);
        T.with(|t| {
            let mut t = t.borrow_mut();
            if h == unsafe { GetForegroundWindow() } {
                t.counter += 1;
                w.last_active = t.counter;
            }
            t.wins.insert(key(h), w);
        });
        fire(Event::Created, h);
    } else {
        let (title, mn, cl) = (title_of(h), unsafe { IsIconic(h).as_bool() }, cloak_state(h) != 0);
        let changed = T.with(|t| {
            let mut t = t.borrow_mut();
            let Some(w) = t.wins.get_mut(&key(h)) else { return false };
            if w.title != title || w.minimized != mn || w.cloaked != cl {
                w.title = title;
                w.minimized = mn;
                w.cloaked = cl;
                true
            } else {
                false
            }
        });
        if changed {
            let needs_id = T.with(|t| t.borrow().wins.get(&key(h)).map(|w| w.app_id.is_empty()).unwrap_or(false));
            if needs_id {
                let id = app_id_for(h);
                T.with(|t| {
                    if let Some(w) = t.borrow_mut().wins.get_mut(&key(h)) {
                        w.app_id = id
                    }
                });
            }
            fire(Event::Changed, h);
        }
    }
}

fn win_event_inner(ev: u32, h: HWND, obj: i32, child: i32) {
    if obj != OBJID_WINDOW.0 || child != CHILDID_SELF as i32 || h.0.is_null() {
        return;
    }
    if unsafe { GetAncestor(h, GA_ROOT) } != h {
        return;
    }
    let tracked = || T.with(|t| t.borrow().wins.contains_key(&key(h)));
    match ev {
        EVENT_OBJECT_DESTROY => {
            if T.with(|t| t.borrow_mut().wins.remove(&key(h)).is_some()) {
                fire(Event::Destroyed, h);
            }
        }
        EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED | EVENT_OBJECT_CREATE => {
            track(h);
            // Many apps set title/owner after showing: re-check shortly after.
            let hk = key(h);
            runtime::after(250, move || {
                let h = HWND(hk as *mut _);
                if unsafe { IsWindow(Some(h)).as_bool() } {
                    track(h);
                }
            });
        }
        EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED => track(h),
        EVENT_OBJECT_NAMECHANGE => {
            if tracked() {
                track(h)
            }
        }
        EVENT_SYSTEM_FOREGROUND => {
            track(h);
            T.with(|t| {
                let mut t = t.borrow_mut();
                t.counter += 1;
                let c = t.counter;
                if let Some(w) = t.wins.get_mut(&key(h)) {
                    w.last_active = c;
                }
            });
            fire(Event::Activated, h);
        }
        EVENT_SYSTEM_MINIMIZESTART => {
            T.with(|t| {
                if let Some(w) = t.borrow_mut().wins.get_mut(&key(h)) {
                    w.minimized = true
                }
            });
            fire(Event::MinimizeStart, h);
        }
        EVENT_SYSTEM_MINIMIZEEND => {
            T.with(|t| {
                let mut t = t.borrow_mut();
                t.counter += 1;
                let c = t.counter;
                if let Some(w) = t.wins.get_mut(&key(h)) {
                    w.minimized = false;
                    w.last_active = c;
                }
            });
            fire(Event::MinimizeEnd, h);
        }
        EVENT_SYSTEM_MOVESIZESTART => fire(Event::MoveSizeStart, h),
        EVENT_SYSTEM_MOVESIZEEND => fire(Event::MoveSizeEnd, h),
        _ => {}
    }
}

unsafe extern "system" fn win_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    runtime::guard("WinEvent hook", || win_event_inner(ev, h, obj, child));
}

/// Shell-hook messages arriving at the runtime host window (`HSHELL_FLASH`).
pub(crate) fn host_message(m: u32, w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    let sm = T.with(|t| t.borrow().shell_msg);
    if sm == 0 || m != sm {
        return None;
    }
    const HSHELL_FLASH: u32 = HSHELL_REDRAW | 0x8000; // HSHELL_HIGHBIT
    if w.0 as u32 == HSHELL_FLASH {
        fire(Event::Flash, HWND(l.0 as *mut _));
    }
    Some(LRESULT(0))
}

// ---- lifecycle (runtime) -------------------------------------------------------------------------

pub(crate) fn start() {
    let mut order: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> windows::core::BOOL {
        unsafe { &mut *(lp.0 as *mut Vec<HWND>) }.push(h);
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut order as *mut _ as isize));
    }
    // Reverse z-order gives a reasonable initial MRU.
    let mut wins = HashMap::new();
    let mut counter = 0;
    for &h in order.iter().rev() {
        if is_app_window(h) {
            let mut w = Win {
                hwnd: h,
                title: String::new(),
                app_id: String::new(),
                exe: String::new(),
                pid: 0,
                minimized: false,
                cloaked: false,
                elevated: false,
                last_active: 0,
            };
            fill(&mut w);
            counter += 1;
            w.last_active = counter;
            wins.insert(key(h), w);
        }
    }
    let mut hooks = Vec::new();
    let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
    for (a, b) in [
        (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
        (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MINIMIZEEND),
        (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
        (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED),
    ] {
        let h = unsafe { SetWinEventHook(a, b, None, Some(win_event), 0, 0, flags) };
        if !h.is_invalid() {
            hooks.push(h);
        }
    }
    let shell_msg = unsafe { RegisterWindowMessageW(PCWSTR(util::wide("SHELLHOOK").as_ptr())) };
    unsafe {
        let _ = RegisterShellHookWindow(runtime::host());
    }
    T.with(|t| {
        let mut t = t.borrow_mut();
        t.wins = wins;
        t.counter = counter;
        t.hooks = hooks;
        t.shell_msg = shell_msg;
        t.running = true;
    });
}

pub(crate) fn stop() {
    let _ = T.try_with(|t| {
        let mut t = t.borrow_mut();
        for h in t.hooks.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        if t.running {
            unsafe {
                let _ = DeregisterShellHookWindow(runtime::host());
            }
        }
        t.running = false;
        t.wins.clear();
        t.listeners.clear();
        t.shell_msg = 0;
    });
}

// ---- tracker API (shell thread) ------------------------------------------------------------------

/// Listen to tracker events (shell thread only).
pub fn listen(f: impl FnMut(Event, HWND) + 'static) -> ListenerId {
    if !runtime::is_shell_thread() {
        util::log("shell::listen called off the shell thread; ignored");
        return ListenerId(0);
    }
    T.with(|t| {
        let mut t = t.borrow_mut();
        t.next_id += 1;
        let id = t.next_id;
        let f: Box<dyn FnMut(Event, HWND)> = Box::new(f);
        t.listeners.push((id, Rc::new(RefCell::new(f))));
        ListenerId(id)
    })
}

/// Remove a listener.
pub fn unlisten(id: ListenerId) {
    let _ = T.try_with(|t| t.borrow_mut().listeners.retain(|(i, _)| *i != id.0));
}

/// All tracked app windows, most recently used first (shell thread; empty elsewhere).
pub fn windows() -> Vec<Win> {
    T.with(|t| {
        let mut t = t.borrow_mut();
        t.wins.retain(|&h, _| unsafe { IsWindow(Some(HWND(h as *mut _))).as_bool() });
        let mut v: Vec<Win> = t.wins.values().cloned().collect();
        v.sort_by_key(|w| std::cmp::Reverse(w.last_active));
        v
    })
}

/// The tracked window `h`, if any.
pub fn find(h: HWND) -> Option<Win> {
    T.with(|t| t.borrow().wins.get(&key(h)).cloned())
}

/// Tracked windows of one app, MRU first.
pub fn windows_of(app_id: &str) -> Vec<Win> {
    windows().into_iter().filter(|w| w.app_id == app_id).collect()
}

// ---- identity & actions (any thread) -------------------------------------------------------------

fn parse_target(app_id: &str) -> String {
    if app_id.contains('\\') {
        app_id.to_owned()
    } else {
        format!("shell:AppsFolder\\{app_id}")
    }
}

fn file_description(path: &str) -> Option<String> {
    unsafe {
        let p = util::wide(path);
        let sz = GetFileVersionInfoSizeW(PCWSTR(p.as_ptr()), None);
        if sz == 0 {
            return None;
        }
        let mut buf = vec![0u8; sz as usize];
        GetFileVersionInfoW(PCWSTR(p.as_ptr()), None, sz, buf.as_mut_ptr() as *mut _).ok()?;
        let mut lc: *mut u16 = std::ptr::null_mut();
        let mut len = 0u32;
        let q = util::wide("\\VarFileInfo\\Translation");
        if !VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut lc as *mut _ as *mut _, &mut len).as_bool() || len < 4 {
            return None;
        }
        let (lang, cp) = (*lc, *lc.add(1));
        let q = util::wide(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\FileDescription"));
        let mut d: *mut u16 = std::ptr::null_mut();
        if VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut d as *mut _ as *mut _, &mut len).as_bool() && len > 1 {
            let s = util::from_pwstr(d).trim().to_owned();
            return (!s.is_empty()).then_some(s);
        }
        None
    }
}

/// Friendly name of an app id (`"Microsoft Edge"`): shell display name, exe FileDescription,
/// or the last path / AUMID segment.
pub fn display_name_for(app_id: &str) -> String {
    let parse = util::wide(&parse_target(app_id));
    unsafe {
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(parse.as_ptr()), None) {
            if let Ok(n) = item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                let r = n.to_string().unwrap_or_default();
                CoTaskMemFree(Some(n.0 as *const _));
                if r.to_lowercase().ends_with(".exe") && r.len() > 4 {
                    return file_description(app_id).unwrap_or_else(|| r[..r.len() - 4].to_owned());
                }
                if !r.is_empty() {
                    return r;
                }
            }
        }
    }
    app_id.rsplit(['\\', '!']).next().unwrap_or(app_id).to_owned()
}

/// Restore if minimized and bring to the front reliably.
pub fn activate(h: HWND) {
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return;
        }
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        // A fake input event lets Windows accept our foreground switch.
        let ki = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0xE8), dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() },
            },
        };
        SendInput(&[ki(false), ki(true)], std::mem::size_of::<INPUT>() as i32);
        if !SetForegroundWindow(h).as_bool() {
            let fg_t = GetWindowThreadProcessId(GetForegroundWindow(), None);
            let me = GetCurrentThreadId();
            let _ = AttachThreadInput(me, fg_t, true);
            let _ = SetForegroundWindow(h);
            let _ = BringWindowToTop(h);
            let _ = AttachThreadInput(me, fg_t, false);
        }
    }
}

/// Minimize (asynchronously, like the title-bar button).
pub fn minimize(h: HWND) {
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
        }
    }
}

/// Ask a window to close (like the title-bar button).
pub fn close(h: HWND) {
    unsafe {
        if IsWindow(Some(h)).as_bool() {
            let _ = PostMessageW(Some(h), WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0));
        }
    }
}

/// Activate, or minimize when it already is the foreground window.
pub fn toggle(h: HWND) {
    if foreground() == h && !unsafe { IsIconic(h).as_bool() } {
        minimize(h)
    } else {
        activate(h)
    }
}

/// The foreground window.
pub fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}

/// Cursor position (physical screen px).
pub fn cursor() -> POINT {
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

/// Launch an app by id: AUMID → `shell:AppsFolder\<aumid>`, path → ShellExecute.
pub fn launch(app_id_or_path: &str, args: &str, admin: bool) -> bool {
    if app_id_or_path.is_empty() {
        return false;
    }
    let path = app_id_or_path.contains('\\') || app_id_or_path.contains(':');
    if path {
        util::open(app_id_or_path, args, admin)
    } else {
        util::open(&format!("shell:AppsFolder\\{app_id_or_path}"), args, admin)
    }
}

/// An installed app from the Start menu (`shell:AppsFolder`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Display name.
    pub name: String,
    /// AUMID, or lower-cased target path for desktop apps.
    pub app_id: String,
    /// Path / AUMID to use for the icon (original case).
    pub icon_path: String,
}

static APPS: Mutex<Option<Arc<Vec<AppEntry>>>> = Mutex::new(None);

/// Installed apps, sorted by name (cached; [`refresh_installed_apps`] rescans). Needs COM on
/// the calling thread; slow-ish the first time (call from a worker or the shell thread).
pub fn installed_apps() -> Arc<Vec<AppEntry>> {
    if let Some(a) = APPS.lock().clone() {
        return a;
    }
    refresh_installed_apps()
}

/// Rescan `shell:AppsFolder`.
pub fn refresh_installed_apps() -> Arc<Vec<AppEntry>> {
    let apps = Arc::new(scan_apps());
    *APPS.lock() = Some(apps.clone());
    apps
}

fn take_pwstr(p: PWSTR) -> String {
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

fn scan_apps() -> Vec<AppEntry> {
    let mut out = Vec::new();
    let folder_path = util::wide("shell:AppsFolder");
    let Ok(folder) = (unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(folder_path.as_ptr()), None) }) else {
        return out;
    };
    let Ok(en) = (unsafe { folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) }) else { return out };
    let mut seen = HashSet::new();
    loop {
        let mut items: [Option<IShellItem>; 1] = [None];
        if unsafe { en.Next(&mut items, None) }.is_err() {
            break;
        }
        let Some(it) = items[0].take() else { break };
        let (Ok(name), Ok(parse)) = (unsafe { it.GetDisplayName(SIGDN_NORMALDISPLAY) }, unsafe { it.GetDisplayName(SIGDN_PARENTRELATIVEPARSING) }) else {
            continue;
        };
        let (name, mut id) = (take_pwstr(name), take_pwstr(parse));
        // Desktop apps appear as {KnownFolder}\path\app.exe: resolve to a real path.
        if id.len() > 38 && id.starts_with('{') {
            if let Some(close) = id.find('}') {
                let g = util::wide(&id[..=close]);
                if let Ok(guid) = unsafe { CLSIDFromString(PCWSTR(g.as_ptr())) } {
                    if let Ok(kp) = unsafe { SHGetKnownFolderPath(&guid, KNOWN_FOLDER_FLAG(0), None) } {
                        id = format!("{}{}", take_pwstr(kp), &id[close + 1..]);
                    }
                }
            }
        }
        let l = util::lower(&id);
        let junk = l.contains("uninstall") || [".url", ".chm", ".txt", ".html"].iter().any(|e| l.ends_with(e));
        if !junk && seen.insert(l.clone()) {
            let app_id = if id.contains('\\') { l } else { id.clone() };
            out.push(AppEntry { name, app_id, icon_path: id });
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}
