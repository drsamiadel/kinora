//! Time stamps: DOS / ZIP local wall-clock times ↔ `SystemTime` (through the Windows time zone
//! rules of that date), and the local date text shown in the archive browser.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 100 ns intervals between 1601-01-01 and 1970-01-01.
const EPOCH_DIFF: u64 = 116_444_736_000_000_000;

/// Local wall-clock time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    /// Year.
    pub year: u16,
    /// 1..=12.
    pub month: u8,
    /// 1..=31.
    pub day: u8,
    /// 0..=23.
    pub hour: u8,
    /// 0..=59.
    pub minute: u8,
    /// 0..=59.
    pub second: u8,
}

fn to_filetime_u64(t: SystemTime) -> Option<u64> {
    let d = t.duration_since(UNIX_EPOCH).ok()?;
    Some(EPOCH_DIFF + d.as_secs() * 10_000_000 + (d.subsec_nanos() / 100) as u64)
}

fn from_filetime_u64(ft: u64) -> Option<SystemTime> {
    let since = ft.checked_sub(EPOCH_DIFF)?;
    Some(UNIX_EPOCH + Duration::from_nanos(since.saturating_mul(100)))
}

/// `SystemTime` → local wall clock.
pub fn to_local(t: SystemTime) -> Option<Local> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
        let v = to_filetime_u64(t)?;
        let ft = FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 };
        let mut utc = SYSTEMTIME::default();
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        let mut loc = SYSTEMTIME::default();
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut loc).ok()?;
        Some(Local { year: loc.wYear, month: loc.wMonth as u8, day: loc.wDay as u8, hour: loc.wHour as u8, minute: loc.wMinute as u8, second: loc.wSecond as u8 })
    }
    #[cfg(not(windows))]
    {
        use chrono::{Datelike, Timelike};
        let d: chrono::DateTime<chrono::Local> = t.into();
        Some(Local { year: d.year() as u16, month: d.month() as u8, day: d.day() as u8, hour: d.hour() as u8, minute: d.minute() as u8, second: d.second() as u8 })
    }
}

/// Local wall clock → `SystemTime`.
pub fn from_local(l: Local) -> Option<SystemTime> {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows::Win32::System::Time::{SystemTimeToFileTime, TzSpecificLocalTimeToSystemTime};
        let loc = SYSTEMTIME { wYear: l.year, wMonth: l.month as u16, wDayOfWeek: 0, wDay: l.day as u16, wHour: l.hour as u16, wMinute: l.minute as u16, wSecond: l.second as u16, wMilliseconds: 0 };
        let mut utc = SYSTEMTIME::default();
        TzSpecificLocalTimeToSystemTime(None, &loc, &mut utc).ok()?;
        let mut ft = FILETIME::default();
        SystemTimeToFileTime(&utc, &mut ft).ok()?;
        from_filetime_u64(((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64)
    }
    #[cfg(not(windows))]
    {
        use chrono::TimeZone;
        let naive = chrono::NaiveDate::from_ymd_opt(l.year as i32, l.month as u32, l.day as u32)?.and_hms_opt(l.hour as u32, l.minute as u32, l.second as u32)?;
        // A wall-clock time skipped by a DST change has no instant; the earliest of two wins.
        let t = chrono::Local.from_local_datetime(&naive).earliest()?;
        Some(SystemTime::from(t))
    }
}

/// DOS date/time (as RAR and ZIP store it, local time) → `SystemTime`.
pub fn from_dos(date: u16, time: u16) -> Option<SystemTime> {
    let l = Local {
        year: 1980 + (date >> 9),
        month: ((date >> 5) & 0x0F) as u8,
        day: (date & 0x1F) as u8,
        hour: (time >> 11) as u8,
        minute: ((time >> 5) & 0x3F) as u8,
        second: ((time & 0x1F) * 2) as u8,
    };
    if !(1..=12).contains(&l.month) || l.day == 0 || l.hour > 23 || l.minute > 59 || l.second > 59 {
        return None;
    }
    from_local(l)
}

/// NT FILETIME value → `SystemTime`.
pub fn from_nt(ft: u64) -> Option<SystemTime> {
    if ft == 0 {
        return None;
    }
    from_filetime_u64(ft)
}

/// `2026-11-27 14:05` in local time.
pub fn display(t: SystemTime) -> String {
    match to_local(t) {
        Some(l) => format!("{:04}-{:02}-{:02} {:02}:{:02}", l.year, l.month, l.day, l.hour, l.minute),
        None => String::new(),
    }
}

/// Human size (`1.4 MB`).
pub fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < U.len() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_roundtrip() {
        let l = Local { year: 2024, month: 7, day: 15, hour: 13, minute: 45, second: 30 };
        let t = from_local(l).unwrap();
        assert_eq!(to_local(t).unwrap(), l);
        // DOS: 2024-07-15 13:45:30
        let date = ((2024 - 1980) << 9) | (7 << 5) | 15;
        let time = (13 << 11) | (45 << 5) | 15;
        assert_eq!(from_dos(date, time), Some(t));
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(fmt_size(12), "12 B");
    }
}
