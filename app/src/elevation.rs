//! "Run as administrator" (Settings → General) and restarting Kinora with / without
//! administrator rights.
//!
//! * **Turning it on** registers the Task Scheduler task [`TASK_NAME`] (logon of the current
//!   user, `RunLevel` *HighestAvailable*, interactive token — the same principal as the
//!   cleaner's elevated task) through the task COM API of `kinora_startup::tasks` (no XML file
//!   an unelevated process could swap). From an unelevated Kinora this runs in the elevated
//!   helper `kinora.exe --admin-task on <user> [--replace <pid> --show settings]` (one UAC
//!   prompt); the helper can also start the new elevated Kinora, so "turn on and restart"
//!   costs one prompt. The task replaces the `HKCU\…\Run` entry while it exists.
//! * **Turning it off** deletes the task (elevated helper, or in-process when already
//!   elevated) and puts the Run entry back when "Start with Windows" is on.
//! * **Restarting** starts the new Kinora with `--replace <old pid>`: it waits for the old
//!   process to end before it takes the single-instance mutex, and the old one quits only
//!   after the new process was created (UAC declined → nothing happens). Elevated: one
//!   `ShellExecuteEx "runas"`; unelevated (from an elevated Kinora): `CreateProcessWithTokenW`
//!   with the token of the desktop shell (Explorer).
//! * While elevated, the single-instance objects get a DACL for the current user and a
//!   *Medium* integrity label ([`instance_sa`]), so normal launches still reach this Kinora.
//!
//! Settings: [`KEY`] is the toggle (what the user wants), [`STATE_KEY`] what is registered —
//! written only after the task was created / deleted, so a declined prompt or a failure puts
//! the toggle back.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{App, PromptButton, PromptLevel};
use kinora_shell_core::settings as store;
use kinora_shell_core::windows::core::{PCWSTR, PWSTR};
use kinora_shell_core::windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GENERIC_ALL, HANDLE, WAIT_OBJECT_0};
use kinora_shell_core::windows::Win32::Security::*;
use kinora_shell_core::windows::Win32::System::Threading::*;
use kinora_shell_core::windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_SHOWNORMAL};
use kinora_shell_core::{services, tr, util};
use kinora_startup::util::{quote_arg, run_elevated_self, Elevated};

/// Task Scheduler task that starts Kinora elevated at logon.
pub const TASK_NAME: &str = "Kinora (administrator)";
/// Toggle in Settings → General.
pub const KEY: &str = "general.runAsAdmin";
/// What is registered (set after the task was created / deleted). Never imported / exported.
pub const STATE_KEY: &str = "general.adminTask";
/// Elevated helper: `--admin-task on <user> [--replace <pid> [--show <id>]]` / `--admin-task off`.
pub const HELPER_ARG: &str = "--admin-task";
/// `--replace <pid>`: wait for that (old) Kinora to end before becoming the running instance.
pub const REPLACE_ARG: &str = "--replace";
/// `--show <id>`: open this tool after start (`settings` = Settings → General).
pub const SHOW_ARG: &str = "--show";

/// Helper exit codes.
const RC_OK: i32 = 0;
const RC_FAILED: i32 = 1;
const RC_RELAUNCH_FAILED: i32 = 2;
const RC_NOT_ELEVATED: i32 = 5;

/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: no such task.
const HR_NOT_FOUND: i32 = 0x8007_0002u32 as i32;

/// How long a `--replace` start waits for the old Kinora to quit.
const REPLACE_WAIT: Duration = Duration::from_secs(30);

// ---- pure parts (unit-tested) ----------------------------------------------------------------

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// Task Scheduler XML of [`TASK_NAME`]: at logon of `user` (`DOMAIN\name`), highest available
/// rights with the interactive token (no UAC prompt at logon), `exe --startup`, no time limit,
/// normal priority, also on battery.
pub fn task_xml(user: &str, exe: &str, workdir: &str) -> String {
    let user = xml_escape(user);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Author>Kinora</Author><Description>Starts Kinora as administrator when you sign in (Kinora Settings, General, Run as administrator).</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId><Delay>PT5S</Delay></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>false</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>--startup</Arguments><WorkingDirectory>{}</WorkingDirectory></Exec></Actions>
</Task>
"#,
        xml_escape(exe),
        xml_escape(workdir)
    )
}

/// Arguments of the elevated helper.
pub fn helper_args(on: bool, user: &str, replace: Option<u32>, show: Option<&str>) -> String {
    if !on {
        return format!("{HELPER_ARG} off");
    }
    let mut a = format!("{HELPER_ARG} on {}", quote_arg(user));
    if let Some(pid) = replace {
        a.push_str(&relaunch_tail(pid, show));
    }
    a
}

/// Arguments of a restarted Kinora (`--replace <pid> [--show <id>]`).
pub fn relaunch_args(pid: u32, show: Option<&str>) -> String {
    relaunch_tail(pid, show).trim_start().to_owned()
}

fn relaunch_tail(pid: u32, show: Option<&str>) -> String {
    let mut a = format!(" {REPLACE_ARG} {pid}");
    if let Some(s) = show.filter(|s| is_show_id(s)) {
        a.push_str(&format!(" {SHOW_ARG} {s}"));
    }
    a
}

/// Tool ids accepted by `--show` (plain ids only, nothing that could be a path or a switch).
fn is_show_id(s: &str) -> bool {
    s.len() <= 40
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// What a normal launch asked for (after the one-shot helpers were dispatched).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Launch {
    /// `--startup` (started by Windows: stay hidden).
    pub startup: bool,
    /// `--replace <pid>`.
    pub replace: Option<u32>,
    /// `--show <id>`.
    pub show: Option<String>,
    /// First positional argument (a project folder or PDF).
    pub open_path: Option<String>,
}

/// Parse the arguments of a normal launch (`args` without the program name). The values of
/// `--replace` / `--show` are never taken for the project path.
pub fn parse_launch(args: &[String]) -> Launch {
    let mut l = Launch::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--startup" => l.startup = true,
            REPLACE_ARG => {
                l.replace = args.get(i + 1).and_then(|p| p.parse::<u32>().ok()).filter(|&p| p != 0);
                i += 1;
            }
            SHOW_ARG => {
                l.show = args.get(i + 1).filter(|s| is_show_id(s)).cloned();
                i += 1;
            }
            _ if !a.starts_with("--") && l.open_path.is_none() => l.open_path = Some(a.to_owned()),
            _ => {}
        }
        i += 1;
    }
    l
}

/// Parsed helper command line (`args` with the program name first).
#[derive(Debug, PartialEq, Eq)]
enum HelperCmd {
    On { user: String, replace: Option<u32>, show: Option<String> },
    Off,
}

fn parse_helper(args: &[String]) -> Option<Option<HelperCmd>> {
    if args.get(1).map(String::as_str) != Some(HELPER_ARG) {
        return None;
    }
    let rest = &args[2.min(args.len())..];
    Some(match rest.first().map(String::as_str) {
        Some("off") => Some(HelperCmd::Off),
        Some("on") => {
            let user = rest.get(1).cloned().unwrap_or_default();
            let l = parse_launch(&rest[2.min(rest.len())..]);
            if user.trim().is_empty() || user.starts_with("--") {
                None
            } else {
                Some(HelperCmd::On { user, replace: l.replace, show: l.show })
            }
        }
        _ => None,
    })
}

// ---- system parts ----------------------------------------------------------------------------

/// Does this Kinora run elevated?
pub fn elevated() -> bool {
    static CACHE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    })
}

/// `DOMAIN\user` of the signed-in user (from the unelevated side, so an over-the-shoulder UAC
/// prompt with another account still registers the task for this user).
pub fn current_user() -> String {
    let name = std::env::var("USERNAME").unwrap_or_default();
    if name.is_empty() {
        return String::new();
    }
    match std::env::var("USERDOMAIN") {
        Ok(d) if !d.is_empty() => format!("{d}\\{name}"),
        _ => name,
    }
}

fn self_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kinora.exe"))
}

fn task_path() -> String {
    format!("\\{TASK_NAME}")
}

/// Register the task (COM; must run elevated, COM initialised on the thread).
fn register_task(user: &str) -> Result<(), i32> {
    let exe = self_exe();
    let dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let xml = task_xml(user, &exe.to_string_lossy(), &dir.to_string_lossy());
    let r = kinora_startup::tasks::register_xml(&task_path(), &xml);
    util::log(format!("admin task: register for {user}: {r:?}"));
    r
}

/// Delete the task (true also when it did not exist).
fn remove_task() -> Result<(), i32> {
    let r = match kinora_startup::tasks::delete(&task_path()) {
        Err(HR_NOT_FOUND) => Ok(()),
        r => r,
    };
    util::log(format!("admin task: delete: {r:?}"));
    r
}

/// Is the task registered? `None` when that cannot be told (e.g. access denied).
fn task_exists() -> Option<(bool, String)> {
    match kinora_startup::tasks::xml(&task_path()) {
        Ok(x) => Some((true, x)),
        Err(HR_NOT_FOUND) => Some((false, String::new())),
        Err(_) => None,
    }
}

/// Body of `kinora.exe --admin-task …` (elevated). `None`: not our arguments.
pub fn cli(args: &[String]) -> Option<i32> {
    let cmd = parse_helper(args)?;
    let Some(cmd) = cmd else { return Some(RC_FAILED) };
    if !elevated() {
        return Some(RC_NOT_ELEVATED);
    }
    let co = kinora_startup::util::com_init();
    let rc = match cmd {
        HelperCmd::Off => {
            if remove_task().is_ok() {
                RC_OK
            } else {
                RC_FAILED
            }
        }
        HelperCmd::On { user, replace, show } => {
            if register_task(&user).is_err() {
                RC_FAILED
            } else if let Some(pid) = replace {
                // Start the elevated Kinora now; it waits for `pid` (the unelevated one) to quit.
                let mut c = std::process::Command::new(self_exe());
                c.args(relaunch_args(pid, show.as_deref()).split(' '));
                match c.spawn() {
                    Ok(_) => RC_OK,
                    Err(e) => {
                        util::log(format!("admin task: could not start the elevated Kinora: {e}"));
                        RC_RELAUNCH_FAILED
                    }
                }
            } else {
                RC_OK
            }
        }
    };
    if co {
        unsafe { kinora_shell_core::windows::Win32::System::Com::CoUninitialize() };
    }
    Some(rc)
}

/// `--replace <pid>`: wait (bounded) until that process ended. Only waits, never ends it.
/// False when the process could not be opened (gone already, or an elevated process seen
/// from an unelevated one).
pub fn wait_for_exit(pid: u32, timeout: Duration) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return false };
        let r = WaitForSingleObject(h, timeout.as_millis().min(u32::MAX as u128) as u32);
        if r != WAIT_OBJECT_0 {
            util::log(format!("replace: Kinora {pid} did not quit in time"));
        }
        let _ = CloseHandle(h);
        true
    }
}

/// `--replace`: wait for the old Kinora, then become the running instance (retries while
/// Windows releases the old mutex; the whole wait when the old process could not be watched).
/// False: another Kinora still runs.
pub fn acquire_after(pid: u32) -> bool {
    let waited = wait_for_exit(pid, REPLACE_WAIT);
    let limit = if waited { Duration::from_secs(3) } else { REPLACE_WAIT };
    let t0 = Instant::now();
    loop {
        if crate::instance::acquire() {
            return true;
        }
        if t0.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Outcome of an operation that may show a UAC prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    Done,
    /// The task changed but the new Kinora could not be started.
    DoneNoRestart,
    Declined,
    Failed,
}

/// Start this exe elevated (`runas`, visible) with `args`. Ok once the process exists.
fn spawn_runas(args: &str) -> Outcome {
    let exe = self_exe();
    let (file, params, verb) = (util::wide(&exe.to_string_lossy()), util::wide(args), util::wide("runas"));
    let dir = util::wide(&exe.parent().map(|p| p.display().to_string()).unwrap_or_default());
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        lpDirectory: PCWSTR(dir.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        return if e.code() == ERROR_CANCELLED.to_hresult() { Outcome::Declined } else { Outcome::Failed };
    }
    if sei.hProcess.is_invalid() {
        return Outcome::Failed;
    }
    unsafe {
        let _ = CloseHandle(sei.hProcess);
    }
    Outcome::Done
}

/// Start `exe args` with the desktop shell's (Explorer's) token, i.e. without administrator
/// rights, from an elevated process. False when it could not (no shell, Secondary Logon
/// service off…).
fn spawn_unelevated(args: &str) -> bool {
    let exe = self_exe();
    let dir = exe.parent().map(|p| p.display().to_string()).unwrap_or_default();
    unsafe {
        let shell = GetShellWindow();
        if shell.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(proc_) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut tok = HANDLE::default();
        let opened = OpenProcessToken(proc_, TOKEN_DUPLICATE, &mut tok).is_ok();
        let _ = CloseHandle(proc_);
        if !opened {
            return false;
        }
        let mut prim = HANDLE::default();
        let dup = DuplicateTokenEx(
            tok,
            TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_DUPLICATE | TOKEN_ADJUST_DEFAULT | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut prim,
        )
        .is_ok();
        let _ = CloseHandle(tok);
        if !dup {
            return false;
        }
        let mut cmd = util::wide(&format!("\"{}\" {args}", exe.display()));
        let wdir = util::wide(&dir);
        let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
        let mut pi = PROCESS_INFORMATION::default();
        let r = CreateProcessWithTokenW(
            prim,
            CREATE_PROCESS_LOGON_FLAGS(0),
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR(wdir.as_ptr()),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(prim);
        match r {
            Ok(()) => {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
                true
            }
            Err(e) => {
                util::log(format!("restart: could not start Kinora without administrator rights: {e}"));
                false
            }
        }
    }
}

/// Create / delete the task (worker thread). In-process when elevated, else through the
/// elevated helper (one UAC prompt). `replace`: the helper also starts the elevated Kinora.
fn apply_task(on: bool, replace: Option<u32>) -> Outcome {
    if elevated() {
        let co = kinora_startup::util::com_init();
        let r = if on { register_task(&current_user()) } else { remove_task() };
        if co {
            unsafe { kinora_shell_core::windows::Win32::System::Com::CoUninitialize() };
        }
        return if r.is_ok() { Outcome::Done } else { Outcome::Failed };
    }
    let user = current_user();
    if on && user.is_empty() {
        return Outcome::Failed;
    }
    match run_elevated_self(&helper_args(on, &user, replace, Some("settings")), Duration::from_secs(120)) {
        Elevated::Exit(0) => Outcome::Done,
        Elevated::Exit(2) => Outcome::DoneNoRestart,
        Elevated::Declined => Outcome::Declined,
        r => {
            util::log(format!("admin task helper: {r:?}"));
            Outcome::Failed
        }
    }
}

/// Run `work` on a new thread (COM STA for the shell calls) and `done` on the GPUI thread.
fn in_background<T: Send + 'static>(cx: &mut App, work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(T, &mut App) + 'static) {
    let (tx, rx) = futures::channel::oneshot::channel();
    let spawned = std::thread::Builder::new().name("kinora-elevation".into()).spawn(move || {
        let co = kinora_startup::util::com_init();
        let _ = tx.send(work());
        if co {
            unsafe { kinora_shell_core::windows::Win32::System::Com::CoUninitialize() };
        }
    });
    if spawned.is_err() {
        util::log("elevation: could not start a worker thread");
        BUSY.store(false, Ordering::SeqCst);
        return;
    }
    cx.spawn(async move |cx| {
        if let Ok(r) = rx.await {
            let _ = cx.update(|cx| done(r, cx));
        }
    })
    .detach();
}

// ---- GPUI side -------------------------------------------------------------------------------

/// A task change or restart is in progress (toggles in the meantime are put back).
static BUSY: AtomicBool = AtomicBool::new(false);

/// Restart Kinora as administrator (one UAC prompt); the current Kinora quits only after the
/// elevated one started. `show`: tool to open in the new Kinora (`"settings"`, `"game"`…).
pub fn restart_elevated(show: Option<&str>, cx: &mut App) {
    if elevated() || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let args = relaunch_args(std::process::id(), show);
    in_background(cx, move || spawn_runas(&args), |r, cx| {
        BUSY.store(false, Ordering::SeqCst);
        match r {
            Outcome::Done | Outcome::DoneNoRestart => crate::quit_app(cx),
            Outcome::Declined => services::notify(&tr("Kinora keeps running"), &tr("Windows did not get permission, so Kinora still runs without administrator rights.")),
            Outcome::Failed => services::notify_important(&tr("Kinora could not restart as administrator"), &tr("Kinora keeps running as it is.")),
        }
    });
}

/// Restart Kinora without administrator rights (from an elevated Kinora).
pub fn restart_normal(show: Option<&str>, cx: &mut App) {
    if !elevated() || BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    let args = relaunch_args(std::process::id(), show);
    in_background(cx, move || spawn_unelevated(&args), |ok, cx| {
        BUSY.store(false, Ordering::SeqCst);
        if ok {
            crate::quit_app(cx);
        } else {
            services::notify_important(&tr("Kinora could not restart by itself"), &tr("Quit Kinora and start it again."));
        }
    });
}

/// Is the elevated logon task in use (replaces the Run entry)?
pub fn task_on() -> bool {
    store::get_bool(STATE_KEY, false)
}

/// At startup: the toggle shows what is registered (no prompt because of an imported or
/// stale value), then a background check that the task still exists (adopted / dropped, and
/// re-pointed at this exe when elevated).
pub fn sync_at_startup(cx: &mut App) {
    if store::get_bool(KEY, false) != task_on() {
        store::set_bool(KEY, task_on());
    }
    in_background(
        cx,
        || {
            let state = task_exists();
            if let Some((true, xml)) = &state {
                let exe = xml_escape(&self_exe().to_string_lossy());
                if elevated() && !xml.contains(&format!("<Command>{exe}</Command>")) {
                    let _ = register_task(&current_user());
                }
            }
            state.map(|s| s.0)
        },
        |exists, _cx| {
            let Some(exists) = exists else { return };
            if exists != task_on() && !BUSY.load(Ordering::SeqCst) {
                util::log(format!("admin task: registered = {exists}, settings said {}", task_on()));
                store::set_bool(STATE_KEY, exists);
                store::set_bool(KEY, exists);
                crate::instance::set_autostart(!exists && store::get_bool("general.startup", false));
            }
        },
    );
}

/// The toggle changed (GPUI thread).
pub fn toggled(cx: &mut App) {
    let want = store::get_bool(KEY, false);
    // While busy, the end of the current operation puts the toggle back ([`finish`]).
    if want == task_on() || BUSY.load(Ordering::SeqCst) {
        return;
    }
    BUSY.store(true, Ordering::SeqCst);
    if want && !elevated() {
        let answers = [PromptButton::ok(tr("Turn on and restart Kinora")), PromptButton::new(tr("Turn on")), PromptButton::cancel(tr("Cancel"))];
        let asked = crate::settings_ui::ask(
            cx,
            PromptLevel::Info,
            &tr("Run Kinora as administrator?"),
            &tr("Kinora creates a Task Scheduler task that starts it as administrator when you sign in, instead of the normal startup entry. Windows asks for permission once now.\n\nWhile Kinora runs as administrator, Windows does not let you drag files from normal apps into Kinora windows."),
            &answers,
            |answer, cx| match answer {
                Some(0) => apply(true, true, cx),
                Some(1) => apply(true, false, cx),
                _ => finish(cx),
            },
        );
        if !asked {
            apply(true, false, cx);
        }
    } else {
        apply(want, false, cx);
    }
}

fn apply(on: bool, restart: bool, cx: &mut App) {
    let replace = restart.then(std::process::id);
    in_background(cx, move || apply_task(on, replace), move |r, cx| {
        match r {
            Outcome::Done | Outcome::DoneNoRestart => {
                store::set_bool(STATE_KEY, on);
                crate::instance::set_autostart(!on && store::get_bool("general.startup", false));
                store::save();
            }
            Outcome::Declined | Outcome::Failed => {}
        }
        finish(cx);
        match (r, on) {
            (Outcome::Done, true) if restart => crate::quit_app(cx),
            (Outcome::Done | Outcome::DoneNoRestart, true) => {
                let text = if elevated() {
                    tr("Kinora starts as administrator when you sign in.")
                } else if r == Outcome::DoneNoRestart {
                    tr("Kinora could not restart by itself. Use Restart as administrator in Settings.")
                } else {
                    tr("Kinora starts as administrator the next time you sign in. To switch now, use Restart as administrator.")
                };
                services::notify(&tr("Run as administrator is on"), &text);
            }
            (Outcome::Done | Outcome::DoneNoRestart, false) => {
                if elevated() {
                    ask_restart_normal(cx);
                } else {
                    services::notify(&tr("Run as administrator is off"), &tr("Kinora starts without administrator rights from now on."));
                }
            }
            (Outcome::Declined, _) => services::notify(
                &tr(if on { "Run as administrator stays off" } else { "Run as administrator stays on" }),
                &tr("Windows did not get permission, so nothing was changed."),
            ),
            (Outcome::Failed, _) => services::notify_important(
                &tr(if on { "The administrator task could not be created" } else { "The administrator task could not be removed" }),
                &tr("Nothing was changed. Details are in shell.log in the data folder."),
            ),
        }
    });
}

/// Operation over: the toggle shows what is registered.
fn finish(_cx: &mut App) {
    BUSY.store(false, Ordering::SeqCst);
    if store::get_bool(KEY, false) != task_on() {
        store::set_bool(KEY, task_on());
    }
}

fn ask_restart_normal(cx: &mut App) {
    let answers = [PromptButton::ok(tr("Restart now")), PromptButton::cancel(tr("Later"))];
    let asked = crate::settings_ui::ask(
        cx,
        PromptLevel::Info,
        &tr("Restart Kinora without administrator rights?"),
        &tr("Run as administrator is off. This Kinora keeps administrator rights until it restarts."),
        &answers,
        |answer, cx| {
            if answer == Some(0) {
                restart_normal(Some("settings"), cx);
            }
        },
    );
    if !asked {
        services::notify(&tr("Run as administrator is off"), &tr("Kinora keeps administrator rights until it restarts."));
    }
}

// ---- single-instance objects while elevated ---------------------------------------------------

/// Security attributes for named objects a normal (unelevated) launch must open while this
/// Kinora runs elevated: full access for SYSTEM, Administrators and the current user, and a
/// *Medium* integrity label (no-write-up). Without it, an elevated Kinora's default DACL
/// (Administrators + SYSTEM) and *High* label lock normal launches out.
pub struct SharedSa {
    sa: SECURITY_ATTRIBUTES,
    _sd: Box<SECURITY_DESCRIPTOR>,
    _dacl: Box<[u32; 256]>,
    _sacl: Box<[u32; 64]>,
    _sids: Vec<Box<[u8; 68]>>,
}

// The raw pointers only point into the boxes owned by the same value.
unsafe impl Send for SharedSa {}
unsafe impl Sync for SharedSa {}

impl SharedSa {
    /// Pointer for `CreateMutexW` / `CreateEventW` (valid while `self` lives).
    pub fn as_ptr(&self) -> *const SECURITY_ATTRIBUTES {
        &self.sa
    }
}

fn well_known(kind: WELL_KNOWN_SID_TYPE) -> Option<Box<[u8; 68]>> {
    let mut b = Box::new([0u8; 68]);
    let mut n = 68u32;
    unsafe { CreateWellKnownSid(kind, None, Some(PSID(b.as_mut_ptr() as *mut _)), &mut n) }.ok()?;
    Some(b)
}

fn user_sid() -> Option<Box<[u8; 68]>> {
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let mut buf = vec![0u64; 64]; // 512 bytes, aligned for TOKEN_USER
        let mut n = 0u32;
        let r = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), 512, &mut n);
        let _ = CloseHandle(tok);
        r.ok()?;
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut b = Box::new([0u8; 68]);
        CopySid(68, PSID(b.as_mut_ptr() as *mut _), tu.User.Sid).ok()?;
        Some(b)
    }
}

fn build_sa() -> Option<SharedSa> {
    let sids = vec![well_known(WinLocalSystemSid)?, well_known(WinBuiltinAdministratorsSid)?, user_sid()?, well_known(WinMediumLabelSid)?];
    let mut dacl = Box::new([0u32; 256]);
    let mut sacl = Box::new([0u32; 64]);
    let mut sd = Box::new(SECURITY_DESCRIPTOR::default());
    unsafe {
        let pdacl = dacl.as_mut_ptr() as *mut ACL;
        InitializeAcl(pdacl, 1024, ACL_REVISION).ok()?;
        for s in &sids[..3] {
            AddAccessAllowedAce(pdacl, ACL_REVISION, GENERIC_ALL.0, PSID(s.as_ptr() as *mut _)).ok()?;
        }
        let psacl = sacl.as_mut_ptr() as *mut ACL;
        InitializeAcl(psacl, 256, ACL_REVISION).ok()?;
        // SYSTEM_MANDATORY_LABEL_NO_WRITE_UP = 1
        AddMandatoryAce(psacl, ACL_REVISION, ACE_FLAGS(0), 1, PSID(sids[3].as_ptr() as *mut _)).ok()?;
        let psd = PSECURITY_DESCRIPTOR(&mut *sd as *mut SECURITY_DESCRIPTOR as *mut _);
        // SECURITY_DESCRIPTOR_REVISION = 1
        InitializeSecurityDescriptor(psd, 1).ok()?;
        SetSecurityDescriptorDacl(psd, true, Some(pdacl), false).ok()?;
        SetSecurityDescriptorSacl(psd, true, Some(psacl), false).ok()?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: psd.0, bInheritHandle: false.into() };
        Some(SharedSa { sa, _sd: sd, _dacl: dacl, _sacl: sacl, _sids: sids })
    }
}

/// Security attributes for the single-instance mutex / wake event: `Some` only while elevated
/// (unelevated, the defaults already let other normal launches in). Built once.
pub fn instance_sa() -> Option<&'static SharedSa> {
    static SA: std::sync::OnceLock<Option<SharedSa>> = std::sync::OnceLock::new();
    if !elevated() {
        return None;
    }
    SA.get_or_init(|| {
        let sa = build_sa();
        if sa.is_none() {
            util::log("instance: could not build the shared security descriptor");
        }
        sa
    })
    .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn task_xml_is_elevated_logon_task_for_the_user() {
        let x = task_xml(r"PC\Sami & Co", r"C:\Program Files\Kinora\kinora.exe", r"C:\Program Files\Kinora");
        assert!(x.contains("<RunLevel>HighestAvailable</RunLevel>"));
        assert!(x.contains("<LogonType>InteractiveToken</LogonType>"));
        assert!(x.contains(r"<LogonTrigger><Enabled>true</Enabled><UserId>PC\Sami &amp; Co</UserId>"));
        assert!(x.contains(r#"<Principal id="Author"><UserId>PC\Sami &amp; Co</UserId>"#));
        assert!(x.contains(r"<Command>C:\Program Files\Kinora\kinora.exe</Command><Arguments>--startup</Arguments>"));
        assert!(x.contains(r"<WorkingDirectory>C:\Program Files\Kinora</WorkingDirectory>"));
        // no 72-hour default limit, normal priority (not the default 7 = below normal), battery ok
        assert!(x.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(x.contains("<Priority>4</Priority>"));
        assert!(x.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(x.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
        assert!(!x.contains("Sami & Co"));
    }

    #[test]
    fn helper_and_relaunch_args() {
        assert_eq!(helper_args(false, "PC\\x", Some(5), None), "--admin-task off");
        assert_eq!(helper_args(true, r"PC\Sami", None, Some("settings")), r"--admin-task on PC\Sami");
        assert_eq!(helper_args(true, r"PC\Sami Adel", Some(42), Some("settings")), r#"--admin-task on "PC\Sami Adel" --replace 42 --show settings"#);
        assert_eq!(relaunch_args(42, None), "--replace 42");
        assert_eq!(relaunch_args(42, Some("game")), "--replace 42 --show game");
        // nothing that could become a path or another switch
        assert_eq!(relaunch_args(42, Some("..\\x y")), "--replace 42");
        assert_eq!(relaunch_args(42, Some("--quit")), "--replace 42");
    }

    #[test]
    fn helper_parses_what_helper_args_builds() {
        let build = |s: &str| -> Vec<String> {
            // minimal MSVC-style split for the strings above (quotes, no escapes)
            let mut out = vec!["kinora.exe".to_string()];
            let mut cur = String::new();
            let mut q = false;
            for c in s.chars() {
                match c {
                    '"' => q = !q,
                    ' ' if !q => {
                        if !cur.is_empty() {
                            out.push(std::mem::take(&mut cur));
                        }
                    }
                    c => cur.push(c),
                }
            }
            if !cur.is_empty() {
                out.push(cur);
            }
            out
        };
        assert_eq!(parse_helper(&build(&helper_args(false, "", None, None))), Some(Some(HelperCmd::Off)));
        assert_eq!(
            parse_helper(&build(&helper_args(true, r"PC\Sami Adel", Some(42), Some("settings")))),
            Some(Some(HelperCmd::On { user: r"PC\Sami Adel".into(), replace: Some(42), show: Some("settings".into()) }))
        );
        assert_eq!(
            parse_helper(&build(&helper_args(true, r"PC\Sami", None, None))),
            Some(Some(HelperCmd::On { user: r"PC\Sami".into(), replace: None, show: None }))
        );
        // malformed → handled (exit code), but never a task for "nobody"
        assert_eq!(parse_helper(&v(&["kinora.exe", "--admin-task", "on"])), Some(None));
        assert_eq!(parse_helper(&v(&["kinora.exe", "--admin-task", "on", "--replace", "3"])), Some(None));
        assert_eq!(parse_helper(&v(&["kinora.exe", "--admin-task"])), Some(None));
        assert_eq!(parse_helper(&v(&["kinora.exe", "--startup"])), None);
        assert_eq!(parse_helper(&v(&["kinora.exe"])), None);
    }

    #[test]
    fn launch_args_never_take_switch_values_as_the_path() {
        let l = parse_launch(&v(&["--replace", "1234", "--show", "game"]));
        assert_eq!(l, Launch { startup: false, replace: Some(1234), show: Some("game".into()), open_path: None });
        let l = parse_launch(&v(&["--startup"]));
        assert!(l.startup && l.replace.is_none() && l.open_path.is_none());
        let l = parse_launch(&v(&[r"C:\Videos\rec 1", "--replace", "7"]));
        assert_eq!(l.open_path.as_deref(), Some(r"C:\Videos\rec 1"));
        assert_eq!(l.replace, Some(7));
        let l = parse_launch(&v(&["--replace", "x", "--show", "..\\evil"]));
        assert_eq!(l.replace, None);
        assert_eq!(l.show, None);
        assert_eq!(l.open_path, None);
        assert_eq!(parse_launch(&v(&["--replace", "0"])).replace, None);
        assert_eq!(parse_launch(&v(&["--replace"])).replace, None);
    }

    #[test]
    fn shared_sa_builds() {
        // Builds the descriptor only (no named object is created).
        let sa = build_sa().expect("security descriptor");
        assert!(!sa.as_ptr().is_null());
    }
}
