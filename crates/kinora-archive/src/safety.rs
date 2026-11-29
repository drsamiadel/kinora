//! Extraction safety: entry names → safe relative paths (zip-slip), links inside the target,
//! and the zip-bomb limits.
//!
//! Refused names: absolute (`/x`, `\x`, `\\server\x`), drive letters (`C:x`), `..` anywhere,
//! components Windows would turn into `..` (`.. `, `...`), `:` (NTFS alternate data streams),
//! control characters. Characters Windows forbids in names (`<>"|?*`) become `_`, trailing dots
//! and spaces are dropped (Windows would drop them anyway), device names (`CON`, `NUL.txt`, …)
//! get a leading `_`.

use std::path::{Component, Path, PathBuf};

/// Why an entry name is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsafe {
    /// Nothing left after cleaning.
    Empty,
    /// Starts at a root (`/`, `\`, `\\server`).
    Absolute,
    /// Has a drive letter (`C:`).
    Drive,
    /// Goes up with `..` (or a name Windows reads as `..`).
    Parent,
    /// Has `:` (NTFS alternate data stream) in a component.
    Stream,
    /// Has control characters.
    Control,
}

impl Unsafe {
    /// English description.
    pub fn text(self) -> &'static str {
        match self {
            Unsafe::Empty => "empty name",
            Unsafe::Absolute => "absolute path",
            Unsafe::Drive => "drive letter in the name",
            Unsafe::Parent => "\"..\" in the path (would write outside the folder)",
            Unsafe::Stream => "\":\" in the name (alternate data stream)",
            Unsafe::Control => "control characters in the name",
        }
    }
}

const DEVICES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

fn is_device(component: &str) -> bool {
    let stem = component.split('.').next().unwrap_or("").trim_end();
    DEVICES.iter().any(|d| d.eq_ignore_ascii_case(stem))
}

/// Clean one archive entry name (`/` or `\` separated) into a relative path that stays inside
/// the extraction folder, or say why it cannot.
pub fn safe_relative(name: &str) -> Result<PathBuf, Unsafe> {
    if name.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return Err(Unsafe::Control);
    }
    let n = name.replace('\\', "/");
    if n.starts_with('/') {
        return Err(Unsafe::Absolute);
    }
    let b = n.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Err(Unsafe::Drive);
    }
    let mut out = PathBuf::new();
    for raw in n.split('/') {
        if raw.is_empty() || raw == "." {
            continue;
        }
        if raw == ".." {
            return Err(Unsafe::Parent);
        }
        if raw.contains(':') {
            return Err(Unsafe::Stream);
        }
        // Windows drops trailing dots and spaces: "..  " or "..." would become ".." / "".
        let trimmed = raw.trim_end_matches(['.', ' ']);
        if trimmed.is_empty() {
            if raw.starts_with("..") {
                return Err(Unsafe::Parent);
            }
            continue;
        }
        let mut comp: String = trimmed.chars().map(|c| if matches!(c, '<' | '>' | '"' | '|' | '?' | '*') { '_' } else { c }).collect();
        if is_device(&comp) {
            comp.insert(0, '_');
        }
        out.push(comp);
    }
    if out.as_os_str().is_empty() {
        return Err(Unsafe::Empty);
    }
    // Belt and braces: only normal components.
    if !out.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(Unsafe::Parent);
    }
    Ok(out)
}

/// Is `p` a symbolic link, junction or other reparse point (not followed)?
pub fn is_link(p: &Path) -> bool {
    match std::fs::symlink_metadata(p) {
        Ok(m) => {
            if m.file_type().is_symlink() {
                return true;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            }
            #[cfg(not(windows))]
            false
        }
        Err(_) => false,
    }
}

/// Create `root/rel` (a directory) without passing through a link: every existing component
/// below `root` must be a real directory. `Err` names the offending path.
pub fn make_dir_inside(root: &Path, rel: &Path) -> Result<PathBuf, String> {
    let mut cur = root.to_path_buf();
    for c in rel.components() {
        let Component::Normal(part) = c else { return Err(rel.display().to_string()) };
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Ok(_) if is_link(&cur) => return Err(format!("{} (link)", cur.display())),
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(format!("{} (a file is in the way)", cur.display())),
            Err(_) => std::fs::create_dir(&cur).map_err(|e| format!("{}: {e}", cur.display()))?,
        }
    }
    Ok(cur)
}

/// Zip-bomb limits. Above them the user is asked before going on.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Ask when the extracted total passes this many bytes.
    pub max_total: u64,
    /// Ask when extracted / archive size passes this ratio (and the total passes
    /// [`Limits::ratio_floor`]).
    pub max_ratio: f64,
    /// Small archives may expand a lot (text); the ratio only counts above this total.
    pub ratio_floor: u64,
    /// Ask when an archive has more entries than this.
    pub max_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_total: 64 << 30, max_ratio: 100.0, ratio_floor: 1 << 30, max_entries: 500_000 }
    }
}

/// Facts shown when the limits are passed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BombInfo {
    /// Bytes the archive expands to (declared or, while extracting, already written).
    pub expanded: u64,
    /// Size of the archive file.
    pub archive: u64,
    /// Number of entries.
    pub entries: usize,
    /// The sizes are what was actually written so far (the declared sizes were exceeded).
    pub runtime: bool,
}

impl BombInfo {
    /// expanded / archive.
    pub fn ratio(&self) -> f64 {
        self.expanded as f64 / self.archive.max(1) as f64
    }
}

impl Limits {
    /// Does an archive of `archive` bytes declaring `expanded` bytes in `entries` entries need
    /// the user's OK?
    pub fn exceeded(&self, expanded: u64, archive: u64, entries: usize) -> bool {
        let ratio = expanded as f64 / archive.max(1) as f64;
        expanded > self.max_total || entries > self.max_entries || (expanded > self.ratio_floor && ratio > self.max_ratio)
    }

    /// While extracting: bytes that may be written before asking again, given the declared
    /// total (`None` when the format does not say, e.g. `.gz`).
    pub fn runtime_budget(&self, declared: Option<u64>, archive: u64) -> u64 {
        match declared {
            // Declared sizes can lie: allow a little slack, then ask.
            Some(d) => d.saturating_add((d / 20).max(16 << 20)),
            None => (archive as f64 * self.max_ratio).max(self.ratio_floor as f64).min(self.max_total as f64) as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traversal_is_refused() {
        assert_eq!(safe_relative("../evil.txt"), Err(Unsafe::Parent));
        assert_eq!(safe_relative("a/../../evil.txt"), Err(Unsafe::Parent));
        assert_eq!(safe_relative(r"a\..\..\evil.txt"), Err(Unsafe::Parent));
        assert_eq!(safe_relative("a/.. /evil.txt"), Err(Unsafe::Parent));
        assert_eq!(safe_relative("a/.../evil.txt"), Err(Unsafe::Parent));
        assert_eq!(safe_relative("/etc/passwd"), Err(Unsafe::Absolute));
        assert_eq!(safe_relative(r"\Windows\x.dll"), Err(Unsafe::Absolute));
        assert_eq!(safe_relative(r"\\server\share\x"), Err(Unsafe::Absolute));
        assert_eq!(safe_relative(r"C:\Windows\x.dll"), Err(Unsafe::Drive));
        assert_eq!(safe_relative("c:x.dll"), Err(Unsafe::Drive));
        assert_eq!(safe_relative("file.txt:hidden"), Err(Unsafe::Stream));
        assert_eq!(safe_relative("a/b:c/d"), Err(Unsafe::Stream));
        assert_eq!(safe_relative("bad\u{1}name"), Err(Unsafe::Control));
        assert_eq!(safe_relative("./"), Err(Unsafe::Empty));
    }

    #[test]
    fn names_are_cleaned() {
        let p = |parts: &[&str]| parts.iter().collect::<PathBuf>();
        assert_eq!(safe_relative("صور/رحلة 2024/ملف.jpg").unwrap(), p(&["صور", "رحلة 2024", "ملف.jpg"]));
        assert_eq!(safe_relative("./a//b/").unwrap(), p(&["a", "b"]));
        assert_eq!(safe_relative("what?.txt").unwrap(), PathBuf::from("what_.txt"));
        assert_eq!(safe_relative("dir./name. ").unwrap(), p(&["dir", "name"]));
        assert_eq!(safe_relative("con.txt").unwrap(), PathBuf::from("_con.txt"));
        assert_eq!(safe_relative("x/NUL").unwrap(), p(&["x", "_NUL"]));
        assert_eq!(safe_relative("console.txt").unwrap(), PathBuf::from("console.txt"));
    }

    #[test]
    fn bomb_limits() {
        let l = Limits::default();
        assert!(!l.exceeded(10 << 20, 1 << 20, 10), "10x of a small archive is fine");
        assert!(l.exceeded(2 << 30, 1 << 20, 10), "2 GiB from 1 MiB");
        assert!(l.exceeded(100 << 30, 50 << 30, 10), "over the total cap");
        assert!(l.exceeded(1, 1, 1_000_000), "too many entries");
        assert!(l.runtime_budget(Some(100), 10) > 100);
        assert!(l.runtime_budget(None, 1 << 20) >= 1 << 30);
    }
}
