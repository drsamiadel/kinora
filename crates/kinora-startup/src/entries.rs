//! Everything that starts with Windows, in one list: registry `Run` / `RunOnce` (HKCU, HKLM,
//! HKLM WOW6432Node), the user and common Startup folders, logon / boot scheduled tasks,
//! automatic non-Microsoft services and packaged (Store) startup tasks.
//!
//! Enabled state for `Run` keys and Startup folders is read and written exactly like Task
//! Manager: `…\Explorer\StartupApproved\Run|Run32|StartupFolder` binary values (first byte even =
//! enabled, odd = disabled; 12 bytes, a FILETIME of when it was disabled after the first 4).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_CommonStartup, FOLDERID_Startup, KF_FLAG_DEFAULT};

use crate::boot::BootInfo;
use crate::util::{filetime_now, reg_text, Hive, Key};
use crate::{fileinfo, packaged, svc, tasks};

/// Run keys (64-bit view) relative to the hive.
pub const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// RunOnce key.
pub const RUN_ONCE: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
/// 32-bit programs' Run key (HKLM).
pub const RUN_WOW: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
/// 32-bit programs' RunOnce key (HKLM).
pub const RUN_ONCE_WOW: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\RunOnce";
/// Task Manager's enabled / disabled store.
pub const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

/// Where an entry comes from (also its identity).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    /// A registry `Run` / `RunOnce` value.
    Run {
        /// Hive.
        hive: Hive,
        /// HKLM WOW6432Node (32-bit programs).
        wow: bool,
        /// `RunOnce` (runs at the next logon only).
        once: bool,
        /// Value name.
        value: String,
    },
    /// A file in a Startup folder.
    Folder {
        /// The all-users folder.
        common: bool,
        /// File name.
        file: String,
    },
    /// A scheduled task with a logon / boot trigger.
    Task {
        /// Task path.
        path: String,
    },
    /// An automatic service.
    Service {
        /// Service name.
        name: String,
    },
    /// A packaged app's startup task.
    Packaged {
        /// Package family name.
        family: String,
        /// Task id.
        task: String,
    },
}

/// Coarse kind, for filters and icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Registry `Run` keys.
    Registry,
    /// Startup folders.
    Folder,
    /// Task Scheduler.
    Task,
    /// Services.
    Service,
    /// Store apps.
    Store,
}

impl Source {
    /// Kind of source.
    pub fn kind(&self) -> Kind {
        match self {
            Source::Run { .. } => Kind::Registry,
            Source::Folder { .. } => Kind::Folder,
            Source::Task { .. } => Kind::Task,
            Source::Service { .. } => Kind::Service,
            Source::Packaged { .. } => Kind::Store,
        }
    }

    /// Stable id string.
    pub fn id(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The registry key of a `Run` value.
    pub fn run_key(wow: bool, once: bool) -> &'static str {
        match (wow, once) {
            (false, false) => RUN,
            (false, true) => RUN_ONCE,
            (true, false) => RUN_WOW,
            (true, true) => RUN_ONCE_WOW,
        }
    }

    /// Task Manager's StartupApproved slot: (hive, sub key, value name). None for sources it
    /// does not manage (RunOnce, tasks, services, packages).
    pub fn approved(&self) -> Option<(Hive, &'static str, String)> {
        match self {
            Source::Run { hive, wow, once: false, value } => Some((*hive, if *wow { "Run32" } else { "Run" }, value.clone())),
            Source::Folder { common, file } => Some((if *common { Hive::Hklm } else { Hive::Hkcu }, "StartupFolder", file.clone())),
            _ => None,
        }
    }

    /// Does changing it need administrator rights (before trying)?
    pub fn needs_admin(&self) -> bool {
        match self {
            Source::Run { hive, .. } => *hive == Hive::Hklm,
            Source::Folder { common, .. } => *common,
            Source::Service { .. } => true,
            Source::Task { .. } | Source::Packaged { .. } => false,
        }
    }

    /// Technical location shown under the command (not translated).
    pub fn location(&self) -> String {
        match self {
            Source::Run { hive, wow, once, .. } => format!("{}\\{}", hive.short(), Source::run_key(*wow, *once)),
            Source::Folder { common, .. } => startup_folder(*common).map(|p| p.display().to_string()).unwrap_or_default(),
            Source::Task { path } => format!("Task Scheduler {path}"),
            Source::Service { name } => format!("Services: {name}"),
            Source::Packaged { family, task } => format!("{family} / {task}"),
        }
    }
}

/// Startup impact level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Impact {
    /// Disabled: no impact.
    #[default]
    None,
    /// Not known (file missing).
    Unknown,
    /// Low.
    Low,
    /// Medium.
    Medium,
    /// High.
    High,
}

impl Impact {
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Impact::None => "None",
            Impact::Unknown => "Not measured",
            Impact::Low => "Low",
            Impact::Medium => "Medium",
            Impact::High => "High",
        }
    }
    /// From a measured startup time (ms).
    pub fn from_ms(ms: u32) -> Impact {
        if ms >= 1000 {
            Impact::High
        } else if ms >= 300 {
            Impact::Medium
        } else {
            Impact::Low
        }
    }
    /// Estimate from the program's file size (bigger programs read more from disk at logon).
    pub fn estimate(size: u64) -> Impact {
        if size >= 40 << 20 {
            Impact::High
        } else if size >= 8 << 20 {
            Impact::Medium
        } else {
            Impact::Low
        }
    }
}

/// One startup entry.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Where it comes from.
    pub source: Source,
    /// Display name.
    pub name: String,
    /// Publisher (may be empty).
    pub publisher: String,
    /// Command line.
    pub command: String,
    /// File that describes it (exe, dll or script); may be empty.
    pub program: String,
    /// Starts with Windows now.
    pub enabled: bool,
    /// The user can switch it on / off.
    pub can_toggle: bool,
    /// The user can delete it (registry value, folder file, task).
    pub can_delete: bool,
    /// The program file is missing.
    pub missing: bool,
    /// Impact level.
    pub impact: Impact,
    /// Impact was measured by Windows (else estimated).
    pub measured: bool,
    /// Measured time (ms) when known.
    pub impact_ms: u32,
    /// Built-in Windows task.
    pub windows: bool,
    /// Extra English note ("Runs once", "Automatic (delayed start)", "Set by policy", …).
    pub note: &'static str,
}

impl Entry {
    /// Stable id.
    pub fn id(&self) -> String {
        self.source.id()
    }
}

/// Is a StartupApproved value "enabled"? (missing = enabled)
pub fn approved_enabled(data: Option<&[u8]>) -> bool {
    match data.and_then(|d| d.first()) {
        Some(b) => b & 1 == 0,
        None => true,
    }
}

/// The StartupApproved bytes Task Manager writes.
pub fn approved_bytes(enabled: bool, filetime: u64) -> Vec<u8> {
    let mut v = vec![if enabled { 2 } else { 3 }, 0, 0, 0];
    v.extend_from_slice(&if enabled { 0u64 } else { filetime }.to_le_bytes());
    v
}

/// Current StartupApproved data of a slot.
pub fn approved_value(hive: Hive, sub: &str, name: &str) -> Option<Vec<u8>> {
    Key::open(hive.hkey(), &format!("{APPROVED}\\{sub}"), false).and_then(|k| k.get(name)).map(|v| v.1)
}

/// The user (`false`) or common (`true`) Startup folder.
pub fn startup_folder(common: bool) -> Option<PathBuf> {
    let id = if common { FOLDERID_CommonStartup } else { FOLDERID_Startup };
    unsafe {
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn new_entry(source: Source, name: String, command: String, program: PathBuf, enabled: bool) -> Entry {
    let (publisher, desc) = if program.as_os_str().is_empty() { Default::default() } else { fileinfo::describe(&program) };
    let missing = !program.as_os_str().is_empty() && !program.exists();
    let name = if matches!(source, Source::Run { .. }) && !desc.is_empty() && !missing { desc } else { name };
    Entry {
        can_toggle: true,
        can_delete: true,
        note: "",
        source,
        name,
        publisher,
        command,
        program: program.to_string_lossy().to_string(),
        enabled,
        missing,
        impact: Impact::None,
        measured: false,
        impact_ms: 0,
        windows: false,
    }
}

fn run_entries(out: &mut Vec<Entry>) {
    for (hive, wow) in [(Hive::Hkcu, false), (Hive::Hklm, false), (Hive::Hklm, true)] {
        for once in [false, true] {
            let Some(k) = Key::open(hive.hkey(), Source::run_key(wow, once), false) else { continue };
            for (value, ty, data) in k.values() {
                if ty != 1 && ty != 2 {
                    continue; // REG_SZ / REG_EXPAND_SZ only
                }
                let command = reg_text(&data);
                if command.trim().is_empty() {
                    continue;
                }
                let source = Source::Run { hive, wow, once, value: value.clone() };
                let enabled = match source.approved() {
                    Some((h, sub, n)) => approved_enabled(approved_value(h, sub, &n).as_deref()),
                    None => true,
                };
                let program = fileinfo::program_of(&command);
                let mut e = new_entry(source, value, command, program, enabled);
                if once {
                    e.can_toggle = false;
                    e.note = "Runs once at the next sign-in";
                }
                out.push(e);
            }
        }
    }
}

fn folder_entries(out: &mut Vec<Entry>) {
    for common in [false, true] {
        let Some(dir) = startup_folder(common) else { continue };
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for f in rd.flatten() {
            let path = f.path();
            let file = f.file_name().to_string_lossy().to_string();
            if file.eq_ignore_ascii_case("desktop.ini") || path.is_dir() {
                continue;
            }
            let (command, program) = if file.to_lowercase().ends_with(".lnk") {
                match fileinfo::resolve_lnk(&path) {
                    Some((t, a)) if !t.is_empty() => {
                        let cmd = if a.is_empty() { format!("\"{t}\"") } else { format!("\"{t}\" {a}") };
                        (cmd, PathBuf::from(t))
                    }
                    _ => (path.display().to_string(), path.clone()),
                }
            } else {
                (path.display().to_string(), path.clone())
            };
            let source = Source::Folder { common, file: file.clone() };
            let (h, sub, n) = source.approved().unwrap();
            let enabled = approved_enabled(approved_value(h, sub, &n).as_deref());
            let stem = Path::new(&file).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(file);
            out.push(new_entry(source, stem, command, program, enabled));
        }
    }
}

fn task_entries(out: &mut Vec<Entry>, include_windows: bool) {
    let Ok(list) = tasks::list(include_windows) else { return };
    for t in list {
        let command = if t.exe.is_empty() {
            String::new()
        } else if t.args.is_empty() {
            format!("\"{}\"", t.exe)
        } else {
            format!("\"{}\" {}", t.exe, t.args)
        };
        let program = if t.exe.is_empty() { PathBuf::new() } else { fileinfo::program_of(&command) };
        let mut e = new_entry(Source::Task { path: t.path.clone() }, t.name.clone(), command, program, t.enabled);
        e.windows = t.windows;
        if e.publisher.is_empty() && !t.author.contains('\\') && !t.author.starts_with('$') {
            e.publisher = t.author.clone();
        }
        e.note = if t.boot { "Scheduled task, at startup" } else { "Scheduled task, at sign-in" };
        out.push(e);
    }
}

fn service_entries(out: &mut Vec<Entry>) {
    for s in svc::list() {
        let mut e = new_entry(Source::Service { name: s.name.clone() }, s.display.clone(), s.command.clone(), PathBuf::from(&s.program), true);
        e.name = s.display;
        e.publisher = s.publisher;
        e.can_toggle = false; // "Set to Manual" instead
        e.can_delete = false;
        e.note = if s.delayed { "Service, automatic (delayed start)" } else { "Service, automatic" };
        out.push(e);
    }
}

fn packaged_entries(out: &mut Vec<Entry>) {
    for t in packaged::list() {
        let program = PathBuf::from(&t.exe);
        let mut e = new_entry(Source::Packaged { family: t.family.clone(), task: t.task_id.clone() }, t.name.clone(), t.exe.clone(), program, t.enabled());
        e.name = t.name.clone();
        if !t.publisher.is_empty() {
            e.publisher = t.publisher.clone();
        }
        e.can_delete = false;
        e.can_toggle = t.user_can_toggle();
        e.note = if t.user_can_toggle() { "Store app" } else { "Store app, set by policy" };
        out.push(e);
    }
}

/// Fill in impact levels from the boot log, else estimate from the program size.
pub fn rate(entries: &mut [Entry], boot: &BootInfo) {
    for e in entries.iter_mut() {
        if !e.enabled {
            e.impact = Impact::None;
            continue;
        }
        let measured = match &e.source {
            Source::Service { name } => boot.services.get(&name.to_lowercase()).copied(),
            _ => Path::new(&e.program).file_name().and_then(|f| boot.apps.get(&f.to_string_lossy().to_lowercase()).copied()),
        };
        if let Some(ms) = measured {
            e.impact = Impact::from_ms(ms);
            e.measured = true;
            e.impact_ms = ms;
        } else if e.program.is_empty() || e.missing {
            e.impact = Impact::Unknown;
        } else {
            e.impact = Impact::estimate(file_size(Path::new(&e.program)));
        }
    }
}

/// Collect every startup entry (worker thread with COM; a second or two).
pub fn collect(include_windows_tasks: bool, boot: &BootInfo) -> Vec<Entry> {
    let mut out = Vec::new();
    run_entries(&mut out);
    folder_entries(&mut out);
    task_entries(&mut out, include_windows_tasks);
    service_entries(&mut out);
    packaged_entries(&mut out);
    let mut seen = HashSet::new();
    out.retain(|e| seen.insert(e.id()));
    rate(&mut out, boot);
    out.sort_by(|a, b| b.enabled.cmp(&a.enabled).then(b.impact.cmp(&a.impact)).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// The StartupApproved bytes for "disabled now".
pub fn disabled_now() -> Vec<u8> {
    approved_bytes(false, filetime_now())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approved_flags_like_task_manager() {
        assert!(approved_enabled(None));
        assert!(approved_enabled(Some(&[2, 0, 0, 0])));
        assert!(approved_enabled(Some(&[6, 0, 0, 0])));
        assert!(!approved_enabled(Some(&[3, 0, 0, 0])));
        assert!(!approved_enabled(Some(&[7, 0, 0, 0])));
        let on = approved_bytes(true, 123);
        assert_eq!(on, vec![2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let off = approved_bytes(false, 0x0102030405060708);
        assert_eq!(off.len(), 12);
        assert_eq!(off[0], 3);
        assert_eq!(&off[4..], &0x0102030405060708u64.to_le_bytes());
    }

    #[test]
    fn approved_slots() {
        let s = Source::Run { hive: Hive::Hklm, wow: true, once: false, value: "X".into() };
        assert_eq!(s.approved(), Some((Hive::Hklm, "Run32", "X".into())));
        let s = Source::Run { hive: Hive::Hkcu, wow: false, once: true, value: "X".into() };
        assert_eq!(s.approved(), None);
        let s = Source::Folder { common: true, file: "a.lnk".into() };
        assert_eq!(s.approved(), Some((Hive::Hklm, "StartupFolder", "a.lnk".into())));
        assert!(s.needs_admin());
    }

    #[test]
    fn impact_levels() {
        assert_eq!(Impact::from_ms(1500), Impact::High);
        assert_eq!(Impact::from_ms(500), Impact::Medium);
        assert_eq!(Impact::from_ms(10), Impact::Low);
        assert_eq!(Impact::estimate(100 << 20), Impact::High);
        assert_eq!(Impact::estimate(1 << 20), Impact::Low);
    }

    #[test]
    fn collect_reads_without_changing() {
        let co = crate::util::com_init();
        let boot = crate::boot::read();
        let list = collect(false, &boot);
        for e in &list {
            assert!(!e.windows);
            assert!(!e.id().is_empty());
        }
        if co {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }

    /// Read-only listing for eyeballing: `cargo test -p kinora-startup dump -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn dump() {
        let co = crate::util::com_init();
        let boot = crate::boot::read();
        println!("boot {:?} readable {} ms {:?}", crate::util::fmt_local(boot.boot_time), boot.log_readable, boot.boot_ms);
        for e in collect(false, &boot) {
            println!("{:<40} | {:<28} | {:?} {} | {:?} m={} | {}", e.name, e.publisher, e.source.kind(), e.enabled, e.impact, e.measured, e.program);
        }
        let mut s = crate::procs::Sampler::new(true);
        s.sample();
        std::thread::sleep(std::time::Duration::from_millis(1000));
        let mut snap = s.sample();
        snap.apps.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
        println!("cpu {:.1} gpu {}", snap.cpu_total, snap.gpu);
        for a in snap.apps.iter().take(12) {
            println!("{:<34} {:>5.1}% {:>10} {:>5.1} {:?} n={}", a.name, a.cpu, crate::util::fmt_size(a.ram), a.gpu, a.lock, a.procs.len());
        }
        if co {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}
