//! Small persistent state in `<data dir>\faith.json`: tasbeeh totals per day, ayah-of-the-day
//! history, which daily notices were already shown. Saved atomically, debounced.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use kinora_shell_core::util;

/// One ayah of the day.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct AyahEntry {
    /// Local date `YYYY-MM-DD`.
    pub date: String,
    /// Surah 1..=114.
    pub surah: u16,
    /// Ayah within the surah.
    pub ayah: u16,
    /// Arabic text (Uthmani).
    pub text: String,
    /// Tafsir al-Muyassar.
    #[serde(default)]
    pub tafsir: String,
    /// Translation in the Quran tool's language (may be empty).
    #[serde(default)]
    pub translation: String,
    /// Surah name, Arabic.
    #[serde(default)]
    pub surah_ar: String,
    /// Surah name, transliterated.
    #[serde(default)]
    pub surah_en: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Data {
    /// `YYYY-MM-DD` → count.
    #[serde(default)]
    tasbeeh: BTreeMap<String, u32>,
    /// Newest last.
    #[serde(default)]
    ayahs: Vec<AyahEntry>,
    /// `kind` → date it was last shown (`"ayah"`, `"morning"`, …).
    #[serde(default)]
    shown: BTreeMap<String, String>,
}

static DATA: LazyLock<Mutex<Data>> = LazyLock::new(|| {
    let d = util::read_text(&path()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    Mutex::new(d)
});
static PENDING: AtomicBool = AtomicBool::new(false);

const HISTORY: usize = 60;
const TASBEEH_DAYS: usize = 400;

fn path() -> std::path::PathBuf {
    util::data_dir().join("faith.json")
}

/// Write now (if anything changed).
pub fn flush() {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    let json = serde_json::to_string_pretty(&*DATA.lock()).unwrap_or_default();
    if let Err(e) = util::write_atomic(&path(), json.as_bytes()) {
        log::warn!("faith: could not save faith.json ({e})");
    }
}

fn save_soon() {
    if PENDING.swap(true, Ordering::SeqCst) {
        return; // a save is already scheduled
    }
    let _ = std::thread::Builder::new().name("kinora-faith-save".into()).spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(1500));
        flush();
    });
}

/// Add `n` to today's tasbeeh total; returns the new total.
pub fn tasbeeh_add(date: &str, n: u32) -> u32 {
    let mut d = DATA.lock();
    let v = d.tasbeeh.entry(date.to_owned()).or_insert(0);
    *v = v.saturating_add(n);
    let out = *v;
    while d.tasbeeh.len() > TASBEEH_DAYS {
        let first = d.tasbeeh.keys().next().cloned();
        if let Some(k) = first {
            d.tasbeeh.remove(&k);
        }
    }
    drop(d);
    save_soon();
    out
}

/// Tasbeeh total of a day.
pub fn tasbeeh_on(date: &str) -> u32 {
    DATA.lock().tasbeeh.get(date).copied().unwrap_or(0)
}

/// Every recorded day (oldest first).
pub fn tasbeeh_days() -> Vec<(String, u32)> {
    DATA.lock().tasbeeh.iter().map(|(k, v)| (k.clone(), *v)).collect()
}

/// Ayah history, newest first.
pub fn ayahs() -> Vec<AyahEntry> {
    DATA.lock().ayahs.iter().rev().cloned().collect()
}

/// The ayah of `date` if it is stored.
pub fn ayah_on(date: &str) -> Option<AyahEntry> {
    DATA.lock().ayahs.iter().rev().find(|a| a.date == date).cloned()
}

/// Store an ayah of the day (replacing that date's entry).
pub fn put_ayah(e: AyahEntry) {
    let mut d = DATA.lock();
    d.ayahs.retain(|a| a.date != e.date);
    d.ayahs.push(e);
    let n = d.ayahs.len();
    if n > HISTORY {
        d.ayahs.drain(..n - HISTORY);
    }
    drop(d);
    save_soon();
}

/// Was the daily notice `kind` already shown on `date`?
pub fn shown(kind: &str, date: &str) -> bool {
    DATA.lock().shown.get(kind).is_some_and(|d| d == date)
}

/// Remember that `kind` was shown on `date`.
pub fn mark_shown(kind: &str, date: &str) {
    DATA.lock().shown.insert(kind.to_owned(), date.to_owned());
    save_soon();
}
