//! Child processes (hidden, below-normal priority, output captured, killed with their whole
//! tree on timeout / cancel through a kill-on-close job), elevation helpers and PATH lookup.

use std::io::Read;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::fsutil::{cancelled, wide, Cancel};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const BELOW_NORMAL: u32 = 0x0000_4000;

/// Result of [`run`].
#[derive(Clone, Debug, Default)]
pub struct Proc {
    /// The process started.
    pub started: bool,
    /// Exit code (None when killed / unknown).
    pub code: Option<u32>,
    /// Captured stdout.
    pub out: Vec<u8>,
    /// Captured stderr.
    pub err: Vec<u8>,
    /// Killed after the timeout.
    pub timed_out: bool,
}

impl Proc {
    /// Exit code 0.
    pub fn ok(&self) -> bool {
        self.started && self.code == Some(0)
    }
    /// stdout + stderr as text.
    pub fn text(&self) -> String {
        let mut s = proc_text(&self.out);
        let e = proc_text(&self.err);
        if !e.trim().is_empty() {
            if !s.is_empty() && !s.ends_with('\n') {
                s.push('\n');
            }
            s.push_str(&e);
        }
        s
    }
}

/// Decode tool output: UTF-16LE (wsl.exe), UTF-8, or the OEM code page as a fallback.
pub fn proc_text(out: &[u8]) -> String {
    if out.is_empty() {
        return String::new();
    }
    let probe = out.len().min(400);
    let zeros = (1..probe).step_by(2).filter(|&i| out[i] == 0).count();
    if out.len() >= 4 && zeros * 4 >= probe / 2 {
        let w: Vec<u16> = out.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).filter(|&c| c != 0 && c != 0xFEFF).collect();
        return String::from_utf16_lossy(&w);
    }
    String::from_utf8_lossy(out).into_owned()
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
            '\\' => bs += 1,
            '"' => {
                r.extend(std::iter::repeat_n('\\', bs * 2 + 1));
                r.push('"');
                bs = 0;
                continue;
            }
            _ => {}
        }
        if c != '\\' {
            r.extend(std::iter::repeat_n('\\', bs));
            bs = 0;
            r.push(c);
        }
    }
    r.extend(std::iter::repeat_n('\\', bs * 2));
    r.push('"');
    r
}

/// Find a program on PATH (`.exe`, `.cmd`, `.bat`).
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        for ext in [".exe", ".cmd", ".bat"] {
            let p = dir.join(format!("{name}{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

fn reader(mut r: impl Read + Send + 'static, max: usize) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut v = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = r.read(&mut buf) {
            if n == 0 {
                break;
            }
            if v.len() < max {
                v.extend_from_slice(&buf[..n.min(max - v.len())]);
            }
        }
        v
    })
}

/// Run `exe args` hidden at below-normal priority, capture output (up to `max_out` bytes per
/// stream), kill the process tree on timeout / cancel. `.cmd` / `.bat` go through `cmd /c`.
pub fn run(exe: &Path, args: &str, timeout: Duration, cancel: Option<&Cancel>, cwd: Option<&Path>, max_out: usize) -> Proc {
    let mut r = Proc::default();
    let ext = exe.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut cmd = if ext == "cmd" || ext == "bat" {
        let mut c = Command::new("cmd.exe");
        c.raw_arg(format!("/d /s /c \"\"{}\" {}\"", exe.display(), args));
        c
    } else {
        let mut c = Command::new(exe);
        if !args.is_empty() {
            c.raw_arg(args);
        }
        c
    };
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL);
    if let Some(d) = cwd {
        cmd.current_dir(d);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(_) => return r,
    };
    r.started = true;
    let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok();
    if let Some(j) = job {
        let mut li = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        li.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            let _ = SetInformationJobObject(j, JobObjectExtendedLimitInformation, &li as *const _ as *const _, std::mem::size_of_val(&li) as u32);
            let _ = AssignProcessToJobObject(j, HANDLE(child.as_raw_handle()));
        }
    }
    let out = child.stdout.take().map(|s| reader(s, max_out));
    let err = child.stderr.take().map(|s| reader(s, max_out));
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                r.code = st.code().map(|c| c as u32);
                break;
            }
            Ok(None) => {}
            Err(_) => break,
        }
        let to = t0.elapsed() > timeout;
        if cancelled(cancel) || to {
            r.timed_out = to;
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    // Closing the job kills any grandchild still holding the pipes, so the readers end.
    if let Some(j) = job {
        unsafe {
            let _ = CloseHandle(j);
        }
    }
    if let Some(h) = out {
        r.out = h.join().unwrap_or_default();
    }
    if let Some(h) = err {
        r.err = h.join().unwrap_or_default();
    }
    r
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

static ABORT: AtomicBool = AtomicBool::new(false);

/// The app is quitting: stop waiting for elevated helpers.
pub fn abort_waits() {
    ABORT.store(true, Ordering::SeqCst);
}

/// Outcome of [`run_elevated`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevated {
    /// Finished with this exit code.
    Exit(u32),
    /// The user declined the UAC prompt.
    Declined,
    /// Could not start / timed out / app quitting.
    Failed,
}

impl Elevated {
    /// Exit code 0.
    pub fn ok(self) -> bool {
        self == Elevated::Exit(0)
    }
}

/// Start `exe args` elevated (one UAC prompt, hidden) and wait for it (in slices, so an app
/// shutdown never hangs). Call from a worker thread.
pub fn run_elevated(exe: &Path, args: &str, timeout: Duration) -> Elevated {
    let (file, params, verb) = (wide(exe), wide(args), wide("runas"));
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

/// Run this exe elevated with `args`.
pub fn run_elevated_self(args: &str, timeout: Duration) -> Elevated {
    run_elevated(&self_exe(), args, timeout)
}

/// Put the calling thread into background mode (low CPU + I/O priority) for its lifetime
/// of the guard; also initialises COM (STA) for shell calls.
pub struct Background(bool);

impl Background {
    /// Enter background mode.
    pub fn enter() -> Background {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            let co = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok();
            Background(co)
        }
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        unsafe {
            if self.0 {
                windows::Win32::System::Com::CoUninitialize();
            }
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
        }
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
    fn decode() {
        assert_eq!(proc_text(b"hello"), "hello");
        let w: Vec<u8> = "wsl\r\n".encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
        assert_eq!(proc_text(&w), "wsl\r\n");
    }
}
