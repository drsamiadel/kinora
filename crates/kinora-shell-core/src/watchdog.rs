//! Watchdog: a tiny second copy of the exe (`kinora.exe --watchdog <pid>`, idle priority, no
//! window) waits for the main process. If it ends without a clean shutdown (crash, killed from
//! Task Manager…) the watchdog puts Windows back using the restore entries modules
//! registered with [`set_restore`].
//!
//! * The app calls [`start`] once at startup (it is **not** automatic, so examples/tests never
//!   spawn copies of themselves) and dispatches `--watchdog <pid>` to [`watchdog_main`].
//! * The runtime calls [`clean_exit`] after every module stopped cleanly.
//! * A module that changes a system setting calls [`set_restore`] **before** changing it and
//!   [`clear_restore`] in `stop()` after undoing it. Entries are written to `shell.json`
//!   (`"watchdog.restore"`) immediately, so they survive a crash.

use std::sync::atomic::{AtomicIsize, Ordering};

use serde_json::{json, Map, Value};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Com::CLSIDFromString;
use windows::Win32::System::Power::PowerSetActiveScheme;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, ANIMATIONINFO, SPIF_SENDCHANGE, SPI_SETANIMATION, SPI_SETWINARRANGING,
};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;

use crate::{settings, shell, util};

/// Command-line switch that runs [`watchdog_main`].
pub const ARG: &str = "--watchdog";
/// Settings key holding the restore entries (object: id → entry).
pub const KEY: &str = "watchdog.restore";

static CLEAN_EVENT: AtomicIsize = AtomicIsize::new(0);

fn event_name(pid: u32) -> String {
    format!("Local\\Kinora.CleanExit.{pid}")
}

/// Something to put back if Kinora dies.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restore {
    /// Re-activate this power scheme (GUID string, braces optional).
    PowerScheme(String),
    /// Restore the minimize/restore animation from the user's registry preference.
    MinAnimate,
    /// Restore window arrangement (Snap / Aero Shake) from the user's registry preference.
    WindowArrangement,
    /// Set a process priority class back, if `pid` still runs `exe` (lower-case path).
    Priority {
        /// Process id.
        pid: u32,
        /// Lower-case exe path that must match (guards against pid reuse).
        exe: String,
        /// Priority class to set (`NORMAL_PRIORITY_CLASS` = 0x20).
        class: u32,
    },
    /// Run a command (e.g. `kinora.exe --restore-tweaks`) to undo something complex.
    Command {
        /// Program.
        exe: String,
        /// Arguments.
        args: String,
    },
}

impl Restore {
    /// JSON form stored in `shell.json`.
    pub fn to_json(&self) -> Value {
        match self {
            Restore::PowerScheme(g) => json!({ "kind": "powerScheme", "guid": g }),
            Restore::MinAnimate => json!({ "kind": "minAnimate" }),
            Restore::WindowArrangement => json!({ "kind": "windowArrangement" }),
            Restore::Priority { pid, exe, class } => json!({ "kind": "priority", "pid": pid, "exe": exe, "class": class }),
            Restore::Command { exe, args } => json!({ "kind": "command", "exe": exe, "args": args }),
        }
    }
    /// Parse the JSON form.
    pub fn from_json(v: &Value) -> Option<Restore> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let n = |k: &str| v.get(k).and_then(Value::as_u64).map(|x| x as u32);
        Some(match v.get("kind")?.as_str()? {
            "powerScheme" => Restore::PowerScheme(s("guid")?),
            "minAnimate" => Restore::MinAnimate,
            "windowArrangement" => Restore::WindowArrangement,
            "priority" => Restore::Priority { pid: n("pid")?, exe: s("exe")?, class: n("class")? },
            "command" => Restore::Command { exe: s("exe")?, args: s("args").unwrap_or_default() },
            _ => return None,
        })
    }
}

fn entries() -> Map<String, Value> {
    settings::get_value(KEY).and_then(|v| v.as_object().cloned()).unwrap_or_default()
}

/// Register (or replace) restore entry `id` (e.g. `"game.power"`) and save at once.
pub fn set_restore(id: &str, r: Restore) {
    let mut m = entries();
    m.insert(id.to_owned(), r.to_json());
    settings::set_value(KEY, Value::Object(m));
    settings::save();
}

/// Remove restore entry `id` (the module undid the change itself) and save at once.
pub fn clear_restore(id: &str) {
    let mut m = entries();
    if m.remove(id).is_some() {
        if m.is_empty() {
            settings::remove(KEY);
        } else {
            settings::set_value(KEY, Value::Object(m));
        }
        settings::save();
    }
}

/// Spawn the watchdog process for this process. Call once from the app at startup.
pub fn start() -> bool {
    let pid = std::process::id();
    let name = util::wide(&event_name(pid));
    let Ok(ev) = (unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }) else { return false };
    unsafe {
        let _ = ResetEvent(ev);
    }
    CLEAN_EVENT.store(ev.0 as isize, Ordering::SeqCst);
    let Ok(exe) = std::env::current_exe() else { return false };
    let mut cmd = util::wide(&format!("\"{}\" {ARG} {pid}", exe.display()));
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    let ok = unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            IDLE_PRIORITY_CLASS | CREATE_NO_WINDOW,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        )
    }
    .is_ok();
    if ok {
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
    } else {
        util::log("watchdog: could not start");
    }
    ok
}

/// Tell the watchdog this exit is clean (runtime calls it after stopping every module).
pub fn clean_exit() {
    let ev = CLEAN_EVENT.load(Ordering::SeqCst);
    if ev != 0 {
        unsafe {
            let _ = SetEvent(HANDLE(ev as *mut _));
        }
    }
}

/// Body of the watchdog process: wait for `pid`; restore Windows unless it exited cleanly.
/// Returns the process exit code.
pub fn watchdog_main(pid: u32) -> i32 {
    unsafe {
        let Ok(proc_) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else { return 1 };
        let name = util::wide(&event_name(pid));
        let clean = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())).ok();
        WaitForSingleObject(proc_, INFINITE);
        let ok = clean.map(|c| WaitForSingleObject(c, 0) == WAIT_OBJECT_0).unwrap_or(false);
        if !ok {
            restore_windows();
        }
        if let Some(c) = clean {
            let _ = CloseHandle(c);
        }
        let _ = CloseHandle(proc_);
    }
    0
}

fn power_scheme(g: &str) {
    let g = g.trim().trim_start_matches('{').trim_end_matches('}');
    if g.len() < 36 {
        return;
    }
    let w = util::wide(&format!("{{{}}}", &g[..36]));
    if let Ok(guid) = unsafe { CLSIDFromString(PCWSTR(w.as_ptr())) } {
        unsafe {
            let _ = PowerSetActiveScheme(None, Some(&guid));
        }
    }
}

fn reg_int(key: &str, name: &str, def: i32) -> i32 {
    util::reg_string(HKEY_CURRENT_USER, key, name).and_then(|s| s.trim().parse().ok()).unwrap_or(def)
}

/// Apply one restore entry now.
pub fn apply(r: &Restore) {
    match r {
        Restore::PowerScheme(g) => power_scheme(g),
        Restore::MinAnimate => {
            let mut ai = ANIMATIONINFO {
                cbSize: std::mem::size_of::<ANIMATIONINFO>() as u32,
                iMinAnimate: reg_int(r"Control Panel\Desktop\WindowMetrics", "MinAnimate", 1),
            };
            unsafe {
                let _ = SystemParametersInfoW(SPI_SETANIMATION, ai.cbSize, Some(&mut ai as *mut _ as *mut _), SPIF_SENDCHANGE);
            }
        }
        Restore::WindowArrangement => {
            let on = reg_int(r"Control Panel\Desktop", "WindowArrangementActive", 1) != 0;
            unsafe {
                let _ = SystemParametersInfoW(SPI_SETWINARRANGING, on as u32, None, SPIF_SENDCHANGE);
            }
        }
        Restore::Priority { pid, exe, class } => {
            if util::lower(&shell::exe_of(*pid)) == util::lower(exe) {
                unsafe {
                    if let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION, false, *pid) {
                        let _ = SetPriorityClass(h, PROCESS_CREATION_FLAGS(*class));
                        let _ = CloseHandle(h);
                    }
                }
            }
        }
        Restore::Command { exe, args } => {
            util::open(exe, args, false);
        }
    }
}

/// Restore everything registered in `shell.json`, then remove the entries from the file.
pub fn restore_windows() {
    let mut map = settings::read_file();
    let mut n = 0;
    if let Some(Value::Object(m)) = map.get(KEY) {
        for (id, v) in m {
            match Restore::from_json(v) {
                Some(r) => {
                    apply(&r);
                    n += 1;
                }
                None => util::log(format!("watchdog: unknown restore entry {id}")),
            }
        }
    }
    // Legacy key written by the C++ Game Mode.
    if let Some(g) = map.get("game.restoreScheme").and_then(settings::value_str) {
        power_scheme(&g);
        n += 1;
    }
    if map.remove(KEY).is_some() {
        let _ = util::write_atomic(&settings::path(), settings::serialize(&map).as_bytes());
    }
    util::log(format!("watchdog: Kinora ended unexpectedly — {n} setting(s) restored"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_json_roundtrip() {
        for r in [
            Restore::PowerScheme("{381b4222-f694-41f0-9685-ff5bb260df2e}".into()),
            Restore::MinAnimate,
            Restore::WindowArrangement,
            Restore::Priority { pid: 42, exe: "c:\\games\\x.exe".into(), class: 0x20 },
            Restore::Command { exe: "kinora.exe".into(), args: "--restore-tweaks".into() },
        ] {
            assert_eq!(Restore::from_json(&r.to_json()), Some(r));
        }
        assert_eq!(Restore::from_json(&json!({ "kind": "nope" })), None);
    }
}
