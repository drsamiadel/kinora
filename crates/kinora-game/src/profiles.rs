//! Per-app profiles: data model, storage (`game.profiles` in `shell.json`) and matching.
//!
//! A profile is applied when a window of its app appears or is activated and restored when the
//! app's last process exits — by the same machinery as Game Mode ([`crate::boost`]). Game Mode
//! itself is the built-in "games" profile ([`GAMES_ID`]), configured by the `game.*` settings.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use kinora_shell_core::settings;

use crate::lists;

/// Settings key holding the profile list (JSON array).
pub const KEY: &str = "game.profiles";
/// Settings key: apply app profiles automatically.
pub const ENABLED_KEY: &str = "game.profilesEnabled";
/// Id of the built-in "games" profile (Game Mode).
pub const GAMES_ID: u64 = 0;

/// Power plan while the app runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PowerChoice {
    /// Leave the plan alone.
    #[default]
    Keep,
    /// Balanced.
    Balanced,
    /// High performance (or the best available).
    High,
    /// Ultimate performance (falls back to High performance).
    Ultimate,
    /// Power saver.
    Saver,
    /// Game Mode: Ultimate → High → "best performance" power mode.
    Best,
}

impl PowerChoice {
    /// Choices offered in the profile editor (English labels).
    pub const ALL: [PowerChoice; 5] = [PowerChoice::Keep, PowerChoice::Balanced, PowerChoice::High, PowerChoice::Ultimate, PowerChoice::Saver];
    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            PowerChoice::Keep => "Keep",
            PowerChoice::Balanced => "Balanced",
            PowerChoice::High => "High performance",
            PowerChoice::Ultimate => "Ultimate performance",
            PowerChoice::Saver => "Power saver",
            PowerChoice::Best => "Best performance",
        }
    }
}

/// Process priority while the app runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PriorityChoice {
    /// Leave it alone.
    #[default]
    Keep,
    /// Above normal (never High: that starves audio, input and anti-cheat threads).
    AboveNormal,
    /// Below normal (background apps).
    BelowNormal,
}

impl PriorityChoice {
    /// Choices offered in the profile editor.
    pub const ALL: [PriorityChoice; 3] = [PriorityChoice::Keep, PriorityChoice::AboveNormal, PriorityChoice::BelowNormal];
    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            PriorityChoice::Keep => "Keep",
            PriorityChoice::AboveNormal => "Above normal",
            PriorityChoice::BelowNormal => "Below normal",
        }
    }
}

fn yes() -> bool {
    true
}

/// One app rule.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    /// Unique id (> 0; 0 is the built-in games profile).
    pub id: u64,
    /// Display name.
    #[serde(default)]
    pub name: String,
    /// Exe name (`"obs64.exe"`, `"obs64"`), full exe path or folder.
    #[serde(default)]
    pub exe: String,
    /// Applied automatically?
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Power plan.
    #[serde(default)]
    pub power: PowerChoice,
    /// Priority of the app's process.
    #[serde(default)]
    pub priority: PriorityChoice,
    /// Do Not Disturb while it runs.
    #[serde(default)]
    pub dnd: bool,
    /// Hide the notch while it runs.
    #[serde(default)]
    pub hide_notch: bool,
    /// Exe names to close while it runs.
    #[serde(default)]
    pub close_apps: Vec<String>,
    /// Reopen the closed apps afterwards.
    #[serde(default = "yes")]
    pub reopen_apps: bool,
}

impl Profile {
    /// A new empty profile for `exe`.
    pub fn new(id: u64, name: &str, exe: &str) -> Profile {
        Profile {
            id,
            name: name.to_owned(),
            exe: exe.to_owned(),
            enabled: true,
            power: PowerChoice::Keep,
            priority: PriorityChoice::Keep,
            dnd: false,
            hide_notch: false,
            close_apps: Vec::new(),
            reopen_apps: true,
        }
    }
    /// Does this profile change anything?
    pub fn does_something(&self) -> bool {
        self.power != PowerChoice::Keep || self.priority != PriorityChoice::Keep || self.dnd || self.hide_notch || !self.close_apps.is_empty()
    }
    /// Name to show (falls back to the exe name).
    pub fn display_name(&self) -> String {
        if !self.name.trim().is_empty() {
            return self.name.trim().to_owned();
        }
        let n = lists::exe_name(&self.exe);
        n.strip_suffix(".exe").unwrap_or(&n).to_owned()
    }
}

/// Parse a stored profile list (unknown / broken entries are skipped).
pub fn parse(v: &Value) -> Vec<Profile> {
    let mut out: Vec<Profile> = match v {
        Value::Array(a) => a.iter().filter_map(|p| serde_json::from_value::<Profile>(p.clone()).ok()).collect(),
        Value::String(s) => serde_json::from_str::<Vec<Value>>(s).map(|a| parse(&Value::Array(a))).unwrap_or_default(),
        _ => Vec::new(),
    };
    out.retain(|p| p.id != GAMES_ID && !p.exe.trim().is_empty());
    out
}

/// Profiles from settings.
pub fn load() -> Vec<Profile> {
    settings::get_value(KEY).map(|v| parse(&v)).unwrap_or_default()
}

/// Save profiles to settings (notifies the shell module, which re-checks running apps).
pub fn save(list: &[Profile]) {
    let v = serde_json::to_value(list).unwrap_or(Value::Array(Vec::new()));
    settings::set_value(KEY, v);
}

/// A fresh id not used in `list`.
pub fn new_id(list: &[Profile]) -> u64 {
    list.iter().map(|p| p.id).max().unwrap_or(0) + 1
}

/// The enabled profile matching `exe_lower` best (full path > folder > name).
pub fn best_match<'a>(list: &'a [Profile], exe_lower: &str) -> Option<&'a Profile> {
    list.iter()
        .filter(|p| p.enabled && p.id != GAMES_ID)
        .filter_map(|p| lists::match_rank(&p.exe, exe_lower).map(|r| (r, p)))
        .max_by_key(|(r, p)| (*r, std::cmp::Reverse(p.id)))
        .map(|(_, p)| p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn p(id: u64, exe: &str) -> Profile {
        Profile::new(id, "", exe)
    }

    #[test]
    fn matching_prefers_specific_rules() {
        let list = vec![p(1, "obs64.exe"), p(2, "C:\\Program Files\\obs-studio"), p(3, "c:\\program files\\obs-studio\\bin\\64bit\\obs64.exe"), p(4, "blender")];
        let exe = "c:\\program files\\obs-studio\\bin\\64bit\\obs64.exe";
        assert_eq!(best_match(&list, exe).unwrap().id, 3);
        assert_eq!(best_match(&list[..2], exe).unwrap().id, 2);
        assert_eq!(best_match(&list[..1], exe).unwrap().id, 1);
        assert_eq!(best_match(&list, "d:\\apps\\blender\\blender.exe").unwrap().id, 4);
        assert!(best_match(&list, "c:\\x\\other.exe").is_none());
        let mut off = list.clone();
        off[2].enabled = false;
        assert_eq!(best_match(&off, exe).unwrap().id, 2);
        // equal rank → the older (lower id) rule wins
        let dup = vec![p(7, "a.exe"), p(5, "a")];
        assert_eq!(best_match(&dup, "c:\\a.exe").unwrap().id, 5);
    }

    #[test]
    fn storage_roundtrip_and_defaults() {
        let mut a = p(1, "obs64.exe");
        a.power = PowerChoice::High;
        a.priority = PriorityChoice::BelowNormal;
        a.close_apps = vec!["OneDrive.exe".into()];
        let v = serde_json::to_value(vec![a.clone()]).unwrap();
        assert_eq!(v[0]["power"], json!("high"));
        assert_eq!(v[0]["priority"], json!("belowNormal"));
        assert_eq!(parse(&v), vec![a]);
        // minimal / legacy entries get defaults; broken entries and the reserved id are dropped
        let list = parse(&json!([{ "id": 2, "exe": "x.exe" }, { "nope": 1 }, { "id": 0, "exe": "g.exe" }, { "id": 3, "exe": " " }]));
        assert_eq!(list.len(), 1);
        assert!(list[0].enabled && list[0].reopen_apps && list[0].power == PowerChoice::Keep);
        assert!(!list[0].does_something());
        assert_eq!(list[0].display_name(), "x");
        assert_eq!(parse(&json!("[{\"id\":4,\"exe\":\"y.exe\"}]")).len(), 1);
        assert_eq!(new_id(&list), 3);
        assert_eq!(new_id(&[]), 1);
    }
}
