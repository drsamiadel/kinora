//! "Big items": WSL disks, AI-tool worktrees (Codex), the Antigravity backup, the hibernation
//! file, Docker, empty files in drive roots and the duplicate finder. Everything here needs an
//! explicit, confirmed click and is never part of a scheduled run.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sha2::{Digest, Sha256};
use windows::Win32::System::Registry::HKEY_CURRENT_USER;

use crate::admin;
use crate::fsutil::*;
use crate::proc;
use kinora_shell_core::{tr, trf};

/// Kind of a [`BigItem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BigKind {
    /// WSL ext4.vhdx (compact).
    Wsl,
    /// AI-tool folder (delete).
    Ai,
    /// hiberfil.sys (powercfg /h off).
    Hiber,
    /// Docker (system prune).
    Docker,
    /// Empty files in a drive root (delete).
    Empty,
}

/// One big item.
#[derive(Clone, Debug)]
pub struct BigItem {
    /// Kind.
    pub kind: BigKind,
    /// Title (already translated).
    pub title: String,
    /// Detail line.
    pub detail: String,
    /// Main path.
    pub path: PathBuf,
    /// WSL distro name.
    pub extra: String,
    /// Size.
    pub bytes: u64,
    /// Last modified (FILETIME).
    pub modified: u64,
    /// Files (empty files).
    pub files: Vec<PathBuf>,
    /// Action done.
    pub done: bool,
    /// Result text.
    pub status: String,
}

impl BigItem {
    fn new(kind: BigKind) -> Self {
        BigItem { kind, title: String::new(), detail: String::new(), path: PathBuf::new(), extra: String::new(), bytes: 0, modified: 0, files: vec![], done: false, status: String::new() }
    }
    /// English action label.
    pub fn action(&self) -> &'static str {
        match self.kind {
            BigKind::Wsl => "Compact disk",
            BigKind::Hiber => "Turn off",
            BigKind::Docker => "Prune",
            BigKind::Ai | BigKind::Empty => "Delete",
        }
    }
}

/// Duplicate group (same size + SHA-256).
#[derive(Clone, Debug)]
pub struct DupGroup {
    /// File size.
    pub size: u64,
    /// The identical files.
    pub files: Vec<PathBuf>,
}

impl DupGroup {
    /// Bytes wasted by the extra copies.
    pub fn wasted(&self) -> u64 {
        self.size * (self.files.len() as u64).saturating_sub(1)
    }
    /// "name (N copies)".
    pub fn title(&self) -> String {
        let name = self.files.first().and_then(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        trf!("%ls (%d copies)", name, self.files.len())
    }
    /// Index of the copy to keep when "all but the newest" are picked: the latest write time
    /// (`mtime`, unknown = oldest), the first one on a tie. `None` for an empty group.
    pub fn newest(&self, mtime: impl Fn(&Path) -> Option<u64>) -> Option<usize> {
        let mut best: Option<(usize, u64)> = None;
        for (i, f) in self.files.iter().enumerate() {
            let t = mtime(f).unwrap_or(0);
            if best.is_none_or(|(_, b)| t > b) {
                best = Some((i, t));
            }
        }
        best.map(|b| b.0)
    }
}

fn strip_prefix(p: String) -> String {
    p.strip_prefix("\\\\?\\").map(str::to_string).unwrap_or(p)
}

fn last_line(s: &str) -> String {
    s.trim_end().lines().last().unwrap_or("").trim().to_string()
}

/// `"1.23GB (45%)"` → bytes.
pub fn parse_docker_size(s: &str) -> u64 {
    let s = s.trim();
    let num: String = s.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let v: f64 = num.parse().unwrap_or(0.0);
    let unit: String = s[num.len()..].chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_lowercase();
    let m = match unit.as_str() {
        "kb" => 1e3,
        "mb" => 1e6,
        "gb" => 1e9,
        "tb" => 1e12,
        _ => 1.0,
    };
    (v * m) as u64
}

fn scan_wsl(cancel: Option<&Cancel>, on: &mut dyn FnMut(BigItem)) {
    let mut disks: BTreeMap<String, (PathBuf, String)> = BTreeMap::new();
    let key = "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss";
    for sub in reg_subkeys(key) {
        let sk = format!("{key}\\{sub}");
        let base = kinora_shell_core::util::reg_string(HKEY_CURRENT_USER, &sk, "BasePath").map(strip_prefix).unwrap_or_default();
        let name = kinora_shell_core::util::reg_string(HKEY_CURRENT_USER, &sk, "DistributionName").unwrap_or_default();
        if base.is_empty() {
            continue;
        }
        let vhd = PathBuf::from(base).join("ext4.vhdx");
        if exists(&vhd) {
            disks.insert(lower(&vhd), (vhd, name));
        }
    }
    let mut glob = |dir: PathBuf, pattern: &str, tail: &str| {
        let Ok(it) = list(&dir) else { return };
        for e in it {
            if !e.is_dir() || e.name.to_string_lossy().starts_with('.') || !wildcard(&e.name.to_string_lossy(), pattern) {
                continue;
            }
            let vhd = dir.join(&e.name).join(tail);
            if exists(&vhd) {
                disks.entry(lower(&vhd)).or_insert((vhd, String::new()));
            }
        }
    };
    glob(local_app_data().join("wsl"), "*", "ext4.vhdx");
    glob(local_app_data().join("Packages"), "*CanonicalGroup*", "LocalState\\ext4.vhdx");
    for (_, (path, distro)) in disks {
        if cancelled(cancel) {
            return;
        }
        let mut it = BigItem::new(BigKind::Wsl);
        it.title = if distro.is_empty() { tr("WSL virtual disk") } else { trf!("WSL disk: %ls", distro) };
        it.bytes = disk_size(&path);
        it.modified = file_info(&path).map(|i| i.2).unwrap_or(0);
        it.detail = path.display().to_string();
        it.path = path;
        it.extra = distro;
        on(it);
    }
}

fn reg_subkeys(key: &str) -> Vec<String> {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Registry::*;
    let mut out = Vec::new();
    unsafe {
        let mut h = HKEY::default();
        let k = wide(key);
        if RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), None, KEY_READ, &mut h).is_err() {
            return out;
        }
        for i in 0.. {
            let mut buf = [0u16; 256];
            let mut n = buf.len() as u32;
            if RegEnumKeyExW(h, i, Some(PWSTR(buf.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
        let _ = RegCloseKey(h);
    }
    out
}

fn scan_ai(cancel: Option<&Cancel>, on: &mut dyn FnMut(BigItem)) {
    let up = user_profile();
    let wt = up.join(".codex\\worktrees");
    if let Ok(it) = list(&wt) {
        for e in it {
            if cancelled(cancel) {
                return;
            }
            if !e.is_dir() || e.is_reparse() || e.name.to_string_lossy().starts_with('.') {
                continue;
            }
            let mut item = BigItem::new(BigKind::Ai);
            item.path = wt.join(&e.name);
            let (b, _, nw) = tree_size(&item.path, cancel);
            item.bytes = b;
            item.modified = nw;
            item.title = trf!("Codex worktree: %ls", e.name.to_string_lossy());
            item.detail = item.path.display().to_string();
            on(item);
        }
    }
    let ag = up.join(".gemini\\antigravity-backup");
    if is_real_dir(&ag) && !cancelled(cancel) {
        let mut item = BigItem::new(BigKind::Ai);
        let (b, _, nw) = tree_size(&ag, cancel);
        item.bytes = b;
        item.modified = nw;
        item.title = tr("Antigravity backup");
        item.detail = ag.display().to_string();
        item.path = ag;
        on(item);
    }
}

/// Path of the hibernation file (`<system drive>\hiberfil.sys`).
pub fn hiber_path() -> PathBuf {
    system_drive().join("hiberfil.sys")
}

/// Size of `hiberfil.sys`, `None` when it doesn't exist. The file can't be opened, but the
/// directory listing of the system drive has its size.
pub fn hiber_file_size() -> Option<u64> {
    let it = list(&system_drive()).ok()?;
    it.into_iter().find(|e| e.lname() == "hiberfil.sys").map(|e| e.size)
}

/// Hibernation state, as far as the disk map needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiberState {
    /// No hibernation file.
    Off,
    /// Reduced file (Fast Startup only, about half the size).
    Reduced,
    /// Full file.
    Full,
}

/// Current hibernation state: no `hiberfil.sys` = off, otherwise the `HiberFileType` power
/// setting (1 = reduced, anything else / missing = full).
pub fn hiber_state() -> HiberState {
    if hiber_file_size().is_none() {
        return HiberState::Off;
    }
    use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
    match kinora_shell_core::util::reg_dword(HKEY_LOCAL_MACHINE, "SYSTEM\\CurrentControlSet\\Control\\Power", "HiberFileType") {
        Some(1) => HiberState::Reduced,
        _ => HiberState::Full,
    }
}

/// What to do with hibernation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiberAction {
    /// `powercfg /h off`: frees all of it, Fast Startup stops working.
    Off,
    /// `powercfg /h /type reduced`: about half the size, keeps Fast Startup.
    Reduced,
    /// `powercfg /h on` + `powercfg /h /type full`.
    Full,
}

/// Program and arguments for an action (run elevated, one UAC prompt).
pub fn hiber_command(a: HiberAction) -> (PathBuf, String) {
    let sys = windows_dir().join("System32");
    let powercfg = sys.join("powercfg.exe");
    match a {
        HiberAction::Off => (powercfg, "/h off".into()),
        HiberAction::Reduced => (powercfg, "/h /type reduced".into()),
        // two commands, one prompt: cmd /c "a && b"
        HiberAction::Full => {
            let p = powercfg.display().to_string();
            (sys.join("cmd.exe"), format!("/d /c \"\"{p}\" /h on && \"{p}\" /h /type full\""))
        }
    }
}

/// Run a hibernation action elevated (worker thread). `Ok` only when powercfg exited with 0;
/// `Err` holds the translated reason ("Cancelled" when the UAC prompt was declined).
pub fn set_hibernation(a: HiberAction) -> Result<(), String> {
    let (exe, args) = hiber_command(a);
    let r = proc::run_elevated(&exe, &args, Duration::from_secs(120));
    log_line(format!("hibernation {a:?} ({} {args}): {r:?}", exe.display()));
    log_flush();
    match r {
        proc::Elevated::Exit(0) => Ok(()),
        proc::Elevated::Declined => Err(tr("Cancelled")),
        _ => Err(tr("Failed")),
    }
}

fn scan_hiber(on: &mut dyn FnMut(BigItem)) {
    let Some(size) = hiber_file_size() else { return };
    let mut item = BigItem::new(BigKind::Hiber);
    item.path = hiber_path();
    item.bytes = size;
    item.title = tr("Hibernation file");
    item.detail = tr("Turning hibernation off also turns off Fast Startup");
    on(item);
}

fn scan_docker(cancel: Option<&Cancel>, on: &mut dyn FnMut(BigItem)) {
    let Some(docker) = proc::which("docker") else { return };
    let info = proc::run(&docker, "info --format {{.ServerVersion}}", Duration::from_secs(15), cancel, None, 4096);
    if !info.ok() {
        return; // engine not running: skip silently
    }
    let df = proc::run(&docker, "system df --format \"{{.Type}}\t{{.Reclaimable}}\"", Duration::from_secs(60), cancel, None, 1 << 16);
    let mut total = 0u64;
    for line in proc::proc_text(&df.out).lines() {
        let Some((ty, rec)) = line.split_once('\t') else { continue };
        if ty.contains("Volume") {
            continue; // prune keeps volumes
        }
        total += parse_docker_size(rec);
    }
    let mut item = BigItem::new(BigKind::Docker);
    item.path = docker;
    item.bytes = total;
    item.title = tr("Docker: unused images, containers and build cache");
    item.detail = tr("docker system prune (volumes are kept)");
    on(item);
}

fn scan_empty(cancel: Option<&Cancel>, on: &mut dyn FnMut(BigItem)) {
    for d in fixed_drives() {
        if cancelled(cancel) {
            return;
        }
        let Ok(it) = list(&d) else { continue };
        let mut item = BigItem::new(BigKind::Empty);
        for e in it {
            if e.attr & (A_DIR | A_REPARSE | A_SYSTEM) != 0 || e.size != 0 {
                continue;
            }
            item.files.push(d.join(&e.name));
        }
        if item.files.is_empty() {
            continue;
        }
        item.title = trf!("Empty files in %ls", d.display());
        let mut names: Vec<String> = item.files.iter().take(6).map(|f| f.file_name().unwrap_or_default().to_string_lossy().into_owned()).collect();
        if item.files.len() > 6 {
            names.push("…".into());
        }
        item.detail = names.join(", ");
        item.path = d;
        on(item);
    }
}

/// Look for big items (streams each one to `on`).
pub fn scan_big_items(cancel: Option<&Cancel>, on: &mut dyn FnMut(BigItem)) {
    scan_wsl(cancel, on);
    if cancelled(cancel) {
        return;
    }
    scan_ai(cancel, on);
    if cancelled(cancel) {
        return;
    }
    scan_hiber(on);
    scan_docker(cancel, on);
    if cancelled(cancel) {
        return;
    }
    scan_empty(cancel, on);
}

/// Perform the item's action (worker thread). Updates `status` / `bytes` / `done`.
pub fn act_big_item(it: &mut BigItem, cancel: Option<&Cancel>) {
    match it.kind {
        BigKind::Wsl => {
            let before = disk_size(&it.path);
            let wsl = windows_dir().join("System32\\wsl.exe");
            proc::run(&wsl, "--shutdown", Duration::from_secs(120), cancel, None, 1 << 16);
            std::thread::sleep(Duration::from_millis(1500));
            if !it.extra.is_empty() {
                let p = proc::run(&wsl, &format!("--manage {} --set-sparse true", proc::quote_arg(&it.extra)), Duration::from_secs(600), cancel, None, 1 << 16);
                log_line(format!("wsl set-sparse {}: {}", it.extra, last_line(&p.text())));
            }
            let compacted = if proc::elevated() {
                admin::compact_vhdx(&it.path).0
            } else {
                proc::run_elevated_self(&format!("--compact-vhdx {}", proc::quote_arg(&it.path.to_string_lossy())), Duration::from_secs(3 * 3600)).ok()
            };
            let after = disk_size(&it.path);
            it.bytes = after;
            it.status = trf!("Was %ls, now %ls", fmt_size(before), fmt_size(after));
            if !compacted && before <= after {
                it.status = tr("Sparse mode set; compaction needs administrator");
            }
            it.done = true;
        }
        BigKind::Ai => {
            if !folder_free(&it.path) {
                it.status = tr("In use, skipped");
                return;
            }
            let mut st = Stats::default();
            let ok = delete_tree(&it.path, &mut st, cancel);
            it.status = if ok { trf!("Deleted %ls", fmt_size(st.bytes)) } else { trf!("Partly deleted (%ls)", fmt_size(st.bytes)) };
            it.done = ok;
        }
        BigKind::Hiber => {
            let r = proc::run_elevated(&windows_dir().join("System32\\powercfg.exe"), "/h off", Duration::from_secs(120));
            it.status = match r {
                proc::Elevated::Exit(0) => tr("Hibernation turned off"),
                proc::Elevated::Declined => tr("Cancelled"),
                _ => tr("Failed"),
            };
            it.done = r.ok();
            log_line(format!("powercfg /h off {}", if r.ok() { "ok" } else { "failed" }));
        }
        BigKind::Docker => {
            let p = proc::run(&it.path, "system prune -f", Duration::from_secs(3600), cancel, None, 1 << 20);
            let last = last_line(&p.text());
            it.status = if p.ok() { last.clone() } else { tr("Failed") };
            it.done = p.ok();
            log_line(format!("docker system prune: {last}"));
        }
        BigKind::Empty => {
            let mut n = 0;
            for f in &it.files {
                let Some((size, attr, _)) = file_info(f) else { continue };
                if size != 0 || attr & (A_DIR | A_REPARSE) != 0 {
                    continue;
                }
                if remove_file(f, attr) {
                    n += 1;
                    log_line(format!("deleted empty file {}", f.display()));
                }
            }
            it.status = trf!("Deleted %d files", n);
            it.done = true;
        }
    }
    log_flush();
}

// ---- duplicates --------------------------------------------------------------------------------

/// Duplicate candidates start at this size.
pub const DUP_MIN: u64 = 50 << 20;
const HEAD: u64 = 4 << 20;

/// SHA-256 of a byte range (`len` 0 = to the end).
pub fn hash_file(path: &Path, offset: u64, len: u64, cancel: Option<&Cancel>) -> Option<[u8; 32]> {
    use std::io::{Seek, SeekFrom};
    use std::os::windows::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x7) // read | write | delete
        .custom_flags(0x0800_0000) // FILE_FLAG_SEQUENTIAL_SCAN
        .open(path)
        .ok()?;
    if offset > 0 {
        f.seek(SeekFrom::Start(offset)).ok()?;
    }
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = if len == 0 { u64::MAX } else { len };
    while left > 0 {
        if cancelled(cancel) {
            return None;
        }
        let want = (buf.len() as u64).min(left) as usize;
        let got = f.read(&mut buf[..want]).ok()?;
        if got == 0 {
            break;
        }
        h.update(&buf[..got]);
        left -= got as u64;
    }
    Some(h.finalize().into())
}

/// Group same-size files by content: first 4 MB, then the full hash (head + tail for files
/// over 4 GB). Streams each group to `on`.
pub fn group_duplicates(by_size: BTreeMap<u64, Vec<PathBuf>>, cancel: Option<&Cancel>, on: &mut dyn FnMut(DupGroup), progress: &mut dyn FnMut(&Path)) {
    for (size, files) in by_size.into_iter().rev() {
        if files.len() < 2 {
            continue;
        }
        if cancelled(cancel) {
            return;
        }
        let mut by_head: HashMap<[u8; 32], Vec<PathBuf>> = HashMap::new();
        for f in files {
            if let Some(h) = hash_file(&f, 0, HEAD, cancel) {
                by_head.entry(h).or_default().push(f);
            }
        }
        for (_, group) in by_head {
            if group.len() < 2 {
                continue;
            }
            progress(&group[0]);
            let mut by_full: HashMap<[u8; 32], Vec<PathBuf>> = HashMap::new();
            for f in group {
                let h = if size <= 4 << 30 { hash_file(&f, 0, 0, cancel) } else { hash_file(&f, size - HEAD, HEAD, cancel) };
                if let Some(h) = h {
                    by_full.entry(h).or_default().push(f);
                }
            }
            for (_, mut same) in by_full {
                if same.len() >= 2 {
                    same.sort();
                    on(DupGroup { size, files: same });
                }
            }
        }
    }
}

/// Walk `roots` (skipping system folders and links) and report duplicate files ≥ 50 MB.
pub fn find_duplicates(roots: &[PathBuf], cancel: Option<&Cancel>, on: &mut dyn FnMut(DupGroup), progress: &mut dyn FnMut(&Path)) {
    const SKIP: &[&str] = &[
        "windows",
        "program files",
        "program files (x86)",
        "$recycle.bin",
        "system volume information",
        "programdata",
        "recovery",
        "$windows.~bt",
        "$windows.~ws",
    ];
    let mut by_size: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    let mut stack: Vec<PathBuf> = roots.to_vec();
    let mut dirs = 0usize;
    while let Some(dir) = stack.pop() {
        if cancelled(cancel) {
            return;
        }
        dirs += 1;
        if dirs.is_multiple_of(500) {
            progress(&dir);
        }
        let Ok(it) = list(&dir) else { continue };
        for e in it {
            if e.is_reparse() {
                continue;
            }
            if e.is_dir() {
                if !SKIP.contains(&e.lname().as_str()) {
                    stack.push(dir.join(&e.name));
                }
                continue;
            }
            if e.size >= DUP_MIN {
                by_size.entry(e.size).or_default().push(dir.join(&e.name));
            }
        }
    }
    group_duplicates(by_size, cancel, on, progress);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_sizes() {
        assert_eq!(parse_docker_size("1.5GB (45%)"), 1_500_000_000);
        assert_eq!(parse_docker_size("0B"), 0);
        assert_eq!(parse_docker_size("12.3MB"), 12_300_000);
    }

    #[test]
    fn duplicate_grouping() {
        let d = crate::test_dir();
        let a = d.path().join("a.bin");
        let b = d.path().join("b.bin");
        let c = d.path().join("c.bin");
        std::fs::write(&a, vec![7u8; 5000]).unwrap();
        std::fs::write(&b, vec![7u8; 5000]).unwrap();
        let mut other = vec![7u8; 5000];
        other[4999] = 8;
        std::fs::write(&c, other).unwrap();
        let mut m = BTreeMap::new();
        m.insert(5000u64, vec![a.clone(), b.clone(), c.clone()]);
        let mut groups = Vec::new();
        group_duplicates(m, None, &mut |g| groups.push(g), &mut |_| {});
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files, vec![a, b]);
        assert_eq!(groups[0].wasted(), 5000);
    }
}
