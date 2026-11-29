//! # kinora-notes
//!
//! Quick notes as plain Markdown files in `Documents\Kinora Notes\` named
//! `YYYY-MM-DD HHmm <title>.md` (title = first line). The notch writes new ones (hotkey
//! `notes.hotkey`, default Win+Alt+Q: the `"notes.quick"` event opens the note box); the hub tool
//! `app/src/tools/notes.rs` lists, searches, edits, pins and deletes them (to the Recycle Bin).
//! Pins live in `<data dir>\notes.json` (file names), so the folder stays plain Markdown.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::settings::{self, button, header, hotkey, note, toggle};
use kinora_shell_core::{services, util, Module};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::System::Com::CoTaskMemFree;
#[cfg(windows)]
use windows::Win32::System::SystemInformation::GetLocalTime;
#[cfg(windows)]
use windows::Win32::UI::Shell::{FOLDERID_Documents, SHFileOperationW, SHGetKnownFolderPath, KF_FLAG_DEFAULT, SHFILEOPSTRUCTW};

/// Settings page title.
pub const PAGE: &str = "Quick notes";
/// Hotkey settings key.
pub const HOTKEY: &str = "notes.hotkey";
/// Default hotkey.
pub const DEFAULT_HOTKEY: &str = "Win+Alt+Q";
/// Open the note box in the notch (else the hub tool).
pub const IN_NOTCH: &str = "notes.notch";
/// Longest title used in a file name.
pub const TITLE_MAX: usize = 60;

// ---- naming ----------------------------------------------------------------------------------------

/// Title of a note: its first non-empty line without Markdown heading marks, cut to
/// [`TITLE_MAX`] characters (`""` when the note is empty).
pub fn title_of(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let line = line.trim_start_matches('#').trim();
    let mut t: String = line.chars().take(TITLE_MAX).collect();
    if line.chars().count() > TITLE_MAX {
        // Cut at a word boundary when one is near.
        if let Some(i) = t.rfind(' ').filter(|i| *i > TITLE_MAX / 2) {
            t.truncate(i);
        }
    }
    t.trim().to_owned()
}

/// A title made safe for a Windows file name (`"Note"` when nothing is left).
pub fn sanitize(title: &str) -> String {
    let mut s: String = title.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { ' ' } else { c }).collect();
    s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_end_matches(['.', ' ']).trim().to_owned();
    if s.is_empty() {
        "Note".into()
    } else {
        s
    }
}

/// `YYYY-MM-DD HHmm <title>.md`.
pub fn file_name(date: (u16, u16, u16), hm: (u16, u16), text: &str) -> String {
    format!("{:04}-{:02}-{:02} {:02}{:02} {}.md", date.0, date.1, date.2, hm.0, hm.1, sanitize(&title_of(text)))
}

/// The `YYYY-MM-DD HHmm ` prefix of a note file name, if it has one.
pub fn date_prefix(name: &str) -> Option<&str> {
    let b = name.as_bytes();
    let ok = b.len() > 16
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b' '
        && b[11..15].iter().all(u8::is_ascii_digit)
        && b[15] == b' ';
    ok.then(|| &name[..16])
}

/// `dir\name`, or `dir\stem (2).md`, … when taken (`except` may be the file being renamed).
pub fn unique(dir: &Path, name: &str, except: Option<&Path>) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() || except.is_some_and(|e| e == p) {
        return p;
    }
    let stem = name.strip_suffix(".md").unwrap_or(name);
    for i in 2..10_000 {
        let p = dir.join(format!("{stem} ({i}).md"));
        if !p.exists() || except.is_some_and(|e| e == p) {
            return p;
        }
    }
    dir.join(format!("{stem} ({}).md", std::process::id()))
}

// ---- folder ----------------------------------------------------------------------------------------

/// `Documents\Kinora Notes` (created on demand).
pub fn dir() -> PathBuf {
    #[cfg(not(windows))]
    let docs = util::documents_dir();
    #[cfg(windows)]
    let docs = unsafe {
        match SHGetKnownFolderPath(&FOLDERID_Documents, KF_FLAG_DEFAULT, None) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                PathBuf::from(s)
            }
            Err(_) => std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("Documents")).unwrap_or_else(util::data_dir),
        }
    };
    let d = docs.join("Kinora Notes");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Open the folder in Explorer.
pub fn open_folder() {
    let d = dir();
    util::open(&d.display().to_string(), "", false);
}

#[cfg(windows)]
fn now_parts() -> ((u16, u16, u16), (u16, u16)) {
    let st = unsafe { GetLocalTime() };
    ((st.wYear, st.wMonth, st.wDay), (st.wHour, st.wMinute))
}

#[cfg(not(windows))]
fn now_parts() -> ((u16, u16, u16), (u16, u16)) {
    let (y, mo, d, h, mi, ..) = util::local_time();
    ((y, mo, d), (h, mi))
}

/// Save a new note in `dir` (returns its path).
pub fn save_new_in(dir: &Path, text: &str, date: (u16, u16, u16), hm: (u16, u16)) -> io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let p = unique(dir, &file_name(date, hm, text), None);
    util::write_atomic(&p, normalize(text).as_bytes())?;
    Ok(p)
}

/// Save a new note now in the notes folder.
pub fn save_new(text: &str) -> io::Result<PathBuf> {
    let (d, hm) = now_parts();
    save_new_in(&dir(), text, d, hm)
}

/// CRLF on disk (Notepad-friendly), trailing newline.
fn normalize(text: &str) -> String {
    let t = text.replace("\r\n", "\n");
    let mut s = t.trim_end().replace('\n', "\r\n");
    s.push_str("\r\n");
    s
}

/// Save an edited note; renames the file when its title changed (keeping the date prefix).
/// Returns the (possibly new) path.
pub fn save(path: &Path, text: &str) -> io::Result<PathBuf> {
    util::write_atomic(path, normalize(text).as_bytes())?;
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return Ok(path.to_path_buf()) };
    let Some(prefix) = date_prefix(name) else { return Ok(path.to_path_buf()) };
    let want = format!("{prefix}{}.md", sanitize(&title_of(text)));
    let stem_now = name.strip_suffix(".md").unwrap_or(name);
    let want_stem = want.strip_suffix(".md").unwrap_or(&want);
    // Already right (also "<title> (2).md").
    if stem_now == want_stem || stem_now.strip_prefix(want_stem).is_some_and(|r| r.starts_with(" (") && r.ends_with(')')) {
        return Ok(path.to_path_buf());
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    let to = unique(dir, &want, Some(path));
    std::fs::rename(path, &to)?;
    let pinned = PINS.lock().contains(name);
    if pinned {
        set_pinned(path, false);
        set_pinned(&to, true);
    }
    Ok(to)
}

/// Read a note (CRLF → LF).
pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path).map(|s| s.trim_start_matches('\u{feff}').replace("\r\n", "\n")).unwrap_or_default()
}

/// Move a note to the Recycle Bin. True on success.
pub fn delete(path: &Path) -> bool {
    #[cfg(not(windows))]
    let ok = util::move_to_trash(path);
    #[cfg(windows)]
    let ok = {
        let from: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0, 0]).collect();
        let mut op = SHFILEOPSTRUCTW {
            wFunc: 3, // FO_DELETE
            pFrom: PCWSTR(from.as_ptr()),
            fFlags: (0x0040 | 0x0010 | 0x0004 | 0x0400) as u16, // ALLOWUNDO | NOCONFIRMATION | SILENT | NOERRORUI
            ..Default::default()
        };
        (unsafe { SHFileOperationW(&mut op) } == 0) && !op.fAnyOperationsAborted.as_bool() && !path.exists()
    };
    if ok {
        set_pinned(path, false);
    }
    ok
}

// ---- listing -----------------------------------------------------------------------------------------

/// A note on disk.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    /// Full path.
    pub path: PathBuf,
    /// File name.
    pub name: String,
    /// Title (first line), or the file name without the date.
    pub title: String,
    /// The text (LF).
    pub text: String,
    /// Last change, epoch seconds.
    pub modified: i64,
    /// Pinned to the top.
    pub pinned: bool,
}

impl Note {
    /// The body after the title line, flattened for a one-line preview.
    pub fn preview(&self, max: usize) -> String {
        let mut lines = self.text.lines().map(str::trim).filter(|l| !l.is_empty());
        lines.next();
        let s = lines.collect::<Vec<_>>().join(" · ");
        let mut p: String = s.chars().take(max).collect();
        if s.chars().count() > max {
            p.push('…');
        }
        p
    }

    /// Does the note contain `query` (case-insensitive, in title or text)?
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim().to_lowercase();
        q.is_empty() || self.title.to_lowercase().contains(&q) || self.text.to_lowercase().contains(&q)
    }
}

/// Notes in `dir`, pinned first, then newest first.
pub fn list_in(dir: &Path) -> Vec<Note> {
    let pins = PINS.lock().clone();
    let mut out: Vec<Note> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.to_owned();
            if !name.to_ascii_lowercase().ends_with(".md") || !path.is_file() {
                return None;
            }
            let text = read(&path);
            let modified = e.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
            let mut title = title_of(&text);
            if title.is_empty() {
                let stem = name.strip_suffix(".md").unwrap_or(&name);
                title = date_prefix(&name).map(|p| stem[p.len()..].to_owned()).unwrap_or_else(|| stem.to_owned());
            }
            let pinned = pins.contains(&name);
            Some(Note { path, name, title, text, modified, pinned })
        })
        .collect();
    out.sort_by(|a, b| b.pinned.cmp(&a.pinned).then(b.modified.cmp(&a.modified)));
    out
}

/// Notes in the notes folder.
pub fn list() -> Vec<Note> {
    list_in(&dir())
}

// ---- pins --------------------------------------------------------------------------------------------

#[derive(Default, Serialize, Deserialize)]
struct Meta {
    #[serde(default)]
    pinned: BTreeSet<String>,
}

static PINS: std::sync::LazyLock<Mutex<BTreeSet<String>>> = std::sync::LazyLock::new(|| {
    let m: Meta = util::read_text(&meta_path()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    Mutex::new(m.pinned)
});

fn meta_path() -> PathBuf {
    util::data_dir().join("notes.json")
}

/// Pin / unpin a note.
pub fn set_pinned(path: &Path, on: bool) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return };
    let mut p = PINS.lock();
    let changed = if on { p.insert(name.to_owned()) } else { p.remove(name) };
    if changed {
        let json = serde_json::to_string_pretty(&Meta { pinned: p.clone() }).unwrap_or_default();
        drop(p);
        if let Err(e) = util::write_atomic(&meta_path(), json.as_bytes()) {
            log::warn!("notes: could not save notes.json ({e})");
        }
    }
}

// ---- module ------------------------------------------------------------------------------------------

/// Settings page + hotkey.
#[derive(Default)]
pub struct NotesModule {
    hk: Option<HotkeyId>,
}

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(NotesModule::default())]
}

impl Module for NotesModule {
    fn id(&self) -> &'static str {
        "notes"
    }
    fn start(&mut self) {
        settings::page(
            PAGE,
            "\u{E70B}",
            67,
            vec![
                header("Quick notes"),
                hotkey(HOTKEY, "New quick note", DEFAULT_HOTKEY).hint("Ctrl+Enter saves, Esc closes"),
                toggle(IN_NOTCH, "Write quick notes in the notch", true).hint("Otherwise the hotkey opens the Notes tool"),
                button("Open the notes folder", open_folder),
                note("Notes are Markdown files in Documents\\Kinora Notes."),
            ],
        );
        self.hk = Some(hotkeys::bind(HOTKEY, DEFAULT_HOTKEY, || {
            if settings::get_bool(IN_NOTCH, true) && services::has_notch_toast() {
                kinora_shell_core::runtime::emit("notes.quick", "");
            } else {
                services::open_tool("notes");
            }
        }));
    }
    fn stop(&mut self) {
        if let Some(h) = self.hk.take() {
            hotkeys::unbind(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn naming() {
        assert_eq!(file_name((2026, 11, 27), (9, 5), "# Shopping list\n- milk"), "2026-11-27 0905 Shopping list.md");
        assert_eq!(file_name((2026, 1, 2), (23, 59), "  \n\nملاحظة: اتصل بأحمد"), "2026-01-02 2359 ملاحظة اتصل بأحمد.md");
        assert_eq!(file_name((2026, 1, 2), (0, 0), ""), "2026-01-02 0000 Note.md");
        assert_eq!(sanitize("a/b\\c:d*e?f\"g<h>i|j."), "a b c d e f g h i j");
        assert_eq!(sanitize("..."), "Note");
        let long = "word ".repeat(30);
        assert!(title_of(&long).chars().count() <= TITLE_MAX);
        assert_eq!(date_prefix("2026-11-27 0905 Shopping list.md"), Some("2026-11-27 0905 "));
        assert_eq!(date_prefix("notes.md"), None);
    }

    #[test]
    fn save_list_rename() {
        let dir = std::env::temp_dir().join(format!("kinora-notes-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let a = save_new_in(&dir, "Groceries\nmilk\nbread", (2026, 11, 27), (10, 0)).unwrap();
        let b = save_new_in(&dir, "Groceries\neggs", (2026, 11, 27), (10, 0)).unwrap();
        assert_eq!(a.file_name().unwrap(), "2026-11-27 1000 Groceries.md");
        assert_eq!(b.file_name().unwrap(), "2026-11-27 1000 Groceries (2).md");
        assert_eq!(read(&a), "Groceries\nmilk\nbread\n");
        let notes = list_in(&dir);
        assert_eq!(notes.len(), 2);
        assert!(notes.iter().any(|n| n.matches("BREAD")));
        assert_eq!(notes.iter().find(|n| n.path == a).unwrap().preview(50), "milk · bread");
        // Title change renames, keeping the date.
        let c = save(&a, "Market\nmilk").unwrap();
        assert_eq!(c.file_name().unwrap(), "2026-11-27 1000 Market.md");
        assert!(!a.exists() && c.exists());
        // Same title: same file.
        assert_eq!(save(&b, "Groceries\neggs, flour").unwrap(), b);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
