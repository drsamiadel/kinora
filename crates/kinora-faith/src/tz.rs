//! Time zones through Windows (offline, DST-correct): UTC offset of a Windows time-zone key
//! at an instant, the system zone's key, now.

use std::collections::HashMap;
use std::sync::LazyLock;

use parking_lot::Mutex;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Time::{
    EnumDynamicTimeZoneInformation, FileTimeToSystemTime, GetDynamicTimeZoneInformation, GetTimeZoneInformationForYear, SystemTimeToTzSpecificLocalTime,
    DYNAMIC_TIME_ZONE_INFORMATION, TIME_ZONE_INFORMATION,
};

use crate::prayer::days_from_civil;

const EPOCH_DIFF: u64 = 116_444_736_000_000_000;

/// Now, UTC epoch seconds.
pub fn now() -> i64 {
    let f = unsafe { GetSystemTimeAsFileTime() };
    let u = ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    (u.saturating_sub(EPOCH_DIFF) / 10_000_000) as i64
}

fn key_of(d: &DYNAMIC_TIME_ZONE_INFORMATION) -> String {
    let n = d.TimeZoneKeyName.iter().position(|c| *c == 0).unwrap_or(d.TimeZoneKeyName.len());
    String::from_utf16_lossy(&d.TimeZoneKeyName[..n])
}

/// The system time zone's key ("Egypt Standard Time").
pub fn system_key() -> String {
    let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
    unsafe { GetDynamicTimeZoneInformation(&mut d) };
    key_of(&d)
}

static ZONES: LazyLock<Mutex<HashMap<String, Option<DYNAMIC_TIME_ZONE_INFORMATION>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn find_zone(key: &str) -> Option<DYNAMIC_TIME_ZONE_INFORMATION> {
    if let Some(z) = ZONES.lock().get(key) {
        return *z;
    }
    let mut found = None;
    for i in 0..1000u32 {
        let mut d = DYNAMIC_TIME_ZONE_INFORMATION::default();
        if unsafe { EnumDynamicTimeZoneInformation(i, &mut d) } != 0 {
            break;
        }
        if key_of(&d).eq_ignore_ascii_case(key) {
            found = Some(d);
            break;
        }
    }
    ZONES.lock().insert(key.to_owned(), found);
    found
}

/// Is `key` a time zone Windows knows?
pub fn known(key: &str) -> bool {
    key.is_empty() || find_zone(key).is_some()
}

fn epoch_to_st(epoch: i64) -> Option<SYSTEMTIME> {
    let u = (epoch.max(0) as u64) * 10_000_000 + EPOCH_DIFF;
    let ft = FILETIME { dwLowDateTime: u as u32, dwHighDateTime: (u >> 32) as u32 };
    let mut st = SYSTEMTIME::default();
    unsafe { FileTimeToSystemTime(&ft, &mut st) }.ok()?;
    Some(st)
}

fn st_epoch(st: &SYSTEMTIME) -> i64 {
    days_from_civil(st.wYear as i32, st.wMonth as u32, st.wDay as u32) * 86_400 + st.wHour as i64 * 3600 + st.wMinute as i64 * 60 + st.wSecond as i64
}

/// UTC offset in minutes of zone `key` (`""` = the system zone) at `epoch`.
pub fn offset_min(key: &str, epoch: i64) -> i32 {
    let Some(utc) = epoch_to_st(epoch) else { return 0 };
    let mut local = SYSTEMTIME::default();
    let ok = if key.is_empty() {
        unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut local) }.is_ok()
    } else {
        match find_zone(key) {
            Some(d) => {
                let mut tzi = TIME_ZONE_INFORMATION::default();
                unsafe { GetTimeZoneInformationForYear(utc.wYear, Some(&d), &mut tzi) }.is_ok()
                    && unsafe { SystemTimeToTzSpecificLocalTime(Some(&tzi), &utc, &mut local) }.is_ok()
            }
            None => unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut local) }.is_ok(),
        }
    };
    if !ok {
        return 0;
    }
    ((st_epoch(&local) - st_epoch(&utc)) / 60) as i32
}

/// Local civil date and minutes after midnight in zone `key` at `epoch`.
pub fn local_parts(key: &str, epoch: i64) -> ((i32, u32, u32), i64) {
    let l = epoch + offset_min(key, epoch) as i64 * 60;
    let days = l.div_euclid(86_400);
    (crate::prayer::civil_from_days(days), l.rem_euclid(86_400) / 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_of_known_zones() {
        // 2026-01-15 12:00 UTC and 2026-06-21 12:00 UTC.
        let jan = days_from_civil(2026, 1, 15) * 86_400 + 43_200;
        let jun = days_from_civil(2026, 6, 21) * 86_400 + 43_200;
        assert_eq!(offset_min("Arab Standard Time", jan), 180);
        assert_eq!(offset_min("Turkey Standard Time", jun), 180);
        assert_eq!(offset_min("GMT Standard Time", jan), 0);
        assert_eq!(offset_min("GMT Standard Time", jun), 60);
        assert_eq!(offset_min("Egypt Standard Time", jan), 120);
        assert!(!system_key().is_empty());
        assert!(known("Egypt Standard Time") && !known("Nowhere Standard Time"));
    }
}
