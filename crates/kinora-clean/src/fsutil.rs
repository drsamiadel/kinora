//! Safe file-system helpers shared by every cleaner part (port of FluidWinPlus `fsutil.cpp`).
//!
//! Rules every function here follows:
//! * **Never follow a reparse point** (junction, symlink, mount point, cloud placeholder dir):
//!   walkers skip them; [`delete_tree`] only unlinks them, the target is never touched.
//! * **Never leave the root** that was asked for and never work on a drive root.
//! * Files in use are skipped (deletion simply fails), never forced.
//!
//! Everything is callable from any thread and never touches settings or windows, so it also
//! runs in the elevated helper (`kinora.exe --clean-admin`).

use std::ffi::{OsStr, OsString};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::*;

/// Cancellation flag shared with a worker.
pub type Cancel = AtomicBool;

/// Is the (optional) cancel flag set?
pub fn cancelled(c: Option<&Cancel>) -> bool {
    c.map(|c| c.load(Ordering::Relaxed)).unwrap_or(false)
}

/// Bytes/files measured or freed by one category.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Bytes measured (dry run) or freed.
    pub bytes: u64,
    /// Files measured or deleted.
    pub files: u64,
    /// A root could not be listed (needs administrator).
    pub denied: bool,
    /// Size can't be known before running (DISM, pnpm prune).
    pub unknown: bool,
}

// ---- paths -------------------------------------------------------------------------------------

/// NUL-terminated UTF-16 of a path, with the `\\?\` prefix for long paths.
pub fn wpath(p: &Path) -> Vec<u16> {
    let s: Vec<u16> = p.as_os_str().encode_wide().collect();
    let mut v = Vec::with_capacity(s.len() + 6);
    let unc = s.len() >= 2 && s[0] == b'\\' as u16 && s[1] == b'\\' as u16;
    if s.len() >= 240 && !unc {
        v.extend("\\\\?\\".encode_utf16());
    }
    v.extend(s);
    v.push(0);
    v
}

/// NUL-terminated UTF-16 (no long-path prefix).
pub fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Lower-case string form of a path (for comparisons only).
pub fn lower(p: &Path) -> String {
    p.to_string_lossy().to_lowercase()
}

/// Lower-case path with `/` turned into `\` and a trailing `\`, for substring rules.
pub fn lower_slash(p: &Path) -> String {
    let mut s = lower(p).replace('/', "\\");
    if !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

/// `C:\`, `D:\` … (also `C:`) — a drive root, never cleaned.
pub fn is_drive_root(p: &Path) -> bool {
    let s = p.to_string_lossy();
    let t = s.trim_end_matches(['\\', '/']);
    t.len() <= 2
}

/// Remove trailing separators (but keep `C:\`).
pub fn trim_sep(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let mut t = s.trim_end_matches(['\\', '/']).to_string();
    if t.len() == 2 && t.ends_with(':') {
        t.push('\\');
    }
    PathBuf::from(t)
}

fn env_path(name: &str) -> PathBuf {
    std::env::var_os(name).map(PathBuf::from).unwrap_or_default()
}

fn known(id: &windows::core::GUID, fallback_env: Option<&str>) -> PathBuf {
    unsafe {
        if let Ok(p) = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) {
            let s = pwstr_to_os(p);
            CoTaskMemFree(Some(p.0 as *const _));
            if !s.is_empty() {
                return PathBuf::from(s);
            }
        }
    }
    fallback_env.map(env_path).unwrap_or_default()
}

unsafe fn pwstr_to_os(p: PWSTR) -> OsString {
    if p.0.is_null() {
        return OsString::new();
    }
    let mut n = 0;
    while unsafe { *p.0.add(n) } != 0 {
        n += 1;
    }
    OsString::from_wide(unsafe { std::slice::from_raw_parts(p.0, n) })
}

/// `%LOCALAPPDATA%`
pub fn local_app_data() -> PathBuf {
    known(&FOLDERID_LocalAppData, Some("LOCALAPPDATA"))
}
/// `%APPDATA%`
pub fn roaming_app_data() -> PathBuf {
    known(&FOLDERID_RoamingAppData, Some("APPDATA"))
}
/// `%USERPROFILE%\AppData\LocalLow`
pub fn local_low() -> PathBuf {
    known(&FOLDERID_LocalAppDataLow, None)
}
/// `%ProgramData%`
pub fn program_data() -> PathBuf {
    known(&FOLDERID_ProgramData, Some("ProgramData"))
}
/// `%USERPROFILE%`
pub fn user_profile() -> PathBuf {
    known(&FOLDERID_Profile, Some("USERPROFILE"))
}
/// The user's Downloads folder (follows relocation).
pub fn downloads_dir() -> PathBuf {
    known(&FOLDERID_Downloads, None)
}
/// `C:\Windows`
pub fn windows_dir() -> PathBuf {
    let p = env_path("SystemRoot");
    if p.as_os_str().is_empty() {
        PathBuf::from("C:\\Windows")
    } else {
        p
    }
}
/// The system drive root (`C:\`).
pub fn system_drive() -> PathBuf {
    let w = windows_dir();
    let s = w.to_string_lossy();
    PathBuf::from(format!("{}\\", &s[..2.min(s.len())]))
}
/// The user's temp folder (no trailing separator).
pub fn temp_dir() -> PathBuf {
    trim_sep(&std::env::temp_dir())
}

/// Fixed drives (`C:\`, `D:\` …).
pub fn fixed_drives() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let mask = unsafe { GetLogicalDrives() };
    for i in 2..26u32 {
        if mask & (1 << i) != 0 {
            let root = format!("{}:\\", (b'A' + i as u8) as char);
            let w = wide(&root);
            if unsafe { GetDriveTypeW(PCWSTR(w.as_ptr())) } == 3 {
                // DRIVE_FIXED
                v.push(PathBuf::from(root));
            }
        }
    }
    v
}

/// (free, total) bytes of a volume.
pub fn disk_space(root: &Path) -> (u64, u64) {
    let w = wide(root);
    let (mut free, mut total) = (0u64, 0u64);
    unsafe {
        let _ = GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), None, Some(&mut total), Some(&mut free));
    }
    (free, total)
}

/// Free bytes of a volume.
pub fn free_space(root: &Path) -> u64 {
    disk_space(root).0
}

/// `1.2 GB`, `350 MB`, `12 KB`, `3 B`.
pub fn fmt_size(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / 1073741824.0)
    } else if b >= 1 << 20 {
        format!("{:.0} MB", b as f64 / 1048576.0)
    } else if b >= 1024 {
        format!("{:.0} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}

/// FILETIME (100 ns since 1601) of now.
pub fn now_ft() -> u64 {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    116_444_736_000_000_000 + (d.as_nanos() / 100) as u64
}
/// Hours since a FILETIME.
pub fn age_hours(ft: u64) -> f64 {
    let n = now_ft();
    if n > ft {
        (n - ft) as f64 / 36e9
    } else {
        0.0
    }
}
/// FILETIME → local short date (`yyyy-mm-dd`), empty for 0.
pub fn fmt_date(ft: u64) -> String {
    if ft == 0 {
        return String::new();
    }
    let unix = (ft.saturating_sub(116_444_736_000_000_000) / 10_000_000) as i64;
    let days = unix.div_euclid(86400);
    // civil-from-days (UTC; good enough for a "modified" hint)
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

// ---- directory listing -------------------------------------------------------------------------

/// One directory entry from [`list`].
#[derive(Clone, Debug)]
pub struct Entry {
    /// File name.
    pub name: OsString,
    /// `FILE_ATTRIBUTE_*` bits.
    pub attr: u32,
    /// Logical size (0 for directories).
    pub size: u64,
    /// Last write time (FILETIME).
    pub write: u64,
    /// Creation time (FILETIME).
    pub create: u64,
}

/// `FILE_ATTRIBUTE_READONLY`
pub const A_READONLY: u32 = 0x1;
/// `FILE_ATTRIBUTE_SYSTEM`
pub const A_SYSTEM: u32 = 0x4;
/// `FILE_ATTRIBUTE_DIRECTORY`
pub const A_DIR: u32 = 0x10;
/// `FILE_ATTRIBUTE_REPARSE_POINT`
pub const A_REPARSE: u32 = 0x400;

impl Entry {
    /// Directory (possibly a reparse point — check [`Entry::is_reparse`]).
    pub fn is_dir(&self) -> bool {
        self.attr & A_DIR != 0
    }
    /// Junction / symlink / mount point / other reparse point: never followed.
    pub fn is_reparse(&self) -> bool {
        self.attr & A_REPARSE != 0
    }
    /// Lower-case name.
    pub fn lname(&self) -> String {
        self.name.to_string_lossy().to_lowercase()
    }
    /// Newer of write / creation time (a copied-in file keeps its old write time).
    pub fn newest(&self) -> u64 {
        self.write.max(self.create)
    }
}

/// Iterator over a directory (FindFirstFileEx, basic info, large fetch). `.` / `..` skipped.
pub struct FindIter {
    h: HANDLE,
    first: Option<WIN32_FIND_DATAW>,
}

fn ft(f: &windows::Win32::Foundation::FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

fn entry(fd: &WIN32_FIND_DATAW) -> Option<Entry> {
    let n = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
    let name = &fd.cFileName[..n];
    if name == [b'.' as u16] || name == [b'.' as u16, b'.' as u16] {
        return None;
    }
    let attr = fd.dwFileAttributes;
    Some(Entry {
        name: OsString::from_wide(name),
        attr,
        size: if attr & A_DIR != 0 { 0 } else { ((fd.nFileSizeHigh as u64) << 32) | fd.nFileSizeLow as u64 },
        write: ft(&fd.ftLastWriteTime),
        create: ft(&fd.ftCreationTime),
    })
}

impl Iterator for FindIter {
    type Item = Entry;
    fn next(&mut self) -> Option<Entry> {
        if let Some(fd) = self.first.take() {
            if let Some(e) = entry(&fd) {
                return Some(e);
            }
        }
        loop {
            let mut fd = WIN32_FIND_DATAW::default();
            if unsafe { FindNextFileW(self.h, &mut fd) }.is_err() {
                return None;
            }
            if let Some(e) = entry(&fd) {
                return Some(e);
            }
        }
    }
}

impl Drop for FindIter {
    fn drop(&mut self) {
        unsafe {
            let _ = FindClose(self.h);
        }
    }
}

/// Why a directory could not be listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListError {
    /// The directory exists but holds nothing (FindFirstFile: file not found).
    Empty,
    /// Missing, access denied…
    Failed,
}

/// List a directory without following anything.
pub fn list(dir: &Path) -> Result<FindIter, ListError> {
    let pat = wpath(&dir.join("*"));
    let mut fd = WIN32_FIND_DATAW::default();
    match unsafe {
        FindFirstFileExW(
            PCWSTR(pat.as_ptr()),
            FindExInfoBasic,
            &mut fd as *mut _ as *mut core::ffi::c_void,
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    } {
        Ok(h) => Ok(FindIter { h, first: Some(fd) }),
        Err(e) if e.code() == ERROR_FILE_NOT_FOUND.to_hresult() => Err(ListError::Empty),
        Err(_) => Err(ListError::Failed),
    }
}

/// `FILE_ATTRIBUTE_*` of a path, `None` if missing / unreadable.
pub fn attributes(p: &Path) -> Option<u32> {
    let w = wpath(p);
    let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    (a != INVALID_FILE_ATTRIBUTES).then_some(a)
}
/// Exists (file or folder, link or not).
pub fn exists(p: &Path) -> bool {
    attributes(p).is_some()
}
/// Is a real directory (not a reparse point)?
pub fn is_real_dir(p: &Path) -> bool {
    attributes(p).map(|a| a & A_DIR != 0 && a & A_REPARSE == 0).unwrap_or(false)
}
/// Is a directory (links included)?
pub fn is_dir(p: &Path) -> bool {
    attributes(p).map(|a| a & A_DIR != 0).unwrap_or(false)
}

/// Size, attributes and write time of one file.
pub fn file_info(p: &Path) -> Option<(u64, u32, u64)> {
    let w = wpath(p);
    let mut fa = WIN32_FILE_ATTRIBUTE_DATA::default();
    unsafe { GetFileAttributesExW(PCWSTR(w.as_ptr()), GetFileExInfoStandard, &mut fa as *mut _ as *mut _) }.ok()?;
    Some((((fa.nFileSizeHigh as u64) << 32) | fa.nFileSizeLow as u64, fa.dwFileAttributes, ft(&fa.ftLastWriteTime)))
}

/// Size on disk (compressed / sparse aware), used for WSL disks.
pub fn disk_size(p: &Path) -> u64 {
    let w = wpath(p);
    let mut hi = 0u32;
    let lo = unsafe { GetCompressedFileSizeW(PCWSTR(w.as_ptr()), Some(&mut hi)) };
    if lo == u32::MAX && hi == 0 {
        return file_info(p).map(|i| i.0).unwrap_or(0);
    }
    ((hi as u64) << 32) | lo as u64
}

// ---- logging (cleaner.log) ---------------------------------------------------------------------

static LOG_BUF: Mutex<String> = Mutex::new(String::new());

/// Path of the cleanup log (`<data dir>\cleaner.log`).
pub fn log_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("cleaner.log")
}

/// Append a time-stamped line to the cleanup log (buffered; [`log_flush`] writes it).
pub fn log_line(s: impl AsRef<str>) {
    if cfg!(test) {
        return;
    }
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}\r\n",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond,
        s.as_ref()
    );
    let flush = {
        let mut b = LOG_BUF.lock();
        b.push_str(&line);
        b.len() > 64 * 1024
    };
    if flush {
        log_flush();
    }
}

/// Write buffered log lines (rotates at 8 MB to `cleaner.old.log`).
pub fn log_flush() {
    use std::io::Write;
    let text = std::mem::take(&mut *LOG_BUF.lock());
    if text.is_empty() {
        return;
    }
    let path = log_path();
    if std::fs::metadata(&path).map(|m| m.len() > 8 << 20).unwrap_or(false) {
        let _ = std::fs::rename(&path, path.with_file_name("cleaner.old.log"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(text.as_bytes());
    }
}

// ---- cleaning ------------------------------------------------------------------------------------

/// State of one category run.
pub struct Ctx<'a> {
    /// Measure only.
    pub dry: bool,
    /// Cancel flag.
    pub cancel: Option<&'a Cancel>,
    /// Result.
    pub st: Stats,
    /// "Old downloads" age in days.
    pub download_days: u32,
}

impl<'a> Ctx<'a> {
    /// New context.
    pub fn new(dry: bool, cancel: Option<&'a Cancel>) -> Self {
        Ctx { dry, cancel, st: Stats::default(), download_days: 60 }
    }
    /// Cancel requested?
    pub fn cancelled(&self) -> bool {
        cancelled(self.cancel)
    }
}

/// Options for [`clean_dir`].
#[derive(Clone, Debug)]
pub struct DirOpts {
    /// Only files at least this old (newer of write/creation time).
    pub min_age_hours: f64,
    /// Descend into subfolders.
    pub recurse: bool,
    /// Remove subfolders left empty (only when old enough).
    pub remove_empty_dirs: bool,
    /// File name patterns (`*.log`); empty = every file.
    pub patterns: Vec<&'static str>,
    /// Files matching these ignore `min_age_hours`.
    pub any_age_patterns: Vec<&'static str>,
}

impl Default for DirOpts {
    fn default() -> Self {
        DirOpts { min_age_hours: 0.0, recurse: true, remove_empty_dirs: true, patterns: vec![], any_age_patterns: vec![] }
    }
}

/// Case-insensitive `*` / `?` wildcard match.
pub fn wildcard(name: &str, pat: &str) -> bool {
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let p: Vec<char> = pat.to_lowercase().chars().collect();
    let (mut i, mut j, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while i < n.len() {
        if j < p.len() && (p[j] == '?' || p[j] == n[i]) {
            i += 1;
            j += 1;
        } else if j < p.len() && p[j] == '*' {
            star = Some(j);
            mark = i;
            j += 1;
        } else if let Some(s) = star {
            j = s + 1;
            mark += 1;
            i = mark;
        } else {
            return false;
        }
    }
    while j < p.len() && p[j] == '*' {
        j += 1;
    }
    j == p.len()
}

fn match_any(name: &str, pats: &[&str]) -> bool {
    pats.iter().any(|p| wildcard(name, p))
}

/// Delete a single file (clears read-only first). False if in use / denied.
pub fn remove_file(p: &Path, attr: u32) -> bool {
    let w = wpath(p);
    unsafe {
        if attr & A_READONLY != 0 {
            let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attr & !A_READONLY));
        }
        if DeleteFileW(PCWSTR(w.as_ptr())).is_ok() {
            return true;
        }
        if attr & A_READONLY != 0 {
            let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attr));
        }
    }
    false
}

fn remove_dir(p: &Path) -> bool {
    let w = wpath(p);
    unsafe { RemoveDirectoryW(PCWSTR(w.as_ptr())) }.is_ok()
}

fn inside(path: &Path, root: &Path) -> bool {
    let (p, r) = (lower_slash(path), lower_slash(root));
    p.len() > r.len() && p.starts_with(&r)
}

fn walk_clean(c: &mut Ctx, root: &Path, dir: &Path, o: &DirOpts, depth: u32, listed: &mut bool) {
    if depth > 64 || c.cancelled() {
        return;
    }
    let it = match list(dir) {
        Ok(it) => it,
        Err(e) => {
            if depth == 0 {
                *listed = e == ListError::Empty;
            }
            return;
        }
    };
    if depth == 0 {
        *listed = true;
    }
    for e in it {
        if c.cancelled() {
            break;
        }
        if e.is_reparse() {
            continue; // never follow / touch links
        }
        let path = dir.join(&e.name);
        if !inside(&path, root) {
            continue;
        }
        if e.is_dir() {
            if !o.recurse {
                continue;
            }
            walk_clean(c, root, &path, o, depth + 1, listed);
            if !c.dry && o.remove_empty_dirs && age_hours(e.newest()) >= o.min_age_hours {
                remove_dir(&path); // only succeeds when empty
            }
            continue;
        }
        let name = e.name.to_string_lossy();
        let any_age = !o.any_age_patterns.is_empty() && match_any(&name, &o.any_age_patterns);
        if !any_age && !o.patterns.is_empty() && !match_any(&name, &o.patterns) {
            continue;
        }
        if !any_age && o.min_age_hours > 0.0 && age_hours(e.newest()) < o.min_age_hours {
            continue;
        }
        if c.dry {
            c.st.bytes += e.size;
            c.st.files += 1;
            continue;
        }
        if remove_file(&path, e.attr) {
            c.st.bytes += e.size;
            c.st.files += 1;
            log_line(format!("deleted {}", path.display()));
        }
    }
}

/// Delete (or, when `c.dry`, measure) files under `root`. Never follows or touches reparse
/// points, never leaves `root`, never works on a drive root or a linked root, skips files in
/// use. Returns false when `root` exists but could not be listed (sets `st.denied`).
pub fn clean_dir(c: &mut Ctx, root: &Path, o: &DirOpts) -> bool {
    let root = trim_sep(root);
    if is_drive_root(&root) || root.as_os_str().len() < 4 {
        return false;
    }
    let Some(a) = attributes(&root) else { return true };
    if a & A_DIR == 0 || a & A_REPARSE != 0 {
        return true; // never follow a linked root
    }
    let mut listed = false;
    walk_clean(c, &root, &root, o, 0, &mut listed);
    if !listed {
        c.st.denied = true;
    }
    listed
}

/// [`clean_dir`] with default options.
pub fn clean_dir_all(c: &mut Ctx, root: &Path) -> bool {
    clean_dir(c, root, &DirOpts::default())
}

/// Delete (or measure) one file; folders and links are ignored.
pub fn clean_file(c: &mut Ctx, path: &Path) {
    let Some((size, attr, _)) = file_info(path) else {
        if std::io::Error::last_os_error().raw_os_error() == Some(5) {
            c.st.denied = true;
        }
        return;
    };
    if attr & (A_DIR | A_REPARSE) != 0 {
        return;
    }
    if c.dry {
        c.st.bytes += size;
        c.st.files += 1;
        return;
    }
    if remove_file(path, attr) {
        c.st.bytes += size;
        c.st.files += 1;
        log_line(format!("deleted {}", path.display()));
    }
}

/// Size of a tree without following reparse points: (bytes, files, newest write time).
pub fn tree_size(root: &Path, cancel: Option<&Cancel>) -> (u64, u64, u64) {
    let (mut total, mut count, mut newest) = (0u64, 0u64, 0u64);
    if attributes(root).map(|a| a & A_REPARSE != 0).unwrap_or(true) {
        return (0, 0, 0);
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancelled(cancel) {
            break;
        }
        let Ok(it) = list(&dir) else { continue };
        for e in it {
            newest = newest.max(e.write);
            if e.is_reparse() {
                continue;
            }
            if e.is_dir() {
                stack.push(dir.join(&e.name));
                continue;
            }
            total += e.size;
            count += 1;
        }
    }
    (total, count, newest)
}

fn del_tree(dir: &Path, st: &mut Stats, cancel: Option<&Cancel>, depth: u32) -> bool {
    if depth > 128 {
        return false;
    }
    let mut ok = true;
    if let Ok(it) = list(dir) {
        for e in it {
            if cancelled(cancel) {
                ok = false;
                break;
            }
            let p = dir.join(&e.name);
            if e.is_reparse() {
                // unlink the junction / symlink itself; its target is never touched
                let r = if e.is_dir() { remove_dir(&p) } else { remove_file(&p, e.attr) };
                ok &= r;
                continue;
            }
            if e.is_dir() {
                if !del_tree(&p, st, cancel, depth + 1) {
                    ok = false;
                }
                continue;
            }
            if remove_file(&p, e.attr) {
                st.bytes += e.size;
                st.files += 1;
            } else {
                ok = false;
            }
        }
    }
    let w = wpath(dir);
    unsafe {
        let a = GetFileAttributesW(PCWSTR(w.as_ptr()));
        if a != INVALID_FILE_ATTRIBUTES && a & A_READONLY != 0 {
            let _ = SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(a & !A_READONLY));
        }
    }
    if !remove_dir(dir) {
        ok = false;
    }
    ok
}

/// Permanently delete a whole tree. Links inside are unlinked, never followed; a linked root
/// is only unlinked. Refuses drive roots and [`crate::safety::protected`] paths.
pub fn delete_tree(root: &Path, st: &mut Stats, cancel: Option<&Cancel>) -> bool {
    let root = trim_sep(root);
    if is_drive_root(&root) || crate::safety::protected(&root).is_some() {
        log_line(format!("refused to delete protected folder {}", root.display()));
        return false;
    }
    let Some(a) = attributes(&root) else { return true };
    if a & A_REPARSE != 0 {
        return remove_dir(&root);
    }
    let ok = del_tree(&root, st, cancel, 0);
    log_line(format!("{} {}", if ok { "deleted folder" } else { "partly deleted folder" }, root.display()));
    ok
}

/// Rename test: false if anything inside the folder is in use.
pub fn folder_free(dir: &Path) -> bool {
    let mut tmp = dir.as_os_str().to_owned();
    tmp.push(".kinora-check");
    let (a, b) = (wpath(dir), wpath(Path::new(&tmp)));
    unsafe {
        if MoveFileExW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr()), MOVE_FILE_FLAGS(0)).is_err() {
            return false;
        }
        if MoveFileExW(PCWSTR(b.as_ptr()), PCWSTR(a.as_ptr()), MOVE_FILE_FLAGS(0)).is_err() {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = MoveFileExW(PCWSTR(b.as_ptr()), PCWSTR(a.as_ptr()), MOVE_FILE_FLAGS(0));
        }
    }
    true
}

/// Move paths to the Recycle Bin (silent, no UI). True when everything went.
pub fn recycle(paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return true;
    }
    let mut list: Vec<u16> = Vec::new();
    for p in paths {
        list.extend(p.as_os_str().encode_wide());
        list.push(0);
    }
    list.push(0);
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(list.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT | FOF_NOERRORUI | FOF_WANTNUKEWARNING).0 as u16,
        ..Default::default()
    };
    let r = unsafe { SHFileOperationW(&mut op) };
    for p in paths {
        log_line(format!("recycled {}", p.display()));
    }
    r == 0 && !op.fAnyOperationsAborted.as_bool()
}

/// Show a file or folder selected in Explorer.
pub fn reveal(path: &Path) {
    let args = format!("/select,\"{}\"", path.display());
    kinora_shell_core::util::open("explorer.exe", &args, false);
}

/// Child path from a parent and an `OsStr` name (convenience for tests and walkers).
pub fn child(dir: &Path, name: &OsStr) -> PathBuf {
    dir.join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcard_matches() {
        assert!(wildcard("thumbcache_256.db", "thumbcache_*.db"));
        assert!(wildcard("A.ETL", "*.etl"));
        assert!(wildcard("x.etl.001", "*.etl.*"));
        assert!(!wildcard("x.etlx", "*.etl"));
        assert!(wildcard("weston-1.log", "weston*.log"));
        assert!(wildcard("ab", "a?"));
        assert!(!wildcard("abc", "a?"));
    }

    #[test]
    fn drive_roots() {
        assert!(is_drive_root(Path::new("C:\\")));
        assert!(is_drive_root(Path::new("C:")));
        assert!(!is_drive_root(Path::new("C:\\Temp")));
        assert_eq!(trim_sep(Path::new("C:\\")), PathBuf::from("C:\\"));
        assert_eq!(trim_sep(Path::new("C:\\a\\b\\\\")), PathBuf::from("C:\\a\\b"));
    }

    #[test]
    fn sizes_and_dates() {
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(2048), "2 KB");
        assert_eq!(fmt_size(5 << 20), "5 MB");
        assert_eq!(fmt_size(3 << 30), "3.0 GB");
        // 2024-01-01 00:00:00 UTC
        let ft = 116_444_736_000_000_000u64 + 1_704_067_200u64 * 10_000_000;
        assert_eq!(fmt_date(ft), "2024-01-01");
    }
}
