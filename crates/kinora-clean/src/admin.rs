//! Administrator side: Windows services, the elevated Task Scheduler task, WSL disk compaction
//! and the command line of the elevated helper ([`cli`]).

use std::path::Path;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::*;

use crate::categories::{self, categories, category};
use crate::fsutil::{self, log_flush, log_line, wide, windows_dir};
use crate::proc;

/// Name of the elevated scheduled task.
pub const TASK_NAME: &str = "Kinora Cleaner (admin)";
/// Named mutex Game Mode holds while a game session runs; the scheduled helper skips its run
/// while it exists.
pub const GAME_MUTEX: &str = "Local\\Kinora.GameActive";

/// Stop a service. `Some(was_running)` when it is stopped now, `None` when it would not stop.
pub fn stop_service(name: &str) -> Option<bool> {
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT).ok()?;
        let n = wide(name);
        let mut res = None;
        if let Ok(s) = OpenServiceW(scm, PCWSTR(n.as_ptr()), SERVICE_STOP | SERVICE_QUERY_STATUS) {
            let mut st = SERVICE_STATUS::default();
            if QueryServiceStatus(s, &mut st).is_ok() {
                if st.dwCurrentState == SERVICE_STOPPED {
                    res = Some(false);
                } else {
                    let _ = ControlService(s, SERVICE_CONTROL_STOP, &mut st);
                    for _ in 0..120 {
                        if QueryServiceStatus(s, &mut st).is_err() || st.dwCurrentState == SERVICE_STOPPED {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                    if st.dwCurrentState == SERVICE_STOPPED {
                        res = Some(true);
                    }
                }
            }
            let _ = CloseServiceHandle(s);
        }
        let _ = CloseServiceHandle(scm);
        res
    }
}

/// Start a service (best effort).
pub fn start_service(name: &str) {
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) else { return };
        let n = wide(name);
        if let Ok(s) = OpenServiceW(scm, PCWSTR(n.as_ptr()), SERVICE_START) {
            let _ = StartServiceW(s, None);
            let _ = CloseServiceHandle(s);
        }
        let _ = CloseServiceHandle(scm);
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Task Scheduler XML for the elevated cleanup task. `mode` 1 = at logon (+2 min), otherwise
/// every `days` days starting `start` (`yyyy-mm-ddThh:mm:00`).
pub fn task_xml(mode: i32, days: i32, user: &str, exe: &str, start: &str) -> String {
    let uid = if user.is_empty() { String::new() } else { format!("<UserId>{}</UserId>", xml_escape(user)) };
    let trigger = if mode == 1 {
        format!("<LogonTrigger><Enabled>true</Enabled>{uid}<Delay>PT2M</Delay></LogonTrigger>")
    } else {
        format!(
            "<CalendarTrigger><StartBoundary>{start}</StartBoundary><Enabled>true</Enabled><ScheduleByDay><DaysInterval>{}</DaysInterval></ScheduleByDay></CalendarTrigger>",
            days.clamp(1, 365)
        )
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Author>Kinora</Author><Description>Cleans Windows temporary files, update caches and logs that need administrator rights.</Description></RegistrationInfo>
  <Triggers>{trigger}</Triggers>
  <Principals><Principal id="Author">{uid}<LogonType>InteractiveToken</LogonType><RunLevel>HighestAvailable</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT4H</ExecutionTimeLimit>
    <Priority>7</Priority>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>--clean-admin auto</Arguments></Exec></Actions>
</Task>
"#,
        xml_escape(exe)
    )
}

fn schtasks() -> std::path::PathBuf {
    windows_dir().join("System32\\schtasks.exe")
}

/// Create / update the elevated scheduled task (must run elevated).
pub fn register_admin_task(mode: i32, days: i32, user: &str) -> bool {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let start = format!("{:04}-{:02}-{:02}T{:02}:{:02}:00", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute);
    let xml = task_xml(mode, days, user, &proc::self_exe().to_string_lossy(), &start);
    let file = kinora_shell_core::util::data_dir().join("cleaner-task.xml");
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(|c| c.to_le_bytes()));
    if std::fs::write(&file, bytes).is_err() {
        return false;
    }
    let args = format!("/Create /TN {} /XML {} /F", proc::quote_arg(TASK_NAME), proc::quote_arg(&file.to_string_lossy()));
    let r = proc::run(&schtasks(), &args, Duration::from_secs(60), None, None, 1 << 16);
    let _ = std::fs::remove_file(&file);
    log_line(format!("register admin task: {:?} {}", r.code, r.text().trim()));
    log_flush();
    r.ok()
}

/// Delete the elevated scheduled task (true also when it did not exist).
pub fn remove_admin_task() -> bool {
    let q = proc::run(&schtasks(), &format!("/Query /TN {}", proc::quote_arg(TASK_NAME)), Duration::from_secs(30), None, None, 1 << 16);
    if q.started && !q.ok() {
        return true; // not there
    }
    let r = proc::run(&schtasks(), &format!("/Delete /TN {} /F", proc::quote_arg(TASK_NAME)), Duration::from_secs(60), None, None, 1 << 16);
    r.ok()
}

/// Compact a WSL virtual disk: `Optimize-VHD` when Hyper-V tools exist, else diskpart.
/// Must run elevated. Returns (ok, method).
pub fn compact_vhdx(path: &Path) -> (bool, &'static str) {
    if !fsutil::exists(path) {
        return (false, "not found");
    }
    let ps = windows_dir().join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let esc = path.to_string_lossy().replace('\'', "''");
    let args = format!(
        "-NoProfile -NonInteractive -Command \"if (Get-Command Optimize-VHD -ErrorAction SilentlyContinue) {{ Optimize-VHD -Path '{esc}' -Mode Full; exit 0 }} else {{ exit 3 }}\""
    );
    let p = proc::run(&ps, &args, Duration::from_secs(2 * 3600), None, None, 1 << 20);
    if p.ok() {
        return (true, "Optimize-VHD");
    }
    let script = kinora_shell_core::util::data_dir().join("compact-vdisk.txt");
    let s = format!("select vdisk file=\"{}\"\r\nattach vdisk readonly\r\ncompact vdisk\r\ndetach vdisk\r\nexit\r\n", path.display());
    if std::fs::write(&script, s).is_err() {
        return (false, "diskpart script");
    }
    let d = proc::run(
        &windows_dir().join("System32\\diskpart.exe"),
        &format!("/s {}", proc::quote_arg(&script.to_string_lossy())),
        Duration::from_secs(2 * 3600),
        None,
        None,
        1 << 20,
    );
    let _ = std::fs::remove_file(&script);
    (d.ok(), "diskpart")
}

fn game_running() -> bool {
    let n = wide(GAME_MUTEX);
    unsafe {
        match OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(n.as_ptr())) {
            Ok(h) => {
                let _ = windows::Win32::Foundation::CloseHandle(h);
                true
            }
            Err(_) => false,
        }
    }
}

/// Command line of the cleaner (elevated helper / scheduled task). Call from `main` before the
/// UI starts with the full argument list (`std::env::args()`, program name first):
///
/// ```ignore
/// let args: Vec<String> = std::env::args().collect();
/// if let Some(rc) = kinora_clean::cli(&args) { std::process::exit(rc) }
/// ```
///
/// Returns `None` when the arguments are not cleaner arguments. Commands:
/// * `--clean-admin <id,id,…|auto> [--out <file>]` — run administrator categories (exit code =
///   MB freed); `auto` = the scheduled task (skips while a game runs, background priority).
/// * `--cleaner-task-register <mode> <days> <user>` / `--cleaner-task-remove`
/// * `--compact-vhdx <path>` — compact a WSL virtual disk.
pub fn cli(args: &[String]) -> Option<i32> {
    let cmd = args.get(1)?.as_str();
    if !matches!(cmd, "--clean-admin" | "--cleaner-task-register" | "--cleaner-task-remove" | "--compact-vhdx") {
        return None;
    }
    let co = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.is_ok();
    let mut rc = 1;
    match cmd {
        "--clean-admin" if args.len() >= 3 => {
            let list = args[2].as_str();
            let out = args.iter().position(|a| a == "--out").and_then(|i| args.get(i + 1)).cloned();
            let automatic = list == "auto";
            let ids: Vec<&'static str> = if automatic {
                if game_running() {
                    if co {
                        unsafe { windows::Win32::System::Com::CoUninitialize() };
                    }
                    return Some(0);
                }
                unsafe {
                    let _ = SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
                }
                categories().iter().filter(|c| c.admin && c.scheduled && c.enabled()).map(|c| c.id).collect()
            } else {
                list.split(',').filter_map(|s| category(s.trim()).map(|c| c.id)).collect()
            };
            log_line(if automatic { "scheduled administrator cleanup" } else { "administrator cleanup" });
            let r = categories::run_categories(&ids, false, false, 60, None, |_, _| {});
            let text = categories::write_result(&r.per);
            if let Some(o) = out {
                let _ = std::fs::write(o, &text);
            }
            if automatic {
                let _ = std::fs::write(kinora_shell_core::util::data_dir().join("cleaner.adminlast"), &text);
            }
            log_line(format!("administrator cleanup freed {}", fsutil::fmt_size(r.total)));
            log_flush();
            rc = (r.total >> 20).min(0x7FFF_FFFF) as i32;
        }
        "--cleaner-task-register" if args.len() >= 4 => {
            let mode = args[2].parse().unwrap_or(0);
            let days = args[3].parse().unwrap_or(1);
            let user = args.get(4).map(String::as_str).unwrap_or("");
            rc = if register_admin_task(mode, days, user) { 0 } else { 1 };
        }
        "--cleaner-task-remove" => rc = if remove_admin_task() { 0 } else { 1 },
        "--compact-vhdx" if args.len() >= 3 => {
            let (ok, how) = compact_vhdx(Path::new(&args[2]));
            rc = if ok { 0 } else { 1 };
            log_line(format!("compact {} via {how} {}", args[2], if ok { "ok" } else { "failed" }));
            log_flush();
        }
        _ => {}
    }
    if co {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
    Some(rc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_cleaner_args() {
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), "--watchdog".into(), "12".into()]), None);
    }

    #[test]
    fn xml_has_trigger() {
        let x = task_xml(1, 1, "PC\\me & you", "C:\\K\\kinora.exe", "2026-01-01T10:00:00");
        assert!(x.contains("<LogonTrigger>") && x.contains("PC\\me &amp; you"));
        let x = task_xml(4, 3, "", "C:\\K\\kinora.exe", "2026-01-01T10:00:00");
        assert!(x.contains("<DaysInterval>3</DaysInterval>") && x.contains("--clean-admin auto"));
        assert!(x.contains("HighestAvailable"));
    }
}
