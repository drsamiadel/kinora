//! Small Win32 / WinRT readers for the tools: CPU load, memory, drives, battery, the Windows
//! media session (GSMTC), local time formatting, random bytes.

use std::time::Duration;

use serde_json::{json, Value};
use windows::core::PCWSTR;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

/// COM (MTA) for the calling thread while alive.
pub struct Com(bool);

impl Com {
    /// Initialise COM on this thread.
    pub fn init() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

fn cpu_times() -> Option<(u64, u64)> {
    let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
    // kernel time includes idle time
    Some((ft(idle), ft(kernel) + ft(user)))
}

/// CPU load (%) measured over `over`.
pub fn cpu_load(over: Duration) -> Option<f64> {
    let (i0, t0) = cpu_times()?;
    std::thread::sleep(over);
    let (i1, t1) = cpu_times()?;
    let total = t1.saturating_sub(t0);
    if total == 0 {
        return None;
    }
    Some(((1.0 - i1.saturating_sub(i0) as f64 / total as f64) * 100.0).clamp(0.0, 100.0))
}

/// `(used, total)` physical memory in bytes and the load %.
pub fn memory() -> Option<(u64, u64, u32)> {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    unsafe { GlobalMemoryStatusEx(&mut m) }.ok()?;
    Some((m.ullTotalPhys - m.ullAvailPhys, m.ullTotalPhys, m.dwMemoryLoad))
}

/// Free / total bytes of every fixed drive: `[{drive, free, total}]`.
pub fn drives() -> Vec<Value> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let root = format!("{}:\\", (b'A' + i as u8) as char);
        let w: Vec<u16> = root.encode_utf16().chain([0]).collect();
        // DRIVE_FIXED = 3
        if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } != 3 {
            continue;
        }
        let (mut free, mut total) = (0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), Some(&mut total), None) }.is_ok() {
            out.push(json!({"drive": root, "free": gb(free), "total": gb(total), "free_pct": pct(free, total)}));
        }
    }
    out
}

/// Bytes → "12.3 GB" style text.
pub fn size_text(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn gb(b: u64) -> String {
    size_text(b)
}

fn pct(a: u64, b: u64) -> u64 {
    if b == 0 {
        0
    } else {
        a * 100 / b
    }
}

/// Battery: `null` on desktops.
pub fn battery() -> Value {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() || s.BatteryFlag == 128 || s.BatteryFlag == 255 {
        return Value::Null;
    }
    json!({
        "percent": if s.BatteryLifePercent <= 100 { Value::from(s.BatteryLifePercent) } else { Value::Null },
        "plugged_in": s.ACLineStatus == 1,
        "minutes_left": if s.BatteryLifeTime != u32::MAX { Value::from(s.BatteryLifeTime / 60) } else { Value::Null },
    })
}

/// Local `YYYY-MM-DD HH:MM` of a UTC epoch (seconds).
pub fn local_time(epoch: i64) -> String {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let t = (epoch.max(0) as u64) * 10_000_000 + 116_444_736_000_000_000;
    let f = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
    let (mut utc, mut loc) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    unsafe {
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).is_err() {
            return String::new();
        }
    }
    format!("{:04}-{:02}-{:02} {:02}:{:02}", loc.wYear, loc.wMonth, loc.wDay, loc.wHour, loc.wMinute)
}

/// Seconds since the Unix epoch.
pub fn epoch_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `n` cryptographically random bytes.
pub fn random_bytes(n: usize) -> Option<Vec<u8>> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut b = vec![0u8; n];
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok().ok()?;
    Some(b)
}

// ---- Windows media session (GSMTC) -----------------------------------------------------------

fn media_session() -> Option<windows::Media::Control::GlobalSystemMediaTransportControlsSession> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as M;
    let m = M::RequestAsync().ok()?.join().ok()?;
    m.GetCurrentSession().ok()
}

/// The current Windows media session: `{app, title, artist, status}` or `null`.
pub fn media_now() -> Value {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackStatus as S;
    let Some(s) = media_session() else { return Value::Null };
    let app = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    let (title, artist) = s
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|op| op.join().ok())
        .map(|p| (p.Title().map(|h| h.to_string()).unwrap_or_default(), p.Artist().map(|h| h.to_string()).unwrap_or_default()))
        .unwrap_or_default();
    let status = s.GetPlaybackInfo().ok().and_then(|i| i.PlaybackStatus().ok()).map(|st| match st {
        S::Playing => "playing",
        S::Paused => "paused",
        S::Stopped => "stopped",
        S::Changing => "changing",
        S::Opened => "opened",
        _ => "closed",
    });
    json!({"app": app, "title": title, "artist": artist, "status": status.unwrap_or("unknown")})
}

/// Pause the current Windows media session. True when it accepted.
pub fn media_pause() -> bool {
    media_session().and_then(|s| s.TryPauseAsync().ok()).and_then(|op| op.join().ok()).unwrap_or(false)
}
