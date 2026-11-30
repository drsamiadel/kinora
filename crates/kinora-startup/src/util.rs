//! Small Win32 helpers shared by the crate: registry access, file times, sizes, background
//! threads and the elevated helper (same pattern as `kinora-clean`'s `proc`, copied so this
//! crate does not depend on it).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

pub use kinora_shell_core::util::{from_wide, wide};

// ---- registry -------------------------------------------------------------------------------------

/// Registry hive of a startup entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Hive {
    /// `HKEY_CURRENT_USER`
    Hkcu,
    /// `HKEY_LOCAL_MACHINE` (writes need administrator rights)
    Hklm,
}

impl Hive {
    /// The predefined key.
    pub fn hkey(self) -> HKEY {
        match self {
            Hive::Hkcu => HKEY_CURRENT_USER,
            Hive::Hklm => HKEY_LOCAL_MACHINE,
        }
    }
    /// Short name (`HKCU` / `HKLM`).
    pub fn short(self) -> &'static str {
        match self {
            Hive::Hkcu => "HKCU",
            Hive::Hklm => "HKLM",
        }
    }
}

/// An open registry key (closed on drop). Always opened with the 64-bit view: WOW6432Node
/// paths are named explicitly.
pub struct Key(HKEY);

/// One registry value: (type, raw data).
pub type RegValue = (u32, Vec<u8>);

impl Key {
    /// Open `root\path` for reading (or reading + writing).
    pub fn open(root: HKEY, path: &str, write: bool) -> Option<Key> {
        let w = wide(path);
        let mut h = HKEY::default();
        let sam = if write { KEY_READ | KEY_SET_VALUE } else { KEY_READ };
        let r = unsafe { RegOpenKeyExW(root, PCWSTR(w.as_ptr()), Some(0), sam | KEY_WOW64_64KEY, &mut h) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    /// Open or create `root\path` for writing.
    pub fn create(root: HKEY, path: &str) -> Option<Key> {
        let w = wide(path);
        let mut h = HKEY::default();
        let r = unsafe { RegCreateKeyExW(root, PCWSTR(w.as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_READ | KEY_SET_VALUE | KEY_WOW64_64KEY, None, &mut h, None) };
        (r == ERROR_SUCCESS).then_some(Key(h))
    }

    /// Every value: (name, type, data).
    pub fn values(&self) -> Vec<(String, u32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut i = 0u32;
        loop {
            let mut name = vec![0u16; 16384];
            let mut nlen = name.len() as u32;
            let mut ty = 0u32;
            let mut dlen = 0u32;
            let r = unsafe { RegEnumValueW(self.0, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut ty), None, Some(&mut dlen)) };
            if r != ERROR_SUCCESS {
                break;
            }
            let n = String::from_utf16_lossy(&name[..nlen as usize]);
            let data = self.get(&n).map(|v| v.1).unwrap_or_default();
            out.push((n, ty, data));
            i += 1;
        }
        out
    }

    /// Names of the sub keys.
    pub fn subkeys(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut i = 0u32;
        loop {
            let mut name = vec![0u16; 512];
            let mut nlen = name.len() as u32;
            let r = unsafe { RegEnumKeyExW(self.0, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut nlen, None, None, None, None) };
            if r != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&name[..nlen as usize]));
            i += 1;
        }
        out
    }

    /// Read one value.
    pub fn get(&self, name: &str) -> Option<RegValue> {
        let n = wide(name);
        let mut ty = REG_VALUE_TYPE::default();
        let mut len = 0u32;
        let r = unsafe { RegQueryValueExW(self.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), None, Some(&mut len)) };
        if r != ERROR_SUCCESS {
            return None;
        }
        let mut buf = vec![0u8; len as usize + 2];
        let mut len2 = buf.len() as u32;
        let r = unsafe { RegQueryValueExW(self.0, PCWSTR(n.as_ptr()), None, Some(&mut ty), Some(buf.as_mut_ptr()), Some(&mut len2)) };
        if r != ERROR_SUCCESS {
            return None;
        }
        buf.truncate(len2 as usize);
        Some((ty.0, buf))
    }

    /// Read a DWORD value.
    pub fn dword(&self, name: &str) -> Option<u32> {
        let (ty, d) = self.get(name)?;
        (ty == REG_DWORD.0 && d.len() >= 4).then(|| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
    }

    /// Read a string value (`REG_SZ` / `REG_EXPAND_SZ`, not expanded).
    pub fn string(&self, name: &str) -> Option<String> {
        let (ty, d) = self.get(name)?;
        (ty == REG_SZ.0 || ty == REG_EXPAND_SZ.0).then(|| reg_text(&d))
    }

    /// Write one value. `Err(win32 code)` on failure.
    pub fn set(&self, name: &str, ty: u32, data: &[u8]) -> Result<(), u32> {
        let n = wide(name);
        let r = unsafe { RegSetValueExW(self.0, PCWSTR(n.as_ptr()), None, REG_VALUE_TYPE(ty), Some(data)) };
        if r == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(r.0)
        }
    }

    /// Delete one value (Ok when it is gone, also when it never existed).
    pub fn delete(&self, name: &str) -> Result<(), u32> {
        let n = wide(name);
        let r = unsafe { RegDeleteValueW(self.0, PCWSTR(n.as_ptr())) };
        if r == ERROR_SUCCESS || r.0 == 2 {
            Ok(())
        } else {
            Err(r.0)
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// `REG_SZ` bytes (UTF-16LE, maybe NUL-terminated) → text.
pub fn reg_text(d: &[u8]) -> String {
    let w: Vec<u16> = d.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    from_wide(&w)
}

/// Text → `REG_SZ` bytes (UTF-16LE with the terminating NUL).
pub fn reg_sz_bytes(s: &str) -> Vec<u8> {
    s.encode_utf16().chain(std::iter::once(0)).flat_map(|c| c.to_le_bytes()).collect()
}

/// `%VAR%` expansion.
pub fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let w = wide(s);
    let mut buf = vec![0u16; 32768];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(PCWSTR(w.as_ptr()), Some(&mut buf)) };
    if n == 0 || n as usize > buf.len() {
        return s.to_string();
    }
    from_wide(&buf)
}

// ---- time and sizes -------------------------------------------------------------------------------

/// Seconds since the Unix epoch.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// FILETIME (100 ns since 1601) of now.
pub fn filetime_now() -> u64 {
    116_444_736_000_000_000u64 + unix_now() * 10_000_000
}

/// Unix seconds → local "27 Nov 2026, 08:12" style text (system locale order).
pub fn fmt_local(unix: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    if unix == 0 {
        return String::new();
    }
    let ft = 116_444_736_000_000_000u64 + unix * 10_000_000;
    let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut utc = SYSTEMTIME::default();
    let mut loc = SYSTEMTIME::default();
    unsafe {
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).is_err() {
            return String::new();
        }
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", loc.wYear, loc.wMonth, loc.wDay, loc.wHour, loc.wMinute)
}

/// Human size (`1.2 GB`).
pub fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Human rate (`3.4 MB/s`, empty below 1 KB/s).
pub fn fmt_rate(bps: f64) -> String {
    if bps < 1024.0 {
        return String::new();
    }
    format!("{}/s", fmt_size(bps as u64))
}

// ---- processes / elevation -------------------------------------------------------------------------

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

static ABORT: AtomicBool = AtomicBool::new(false);

/// The app is quitting: stop waiting for elevated helpers.
pub fn abort_waits() {
    ABORT.store(true, Ordering::SeqCst);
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

/// Run this exe elevated with `args` (one UAC prompt, hidden) and wait for it. Worker threads only.
pub fn run_elevated_self(args: &str, timeout: Duration) -> Elevated {
    let exe = self_exe();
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

/// Puts the calling thread into background mode (low CPU + I/O priority) and initialises COM
/// (STA) for its lifetime.
pub struct Background(bool);

impl Background {
    /// Enter background mode.
    pub fn enter() -> Background {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            Background(com_init())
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

/// `CoInitializeEx` (STA). True when it must be balanced with `CoUninitialize`.
pub fn com_init() -> bool {
    unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED).is_ok() }
}

/// Select a file in Explorer (or open its folder).
pub fn reveal(path: &Path) {
    let p = path.to_string_lossy().to_string();
    if path.exists() {
        kinora_shell_core::util::open("explorer.exe", &format!("/select,{}", quote_arg(&p)), false);
    } else if let Some(dir) = path.parent().filter(|d| d.exists()) {
        kinora_shell_core::util::open(&dir.to_string_lossy(), "", false);
    }
}

/// Search the web for a file name (default browser).
pub fn search_web(term: &str) {
    let mut q = String::new();
    for b in format!("\"{term}\"").bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => q.push(b as char),
            b' ' => q.push('+'),
            _ => q.push_str(&format!("%{b:02X}")),
        }
    }
    kinora_shell_core::util::open(&format!("https://www.bing.com/search?q={q}"), "", false);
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
    }

    #[test]
    fn sizes() {
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_rate(100.0), "");
        assert_eq!(fmt_rate(2048.0), "2.0 KB/s");
    }

    #[test]
    fn reg_strings_round_trip() {
        let b = reg_sz_bytes("C:\\a b\\x.exe -y");
        assert_eq!(reg_text(&b), "C:\\a b\\x.exe -y");
    }
}
