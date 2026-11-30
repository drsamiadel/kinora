//! Bundled adhkar (Hisn al-Muslim): morning, evening, after prayer and before sleep, each item
//! with its repetition count and source. Parsed once from `data/adhkar.json`.

use std::sync::LazyLock;

use serde::Deserialize;

/// One dhikr.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Item {
    /// Arabic text (with tashkeel).
    pub text: String,
    /// Times to say it.
    pub count: u32,
    /// Narration / reference (Arabic).
    #[serde(default)]
    pub source: String,
}

/// A set of adhkar.
#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct Set {
    /// `morning`, `evening`, `after`, `sleep`.
    pub id: String,
    /// English title.
    pub en: String,
    /// Arabic title.
    pub ar: String,
    /// Turkish title.
    pub tr: String,
    /// The adhkar.
    pub items: Vec<Item>,
}

impl Set {
    /// Title in a UI language.
    pub fn title(&self, lang: &str) -> &str {
        match lang {
            "ar" => &self.ar,
            "tr" => &self.tr,
            _ => &self.en,
        }
    }
}

#[derive(Deserialize)]
struct File {
    #[serde(default)]
    source: String,
    sets: Vec<Set>,
}

/// The raw bundled JSON.
pub const JSON: &str = include_str!("../data/adhkar.json");

static DATA: LazyLock<File> = LazyLock::new(|| match serde_json::from_str::<File>(JSON) {
    Ok(f) => f,
    Err(e) => {
        log::error!("faith: adhkar.json unreadable: {e}");
        File { source: String::new(), sets: Vec::new() }
    }
});

/// Set ids in display order.
pub const IDS: [&str; 4] = ["morning", "evening", "after", "sleep"];

/// Every set.
pub fn sets() -> &'static [Set] {
    &DATA.sets
}

/// A set by id.
pub fn set(id: &str) -> Option<&'static Set> {
    DATA.sets.iter().find(|s| s.id == id)
}

/// Book the texts come from.
pub fn source() -> &'static str {
    &DATA.source
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adhkar_json_loads() {
        let f: File = serde_json::from_str(JSON).expect("valid JSON");
        assert_eq!(f.sets.len(), 4);
        for id in IDS {
            let s = set(id).unwrap_or_else(|| panic!("set {id}"));
            assert!(s.items.len() >= 10, "{id}: {}", s.items.len());
            assert!(!s.en.is_empty() && !s.ar.is_empty() && !s.tr.is_empty());
            for it in &s.items {
                assert!(it.count >= 1);
                assert!(it.text.chars().any(|c| ('\u{0621}'..='\u{064A}').contains(&c)), "Arabic text");
                assert!(!it.source.is_empty());
            }
        }
        // After-prayer tasbeeh: 33 + 33 + 33 + 1 = 100.
        let after = set("after").unwrap();
        let tasbih: u32 = after.items[4..8].iter().map(|i| i.count).sum();
        assert_eq!(tasbih, 100);
        // Before sleep: 33 + 33 + 34.
        let sleep = set("sleep").unwrap();
        assert!(sleep.items.iter().any(|i| i.count == 34));
        assert_eq!(set("morning").unwrap().title("ar"), "أذكار الصباح");
        assert!(!source().is_empty());
    }
}
