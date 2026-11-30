//! Changes to startup entries and their undo records. Every change returns the [`Undo`] steps
//! that put things back exactly (old registry bytes, a backup of a deleted shortcut, the XML of a
//! deleted task, the old service start type); the engine stores them in the journal
//! (`<data dir>\startup-journal.json`). Changes that need administrator rights run in the
//! elevated helper ([`crate::admin`]) which returns the same undo records.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::entries::{self, approved_bytes, Source, APPROVED};
use crate::packaged::{self, APPDATA_KEY, STATE_DISABLED_BY_USER, STATE_ENABLED};
use crate::util::{filetime_now, unix_now, Hive, Key};
use crate::{svc, tasks};

const REG_BINARY: u32 = 3;
const REG_DWORD: u32 = 4;

/// A change the user asked for.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Op {
    /// Enable / disable an entry (Task Manager's way for Run keys and Startup folders).
    SetEnabled {
        /// Entry.
        source: Source,
        /// New state.
        enabled: bool,
    },
    /// Delete an entry (registry value, Startup-folder file, scheduled task).
    Delete {
        /// Entry.
        source: Source,
    },
    /// Set a service to Manual (`auto` false) or back to Automatic.
    ServiceStart {
        /// Service name.
        name: String,
        /// Automatic (true) or Manual (false).
        auto: bool,
        /// Delayed automatic start.
        delayed: bool,
    },
    /// Undo earlier steps (in the order given).
    Undo {
        /// Steps.
        steps: Vec<Undo>,
    },
}

/// One step that restores the state before a change.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Undo {
    /// Put a registry value back (`None` = delete it).
    RegValue {
        /// Hive.
        hive: Hive,
        /// Key path.
        key: String,
        /// Value name.
        name: String,
        /// (type, data) or None.
        value: Option<(u32, Vec<u8>)>,
    },
    /// Copy a backed-up file back.
    File {
        /// Original path.
        path: String,
        /// Backup copy.
        backup: String,
    },
    /// Enable / disable a task again.
    TaskEnabled {
        /// Task path.
        path: String,
        /// State to restore.
        enabled: bool,
    },
    /// Re-create a deleted task.
    TaskXml {
        /// Task path.
        path: String,
        /// Its XML.
        xml: String,
    },
    /// Restore a service start type.
    ServiceStart {
        /// Service name.
        name: String,
        /// Start type (2 automatic, 3 manual, 4 disabled).
        start: u32,
        /// Delayed automatic start.
        delayed: bool,
    },
}

/// Why a change failed.
#[derive(Clone, Debug, PartialEq)]
pub enum OpError {
    /// Needs administrator rights.
    Denied,
    /// Something else (English text).
    Failed(String),
}

impl OpError {
    fn win32(code: u32) -> OpError {
        if code == 5 {
            OpError::Denied
        } else {
            OpError::Failed(format!("error {code}"))
        }
    }
    fn hr(code: i32) -> OpError {
        if code as u32 == 0x8007_0005 || code == 5 {
            OpError::Denied
        } else {
            OpError::Failed(format!("error 0x{:08X}", code as u32))
        }
    }
    fn io(e: std::io::Error) -> OpError {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            OpError::Denied
        } else {
            OpError::Failed(e.to_string())
        }
    }
}

impl Op {
    /// Does this change need administrator rights before even trying?
    pub fn needs_admin(&self) -> bool {
        match self {
            Op::SetEnabled { source, .. } => matches!(source, Source::Run { hive: Hive::Hklm, .. } | Source::Folder { common: true, .. }),
            Op::Delete { source } => source.needs_admin(),
            Op::ServiceStart { .. } => true,
            Op::Undo { steps } => steps.iter().any(|s| match s {
                Undo::RegValue { hive, .. } => *hive == Hive::Hklm,
                Undo::ServiceStart { .. } => true,
                Undo::File { path, .. } => entries::startup_folder(true).is_some_and(|d| Path::new(path).starts_with(d)),
                _ => false,
            }),
        }
    }
}

fn read_reg(hive: Hive, key: &str, name: &str) -> Option<(u32, Vec<u8>)> {
    Key::open(hive.hkey(), key, false).and_then(|k| k.get(name))
}

fn write_reg(hive: Hive, key: &str, name: &str, value: Option<&(u32, Vec<u8>)>) -> Result<(), OpError> {
    match value {
        Some((ty, data)) => {
            let k = Key::create(hive.hkey(), key).ok_or_else(|| if hive == Hive::Hklm { OpError::Denied } else { OpError::Failed("registry".into()) })?;
            k.set(name, *ty, data).map_err(OpError::win32)
        }
        None => match Key::open(hive.hkey(), key, true) {
            Some(k) => k.delete(name).map_err(OpError::win32),
            None if Key::open(hive.hkey(), key, false).is_some() => Err(OpError::Denied),
            None => Ok(()),
        },
    }
}

/// Registry keys the undo journal may write (anything else is refused, also in the elevated helper).
fn allowed_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [entries::RUN, entries::RUN_ONCE, entries::RUN_WOW, entries::RUN_ONCE_WOW]
        .iter()
        .any(|r| k == r.to_ascii_lowercase())
        || k.starts_with(&format!("{}\\", APPROVED.to_ascii_lowercase()))
        || k.starts_with(&format!("{}\\", APPDATA_KEY.to_ascii_lowercase()))
}

fn safe_file_name(f: &str) -> bool {
    !f.is_empty() && !f.contains(['\\', '/', ':']) && f != "." && f != ".."
}

fn in_startup_folder(path: &Path) -> bool {
    let Some(parent) = path.parent() else { return false };
    [false, true].iter().any(|&c| entries::startup_folder(c).is_some_and(|d| d.as_os_str().eq_ignore_ascii_case(parent.as_os_str())))
}

/// Apply a change; returns the steps that undo it. Must run where it has the rights it needs.
pub fn apply(op: &Op, backup_dir: &Path) -> Result<Vec<Undo>, OpError> {
    match op {
        Op::SetEnabled { source, enabled } => set_enabled(source, *enabled),
        Op::Delete { source } => delete(source, backup_dir),
        Op::ServiceStart { name, auto, delayed } => {
            let (old, old_delayed) = svc::start_type(name).map_err(OpError::hr)?;
            if !*auto && old != 2 {
                return Err(OpError::Failed("not an automatic service".into()));
            }
            svc::set_start_type(name, if *auto { 2 } else { 3 }, *delayed).map_err(OpError::hr)?;
            Ok(vec![Undo::ServiceStart { name: name.clone(), start: old, delayed: old_delayed }])
        }
        Op::Undo { steps } => {
            for s in steps.iter().rev() {
                restore(s)?;
            }
            Ok(vec![])
        }
    }
}

fn set_enabled(source: &Source, enabled: bool) -> Result<Vec<Undo>, OpError> {
    if let Some((hive, sub, name)) = source.approved() {
        let key = format!("{APPROVED}\\{sub}");
        let old = read_reg(hive, &key, &name);
        let new = (REG_BINARY, approved_bytes(enabled, filetime_now()));
        write_reg(hive, &key, &name, Some(&new))?;
        return Ok(vec![Undo::RegValue { hive, key, name, value: old }]);
    }
    match source {
        Source::Task { path } => {
            let old = tasks::enabled(path).map_err(|e| OpError::hr(e.code().0))?;
            tasks::set_enabled(path, enabled).map_err(OpError::hr)?;
            Ok(vec![Undo::TaskEnabled { path: path.clone(), enabled: old }])
        }
        Source::Packaged { family, task } => {
            let key = packaged::state_key(family, task);
            let old = read_reg(Hive::Hkcu, &key, "State");
            if old.as_ref().is_some_and(|(_, d)| d.first().is_some_and(|&s| s > 2)) {
                return Err(OpError::Failed("set by policy".into()));
            }
            let state = if enabled { STATE_ENABLED } else { STATE_DISABLED_BY_USER };
            write_reg(Hive::Hkcu, &key, "State", Some(&(REG_DWORD, state.to_le_bytes().to_vec())))?;
            Ok(vec![Undo::RegValue { hive: Hive::Hkcu, key, name: "State".into(), value: old }])
        }
        _ => Err(OpError::Failed("cannot be switched".into())),
    }
}

fn delete(source: &Source, backup_dir: &Path) -> Result<Vec<Undo>, OpError> {
    match source {
        Source::Run { hive, wow, once, value } => {
            let key = Source::run_key(*wow, *once).to_string();
            let old = read_reg(*hive, &key, value).ok_or_else(|| OpError::Failed("not found".into()))?;
            write_reg(*hive, &key, value, None)?;
            Ok(vec![Undo::RegValue { hive: *hive, key, name: value.clone(), value: Some(old) }])
        }
        Source::Folder { common, file } => {
            if !safe_file_name(file) {
                return Err(OpError::Failed("bad file name".into()));
            }
            let dir = entries::startup_folder(*common).ok_or_else(|| OpError::Failed("no Startup folder".into()))?;
            let path = dir.join(file);
            std::fs::create_dir_all(backup_dir).map_err(OpError::io)?;
            let backup = backup_dir.join(format!("{}-{}", unix_now(), file));
            std::fs::copy(&path, &backup).map_err(OpError::io)?;
            if let Err(e) = std::fs::remove_file(&path) {
                let _ = std::fs::remove_file(&backup);
                return Err(OpError::io(e));
            }
            Ok(vec![Undo::File { path: path.to_string_lossy().to_string(), backup: backup.to_string_lossy().to_string() }])
        }
        Source::Task { path } => {
            if !path.starts_with('\\') {
                return Err(OpError::Failed("bad task path".into()));
            }
            let xml = tasks::xml(path).map_err(OpError::hr)?;
            tasks::delete(path).map_err(OpError::hr)?;
            Ok(vec![Undo::TaskXml { path: path.clone(), xml }])
        }
        _ => Err(OpError::Failed("cannot be deleted".into())),
    }
}

/// Undo one step.
pub fn restore(u: &Undo) -> Result<(), OpError> {
    match u {
        Undo::RegValue { hive, key, name, value } => {
            if !allowed_key(key) {
                return Err(OpError::Failed("refused key".into()));
            }
            write_reg(*hive, key, name, value.as_ref())
        }
        Undo::File { path, backup } => {
            let p = PathBuf::from(path);
            if !in_startup_folder(&p) {
                return Err(OpError::Failed("refused path".into()));
            }
            if p.exists() {
                return Err(OpError::Failed("a file with that name exists".into()));
            }
            std::fs::copy(backup, &p).map_err(OpError::io)?;
            let _ = std::fs::remove_file(backup);
            Ok(())
        }
        Undo::TaskEnabled { path, enabled } => tasks::set_enabled(path, *enabled).map_err(OpError::hr),
        Undo::TaskXml { path, xml } => tasks::register_xml(path, xml).map_err(OpError::hr),
        Undo::ServiceStart { name, start, delayed } => {
            if !matches!(start, 2..=4) {
                return Err(OpError::Failed("bad start type".into()));
            }
            svc::set_start_type(name, *start, *delayed).map_err(OpError::hr)
        }
    }
}

// ---- journal ---------------------------------------------------------------------------------------

/// One recorded change.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JournalEntry {
    /// Unique id.
    pub id: u64,
    /// Unix seconds.
    pub time: u64,
    /// English action ("Disabled", "Enabled", "Deleted", "Set to Manual").
    pub action: String,
    /// Entry name.
    pub name: String,
    /// Where it was.
    pub location: String,
    /// How to undo it.
    pub undo: Vec<Undo>,
    /// Already undone.
    #[serde(default)]
    pub undone: bool,
}

/// Journal file.
pub fn journal_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("startup-journal.json")
}

/// Folder with backups of deleted Startup-folder files.
pub fn backup_dir() -> PathBuf {
    kinora_shell_core::util::data_dir().join("startup-backup")
}

/// Every recorded change, newest first.
pub fn journal() -> Vec<JournalEntry> {
    let mut v: Vec<JournalEntry> = std::fs::read(journal_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    v.sort_by_key(|e| std::cmp::Reverse(e.id));
    v
}

fn save(v: &[JournalEntry]) {
    if let Ok(b) = serde_json::to_vec_pretty(v) {
        let p = journal_path();
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = kinora_shell_core::util::write_atomic(&p, &b);
    }
}

/// Record a change (keeps the newest 300).
pub fn record(action: &str, name: &str, location: &str, undo: Vec<Undo>) {
    let mut v = journal();
    let id = v.first().map(|e| e.id + 1).unwrap_or(1).max(unix_now() * 1000);
    v.insert(0, JournalEntry { id, time: unix_now(), action: action.into(), name: name.into(), location: location.into(), undo, undone: false });
    v.truncate(300);
    save(&v);
}

/// Mark a journal entry undone.
pub fn mark_undone(id: u64) {
    let mut v = journal();
    if let Some(e) = v.iter_mut().find(|e| e.id == id) {
        e.undone = true;
    }
    save(&v);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_allowed_for_undo() {
        assert!(allowed_key(entries::RUN));
        assert!(allowed_key(&format!("{APPROVED}\\Run32")));
        assert!(allowed_key(&packaged::state_key("Fam_x", "Task")));
        assert!(!allowed_key(r"Software\Microsoft\Windows\CurrentVersion\Policies"));
        assert!(!allowed_key(APPROVED));
    }

    #[test]
    fn file_names() {
        assert!(safe_file_name("Spotify.lnk"));
        assert!(!safe_file_name("..\\x.lnk"));
        assert!(!safe_file_name(".."));
    }

    #[test]
    fn admin_needs() {
        let s = Source::Run { hive: Hive::Hkcu, wow: false, once: false, value: "x".into() };
        assert!(!Op::SetEnabled { source: s, enabled: false }.needs_admin());
        let s = Source::Run { hive: Hive::Hklm, wow: true, once: false, value: "x".into() };
        assert!(Op::SetEnabled { source: s, enabled: false }.needs_admin());
        assert!(Op::ServiceStart { name: "x".into(), auto: false, delayed: false }.needs_admin());
    }

    #[test]
    fn op_round_trips_as_json() {
        let op = Op::Undo { steps: vec![Undo::RegValue { hive: Hive::Hkcu, key: entries::RUN.into(), name: "a".into(), value: Some((1, vec![65, 0, 0, 0])) }] };
        let j = serde_json::to_string(&op).unwrap();
        let back: Op = serde_json::from_str(&j).unwrap();
        assert!(matches!(back, Op::Undo { steps } if steps.len() == 1));
    }
}
