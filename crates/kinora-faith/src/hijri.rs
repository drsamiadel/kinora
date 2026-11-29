//! Hijri date: the Umm al-Qura calendar from Windows (`Windows.Globalization.Calendar` with the
//! `UmAlQuraCalendar` system, offline, supported 1900–2077), falling back to the arithmetical
//! (tabular, "Kuwaiti") calendar outside that range or if WinRT is unavailable. The user's ±1
//! day adjustment (`faith.hijriAdj`) moves the Gregorian date before converting, so month starts
//! shift the way a local moon sighting does.

#[cfg(windows)]
use windows::Foundation::DateTime;
#[cfg(windows)]
use windows::Globalization::{Calendar, CalendarIdentifiers};
#[cfg(windows)]
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::prayer::days_from_civil;

/// A Hijri date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hijri {
    /// Year AH.
    pub year: i32,
    /// Month 1..=12 (9 = Ramadan).
    pub month: u32,
    /// Day 1..=30.
    pub day: u32,
}

/// Month names: (English, Arabic, Turkish).
pub const MONTHS: [(&str, &str, &str); 12] = [
    ("Muharram", "محرم", "Muharrem"),
    ("Safar", "صفر", "Safer"),
    ("Rabi al-Awwal", "ربيع الأول", "Rebiülevvel"),
    ("Rabi al-Thani", "ربيع الآخر", "Rebiülahir"),
    ("Jumada al-Ula", "جمادى الأولى", "Cemaziyelevvel"),
    ("Jumada al-Akhirah", "جمادى الآخرة", "Cemaziyelahir"),
    ("Rajab", "رجب", "Recep"),
    ("Sha'ban", "شعبان", "Şaban"),
    ("Ramadan", "رمضان", "Ramazan"),
    ("Shawwal", "شوال", "Şevval"),
    ("Dhu al-Qadah", "ذو القعدة", "Zilkade"),
    ("Dhu al-Hijjah", "ذو الحجة", "Zilhicce"),
];

impl Hijri {
    /// "26 Rajab 1447 AH" / "26 رجب 1447 هـ" / "26 Recep 1447" for a UI language code.
    pub fn format(&self, lang: &str) -> String {
        let (en, ar, tr) = MONTHS[(self.month.clamp(1, 12) - 1) as usize];
        match lang {
            "ar" => format!("{} {} {} هـ", self.day, ar, self.year),
            "tr" => format!("{} {} {}", self.day, tr, self.year),
            _ => format!("{} {} {} AH", self.day, en, self.year),
        }
    }
}

#[cfg(windows)]
const FILETIME_EPOCH_DAYS: i64 = 134_774; // 1601-01-01 → 1970-01-01

#[cfg(windows)]
fn winrt(days: i64) -> windows::core::Result<Hijri> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let c = Calendar::new()?;
    c.ChangeTimeZone(&windows::core::HSTRING::from("UTC"))?;
    // Noon UTC of that civil date.
    let ut = (days + FILETIME_EPOCH_DAYS) * 864_000_000_000 + 432_000_000_000;
    c.SetDateTime(DateTime { UniversalTime: ut })?;
    c.ChangeCalendarSystem(&CalendarIdentifiers::UmAlQura()?)?;
    Ok(Hijri { year: c.Year()?, month: c.Month()? as u32, day: c.Day()? as u32 })
}

/// Tabular Islamic calendar: Julian day of a Hijri date (Kuwaiti algorithm).
fn tabular_to_jd(y: i32, m: u32, d: u32) -> f64 {
    d as f64 + (29.5 * (m as f64 - 1.0)).ceil() + (y as f64 - 1.0) * 354.0 + ((3.0 + 11.0 * y as f64) / 30.0).floor() + 1948439.5 - 1.0
}

/// Tabular Islamic date of days since 1970-01-01.
pub fn tabular(days: i64) -> Hijri {
    let jd = days as f64 + 2440587.5;
    let jd = jd.floor() + 0.5;
    let y = ((30.0 * (jd - 1948439.5) + 10646.0) / 10631.0).floor() as i32;
    let m = (((jd - (29.0 + tabular_to_jd(y, 1, 1))) / 29.5).ceil() + 1.0).clamp(1.0, 12.0) as u32;
    let d = (jd - tabular_to_jd(y, m, 1) + 1.0) as u32;
    Hijri { year: y, month: m, day: d }
}

/// Hijri (Umm al-Qura) date of a Gregorian date, after moving it by `adjust` days.
pub fn from_gregorian(y: i32, m: u32, d: u32, adjust: i32) -> Hijri {
    let days = days_from_civil(y, m, d) + adjust as i64;
    #[cfg(windows)]
    return winrt(days).unwrap_or_else(|_| tabular(days));
    #[cfg(target_os = "macos")]
    return crate::mac::umm_al_qura(days).map(|(year, month, day)| Hijri { year, month, day }).unwrap_or_else(|| tabular(days));
    #[cfg(not(any(windows, target_os = "macos")))]
    return tabular(days);
}

/// With the user's adjustment (`faith.hijriAdj`, clamped to ±2).
pub fn today_for(y: i32, m: u32, d: u32) -> Hijri {
    let adj = kinora_shell_core::settings::get_int(crate::keys::HIJRI_ADJ, 0).clamp(-2, 2);
    from_gregorian(y, m, d, adj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn umm_al_qura_known_dates() {
        // Published Umm al-Qura month starts.
        assert_eq!(from_gregorian(2025, 3, 1, 0), Hijri { year: 1446, month: 9, day: 1 }, "1 Ramadan 1446");
        assert_eq!(from_gregorian(2025, 3, 30, 0), Hijri { year: 1446, month: 10, day: 1 }, "1 Shawwal 1446");
        assert_eq!(from_gregorian(2025, 6, 26, 0), Hijri { year: 1447, month: 1, day: 1 }, "1 Muharram 1447");
        assert_eq!(from_gregorian(2026, 6, 21, 0), Hijri { year: 1448, month: 1, day: 6 });
        // Adjustment moves the day.
        assert_eq!(from_gregorian(2025, 3, 1, -1), Hijri { year: 1446, month: 8, day: 29 });
    }

    #[test]
    fn tabular_close_to_umm_al_qura() {
        for (y, m, d) in [(2025, 3, 1), (2025, 6, 26), (2026, 1, 15), (2026, 11, 27)] {
            let days = days_from_civil(y, m, d);
            let a = tabular(days);
            let b = from_gregorian(y, m, d, 0);
            let da = tabular_to_jd(a.year, a.month, a.day);
            let db = tabular_to_jd(b.year, b.month, b.day);
            assert!((da - db).abs() <= 2.0, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn formats() {
        let h = Hijri { year: 1447, month: 7, day: 26 };
        assert_eq!(h.format("en"), "26 Rajab 1447 AH");
        assert_eq!(h.format("ar"), "26 رجب 1447 هـ");
        assert_eq!(h.format("tr"), "26 Recep 1447");
    }
}
