//! What the extension reports back: its permission state (`report_state`, kept in memory) and
//! the time spent on the user's distracting / limited sites (`report_usage`, kept in
//! `<data>\bridge\usage.json` for [`KEEP_DAYS`] days). Nothing leaves this PC; the extension only
//! counts the sites the user listed in Settings → Browser.
//!
//! File: `{"days": {"2026-11-28": {"<client>": {"youtube.com": 3600, …}, …}, …}}` — one entry per
//! extension install, so Chrome and Edge add up instead of overwriting each other.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::message::{ExtState, Usage};

/// Days of usage kept.
pub const KEEP_DAYS: i64 = 35;
/// Most extension installs remembered.
const MAX_CLIENTS: usize = 16;

/// `day -> client -> site -> seconds`.
pub type Days = BTreeMap<String, BTreeMap<String, BTreeMap<String, u32>>>;

/// Days since 1970-01-01 of a civil date (proleptic Gregorian).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64 + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Day number of a `YYYY-MM-DD` string.
pub fn day_number(day: &str) -> Option<i64> {
    if !crate::message::valid_day(day) {
        return None;
    }
    Some(days_from_civil(day[..4].parse().ok()?, day[5..7].parse().ok()?, day[8..10].parse().ok()?))
}

/// Merge one report: the client's numbers for that day are replaced (the extension sends the
/// day's running totals). Days older than [`KEEP_DAYS`] before `today` (or more than a day in
/// the future) are refused / dropped.
pub fn merge(days: &mut Days, u: &Usage, today: i64) -> bool {
    let Some(n) = day_number(&u.day) else { return false };
    if n < today - KEEP_DAYS || n > today + 1 {
        return false;
    }
    let sites: BTreeMap<String, u32> = u.sites.iter().filter(|(_, s)| *s > 0).cloned().collect();
    let day = days.entry(u.day.clone()).or_default();
    if sites.is_empty() {
        day.remove(&u.client);
    } else {
        day.insert(u.client.clone(), sites);
    }
    if day.len() > MAX_CLIENTS {
        let drop: Vec<String> = day.keys().take(day.len() - MAX_CLIENTS).cloned().collect();
        for k in drop {
            day.remove(&k);
        }
    }
    days.retain(|d, v| !v.is_empty() && day_number(d).is_some_and(|n| n >= today - KEEP_DAYS));
    true
}

/// Seconds per site over the `n` days ending with `today`, largest first.
pub fn totals(days: &Days, today: i64, n: i64) -> Vec<(String, u64)> {
    let mut sum: BTreeMap<&str, u64> = BTreeMap::new();
    for (d, clients) in days {
        if day_number(d).is_some_and(|x| x > today - n && x <= today) {
            for sites in clients.values() {
                for (s, secs) in sites {
                    *sum.entry(s).or_default() += *secs as u64;
                }
            }
        }
    }
    let mut v: Vec<(String, u64)> = sum.into_iter().map(|(s, n)| (s.to_owned(), n)).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// Parse the file (broken / missing → empty).
pub fn parse(text: &str) -> Days {
    let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or(Value::Null);
    let mut out = Days::new();
    let Some(days) = v.get("days").and_then(Value::as_object) else { return out };
    for (d, clients) in days {
        if day_number(d).is_none() {
            continue;
        }
        let Some(clients) = clients.as_object() else { continue };
        for (c, sites) in clients {
            let Some(sites) = sites.as_object() else { continue };
            let m: BTreeMap<String, u32> = sites
                .iter()
                .filter(|(s, _)| crate::message::valid_host(s))
                .filter_map(|(s, n)| n.as_u64().map(|n| (s.clone(), n.min(crate::message::MAX_DAY_SECS as u64) as u32)))
                .collect();
            if !m.is_empty() {
                out.entry(d.clone()).or_default().insert(c.clone(), m);
            }
        }
    }
    out
}

/// Serialize for the file.
pub fn serialize(days: &Days) -> String {
    serde_json::to_string_pretty(&json!({ "days": days })).unwrap_or_else(|_| "{}".into()) + "\n"
}

/// `1 h 05 min`, `12 min`, `< 1 min` (translated).
pub fn fmt_secs(secs: u64) -> String {
    let m = secs / 60;
    if m == 0 {
        kinora_shell_core::tr("< 1 min")
    } else if m < 60 {
        kinora_shell_core::trf!("%d min", m)
    } else {
        kinora_shell_core::trf!("%d h %ls min", m / 60, format!("{:02}", m % 60))
    }
}

// ---- live store (running Kinora) ---------------------------------------------------------------

struct Store {
    loaded: bool,
    days: Days,
    states: BTreeMap<String, (ExtState, Instant)>,
}

static STORE: Mutex<Store> = Mutex::new(Store { loaded: false, days: BTreeMap::new(), states: BTreeMap::new() });

fn file() -> PathBuf {
    crate::register::bridge_dir_in(&kinora_shell_core::util::data_dir()).join("usage.json")
}

fn load_into(s: &mut Store, path: &Path) {
    if !s.loaded {
        s.days = kinora_shell_core::util::read_text(path).map(|t| parse(&t)).unwrap_or_default();
        s.loaded = true;
    }
}

/// Local day number of today (Kinora's clock).
pub fn today() -> i64 {
    let (y, mo, d, ..) = kinora_shot::output::local_now();
    days_from_civil(y as i64, mo as u32, d as u32)
}

/// Store a usage report.
pub fn report_usage(u: &Usage) -> Result<(), String> {
    let path = file();
    let mut s = STORE.lock();
    load_into(&mut s, &path);
    if !merge(&mut s.days, u, today()) {
        return Err("the day is out of range".into());
    }
    let text = serialize(&s.days);
    drop(s);
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
    }
    kinora_shell_core::util::write_atomic(&path, text.as_bytes()).map_err(|e| e.to_string())
}

/// Store a state report.
pub fn report_state(st: ExtState) {
    let mut s = STORE.lock();
    s.states.insert(st.client.clone(), (st, Instant::now()));
    if s.states.len() > MAX_CLIENTS {
        if let Some(oldest) = s.states.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| k.clone()) {
            s.states.remove(&oldest);
        }
    }
}

/// Extension installs that reported in the last `within` seconds: (state, seconds ago).
pub fn states(within: u64) -> Vec<(ExtState, u64)> {
    STORE.lock().states.values().map(|(st, t)| (st.clone(), t.elapsed().as_secs())).filter(|(_, a)| *a <= within).collect()
}

/// Seconds per site in the last 7 days (today included), largest first.
pub fn week() -> Vec<(String, u64)> {
    let path = file();
    let mut s = STORE.lock();
    load_into(&mut s, &path);
    totals(&s.days, today(), 7)
}

/// Seconds per site today.
pub fn today_totals() -> Vec<(String, u64)> {
    let path = file();
    let mut s = STORE.lock();
    load_into(&mut s, &path);
    totals(&s.days, today(), 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(client: &str, day: &str, sites: &[(&str, u32)]) -> Usage {
        Usage { client: client.into(), day: day.into(), sites: sites.iter().map(|(s, n)| (s.to_string(), *n)).collect() }
    }

    #[test]
    fn civil_days() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11017);
        assert_eq!(day_number("2026-11-28").unwrap() - day_number("2026-11-21").unwrap(), 7);
        assert_eq!(day_number("2024-03-01").unwrap() - day_number("2024-02-28").unwrap(), 2, "leap year");
        assert_eq!(day_number("nope"), None);
    }

    #[test]
    fn merge_and_week() {
        let today = day_number("2026-11-28").unwrap();
        let mut d = Days::new();
        assert!(merge(&mut d, &u("chrome-aaaa", "2026-11-28", &[("youtube.com", 600), ("x.com", 0)]), today));
        assert!(merge(&mut d, &u("edge-bbbbbb", "2026-11-28", &[("youtube.com", 300)]), today));
        // running totals: a later report of the same client replaces its numbers
        assert!(merge(&mut d, &u("chrome-aaaa", "2026-11-28", &[("youtube.com", 900)]), today));
        assert!(merge(&mut d, &u("chrome-aaaa", "2026-11-22", &[("reddit.com", 120)]), today));
        assert!(merge(&mut d, &u("chrome-aaaa", "2026-11-21", &[("reddit.com", 9999)]), today), "kept, but outside the week");
        assert!(!merge(&mut d, &u("chrome-aaaa", "2026-01-01", &[("reddit.com", 1)]), today), "too old");
        assert!(!merge(&mut d, &u("chrome-aaaa", "2026-12-30", &[("reddit.com", 1)]), today), "future");
        assert_eq!(totals(&d, today, 7), vec![("youtube.com".into(), 1200), ("reddit.com".into(), 120)]);
        assert_eq!(totals(&d, today, 1), vec![("youtube.com".into(), 1200)]);
        assert!(!d["2026-11-28"]["chrome-aaaa"].contains_key("x.com"), "zeros are not stored");
        // file round trip
        let back = parse(&serialize(&d));
        assert_eq!(back, d);
        // the day drops out of the file after KEEP_DAYS
        let later = today + KEEP_DAYS + 7;
        merge(&mut d, &u("chrome-aaaa", "2027-01-08", &[("a.com", 1)]), later);
        assert!(!d.contains_key("2026-11-21") && !d.contains_key("2026-11-22"));
    }

    #[test]
    fn broken_file_is_ignored() {
        assert!(parse("not json").is_empty());
        let d = parse(r#"{"days": {"2026-11-28": {"c": {"youtube.com": 99999999, "BAD HOST": 5, "a.com": "x"}}, "junk": {}}}"#);
        assert_eq!(d["2026-11-28"]["c"], BTreeMap::from([("youtube.com".to_string(), 86_400)]));
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn formatting() {
        assert_eq!(fmt_secs(30), "< 1 min");
        assert_eq!(fmt_secs(12 * 60 + 5), "12 min");
        assert_eq!(fmt_secs(65 * 60), "1 h 05 min");
    }
}
