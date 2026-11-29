//! # kinora-faith
//!
//! Prayer times (offline astronomical calculation, ten authorities, bundled city list, Windows
//! time zones), the Umm al-Qura Hijri date, adhkar from Hisn al-Muslim, a tasbeeh counter with
//! daily totals, the ayah of the day with Tafsir al-Muyassar, and adhan playback from the
//! user's own file. The GPUI view is `app/src/tools/prayer.rs`; the notch shows the next prayer,
//! alerts, adhkar, tasbeeh and the ayah (`crates/kinora-notch/src/faith.rs`).
//!
//! | Module | What |
//! |---|---|
//! | [`prayer`] | pure calculation (sun position, angles, Asr factor, high latitudes, methods) |
//! | [`cities`] | bundled cities (all Egyptian governorate capitals + major cities), search |
//! | [`tz`] | DST-correct UTC offsets from Windows time-zone keys |
//! | [`hijri`] | Umm al-Qura date (WinRT `Windows.Globalization.Calendar`), tabular fallback |
//! | [`adhkar`] | bundled adhkar sets with repetition counts |
//! | [`ayah`] | ayah of the day (deterministic per date), tafsir via the Quran cache |
//! | [`store`] | `faith.json`: tasbeeh totals, ayah history, shown notices |
//! | [`audio`] | adhan file / system sound / tasbeeh tick |
//!
//! ## Events (shell thread, `runtime::emit`)
//!
//! | Event | Payload | When |
//! |---|---|---|
//! | `"faith.prayer"` | `"<index>"` (0 Fajr, 2 Dhuhr … 5 Isha) | a prayer time arrived (alert mode not off) |
//! | `"faith.pre"` | `"<index>:<minutes>"` | the reminder before a prayer |
//! | `"faith.adhkar"` | set id (`morning`, `evening`, `after`, `sleep`) | adhkar reminder |
//! | `"faith.ayah"` | `""` | today's ayah is loaded and should be shown |
//! | `"faith.tasbeeh"` | `""` | the tasbeeh hotkey was pressed |
//! | `"faith.changed"` | `""` | location / method / settings changed (times differ) |
//!
//! Without the notch the module falls back to `services::notify` for alerts and opens the
//! hub tool for the tasbeeh hotkey.

pub mod adhkar;
pub mod audio;
pub mod ayah;
pub mod cities;
pub mod hijri;
mod module;
pub mod prayer;
pub mod store;
#[cfg(windows)]
pub mod tz;
#[cfg(not(windows))]
#[path = "tz_mac.rs"]
pub mod tz;

use kinora_shell_core::{i18n, settings, Module};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Foundation::SYSTEMTIME;
#[cfg(windows)]
use windows::Win32::Globalization::{GetTimeFormatEx, TIME_NOSECONDS};

pub use module::{FaithModule, PAGE};
use prayer::{Asr, HighLat, Method, Params};

/// Settings keys (`shell.json`).
pub mod keys {
    /// City id from [`crate::cities`], `"manual"` for coordinates, `""` = guess from the time zone.
    pub const CITY: &str = "faith.city";
    /// Manual latitude.
    pub const LAT: &str = "faith.lat";
    /// Manual longitude.
    pub const LON: &str = "faith.lon";
    /// Manual time-zone key (`""` = this PC's zone).
    pub const TZ: &str = "faith.tz";
    /// Method: 0 automatic, else index into [`crate::prayer::METHODS`] + 1.
    pub const METHOD: &str = "faith.method";
    /// Asr: 0 standard, 1 Hanafi.
    pub const ASR: &str = "faith.asr";
    /// High latitudes: 0 automatic (angle-based), 1 none, 2 middle of the night, 3 one seventh, 4 angle-based.
    pub const HIGH_LAT: &str = "faith.highLat";
    /// Hijri adjustment in days (−2..2).
    pub const HIJRI_ADJ: &str = "faith.hijriAdj";
    /// Alert per prayer prefix: `faith.alert.fajr` … 0 adhan, 1 silent notice (default), 2 off.
    pub const ALERT: &str = "faith.alert.";
    /// Adhan sound: 0 short system sound, 1 my audio file.
    pub const ADHAN_SOUND: &str = "faith.adhanSound";
    /// Path of the user's adhan file.
    pub const ADHAN_FILE: &str = "faith.adhanFile";
    /// Adhan volume 0..100.
    pub const ADHAN_VOLUME: &str = "faith.adhanVolume";
    /// Minutes before each prayer for a reminder (0 = off).
    pub const PRE: &str = "faith.pre";
    /// Next prayer next to the notch clock.
    pub const NOTCH_CHIP: &str = "faith.notchChip";
    /// Adhkar reminder prefix: `faith.adhkar.morning`, `.evening`, `.after`, `.sleep`.
    pub const ADHKAR: &str = "faith.adhkar.";
    /// Bed time for the sleep adhkar reminder (`"HH:MM"`).
    pub const SLEEP_AT: &str = "faith.sleepAt";
    /// Ayah of the day on.
    pub const AYAH: &str = "faith.ayah";
    /// When: 0 first use of the PC after Fajr, 1 at [`AYAH_AT`].
    pub const AYAH_WHEN: &str = "faith.ayahWhen";
    /// Set time of the ayah (`"HH:MM"`).
    pub const AYAH_AT: &str = "faith.ayahAt";
    /// Tasbeeh hotkey (default none).
    pub const TASBEEH_HOTKEY: &str = "faith.tasbeehHotkey";
    /// Tasbeeh target: 0 → 33, 1 → 99, 2 → 100, 3 → custom.
    pub const TASBEEH_TARGET: &str = "faith.tasbeehTarget";
    /// Custom tasbeeh target.
    pub const TASBEEH_CUSTOM: &str = "faith.tasbeehCustom";
    /// Tick sound on each count.
    pub const TASBEEH_SOUND: &str = "faith.tasbeehSound";
}

/// Prayer names (English, translated by the UI), index = position in [`prayer::Times::all`].
pub const NAMES: [&str; 6] = ["Fajr", "Sunrise", "Dhuhr", "Asr", "Maghrib", "Isha"];
/// Settings-key suffix of each time.
pub const KEYS: [&str; 6] = ["fajr", "sunrise", "dhuhr", "asr", "maghrib", "isha"];
/// The five prayers (indices into [`NAMES`]).
pub const PRAYERS: [usize; 5] = [0, 2, 3, 4, 5];

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(FaithModule::default())]
}

// ---- location ------------------------------------------------------------------------------------

/// Where the times are calculated for.
#[derive(Clone, Debug, PartialEq)]
pub struct Location {
    /// City id or `"manual"`.
    pub id: String,
    /// Display name in the UI language.
    pub name: String,
    /// Latitude.
    pub lat: f64,
    /// Longitude.
    pub lon: f64,
    /// Windows time-zone key (`""` = this PC's zone).
    pub tz: String,
    /// Country code (`""` when unknown).
    pub cc: String,
    /// Picked automatically from the PC's time zone (the user has not chosen yet).
    pub guessed: bool,
}

/// A city's name in the UI language.
pub fn city_name(c: &cities::City) -> String {
    match i18n::code() {
        "ar" => c.ar.to_owned(),
        "tr" if !c.tr.is_empty() => c.tr.to_owned(),
        _ => c.en.to_owned(),
    }
}

fn from_city(c: &cities::City, guessed: bool) -> Location {
    Location { id: c.id.into(), name: city_name(c), lat: c.lat, lon: c.lon, tz: c.tz.into(), cc: c.cc.into(), guessed }
}

/// The current location (chosen city, manual coordinates, or a guess from the time zone).
pub fn location() -> Location {
    let id = settings::get_str(keys::CITY, "");
    if id == "manual" {
        let tz = settings::get_str(keys::TZ, "");
        let tz = if tz::known(&tz) { tz } else { String::new() };
        let zone = if tz.is_empty() { tz::system_key() } else { tz.clone() };
        let cc = cities::first_in_tz(&zone).map(|c| c.cc.to_owned()).unwrap_or_default();
        let (lat, lon) = (settings::get_num(keys::LAT, 0.0).clamp(-90.0, 90.0), settings::get_num(keys::LON, 0.0).clamp(-180.0, 180.0));
        return Location { id, name: format!("{lat:.4}, {lon:.4}"), lat, lon, tz, cc, guessed: false };
    }
    if let Some(c) = cities::by_id(&id) {
        return from_city(c, false);
    }
    let c = cities::first_in_tz(&tz::system_key()).or_else(|| cities::by_id("sa-mecca")).unwrap_or(&cities::CITIES[0]);
    from_city(c, true)
}

/// Choose a bundled city.
pub fn set_city(id: &str) {
    settings::set_str(keys::CITY, id);
}

/// Use coordinates (and a time-zone key, `""` = this PC's).
pub fn set_manual(lat: f64, lon: f64, tz: &str) {
    settings::set_num(keys::LAT, lat);
    settings::set_num(keys::LON, lon);
    settings::set_str(keys::TZ, tz);
    settings::set_str(keys::CITY, "manual");
}

/// The method in use (resolves "automatic" from the country).
pub fn method_for(loc: &Location) -> Method {
    let i = settings::get_int(keys::METHOD, 0);
    if i >= 1 && (i as usize) <= prayer::METHODS.len() {
        return prayer::METHODS[i as usize - 1];
    }
    if loc.cc.is_empty() {
        Method::Mwl
    } else {
        Method::for_country(&loc.cc)
    }
}

/// Calculation parameters from the settings.
pub fn params_for(loc: &Location) -> Params {
    let mut p = Params::new(method_for(loc));
    p.asr = if settings::get_int(keys::ASR, 0) == 1 { Asr::Hanafi } else { Asr::Standard };
    p.high_lat = match settings::get_int(keys::HIGH_LAT, 0) {
        1 => HighLat::None,
        2 => HighLat::MiddleOfNight,
        3 => HighLat::OneSeventh,
        _ => HighLat::AngleBased,
    };
    for (i, k) in KEYS.iter().enumerate() {
        p.adjust[i] = settings::get_num(&format!("faith.adj.{k}"), 0.0).clamp(-60.0, 60.0).round();
    }
    p
}

// ---- days ------------------------------------------------------------------------------------------

/// One day's times.
#[derive(Clone, Debug, PartialEq)]
pub struct Day {
    /// Local civil date at the location.
    pub date: (i32, u32, u32),
    /// UTC epoch seconds of Fajr, sunrise, Dhuhr, Asr, Maghrib, Isha (0 = the sun never gets there).
    pub times: [i64; 6],
    /// Local minutes after midnight of each time (−1 = missing).
    pub local: [i64; 6],
}

/// `YYYY-MM-DD`.
pub fn date_key(d: (i32, u32, u32)) -> String {
    format!("{:04}-{:02}-{:02}", d.0, d.1, d.2)
}

/// Times of a local date at `loc`.
pub fn day_at(loc: &Location, date: (i32, u32, u32)) -> Day {
    let mut p = params_for(loc);
    let (y, m, d) = date;
    let base = prayer::days_from_civil(y, m, d) * 86_400;
    let off = tz::offset_min(&loc.tz, base + 43_200 - (loc.lon / 15.0 * 3600.0) as i64);
    if p.method == Method::UmmAlQura {
        p.ramadan = hijri::today_for(y, m, d).month == 9;
    }
    let t = prayer::compute(y, m, d, loc.lat, loc.lon, off as f64 / 60.0, &p);
    let mut times = [0i64; 6];
    let mut local = [-1i64; 6];
    for (i, h) in t.all().iter().enumerate() {
        if let Some(min) = prayer::to_minutes(*h) {
            local[i] = min;
            times[i] = base + min * 60 - off as i64 * 60;
        }
    }
    Day { date, times, local }
}

/// Local date at `loc` now.
pub fn today_date(loc: &Location) -> (i32, u32, u32) {
    tz::local_parts(&loc.tz, tz::now()).0
}

/// Today's times at the current location.
pub fn today() -> Day {
    let loc = location();
    day_at(&loc, today_date(&loc))
}

/// Next of the five prayers from now: (index into [`NAMES`], epoch). Looks into tomorrow.
pub fn next_prayer() -> Option<(usize, i64)> {
    let loc = location();
    let now = tz::now();
    let d = today_date(&loc);
    let today = day_at(&loc, d);
    if let Some(i) = PRAYERS.iter().copied().find(|&i| today.times[i] > now) {
        return Some((i, today.times[i]));
    }
    let tomorrow = prayer::civil_from_days(prayer::days_from_civil(d.0, d.1, d.2) + 1);
    let t = day_at(&loc, tomorrow);
    PRAYERS.iter().copied().find(|&i| t.times[i] > now).map(|i| (i, t.times[i]))
}

/// The prayer whose time it is now (last one that started today, within `window` seconds).
pub fn current_prayer(window: i64) -> Option<usize> {
    let day = today();
    let now = tz::now();
    PRAYERS.iter().copied().rev().find(|&i| day.times[i] != 0 && day.times[i] <= now && now - day.times[i] < window)
}

/// Clock text of local minutes after midnight in the UI locale ("15:44", "3:44 PM").
#[cfg(not(windows))]
pub fn fmt_hm(minutes: i64) -> String {
    if minutes < 0 {
        return "--:--".into();
    }
    let m = minutes.rem_euclid(1440);
    #[cfg(target_os = "macos")]
    if let Some(s) = mac::short_time(m / 60, m % 60) {
        return s;
    }
    format!("{:02}:{:02}", m / 60, m % 60)
}

/// Clock text of local minutes after midnight in the UI locale ("15:44", "3:44 PM").
#[cfg(windows)]
pub fn fmt_hm(minutes: i64) -> String {
    if minutes < 0 {
        return "--:--".into();
    }
    let m = minutes.rem_euclid(1440);
    let st = SYSTEMTIME { wYear: 2026, wMonth: 1, wDay: 1, wHour: (m / 60) as u16, wMinute: (m % 60) as u16, ..Default::default() };
    let loc: Vec<u16> = i18n::locale().encode_utf16().chain([0]).collect();
    let mut b = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR(loc.as_ptr()), TIME_NOSECONDS, Some(&st), PCWSTR::null(), Some(&mut b)) };
    if n <= 1 {
        return format!("{:02}:{:02}", m / 60, m % 60);
    }
    String::from_utf16_lossy(&b[..(n - 1) as usize])
}

/// Countdown text: `"1:23"` (hours:minutes) or `"0:07"`; seconds are rounded up to a minute.
pub fn fmt_countdown(secs: i64) -> String {
    let m = (secs.max(0) + 59) / 60;
    format!("{}:{:02}", m / 60, m % 60)
}

/// Today's Hijri date (with the user's adjustment) at the current location.
pub fn hijri_today() -> hijri::Hijri {
    let d = today_date(&location());
    hijri::today_for(d.0, d.1, d.2)
}

/// Today's key at the current location.
pub fn today_key() -> String {
    date_key(today_date(&location()))
}

// ---- tasbeeh -------------------------------------------------------------------------------------

/// Target of one tasbeeh round.
pub fn tasbeeh_target() -> u32 {
    match settings::get_int(keys::TASBEEH_TARGET, 0) {
        1 => 99,
        2 => 100,
        3 => settings::get_num(keys::TASBEEH_CUSTOM, 33.0).clamp(1.0, 100_000.0) as u32,
        _ => 33,
    }
}

/// Count `n` (adds to today's total; optional tick). Returns today's total.
pub fn tasbeeh_add(n: u32) -> u32 {
    if settings::get_bool(keys::TASBEEH_SOUND, false) {
        audio::tick();
    }
    store::tasbeeh_add(&today_key(), n)
}

/// Today's tasbeeh total.
pub fn tasbeeh_today() -> u32 {
    store::tasbeeh_on(&today_key())
}

/// Parse `"HH:MM"` to minutes after midnight.
pub fn parse_hm(s: &str) -> Option<i64> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m) = (h.trim().parse::<i64>().ok()?, m.trim().parse::<i64>().ok()?);
    ((0..24).contains(&h) && (0..60).contains(&m)).then_some(h * 60 + m)
}

/// macOS: the user's clock format and Umm al-Qura dates from Foundation.
#[cfg(target_os = "macos")]
pub(crate) mod mac {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::msg_send;
    use objc2_foundation::NSString;

    fn cls(n: &std::ffi::CStr) -> Option<&'static AnyClass> {
        AnyClass::get(n)
    }

    fn utc() -> Option<Retained<AnyObject>> {
        unsafe { msg_send![cls(c"NSTimeZone")?, timeZoneWithName: &*NSString::from_str("UTC")] }
    }

    /// "15:44" / "3:44 PM" / "٣:٤٤ م" as macOS shows short times for the user's locale.
    pub fn short_time(h: i64, m: i64) -> Option<String> {
        unsafe {
            let f: Retained<AnyObject> = msg_send![cls(c"NSDateFormatter")?, new];
            let _: () = msg_send![&*f, setDateStyle: 0usize];
            let _: () = msg_send![&*f, setTimeStyle: 1usize]; // short
            let tz = utc()?;
            let _: () = msg_send![&*f, setTimeZone: &*tz];
            let date: Retained<AnyObject> = msg_send![cls(c"NSDate")?, dateWithTimeIntervalSince1970: (h * 3600 + m * 60) as f64];
            let s: Option<Retained<NSString>> = msg_send![&*f, stringFromDate: &*date];
            s.map(|s| s.to_string())
        }
    }

    /// Umm al-Qura (year, month, day) of noon UTC on `days` since 1970-01-01.
    pub fn umm_al_qura(days: i64) -> Option<(i32, u32, u32)> {
        unsafe {
            let ident = NSString::from_str("islamic-umalqura");
            let cal: Option<Retained<AnyObject>> = msg_send![cls(c"NSCalendar")?, calendarWithIdentifier: &*ident];
            let cal = cal?;
            let tz = utc()?;
            let _: () = msg_send![&*cal, setTimeZone: &*tz];
            let date: Retained<AnyObject> = msg_send![cls(c"NSDate")?, dateWithTimeIntervalSince1970: (days * 86_400 + 43_200) as f64];
            let y: isize = msg_send![&*cal, component: 4usize, fromDate: &*date];
            let mo: isize = msg_send![&*cal, component: 8usize, fromDate: &*date];
            let d: isize = msg_send![&*cal, component: 16usize, fromDate: &*date];
            (y > 0 && (1..=12).contains(&mo) && (1..=30).contains(&d)).then_some((y as i32, mo as u32, d as u32))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(fmt_countdown(83 * 60), "1:23");
        assert_eq!(fmt_countdown(61), "0:02");
        assert_eq!(parse_hm("22:30"), Some(1350));
        assert_eq!(parse_hm("24:00"), None);
        assert_eq!(date_key((2026, 1, 5)), "2026-01-05");
    }

    #[test]
    fn cairo_day_epochs() {
        let loc = from_city(cities::by_id("eg-cairo").unwrap(), false);
        let d = day_at(&loc, (2026, 1, 15));
        // Fajr 05:21 local (UTC+2) = 03:21 UTC.
        let fajr_utc = prayer::days_from_civil(2026, 1, 15) * 86_400 + 3 * 3600 + 21 * 60;
        assert!((d.times[0] - fajr_utc).abs() <= 120, "{}", d.times[0] - fajr_utc);
        assert!(d.times.windows(2).all(|w| w[0] < w[1]));
    }
}
