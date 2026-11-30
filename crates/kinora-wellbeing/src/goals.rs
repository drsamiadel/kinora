//! Screen-time goals ("Games ≤ 2 h on workdays"), stored as settings list entries
//! `"<target>|<minutes>|<days>"` with target `total`, a category key, or `app:<app id>`, and
//! days `every` / `workdays` / `weekends`.

use chrono::Weekday;

use crate::category::Category;
use crate::report::DayReport;

/// What a goal limits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// All screen time.
    Total,
    /// One category.
    Cat(Category),
    /// One app id.
    App(String),
}

/// Which days a goal applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Days {
    /// Every day.
    Every,
    /// Days that are not weekend days.
    Workdays,
    /// Weekend days.
    Weekends,
}

impl Days {
    /// All, in display order.
    pub const ALL: [Days; 3] = [Days::Every, Days::Workdays, Days::Weekends];
    /// Stable key.
    pub fn key(self) -> &'static str {
        match self {
            Days::Every => "every",
            Days::Workdays => "workdays",
            Days::Weekends => "weekends",
        }
    }
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Days::Every => "Every day",
            Days::Workdays => "Workdays",
            Days::Weekends => "Weekends",
        }
    }
    fn parse(s: &str) -> Option<Days> {
        Days::ALL.into_iter().find(|d| d.key() == s.trim().to_ascii_lowercase())
    }
}

/// A daily limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    /// What is limited.
    pub target: Target,
    /// Limit in minutes per day.
    pub minutes: u32,
    /// Days it applies to.
    pub days: Days,
}

/// Weekend choices (settings `wellbeing.weekend` index).
pub const WEEKENDS: [&str; 4] = ["Saturday and Sunday", "Friday and Saturday", "Friday", "Sunday"];

/// Weekend days for a [`WEEKENDS`] index.
pub fn weekend_days(choice: i32) -> &'static [Weekday] {
    match choice {
        1 => &[Weekday::Fri, Weekday::Sat],
        2 => &[Weekday::Fri],
        3 => &[Weekday::Sun],
        _ => &[Weekday::Sat, Weekday::Sun],
    }
}

/// Progress of one goal on one day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Seconds used.
    pub used: u32,
    /// Limit in seconds.
    pub limit: u32,
    /// Does the goal apply today?
    pub applies: bool,
}

impl Status {
    /// Over the limit (and the goal applies today)?
    pub fn exceeded(&self) -> bool {
        self.applies && self.used > self.limit
    }
}

impl Goal {
    /// Parse the settings form.
    pub fn parse(s: &str) -> Option<Goal> {
        let mut it = s.rsplitn(3, '|');
        let days = Days::parse(it.next()?)?;
        let minutes: u32 = it.next()?.trim().parse().ok().filter(|m| *m > 0 && *m <= 24 * 60)?;
        let t = it.next()?.trim();
        let target = if t.eq_ignore_ascii_case("total") {
            Target::Total
        } else if let Some(app) = t.strip_prefix("app:") {
            if app.is_empty() {
                return None;
            }
            Target::App(app.to_owned())
        } else {
            Target::Cat(Category::from_key(t)?)
        };
        Some(Goal { target, minutes, days })
    }

    /// Back to the settings form.
    pub fn to_setting(&self) -> String {
        let t = match &self.target {
            Target::Total => "total".to_owned(),
            Target::Cat(c) => c.key().to_owned(),
            Target::App(a) => format!("app:{a}"),
        };
        format!("{t}|{}|{}", self.minutes, self.days.key())
    }

    /// Does the goal apply on `day` given the weekend days?
    pub fn applies(&self, day: Weekday, weekend: &[Weekday]) -> bool {
        match self.days {
            Days::Every => true,
            Days::Workdays => !weekend.contains(&day),
            Days::Weekends => weekend.contains(&day),
        }
    }

    /// Seconds counted against the goal in a day report.
    pub fn used(&self, r: &DayReport) -> u32 {
        match &self.target {
            Target::Total => r.total,
            Target::Cat(c) => r.cat(*c),
            Target::App(a) => r.app(a),
        }
    }

    /// Evaluate on a day.
    pub fn status(&self, r: &DayReport, day: Weekday, weekend: &[Weekday]) -> Status {
        Status { used: self.used(r), limit: self.minutes * 60, applies: self.applies(day, weekend) }
    }
}

/// Parse a settings list (invalid entries dropped).
pub fn parse_list<S: AsRef<str>>(list: &[S]) -> Vec<Goal> {
    list.iter().filter_map(|s| Goal::parse(s.as_ref())).collect()
}

/// The goal offered by default: games at most 2 hours on workdays.
pub fn default_goal() -> Goal {
    Goal { target: Target::Cat(Category::Games), minutes: 120, days: Days::Workdays }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(games: u32, total: u32) -> DayReport {
        let mut r = DayReport { total, ..Default::default() };
        r.cats[Category::Games.index()] = games;
        r.apps.push(crate::report::AppUsage { app: r"c:\a|b\x.exe".into(), secs: 500, cat: Category::Other });
        r
    }

    #[test]
    fn parse_and_format() {
        let g = Goal::parse("games|120|workdays").unwrap();
        assert_eq!(g, default_goal());
        assert_eq!(Goal::parse(&g.to_setting()), Some(g));
        let a = Goal::parse(r"app:c:\a|b\x.exe|30|every").unwrap();
        assert_eq!(a.target, Target::App(r"c:\a|b\x.exe".into()));
        assert_eq!(Goal::parse(&a.to_setting()), Some(a));
        assert_eq!(Goal::parse("Total|300|weekends").unwrap().target, Target::Total);
        for bad in ["games|0|every", "games|x|every", "nope|10|every", "games|10|someday", "app:|10|every", ""] {
            assert_eq!(Goal::parse(bad), None, "{bad}");
        }
        assert_eq!(parse_list(&["games|60|every", "bad"]).len(), 1);
    }

    #[test]
    fn evaluation() {
        let g = default_goal();
        let sat_sun = weekend_days(0);
        let fri_sat = weekend_days(1);
        let r = report(2 * 3600 + 60, 5 * 3600);
        assert!(g.status(&r, Weekday::Mon, sat_sun).exceeded());
        assert!(!g.status(&r, Weekday::Sat, sat_sun).exceeded(), "weekend: goal does not apply");
        assert!(g.status(&r, Weekday::Sun, fri_sat).exceeded(), "Sunday is a workday with a Fri/Sat weekend");
        assert!(!g.status(&report(7200, 0), Weekday::Mon, sat_sun).exceeded(), "exactly at the limit is fine");
        let t = Goal { target: Target::Total, minutes: 240, days: Days::Weekends };
        assert!(t.status(&r, Weekday::Fri, fri_sat).exceeded());
        assert!(!t.status(&r, Weekday::Thu, fri_sat).applies);
        let a = Goal { target: Target::App(r"c:\a|b\x.exe".into()), minutes: 5, days: Days::Every };
        assert_eq!(a.used(&r), 500);
        assert!(a.status(&r, Weekday::Wed, sat_sun).exceeded());
    }
}
