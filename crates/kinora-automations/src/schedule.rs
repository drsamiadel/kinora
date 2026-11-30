//! When time triggers are due, and what to do about times that passed while the PC slept or
//! Kinora was closed.

use crate::model::{Trigger, PRAYERS};
use crate::time::Tz;

/// A run up to this late counts as on time (timer slack, a busy shell thread).
pub const ON_TIME_SECS: i64 = 120;
/// A missed time is still run (once) when noticed within this long, if the automation allows.
pub const GRACE_SECS: i64 = 6 * 3600;
/// Shortest pause between two runs of one automation (stops trigger loops).
pub const MIN_GAP_SECS: i64 = 30;

/// Prayer times of a local day at the user's location: `(instant, days from that instant's
/// date)` → UTC epoch seconds of Fajr, sunrise, Dhuhr, Asr, Maghrib, Isha (0 = none).
pub type PrayerDays<'a> = &'a dyn Fn(i64, i64) -> Option<[i64; 6]>;

/// The next time a time trigger is due strictly after `after`. `anchor`: when an `Every`
/// interval counts from (its last due time or when it was switched on). `None` for event
/// triggers or when nothing comes within five years.
pub fn next_due(t: &Trigger, after: i64, anchor: Option<i64>, tz: &dyn Tz, prayer_days: PrayerDays) -> Option<i64> {
    match t {
        Trigger::At { .. } | Trigger::Cron { .. } => t.cron()?.ok()?.next_after(after, tz),
        Trigger::Every { minutes } => {
            let step = (*minutes).max(1) as i64 * 60;
            let a = anchor.unwrap_or(after);
            if a > after {
                return Some(a);
            }
            Some(a + ((after - a) / step + 1) * step)
        }
        Trigger::Prayer { prayer, offset_min } => {
            let which: Vec<usize> = if prayer == "any" { PRAYERS.iter().map(|p| p.1).collect() } else { PRAYERS.iter().filter(|p| p.0 == prayer).map(|p| p.1).collect() };
            let mut best: Option<i64> = None;
            for d in -1..=2 {
                let Some(times) = prayer_days(after, d) else { continue };
                for &i in &which {
                    if times[i] <= 0 {
                        continue;
                    }
                    let t = times[i] + *offset_min as i64 * 60;
                    if t > after {
                        best = Some(best.map_or(t, |b: i64| b.min(t)));
                    }
                }
            }
            best
        }
        _ => None,
    }
}

/// What to do with a due time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Due {
    /// Not yet.
    Wait,
    /// Run now (on time).
    Run,
    /// Missed but within the grace period and allowed: run once now.
    RunMissed,
    /// Missed and not run (too late, or "run if missed" is off): move on to the next time.
    Skip,
}

/// Classify `due` at `now`. `run_if_missed`: the automation's choice; `missed_on`: Settings →
/// "Run missed automations after wake".
pub fn classify(due: i64, now: i64, run_if_missed: bool, missed_on: bool) -> Due {
    if now < due {
        return Due::Wait;
    }
    let late = now - due;
    if late <= ON_TIME_SECS {
        Due::Run
    } else if late <= GRACE_SECS && run_if_missed && missed_on {
        Due::RunMissed
    } else {
        Due::Skip
    }
}

/// May an automation that last ran at `last` run again at `now`?
pub fn rate_ok(last: Option<i64>, now: i64) -> bool {
    last.map_or(true, |l| now - l >= MIN_GAP_SECS || now < l)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::tests::utc;
    use crate::time::Fixed;

    fn no_prayers(_: i64, _: i64) -> Option<[i64; 6]> {
        None
    }

    #[test]
    fn time_triggers() {
        let tz = Fixed(120);
        let at = Trigger::At { time: "22:00".into(), days: vec![5] };
        // Friday 27 Nov 2026 22:00 at +02:00 = 20:00 UTC
        assert_eq!(next_due(&at, utc(2026, 11, 27, 12, 0), None, &tz, &no_prayers), Some(utc(2026, 11, 27, 20, 0)));
        let every = Trigger::Every { minutes: 90 };
        let a = utc(2026, 1, 1, 0, 0);
        assert_eq!(next_due(&every, a, Some(a), &tz, &no_prayers), Some(a + 5400));
        assert_eq!(next_due(&every, a + 5400, Some(a), &tz, &no_prayers), Some(a + 10_800));
        // long after the anchor: the next slot of the same rhythm
        assert_eq!(next_due(&every, a + 5400 * 10 + 7, Some(a), &tz, &no_prayers), Some(a + 5400 * 11));
        // anchor in the future (just switched on)
        assert_eq!(next_due(&every, a, Some(a + 60), &tz, &no_prayers), Some(a + 60));
        assert_eq!(next_due(&Trigger::OnBattery, a, None, &tz, &no_prayers), None);
        assert_eq!(next_due(&Trigger::Cron { expr: "bad".into() }, a, None, &tz, &no_prayers), None);
    }

    #[test]
    fn prayer_trigger() {
        let tz = Fixed(0);
        let day0 = utc(2026, 11, 28, 0, 0);
        // fake times: Fajr 05:00, sunrise 06:30, Dhuhr 12:00, Asr 15:00, Maghrib 17:00, Isha 18:30 every day
        let days = move |at: i64, d: i64| {
            let base = (at.div_euclid(86_400) + d) * 86_400;
            Some([5 * 60, 390, 720, 900, 1020, 1110].map(|m: i64| base + m * 60))
        };
        let any = Trigger::Prayer { prayer: "any".into(), offset_min: 0 };
        assert_eq!(next_due(&any, day0 + 13 * 3600, None, &tz, &days), Some(day0 + 15 * 3600));
        // sunrise is not a prayer
        assert_eq!(next_due(&any, day0 + 5 * 3600, None, &tz, &days), Some(day0 + 12 * 3600));
        let fajr_before = Trigger::Prayer { prayer: "fajr".into(), offset_min: -30 };
        assert_eq!(next_due(&fajr_before, day0 + 20 * 3600, None, &tz, &days), Some(day0 + 86_400 + 4 * 3600 + 1800));
        // after Isha +60 → tomorrow… or today's when still ahead
        let isha_after = Trigger::Prayer { prayer: "isha".into(), offset_min: 60 };
        assert_eq!(next_due(&isha_after, day0 + 19 * 3600, None, &tz, &days), Some(day0 + 19 * 3600 + 1800));
        assert_eq!(next_due(&any, day0, None, &tz, &|_, _| None), None);
    }

    #[test]
    fn missed_runs() {
        let due = 1_000_000;
        assert_eq!(classify(due, due - 1, true, true), Due::Wait);
        assert_eq!(classify(due, due, true, true), Due::Run);
        assert_eq!(classify(due, due + ON_TIME_SECS, false, false), Due::Run);
        // the PC slept through it: run once if allowed and within the grace period
        assert_eq!(classify(due, due + 3600, true, true), Due::RunMissed);
        assert_eq!(classify(due, due + 3600, false, true), Due::Skip);
        assert_eq!(classify(due, due + 3600, true, false), Due::Skip);
        assert_eq!(classify(due, due + GRACE_SECS + 1, true, true), Due::Skip);
    }

    #[test]
    fn rate_limit() {
        assert!(rate_ok(None, 100));
        assert!(!rate_ok(Some(100), 129));
        assert!(rate_ok(Some(100), 130));
        assert!(rate_ok(Some(100), 50)); // clock went back
    }
}
