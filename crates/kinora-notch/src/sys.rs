//! Small Win32 helpers of the notch: wall-clock time, localized clock / date strings, sounds,
//! battery state.

use kinora_shell_core::{i18n, tr};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    GetDateFormatEx, GetLocaleInfoEx, GetTimeFormatEx, ENUM_DATE_FORMATS_FLAGS, LOCALE_IFIRSTDAYOFWEEK, LOCALE_ITIME, LOCALE_S1159, LOCALE_S2359, TIME_NOSECONDS,
};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_FLAGS, SND_NODEFAULT};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTimeAsFileTime};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime};
use windows::Win32::UI::WindowsAndMessaging::MB_ICONASTERISK;

use crate::logic::LocalClock;

const EPOCH_DIFF: u64 = 116_444_736_000_000_000; // 1601 → 1970 in 100 ns
const DAY_100NS: u64 = 864_000_000_000;

fn ft_u64(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}
fn u64_ft(u: u64) -> FILETIME {
    FILETIME { dwLowDateTime: u as u32, dwHighDateTime: (u >> 32) as u32 }
}

/// Now, UTC epoch seconds.
pub fn epoch_now() -> i64 {
    let u = ft_u64(unsafe { GetSystemTimeAsFileTime() });
    (u.saturating_sub(EPOCH_DIFF) / 10_000_000) as i64
}

/// Now as a FILETIME value (100 ns since 1601, UTC).
pub fn filetime_now() -> i64 {
    ft_u64(unsafe { GetSystemTimeAsFileTime() }) as i64
}

fn local_time(epoch: i64) -> Option<SYSTEMTIME> {
    if epoch <= 0 {
        return None;
    }
    let ft = u64_ft(epoch as u64 * 10_000_000 + EPOCH_DIFF);
    let mut utc = SYSTEMTIME::default();
    let mut out = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&ft, &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut out).ok()?;
    }
    Some(out)
}

fn local_to_epoch(lt: &SYSTEMTIME) -> i64 {
    let mut utc = SYSTEMTIME::default();
    let mut ft = FILETIME::default();
    unsafe {
        if TzSpecificLocalTimeToSystemTime(None, lt, &mut utc).is_err() || SystemTimeToFileTime(&utc, &mut ft).is_err() {
            return 0;
        }
    }
    (ft_u64(ft).saturating_sub(EPOCH_DIFF) / 10_000_000) as i64
}

fn add_days(st: SYSTEMTIME, days: i32) -> SYSTEMTIME {
    let mut ft = FILETIME::default();
    let mut r = st;
    unsafe {
        if SystemTimeToFileTime(&st, &mut ft).is_ok() {
            let u = (ft_u64(ft) as i64 + days as i64 * DAY_100NS as i64) as u64;
            let _ = FileTimeToSystemTime(&u64_ft(u), &mut r);
        }
    }
    r
}

/// Epoch of `hh:mm` local time `day_offset` days from today.
pub fn at_local(day_offset: i32, h: u32, m: u32) -> i64 {
    let mut st = unsafe { GetLocalTime() };
    st.wHour = h as u16;
    st.wMinute = m as u16;
    st.wSecond = 0;
    st.wMilliseconds = 0;
    if day_offset != 0 {
        st = add_days(st, day_offset);
    }
    local_to_epoch(&st)
}

/// The real clock for [`crate::logic::parse_quick`].
pub struct WinClock;
impl LocalClock for WinClock {
    fn now(&self) -> i64 {
        epoch_now()
    }
    fn at_local(&self, day_offset: i32, h: u32, m: u32) -> i64 {
        at_local(day_offset, h, m)
    }
}

fn locale_w() -> Vec<u16> {
    kinora_shell_core::util::wide(&i18n::locale())
}

fn time_of(st: &SYSTEMTIME) -> String {
    let loc = locale_w();
    let mut b = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR(loc.as_ptr()), TIME_NOSECONDS, Some(st), PCWSTR::null(), Some(&mut b)) };
    if n <= 0 {
        return format!("{}:{:02}", st.wHour, st.wMinute);
    }
    kinora_shell_core::util::from_wide(&b)
}

fn date_of(st: &SYSTEMTIME, fmt: &str) -> String {
    let loc = locale_w();
    let f = kinora_shell_core::util::wide(fmt);
    let mut b = [0u16; 96];
    let n = unsafe {
        GetDateFormatEx(PCWSTR(loc.as_ptr()), ENUM_DATE_FORMATS_FLAGS(0), Some(st), PCWSTR(f.as_ptr()), Some(&mut b), PCWSTR::null())
    };
    if n <= 0 {
        return format!("{}/{}", st.wDay, st.wMonth);
    }
    kinora_shell_core::util::from_wide(&b)
}

/// Current local time without seconds ("14:05", "2:05 PM").
pub fn time_now() -> String {
    time_of(&unsafe { GetLocalTime() })
}

/// Current local date: long `"dddd, d MMMM"` or short `"ddd d"`.
pub fn date_now(long: bool) -> String {
    date_of(&unsafe { GetLocalTime() }, if long { "dddd, d MMMM" } else { "ddd d" })
}

/// Milliseconds until the next minute starts (+40 ms).
pub fn ms_to_next_minute() -> u32 {
    let st = unsafe { GetLocalTime() };
    ((60 - st.wSecond as u32) * 1000).saturating_sub(st.wMilliseconds as u32) + 40
}

/// Locale-neutral local stamp of an epoch, `"2026-11-27 17:30"` (exports); `""` for 0.
pub fn fmt_stamp(epoch: i64) -> String {
    local_time(epoch)
        .map(|st| crate::logic::fmt_ymd_hm(st.wYear as u32, st.wMonth as u32, st.wDay as u32, st.wHour as u32, st.wMinute as u32))
        .unwrap_or_default()
}

/// Local clock string of an epoch.
pub fn fmt_clock(epoch: i64) -> String {
    local_time(epoch).map(|st| time_of(&st)).unwrap_or_default()
}

/// "Today" / "Tomorrow" / short date of an epoch.
pub fn fmt_day(epoch: i64) -> String {
    let Some(st) = local_time(epoch) else { return String::new() };
    let now = unsafe { GetLocalTime() };
    let day_num = |s: &SYSTEMTIME| {
        let d = SYSTEMTIME { wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0, ..*s };
        let mut f = FILETIME::default();
        unsafe {
            let _ = SystemTimeToFileTime(&d, &mut f);
        }
        (ft_u64(f) / DAY_100NS) as i64
    };
    match day_num(&st) - day_num(&now) {
        0 => tr("Today"),
        1 => tr("Tomorrow"),
        _ => date_of(&st, "ddd d MMM"),
    }
}

/// Short due text: "in 5 min", "17:30" (today), "Tomorrow 9:00", "Fri 28 Nov 9:00".
pub fn due_text(due: i64) -> String {
    if due == 0 {
        return String::new();
    }
    if let Some(m) = crate::logic::due_minutes(due, epoch_now()) {
        return kinora_shell_core::trf!("in %d min", m);
    }
    let (day, clk) = (fmt_day(due), fmt_clock(due));
    if day == tr("Today") {
        clk
    } else {
        format!("{day} {clk}")
    }
}

/// The Windows local time zone, for [`crate::alarms`] (current rules, DST included).
pub struct WinZone;

impl crate::alarms::Zone for WinZone {
    fn offset_at(&self, epoch: i64) -> i64 {
        match local_time(epoch) {
            Some(st) => {
                let day = crate::alarms::days_from_civil(st.wYear as i64, st.wMonth as u32, st.wDay as u32);
                day * 86_400 + st.wHour as i64 * 3600 + st.wMinute as i64 * 60 + st.wSecond as i64 - epoch
            }
            None => 0,
        }
    }
}

/// A Windows user-locale setting (`LOCALE_NAME_USER_DEFAULT`, with the user's own changes).
fn user_locale_info(lctype: u32) -> String {
    let mut b = [0u16; 32];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), lctype, Some(&mut b)) };
    if n <= 0 {
        return String::new();
    }
    kinora_shell_core::util::from_wide(&b)
}

/// Does Windows show a 12-hour clock (Settings → Time & language → Region format)?
pub fn clock_12h() -> bool {
    user_locale_info(LOCALE_ITIME) == "0"
}

/// Windows' AM / PM designators ("AM", "PM", "ص", "م", "ÖÖ", "ÖS"...).
pub fn am_pm() -> (String, String) {
    let (a, p) = (user_locale_info(LOCALE_S1159), user_locale_info(LOCALE_S2359));
    (if a.is_empty() { "AM".into() } else { a }, if p.is_empty() { "PM".into() } else { p })
}

/// First day of the week of the Windows region format: 0 = Sunday … 6 = Saturday.
pub fn first_weekday() -> u32 {
    // LOCALE_IFIRSTDAYOFWEEK: 0 = Monday … 6 = Sunday.
    user_locale_info(LOCALE_IFIRSTDAYOFWEEK).trim().parse::<u32>().map(|d| (d + 1) % 7).unwrap_or(1)
}

/// Local hour and minute now.
pub fn local_hm() -> (u32, u32) {
    let st = unsafe { GetLocalTime() };
    (st.wHour as u32, st.wMinute as u32)
}

/// Local weekday now, 0 = Sunday.
pub fn local_weekday() -> u32 {
    unsafe { GetLocalTime() }.wDayOfWeek as u32 % 7
}

/// `hh:mm` as Windows shows times (12 / 24 hours, AM / PM, the user's format).
pub fn fmt_hm(h: u32, m: u32) -> String {
    let st = SYSTEMTIME { wYear: 2001, wMonth: 1, wDay: 1, wHour: (h % 24) as u16, wMinute: (m % 60) as u16, ..Default::default() };
    let mut b = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, Some(&st), PCWSTR::null(), Some(&mut b)) };
    if n <= 0 {
        return format!("{h}:{m:02}");
    }
    kinora_shell_core::util::from_wide(&b)
}

/// Play a system sound alias asynchronously (falls back to the default notification sound,
/// then a beep).
pub fn sound(alias: &str) {
    let w = kinora_shell_core::util::wide(alias);
    let flags = SND_ALIAS | SND_ASYNC | SND_NODEFAULT;
    unsafe {
        if !PlaySoundW(PCWSTR(w.as_ptr()), None, flags).as_bool() {
            let d = kinora_shell_core::util::wide("SystemNotification");
            if !PlaySoundW(PCWSTR(d.as_ptr()), None, flags).as_bool() {
                let _ = MessageBeep(MB_ICONASTERISK);
            }
        }
    }
}

/// Stop a looping sound started by [`sound`].
pub fn stop_sound() {
    unsafe {
        let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
    }
}

/// `(on AC power, battery percent)`, `None` without a battery.
pub fn battery() -> Option<(bool, u32)> {
    let mut ps = SYSTEM_POWER_STATUS::default();
    unsafe { GetSystemPowerStatus(&mut ps) }.ok()?;
    if ps.BatteryFlag == 128 || ps.BatteryFlag == 255 || ps.BatteryLifePercent > 100 {
        return None;
    }
    Some((ps.ACLineStatus == 1, ps.BatteryLifePercent as u32))
}
