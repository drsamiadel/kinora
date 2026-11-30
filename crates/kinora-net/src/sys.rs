//! Small system helpers: elevation (one UAC prompt through `ShellExecuteEx` "runas"), hidden
//! child processes, background-mode threads and the sampling [`Lease`].

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL: u32 = 0x0000_4000;

/// NUL-terminated UTF-16.
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// UTF-16 up to the first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// String from a NUL-terminated wide pointer (empty for null).
///
/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe fn from_pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
}

/// Unix time in seconds.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Is this process elevated?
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

/// Path of the running executable.
pub fn self_exe() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kinora.exe"))
}

/// Quote one command-line argument (Windows rules) when needed.
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"', '&', '|', '<', '>', '^']) {
        return a.to_string();
    }
    let mut r = String::from("\"");
    let mut bs = 0usize;
    for c in a.chars() {
        match c {
            '\\' => {
                bs += 1;
                continue;
            }
            '"' => {
                r.extend(std::iter::repeat_n('\\', bs * 2 + 1));
                r.push('"');
                bs = 0;
                continue;
            }
            _ => {}
        }
        r.extend(std::iter::repeat_n('\\', bs));
        bs = 0;
        r.push(c);
    }
    r.extend(std::iter::repeat_n('\\', bs * 2));
    r.push('"');
    r
}

/// Outcome of starting an elevated helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevated {
    /// Finished with this exit code.
    Exit(u32),
    /// The user declined the UAC prompt.
    Declined,
    /// Could not start / timed out.
    Failed,
}

impl Elevated {
    /// Exit code 0.
    pub fn ok(self) -> bool {
        self == Elevated::Exit(0)
    }
}

/// A started elevated helper process (closed on drop).
pub struct Helper(HANDLE);

// SAFETY: a process handle is just a kernel object reference; usable from any thread.
unsafe impl Send for Helper {}
unsafe impl Sync for Helper {}

impl Helper {
    /// Still running?
    pub fn running(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_TIMEOUT }
    }
    /// Wait up to `timeout` (in 200 ms slices). `Some(exit code)` when it ended.
    pub fn wait(&self, timeout: Duration) -> Option<u32> {
        let t0 = Instant::now();
        loop {
            let w = unsafe { WaitForSingleObject(self.0, 200) };
            if w == WAIT_OBJECT_0 {
                let mut code = u32::MAX;
                unsafe {
                    let _ = GetExitCodeProcess(self.0, &mut code);
                }
                return Some(code);
            }
            if w != WAIT_TIMEOUT || t0.elapsed() > timeout {
                return None;
            }
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Start this exe elevated with `args` (one UAC prompt, hidden window) without waiting.
pub fn spawn_elevated_self(args: &str) -> Result<Helper, Elevated> {
    let (file, params, verb) = (wide(self_exe()), wide(args), wide("runas"));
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
        return Err(if e.code() == ERROR_CANCELLED.to_hresult() { Elevated::Declined } else { Elevated::Failed });
    }
    if sei.hProcess.is_invalid() {
        return Err(Elevated::Failed);
    }
    Ok(Helper(sei.hProcess))
}

/// Run this exe elevated with `args` and wait for it (worker threads only).
pub fn run_elevated_self(args: &str, timeout: Duration) -> Elevated {
    match spawn_elevated_self(args) {
        Err(e) => e,
        Ok(h) => match h.wait(timeout) {
            Some(code) => Elevated::Exit(code),
            None => Elevated::Failed,
        },
    }
}

/// Run `exe args` hidden at below-normal priority; `Some(exit code)` (None: not started / timed out).
pub fn run_hidden(exe: &Path, args: &str, timeout: Duration) -> Option<u32> {
    let mut c = Command::new(exe);
    c.raw_arg(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL);
    let mut child = c.spawn().ok()?;
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.code().map(|c| c as u32),
            Ok(None) => {}
            Err(_) => return None,
        }
        if t0.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// `%WINDIR%\System32`.
pub fn system32() -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").or_else(|| std::env::var_os("WINDIR")).unwrap_or_else(|| "C:\\Windows".into())).join("System32")
}

/// Background mode (low CPU + I/O priority) for the calling thread while the guard lives.
pub struct Background;

impl Background {
    /// Enter background mode.
    pub fn enter() -> Background {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
        Background
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
        }
    }
}

/// Spawn a named background-mode worker thread.
pub fn worker(name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _bg = Background::enter();
            f();
        })
        .is_ok()
}

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_ms() -> u64 {
    EPOCH.elapsed().as_millis() as u64
}

const RELEASED: u64 = u64::MAX;

/// How long a sampler keeps running after the last [`Lease::keep`].
pub const LEASE_MS: u64 = 3000;

/// A sampler that runs only while somebody keeps renewing it (the open view). The worker runs
/// `tick` every `interval` in background mode and exits by itself [`LEASE_MS`] after the last
/// renewal.
pub struct Lease {
    last: AtomicU64,
    running: AtomicBool,
}

impl Lease {
    /// New lease (usable in a `static`).
    pub const fn new() -> Lease {
        Lease { last: AtomicU64::new(0), running: AtomicBool::new(false) }
    }

    /// Renew; start the worker if it is not running. `tick` returns false to stop early.
    pub fn keep(&'static self, name: &str, interval: Duration, mut tick: impl FnMut() -> bool + Send + 'static, on_stop: impl FnOnce() + Send + 'static) {
        self.last.store(now_ms(), Ordering::SeqCst);
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let ok = worker(name, move || {
            loop {
                let t0 = Instant::now();
                let last = self.last.load(Ordering::SeqCst);
                if last == RELEASED || now_ms().saturating_sub(last) > LEASE_MS || !tick() {
                    break;
                }
                if let Some(rest) = interval.checked_sub(t0.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
            on_stop();
            self.running.store(false, Ordering::SeqCst);
        });
        if !ok {
            self.running.store(false, Ordering::SeqCst);
        }
    }

    /// Is the worker running?
    pub fn active(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Let the worker stop at its next tick.
    pub fn release(&self) {
        self.last.store(RELEASED, Ordering::SeqCst);
    }
}

impl Default for Lease {
    fn default() -> Self {
        Lease::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(quote_arg("abc"), "abc");
        assert_eq!(quote_arg("a b"), "\"a b\"");
        assert_eq!(quote_arg("C:\\x y\\"), "\"C:\\x y\\\\\"");
        assert_eq!(quote_arg("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote_arg(""), "\"\"");
    }

    #[test]
    fn lease_stops_by_itself() {
        static L: Lease = Lease::new();
        let n = std::sync::Arc::new(AtomicU64::new(0));
        let n2 = n.clone();
        let stopped = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = stopped.clone();
        L.keep(
            "t",
            Duration::from_millis(20),
            move || {
                n2.fetch_add(1, Ordering::SeqCst);
                true
            },
            move || s2.store(true, Ordering::SeqCst),
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(L.active());
        L.release();
        std::thread::sleep(Duration::from_millis(150));
        assert!(!L.active());
        assert!(stopped.load(Ordering::SeqCst));
        assert!(n.load(Ordering::SeqCst) >= 2);
    }
}
