//! System helpers of the Windows 11 menu installer: hidden PowerShell, the elevated helper
//! (one UAC prompt), package detection and restarting Explorer.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kinora_shell_core::util;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::Packaging::Appx::{GetPackagesByPackageFamily, PackageFamilyNameFromId, PACKAGE_ID};
use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, SW_HIDE};

/// `C:\Windows`.
pub fn windows_dir() -> PathBuf {
    std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

/// Base64 (standard alphabet, padded).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// `'text'` for PowerShell (single quotes doubled).
pub fn ps_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// Run a PowerShell script hidden (Windows PowerShell 5.1, no profile). `Ok(stdout)` when it
/// exits with 0, else `Err(stderr or stdout)`.
pub fn powershell(script: &str, timeout: Duration) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = windows_dir().join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let full = format!("$ErrorActionPreference='Stop'; $ProgressPreference='SilentlyContinue'; {script}");
    let encoded = base64(&full.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
    let dir = super::work_dir();
    let _ = std::fs::create_dir_all(&dir);
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let tag = format!("{}-{}", std::process::id(), SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let (out_p, err_p) = (dir.join(format!("ps-{tag}.out")), dir.join(format!("ps-{tag}.err")));
    let files = (std::fs::File::create(&out_p), std::fs::File::create(&err_p));
    let (Ok(out_f), Ok(err_f)) = files else { return Err("cannot create temporary files".into()) };
    let child = std::process::Command::new(&exe)
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand", &encoded])
        .stdin(std::process::Stdio::null())
        .stdout(out_f)
        .stderr(err_f)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
    let read = |p: &Path| std::fs::read(p).map(|b| String::from_utf8_lossy(&b).trim().to_owned()).unwrap_or_default();
    let cleanup = || {
        let _ = std::fs::remove_file(&out_p);
        let _ = std::fs::remove_file(&err_p);
    };
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            cleanup();
            return Err(format!("PowerShell: {e}"));
        }
    };
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                break None;
            }
        }
    };
    let (out, err) = (read(&out_p), read(&err_p));
    cleanup();
    match status {
        Some(s) if s.success() => Ok(out),
        Some(_) => Err(first_error_line(if err.is_empty() { &out } else { &err })),
        None => Err("PowerShell did not finish in time".into()),
    }
}

/// The useful line of a PowerShell error record.
fn first_error_line(text: &str) -> String {
    let t = text.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("At line:") && !l.starts_with('+')).unwrap_or("").to_owned();
    if t.is_empty() {
        "PowerShell failed".into()
    } else {
        t
    }
}

/// Outcome of [`run_elevated_self`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevated {
    /// Finished with this exit code.
    Exit(u32),
    /// The user declined the UAC prompt.
    Declined,
    /// Could not start / timed out.
    Failed,
}

/// Run `kinora.exe <args>` elevated (one UAC prompt, hidden) and wait for it. Worker threads only.
pub fn run_elevated_self(args: &str, timeout: Duration) -> Elevated {
    let exe = std::env::current_exe().unwrap_or_default();
    let (file, params, verb) = (util::wide(&exe.to_string_lossy()), util::wide(args), util::wide("runas"));
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
        return if e.code() == ERROR_CANCELLED.to_hresult() { Elevated::Declined } else { Elevated::Failed };
    }
    if sei.hProcess.is_invalid() {
        return Elevated::Failed;
    }
    let t0 = Instant::now();
    let mut w = WAIT_TIMEOUT;
    while t0.elapsed() < timeout {
        w = unsafe { WaitForSingleObject(sei.hProcess, 200) };
        if w != WAIT_TIMEOUT {
            break;
        }
    }
    let mut code = u32::MAX;
    unsafe {
        if w == WAIT_OBJECT_0 {
            let _ = GetExitCodeProcess(sei.hProcess, &mut code);
        }
        let _ = CloseHandle(sei.hProcess);
    }
    if w == WAIT_OBJECT_0 {
        Elevated::Exit(code)
    } else {
        Elevated::Failed
    }
}

/// Quote one command-line argument (Windows rules) when needed.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_string();
    }
    let mut r = String::from("\"");
    let mut bs = 0usize;
    for c in a.chars() {
        if c == '\\' {
            bs += 1;
            continue;
        }
        if c == '"' {
            r.extend(std::iter::repeat_n('\\', bs * 2 + 1));
        } else {
            r.extend(std::iter::repeat_n('\\', bs));
        }
        bs = 0;
        r.push(c);
    }
    r.extend(std::iter::repeat_n('\\', bs * 2));
    r.push('"');
    r
}

/// Package family name for `name` + `publisher` (`Name_<publisher hash>`).
pub fn family_name(name: &str, publisher: &str) -> Option<String> {
    let mut n = util::wide(name);
    let mut p = util::wide(publisher);
    let id = PACKAGE_ID { name: PWSTR(n.as_mut_ptr()), publisher: PWSTR(p.as_mut_ptr()), ..Default::default() };
    let mut len = 0u32;
    let _ = unsafe { PackageFamilyNameFromId(&id, &mut len, None) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let r = unsafe { PackageFamilyNameFromId(&id, &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    (r == ERROR_SUCCESS).then(|| util::from_wide(&buf))
}

/// Full names of the packages of `family` registered for this user.
pub fn packages_of_family(family: &str) -> Vec<String> {
    let f = util::wide(family);
    let (mut count, mut len) = (0u32, 0u32);
    let r = unsafe { GetPackagesByPackageFamily(PCWSTR(f.as_ptr()), &mut count, None, &mut len, None) };
    if count == 0 || (r != ERROR_INSUFFICIENT_BUFFER && r != ERROR_SUCCESS) {
        return Vec::new();
    }
    let mut names = vec![PWSTR::null(); count as usize];
    let mut buf = vec![0u16; len as usize];
    let r = unsafe { GetPackagesByPackageFamily(PCWSTR(f.as_ptr()), &mut count, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))) };
    if r != ERROR_SUCCESS {
        return Vec::new();
    }
    names.iter().take(count as usize).filter(|p| !p.is_null()).map(|p| unsafe { p.to_string().unwrap_or_default() }).filter(|s| !s.is_empty()).collect()
}

/// Version part of a package full name (`Name_1.2.3.4_x64__hash` → `1.2.3.4`).
pub fn full_name_version(full: &str) -> Option<&str> {
    full.split('_').nth(1).filter(|v| !v.is_empty())
}

/// End the Explorer shell process; Windows starts it again (`AutoRestartShell`), or we do.
/// Open folder windows that live in that process close.
pub fn restart_explorer() -> bool {
    let shell = unsafe { GetShellWindow() };
    let mut pid = 0u32;
    if !shell.is_invalid() {
        unsafe { GetWindowThreadProcessId(shell, Some(&mut pid)) };
    }
    if pid != 0 {
        if let Ok(h) = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) } {
            unsafe {
                let _ = TerminateProcess(h, 1);
                let _ = WaitForSingleObject(h, 5000);
                let _ = CloseHandle(h);
            }
        }
    }
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        if !unsafe { GetShellWindow() }.is_invalid() {
            return true;
        }
    }
    std::process::Command::new(windows_dir().join("explorer.exe")).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_vectors() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn quoting() {
        assert_eq!(ps_quote("C:\\Kinora's apps"), "'C:\\Kinora''s apps'");
        assert_eq!(quote_arg(r"C:\a b\x.cer"), r#""C:\a b\x.cer""#);
        assert_eq!(quote_arg("untrust"), "untrust");
    }

    #[test]
    fn package_names() {
        assert_eq!(full_name_version("Kinora.ShellExtension_0.1.0.0_x64__abcdef"), Some("0.1.0.0"));
        assert_eq!(full_name_version("broken"), None);
        // the family name is the identity name plus a hash of the publisher
        let f = family_name("Kinora.ShellExtension", "CN=Kinora Local").unwrap();
        assert!(f.starts_with("Kinora.ShellExtension_") && f.len() > "Kinora.ShellExtension_".len(), "{f}");
        assert_eq!(family_name("Kinora.ShellExtension", "CN=Kinora Local"), Some(f));
    }

    #[test]
    fn error_line() {
        assert_eq!(first_error_line("Add-AppxPackage : Deployment failed\nAt line:1 char:1\n+ x"), "Add-AppxPackage : Deployment failed");
        assert_eq!(first_error_line(""), "PowerShell failed");
    }
}
