//! Kinora's settings as the extension needs them, read straight from `shell.json`
//! (`%KINORA_DATA%` or `%APPDATA%\Kinora`). Cached: the file is looked at (one `stat`) at most
//! once per [`RECHECK`], and parsed again only when it changed.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::actions::Action;

/// How often the settings file's time stamp is checked.
pub const RECHECK: Duration = Duration::from_millis(1500);

/// UI language of the labels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    /// English (also every language without extension strings).
    #[default]
    En,
    /// Arabic.
    Ar,
    /// Turkish.
    Tr,
}

/// What the extension reads from the settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// `explorer.menu` — the Kinora menu is on.
    pub menu_on: bool,
    /// `explorer.modern` — the Windows 11 menu entry is on.
    pub modern_on: bool,
    /// Action ids turned off (`explorer.action.<id>` = false).
    pub disabled: Vec<String>,
    /// `general.language` index (0 = automatic).
    pub language: i64,
}

impl Default for Config {
    /// No settings file: show everything (the package is only installed after an opt-in).
    fn default() -> Config {
        Config { menu_on: true, modern_on: true, disabled: Vec::new(), language: 0 }
    }
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

impl Config {
    /// Parse `shell.json` text (a flat JSON object). Broken text → `None`.
    pub fn parse(text: &str) -> Option<Config> {
        let t = text.trim_start_matches('\u{feff}').trim();
        if t.is_empty() {
            return Some(Config { menu_on: false, modern_on: false, ..Config::default() });
        }
        let Value::Object(m) = serde_json::from_str::<Value>(t).ok()? else { return None };
        let b = |k: &str, d: bool| m.get(k).and_then(as_bool).unwrap_or(d);
        let disabled = crate::actions::ALL.iter().filter(|a| !b(&format!("explorer.action.{}", a.id()), true)).map(|a| a.id().to_owned()).collect();
        let language = m.get("general.language").and_then(|v| v.as_f64()).map(|f| f.round() as i64).unwrap_or(0);
        // Same defaults as the app: both off until the user turns them on.
        Some(Config { menu_on: b("explorer.menu", false), modern_on: b("explorer.modern", false), disabled, language })
    }

    /// Should the "Kinora" item show at all?
    pub fn show(&self) -> bool {
        self.menu_on && self.modern_on
    }

    /// Is this action turned on?
    pub fn enabled(&self, a: Action) -> bool {
        !self.disabled.iter().any(|d| d == a.id())
    }

    /// Label language: the chosen one, or the Windows display language (`ui_lang` = its
    /// primary language id) for "automatic".
    pub fn lang(&self, ui_lang: u16) -> Lang {
        match self.language {
            1 => Lang::En,
            2 => Lang::Ar,
            3 => Lang::Tr,
            0 => match ui_lang & 0x3ff {
                0x01 => Lang::Ar,
                0x1f => Lang::Tr,
                _ => Lang::En,
            },
            _ => Lang::En,
        }
    }
}

/// Kinora's data folder as `kinora.exe` computes it.
pub fn data_dir() -> Option<PathBuf> {
    match std::env::var_os("KINORA_DATA").filter(|v| !v.is_empty()) {
        Some(d) => Some(PathBuf::from(d)),
        None => std::env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|a| PathBuf::from(a).join("Kinora")),
    }
}

struct Cache {
    checked: Instant,
    stamp: Option<SystemTime>,
    config: Config,
}

static CACHE: Mutex<Option<Cache>> = Mutex::new(None);

fn load() -> (Option<SystemTime>, Config) {
    let Some(p) = data_dir().map(|d| d.join("shell.json")) else { return (None, Config::default()) };
    let stamp = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
    let config = match std::fs::read(&p) {
        Ok(b) => Config::parse(&String::from_utf8_lossy(&b)).unwrap_or_default(),
        Err(_) => Config::default(),
    };
    (stamp, config)
}

/// The current settings (cached).
pub fn current() -> Config {
    let mut g = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = g.as_mut() {
        if c.checked.elapsed() < RECHECK {
            return c.config.clone();
        }
        let stamp = data_dir().and_then(|d| std::fs::metadata(d.join("shell.json")).ok()).and_then(|m| m.modified().ok());
        c.checked = Instant::now();
        if stamp == c.stamp {
            return c.config.clone();
        }
    }
    let (stamp, config) = load();
    *g = Some(Cache { checked: Instant::now(), stamp, config: config.clone() });
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_settings() {
        let c = Config::parse(r#"{"explorer.menu": true, "explorer.modern": 1, "explorer.action.ocr": false, "explorer.action.copy-path": "off", "general.language": 2}"#).unwrap();
        assert!(c.show());
        assert!(!c.enabled(Action::Ocr));
        assert!(!c.enabled(Action::CopyPath));
        assert!(c.enabled(Action::Rename));
        assert_eq!(c.lang(0x09), Lang::Ar);
        let off = Config::parse(r#"{"explorer.menu": true}"#).unwrap();
        assert!(!off.show(), "modern menu is opt-in");
        assert!(Config::parse("[1,2]").is_none());
        assert!(Config::parse("{broken").is_none());
        assert!(!Config::parse("").unwrap().show());
        assert!(Config::default().show(), "no file: show");
    }

    #[test]
    fn language() {
        let auto = Config { language: 0, ..Config::default() };
        assert_eq!(auto.lang(0x0401), Lang::Ar); // ar-SA
        assert_eq!(auto.lang(0x041f), Lang::Tr); // tr-TR
        assert_eq!(auto.lang(0x0409), Lang::En);
        assert_eq!(auto.lang(0x040c), Lang::En); // French: no strings → English
        assert_eq!(Config { language: 3, ..Config::default() }.lang(0x0401), Lang::Tr);
        assert_eq!(Config { language: 6, ..Config::default() }.lang(0x0401), Lang::En);
    }
}
