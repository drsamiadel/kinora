//! Translations. Usable from any thread.
//!
//! Source strings are English. They are looked up in `lang\<code>.txt` and every
//! `lang\<code>.<module>.txt`, searched in this order (later files win):
//! 1. `<exe dir>\lang\` (in debug builds, the workspace `lang\` folder when that is missing),
//! 2. `%APPDATA%\Kinora\lang\` (user edits override).
//!
//! File format (UTF-8): one `English text = Translated text` per line, `#` comments, `\n`
//! for a newline inside a string. Missing entries fall back to English. Format strings use
//! printf-style placeholders (`%d`, `%ls`, `%.1f`…) filled in order by [`trf()`] / [`trf!`](crate::trf!).

use std::collections::HashMap;
use std::fmt::Display;
use std::path::PathBuf;
use std::sync::LazyLock;

use parking_lot::RwLock;
#[cfg(windows)]
use windows::Win32::Globalization::{GetUserDefaultLocaleName, GetUserDefaultUILanguage, LCIDToLocaleName};

use crate::{settings, util};

/// A language offered in Settings.
#[derive(Clone, Copy, Debug)]
pub struct Lang {
    /// ISO code (`"auto"` for the automatic entry).
    pub code: &'static str,
    /// Native name.
    pub name: &'static str,
    /// Right-to-left script.
    pub rtl: bool,
}

/// Languages offered in Settings; `"general.language"` stores the index (0 = Automatic).
pub const LANGUAGES: &[Lang] = &[
    Lang { code: "auto", name: "Automatic", rtl: false },
    Lang { code: "en", name: "English", rtl: false },
    Lang { code: "ar", name: "العربية", rtl: true },
    Lang { code: "tr", name: "Türkçe", rtl: false },
    Lang { code: "it", name: "Italiano", rtl: false },
    Lang { code: "es", name: "Español", rtl: false },
    Lang { code: "fr", name: "Français", rtl: false },
    Lang { code: "de", name: "Deutsch", rtl: false },
    Lang { code: "pt", name: "Português", rtl: false },
];

/// The language list (same as [`LANGUAGES`]).
pub fn languages() -> &'static [Lang] {
    LANGUAGES
}

struct State {
    map: HashMap<String, String>,
    code: &'static str,
    rtl: bool,
    locale: String,
}

static STATE: LazyLock<RwLock<State>> = LazyLock::new(|| RwLock::new(compute()));

/// Parse one translation file into `map` (later entries override earlier ones).
pub fn parse_into(text: &str, map: &mut HashMap<String, String>) {
    fn unesc(s: &str) -> String {
        s.replace("\\n", "\n")
    }
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once(" = ") {
            map.insert(unesc(k), unesc(v));
        }
    }
}

/// Folders searched for language files, lowest priority first.
pub fn lang_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let exe = util::exe_dir().join("lang");
    if !exe.is_dir() && cfg!(debug_assertions) {
        v.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..").join("lang"));
    }
    v.push(exe);
    v.push(util::data_dir().join("lang"));
    v
}

#[cfg(not(windows))]
fn user_locale() -> (String, String) {
    // macOS: AppleLocale is e.g. "en_US" / "ar_EG"; AppleLanguages lists the UI languages.
    let read = |args: &[&str]| {
        std::process::Command::new("/usr/bin/defaults").args(args).output().ok().map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let locale = read(&["read", "-g", "AppleLocale"])
        .map(|s| s.trim().split('@').next().unwrap_or("").replace('_', "-"))
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LANG").ok().map(|l| l.split('.').next().unwrap_or("").replace('_', "-")).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "en-US".into());
    let ui = read(&["read", "-g", "AppleLanguages"])
        .and_then(|s| s.split('"').nth(1).map(str::to_owned).or_else(|| s.lines().nth(1).map(|l| l.trim().trim_end_matches(',').to_owned())))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| locale.clone());
    (locale, ui)
}

#[cfg(windows)]
fn user_locale() -> (String, String) {
    let mut name = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(&mut name) };
    let locale = if n > 0 { util::from_wide(&name) } else { "en-US".into() };
    let ui = unsafe { GetUserDefaultUILanguage() } as u32; // LANGID; SORT_DEFAULT = 0
    let mut ui_name = [0u16; 85];
    let n = unsafe { LCIDToLocaleName(ui, Some(&mut ui_name), 0) };
    let ui_locale = if n > 0 { util::from_wide(&ui_name) } else { locale.clone() };
    (locale, ui_locale)
}

fn compute() -> State {
    let idx = settings::get_int("general.language", 0);
    let (code_wanted, locale) = if idx <= 0 || idx as usize >= LANGUAGES.len() {
        let (locale, ui) = user_locale();
        (ui.split('-').next().unwrap_or("en").to_ascii_lowercase(), locale)
    } else {
        let c = LANGUAGES[idx as usize].code;
        (c.to_owned(), c.to_owned())
    };
    let lang = LANGUAGES.iter().find(|l| l.code != "auto" && l.code == code_wanted);
    let (code, rtl) = lang.map(|l| (l.code, l.rtl)).unwrap_or(("en", false));
    let mut map = HashMap::new();
    if code != "en" {
        for dir in lang_dirs() {
            if let Some(t) = util::read_text(&dir.join(format!("{code}.txt"))) {
                parse_into(&t, &mut map);
            }
            let prefix = format!("{code}.");
            let mut extra: Vec<PathBuf> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    n.starts_with(&prefix) && n.ends_with(".txt") && n.len() > prefix.len() + 4
                })
                .collect();
            extra.sort();
            for p in extra {
                if let Some(t) = util::read_text(&p) {
                    parse_into(&t, &mut map);
                }
            }
        }
    }
    State { map, code, rtl, locale }
}

/// (Re)load according to `"general.language"`. Called automatically on first use and when
/// that setting changes.
pub fn load() {
    let s = compute();
    *STATE.write() = s;
}

/// Translate an English source string (falls back to `english`).
pub fn tr(english: &str) -> String {
    let s = STATE.read();
    s.map.get(english).cloned().unwrap_or_else(|| english.to_owned())
}

/// Translate, then fill printf-style placeholders in order: `trf("%d new", &[&n])`.
/// Prefer the [`trf!`](crate::trf) macro.
pub fn trf(english: &str, args: &[&dyn Display]) -> String {
    format_printf(&tr(english), args)
}

/// `trf!("%d items in %ls", n, name)` — translate + format.
#[macro_export]
macro_rules! trf {
    ($fmt:expr $(, $arg:expr)* $(,)?) => {
        $crate::i18n::trf($fmt, &[$(&$arg as &dyn ::std::fmt::Display),*])
    };
}

/// Active language code (`"en"`, `"ar"`, …).
pub fn code() -> &'static str {
    STATE.read().code
}
/// Right-to-left UI?
pub fn rtl() -> bool {
    STATE.read().rtl
}
/// Locale name for date/number formatting (e.g. `"ar-EG"`, or the chosen language code).
pub fn locale() -> String {
    STATE.read().locale.clone()
}

/// Minimal printf: replaces `%[flags][width][.prec][h|l|ll|z]conv` with the next argument
/// (`%%` → `%`). Precision is honoured for `f`/`e`/`g`; everything else uses `Display`.
pub fn format_printf(fmt: &str, args: &[&dyn Display]) -> String {
    let mut out = String::with_capacity(fmt.len() + 16);
    let mut it = fmt.chars().peekable();
    let mut next = 0usize;
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        if it.peek() == Some(&'%') {
            it.next();
            out.push('%');
            continue;
        }
        let mut spec = String::new();
        let mut prec: Option<usize> = None;
        while let Some(&d) = it.peek() {
            if matches!(d, '-' | '+' | ' ' | '#' | '0'..='9') {
                spec.push(d);
                it.next();
            } else {
                break;
            }
        }
        if it.peek() == Some(&'.') {
            it.next();
            let mut p = String::new();
            while let Some(&d) = it.peek().filter(|d| d.is_ascii_digit()) {
                p.push(d);
                it.next();
            }
            prec = Some(p.parse().unwrap_or(0));
        }
        while matches!(it.peek(), Some('h' | 'l' | 'z' | 'I')) {
            it.next();
        }
        let Some(conv) = it.next() else {
            out.push('%');
            break;
        };
        if !conv.is_ascii_alphabetic() {
            out.push('%');
            out.push_str(&spec);
            out.push(conv);
            continue;
        }
        match args.get(next) {
            Some(a) => {
                match (prec, conv) {
                    (Some(p), 'f' | 'F' | 'e' | 'E' | 'g' | 'G') => out.push_str(&format!("{a:.p$}")),
                    _ => out.push_str(&a.to_string()),
                }
                next += 1;
            }
            None => out.push_str(&format!("%{spec}{conv}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_lang_file() {
        let mut m = HashMap::new();
        parse_into("\u{feff}# comment\r\nOn = تشغيل\r\nTwo\\nlines = A\\nB\nbroken line\n%d items = %d عنصر\n", &mut m);
        assert_eq!(m.get("On").map(String::as_str), Some("تشغيل"));
        assert_eq!(m.get("Two\nlines").map(String::as_str), Some("A\nB"));
        assert_eq!(m.get("%d items").map(String::as_str), Some("%d عنصر"));
        assert_eq!(m.len(), 3);
        parse_into("On = Açık", &mut m);
        assert_eq!(m.get("On").map(String::as_str), Some("Açık"));
    }

    #[test]
    fn printf() {
        assert_eq!(format_printf("%d items", &[&5]), "5 items");
        assert_eq!(format_printf("%ls left, %.1f GB", &[&"2 h", &1.26]), "2 h left, 1.3 GB");
        assert_eq!(format_printf("100%% %s", &[&"done"]), "100% done");
        assert_eq!(format_printf("%d %d", &[&1]), "1 %d");
        assert_eq!(format_printf("trail %", &[]), "trail %");
    }

    #[test]
    fn languages_table() {
        assert_eq!(LANGUAGES[0].code, "auto");
        assert!(LANGUAGES.iter().any(|l| l.code == "ar" && l.rtl));
        assert_eq!(LANGUAGES.len(), 9);
    }
}
