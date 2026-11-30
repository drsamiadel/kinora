//! The tweak journal (`<data_dir>\tweaks-journal.json`): for every tweak Kinora applied, the
//! exact previous value of each registry value (type + bytes, or "missing") and the keys Kinora
//! had to create. Written *before* anything changes, so even a crash mid-way can be undone.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::reg::{Raw, Root};

/// The previous state of one registry value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prev {
    /// `HKCU` / `HKLM` (never `HKU`: the journal is always from the user's point of view).
    pub root: Root,
    /// Key path.
    pub path: String,
    /// Value name.
    pub name: String,
    /// Previous value, `None` = it did not exist.
    pub prev: Option<Raw>,
    /// Keys Kinora created to write the value (deepest first); removed again on undo when empty.
    #[serde(default)]
    pub created: Vec<String>,
}

/// One applied tweak.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// When it was applied (unix seconds).
    pub at: i64,
    /// Previous values.
    pub values: Vec<Prev>,
}

/// The whole journal.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Journal {
    /// Format version.
    #[serde(default)]
    pub version: u32,
    /// Tweak id → entry.
    #[serde(default)]
    pub tweaks: BTreeMap<String, Entry>,
}

/// Journal file path.
pub fn path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("tweaks-journal.json")
}

/// Load the journal (empty when missing; a damaged file is kept aside as `.bad`).
pub fn load() -> Journal {
    let p = path();
    let Some(text) = kinora_shell_core::util::read_text(&p) else { return Journal::default() };
    match serde_json::from_str(&text) {
        Ok(j) => j,
        Err(e) => {
            kinora_shell_core::util::log(format!("tweaks: journal unreadable ({e}), kept as .bad"));
            let _ = std::fs::rename(&p, p.with_extension("json.bad"));
            Journal::default()
        }
    }
}

/// Save the journal atomically.
pub fn save(j: &Journal) -> bool {
    let Ok(text) = serde_json::to_string_pretty(j) else { return false };
    kinora_shell_core::util::write_atomic(&path(), text.as_bytes()).is_ok()
}

/// Unix seconds now.
pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
