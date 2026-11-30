//! Small shared helpers: background-mode worker guard, elevation, formatting.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

/// Set when the app quits: elevated waits stop early.
pub static ABORT: AtomicBool = AtomicBool::new(false);

/// Background mode (low CPU + I/O priority) + COM for the lifetime of the guard. Every worker
/// of this crate holds one (rule 6: never lag a game).
pub struct Worker {
    co: bool,
    bg: bool,
}

impl Worker {
    /// Enter background mode (`background`) and initialise COM (MTA, falls back to STA when the
    /// thread already chose STA).
    pub fn enter(background: bool) -> Worker {
        unsafe {
            if background {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
            let co = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() || CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            Worker { co, bg: background }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        unsafe {
            if self.co {
                CoUninitialize();
            }
            if self.bg {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
            }
        }
    }
}

/// Unix time in seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Does Kinora run as administrator?
pub fn elevated() -> bool {
    static E: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| unsafe {
        let mut tok = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenElevation, Some(&mut e as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION>() as u32, &mut n).is_ok();
        let _ = CloseHandle(tok);
        ok && e.TokenIsElevated != 0
    });
    *E
}

/// Outcome of [`run_elevated_self`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevated {
    /// Finished with this exit code.
    Exit(u32),
    /// The user declined the UAC prompt.
    Declined,
    /// Could not start / timed out / app quitting.
    Failed,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Run `kinora.exe <args>` elevated (one UAC prompt, hidden) and wait for it, in slices so an
/// app shutdown never hangs. Worker threads only.
pub fn run_elevated_self(args: &str, timeout: Duration) -> Elevated {
    let exe = std::env::current_exe().unwrap_or_default();
    run_elevated(&exe, args, timeout)
}

fn run_elevated(exe: &Path, args: &str, timeout: Duration) -> Elevated {
    let (file, params, verb) = (wide(&exe.to_string_lossy()), wide(args), wide("runas"));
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
    while !ABORT.load(Ordering::SeqCst) {
        w = unsafe { WaitForSingleObject(sei.hProcess, 200) };
        if w != WAIT_TIMEOUT || t0.elapsed() > timeout {
            break;
        }
    }
    let mut code = u32::MAX;
    let done = w == WAIT_OBJECT_0;
    unsafe {
        if done {
            let _ = GetExitCodeProcess(sei.hProcess, &mut code);
        }
        let _ = CloseHandle(sei.hProcess);
    }
    if done {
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

/// "500 GB", "931 GB", "1.8 TB" — decimal units like disk labels; `binary` for RAM (GiB shown as GB).
pub fn fmt_bytes(b: u64, binary: bool) -> String {
    let k = if binary { 1024.0 } else { 1000.0 };
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= k && i + 1 < units.len() {
        v /= k;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{:.0} {}", v, units[i])
    } else if v >= 10.0 {
        format!("{:.1} {}", v, units[i]).replace(".0 ", " ")
    } else {
        format!("{:.1} {}", v, units[i])
    }
}

/// A big integer with thin grouping (12 345).
pub fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting() {
        assert_eq!(fmt_bytes(500_107_862_016, false), "500 GB");
        assert_eq!(fmt_bytes(1_000_204_886_016, false), "1.0 TB");
        assert_eq!(fmt_bytes(8 << 30, true), "8.0 GB");
        assert_eq!(fmt_bytes(32 << 30, true), "32 GB");
        assert_eq!(fmt_bytes(512, false), "512 B");
        assert_eq!(fmt_count(1234567), "1,234,567");
        assert_eq!(fmt_count(12), "12");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("C:\\x"), "C:\\x");
        assert_eq!(quote_arg("C:\\x y\\"), "\"C:\\x y\\\\\"");
    }
}
