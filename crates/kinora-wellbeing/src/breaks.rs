//! Eye care & posture scheduler (pure): counts **active** seconds since the last break of each
//! kind, resets on natural breaks (being away), snooze / skip, and the per-day stats.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Kind of break.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// 20-20-20: look 20 ft (6 m) away for 20 s.
    Eye,
    /// Stand up and stretch.
    Stand,
    /// Drink water.
    Water,
}

impl Kind {
    /// All kinds.
    pub const ALL: [Kind; 3] = [Kind::Eye, Kind::Stand, Kind::Water];
    /// Index into arrays.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// Away this long counts as an eye break.
pub const EYE_REST_SECS: i64 = 20;
/// Away this long counts as a stand-up break.
pub const STAND_REST_SECS: i64 = 5 * 60;
/// Length of the 20-20-20 look-away.
pub const EYE_BREAK_SECS: u32 = 20;
/// A stand-up reminder counts as taken if the user is away / quiet this long within
/// [`STAND_CHECK_SECS`].
pub const STAND_QUIET_SECS: i64 = 60;
/// Window after a stand-up reminder in which a quiet minute counts as taken.
pub const STAND_CHECK_SECS: i64 = 10 * 60;

/// Intervals (active seconds); `None` = that reminder is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// 20-20-20 interval.
    pub eye: Option<u32>,
    /// Stand-up interval.
    pub stand: Option<u32>,
    /// Water interval.
    pub water: Option<u32>,
}

impl Config {
    fn interval(&self, k: Kind) -> Option<u32> {
        match k {
            Kind::Eye => self.eye,
            Kind::Stand => self.stand,
            Kind::Water => self.water,
        }
    }
}

/// Scheduler state.
#[derive(Clone, Debug, Default)]
pub struct Breaks {
    since: [u32; 3],
    snooze_until: i64,
    stand_check: Option<i64>,
}

impl Breaks {
    /// `secs` of active use passed.
    pub fn active(&mut self, secs: u32) {
        for s in &mut self.since {
            *s = s.saturating_add(secs);
        }
    }

    /// The user was away `secs` (idle / locked): a natural break. Returns the kinds it counted
    /// as taken because a reminder was waiting for it.
    pub fn away(&mut self, secs: i64, now: i64) -> Vec<Kind> {
        let mut taken = Vec::new();
        if secs >= EYE_REST_SECS {
            self.since[Kind::Eye.index()] = 0;
        }
        if secs >= STAND_REST_SECS {
            self.since[Kind::Stand.index()] = 0;
            self.since[Kind::Eye.index()] = 0;
        }
        if secs >= STAND_QUIET_SECS && self.stand_check.is_some_and(|until| now <= until + secs) {
            self.stand_check = None;
            taken.push(Kind::Stand);
        }
        taken
    }

    /// The reminder that is due now (stand-up first: it also rests the eyes), unless snoozed.
    pub fn due(&self, cfg: &Config, now: i64) -> Option<Kind> {
        if now < self.snooze_until {
            return None;
        }
        [Kind::Stand, Kind::Eye, Kind::Water].into_iter().find(|k| cfg.interval(*k).is_some_and(|i| self.since[k.index()] >= i.max(60)))
    }

    /// Active seconds until a kind is due (`None` when off).
    pub fn remaining(&self, cfg: &Config, k: Kind) -> Option<u32> {
        cfg.interval(k).map(|i| i.max(60).saturating_sub(self.since[k.index()]))
    }

    /// A reminder was shown (or skipped): restart its interval. A stand-up break also rests
    /// the eyes.
    pub fn reset(&mut self, k: Kind) {
        self.since[k.index()] = 0;
        if k == Kind::Stand {
            self.since[Kind::Eye.index()] = 0;
        }
    }

    /// A stand-up reminder was shown at `now`: watch for a quiet minute.
    pub fn watch_stand(&mut self, now: i64) {
        self.stand_check = Some(now + STAND_CHECK_SECS);
    }

    /// A periodic check saw `idle_secs` without input: was a watched stand-up break taken?
    pub fn observe(&mut self, now: i64, idle_secs: i64) -> bool {
        match self.stand_check {
            Some(until) if now > until + 60 => {
                self.stand_check = None;
                false
            }
            Some(_) if idle_secs >= STAND_QUIET_SECS => {
                self.stand_check = None;
                true
            }
            _ => false,
        }
    }

    /// No reminders until `now + mins`.
    pub fn snooze(&mut self, now: i64, mins: u32) {
        self.snooze_until = now + mins as i64 * 60;
    }

    /// End a snooze.
    pub fn unsnooze(&mut self) {
        self.snooze_until = 0;
    }

    /// Snoozed until (unix s), 0 = not snoozed.
    pub fn snoozed_until(&self, now: i64) -> i64 {
        if self.snooze_until > now {
            self.snooze_until
        } else {
            0
        }
    }
}

/// Per-day counts: reminders shown and breaks taken, per [`Kind`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DayStats {
    /// Reminders shown.
    pub shown: [u32; 3],
    /// Breaks taken (looked away / stood up / natural breaks).
    pub taken: [u32; 3],
}

/// Stats by `YYYY-MM-DD`.
pub type Stats = BTreeMap<String, DayStats>;

/// Drop days older than the newest `keep` days.
pub fn prune(stats: &mut Stats, keep: usize) {
    while stats.len() > keep {
        let Some(first) = stats.keys().next().cloned() else { break };
        stats.remove(&first);
    }
}

/// Rotating stand-up / stretch tips (English source; translated with `tr`).
pub const TIPS: [&str; 10] = [
    "Stand up, roll your shoulders back and take three deep breaths.",
    "Stretch your arms above your head and hold for ten seconds.",
    "Walk to the window and look outside for a minute.",
    "Gently turn your head left and right to loosen your neck.",
    "Stand up and stretch your legs; a short walk helps your back.",
    "Open and close your hands a few times and stretch your wrists.",
    "Check your posture: feet flat, back supported, screen at eye level.",
    "Fill your water glass and drink a few sips.",
    "Blink slowly ten times to refresh your eyes.",
    "Stand on your toes for a few seconds, then relax. Repeat five times.",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config { eye: Some(20 * 60), stand: Some(50 * 60), water: None }
    }

    #[test]
    fn eye_then_stand() {
        let mut b = Breaks::default();
        b.active(19 * 60);
        assert_eq!(b.due(&cfg(), 0), None);
        b.active(60);
        assert_eq!(b.due(&cfg(), 0), Some(Kind::Eye));
        b.reset(Kind::Eye);
        assert_eq!(b.remaining(&cfg(), Kind::Eye), Some(20 * 60));
        assert_eq!(b.remaining(&cfg(), Kind::Stand), Some(30 * 60));
        assert_eq!(b.remaining(&cfg(), Kind::Water), None);
        b.active(30 * 60);
        assert_eq!(b.due(&cfg(), 0), Some(Kind::Stand), "stand first when both are due");
        b.reset(Kind::Stand);
        assert_eq!(b.due(&cfg(), 0), None, "standing up also rested the eyes");
    }

    #[test]
    fn natural_breaks_and_snooze() {
        let mut b = Breaks::default();
        b.active(19 * 60);
        b.away(10, 0);
        b.active(60);
        assert_eq!(b.due(&cfg(), 0), Some(Kind::Eye), "10 s away is no break");
        b.away(30, 0);
        assert_eq!(b.due(&cfg(), 0), None);
        b.active(60 * 60);
        assert_eq!(b.due(&cfg(), 0), Some(Kind::Stand));
        b.snooze(1000, 10);
        assert_eq!(b.due(&cfg(), 1000 + 599), None);
        assert_eq!(b.snoozed_until(1000), 1600);
        assert_eq!(b.due(&cfg(), 1600), Some(Kind::Stand));
        b.away(STAND_REST_SECS, 2000);
        assert_eq!(b.due(&cfg(), 2000), None);
    }

    #[test]
    fn stand_taken_detection() {
        let mut b = Breaks::default();
        b.watch_stand(0);
        assert!(!b.observe(60, 5));
        assert!(b.observe(120, 70), "a quiet minute after the reminder");
        assert!(!b.observe(180, 70), "counted once");
        b.watch_stand(1000);
        assert!(!b.observe(1000 + STAND_CHECK_SECS + 120, 500), "too late");
        b.watch_stand(5000);
        assert_eq!(b.away(400, 5300), vec![Kind::Stand]);
    }

    #[test]
    fn stats_prune() {
        let mut s = Stats::new();
        for d in 1..=5 {
            s.insert(format!("2026-11-0{d}"), DayStats::default());
        }
        prune(&mut s, 3);
        assert_eq!(s.keys().next().unwrap(), "2026-11-03");
    }
}
