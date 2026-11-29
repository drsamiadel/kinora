//! Downloads auto-organizer.
//!
//! Each watched folder has a [`FolderRule`] (default: `Downloads`, by type). [`plan`] looks at
//! the files directly in the folder and decides where each goes (`Images\`, `Videos\`, … and/or
//! `YYYY-MM\`, or a chosen target per type) — skipping partial downloads (`.crdownload`,
//! `.part`, `.tmp`, …, and the finished name while its `.part` twin exists), files changed in
//! the last 10 seconds and files open in another program. With "clean files older than N days"
//! it also lists old files for the Recycle Bin. [`apply`] does it (re-checking each file right
//! before moving it), records the run in `data_dir()\organizer-journal.json`, and [`undo_last`]
//! moves everything back.
//!
//! Watching ([`sync_watchers`]): one background thread per folder blocks in
//! `ReadDirectoryChangesW`, collects the names that appeared, waits until the folder is quiet
//! (`files.organizer.quiet` seconds), then organizes only those files. Nothing runs while a game
//! is in front (`services::game_active`).

use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Local};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
#[cfg(windows)]
use windows::core::{HRESULT, PCWSTR};
#[cfg(windows)]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_TIMEOUT};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_RENAMED_NEW_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_FILE_NAME,
    FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    OPEN_EXISTING,
};
#[cfg(windows)]
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
#[cfg(windows)]
use windows::Win32::System::Threading::CreateEventW;

use kinora_shell_core::{services, settings, tr, trf};

use crate::fsx::{self, file_name, split_name};

// ---- classification ----------------------------------------------------------------------------

/// File type groups (sub-folder names are the English names).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Category {
    /// Photos and pictures.
    Images,
    /// Videos.
    Videos,
    /// Documents, spreadsheets, slides, e-books, text.
    Documents,
    /// Zip, rar, 7z, disk images, …
    Archives,
    /// Setup programs and packages.
    Installers,
    /// Source code, scripts, data files.
    Code,
    /// Music and sound.
    Audio,
    /// Everything else.
    Other,
}

/// Every category in display order.
pub const CATEGORIES: [Category; 8] =
    [Category::Images, Category::Videos, Category::Documents, Category::Archives, Category::Installers, Category::Code, Category::Audio, Category::Other];

impl Category {
    /// English name (also the default sub-folder name).
    pub fn name(self) -> &'static str {
        match self {
            Category::Images => "Images",
            Category::Videos => "Videos",
            Category::Documents => "Documents",
            Category::Archives => "Archives",
            Category::Installers => "Installers",
            Category::Code => "Code",
            Category::Audio => "Audio",
            Category::Other => "Other",
        }
    }
}

const IMAGES: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp", "heic", "heif", "avif", "tif", "tiff", "svg", "ico", "psd", "raw", "dng", "cr2",
    "cr3", "nef", "arw", "orf", "rw2", "xcf",
];
const VIDEOS: &[&str] = &["mp4", "mkv", "mov", "avi", "wmv", "webm", "flv", "m4v", "mpg", "mpeg", "3gp", "ts", "m2ts", "mts", "vob"];
const DOCUMENTS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "xlsm", "ppt", "pptx", "odt", "ods", "odp", "rtf", "txt", "md", "csv", "epub", "mobi", "djvu", "xps",
    "oxps", "pages", "numbers", "key", "one", "tex",
];
const ARCHIVES: &[&str] = &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "cab", "lz", "lzma", "vhd", "vhdx"];
const INSTALLERS: &[&str] = &["exe", "msi", "msix", "msixbundle", "appx", "appxbundle", "msp", "apk", "xapk", "dmg", "pkg", "deb", "rpm"];
const CODE: &[&str] = &[
    "rs", "py", "js", "mjs", "ts", "jsx", "tsx", "java", "c", "cpp", "cc", "h", "hpp", "cs", "go", "rb", "php", "html", "htm", "css", "scss",
    "json", "xml", "yaml", "yml", "toml", "ini", "sh", "ps1", "bat", "cmd", "sql", "kt", "swift", "dart", "lua", "ipynb", "vue", "svelte",
];
const AUDIO: &[&str] = &["mp3", "wav", "flac", "aac", "m4a", "ogg", "oga", "opus", "wma", "aiff", "aif", "alac", "mid", "midi", "amr"];

/// Type of a file from its extension.
pub fn classify(path: &Path) -> Category {
    let name = file_name(path);
    let ext = split_name(&name, false).1.to_lowercase();
    let ext = ext.as_str();
    for (list, c) in [
        (IMAGES, Category::Images),
        (VIDEOS, Category::Videos),
        (DOCUMENTS, Category::Documents),
        (ARCHIVES, Category::Archives),
        (INSTALLERS, Category::Installers),
        (CODE, Category::Code),
        (AUDIO, Category::Audio),
    ] {
        if list.contains(&ext) {
            return c;
        }
    }
    Category::Other
}

/// Extensions of downloads in progress.
const PARTIAL: &[&str] = &["crdownload", "part", "partial", "tmp", "download", "opdownload", "!ut", "!qb", "filepart", "crswap", "aria2", "dtapart"];

/// A download in progress (by name): `x.zip.crdownload`, `x.part`, `~$doc.docx`, …
pub fn is_partial_name(name: &str) -> bool {
    let ext = split_name(name, false).1.to_lowercase();
    PARTIAL.contains(&ext.as_str()) || name.starts_with("~$") || name.starts_with(".~lock.")
}

/// Files changed this recently are left alone (still being written).
pub const SETTLE: Duration = Duration::from_secs(10);

// ---- rules -------------------------------------------------------------------------------------

/// How one folder is organized.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct FolderRule {
    /// The folder (only files directly inside it are organized).
    pub folder: PathBuf,
    /// Organize new files automatically while Kinora runs (needs `files.organizer.watch`).
    pub watch: bool,
    /// Sort into type folders.
    pub by_type: bool,
    /// Sort into `YYYY-MM` folders (inside the type folder when both are on).
    pub by_date: bool,
    /// Types left where they are.
    pub skip: Vec<Category>,
    /// A chosen destination per type (default: `<folder>\<Type>`).
    pub targets: BTreeMap<Category, PathBuf>,
    /// Move files older than this many days to the Recycle Bin (0 = never).
    pub clean_days: u32,
}

impl Default for FolderRule {
    fn default() -> Self {
        FolderRule { folder: fsx::downloads_dir(), watch: true, by_type: true, by_date: false, skip: Vec::new(), targets: BTreeMap::new(), clean_days: 0 }
    }
}

impl FolderRule {
    /// A rule for another folder with the default options.
    pub fn for_folder(folder: PathBuf) -> FolderRule {
        FolderRule { folder, ..Default::default() }
    }

    /// Folder files of `cat` go to (before the date level).
    pub fn type_dir(&self, cat: Category) -> PathBuf {
        match self.targets.get(&cat) {
            Some(t) => t.clone(),
            None => self.folder.join(cat.name()),
        }
    }
}

/// `data_dir()\organizer.json`.
pub fn config_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("organizer.json")
}

/// Saved folder rules (Downloads by default).
pub fn load_config() -> Vec<FolderRule> {
    fsx::read_json(&config_path()).unwrap_or_else(|| vec![FolderRule::default()])
}

/// Save the rules and restart the watchers.
pub fn save_config(rules: &[FolderRule]) {
    if let Err(e) = fsx::write_json(&config_path(), &rules) {
        log::warn!("organizer: config not saved: {e}");
    }
    sync_watchers();
}

// ---- plan --------------------------------------------------------------------------------------

/// One planned move.
#[derive(Clone, Debug, PartialEq)]
pub struct Planned {
    /// Where the file is.
    pub from: PathBuf,
    /// Where it goes.
    pub to: PathBuf,
    /// Its type.
    pub category: Category,
}

/// Why a file is left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// A download in progress.
    Partial,
    /// Changed in the last 10 seconds.
    Recent,
    /// Open in another program.
    InUse,
}

impl Skip {
    /// English text (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            Skip::Partial => "Download in progress",
            Skip::Recent => "Changed a moment ago",
            Skip::InUse => "Open in another program",
        }
    }
}

/// What a run would do.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    /// The organized folder.
    pub folder: PathBuf,
    /// Moves.
    pub moves: Vec<Planned>,
    /// Old files for the Recycle Bin, with their size.
    pub recycle: Vec<(PathBuf, u64)>,
    /// Files left alone this time.
    pub skipped: Vec<(PathBuf, Skip)>,
}

impl Plan {
    /// Nothing to do.
    pub fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.recycle.is_empty()
    }
}

fn month_dir(t: SystemTime) -> String {
    DateTime::<Local>::from(t).format("%Y-%m").to_string()
}

/// Age of a download: the later of created / modified (a download keeps the server's date as
/// "modified" in some browsers, "created" is when it arrived).
fn last_touch(m: &std::fs::Metadata) -> SystemTime {
    let a = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let b = m.created().unwrap_or(SystemTime::UNIX_EPOCH);
    a.max(b)
}

/// Why `p` must be left alone now (`None`: free to move).
fn skip_reason(p: &Path, m: &std::fs::Metadata, now: SystemTime, siblings: &HashSet<String>) -> Option<Skip> {
    let name = file_name(p);
    if is_partial_name(&name) {
        return Some(Skip::Partial);
    }
    // Firefox / others keep the final name (empty) next to `name.part` while downloading.
    let lower = name.to_lowercase();
    if PARTIAL.iter().any(|e| siblings.contains(&format!("{lower}.{e}"))) {
        return Some(Skip::Partial);
    }
    let changed = m.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    if now.duration_since(changed).map(|d| d < SETTLE).unwrap_or(true) {
        return Some(Skip::Recent);
    }
    if fsx::is_in_use(p) {
        return Some(Skip::InUse);
    }
    None
}

/// Decide what to do with the files directly in `rule.folder`. `only`: lower-case names to
/// consider (the watcher passes the names that just appeared); `clean`: include the "older than
/// N days" files.
pub fn plan(rule: &FolderRule, now: SystemTime, only: Option<&HashSet<String>>, clean: bool) -> Plan {
    let mut p = Plan { folder: rule.folder.clone(), ..Default::default() };
    let Ok(rd) = std::fs::read_dir(&rule.folder) else { return p };
    let entries: Vec<(PathBuf, std::fs::Metadata)> = rd.flatten().filter_map(|e| Some((e.path(), e.metadata().ok()?))).collect();
    let siblings: HashSet<String> = entries.iter().map(|(p, _)| file_name(p).to_lowercase()).collect();
    let max_age = Duration::from_secs(rule.clean_days as u64 * 86_400);

    for (path, m) in &entries {
        if !m.is_file() || fsx::is_hidden_or_system(m) {
            continue;
        }
        let name = file_name(path);
        if let Some(only) = only {
            if !only.contains(&name.to_lowercase()) {
                continue;
            }
        }
        if let Some(s) = skip_reason(path, m, now, &siblings) {
            p.skipped.push((path.clone(), s));
            continue;
        }
        if clean && rule.clean_days > 0 && now.duration_since(last_touch(m)).map(|a| a > max_age).unwrap_or(false) {
            p.recycle.push((path.clone(), m.len()));
            continue;
        }
        let cat = classify(path);
        if rule.skip.contains(&cat) || !(rule.by_type || rule.by_date) {
            continue;
        }
        let mut dir = if rule.by_type { rule.type_dir(cat) } else { rule.folder.clone() };
        if rule.by_date {
            dir = dir.join(month_dir(m.modified().unwrap_or(now)));
        }
        let to = fsx::unique_path(&dir.join(&name));
        p.moves.push(Planned { from: path.clone(), to, category: cat });
    }

    // Old files already sorted into the type / month folders inside the watched folder (never
    // in chosen targets elsewhere: those may be the user's own library).
    if clean && rule.clean_days > 0 && only.is_none() {
        for cat in CATEGORIES {
            let dir = rule.folder.join(cat.name());
            collect_old(&dir, 2, now, max_age, &mut p.recycle);
        }
        if rule.by_date {
            for (path, m) in &entries {
                let n = file_name(path);
                if m.is_dir() && n.len() == 7 && n.as_bytes()[4] == b'-' && n[..4].bytes().all(|b| b.is_ascii_digit()) {
                    collect_old(path, 1, now, max_age, &mut p.recycle);
                }
            }
        }
    }
    p.moves.sort_by(|a, b| fsx::natural_cmp(&file_name(&a.from), &file_name(&b.from)));
    p
}

fn collect_old(dir: &Path, levels: u32, now: SystemTime, max_age: Duration, out: &mut Vec<(PathBuf, u64)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        let path = e.path();
        if m.is_dir() {
            if levels > 1 {
                collect_old(&path, levels - 1, now, max_age, out);
            }
        } else if m.is_file()
            && !fsx::is_hidden_or_system(&m)
            && !is_partial_name(&file_name(&path))
            && now.duration_since(last_touch(&m)).map(|a| a > max_age).unwrap_or(false)
            && !fsx::is_in_use(&path)
        {
            out.push((path, m.len()));
        }
    }
}

// ---- apply / journal ---------------------------------------------------------------------------

/// One done move.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Moved {
    /// Old path.
    pub from: PathBuf,
    /// New path.
    pub to: PathBuf,
}

/// One run in the journal.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Run {
    /// When (seconds since 1970).
    pub time: i64,
    /// Organized folder.
    pub folder: PathBuf,
    /// Done moves.
    pub moves: Vec<Moved>,
    /// Sent to the Recycle Bin (not undone by Kinora: restore from the Recycle Bin).
    pub recycled: Vec<PathBuf>,
    /// Folders this run created (removed on undo when empty).
    pub created: Vec<PathBuf>,
    /// Done by the watcher.
    pub auto: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct Journal {
    runs: Vec<Run>,
}

const JOURNAL_KEEP: usize = 30;

/// `data_dir()\organizer-journal.json`.
pub fn journal_path() -> PathBuf {
    kinora_shell_core::util::data_dir().join("organizer-journal.json")
}

/// What "Undo" would reverse.
pub fn last_run(journal: &Path) -> Option<Run> {
    fsx::read_json::<Journal>(journal).and_then(|mut j| j.runs.pop())
}

/// Result of [`apply`].
#[derive(Clone, Debug, Default)]
pub struct Report {
    /// Files moved.
    pub moved: usize,
    /// Files sent to the Recycle Bin.
    pub recycled: usize,
    /// Left alone because they were open / still changing at the last moment.
    pub busy: Vec<PathBuf>,
    /// Errors (English, with the file name).
    pub errors: Vec<String>,
}

/// One run at a time (watchers and the view may overlap).
static RUN_LOCK: Mutex<()> = Mutex::new(());

/// Do a plan. Every file is checked again right before it moves (still there, not open, not
/// changed in the last 10 s); nothing is ever replaced.
pub fn apply(plan: &Plan, journal: &Path, auto: bool) -> Report {
    let _g = RUN_LOCK.lock();
    let now = SystemTime::now();
    let mut rep = Report::default();
    let mut run = Run { time: fsx::unix_now(), folder: plan.folder.clone(), auto, ..Default::default() };
    for mv in &plan.moves {
        let Ok(m) = std::fs::metadata(&mv.from) else { continue };
        if now.duration_since(m.modified().unwrap_or(now)).map(|d| d < SETTLE).unwrap_or(true) || fsx::is_in_use(&mv.from) {
            rep.busy.push(mv.from.clone());
            continue;
        }
        if let Some(dir) = mv.to.parent() {
            if !dir.exists() {
                // remember every level we create, outermost first
                let mut new_dirs = Vec::new();
                let mut d = dir.to_path_buf();
                while !d.exists() {
                    new_dirs.push(d.clone());
                    if !d.pop() {
                        break;
                    }
                }
                if let Err(e) = std::fs::create_dir_all(dir) {
                    rep.errors.push(format!("{}: {e}", dir.display()));
                    continue;
                }
                run.created.extend(new_dirs.into_iter().rev());
            }
        }
        let to = fsx::unique_path(&mv.to);
        match fsx::move_file(&mv.from, &to) {
            Ok(()) => {
                rep.moved += 1;
                run.moves.push(Moved { from: mv.from.clone(), to });
            }
            Err(e) => rep.errors.push(format!("{}: {e}", file_name(&mv.from))),
        }
    }
    let bin: Vec<PathBuf> = plan.recycle.iter().map(|(p, _)| p.clone()).filter(|p| p.exists() && !fsx::is_in_use(p)).collect();
    if !bin.is_empty() {
        match fsx::recycle(&bin) {
            Ok(()) => {
                rep.recycled = bin.len();
                run.recycled = bin;
            }
            Err(e) => {
                // count what actually went
                let gone: Vec<PathBuf> = bin.into_iter().filter(|p| !p.exists()).collect();
                rep.recycled = gone.len();
                run.recycled = gone;
                rep.errors.push(e);
            }
        }
    }
    if !run.moves.is_empty() || !run.recycled.is_empty() {
        let mut j = fsx::read_json::<Journal>(journal).unwrap_or_default();
        j.runs.push(run);
        let skip = j.runs.len().saturating_sub(JOURNAL_KEEP);
        j.runs.drain(..skip);
        if let Err(e) = fsx::write_json(journal, &j) {
            log::warn!("organizer: journal not written: {e}");
        }
    }
    crate::SIGNAL.bump();
    rep
}

/// Move the files of the last run back (to a free name when the old one was taken meanwhile)
/// and remove the folders it created when they are empty. Returns how many files moved back.
pub fn undo_last(journal: &Path) -> Result<usize, String> {
    let _g = RUN_LOCK.lock();
    let mut j = fsx::read_json::<Journal>(journal).unwrap_or_default();
    let Some(run) = j.runs.pop() else { return Err("Nothing to undo".into()) };
    let mut back = 0;
    let mut errors = Vec::new();
    for mv in run.moves.iter().rev() {
        if !mv.to.exists() {
            continue; // moved or deleted by the user since
        }
        if fsx::is_in_use(&mv.to) {
            errors.push(kinora_shell_core::trf!("%ls: open in another program", file_name(&mv.to)));
            continue;
        }
        let dest = fsx::unique_path(&mv.from);
        match fsx::move_file(&mv.to, &dest) {
            Ok(()) => back += 1,
            Err(e) => errors.push(format!("{}: {e}", file_name(&mv.to))),
        }
    }
    for d in run.created.iter().rev() {
        let _ = std::fs::remove_dir(d); // only when empty
    }
    if errors.is_empty() {
        if let Err(e) = fsx::write_json(journal, &j) {
            log::warn!("organizer: journal not written: {e}");
        }
    } else {
        // Keep what could not go back in the journal for another try.
        let mut rest = run.clone();
        rest.moves.retain(|m| m.to.exists());
        rest.recycled.clear();
        j.runs.push(rest);
        let _ = fsx::write_json(journal, &j);
    }
    crate::SIGNAL.bump();
    if errors.is_empty() {
        Ok(back)
    } else {
        Err(errors.join("\n"))
    }
}

// ---- watcher -----------------------------------------------------------------------------------

/// Organizer status for the view.
#[derive(Clone, Debug, Default)]
pub struct WatchStatus {
    /// Folders being watched now.
    pub folders: Vec<PathBuf>,
    /// Last automatic run: (time, folder, files moved).
    pub last: Option<(i64, PathBuf, usize)>,
}

struct Watcher {
    folder: PathBuf,
    stop: Arc<AtomicBool>,
}

static WATCHERS: Mutex<Vec<Watcher>> = Mutex::new(Vec::new());
static LAST_AUTO: Mutex<Option<(i64, PathBuf, usize)>> = Mutex::new(None);

/// Settings key: watch folders while Kinora runs.
pub const KEY_WATCH: &str = "files.organizer.watch";
/// Settings key: notify after automatic runs.
pub const KEY_NOTIFY: &str = "files.organizer.notify";
/// Settings key: seconds of quiet before an automatic run.
pub const KEY_QUIET: &str = "files.organizer.quiet";
/// Settings key: the watcher also cleans old files (once a day).
pub const KEY_AUTOCLEAN: &str = "files.organizer.autoClean";

/// What is being watched.
pub fn status() -> WatchStatus {
    WatchStatus { folders: WATCHERS.lock().iter().map(|w| w.folder.clone()).collect(), last: LAST_AUTO.lock().clone() }
}

/// Start / stop watcher threads to match the settings and the saved rules.
pub fn sync_watchers() {
    let want: Vec<PathBuf> = if settings::get_bool(KEY_WATCH, false) {
        load_config().into_iter().filter(|r| r.watch && r.folder.is_dir()).map(|r| r.folder).collect()
    } else {
        Vec::new()
    };
    let mut ws = WATCHERS.lock();
    ws.retain(|w| {
        let keep = want.iter().any(|f| fsx::same_path(f, &w.folder));
        if !keep {
            w.stop.store(true, Ordering::SeqCst);
        }
        keep
    });
    for f in want {
        if ws.iter().any(|w| fsx::same_path(&w.folder, &f)) {
            continue;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (f2, s2) = (f.clone(), stop.clone());
        let spawned = std::thread::Builder::new().name("kinora-organizer-watch".into()).spawn(move || watch_loop(f2, s2));
        if spawned.is_ok() {
            ws.push(Watcher { folder: f, stop });
        }
    }
    drop(ws);
    crate::SIGNAL.bump();
}

/// Stop every watcher (threads end within half a second).
pub fn stop_watchers() {
    for w in WATCHERS.lock().drain(..) {
        w.stop.store(true, Ordering::SeqCst);
    }
}

#[cfg(windows)]
struct Handle(HANDLE);
#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Names (lower case) in a `FILE_NOTIFY_INFORMATION` buffer that appeared or changed.
#[cfg(windows)]
fn parse_notify(buf: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + 12 <= buf.len() {
        let rd = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]);
        let next = rd(off) as usize;
        let action = rd(off + 4);
        let len = rd(off + 8) as usize;
        let start = off + 12;
        if start + len > buf.len() {
            break;
        }
        if action == FILE_ACTION_ADDED.0 || action == FILE_ACTION_RENAMED_NEW_NAME.0 || action == FILE_ACTION_MODIFIED.0 {
            let units: Vec<u16> = buf[start..start + len].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
            out.push(String::from_utf16_lossy(&units).to_lowercase());
        }
        if next == 0 {
            break;
        }
        off += next;
    }
    out
}

#[cfg(windows)]
fn watch_loop(folder: PathBuf, stop: Arc<AtomicBool>) {
    let w: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let dir = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        )
    };
    let Ok(dir) = dir else {
        log::warn!("organizer: cannot watch {}", folder.display());
        return;
    };
    let dir = Handle(dir);
    let Ok(ev) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else { return };
    let ev = Handle(ev);
    let mut buf = vec![0u32; 16 * 1024]; // 64 KB, DWORD-aligned
    let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
    let mut armed = false;
    let mut pending: HashSet<String> = HashSet::new();
    let mut tries: HashMap<String, u32> = HashMap::new();
    let mut rescan = false;
    let mut last_change = Instant::now();
    let mut last_clean: Option<Instant> = None;
    let timeout_err = HRESULT::from_win32(WAIT_TIMEOUT.0);

    while !stop.load(Ordering::SeqCst) {
        if !armed {
            ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
            let r = unsafe {
                ReadDirectoryChangesW(
                    dir.0,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 4) as u32,
                    false,
                    FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    None,
                    Some(&mut ov),
                    None,
                )
            };
            if r.is_err() {
                log::warn!("organizer: watching {} stopped", folder.display());
                break;
            }
            armed = true;
        }
        let mut n = 0u32;
        match unsafe { GetOverlappedResultEx(dir.0, &ov, &mut n, 500, false) } {
            Ok(()) => {
                armed = false;
                if n == 0 {
                    rescan = true; // buffer overflow: look at everything
                } else {
                    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n as usize) };
                    pending.extend(parse_notify(bytes));
                }
                last_change = Instant::now();
            }
            Err(e) if e.code() == timeout_err => {}
            Err(_) => {
                armed = false;
                std::thread::sleep(Duration::from_secs(1));
                if !folder.is_dir() {
                    break;
                }
            }
        }

        let quiet = Duration::from_secs(settings::get_int(KEY_QUIET, 5).clamp(2, 120) as u64);
        let clean_due = settings::get_bool(KEY_AUTOCLEAN, false) && last_clean.is_none_or(|t| t.elapsed() > Duration::from_secs(86_400));
        if (pending.is_empty() && !rescan && !clean_due) || last_change.elapsed() < quiet || services::game_active() {
            continue;
        }
        let Some(rule) = load_config().into_iter().find(|r| fsx::same_path(&r.folder, &folder)) else { break };
        let names = std::mem::take(&mut pending);
        let only = if rescan { None } else { Some(&names) };
        rescan = false;
        let mut p = plan(&rule, SystemTime::now(), only, clean_due);
        if clean_due {
            last_clean = Some(Instant::now());
            if only.is_some() {
                // the clean pass looks at the whole folder
                let all = plan(&rule, SystemTime::now(), None, true);
                p.recycle = all.recycle;
            }
        }
        // Files still downloading / open: try again later (give up after ~10 minutes).
        for (path, s) in &p.skipped {
            if matches!(s, Skip::Recent | Skip::InUse | Skip::Partial) {
                let k = file_name(path).to_lowercase();
                let t = tries.entry(k.clone()).or_insert(0);
                *t += 1;
                if *t < 60 && *s != Skip::Partial {
                    pending.insert(k);
                }
            }
        }
        if p.is_empty() {
            continue;
        }
        let rep = apply(&p, &journal_path(), true);
        for b in &rep.busy {
            pending.insert(file_name(b).to_lowercase());
        }
        if !pending.is_empty() {
            last_change = Instant::now();
        }
        for mv in &p.moves {
            tries.remove(&file_name(&mv.from).to_lowercase());
        }
        if rep.moved + rep.recycled > 0 {
            *LAST_AUTO.lock() = Some((fsx::unix_now(), folder.clone(), rep.moved));
            if settings::get_bool(KEY_NOTIFY, true) {
                let place = file_name(&folder);
                let text = match (rep.moved, rep.recycled) {
                    (m, 0) => trf!("Moved %d files in %ls into folders.", m as i32, place),
                    (0, r) => trf!("Moved %d old files from %ls to the Recycle Bin.", r as i32, place),
                    (m, r) => trf!("Moved %d files in %ls into folders and %d old files to the Recycle Bin.", m as i32, place, r as i32),
                };
                services::notify(&tr("Downloads organized"), &text);
            }
        }
    }
    if armed {
        unsafe {
            let _ = CancelIoEx(dir.0, Some(&ov));
            let mut n = 0u32;
            let _ = GetOverlappedResult(dir.0, &ov, &mut n, true);
        }
    }
}

/// macOS / other systems: poll the folder every 2 s (names and sizes / modified times) and feed
/// what appeared or changed to the same plan / apply logic as the Windows watcher.
#[cfg(not(windows))]
fn watch_loop(folder: PathBuf, stop: Arc<AtomicBool>) {
    fn snapshot(dir: &Path) -> HashMap<String, (u64, Option<SystemTime>)> {
        let mut m = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                if let Ok(md) = e.metadata() {
                    m.insert(e.file_name().to_string_lossy().to_lowercase(), (md.len(), md.modified().ok()));
                }
            }
        }
        m
    }
    let mut seen = snapshot(&folder);
    let mut pending: HashSet<String> = HashSet::new();
    let mut tries: HashMap<String, u32> = HashMap::new();
    let mut last_change = Instant::now();
    let mut last_clean: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_secs(2));
        if !folder.is_dir() {
            break;
        }
        let now_snap = snapshot(&folder);
        for (k, v) in &now_snap {
            if seen.get(k) != Some(v) {
                pending.insert(k.clone());
                last_change = Instant::now();
            }
        }
        seen = now_snap;

        let quiet = Duration::from_secs(settings::get_int(KEY_QUIET, 5).clamp(2, 120) as u64);
        let clean_due = settings::get_bool(KEY_AUTOCLEAN, false) && last_clean.is_none_or(|t| t.elapsed() > Duration::from_secs(86_400));
        if (pending.is_empty() && !clean_due) || last_change.elapsed() < quiet || services::game_active() {
            continue;
        }
        let Some(rule) = load_config().into_iter().find(|r| fsx::same_path(&r.folder, &folder)) else { break };
        let names = std::mem::take(&mut pending);
        let mut p = plan(&rule, SystemTime::now(), Some(&names), clean_due);
        if clean_due {
            last_clean = Some(Instant::now());
            p.recycle = plan(&rule, SystemTime::now(), None, true).recycle;
        }
        for (path, s) in &p.skipped {
            if matches!(s, Skip::Recent | Skip::InUse) {
                let k = file_name(path).to_lowercase();
                let t = tries.entry(k.clone()).or_insert(0);
                *t += 1;
                if *t < 60 {
                    pending.insert(k);
                }
            }
        }
        if p.is_empty() {
            continue;
        }
        let rep = apply(&p, &journal_path(), true);
        for b in &rep.busy {
            pending.insert(file_name(b).to_lowercase());
        }
        if !pending.is_empty() {
            last_change = Instant::now();
        }
        for mv in &p.moves {
            tries.remove(&file_name(&mv.from).to_lowercase());
        }
        if rep.moved + rep.recycled > 0 {
            *LAST_AUTO.lock() = Some((fsx::unix_now(), folder.clone(), rep.moved));
            if settings::get_bool(KEY_NOTIFY, true) {
                let place = file_name(&folder);
                let text = match (rep.moved, rep.recycled) {
                    (m, 0) => trf!("Moved %d files in %ls into folders.", m as i32, place),
                    (0, r) => trf!("Moved %d old files from %ls to the Trash.", r as i32, place),
                    (m, r) => trf!("Moved %d files in %ls into folders and %d old files to the Trash.", m as i32, place, r as i32),
                };
                services::notify(&tr("Downloads organized"), &text);
            }
        }
    }
}

// The tests create files with Windows-only share modes and creation times.
#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn old_file(p: &Path, age_secs: u64) {
        std::fs::write(p, b"data").unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        let f = std::fs::File::options().write(true).open(p).unwrap();
        f.set_modified(t).unwrap();
        use std::os::windows::fs::FileTimesExt;
        f.set_times(std::fs::FileTimes::new().set_modified(t).set_created(t)).unwrap();
    }

    #[test]
    fn classification() {
        assert_eq!(classify(Path::new("a.JPG")), Category::Images);
        assert_eq!(classify(Path::new("فيلم.mkv")), Category::Videos);
        assert_eq!(classify(Path::new("r.pdf")), Category::Documents);
        assert_eq!(classify(Path::new("x.tar.gz")), Category::Archives);
        assert_eq!(classify(Path::new("setup.msi")), Category::Installers);
        assert_eq!(classify(Path::new("main.rs")), Category::Code);
        assert_eq!(classify(Path::new("song.flac")), Category::Audio);
        assert_eq!(classify(Path::new("README")), Category::Other);
        assert!(is_partial_name("big.zip.crdownload"));
        assert!(is_partial_name("x.part"));
        assert!(is_partial_name("~$report.docx"));
        assert!(!is_partial_name("report.docx"));
    }

    #[test]
    fn plan_skips_partial_recent_and_open_files() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path();
        old_file(&f.join("photo.jpg"), 3600);
        old_file(&f.join("doc.pdf"), 3600);
        old_file(&f.join("movie.mkv.crdownload"), 3600);
        old_file(&f.join("tool.zip"), 3600); // Firefox: final name + .part twin
        old_file(&f.join("tool.zip.part"), 3600);
        std::fs::write(f.join("fresh.png"), b"x").unwrap(); // modified now
        old_file(&f.join("open.mp3"), 3600);
        std::fs::create_dir(f.join("Some folder")).unwrap();
        use std::os::windows::fs::OpenOptionsExt;
        let _busy = std::fs::File::options().write(true).share_mode(0).open(f.join("open.mp3")).unwrap();

        let rule = FolderRule::for_folder(f.to_path_buf());
        let p = plan(&rule, SystemTime::now(), None, false);
        let moves: Vec<(String, PathBuf)> = p.moves.iter().map(|m| (file_name(&m.from), m.to.clone())).collect();
        assert_eq!(moves, vec![("doc.pdf".into(), f.join("Documents").join("doc.pdf")), ("photo.jpg".into(), f.join("Images").join("photo.jpg"))]);
        let skip: HashMap<String, Skip> = p.skipped.iter().map(|(p, s)| (file_name(p), *s)).collect();
        assert_eq!(skip["movie.mkv.crdownload"], Skip::Partial);
        assert_eq!(skip["tool.zip"], Skip::Partial);
        assert_eq!(skip["tool.zip.part"], Skip::Partial);
        assert_eq!(skip["fresh.png"], Skip::Recent);
        assert_eq!(skip["open.mp3"], Skip::InUse);
        assert!(p.recycle.is_empty());

        // only the names the watcher saw
        let only: HashSet<String> = ["photo.jpg".to_string()].into();
        assert_eq!(plan(&rule, SystemTime::now(), Some(&only), false).moves.len(), 1);
    }

    #[test]
    fn by_date_targets_and_skip() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path();
        let other = tempfile::tempdir().unwrap();
        old_file(&f.join("a.jpg"), 3600);
        old_file(&f.join("b.exe"), 3600);
        old_file(&f.join("c.txt"), 3600);
        let mut rule = FolderRule::for_folder(f.to_path_buf());
        rule.by_date = true;
        rule.targets.insert(Category::Images, other.path().to_path_buf());
        rule.skip.push(Category::Documents);
        let p = plan(&rule, SystemTime::now(), None, false);
        let month = month_dir(SystemTime::now() - Duration::from_secs(3600));
        let to: Vec<PathBuf> = p.moves.iter().map(|m| m.to.clone()).collect();
        assert_eq!(to, vec![other.path().join(&month).join("a.jpg"), f.join("Installers").join(&month).join("b.exe")]);
    }

    #[test]
    fn apply_and_undo() {
        let d = tempfile::tempdir().unwrap();
        let journal = d.path().join("journal.json");
        let f = d.path().join("Downloads");
        std::fs::create_dir(&f).unwrap();
        old_file(&f.join("a.jpg"), 3600);
        old_file(&f.join("ملف.pdf"), 3600);
        std::fs::create_dir(f.join("Images")).unwrap();
        old_file(&f.join("Images").join("a.jpg"), 3600); // name taken in the target
        let rule = FolderRule::for_folder(f.clone());
        let p = plan(&rule, SystemTime::now(), None, false);
        let rep = apply(&p, &journal, false);
        assert_eq!(rep.moved, 2, "{:?}", rep.errors);
        assert!(f.join("Images").join("a (2).jpg").exists());
        assert!(f.join("Images").join("a.jpg").exists());
        assert!(f.join("Documents").join("ملف.pdf").exists());
        assert!(!f.join("a.jpg").exists());
        assert_eq!(last_run(&journal).unwrap().moves.len(), 2);

        assert_eq!(undo_last(&journal).unwrap(), 2);
        assert!(f.join("a.jpg").exists());
        assert!(f.join("ملف.pdf").exists());
        assert!(f.join("Images").join("a.jpg").exists()); // the user's own file stays
        assert!(!f.join("Documents").exists()); // created by the run, empty again → removed
        assert!(last_run(&journal).is_none());
    }

    #[test]
    fn old_files_are_listed_for_the_bin() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path();
        old_file(&f.join("ancient.zip"), 40 * 86_400);
        old_file(&f.join("new.zip"), 3600);
        std::fs::create_dir(f.join("Images")).unwrap();
        old_file(&f.join("Images").join("old.png"), 40 * 86_400);
        let mut rule = FolderRule::for_folder(f.to_path_buf());
        rule.clean_days = 30;
        let p = plan(&rule, SystemTime::now(), None, true);
        let mut bin: Vec<String> = p.recycle.iter().map(|(p, _)| file_name(p)).collect();
        bin.sort();
        assert_eq!(bin, vec!["ancient.zip", "old.png"]);
        assert_eq!(p.moves.len(), 1); // new.zip → Archives; ancient.zip is not moved first
        // without the clean option nothing is listed
        assert!(plan(&rule, SystemTime::now(), None, false).recycle.is_empty());
    }

    #[test]
    fn notify_buffer() {
        let mut b = Vec::new();
        let name: Vec<u16> = "صورة.JPG".encode_utf16().collect();
        let first_len = 12 + name.len() * 2;
        let next = (first_len + 3) & !3;
        b.extend((next as u32).to_le_bytes());
        b.extend(FILE_ACTION_RENAMED_NEW_NAME.0.to_le_bytes());
        b.extend(((name.len() * 2) as u32).to_le_bytes());
        for u in &name {
            b.extend(u.to_le_bytes());
        }
        b.resize(next, 0);
        let gone: Vec<u16> = "x.tmp".encode_utf16().collect();
        b.extend(0u32.to_le_bytes());
        b.extend(2u32.to_le_bytes()); // removed
        b.extend(((gone.len() * 2) as u32).to_le_bytes());
        for u in &gone {
            b.extend(u.to_le_bytes());
        }
        assert_eq!(parse_notify(&b), vec!["صورة.jpg".to_string()]);
    }
}
