//! A small cron parser (`"m h dom mon dow"`) and next-run search in local time.
//!
//! Fields: `*`, numbers, ranges `a-b`, lists `a,b`, steps `*/n` / `a-b/n` / `a/n`; month and
//! weekday names (`jan`…`dec`, `sun`…`sat`); weekday 0 and 7 are Sunday. As in Vixie cron, when
//! both day-of-month and day-of-week are restricted, a day matches if **either** matches.
//! Local times that do not exist (clocks forward) run the same distance after the jump;
//! times that happen twice (clocks back) run once, at the first occurrence.

use crate::time::{self, Tz};

/// A parsed cron expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    minutes: u64,
    hours: u32,
    dom: u32,
    months: u16,
    dow: u8,
    dom_star: bool,
    dow_star: bool,
}

const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
const DAYS: [&str; 7] = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"];

/// How far ahead [`Cron::next_after`] looks (days).
const HORIZON_DAYS: i64 = 366 * 5;

fn value(s: &str, lo: u32, hi: u32, names: &[&str], base: u32) -> Result<u32, String> {
    let t = s.trim().to_ascii_lowercase();
    if let Some(i) = names.iter().position(|n| *n == t) {
        return Ok(i as u32 + base);
    }
    let v: u32 = t.parse().map_err(|_| format!("'{s}' is not a number"))?;
    if v < lo || v > hi {
        return Err(format!("{v} is outside {lo}-{hi}"));
    }
    Ok(v)
}

/// One field → bit set over `lo..=hi`.
fn field(s: &str, lo: u32, hi: u32, names: &[&str], base: u32) -> Result<u64, String> {
    let mut bits = 0u64;
    if s.is_empty() {
        return Err("empty field".into());
    }
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => {
                let st: u32 = st.trim().parse().map_err(|_| format!("bad step in '{part}'"))?;
                if st == 0 {
                    return Err(format!("step 0 in '{part}'"));
                }
                (r, st)
            }
            None => (part, 1),
        };
        let (a, b) = if range.trim() == "*" {
            (lo, hi)
        } else if let Some((a, b)) = range.split_once('-') {
            let (a, b) = (value(a, lo, hi, names, base)?, value(b, lo, hi, names, base)?);
            if a > b {
                return Err(format!("range '{range}' goes backwards"));
            }
            (a, b)
        } else {
            let a = value(range, lo, hi, names, base)?;
            // "a/n" = from a to the end in steps of n.
            (a, if part.contains('/') { hi } else { a })
        };
        let mut v = a;
        while v <= b {
            bits |= 1u64 << v;
            v += step;
        }
    }
    Ok(bits)
}

impl Cron {
    /// Parse `"m h dom mon dow"`.
    pub fn parse(expr: &str) -> Result<Cron, String> {
        let f: Vec<&str> = expr.split_whitespace().collect();
        if f.len() != 5 {
            return Err("a cron expression has 5 fields: minute hour day month weekday".into());
        }
        let minutes = field(f[0], 0, 59, &[], 0).map_err(|e| format!("minute: {e}"))?;
        let hours = field(f[1], 0, 23, &[], 0).map_err(|e| format!("hour: {e}"))? as u32;
        let dom = field(f[2], 1, 31, &[], 0).map_err(|e| format!("day: {e}"))? as u32;
        let months = (field(f[3], 1, 12, &MONTHS, 1).map_err(|e| format!("month: {e}"))? >> 1) as u16;
        let mut dow = field(f[4], 0, 7, &DAYS, 0).map_err(|e| format!("weekday: {e}"))?;
        if dow & (1 << 7) != 0 {
            dow = (dow | 1) & 0x7f;
        }
        Ok(Cron { minutes, hours, dom, months, dow: dow as u8, dom_star: f[2].starts_with('*'), dow_star: f[4].starts_with('*') })
    }

    /// Every day at `minute` (of the day) on `days` (0 = Sunday; empty = every day).
    pub fn daily(minute: u32, days: &[u8]) -> Cron {
        let dow = if days.is_empty() { 0x7f } else { days.iter().filter(|d| **d < 7).fold(0u8, |a, d| a | (1 << d)) };
        Cron {
            minutes: 1u64 << (minute % 60),
            hours: 1u32 << (minute / 60 % 24),
            dom: !0 << 1,
            months: 0xfff,
            dow,
            dom_star: true,
            dow_star: days.is_empty() || dow == 0x7f,
        }
    }

    /// Does the cron run on this date?
    pub fn day_matches(&self, m: u32, d: u32, wday: u8) -> bool {
        if self.months & (1 << (m - 1)) == 0 {
            return false;
        }
        let dom = self.dom & (1 << d) != 0;
        let dow = self.dow & (1 << wday) != 0;
        match (self.dom_star, self.dow_star) {
            (true, true) => true,
            (true, false) => dow,
            (false, true) => dom,
            (false, false) => dom || dow,
        }
    }

    /// Does the cron run at this local minute of the day?
    pub fn minute_matches(&self, minute: u32) -> bool {
        self.hours & (1 << (minute / 60)) != 0 && self.minutes & (1 << (minute % 60)) != 0
    }

    /// The first run strictly after `after` (UTC epoch seconds), within five years.
    pub fn next_after(&self, after: i64, tz: &dyn Tz) -> Option<i64> {
        let start = time::to_local(after, tz);
        let hours: Vec<u32> = (0..24).filter(|h| self.hours & (1 << h) != 0).collect();
        let minutes: Vec<u32> = (0..60).filter(|m| self.minutes & (1 << m) != 0).collect();
        if hours.is_empty() || minutes.is_empty() {
            return None;
        }
        // Start one day early: a time missing / repeated around a DST change can land the
        // first candidate on the previous local day.
        for day in (start.day - 1)..(start.day + HORIZON_DAYS) {
            let (_, m, d) = time::civil_from_days(day);
            if !self.day_matches(m, d, time::weekday(day)) {
                continue;
            }
            for &h in &hours {
                for &mi in &minutes {
                    let u = time::from_local(day, h * 60 + mi, tz);
                    if u > after {
                        return Some(u);
                    }
                }
            }
        }
        None
    }

    /// The next `n` runs after `after`.
    pub fn preview(&self, after: i64, n: usize, tz: &dyn Tz) -> Vec<i64> {
        let mut out = Vec::with_capacity(n);
        let mut t = after;
        while out.len() < n {
            match self.next_after(t, tz) {
                Some(u) => {
                    out.push(u);
                    t = u;
                }
                None => break,
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::tests::{utc, Eu};
    use crate::time::{days_from_civil, Fixed};

    #[test]
    fn parse_fields() {
        let c = Cron::parse("*/15 9-17 * * 1-5").unwrap();
        assert!(c.minute_matches(9 * 60) && c.minute_matches(9 * 60 + 45) && !c.minute_matches(9 * 60 + 10));
        assert!(!c.minute_matches(18 * 60));
        assert!(c.day_matches(11, 27, 5) && !c.day_matches(11, 28, 6));
        let names = Cron::parse("0 22 * jan-mar FRI,sun").unwrap();
        assert!(names.day_matches(2, 6, 5) && names.day_matches(2, 1, 0) && !names.day_matches(4, 3, 5));
        assert_eq!(Cron::parse("0 0 * * 7").unwrap().dow, 1);
        assert_eq!(Cron::parse("0 0 * * 0-7").unwrap().dow, 0x7f);
        let steps = Cron::parse("5/20 */6 1-10/3 * *").unwrap();
        assert!(steps.minute_matches(5) && steps.minute_matches(25) && steps.minute_matches(45) && !steps.minute_matches(65));
        assert!(steps.minute_matches(6 * 60 + 5) && !steps.minute_matches(7 * 60 + 5));
        assert!(steps.day_matches(5, 1, 3) && steps.day_matches(5, 4, 3) && steps.day_matches(5, 10, 3) && !steps.day_matches(5, 2, 3));
        for bad in ["", "* * * *", "60 * * * *", "* 24 * * *", "* * 0 * *", "* * * 13 *", "* * * * 8", "*/0 * * * *", "5-1 * * * *", "a * * * *", "* * * * * *"] {
            assert!(Cron::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn next_runs() {
        let tz = Fixed(0);
        let c = Cron::parse("0 22 * * 5").unwrap(); // Fridays 22:00
        // Thu 2026-11-26 12:00 → Fri 27th 22:00.
        assert_eq!(c.next_after(utc(2026, 11, 26, 12, 0), &tz), Some(utc(2026, 11, 27, 22, 0)));
        // exactly at the run → the next week
        assert_eq!(c.next_after(utc(2026, 11, 27, 22, 0), &tz), Some(utc(2026, 12, 4, 22, 0)));
        let p = Cron::parse("*/30 * * * *").unwrap().preview(utc(2026, 1, 1, 10, 10), 3, &tz);
        assert_eq!(p, vec![utc(2026, 1, 1, 10, 30), utc(2026, 1, 1, 11, 0), utc(2026, 1, 1, 11, 30)]);
        // month rollover and leap day
        assert_eq!(Cron::parse("0 0 29 2 *").unwrap().next_after(utc(2025, 3, 1, 0, 0), &tz), Some(utc(2028, 2, 29, 0, 0)));
        assert_eq!(Cron::parse("0 0 31 * *").unwrap().next_after(utc(2026, 4, 1, 0, 0), &tz), Some(utc(2026, 5, 31, 0, 0)));
        assert_eq!(Cron::parse("0 0 30 2 *").unwrap().next_after(utc(2026, 1, 1, 0, 0), &tz), None);
        // dom OR dow when both are restricted
        let either = Cron::parse("0 8 1 * 1").unwrap();
        assert_eq!(either.next_after(utc(2026, 11, 28, 0, 0), &tz), Some(utc(2026, 11, 30, 8, 0))); // Monday 30th
        assert_eq!(either.next_after(utc(2026, 11, 30, 9, 0), &tz), Some(utc(2026, 12, 1, 8, 0))); // the 1st
        // a positive offset: local 09:00 at +03:00 is 06:00 UTC
        assert_eq!(Cron::parse("0 9 * * *").unwrap().next_after(utc(2026, 1, 1, 7, 0), &Fixed(180)), Some(utc(2026, 1, 2, 6, 0)));
    }

    #[test]
    fn dst_changes() {
        let tz = Eu;
        let c = Cron::parse("30 1 * * *").unwrap();
        // Spring: 01:30 does not exist on 29 March 2026 → 02:30 BST = 01:30 UTC.
        assert_eq!(c.next_after(utc(2026, 3, 28, 12, 0), &tz), Some(utc(2026, 3, 29, 1, 30)));
        // then 01:30 BST = 00:30 UTC on the 30th
        assert_eq!(c.next_after(utc(2026, 3, 29, 1, 30), &tz), Some(utc(2026, 3, 30, 0, 30)));
        // Autumn: 01:30 happens twice on 25 October → once, at the first (00:30 UTC).
        let first = c.next_after(utc(2026, 10, 24, 12, 0), &tz).unwrap();
        assert_eq!(first, utc(2026, 10, 25, 0, 30));
        assert_eq!(c.next_after(first, &tz), Some(utc(2026, 10, 26, 1, 30)));
        // Hourly across the autumn change: 01:00 BST, 01:00 GMT is skipped (already ran), 02:00 GMT.
        let h = Cron::parse("0 * * * *").unwrap().preview(utc(2026, 10, 24, 23, 30), 3, &tz);
        assert_eq!(h, vec![utc(2026, 10, 25, 0, 0), utc(2026, 10, 25, 2, 0), utc(2026, 10, 25, 3, 0)]);
        // Daily 09:00 keeps local time across the change.
        let d = Cron::daily(9 * 60, &[]);
        assert_eq!(d.next_after(utc(2026, 3, 28, 10, 0), &tz), Some(utc(2026, 3, 29, 8, 0)));
        assert_eq!(d.next_after(utc(2026, 10, 24, 10, 0), &tz), Some(utc(2026, 10, 25, 9, 0)));
    }

    #[test]
    fn daily_days() {
        let tz = Fixed(0);
        let fri = Cron::daily(22 * 60, &[5]);
        assert_eq!(fri, Cron::parse("0 22 * * 5").unwrap());
        assert_eq!(fri.next_after(utc(2026, 11, 28, 0, 0), &tz), Some(utc(2026, 12, 4, 22, 0)));
        let weekend = Cron::daily(10 * 60 + 15, &[0, 6]);
        assert_eq!(weekend.next_after(utc(2026, 11, 27, 23, 0), &tz), Some(utc(2026, 11, 28, 10, 15)));
        assert_eq!(weekend.next_after(utc(2026, 11, 28, 10, 15), &tz), Some(utc(2026, 11, 29, 10, 15)));
        assert_eq!(days_from_civil(2026, 11, 28) % 7, (days_from_civil(2026, 11, 21)) % 7);
    }

    #[test]
    fn real_windows_zone() {
        // Same rules as the fake, through Windows' own time-zone data.
        let tz = crate::time::Zone("GMT Standard Time".into());
        let c = Cron::parse("30 1 * * *").unwrap();
        assert_eq!(c.next_after(utc(2026, 10, 24, 12, 0), &tz), Some(utc(2026, 10, 25, 0, 30)));
        assert_eq!(c.next_after(utc(2026, 3, 28, 12, 0), &tz), Some(utc(2026, 3, 29, 1, 30)));
    }
}
