//! Alarms, the pure part: the data model of `<data dir>\alarms.json`, the next ring time of an
//! alarm (repeat days, midnight, DST changes and time-zone changes), snooze, and the rules for
//! late rings (the PC slept or Kinora was closed through the alarm time).
//!
//! No Win32 here: the local time zone comes in as a [`Zone`] (the notch passes
//! [`crate::sys::WinZone`]), so everything is testable with fixed offsets and fake DST rules.
//!
//! Times are UTC epoch seconds. "Local seconds" are the local wall-clock time counted as if it
//! were UTC (civil seconds since 1970-01-01 00:00 local), so `local / 86400` is the local day and
//! `local % 86400` the time of day.

use serde::{Deserialize, Serialize};

/// Snooze lengths offered (minutes).
pub const SNOOZE_CHOICES: [u32; 3] = [5, 10, 15];
/// The sound loops this long at most; then the ring stops and counts as missed (s).
pub const RING_SECS: i64 = 600;
/// A ring later than this (s) is announced as "Missed alarm at 07:00" (it still rings).
pub const MISSED_AFTER: i64 = 15 * 60;
/// A ring later than this (s) does not ring at all any more: only the missed notice stays.
pub const STALE_AFTER: i64 = 12 * 3600;
/// Most alarms kept.
pub const MAX_ALARMS: usize = 30;
/// Every day of the week (bit 0 = Sunday … bit 6 = Saturday).
pub const EVERY_DAY: u8 = 0x7F;

/// Alarm sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tone {
    /// Two-tone beeping (generated).
    #[default]
    Beacon,
    /// Soft bell chime (generated).
    Chime,
    /// Classic digital-clock beeps (generated).
    Digital,
    /// Slowly rising soft tone (generated).
    Gentle,
    /// Windows' own looping alarm sound (the system volume applies).
    Windows,
    /// The user's audio file (MP3 / WAV), `Alarm::file`.
    Custom,
}

/// All tones in the order the picker cycles through them.
pub const TONES: [Tone; 6] = [Tone::Beacon, Tone::Chime, Tone::Digital, Tone::Gentle, Tone::Windows, Tone::Custom];

impl Tone {
    /// English display name (translated by the caller).
    pub fn name(self) -> &'static str {
        match self {
            Tone::Beacon => "Beacon",
            Tone::Chime => "Chime",
            Tone::Digital => "Digital",
            Tone::Gentle => "Gentle rise",
            Tone::Windows => "Windows alarm",
            Tone::Custom => "My audio file",
        }
    }
    /// The next tone in [`TONES`] (wraps).
    pub fn next(self) -> Tone {
        let i = TONES.iter().position(|t| *t == self).unwrap_or(0);
        TONES[(i + 1) % TONES.len()]
    }
}

/// One alarm (format of `alarms.json`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Alarm {
    /// Stable id.
    pub id: i64,
    /// Local hour 0–23.
    pub hour: u32,
    /// Minute 0–59.
    pub minute: u32,
    /// Label ("" = none).
    pub label: String,
    /// Repeat days: bit 0 = Sunday … bit 6 = Saturday; 0 = once.
    pub days: u8,
    /// Sound.
    pub tone: Tone,
    /// Audio file for [`Tone::Custom`].
    pub file: String,
    /// Volume 0–100 (generated tones and audio files; Windows' sound follows the system volume).
    pub volume: u32,
    /// Snooze length (minutes, one of [`SNOOZE_CHOICES`]).
    pub snooze: u32,
    /// Switched on.
    pub enabled: bool,
    /// Next scheduled ring (UTC epoch s; 0 = none). Saved, so a ring that passed while the PC
    /// slept or Kinora was closed is still noticed.
    pub next_at: i64,
    /// Snoozed until (UTC epoch s; 0 = not snoozed).
    pub snooze_at: i64,
}

impl Default for Alarm {
    fn default() -> Alarm {
        Alarm {
            id: 0,
            hour: 7,
            minute: 0,
            label: String::new(),
            days: 0,
            tone: Tone::Beacon,
            file: String::new(),
            volume: 80,
            snooze: 10,
            enabled: true,
            next_at: 0,
            snooze_at: 0,
        }
    }
}

impl Alarm {
    /// Bring loaded / edited values into range.
    pub fn sanitize(&mut self) {
        self.hour = self.hour.min(23);
        self.minute = self.minute.min(59);
        self.days &= EVERY_DAY;
        self.volume = self.volume.min(100);
        if !SNOOZE_CHOICES.contains(&self.snooze) {
            self.snooze = 10;
        }
        self.label = self.label.chars().filter(|c| !c.is_control()).take(60).collect();
        if self.tone == Tone::Custom && self.file.trim().is_empty() {
            self.tone = Tone::Beacon;
        }
    }

    /// The next time this alarm wants attention: its scheduled ring (when on) or the end of a
    /// snooze, whichever comes first.
    pub fn due_at(&self) -> Option<i64> {
        let sched = if self.enabled && self.next_at > 0 { Some(self.next_at) } else { None };
        let snz = if self.snooze_at > 0 { Some(self.snooze_at) } else { None };
        match (sched, snz) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
}

// ---- time zone ---------------------------------------------------------------------------------

/// The local time zone.
pub trait Zone {
    /// UTC offset (seconds, local = utc + offset) in effect at the UTC instant `epoch`.
    fn offset_at(&self, epoch: i64) -> i64;
}

/// A zone with a fixed offset (tests; also UTC with 0).
pub struct FixedZone(pub i64);

impl Zone for FixedZone {
    fn offset_at(&self, _: i64) -> i64 {
        self.0
    }
}

/// Local seconds of a UTC instant.
pub fn to_local(z: &dyn Zone, epoch: i64) -> i64 {
    epoch + z.offset_at(epoch)
}

/// The UTC instant of a local wall-clock time. Ambiguous times (the repeated hour when the
/// clocks go back) give the first occurrence; times that do not exist (skipped when the clocks
/// go forward) give the same wall-clock distance after the jump (02:30 → 03:30).
pub fn local_to_epoch(z: &dyn Zone, local: i64) -> i64 {
    // DST changes are months apart: within ±14 h of a time there is at most one change, so the
    // offsets just before and just after cover every case.
    let before = z.offset_at(local - 14 * 3600 - 14 * 3600);
    let after = z.offset_at(local + 14 * 3600 + 14 * 3600);
    let ea = local - before;
    let eb = local - after;
    let ok = |e: i64| to_local(z, e) == local;
    match (ok(ea), ok(eb)) {
        (true, true) => ea.min(eb),
        (true, false) => ea,
        (false, true) => eb,
        // In the gap: the offset from before the jump lands after it.
        (false, false) => ea,
    }
}

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Weekday of a day number: 0 = Sunday … 6 = Saturday.
pub fn weekday(day: i64) -> u32 {
    (day + 4).rem_euclid(7) as u32 // 1970-01-01 was a Thursday
}

/// The first ring of `a` strictly after `after` (ignores `enabled` and snoozes). `None` only
/// for an alarm without any repeat day left (cannot happen for `days` = 0, "once").
pub fn next_fire(a: &Alarm, after: i64, z: &dyn Zone) -> Option<i64> {
    let day0 = to_local(z, after).div_euclid(86_400);
    let tod = a.hour.min(23) as i64 * 3600 + a.minute.min(59) as i64 * 60;
    for d in -1..=8 {
        let day = day0 + d;
        if a.days != 0 && a.days & (1 << weekday(day)) == 0 {
            continue;
        }
        let e = local_to_epoch(z, day * 86_400 + tod);
        if e > after {
            return Some(e);
        }
    }
    None
}

/// (Re)compute the next ring of `a` from `now` (on → next occurrence, off → none).
pub fn arm(a: &mut Alarm, now: i64, z: &dyn Zone) {
    a.next_at = if a.enabled { next_fire(a, now, z).unwrap_or(0) } else { 0 };
}

/// Snooze a ringing alarm for its snooze length.
pub fn snooze(a: &mut Alarm, now: i64) {
    let m = if SNOOZE_CHOICES.contains(&a.snooze) { a.snooze } else { 10 };
    a.snooze_at = now + m as i64 * 60;
}

/// How a due alarm is announced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Late {
    /// On time (or a little late): rings.
    OnTime,
    /// More than [`MISSED_AFTER`] late: rings as "Missed alarm at 07:00".
    Missed,
    /// More than [`STALE_AFTER`] late: no sound, only the missed notice.
    Stale,
}

/// Classify a ring that was due at `at`, seen at `now`.
pub fn lateness(at: i64, now: i64) -> Late {
    let late = now - at;
    if late > STALE_AFTER {
        Late::Stale
    } else if late > MISSED_AFTER {
        Late::Missed
    } else {
        Late::OnTime
    }
}

/// An alarm that is due now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fired {
    /// Alarm id.
    pub id: i64,
    /// When it was due (UTC epoch s).
    pub at: i64,
    /// The end of a snooze (rather than the scheduled time).
    pub snoozed: bool,
    /// How late.
    pub late: Late,
}

/// Take every alarm due at `now`: due ones are advanced (a repeating alarm to its next day, a
/// one-time alarm switched off, a snooze cleared) and returned; the others are re-armed from
/// `now`, which follows time-zone and DST changes. Returns the fired alarms, oldest first.
pub fn take_due(alarms: &mut [Alarm], now: i64, z: &dyn Zone) -> Vec<Fired> {
    let mut out = Vec::new();
    for a in alarms.iter_mut() {
        let sched = a.enabled && a.next_at > 0 && a.next_at <= now;
        let snz = a.snooze_at > 0 && a.snooze_at <= now;
        if sched {
            // The scheduled ring wins over an older snooze of the same alarm (one ring only).
            out.push(Fired { id: a.id, at: a.next_at, snoozed: false, late: lateness(a.next_at, now) });
            a.snooze_at = 0;
            if a.days == 0 {
                a.enabled = false;
                a.next_at = 0;
            } else {
                a.next_at = next_fire(a, now, z).unwrap_or(0);
            }
        } else if snz {
            out.push(Fired { id: a.id, at: a.snooze_at, snoozed: true, late: lateness(a.snooze_at, now) });
            a.snooze_at = 0;
            arm(a, now, z);
        } else {
            arm(a, now, z);
        }
    }
    out.sort_by_key(|f| f.at);
    out
}

/// The alarm that needs attention next: `(id, when)`.
pub fn next_due(alarms: &[Alarm]) -> Option<(i64, i64)> {
    alarms.iter().filter_map(|a| a.due_at().map(|t| (a.id, t))).min_by_key(|x| x.1)
}

/// Has a ring started at `started` gone on for too long?
pub fn ring_expired(started: i64, now: i64) -> bool {
    now - started >= RING_SECS
}

/// Countdown parts `(days, hours, minutes)` of `secs`, minutes rounded up ("in 1 min" until
/// the very end).
pub fn until_parts(secs: i64) -> (i64, i64, i64) {
    let m = (secs.max(0) + 59) / 60;
    (m / 1440, (m % 1440) / 60, m % 60)
}

/// Milliseconds to wait before checking again for a ring due at `due` (capped, so a missed
/// timer message never delays a ring for long).
pub fn recheck_ms(due: i64, now_ms: i64) -> u32 {
    (due * 1000 - now_ms + 30).clamp(50, 300_000) as u32
}

// ---- days ----------------------------------------------------------------------------------------

/// The seven weekdays (0 = Sunday … 6 = Saturday) in display order for a week starting on `start`.
pub fn week_order(start: u32) -> [u32; 7] {
    let s = start % 7;
    std::array::from_fn(|i| (s + i as u32) % 7)
}

/// Day mask of the working days: every day except the weekend days.
pub fn workdays_mask(weekend: &[u32]) -> u8 {
    let mut m = EVERY_DAY;
    for d in weekend {
        m &= !(1u8 << (d % 7));
    }
    m
}

/// What a day mask is, for labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repeat {
    /// No repeat.
    Once,
    /// Every day.
    Daily,
    /// The working days.
    Weekdays,
    /// The weekend days.
    Weekend,
    /// Any other set.
    Custom,
}

/// Classify `days` given the working-day mask.
pub fn repeat_kind(days: u8, workdays: u8) -> Repeat {
    let days = days & EVERY_DAY;
    if days == 0 {
        Repeat::Once
    } else if days == EVERY_DAY {
        Repeat::Daily
    } else if days == workdays {
        Repeat::Weekdays
    } else if days == EVERY_DAY & !workdays {
        Repeat::Weekend
    } else {
        Repeat::Custom
    }
}

// ---- storage -------------------------------------------------------------------------------------

/// Serialize the list (pretty JSON array).
pub fn alarms_to_json(alarms: &[Alarm]) -> String {
    serde_json::to_string_pretty(alarms).unwrap_or_else(|_| "[]".into())
}

/// Parse `alarms.json` (broken entries skipped, values clamped, missing / duplicate ids fixed).
pub fn alarms_from_json(s: &str) -> Vec<Alarm> {
    let s = s.trim_start_matches('\u{feff}').trim();
    if s.is_empty() {
        return Vec::new();
    }
    let vals: Vec<serde_json::Value> = serde_json::from_str(s).unwrap_or_default();
    let mut out: Vec<Alarm> = Vec::new();
    for v in vals {
        let Ok(mut a) = serde_json::from_value::<Alarm>(v) else { continue };
        a.sanitize();
        if a.id <= 0 || out.iter().any(|x| x.id == a.id) {
            a.id = out.iter().map(|x| x.id).max().unwrap_or(0) + 1;
        }
        out.push(a);
        if out.len() >= MAX_ALARMS {
            break;
        }
    }
    out
}

/// A fresh id (above every existing one).
pub fn new_id(alarms: &[Alarm]) -> i64 {
    alarms.iter().map(|a| a.id).max().unwrap_or(0) + 1
}

/// Sort for the list: by time of day, then id.
pub fn sort_alarms(alarms: &mut [Alarm]) {
    alarms.sort_by_key(|a| (a.hour * 60 + a.minute, a.id));
}

/// 12-hour clock parts of a 24-hour hour: `(1..=12, pm)`.
pub fn to_12h(hour: u32) -> (u32, bool) {
    let h = hour % 24;
    let h12 = if h % 12 == 0 { 12 } else { h % 12 };
    (h12, h >= 12)
}

/// Step an hour by `d` (wrapping around the day).
pub fn step_hour(hour: u32, d: i32) -> u32 {
    (hour as i32 + d).rem_euclid(24) as u32
}

/// Step a minute by `d` (wrapping around the hour, the hour stays).
pub fn step_minute(minute: u32, d: i32) -> u32 {
    (minute as i32 + d).rem_euclid(60) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-11-27 (a Friday) 00:00 UTC.
    fn day(y: i64, m: u32, d: u32) -> i64 {
        days_from_civil(y, m, d) * 86_400
    }

    fn alarm(h: u32, m: u32, days: u8) -> Alarm {
        Alarm { id: 1, hour: h, minute: m, days, ..Default::default() }
    }

    /// Fake European DST: UTC+1 in winter, UTC+2 from 2026-03-29 01:00 UTC until
    /// 2026-10-25 01:00 UTC.
    struct Euro;
    const SPRING: i64 = 20_541 * 86_400 + 3600; // 2026-03-29 01:00 UTC
    const AUTUMN: i64 = 20_751 * 86_400 + 3600; // 2026-10-25 01:00 UTC
    impl Zone for Euro {
        fn offset_at(&self, e: i64) -> i64 {
            if (SPRING..AUTUMN).contains(&e) {
                7200
            } else {
                3600
            }
        }
    }

    #[test]
    fn civil_and_weekday() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2026, 3, 29), 20_541);
        assert_eq!(days_from_civil(2026, 10, 25), 20_751);
        assert_eq!(weekday(0), 4); // Thursday
        assert_eq!(weekday(days_from_civil(2026, 11, 27)), 5); // Friday
        assert_eq!(weekday(days_from_civil(2026, 11, 28)), 6); // Saturday
        assert_eq!(weekday(days_from_civil(2026, 11, 29)), 0); // Sunday
        assert_eq!(weekday(-1), 3);
    }

    #[test]
    fn once_today_or_tomorrow() {
        let z = FixedZone(0);
        let now = day(2026, 11, 27) + 6 * 3600; // 06:00
        assert_eq!(next_fire(&alarm(7, 0, 0), now, &z), Some(day(2026, 11, 27) + 7 * 3600));
        // Already past today: tomorrow.
        let now = day(2026, 11, 27) + 8 * 3600;
        assert_eq!(next_fire(&alarm(7, 0, 0), now, &z), Some(day(2026, 11, 28) + 7 * 3600));
        // Exactly at the time: strictly after → tomorrow.
        let now = day(2026, 11, 27) + 7 * 3600;
        assert_eq!(next_fire(&alarm(7, 0, 0), now, &z), Some(day(2026, 11, 28) + 7 * 3600));
    }

    #[test]
    fn midnight_crossing_with_offset() {
        // UTC+3, local 23:50 Friday; alarm 00:10 → Saturday 00:10 local = Friday 21:10 UTC.
        let z = FixedZone(3 * 3600);
        let now = day(2026, 11, 27) + 20 * 3600 + 50 * 60; // 23:50 local
        let want = day(2026, 11, 28) + 10 * 60 - 3 * 3600;
        assert_eq!(next_fire(&alarm(0, 10, 0), now, &z), Some(want));
        // Negative offset: UTC-5, local 23:30 → alarm 06:00 next local day.
        let z = FixedZone(-5 * 3600);
        let now = day(2026, 11, 28) + 4 * 3600 + 30 * 60; // 23:30 local on the 27th
        assert_eq!(next_fire(&alarm(6, 0, 0), now, &z), Some(day(2026, 11, 28) + 11 * 3600));
    }

    #[test]
    fn repeat_days() {
        let z = FixedZone(0);
        // Friday 08:00; weekdays Mon–Fri alarm at 07:00 → Monday.
        let now = day(2026, 11, 27) + 8 * 3600;
        let monfri = workdays_mask(&[6, 0]);
        assert_eq!(monfri, 0b0111110);
        assert_eq!(next_fire(&alarm(7, 0, monfri), now, &z), Some(day(2026, 11, 30) + 7 * 3600));
        // Sun–Thu (weekend Fri+Sat) → Sunday.
        let sunthu = workdays_mask(&[5, 6]);
        assert_eq!(next_fire(&alarm(7, 0, sunthu), now, &z), Some(day(2026, 11, 29) + 7 * 3600));
        // Only Fridays, already past → next Friday.
        assert_eq!(next_fire(&alarm(7, 0, 1 << 5), now, &z), Some(day(2026, 12, 4) + 7 * 3600));
        // Only Fridays, later today → today.
        assert_eq!(next_fire(&alarm(9, 0, 1 << 5), now, &z), Some(day(2026, 11, 27) + 9 * 3600));
        // Every day.
        assert_eq!(next_fire(&alarm(7, 0, EVERY_DAY), now, &z), Some(day(2026, 11, 28) + 7 * 3600));
    }

    #[test]
    fn repeat_day_follows_local_date_not_utc() {
        // UTC+3: Saturday 01:00 local is still Friday 22:00 UTC. A Saturday-only alarm at 02:00
        // rings an hour later (Saturday local), not next week.
        let z = FixedZone(3 * 3600);
        let now = day(2026, 11, 27) + 22 * 3600;
        assert_eq!(next_fire(&alarm(2, 0, 1 << 6), now, &z), Some(day(2026, 11, 27) + 23 * 3600));
    }

    #[test]
    fn dst_spring_forward() {
        let z = Euro;
        // 2026-03-29: 02:00 local does not exist (01:00 UTC jumps 02:00 → 03:00).
        let before = day(2026, 3, 28) + 22 * 3600; // 23:00 local on the 28th (UTC+1)
        // 07:00 local after the change is UTC+2 → 05:00 UTC.
        assert_eq!(next_fire(&alarm(7, 0, 0), before, &z), Some(day(2026, 3, 29) + 5 * 3600));
        // 02:30 does not exist: rings at 03:30 local (01:30 UTC).
        assert_eq!(next_fire(&alarm(2, 30, 0), before, &z), Some(day(2026, 3, 29) + 3600 + 1800));
        // A daily 07:00 alarm keeps 07:00 local on both sides of the change.
        let a = alarm(7, 0, EVERY_DAY);
        let sat = next_fire(&a, day(2026, 3, 28), &z).unwrap();
        assert_eq!(sat, day(2026, 3, 28) + 6 * 3600); // UTC+1
        let sun = next_fire(&a, sat, &z).unwrap();
        assert_eq!(sun, day(2026, 3, 29) + 5 * 3600); // UTC+2
        assert_eq!(sun - sat, 23 * 3600); // a 23-hour day
    }

    #[test]
    fn dst_fall_back() {
        let z = Euro;
        // 2026-10-25: 02:00–03:00 local happens twice (01:00 UTC goes back to UTC+1).
        let a = alarm(2, 30, EVERY_DAY);
        let start = day(2026, 10, 24) + 22 * 3600; // 00:00 local on the 25th (UTC+2)
        let first = next_fire(&a, start, &z).unwrap();
        assert_eq!(first, day(2026, 10, 25) + 30 * 60); // 02:30 UTC+2 = 00:30 UTC
        // It rings once: the second 02:30 (01:30 UTC) is skipped, next is the 26th.
        let second = next_fire(&a, first, &z).unwrap();
        assert_eq!(second, day(2026, 10, 26) + 3600 + 1800);
        // 07:00 daily keeps local time: 25 hours apart over the change.
        let b = alarm(7, 0, EVERY_DAY);
        let sat = next_fire(&b, day(2026, 10, 24), &z).unwrap();
        let sun = next_fire(&b, sat, &z).unwrap();
        assert_eq!(sun - sat, 25 * 3600);
    }

    #[test]
    fn week_start_order() {
        assert_eq!(week_order(6), [6, 0, 1, 2, 3, 4, 5]); // Saturday first
        assert_eq!(week_order(0), [0, 1, 2, 3, 4, 5, 6]);
        assert_eq!(week_order(1), [1, 2, 3, 4, 5, 6, 0]);
        assert_eq!(week_order(8), week_order(1));
    }

    #[test]
    fn repeat_kinds() {
        let wd = workdays_mask(&[6, 0]);
        assert_eq!(repeat_kind(0, wd), Repeat::Once);
        assert_eq!(repeat_kind(EVERY_DAY, wd), Repeat::Daily);
        assert_eq!(repeat_kind(wd, wd), Repeat::Weekdays);
        assert_eq!(repeat_kind(0b1000001, wd), Repeat::Weekend);
        assert_eq!(repeat_kind(0b0000010, wd), Repeat::Custom);
    }

    #[test]
    fn take_due_once_and_repeat() {
        let z = FixedZone(0);
        let t7 = day(2026, 11, 27) + 7 * 3600;
        let mut list = vec![
            Alarm { id: 1, next_at: t7, ..alarm(7, 0, 0) },
            Alarm { id: 2, next_at: t7, ..alarm(7, 0, EVERY_DAY) },
            Alarm { id: 3, ..alarm(9, 0, 0) },
        ];
        let fired = take_due(&mut list, t7 + 5, &z);
        assert_eq!(fired.len(), 2);
        assert!(fired.iter().all(|f| f.late == Late::OnTime && !f.snoozed));
        // Once: switched off. Repeat: tomorrow. Not due: armed for 09:00.
        assert!(!list[0].enabled);
        assert_eq!(list[0].next_at, 0);
        assert_eq!(list[1].next_at, t7 + 86_400);
        assert_eq!(list[2].next_at, t7 + 2 * 3600);
        // Nothing more due a second later.
        assert!(take_due(&mut list, t7 + 6, &z).is_empty());
    }

    #[test]
    fn snooze_rings_again() {
        let z = FixedZone(0);
        let t7 = day(2026, 11, 27) + 7 * 3600;
        let mut list = vec![Alarm { next_at: t7, snooze: 5, ..alarm(7, 0, 0) }];
        assert_eq!(take_due(&mut list, t7, &z).len(), 1);
        snooze(&mut list[0], t7 + 20);
        assert_eq!(list[0].snooze_at, t7 + 20 + 300);
        // A one-time alarm that is off still rings at the end of its snooze.
        assert_eq!(next_due(&list), Some((1, t7 + 320)));
        assert!(take_due(&mut list, t7 + 319, &z).is_empty());
        let f = take_due(&mut list, t7 + 320, &z);
        assert_eq!(f, vec![Fired { id: 1, at: t7 + 320, snoozed: true, late: Late::OnTime }]);
        assert_eq!(list[0].snooze_at, 0);
        assert_eq!(next_due(&list), None);
        // Odd snooze lengths fall back to 10 minutes.
        let mut b = Alarm { snooze: 7, ..Default::default() };
        snooze(&mut b, 100);
        assert_eq!(b.snooze_at, 700);
    }

    #[test]
    fn scheduled_ring_replaces_old_snooze() {
        let z = FixedZone(0);
        let t7 = day(2026, 11, 27) + 7 * 3600;
        let mut list = vec![Alarm { next_at: t7, snooze_at: t7 - 60, ..alarm(7, 0, EVERY_DAY) }];
        let f = take_due(&mut list, t7, &z);
        assert_eq!(f.len(), 1);
        assert!(!f[0].snoozed);
        assert_eq!(list[0].snooze_at, 0);
    }

    #[test]
    fn missed_detection() {
        assert_eq!(lateness(1000, 1000), Late::OnTime);
        assert_eq!(lateness(1000, 1000 + MISSED_AFTER), Late::OnTime);
        assert_eq!(lateness(1000, 1001 + MISSED_AFTER), Late::Missed);
        assert_eq!(lateness(1000, 1001 + STALE_AFTER), Late::Stale);
        // Slept through 07:00, woke at 07:40: rings as missed; the repeat moves to tomorrow.
        let z = FixedZone(0);
        let t7 = day(2026, 11, 27) + 7 * 3600;
        let mut list = vec![Alarm { next_at: t7, ..alarm(7, 0, EVERY_DAY) }];
        let f = take_due(&mut list, t7 + 40 * 60, &z);
        assert_eq!(f[0].late, Late::Missed);
        assert_eq!(f[0].at, t7);
        assert_eq!(list[0].next_at, t7 + 86_400);
        // Woke two days later: one stale notice, not one per day; next ring is the next 07:00.
        let mut list = vec![Alarm { next_at: t7, ..alarm(7, 0, EVERY_DAY) }];
        let f = take_due(&mut list, t7 + 2 * 86_400 + 3600, &z);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].late, Late::Stale);
        assert_eq!(list[0].next_at, t7 + 3 * 86_400);
        // Ring timeout.
        assert!(!ring_expired(0, RING_SECS - 1));
        assert!(ring_expired(0, RING_SECS));
    }

    #[test]
    fn time_zone_change_rearms() {
        // Armed in UTC for 07:00; the user moves to UTC+3: the alarm follows local 07:00.
        let t7 = day(2026, 11, 27) + 7 * 3600;
        let mut list = vec![Alarm { next_at: t7, ..alarm(7, 0, EVERY_DAY) }];
        let now = day(2026, 11, 27) + 3600; // 04:00 local in UTC+3
        let f = take_due(&mut list, now, &FixedZone(3 * 3600));
        assert!(f.is_empty());
        assert_eq!(list[0].next_at, t7 - 3 * 3600);
    }

    #[test]
    fn off_alarm_does_not_ring() {
        let z = FixedZone(0);
        let mut a = Alarm { enabled: false, ..alarm(7, 0, EVERY_DAY) };
        arm(&mut a, 0, &z);
        assert_eq!(a.next_at, 0);
        assert_eq!(a.due_at(), None);
        let mut list = vec![a];
        assert!(take_due(&mut list, 10 * 86_400, &z).is_empty());
    }

    #[test]
    fn json_round_trip() {
        let list = vec![
            Alarm { id: 3, hour: 6, minute: 45, label: "Fajr".into(), days: 0b0011111, tone: Tone::Chime, volume: 55, snooze: 5, next_at: 123, ..Default::default() },
            Alarm { id: 9, tone: Tone::Custom, file: r"C:\Music\wake.mp3".into(), enabled: false, snooze_at: 456, ..Default::default() },
        ];
        let s = alarms_to_json(&list);
        assert!(s.contains("\"chime\""));
        assert_eq!(alarms_from_json(&s), list);
        // BOM, broken entries, out-of-range values, duplicate ids.
        let s = "\u{feff}[{\"id\":1,\"hour\":30,\"minute\":99,\"volume\":500,\"snooze\":7,\"days\":255},\"junk\",{\"id\":1,\"tone\":\"custom\"}]";
        let l = alarms_from_json(s);
        assert_eq!(l.len(), 2);
        assert_eq!((l[0].hour, l[0].minute, l[0].volume, l[0].snooze, l[0].days), (23, 59, 100, 10, EVERY_DAY));
        assert_eq!(l[1].id, 2);
        assert_eq!(l[1].tone, Tone::Beacon); // custom without a file
        assert!(alarms_from_json("").is_empty());
        assert!(alarms_from_json("not json").is_empty());
    }

    #[test]
    fn countdown_and_helpers() {
        assert_eq!(until_parts(7 * 3600 + 12 * 60), (0, 7, 12));
        assert_eq!(until_parts(7 * 3600 + 11 * 60 + 1), (0, 7, 12));
        assert_eq!(until_parts(1), (0, 0, 1));
        assert_eq!(until_parts(26 * 3600), (1, 2, 0));
        assert_eq!(to_12h(0), (12, false));
        assert_eq!(to_12h(12), (12, true));
        assert_eq!(to_12h(19), (7, true));
        assert_eq!(step_hour(23, 1), 0);
        assert_eq!(step_hour(0, -1), 23);
        assert_eq!(step_minute(58, 5), 3);
        assert_eq!(step_minute(2, -5), 57);
        assert_eq!(Tone::Custom.next(), Tone::Beacon);
        assert_eq!(recheck_ms(10, 9_000), 1030);
        assert_eq!(recheck_ms(10_000, 0), 300_000);
        assert_eq!(recheck_ms(0, 5_000), 50);
    }
}
