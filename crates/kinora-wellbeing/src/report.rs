//! Aggregation of stored entries into what the Screen time view shows: per-hour stacked
//! categories, top apps and sites, category totals, a week, focus vs gaming, CSV export.
//! Pure functions; classification is passed in so category edits apply to old days too.

use std::collections::HashMap;

use chrono::{NaiveDate, TimeZone};

use crate::category::{Category, COUNT};
use crate::entry::{local_date, local_hour, Entry};

/// Seconds per category.
pub type Cats = [u32; COUNT];

/// Time on one app.
#[derive(Clone, Debug, PartialEq)]
pub struct AppUsage {
    /// App id.
    pub app: String,
    /// Seconds.
    pub secs: u32,
    /// Category of the app itself (without sites).
    pub cat: Category,
}

/// Time on one site (all browsers together).
#[derive(Clone, Debug, PartialEq)]
pub struct SiteUsage {
    /// Site name.
    pub site: String,
    /// Seconds.
    pub secs: u32,
    /// Category.
    pub cat: Category,
}

/// One day, aggregated.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DayReport {
    /// The day.
    pub date: NaiveDate,
    /// Total seconds.
    pub total: u32,
    /// Seconds per category.
    pub cats: Cats,
    /// Seconds per category for each local hour 0–23.
    pub hours: Vec<Cats>,
    /// Apps, most used first.
    pub apps: Vec<AppUsage>,
    /// Sites, most used first.
    pub sites: Vec<SiteUsage>,
}

impl DayReport {
    /// Seconds in one category.
    pub fn cat(&self, c: Category) -> u32 {
        self.cats[c.index()]
    }
    /// Seconds on one app.
    pub fn app(&self, app: &str) -> u32 {
        self.apps.iter().find(|a| a.app == app).map(|a| a.secs).unwrap_or(0)
    }
}

/// Aggregate one day's entries. `classify(app, site)` gives the category.
pub fn day_report<Tz: TimeZone>(date: NaiveDate, entries: &[Entry], tz: &Tz, classify: &dyn Fn(&str, Option<&str>) -> Category) -> DayReport {
    let mut r = DayReport { date, hours: vec![[0; COUNT]; 24], ..Default::default() };
    let mut apps: HashMap<&str, u32> = HashMap::new();
    let mut sites: HashMap<&str, (u32, Category)> = HashMap::new();
    let mut cache: HashMap<(&str, Option<&str>), Category> = HashMap::new();
    for e in entries {
        if local_date(e.h, tz) != date {
            continue;
        }
        let cat = *cache.entry((e.a.as_str(), e.s.as_deref())).or_insert_with(|| classify(&e.a, e.s.as_deref()));
        r.total += e.d;
        r.cats[cat.index()] += e.d;
        r.hours[local_hour(e.h, tz)][cat.index()] += e.d;
        *apps.entry(e.a.as_str()).or_default() += e.d;
        if let Some(s) = e.s.as_deref() {
            let x = sites.entry(s).or_insert((0, cat));
            x.0 += e.d;
        }
    }
    r.apps = apps.into_iter().map(|(a, secs)| AppUsage { app: a.to_owned(), secs, cat: classify(a, None) }).collect();
    r.apps.sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.app.cmp(&b.app)));
    r.sites = sites.into_iter().map(|(s, (secs, cat))| SiteUsage { site: s.to_owned(), secs, cat }).collect();
    r.sites.sort_by(|a, b| b.secs.cmp(&a.secs).then_with(|| a.site.cmp(&b.site)));
    r
}

/// Focus (Work & Dev) vs gaming seconds.
pub fn focus_vs_gaming(cats: &Cats) -> (u32, u32) {
    (cats[Category::Work.index()], cats[Category::Games.index()])
}

/// Sum category arrays.
pub fn sum(days: &[Cats]) -> Cats {
    let mut t = [0; COUNT];
    for d in days {
        for (i, v) in d.iter().enumerate() {
            t[i] += v;
        }
    }
    t
}

/// `"2 h 05 min"`-style English parts: (hours, minutes), rounded to the minute.
pub fn hm(secs: u32) -> (u32, u32) {
    let m = (secs + 30) / 60;
    (m / 60, m % 60)
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

/// CSV of entries (one row per hour, app and site): `date,hour,app,app_id,site,category,minutes`.
/// `name(app)` gives the friendly app name.
pub fn csv<Tz: TimeZone>(entries: &[Entry], tz: &Tz, name: &dyn Fn(&str) -> String, classify: &dyn Fn(&str, Option<&str>) -> Category) -> String {
    let mut out = String::from("date,hour,app,app_id,site,category,minutes\n");
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.h.cmp(&b.h).then(b.d.cmp(&a.d)));
    for e in sorted {
        let cat = classify(&e.a, e.s.as_deref());
        out.push_str(&format!(
            "{},{:02}:00,{},{},{},{},{:.1}\n",
            local_date(e.h, tz).format("%Y-%m-%d"),
            local_hour(e.h, tz),
            csv_field(&name(&e.a)),
            csv_field(&e.a),
            csv_field(e.s.as_deref().unwrap_or("")),
            cat.label(),
            e.d as f64 / 60.0
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::category::Mapping;
    use chrono::FixedOffset;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(3 * 3600).unwrap()
    }

    fn h(hh: u32) -> i64 {
        tz().with_ymd_and_hms(2026, 11, 27, hh, 0, 0).unwrap().timestamp()
    }

    #[test]
    fn aggregates_by_hour_app_site_and_category() {
        let m = Mapping::default();
        let classify = |a: &str, s: Option<&str>| m.classify(a, "", s);
        let chrome = r"c:\program files\google\chrome\application\chrome.exe";
        let es = vec![
            Entry { h: h(9), d: 1800, a: r"c:\x\code.exe".into(), s: None },
            Entry { h: h(9), d: 600, a: chrome.into(), s: Some("YouTube".into()) },
            Entry { h: h(10), d: 1200, a: chrome.into(), s: Some("GitHub".into()) },
            Entry { h: h(10), d: 300, a: chrome.into(), s: None },
            Entry { h: h(22), d: 3600, a: r"c:\riot\valorant.exe".into(), s: None },
            Entry { h: h(22) + 86400, d: 999, a: "next day".into(), s: None },
        ];
        let date = NaiveDate::from_ymd_opt(2026, 11, 27).unwrap();
        let r = day_report(date, &es, &tz(), &classify);
        assert_eq!(r.total, 1800 + 600 + 1200 + 300 + 3600);
        assert_eq!(r.cat(Category::Work), 1800 + 1200);
        assert_eq!(r.cat(Category::Media), 600);
        assert_eq!(r.cat(Category::Browsing), 300);
        assert_eq!(r.cat(Category::Games), 3600);
        assert_eq!(r.hours[9][Category::Work.index()], 1800);
        assert_eq!(r.hours[10].iter().sum::<u32>(), 1500);
        assert_eq!(r.apps[0].app, r"c:\riot\valorant.exe");
        assert_eq!(r.app(chrome), 2100);
        assert_eq!(r.apps.iter().find(|a| a.app == chrome).unwrap().cat, Category::Browsing);
        assert_eq!(r.sites.iter().map(|s| s.site.as_str()).collect::<Vec<_>>(), vec!["GitHub", "YouTube"]);
        assert_eq!(focus_vs_gaming(&r.cats), (3000, 3600));
        assert_eq!(sum(&[r.cats, r.cats])[Category::Games.index()], 7200);
    }

    #[test]
    fn hours_and_minutes() {
        assert_eq!(hm(0), (0, 0));
        assert_eq!(hm(29), (0, 0));
        assert_eq!(hm(30), (0, 1));
        assert_eq!(hm(3600 + 5 * 60), (1, 5));
    }

    #[test]
    fn csv_rows() {
        let es = vec![Entry { h: h(9), d: 90, a: r"c:\x\a,b.exe".into(), s: None }];
        let text = csv(&es, &tz(), &|_| "Say \"hi\"".into(), &|_, _| Category::Other);
        let row = text.lines().nth(1).unwrap();
        assert_eq!(row, "2026-11-27,09:00,\"Say \"\"hi\"\"\",\"c:\\x\\a,b.exe\",,Other,1.5");
    }
}
