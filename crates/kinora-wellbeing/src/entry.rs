//! Stored activity: one [`Entry`] = seconds spent on one app (and site) inside one local clock
//! hour. Day files are JSON lines (`activity\YYYY-MM-DD.jsonl`): appended while the day runs,
//! rewritten aggregated ([`coalesce`]) once the day is over. Spans are split at local hour
//! boundaries before storing, so every entry belongs to exactly one hour of one day (day
//! rollover falls out of that).

use std::collections::HashMap;

use chrono::{NaiveDate, TimeZone, Timelike};
use serde::{Deserialize, Serialize};

use crate::clock::Span;

/// Seconds on one app (and site) in one local hour.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Start of the local hour (unix s).
    pub h: i64,
    /// Seconds used in that hour.
    pub d: u32,
    /// App id.
    pub a: String,
    /// Site (browsers only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<String>,
}

/// Header line of an aggregated (finished) day file.
pub const COMPACT_HEADER: &str = "{\"compact\":1}";

/// Local calendar date of unix time `t`.
pub fn local_date<Tz: TimeZone>(t: i64, tz: &Tz) -> NaiveDate {
    tz.timestamp_opt(t, 0).earliest().map(|d| d.date_naive()).unwrap_or_default()
}

/// Local hour (0–23) of unix time `t`.
pub fn local_hour<Tz: TimeZone>(t: i64, tz: &Tz) -> usize {
    tz.timestamp_opt(t, 0).earliest().map(|d| d.hour() as usize).unwrap_or(0).min(23)
}

/// Start of the local hour containing `t` (unix s).
pub fn hour_start<Tz: TimeZone>(t: i64, tz: &Tz) -> i64 {
    match tz.timestamp_opt(t, 0).earliest() {
        Some(d) => t - (d.minute() as i64 * 60 + d.second() as i64),
        None => t - t.rem_euclid(3600),
    }
}

/// Split a span at local hour boundaries into entries.
pub fn split<Tz: TimeZone>(span: &Span, tz: &Tz) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut t = span.start;
    while t < span.end {
        let h = hour_start(t, tz);
        let next = (h + 3600).min(span.end).max(t + 1);
        out.push(Entry { h, d: (next - t) as u32, a: span.key.app.clone(), s: span.key.site.clone() });
        t = next;
    }
    out
}

/// Merge entries with the same hour, app and site (order: by hour, then first appearance).
pub fn coalesce(entries: &[Entry]) -> Vec<Entry> {
    let mut idx: HashMap<(i64, &str, Option<&str>), usize> = HashMap::new();
    let mut out: Vec<Entry> = Vec::new();
    for e in entries {
        let k = (e.h, e.a.as_str(), e.s.as_deref());
        match idx.get(&k) {
            Some(&i) => out[i].d = out[i].d.saturating_add(e.d),
            None => {
                idx.insert(k, out.len());
                out.push(e.clone());
            }
        }
    }
    out.sort_by_key(|e| e.h);
    out
}

/// Parse a day file (bad / partial lines and the header are skipped).
pub fn parse_lines(text: &str) -> Vec<Entry> {
    text.lines().filter_map(|l| serde_json::from_str::<Entry>(l.trim()).ok()).filter(|e| e.d > 0 && !e.a.is_empty()).collect()
}

/// Entries as JSON lines (each ends with `\n`).
pub fn to_lines(entries: &[Entry]) -> String {
    let mut s = String::new();
    for e in entries {
        if let Ok(l) = serde_json::to_string(e) {
            s.push_str(&l);
            s.push('\n');
        }
    }
    s
}

/// A finished day file: header + aggregated entries.
pub fn compact_text(entries: &[Entry]) -> String {
    format!("{COMPACT_HEADER}\n{}", to_lines(&coalesce(entries)))
}

/// File name of a day (`2026-11-27.jsonl`).
pub fn file_name(d: NaiveDate) -> String {
    format!("{}.jsonl", d.format("%Y-%m-%d"))
}

/// Date of a day file name.
pub fn parse_file_name(name: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(name.strip_suffix(".jsonl")?, "%Y-%m-%d").ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::Key;
    use chrono::FixedOffset;

    fn tz() -> FixedOffset {
        FixedOffset::east_opt(2 * 3600).unwrap() // like Cairo in winter
    }

    fn at(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> i64 {
        tz().with_ymd_and_hms(y, m, d, hh, mm, 0).unwrap().timestamp()
    }

    #[test]
    fn split_at_hours() {
        let span = Span { key: Key::app("a"), start: at(2026, 11, 27, 9, 50), end: at(2026, 11, 27, 11, 5) };
        let e = split(&span, &tz());
        assert_eq!(e.len(), 3);
        assert_eq!(e.iter().map(|x| x.d).collect::<Vec<_>>(), vec![600, 3600, 300]);
        assert_eq!(local_hour(e[0].h, &tz()), 9);
        assert_eq!(local_hour(e[2].h, &tz()), 11);
        assert_eq!(e.iter().map(|x| x.d as i64).sum::<i64>(), span.end - span.start);
    }

    #[test]
    fn day_rollover() {
        let span = Span { key: Key { app: "a".into(), site: Some("YouTube".into()) }, start: at(2026, 11, 27, 23, 50), end: at(2026, 11, 28, 0, 10) };
        let e = split(&span, &tz());
        assert_eq!(e.len(), 2);
        assert_eq!(local_date(e[0].h, &tz()), NaiveDate::from_ymd_opt(2026, 11, 27).unwrap());
        assert_eq!(local_date(e[1].h, &tz()), NaiveDate::from_ymd_opt(2026, 11, 28).unwrap());
        assert_eq!((e[0].d, e[1].d), (600, 600));
        assert_eq!(e[1].s.as_deref(), Some("YouTube"));
    }

    #[test]
    fn half_hour_offsets() {
        let ist = FixedOffset::east_opt(5 * 3600 + 1800).unwrap();
        let start = ist.with_ymd_and_hms(2026, 1, 1, 10, 45, 0).unwrap().timestamp();
        let e = split(&Span { key: Key::app("a"), start, end: start + 1800 }, &ist);
        assert_eq!(e.iter().map(|x| x.d).collect::<Vec<_>>(), vec![900, 900]);
        assert_eq!(local_hour(e[1].h, &ist), 11);
    }

    #[test]
    fn coalesce_and_roundtrip() {
        let h = at(2026, 11, 27, 10, 0);
        let es = vec![
            Entry { h, d: 10, a: "a".into(), s: None },
            Entry { h, d: 5, a: "b".into(), s: None },
            Entry { h, d: 20, a: "a".into(), s: None },
            Entry { h, d: 7, a: "a".into(), s: Some("x.com".into()) },
            Entry { h: h + 3600, d: 1, a: "a".into(), s: None },
        ];
        let c = coalesce(&es);
        assert_eq!(c.len(), 4);
        assert_eq!(c[0].d, 30);
        let text = compact_text(&es);
        assert!(text.starts_with(COMPACT_HEADER));
        let back = parse_lines(&format!("{text}{{\"h\":1,\"d\":3,\"a\":\"z\"\n"));
        assert_eq!(back, c, "header and the torn last line are skipped");
        assert_eq!(parse_file_name(&file_name(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap())), NaiveDate::from_ymd_opt(2026, 1, 2));
    }
}
