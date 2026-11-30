//! Civil time over a time-zone offset function (DST-aware): epoch ⇄ local date / minute.
//!
//! Everything is UTC epoch seconds; a [`Tz`] answers "what is the UTC offset at this
//! instant". [`System`] is this PC's zone (Windows, through `kinora_faith::tz`), tests use
//! fixed or rule-based fakes.

/// UTC offset source.
pub trait Tz {
    /// Offset of local time from UTC in minutes at the UTC instant `utc`.
    fn offset_min(&self, utc: i64) -> i32;
}

/// A fixed offset (minutes east of UTC).
#[derive(Clone, Copy, Debug)]
pub struct Fixed(pub i32);

impl Tz for Fixed {
    fn offset_min(&self, _utc: i64) -> i32 {
        self.0
    }
}

/// This PC's time zone (DST-correct, through Windows).
#[derive(Clone, Copy, Debug, Default)]
pub struct System;

impl Tz for System {
    fn offset_min(&self, utc: i64) -> i32 {
        kinora_faith::tz::offset_min("", utc)
    }
}

/// A Windows time-zone key (`"GMT Standard Time"`).
#[derive(Clone, Debug)]
pub struct Zone(pub String);

impl Tz for Zone {
    fn offset_min(&self, utc: i64) -> i32 {
        kinora_faith::tz::offset_min(&self.0, utc)
    }
}

/// Now, UTC epoch seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Days since 1970-01-01 of a civil date.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = m as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Civil date of a day number.
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    ((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

/// Day of the week of a day number: 0 = Sunday … 6 = Saturday.
pub fn weekday(day: i64) -> u8 {
    (day + 4).rem_euclid(7) as u8
}

/// A local wall-clock minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Local {
    /// Day number (days since 1970-01-01, local).
    pub day: i64,
    /// Year.
    pub y: i32,
    /// Month 1–12.
    pub m: u32,
    /// Day of month 1–31.
    pub d: u32,
    /// Minute of the day 0–1439.
    pub minute: u32,
    /// 0 = Sunday … 6 = Saturday.
    pub wday: u8,
}

/// Local wall-clock seconds (`utc + offset`).
pub fn local_seconds(utc: i64, tz: &dyn Tz) -> i64 {
    utc + tz.offset_min(utc) as i64 * 60
}

/// The local minute of `utc`.
pub fn to_local(utc: i64, tz: &dyn Tz) -> Local {
    let l = local_seconds(utc, tz);
    let day = l.div_euclid(86_400);
    let (y, m, d) = civil_from_days(day);
    Local { day, y, m, d, minute: (l.rem_euclid(86_400) / 60) as u32, wday: weekday(day) }
}

/// The UTC instant of local `day` + `minute`. Ambiguous (clocks went back): the first
/// occurrence. Missing (clocks went forward): the instant the same distance after the jump
/// (02:30 in a 02:00 → 03:00 gap is 03:30).
pub fn from_local(day: i64, minute: u32, tz: &dyn Tz) -> i64 {
    let l = day * 86_400 + minute as i64 * 60;
    let before = tz.offset_min(l - 86_400) as i64 * 60;
    let after = tz.offset_min(l + 86_400) as i64 * 60;
    let mut best: Option<i64> = None;
    for o in [before, after] {
        let u = l - o;
        if local_seconds(u, tz) == l {
            best = Some(best.map_or(u, |b: i64| b.min(u)));
        }
    }
    best.unwrap_or(l - before)
}

/// `"HH:MM"` → minute of the day.
pub fn parse_hm(s: &str) -> Option<u32> {
    let s = s.trim();
    let (h, m) = s.split_once(':')?;
    let (h, m): (u32, u32) = (h.trim().parse().ok()?, m.trim().parse().ok()?);
    (h < 24 && m < 60 && s.len() <= 5).then_some(h * 60 + m)
}

/// Minute of the day → `"HH:MM"`.
pub fn fmt_hm(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60 % 24, minute % 60)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// EU rules on GMT: +60 from the last Sunday of March 01:00 UTC to the last Sunday of
    /// October 01:00 UTC.
    pub struct Eu;

    fn last_sunday(y: i32, m: u32) -> i64 {
        let last = days_from_civil(y, m, 31);
        last - weekday(last) as i64
    }

    impl Tz for Eu {
        fn offset_min(&self, utc: i64) -> i32 {
            let y = civil_from_days(utc.div_euclid(86_400)).0;
            let start = last_sunday(y, 3) * 86_400 + 3600;
            let end = last_sunday(y, 10) * 86_400 + 3600;
            if utc >= start && utc < end {
                60
            } else {
                0
            }
        }
    }

    pub fn utc(y: i32, m: u32, d: u32, h: i64, min: i64) -> i64 {
        days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60
    }

    #[test]
    fn civil_round_trip() {
        for z in [-1000, 0, 1, 19_000, 20_543, 60_000] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday(0), 4); // Thursday
        assert_eq!(weekday(days_from_civil(2026, 11, 27)), 5); // Friday
        assert_eq!(days_from_civil(2024, 3, 1) - days_from_civil(2024, 2, 28), 2);
    }

    #[test]
    fn local_conversion_and_dst() {
        let tz = Eu;
        // 2026: BST from Sun 29 March 01:00 UTC to Sun 25 October 01:00 UTC.
        assert_eq!(tz.offset_min(utc(2026, 3, 29, 0, 59)), 0);
        assert_eq!(tz.offset_min(utc(2026, 3, 29, 1, 0)), 60);
        let day = days_from_civil(2026, 3, 29);
        // 01:30 does not exist that day → 02:30 BST (01:30 UTC).
        assert_eq!(from_local(day, 90, &tz), utc(2026, 3, 29, 1, 30));
        assert_eq!(from_local(day, 180, &tz), utc(2026, 3, 29, 2, 0));
        let oct = days_from_civil(2026, 10, 25);
        // 01:30 happens twice → the first (BST, 00:30 UTC).
        assert_eq!(from_local(oct, 90, &tz), utc(2026, 10, 25, 0, 30));
        assert_eq!(from_local(oct, 150, &tz), utc(2026, 10, 25, 2, 30));
        let l = to_local(utc(2026, 7, 1, 23, 30), &tz);
        assert_eq!((l.y, l.m, l.d, l.minute), (2026, 7, 2, 30));
        assert_eq!(from_local(l.day, l.minute, &tz), utc(2026, 7, 1, 23, 30));
        assert_eq!(from_local(days_from_civil(2026, 1, 1), 0, &Fixed(180)), utc(2025, 12, 31, 21, 0));
    }

    #[test]
    fn hm() {
        assert_eq!(parse_hm("22:00"), Some(1320));
        assert_eq!(parse_hm("9:05"), Some(545));
        assert_eq!(parse_hm("24:00"), None);
        assert_eq!(parse_hm("12:60"), None);
        assert_eq!(parse_hm("noon"), None);
        assert_eq!(fmt_hm(545), "09:05");
    }
}
