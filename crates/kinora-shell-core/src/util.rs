//! Small helpers shared by every module: paths, logging, UTF-16 conversion, shell open,
//! system colours and full-screen detection. Everything here is callable from any thread.

use std::ffi::OsStr;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Instant;

use parking_lot::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Diagnostics::Debug::OutputDebugStringW;
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowLongW, GetWindowRect, GWL_EXSTYLE, SW_SHOWNORMAL,
    WS_EX_NOACTIVATE, WS_EX_TRANSPARENT,
};

/// Environment variable that overrides the data directory (keeps a dev copy's settings apart),
/// the Rust equivalent of FluidWinPlus' `FWP_DATA`.
pub const DATA_ENV: &str = "KINORA_DATA";

/// Maximum size of `shell.log` before it is rotated to `shell.log.1`.
const LOG_MAX: u64 = 2 * 1024 * 1024;

/// `%APPDATA%\Kinora` (or `%KINORA_DATA%`), created on first use.
pub fn data_dir() -> PathBuf {
    static DIR: LazyLock<PathBuf> = LazyLock::new(|| {
        let dir = match std::env::var_os(DATA_ENV).filter(|v| !v.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => std::env::var_os("APPDATA")
                .map(|a| PathBuf::from(a).join("Kinora"))
                .unwrap_or_else(|| PathBuf::from(".")),
        };
        let _ = std::fs::create_dir_all(&dir);
        dir
    });
    DIR.clone()
}

/// Folder that holds the running executable.
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Path of the shell log (`<data_dir>\shell.log`).
pub fn log_path() -> PathBuf {
    data_dir().join("shell.log")
}

/// Append a time-stamped line to `shell.log` (rotated at 2 MB) and to the debugger output.
/// Also forwards to the `log` crate at info level. Cheap enough for diagnostics, not for
/// per-frame use.
pub fn log(msg: impl AsRef<str>) {
    static LOCK: Mutex<()> = Mutex::new(());
    let msg = msg.as_ref();
    let st = unsafe { GetLocalTime() };
    let line = format!(
        "{:02}:{:02}:{:02}.{:03} {}\r\n",
        st.wHour, st.wMinute, st.wSecond, st.wMilliseconds, msg
    );
    let w = wide(&line);
    unsafe { OutputDebugStringW(PCWSTR(w.as_ptr())) };
    log::info!(target: "kinora_shell", "{msg}");

    let _g = LOCK.lock();
    let path = log_path();
    if std::fs::metadata(&path).map(|m| m.len() > LOG_MAX).unwrap_or(false) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(mut f) => {
            let r = f.write_all(line.as_bytes());
            static FIRST: std::sync::Once = std::sync::Once::new();
            FIRST.call_once(|| {
                // One line in the start-up trace: which file the shell log really goes to.
                let alt = std::env::temp_dir().join("kinora-start.log");
                if let Ok(mut t) = std::fs::OpenOptions::new().create(true).append(true).open(&alt) {
                    let _ = t.write_all(format!("[{}] first shell.log line -> {} ({r:?})\r\n", std::process::id(), path.display()).as_bytes());
                }
            });
        }
        Err(e) => {
            // The normal log cannot be written: keep the line (and why) in %TEMP%.
            let alt = std::env::temp_dir().join("kinora-start.log");
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&alt) {
                let _ = f.write_all(format!("[shell.log: {e}] {line}").as_bytes());
            }
        }
    }
}

/// `format!`-style wrapper around [`util::log`](crate::util::log).
#[macro_export]
macro_rules! shell_log {
    ($($t:tt)*) => { $crate::util::log(format!($($t)*)) };
}

/// Monotonic seconds since the first call (for animation timing).
pub fn now() -> f64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// Read a UTF-8 text file, stripping a BOM. `None` if missing or unreadable.
pub fn read_text(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Write a file atomically (write `<path>.tmp`, flush, then rename over `path`).
pub fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// NUL-terminated UTF-16 copy of `s` for Win32 calls (`PCWSTR(w.as_ptr())`).
pub fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// UTF-16 → `String`, stopping at the first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}

/// String from a NUL-terminated wide pointer (null → empty).
///
/// # Safety
/// `p` must be null or point to a valid NUL-terminated UTF-16 string.
pub unsafe fn from_pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

/// Lower-case copy (Unicode-aware; used for exe paths / app ids).
pub fn lower(s: &str) -> String {
    s.to_lowercase()
}

/// Window class name of `h` (empty on failure).
pub fn class_name(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    from_wide(&buf[..n.max(0) as usize])
}

/// Run a program / open a document, folder or URL (`ShellExecuteEx` "open", or "runas" when
/// `admin`). Returns false if the shell refused (missing file, UAC declined…).
pub fn open(target: &str, args: &str, admin: bool) -> bool {
    // Folders open through a separate explorer.exe: ShellExecute on a folder loads third-party
    // shell extensions into *our* process, and a faulty one (seen on users' PCs) crashes Kinora
    // right after the window opens.
    if !admin && args.is_empty() && Path::new(target).is_dir() {
        return open_folder_out_of_process(Path::new(target), None);
    }
    let file = wide(target);
    let params = wide(args);
    let verb = wide("runas");
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        lpVerb: if admin { PCWSTR(verb.as_ptr()) } else { PCWSTR::null() },
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if args.is_empty() { PCWSTR::null() } else { PCWSTR(params.as_ptr()) },
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut sei).is_ok() }
}

/// Open `dir` in File Explorer (optionally selecting `select`) in a new explorer.exe process,
/// so no shell extension ever loads into Kinora.
pub fn open_folder_out_of_process(dir: &Path, select: Option<&Path>) -> bool {
    use std::os::windows::process::CommandExt;
    let explorer = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows")).join("explorer.exe");
    let mut c = std::process::Command::new(explorer);
    match select {
        Some(f) => c.raw_arg(format!("/select,\"{}\"", f.display())),
        None => c.raw_arg(format!("\"{}\"", dir.display())),
    };
    c.spawn().is_ok()
}

/// "Show in folder": a folder opens, a file is selected in its folder (out of process).
pub fn reveal(path: &Path) -> bool {
    if path.is_dir() {
        open_folder_out_of_process(path, None)
    } else {
        let dir = path.parent().unwrap_or(path);
        open_folder_out_of_process(dir, Some(path))
    }
}

/// Read a `REG_DWORD` (None if missing).
pub fn reg_dword(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let k = wide(key);
    let n = wide(name);
    let mut v: u32 = 0;
    let mut sz = 4u32;
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut sz),
        )
    };
    r.is_ok().then_some(v)
}

/// Read a `REG_SZ` (None if missing).
pub fn reg_string(root: HKEY, key: &str, name: &str) -> Option<String> {
    let k = wide(key);
    let n = wide(name);
    let mut buf = [0u16; 512];
    let mut sz = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            root,
            PCWSTR(k.as_ptr()),
            PCWSTR(n.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut sz),
        )
    };
    r.is_ok().then(|| from_wide(&buf))
}

/// Is Windows in dark mode for apps?
pub fn system_dark() -> bool {
    reg_dword(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .map(|v| v == 0)
    .unwrap_or(false)
}

/// Accent / colorization colour as `0xRRGGBB`.
pub fn accent_color() -> u32 {
    let mut c = 0u32;
    let mut opaque = windows::core::BOOL(0);
    if unsafe { DwmGetColorizationColor(&mut c, &mut opaque) }.is_ok() {
        c & 0xFF_FFFF
    } else {
        0x0078D4
    }
}

/// Is the foreground window a full-screen app or game (covering its whole monitor)? When
/// `mon` is given, only a full-screen window on that monitor counts.
pub fn foreground_is_fullscreen(mon: Option<HMONITOR>) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || fg == GetShellWindow() || fg == GetDesktopWindow() {
            return false;
        }
        let cls = class_name(fg);
        if cls == "WorkerW" || cls == "Progman" {
            return false;
        }
        // Click-through / no-activate overlays (screen recorders, assistants, Game Bar widgets)
        // may span the monitor but are not a full-screen app.
        let ex = GetWindowLongW(fg, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0) != 0 {
            return false;
        }
        let m = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
        if let Some(want) = mon {
            if want != m {
                return false;
            }
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return false;
        }
        let mut r = Default::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let mr = mi.rcMonitor;
        r.left <= mr.left && r.top <= mr.top && r.right >= mr.right && r.bottom >= mr.bottom
    }
}
