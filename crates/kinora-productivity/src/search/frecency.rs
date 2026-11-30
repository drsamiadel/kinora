//! Launch history ("frecency": frequency + recency), stored in `<data dir>\search_history.txt`
//! as `key \t count \t unix-time` lines. Keys: `app:<app id>`, `file:<path>`. Any thread.

use std::collections::HashMap;
use std::path::PathBuf;

use parking_lot::Mutex;

#[derive(Clone, Copy, Default)]
struct Use {
    count: u32,
    last: i64,
}

static HIST: Mutex<Option<HashMap<String, Use>>> = Mutex::new(None);

fn path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("search_history.txt")
}

fn parse(text: &str) -> HashMap<String, Use> {
    let mut m = HashMap::new();
    for line in text.lines() {
        let mut it = line.trim_end_matches('\r').split('\t');
        let (Some(k), Some(c), Some(t)) = (it.next(), it.next(), it.next()) else { continue };
        if let (Ok(count), Ok(last)) = (c.parse(), t.parse()) {
            m.insert(k.to_owned(), Use { count, last });
        }
    }
    m
}

fn with<R>(f: impl FnOnce(&mut HashMap<String, Use>) -> R) -> R {
    let mut g = HIST.lock();
    let m = g.get_or_insert_with(|| kinora_shell_core::util::read_text(&path()).map(|t| parse(&t)).unwrap_or_default());
    f(m)
}

/// Bonus (0..25) from how often and how recently `key` was launched; halves over ~2 weeks.
pub fn bonus_at(count: u32, last: i64, now: i64) -> f64 {
    if count == 0 {
        return 0.0;
    }
    let days = ((now - last) as f64 / 86400.0).max(0.0);
    (6.0 * (1.0 + count as f64).log2()).min(25.0) / (1.0 + days / 14.0)
}

/// Frecency bonus of a key.
pub fn bonus(key: &str) -> f64 {
    let now = crate::unix_now();
    with(|m| m.get(key).map(|u| bonus_at(u.count, u.last, now)).unwrap_or(0.0))
}

/// Record a launch and save (small file, written synchronously).
pub fn record(key: &str) {
    let text = with(|m| {
        let u = m.entry(key.to_owned()).or_default();
        u.count = (u.count + 1).min(100_000);
        u.last = crate::unix_now();
        let mut out = String::new();
        for (k, u) in m.iter() {
            out.push_str(&format!("{k}\t{}\t{}\n", u.count, u.last));
        }
        out
    });
    let _ = kinora_shell_core::util::write_atomic(&path(), text.as_bytes());
}

/// Forget every launch.
pub fn clear() {
    *HIST.lock() = Some(HashMap::new());
    let _ = std::fs::remove_file(path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bonus_grows_with_use_and_fades_with_time() {
        let now = 1_000_000_000;
        assert_eq!(bonus_at(0, now, now), 0.0);
        let once = bonus_at(1, now, now);
        let often = bonus_at(20, now, now);
        let old = bonus_at(20, now - 28 * 86400, now);
        assert!((once - 6.0).abs() < 1e-9);
        assert!(often > once && often <= 25.0);
        assert!((old - often / 3.0).abs() < 1e-9);
    }

    #[test]
    fn parses_history() {
        let m = parse("app:notepad\t3\t100\r\nbad line\nfile:C:\\x.txt\t1\t5\n");
        assert_eq!(m.len(), 2);
        assert_eq!(m["app:notepad"].count, 3);
        assert_eq!(m["file:C:\\x.txt"].last, 5);
    }
}
