//! Running an uninstaller and waiting for it — including the copies many uninstallers start
//! from `%TEMP%` before the original exits (NSIS `Au_.exe` / `Un_A.exe`, Inno `_iu*.tmp`) — and
//! removing Store apps through `PackageManager.RemovePackageAsync` (current user only).

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, STILL_ACTIVE, WAIT_OBJECT_0};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, OpenProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_DDEWAIT, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use kinora_shell_core::util::wide;

use crate::programs::{command_exe, Program};

/// How the wait ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// The uninstaller and every process it started exited. `exit` is the exit code of the
    /// process Kinora started (`None` when unknown). For launchers that hand over to a copy of
    /// themselves (NSIS, Inno) a 0 says nothing about the real result.
    Finished {
        /// Exit code of the started process.
        exit: Option<u32>,
    },
    /// The user declined the UAC prompt.
    Declined,
    /// It could not start.
    Failed(String),
    /// The user stopped waiting.
    Stopped {
        /// An uninstaller process was still running at that moment.
        running: bool,
    },
}

/// The command to run for a program: `(exe, args)`. MSI products always use `msiexec /X{code}`.
pub fn uninstall_command(p: &Program, quiet: bool) -> Option<(String, String)> {
    let cmd = if quiet && !p.quiet.is_empty() { &p.quiet } else { &p.uninstall };
    if cmd.is_empty() {
        return None;
    }
    if p.msi && !quiet {
        let code = p.key.rsplit('\\').next().unwrap_or("");
        return Some(("msiexec.exe".into(), format!("/X{code}")));
    }
    let (exe, args) = command_exe(cmd);
    Some((exe.to_string_lossy().into_owned(), args))
}

/// A process Kinora waits for. `h` is `None` when it could not be opened (an elevated process
/// seen from a non-elevated Kinora): it is then alive while its id is in the process list.
struct Tracked {
    h: Option<HANDLE>,
    pid: u32,
}

/// `(pid, parent pid, exe file name)` of every process.
fn snapshot() -> Vec<(u32, u32, String)> {
    let mut v = Vec::new();
    unsafe {
        let Ok(s) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return v };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        if Process32FirstW(s, &mut e).is_ok() {
            loop {
                let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
                v.push((e.th32ProcessID, e.th32ParentProcessID, String::from_utf16_lossy(&e.szExeFile[..n])));
                if Process32NextW(s, &mut e).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(s);
    }
    v
}

/// File names of the copies uninstallers run from `%TEMP%` (or hand over to) before the original
/// exits: NSIS `Au_.exe` / `Un_A.exe`, Inno `_iu14D2N.tmp` / `unins000.exe`, InstallShield
/// `ISBEW64.exe` / `_isdel.exe`, generic `uninst*.exe`. Only processes that started after the
/// uninstaller are considered.
pub fn uninstaller_like(exe_name: &str) -> bool {
    let n = exe_name.to_ascii_lowercase();
    let stem = n.strip_suffix(".exe").unwrap_or(&n);
    n.ends_with(".tmp")
        || stem == "au_"
        || (stem.starts_with("un_") && stem.len() <= 5)
        || stem.starts_with("unins")
        || stem.starts_with("uninst")
        || stem == "isbew64"
        || stem == "_isdel"
}

/// Pids of processes to adopt: started after the uninstaller (not in `baseline`), not tracked
/// yet, and either children of tracked ones (transitively) or uninstaller-like copies whose
/// parent Kinora may not see. Pure (unit-tested).
fn new_children(tracked: &[u32], baseline: &HashSet<u32>, procs: &[(u32, u32, String)]) -> Vec<u32> {
    let mut known: Vec<u32> = tracked.to_vec();
    let mut out = Vec::new();
    loop {
        let mut added = false;
        for (pid, ppid, name) in procs {
            if baseline.contains(pid) || known.contains(pid) {
                continue;
            }
            if known.contains(ppid) || uninstaller_like(name) {
                known.push(*pid);
                out.push(*pid);
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    out
}

fn collect_children(tracked: &mut Vec<Tracked>, baseline: &HashSet<u32>, procs: &[(u32, u32, String)]) {
    let pids: Vec<u32> = tracked.iter().map(|t| t.pid).collect();
    for pid in new_children(&pids, baseline, procs) {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) }.ok();
        tracked.push(Tracked { h, pid });
    }
}

fn alive(t: &Tracked, live: &HashSet<u32>) -> bool {
    match t.h {
        Some(h) => unsafe { WaitForSingleObject(h, 0) != WAIT_OBJECT_0 },
        None => live.contains(&t.pid),
    }
}

fn exit_code(h: HANDLE) -> Option<u32> {
    let mut c = 0u32;
    unsafe { GetExitCodeProcess(h, &mut c) }.ok()?;
    (c != STILL_ACTIVE.0 as u32).then_some(c)
}

/// Start `exe args` the way Explorer would (the uninstaller asks for elevation itself) and wait
/// until it and every process it started have exited, or `stop` is set. Worker thread (COM STA).
pub fn run_and_wait(exe: &str, args: &str, stop: &AtomicBool) -> RunOutcome {
    let baseline: HashSet<u32> = snapshot().into_iter().map(|(p, _, _)| p).collect();
    let (file, params) = (wide(exe), wide(args));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_DDEWAIT,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if args.is_empty() { PCWSTR::null() } else { PCWSTR(params.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        return if e.code() == ERROR_CANCELLED.to_hresult() { RunOutcome::Declined } else { RunOutcome::Failed(e.message()) };
    }
    let mut tracked: Vec<Tracked> = Vec::new();
    let main = (!sei.hProcess.is_invalid()).then_some(sei.hProcess);
    if let Some(h) = main {
        tracked.push(Tracked { h: Some(h), pid: unsafe { GetProcessId(h) } });
    }
    let started = Instant::now();
    let mut last_scan = Instant::now() - Duration::from_secs(5);
    let mut live: HashSet<u32> = baseline.clone();
    let mut quiet_since: Option<Instant> = None;
    let outcome = loop {
        if stop.load(Ordering::SeqCst) {
            let procs = snapshot();
            live = procs.iter().map(|(p, _, _)| *p).collect();
            collect_children(&mut tracked, &baseline, &procs);
            break RunOutcome::Stopped { running: tracked.iter().any(|t| alive(t, &live)) };
        }
        if last_scan.elapsed() > Duration::from_millis(700) {
            let procs = snapshot();
            live = procs.iter().map(|(p, _, _)| *p).collect();
            collect_children(&mut tracked, &baseline, &procs);
            last_scan = Instant::now();
        }
        if tracked.iter().any(|t| alive(t, &live)) {
            quiet_since = None;
        } else {
            // everything exited: look once more for late children / temp copies, then finish.
            // Handed to an already running process (no handle): give it a few seconds to start one.
            let q = *quiet_since.get_or_insert_with(Instant::now);
            let grace = if main.is_none() && started.elapsed() < Duration::from_secs(4) { Duration::from_secs(4) } else { Duration::from_millis(1500) };
            if q.elapsed() > grace {
                let procs = snapshot();
                live = procs.iter().map(|(p, _, _)| *p).collect();
                collect_children(&mut tracked, &baseline, &procs);
                if !tracked.iter().any(|t| alive(t, &live)) {
                    break RunOutcome::Finished { exit: main.and_then(exit_code) };
                }
                quiet_since = None;
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    for t in tracked {
        if let Some(h) = t.h {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }
    outcome
}

/// Remove a Store app for the current user. Worker thread.
pub fn remove_store(full_name: &str) -> Result<(), String> {
    use windows::Management::Deployment::PackageManager;
    let _mta = crate::programs::Mta::enter();
    let pm = PackageManager::new().map_err(|e| e.message())?;
    let op = pm.RemovePackageAsync(&windows::core::HSTRING::from(full_name)).map_err(|e| e.message())?;
    let r = op.join().map_err(|e| e.message())?;
    match r.ExtendedErrorCode() {
        Ok(hr) if hr.is_ok() => Ok(()),
        Ok(hr) => Err(r.ErrorText().map(|t| t.to_string()).ok().filter(|t| !t.is_empty()).unwrap_or_else(|| hr.message())),
        Err(e) => Err(e.message()),
    }
}

/// Full names of the packages of `family` installed for the current user right now (the listed
/// full name goes stale when the Store updates the app). Worker thread.
pub fn store_packages(family: &str) -> Result<Vec<String>, String> {
    use windows::Management::Deployment::PackageManager;
    let _mta = crate::programs::Mta::enter();
    let pm = PackageManager::new().map_err(|e| e.message())?;
    let pkgs = pm
        .FindPackagesByUserSecurityIdPackageFamilyName(&windows::core::HSTRING::new(), &windows::core::HSTRING::from(family))
        .map_err(|e| e.message())?;
    Ok(pkgs.into_iter().filter_map(|p| p.Id().ok()?.FullName().ok().map(|s| s.to_string())).collect())
}

/// Does a path exist (file or folder)?
pub fn exists(p: &str) -> bool {
    !p.is_empty() && Path::new(p).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msi_uses_x() {
        let p = Program {
            msi: true,
            key: "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{11111111-2222-3333-4444-555555555555}".into(),
            uninstall: "MsiExec.exe /I{11111111-2222-3333-4444-555555555555}".into(),
            ..Default::default()
        };
        let (e, a) = uninstall_command(&p, false).unwrap();
        assert_eq!(e, "msiexec.exe");
        assert_eq!(a, "/X{11111111-2222-3333-4444-555555555555}");
        // quiet only when the program provides it
        let q = Program { uninstall: "\"C:\\X\\u.exe\"".into(), quiet: "\"C:\\X\\u.exe\" /S".into(), ..Default::default() };
        assert_eq!(uninstall_command(&q, true).unwrap().1, "/S");
        assert_eq!(uninstall_command(&q, false).unwrap().1, "");
    }

    #[test]
    fn snapshot_sees_this_process() {
        let me = std::process::id();
        let s = snapshot();
        assert!(s.iter().any(|(p, _, n)| *p == me && !n.is_empty()));
    }

    #[test]
    fn temp_copies_are_recognised() {
        for n in ["Au_.exe", "Un_A.exe", "_iu14D2N.tmp", "unins000.exe", "Uninstall.exe", "uninst.exe", "ISBEW64.exe", "_isdel.exe"] {
            assert!(uninstaller_like(n), "{n}");
        }
        for n in ["explorer.exe", "msiexec.exe", "setup.exe", "steam.exe", "Update.exe", "united.exe"] {
            assert!(!uninstaller_like(n), "{n}");
        }
    }

    #[test]
    fn children_are_adopted_transitively_and_only_new_ones() {
        let baseline: HashSet<u32> = [1, 2, 3, 50].into_iter().collect();
        let procs = vec![
            (1, 0, "System".to_string()),
            (2, 1, "explorer.exe".into()),
            (3, 2, "unins000.exe".into()), // was running before: never adopted
            (50, 10, "old_child.exe".into()), // pid in baseline (reuse): ignored
            (11, 10, "Un_A.exe".into()),     // child of the uninstaller (10)
            (12, 11, "cmd.exe".into()),      // grandchild
            (13, 99, "_iu14D2N.tmp".into()), // parent invisible, but a temp copy
            (14, 2, "notepad.exe".into()),   // unrelated new process
        ];
        let mut got = new_children(&[10], &baseline, &procs);
        got.sort();
        assert_eq!(got, vec![11, 12, 13]);
        // already tracked ones are not added twice
        assert!(new_children(&[10, 11, 12, 13], &baseline, &procs).is_empty());
    }
}
