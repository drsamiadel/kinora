//! Leftovers of an uninstalled program: its install folder, `%AppData%` / `%LocalAppData%` /
//! `LocalLow` / `ProgramData` folders, Start menu and desktop shortcuts, `Software\<Publisher>\
//! <Product>` registry keys and a stale uninstall entry.
//!
//! Matching is by normalised names ([`norm`]); anything another installed program could own
//! (same name, a publisher folder holding other products, a folder another program lives in)
//! is listed **unticked**. Deletion only after the user confirms: files and folders go to the
//! Recycle Bin, registry keys are exported to a `.reg` backup first (a key that cannot be backed
//! up is not deleted). Nothing under the Windows folder, `System32`, `WinSxS`, the driver store,
//! `WindowsApps` or git repositories is ever touched ([`path_allowed`], [`reg_key_allowed`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use kinora_clean::fsutil::{self, local_app_data, local_low, lower_slash, program_data, roaming_app_data, user_profile, windows_dir};

use crate::programs::{command_exe, Kind, Program};
use crate::reg::{Key, Root};
use crate::sys;

/// What a leftover is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LKind {
    /// A folder.
    Folder,
    /// A file (shortcut).
    File,
    /// A registry key (with everything under it).
    Key,
}

/// One leftover.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Leftover {
    /// Kind.
    pub kind: LKind,
    /// File system path, or registry key path below `root`.
    pub path: String,
    /// Registry root for keys.
    pub root: Option<Root>,
    /// Size in bytes (folders / files).
    pub bytes: u64,
    /// Ticked in the checklist.
    pub checked: bool,
    /// Why it was found / why it is unticked (English, translated by the view).
    pub note: String,
    /// Needs administrator rights.
    pub admin: bool,
}

impl Leftover {
    /// Text shown in the checklist.
    pub fn display(&self) -> String {
        match &self.root {
            Some(r) => format!("{}\\{}", r.name(), self.path),
            None => self.path.clone(),
        }
    }
}

/// Lower-case letters and digits only (`"Mozilla Firefox (x64)"` → `"mozillafirefoxx64"`).
pub fn norm(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Folder / key names that are never a program's own.
const GENERIC: &[&str] = &[
    "microsoft", "windows", "packages", "programs", "temp", "tmp", "comms", "connecteddevicesplatform", "d3dscache", "crashdumps", "commonfiles",
    "windowsapps", "packagecache", "applicationdata", "history", "cache", "caches", "logs", "log", "data", "local", "roaming", "locallow", "users",
    "public", "default", "desktop", "documents", "downloads", "startmenu", "programdata", "programfiles", "programfilesx86", "system", "system32",
    "drivers", "config", "settings", "update", "updates", "uninstall", "installer", "setup", "app", "apps", "tools", "software", "classes", "policies",
    "wow6432node", "clients", "kinora", "nvidia", "amd", "intel", "realtek", "oem", "vendor", "fonts", "assembly", "sources",
];

const PUBLISHER_SUFFIXES: &[&str] = &[
    "corporation", "corp", "incorporated", "inc", "ltd", "limited", "llc", "gmbh", "co", "company", "sa", "ag", "bv", "srl", "pty", "plc", "software",
    "technologies", "technology", "games", "studios", "team",
];

fn is_version_token(t: &str) -> bool {
    let t = t.trim_start_matches(['v', 'V']);
    !t.is_empty() && t.chars().any(|c| c.is_ascii_digit()) && t.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '_')
}

fn strip_brackets(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in s.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

/// Normalised publisher (`"Mozilla Corporation"` → `"mozilla"`); empty when generic.
pub fn publisher_key(publisher: &str) -> String {
    let words: Vec<String> = strip_brackets(publisher).split([' ', ',', '.']).map(norm).filter(|w| !w.is_empty()).collect();
    let mut end = words.len();
    while end > 1 && PUBLISHER_SUFFIXES.contains(&words[end - 1].as_str()) {
        end -= 1;
    }
    let k = words[..end].concat();
    if k.len() < 3 || GENERIC.contains(&k.as_str()) {
        String::new()
    } else {
        k
    }
}

/// Normalised names a program's folders and keys may have.
pub fn product_keys(name: &str, publisher: &str) -> Vec<String> {
    let base = strip_brackets(name);
    let words: Vec<&str> = base
        .split_whitespace()
        .filter(|w| !is_version_token(w))
        .filter(|w| !matches!(w.to_ascii_lowercase().as_str(), "x64" | "x86" | "64-bit" | "32-bit" | "amd64" | "arm64" | "-" | "–"))
        .collect();
    let mut keys = vec![norm(&words.join(" "))];
    // without the publisher's words at the start ("Mozilla Firefox" → "firefox")
    let pk = publisher_key(publisher);
    if !pk.is_empty() {
        let mut acc = String::new();
        for (i, w) in words.iter().enumerate() {
            acc.push_str(&norm(w));
            if acc == pk && i + 1 < words.len() {
                keys.push(norm(&words[i + 1..].join(" ")));
                break;
            }
            if acc.len() >= pk.len() {
                break;
            }
        }
    }
    keys.retain(|k| k.len() >= 3 && !GENERIC.contains(&k.as_str()));
    keys.dedup();
    keys
}

fn is_under(child: &str, parent: &str) -> bool {
    !parent.is_empty() && child.len() > parent.len() && child.starts_with(parent)
}

/// Folders that are never removed themselves (bases).
fn base_folders() -> Vec<String> {
    let mut v: Vec<PathBuf> = vec![roaming_app_data(), local_app_data(), local_low(), program_data(), user_profile()];
    for env in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "CommonProgramFiles", "CommonProgramFiles(x86)", "CommonProgramW6432", "PUBLIC"] {
        if let Some(p) = std::env::var_os(env) {
            v.push(PathBuf::from(p));
        }
    }
    let up = user_profile();
    v.extend(["Desktop", "Documents", "Downloads", "AppData", "Saved Games", "Music", "Pictures", "Videos"].iter().map(|d| up.join(d)));
    if let Some(users) = up.parent() {
        v.push(users.to_path_buf());
    }
    v.push(local_app_data().join("Programs"));
    v.push(local_app_data().join("Packages"));
    v.push(local_app_data().join("Temp"));
    v.push(sys::known_folder(&windows::Win32::UI::Shell::FOLDERID_Desktop));
    v.push(sys::known_folder(&windows::Win32::UI::Shell::FOLDERID_PublicDesktop));
    v.extend(start_menus());
    v.push(kinora_shell_core::util::data_dir());
    v.iter().filter(|p| !p.as_os_str().is_empty()).map(|p| lower_slash(p)).collect()
}

/// May a leftover file / folder at `p` be recycled? `Err(english reason)` when not.
pub fn path_allowed(p: &Path) -> Result<(), &'static str> {
    let s = lower_slash(p);
    if fsutil::is_drive_root(p) || s.len() <= 4 || !p.is_absolute() {
        return Err("Drive root");
    }
    let w = lower_slash(&windows_dir());
    if s.starts_with(&w) {
        return Err("Windows folder");
    }
    for bad in ["\\system32\\", "\\syswow64\\", "\\winsxs\\", "\\driverstore\\", "\\windowsapps\\", "\\$recycle.bin\\", "\\system volume information\\"] {
        if s.contains(bad) {
            return Err("System folder");
        }
    }
    if kinora_clean::safety::TOOLCHAIN_PARTS.iter().any(|t| s.contains(t)) {
        return Err("Visual Studio, toolchain or system folder");
    }
    if base_folders().contains(&s) {
        return Err("Shared folder");
    }
    // Windows' own folders inside AppData / ProgramData (the Start menu's program shortcuts excepted)
    let sm: Vec<String> = start_menus().iter().map(|p| lower_slash(p)).collect();
    if s.contains("\\microsoft\\windows\\") && !sm.iter().any(|m| is_under(&s, m)) {
        return Err("Windows folder");
    }
    if kinora_clean::safety::git_root(p).is_some() {
        return Err("Inside a git repository");
    }
    Ok(())
}

const DENY_KEYS: &[&str] = &[
    "microsoft", "classes", "clients", "policies", "registeredapplications", "wow6432node", "odbc", "windows", "defaultusersettings", "khronos",
    "partner", "description", "intel", "kinora", "appdatalow",
];

/// May the registry key `root\path` be deleted (after a backup)?
pub fn reg_key_allowed(root: &Root, path: &str) -> bool {
    match root {
        Root::Hkcu | Root::Hklm => {}
        Root::Hku(sid) if crate::reg::valid_sid(sid) => {}
        _ => return false,
    }
    let parts: Vec<String> = path.trim_end_matches('\\').split('\\').map(|s| s.to_ascii_lowercase()).collect();
    if parts.len() < 2 || parts[0] != "software" || parts.iter().any(|p| p.is_empty() || p == "..") {
        return false;
    }
    let i = if parts[1] == "wow6432node" { 2 } else { 1 };
    if parts.len() <= i {
        return false;
    }
    // a program's own uninstall entry
    let tail = &parts[i..];
    if tail.len() == 5 && tail[..4] == ["microsoft", "windows", "currentversion", "uninstall"] {
        return true;
    }
    !DENY_KEYS.contains(&parts[i].as_str())
}

/// The two Start menu `Programs` folders.
pub fn start_menus() -> Vec<PathBuf> {
    vec![roaming_app_data().join("Microsoft\\Windows\\Start Menu\\Programs"), program_data().join("Microsoft\\Windows\\Start Menu\\Programs")]
}

fn machine_wide(p: &str) -> bool {
    let up = lower_slash(&user_profile());
    !is_under(p, &up)
}

/// Everything another installed program may own: its name keys and its folders.
struct Others {
    keys: HashSet<String>,
    paths: Vec<String>,
}

impl Others {
    fn new(me: &Program, all: &[Program]) -> Others {
        let mut keys = HashSet::new();
        let mut paths = Vec::new();
        for p in all.iter().filter(|p| p.id != me.id) {
            keys.extend(product_keys(&p.name, &p.publisher));
            for s in [p.location.clone(), dir_of(&command_exe(&p.uninstall).0), dir_of(Path::new(&p.icon))] {
                if s.len() > 3 {
                    paths.push(lower_slash(Path::new(&s)));
                }
            }
        }
        Others { keys, paths }
    }
    /// Another program lives in (or at) this folder.
    fn inside(&self, folder: &str) -> bool {
        self.paths.iter().any(|p| p == folder || is_under(p, folder))
    }
}

fn dir_of(p: &Path) -> String {
    if p.as_os_str().is_empty() || !p.is_absolute() {
        return String::new();
    }
    p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

struct Scan<'a> {
    keys: Vec<String>,
    publisher: String,
    install_dirs: Vec<String>,
    others: Others,
    out: Vec<Leftover>,
    cancel: &'a AtomicBool,
}

impl Scan<'_> {
    fn has(&self, kind: LKind, path: &str) -> bool {
        self.out.iter().any(|l| l.kind == kind && l.path.eq_ignore_ascii_case(path))
            || (kind != LKind::Key && self.out.iter().any(|l| l.kind == LKind::Folder && is_under(&lower_slash(Path::new(path)), &lower_slash(Path::new(&l.path)))))
    }

    fn add_path(&mut self, p: &Path, kind: LKind, mut checked: bool, note: &str) {
        let ps = p.to_string_lossy().trim_end_matches('\\').to_string();
        if self.has(kind, &ps) || path_allowed(p).is_err() {
            return;
        }
        let low = lower_slash(p);
        let mut note = note.to_string();
        if kind == LKind::Folder && self.others.inside(&low) {
            checked = false;
            note = "Another installed program uses this folder".into();
        }
        let bytes = match kind {
            LKind::Folder => fsutil::tree_size(p, None).0,
            _ => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
        };
        // a folder inside an already listed one is covered by it; a listed child of a new folder goes
        if kind == LKind::Folder {
            self.out.retain(|l| l.root.is_some() || !is_under(&lower_slash(Path::new(&l.path)), &low));
        }
        self.out.push(Leftover { kind, path: ps, root: None, bytes, checked, note, admin: machine_wide(&low) });
    }

    fn add_key(&mut self, root: &Root, path: String, checked: bool, note: &str) {
        if !reg_key_allowed(root, &path) || self.out.iter().any(|l| l.root.as_ref() == Some(root) && l.path.eq_ignore_ascii_case(&path)) {
            return;
        }
        let admin = *root == Root::Hklm;
        self.out.push(Leftover { kind: LKind::Key, path, root: Some(root.clone()), bytes: 0, checked, note: note.into(), admin });
    }

    fn matches(&self, name: &str) -> bool {
        let n = norm(name);
        self.keys.contains(&n)
    }

    fn shared(&self, name: &str) -> bool {
        self.others.keys.contains(&norm(name))
    }

    /// Children of a data root: product folders, and publisher folders holding them.
    fn data_root(&mut self, root: &Path, publisher_only: bool) {
        let Ok(it) = fsutil::list(root) else { return };
        let dirs: Vec<String> = it.filter(|e| e.is_dir() && !e.is_reparse()).map(|e| e.name.to_string_lossy().into_owned()).collect();
        for d in dirs {
            if self.cancel.load(Ordering::Relaxed) {
                return;
            }
            let p = root.join(&d);
            if !publisher_only && self.matches(&d) {
                let shared = self.shared(&d);
                self.add_path(&p, LKind::Folder, !shared, if shared { "Another installed program has the same name" } else { "Named after the program" });
            } else if !self.publisher.is_empty() && norm(&d) == self.publisher {
                let Ok(inner) = fsutil::list(&p) else { continue };
                let children: Vec<(String, bool)> = inner.filter(|e| !e.is_reparse()).map(|e| (e.name.to_string_lossy().into_owned(), e.is_dir())).collect();
                let mine: Vec<&String> = children.iter().filter(|(n, dir)| *dir && self.matches(n)).map(|(n, _)| n).collect();
                if mine.is_empty() {
                    continue;
                }
                if mine.len() == children.len() && !mine.iter().any(|n| self.shared(n)) {
                    self.add_path(&p, LKind::Folder, true, "Publisher folder holding only this program");
                } else {
                    for n in mine {
                        let shared = self.shared(n);
                        self.add_path(&p.join(n), LKind::Folder, !shared, if shared { "Another installed program has the same name" } else { "Named after the program" });
                    }
                }
            }
        }
    }

    fn in_install_dirs(&self, target: &str) -> bool {
        self.install_dirs.iter().any(|d| target == d || is_under(target, d))
    }

    /// Shortcuts pointing into the install folder (or to a missing file named after the program).
    fn shortcuts(&mut self, dir: &Path, depth: u32) {
        let Ok(it) = fsutil::list(dir) else { return };
        let entries: Vec<(String, bool)> = it.filter(|e| !e.is_reparse()).map(|e| (e.name.to_string_lossy().into_owned(), e.is_dir())).collect();
        for (name, is_dir) in entries {
            let p = dir.join(&name);
            if is_dir {
                if depth == 0 && (self.matches(&name) || (!self.publisher.is_empty() && norm(&name) == self.publisher)) {
                    // a Start menu folder: ticked when every shortcut in it is broken or ours
                    let all_ours = fsutil::list(&p)
                        .map(|it| {
                            it.filter(|e| !e.is_dir()).all(|e| {
                                let f = p.join(&e.name);
                                match sys::shortcut_target(&f) {
                                    Some(t) => !t.exists() || self.in_install_dirs(&lower_slash(&t)),
                                    None => !e.name.to_string_lossy().to_ascii_lowercase().ends_with(".lnk"),
                                }
                            })
                        })
                        .unwrap_or(false);
                    let shared = self.shared(&name);
                    self.add_path(&p, LKind::Folder, all_ours && !shared, if all_ours { "Start menu folder of the program" } else { "Holds shortcuts of other programs" });
                } else if depth == 0 {
                    self.shortcuts(&p, depth + 1);
                }
                continue;
            }
            if !name.to_ascii_lowercase().ends_with(".lnk") {
                continue;
            }
            let Some(t) = sys::shortcut_target(&p) else { continue };
            let tl = lower_slash(&t);
            let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let ours = self.in_install_dirs(&tl) || (!t.exists() && self.matches(&stem));
            if ours {
                self.add_path(&p, LKind::File, !t.exists(), if t.exists() { "Shortcut to a file that still exists" } else { "Shortcut to the removed program" });
            }
        }
    }

    fn registry(&mut self) {
        for (root, base) in [(Root::Hkcu, "Software"), (Root::Hklm, "SOFTWARE"), (Root::Hklm, "SOFTWARE\\WOW6432Node")] {
            let Some(k) = Key::open(&root, base) else { continue };
            for sub in k.subkeys() {
                let path = format!("{base}\\{sub}");
                if self.matches(&sub) {
                    let shared = self.shared(&sub);
                    self.add_key(&root, path, !shared, if shared { "Another installed program has the same name" } else { "Named after the program" });
                } else if !self.publisher.is_empty() && norm(&sub) == self.publisher {
                    let Some(pk) = Key::open(&root, &path) else { continue };
                    let children = pk.subkeys();
                    let mine: Vec<&String> = children.iter().filter(|c| self.matches(c)).collect();
                    if mine.is_empty() {
                        continue;
                    }
                    if mine.len() == children.len() && pk.counts().1 == 0 && !mine.iter().any(|c| self.shared(c)) {
                        self.add_key(&root, path, true, "Publisher key holding only this program");
                    } else {
                        for c in mine {
                            let shared = self.shared(c);
                            self.add_key(&root, format!("{path}\\{c}"), !shared, if shared { "Another installed program has the same name" } else { "Named after the program" });
                        }
                    }
                }
            }
        }
    }
}

/// Look for leftovers of `p` (after its uninstaller ran). `all` = every program installed
/// before (used to leave shared items unticked). Worker thread with COM.
pub fn scan(p: &Program, all: &[Program], cancel: &AtomicBool) -> Vec<Leftover> {
    if p.driver {
        return Vec::new();
    }
    let mut s = Scan {
        keys: product_keys(&p.name, &p.publisher),
        publisher: publisher_key(&p.publisher),
        install_dirs: Vec::new(),
        others: Others::new(p, all),
        out: Vec::new(),
        cancel,
    };
    if p.kind == Kind::Store {
        let pk = local_app_data().join("Packages").join(&p.family);
        if !p.family.is_empty() && pk.exists() {
            let bytes = fsutil::tree_size(&pk, None).0;
            s.out.push(Leftover { kind: LKind::Folder, path: pk.to_string_lossy().into_owned(), root: None, bytes, checked: true, note: "App data of the removed app".into(), admin: false });
        }
        return s.out;
    }
    if s.keys.is_empty() {
        return Vec::new();
    }
    // install folder: InstallLocation, else the uninstaller's / icon's folder when it is named after the program
    let mut dirs: Vec<(String, bool)> = Vec::new();
    if p.location.len() > 3 {
        dirs.push((p.location.clone(), true));
    }
    for d in [dir_of(&command_exe(&p.uninstall).0), dir_of(Path::new(&p.icon))] {
        if d.len() > 3 {
            dirs.push((d, false));
        }
    }
    for (d, declared) in dirs {
        let path = PathBuf::from(&d);
        let low = lower_slash(&path);
        if !s.install_dirs.contains(&low) && path_allowed(&path).is_ok() {
            s.install_dirs.push(low.clone());
        }
        if !path.is_dir() {
            continue;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let named = s.keys.iter().any(|k| norm(&name).contains(k.as_str())) || (!s.publisher.is_empty() && norm(&name).contains(&s.publisher) && declared);
        if named || declared {
            s.add_path(&path, LKind::Folder, named, if named { "Install folder" } else { "Install folder (name does not match, check it)" });
        }
    }
    for root in [roaming_app_data(), local_app_data(), local_low(), program_data()] {
        s.data_root(&root, false);
    }
    for env in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(pf) = std::env::var_os(env) {
            s.data_root(Path::new(&pf), true);
        }
    }
    for sm in start_menus() {
        s.shortcuts(&sm, 0);
    }
    for desk in [sys::known_folder(&windows::Win32::UI::Shell::FOLDERID_Desktop), sys::known_folder(&windows::Win32::UI::Shell::FOLDERID_PublicDesktop)] {
        if !desk.as_os_str().is_empty() {
            s.shortcuts(&desk, 1);
        }
    }
    s.registry();
    if let Some(root) = &p.root {
        if Key::open(root, &p.key).is_some() {
            let gone = p.location.is_empty() || !Path::new(&p.location).exists();
            s.add_key(root, p.key.clone(), gone, if gone { "Uninstall entry of the removed program" } else { "Uninstall entry (the program folder still exists)" });
        }
    }
    s.out
}

// ---- deletion ---------------------------------------------------------------------------------------

/// Backups of deleted registry keys: `<data_dir>\uninstall-backups`.
pub fn backup_root() -> PathBuf {
    kinora_shell_core::util::data_dir().join("uninstall-backups")
}

/// Export `root\path` to a `.reg` file with `reg.exe` (true on success).
pub fn export_key(root: &Root, path: &str, file: &Path) -> bool {
    let reg = windows_dir().join("System32\\reg.exe");
    let full = format!("{}\\{path}", root.name());
    let args = format!("export {} {} /y", kinora_clean::proc::quote_arg(&full), kinora_clean::proc::quote_arg(&file.to_string_lossy()));
    let r = kinora_clean::proc::run(&reg, &args, std::time::Duration::from_secs(60), None, None, 1 << 16);
    r.ok() && file.exists()
}

/// Delete one (already backed-up) leftover. Checks the rules again.
pub fn delete_one(l: &Leftover) -> Result<(), String> {
    match l.kind {
        LKind::Key => {
            let root = l.root.as_ref().ok_or("no root")?;
            if !reg_key_allowed(root, &l.path) {
                return Err("protected key".into());
            }
            crate::reg::delete_tree(root, &l.path)
        }
        LKind::Folder | LKind::File => {
            let p = PathBuf::from(&l.path);
            path_allowed(&p).map_err(String::from)?;
            if !p.exists() {
                return Ok(());
            }
            if fsutil::recycle(std::slice::from_ref(&p)) && !p.exists() {
                Ok(())
            } else {
                Err("could not move to the Recycle Bin".into())
            }
        }
    }
}

/// Are all key lines of a `.reg` backup allowed (`reg import` through the helper)?
pub fn reg_file_allowed(text: &str) -> bool {
    let mut any = false;
    for line in text.lines() {
        let l = line.trim().trim_start_matches('\u{feff}');
        let Some(k) = l.strip_prefix('[').and_then(|x| x.strip_suffix(']')) else { continue };
        let k = k.trim_start_matches('-');
        let (root, rest) = match k.split_once('\\') {
            Some(("HKEY_CURRENT_USER", r)) => (Root::Hkcu, r),
            Some(("HKEY_LOCAL_MACHINE", r)) => (Root::Hklm, r),
            _ => return false,
        };
        // every key in the file is the backed-up key or below it
        if !reg_key_allowed(&root, rest) {
            return false;
        }
        any = true;
    }
    any
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(publisher_key("Mozilla Corporation"), "mozilla");
        assert_eq!(publisher_key("Microsoft Corporation"), "");
        assert_eq!(publisher_key("Valve Corp."), "valve");
        let k = product_keys("Mozilla Firefox (x64 en-US)", "Mozilla");
        assert!(k.contains(&"mozillafirefox".to_string()) && k.contains(&"firefox".to_string()), "{k:?}");
        let k = product_keys("7-Zip 24.08 (x64)", "Igor Pavlov");
        assert_eq!(k, vec!["7zip".to_string()]);
        let k = product_keys("Python 3.12.1 (64-bit)", "Python Software Foundation");
        assert_eq!(k, vec!["python".to_string()]);
        // generic names never match
        assert!(product_keys("Update", "x").is_empty());
        assert!(product_keys("Go", "Google").is_empty());
    }

    #[test]
    fn protected_paths() {
        assert!(path_allowed(Path::new("C:\\")).is_err());
        assert!(path_allowed(&windows_dir().join("System32\\drivers")).is_err());
        assert!(path_allowed(&windows_dir().join("WinSxS")).is_err());
        assert!(path_allowed(Path::new("C:\\Program Files\\WindowsApps\\Foo_1.0")).is_err());
        assert!(path_allowed(&roaming_app_data()).is_err());
        assert!(path_allowed(&local_app_data().join("Programs")).is_err());
        assert!(path_allowed(&local_app_data().join("Microsoft\\Windows\\INetCache")).is_err());
        assert!(path_allowed(&program_data()).is_err());
        if let Some(pf) = std::env::var_os("ProgramFiles") {
            assert!(path_allowed(Path::new(&pf)).is_err());
            assert!(path_allowed(&Path::new(&pf).join("Some Removed App")).is_ok());
        }
        assert!(path_allowed(&roaming_app_data().join("SomeApp")).is_ok());
        assert!(path_allowed(&start_menus()[0].join("SomeApp")).is_ok());
        assert!(path_allowed(&start_menus()[0]).is_err());
        assert!(path_allowed(Path::new("relative\\x")).is_err());
    }

    #[test]
    fn protected_keys() {
        assert!(reg_key_allowed(&Root::Hkcu, "Software\\SomeVendor\\App"));
        assert!(reg_key_allowed(&Root::Hklm, "SOFTWARE\\WOW6432Node\\SomeVendor"));
        assert!(!reg_key_allowed(&Root::Hklm, "SOFTWARE\\Microsoft\\Windows"));
        assert!(!reg_key_allowed(&Root::Hklm, "SOFTWARE\\Classes\\x"));
        assert!(!reg_key_allowed(&Root::Hklm, "SOFTWARE"));
        assert!(!reg_key_allowed(&Root::Hklm, "SOFTWARE\\WOW6432Node"));
        assert!(!reg_key_allowed(&Root::Hklm, "SYSTEM\\CurrentControlSet\\Services\\x"));
        assert!(!reg_key_allowed(&Root::Hkcu, "Software\\Policies\\x"));
        assert!(reg_key_allowed(&Root::Hklm, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{ABC}"));
        assert!(reg_key_allowed(&Root::Hklm, "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\App"));
        assert!(!reg_key_allowed(&Root::Hklm, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall"));
        assert!(!reg_key_allowed(&Root::Hklm, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\A\\B"));
        assert!(!reg_key_allowed(&Root::Hku("x;y".into()), "Software\\A"));
    }

    #[test]
    fn reg_backup_check() {
        assert!(reg_file_allowed("Windows Registry Editor Version 5.00\r\n\r\n[HKEY_CURRENT_USER\\Software\\Vendor\\App]\r\n\"a\"=dword:00000001\r\n"));
        assert!(!reg_file_allowed("[HKEY_LOCAL_MACHINE\\SYSTEM\\CurrentControlSet\\Services\\x]\r\n"));
        assert!(!reg_file_allowed("[HKEY_CURRENT_USER\\Software\\Vendor]\r\n[HKEY_CLASSES_ROOT\\exefile]\r\n"));
        assert!(!reg_file_allowed(""));
    }

    #[test]
    fn scan_marks_shared_unticked() {
        // pure name logic: two programs sharing a name key
        let a = Program { id: "a".into(), name: "Python 3.12.1 (64-bit)".into(), ..Default::default() };
        let b = Program { id: "b".into(), name: "Python 3.11.4 (64-bit)".into(), ..Default::default() };
        let o = Others::new(&a, &[a.clone(), b]);
        assert!(o.keys.contains("python"));
    }
}
