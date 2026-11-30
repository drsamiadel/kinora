//! The snippet list (`snippets.json` in the data folder), import / export, and a revision
//! counter the view watches. Thread-safe; every change saves the file and tells the engine.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

/// One snippet: typing `trigger` replaces it with `text`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    /// What you type (`;sig`).
    pub trigger: String,
    /// What it becomes (may be multi-line, may contain `{date}`, `{time}`, `{clipboard}`, `{cursor}`).
    pub text: String,
    /// Switched on.
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

impl Snippet {
    /// New enabled snippet (line breaks normalised to `\n`).
    pub fn new(trigger: &str, text: &str) -> Snippet {
        Snippet { trigger: trigger.trim().to_owned(), text: normalize(text), enabled: true }
    }
}

/// `\r\n` / `\r` → `\n`.
pub fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Why a trigger is not allowed (English), or None when it is fine.
pub fn check_trigger(t: &str, others: &[Snippet], skip: Option<usize>) -> Option<&'static str> {
    let n = t.chars().count();
    if n == 0 {
        return Some("Type a trigger");
    }
    if n < 2 {
        return Some("Use at least 2 characters");
    }
    if n > 32 {
        return Some("Use at most 32 characters");
    }
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Some("A trigger cannot contain spaces");
    }
    if others.iter().enumerate().any(|(i, s)| Some(i) != skip && s.trigger == t) {
        return Some("Another snippet already uses this trigger");
    }
    None
}

#[derive(Serialize, Deserialize)]
struct File {
    version: u32,
    snippets: Vec<Snippet>,
}

static LIST: LazyLock<RwLock<Arc<Vec<Snippet>>>> = LazyLock::new(|| RwLock::new(Arc::new(load_file())));
static REV: AtomicU64 = AtomicU64::new(1);

/// The snippet file.
pub fn path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("snippets.json")
}

/// The examples shown on first use.
pub fn examples() -> Vec<Snippet> {
    vec![
        Snippet::new(";date", "{date}"),
        Snippet::new(";time", "{time}"),
        Snippet::new(";slm", "السلام عليكم ورحمة الله وبركاته"),
        Snippet::new(";shrug", "¯\\_(ツ)_/¯"),
    ]
}

/// Parse a snippet file: Kinora JSON (`{"snippets": [...]}` or a bare array), or plain text
/// lines `trigger = text` (`\n` in the text for line breaks).
pub fn parse(text: &str) -> Result<Vec<Snippet>, String> {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.starts_with('{') {
        return serde_json::from_str::<File>(t).map(|f| f.snippets).map_err(|e| e.to_string());
    }
    if t.starts_with('[') {
        return serde_json::from_str::<Vec<Snippet>>(t).map_err(|e| e.to_string());
    }
    let mut v = Vec::new();
    for line in t.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        match line.split_once(" = ") {
            Some((k, val)) if !k.trim().is_empty() => v.push(Snippet::new(k.trim(), &val.replace("\\n", "\n"))),
            _ => return Err(format!("Not a snippet line: {line}")),
        }
    }
    Ok(v)
}

/// JSON text of a snippet list (what [`export`] writes).
pub fn to_json(list: &[Snippet]) -> String {
    serde_json::to_string_pretty(&File { version: 1, snippets: list.to_vec() }).unwrap_or_default()
}

fn load_file() -> Vec<Snippet> {
    match std::fs::read(path()) {
        Ok(b) => parse(&String::from_utf8_lossy(&b)).unwrap_or_else(|e| {
            kinora_shell_core::util::log(format!("snippets: cannot read snippets.json: {e}"));
            Vec::new()
        }),
        Err(_) => examples(),
    }
}

/// Current snippets.
pub fn list() -> Arc<Vec<Snippet>> {
    LIST.read().clone()
}

/// Changes every time the list changes.
pub fn revision() -> u64 {
    REV.load(Ordering::SeqCst)
}

/// Replace the whole list: saves the file and updates the engine.
pub fn set_all(v: Vec<Snippet>) {
    *LIST.write() = Arc::new(v.clone());
    REV.fetch_add(1, Ordering::SeqCst);
    let _ = std::fs::create_dir_all(kinora_shell_core::util::data_dir());
    if let Err(e) = kinora_shell_core::util::write_atomic(&path(), to_json(&v).as_bytes()) {
        kinora_shell_core::util::log(format!("snippets: save failed: {e}"));
    }
    kinora_shell_core::runtime::post(crate::engine::sync);
}

/// Add or replace (`index` None = add).
pub fn upsert(index: Option<usize>, s: Snippet) {
    let mut v = (*list()).clone();
    match index.filter(|&i| i < v.len()) {
        Some(i) => v[i] = s,
        None => v.push(s),
    }
    set_all(v);
}

/// Remove one.
pub fn remove(index: usize) {
    let mut v = (*list()).clone();
    if index < v.len() {
        v.remove(index);
        set_all(v);
    }
}

/// Switch one on / off.
pub fn set_enabled(index: usize, on: bool) {
    let mut v = (*list()).clone();
    if let Some(s) = v.get_mut(index) {
        s.enabled = on;
        set_all(v);
    }
}

/// Merge `incoming` into `cur`: same trigger → replaced, new → added. Returns (added, replaced).
pub fn merge(cur: &mut Vec<Snippet>, incoming: Vec<Snippet>) -> (usize, usize) {
    let (mut added, mut replaced) = (0, 0);
    for s in incoming {
        if check_trigger(&s.trigger, &[], None).is_some() {
            continue;
        }
        match cur.iter_mut().find(|c| c.trigger == s.trigger) {
            Some(c) => {
                *c = Snippet { text: normalize(&s.text), ..s };
                replaced += 1;
            }
            None => {
                cur.push(Snippet { text: normalize(&s.text), ..s });
                added += 1;
            }
        }
    }
    (added, replaced)
}

/// Import a file (merge). Returns (added, replaced).
pub fn import(p: &Path) -> Result<(usize, usize), String> {
    let b = std::fs::read(p).map_err(|e| e.to_string())?;
    let incoming = parse(&String::from_utf8_lossy(&b))?;
    let mut v = (*list()).clone();
    let r = merge(&mut v, incoming);
    set_all(v);
    Ok(r)
}

/// Export every snippet as JSON.
pub fn export(p: &Path) -> Result<(), String> {
    std::fs::write(p, to_json(&list()).as_bytes()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_formats() {
        let j = to_json(&examples());
        assert_eq!(parse(&j).unwrap(), examples());
        let arr = r#"[{"trigger":";a","text":"x"}]"#;
        assert_eq!(parse(arr).unwrap(), vec![Snippet::new(";a", "x")]);
        let txt = "# mine\n;addr = 1 Main St\\nCairo\n\n;em = me@example.com\n";
        assert_eq!(parse(txt).unwrap(), vec![Snippet::new(";addr", "1 Main St\nCairo"), Snippet::new(";em", "me@example.com")]);
        assert!(parse("nonsense line").is_err());
    }

    #[test]
    fn triggers() {
        let others = vec![Snippet::new(";sig", "x")];
        assert_eq!(check_trigger(";sig", &others, None), Some("Another snippet already uses this trigger"));
        assert_eq!(check_trigger(";sig", &others, Some(0)), None);
        assert!(check_trigger(";a b", &others, None).is_some());
        assert!(check_trigger(";", &others, None).is_some());
        assert_eq!(check_trigger(";عن", &others, None), None);
    }

    #[test]
    fn merging() {
        let mut cur = vec![Snippet::new(";a", "1"), Snippet::new(";b", "2")];
        let (a, r) = merge(&mut cur, vec![Snippet::new(";b", "22"), Snippet::new(";c", "3\r\n4"), Snippet::new(" ", "bad")]);
        assert_eq!((a, r), (1, 1));
        assert_eq!(cur[1].text, "22");
        assert_eq!(cur[2].text, "3\n4");
    }
}
