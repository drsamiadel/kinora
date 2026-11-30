//! Watches the Downloads and Videos folders (not their subfolders) for new archives and big
//! videos. One low-priority thread blocks in `WaitForMultipleObjects` on change notifications;
//! after a folder has been quiet for a few seconds it lists only the files that appeared since
//! the watch started (in the last hour), skipping partial downloads and files still being
//! written. Nothing is read while a game runs.

use std::collections::HashMap;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, WaitForMultipleObjects, THREAD_PRIORITY_LOWEST};

use kinora_shell_core::{services, settings, util};

use crate::matchers;

/// Seconds a folder must be quiet before it is looked at.
const QUIET: Duration = Duration::from_secs(4);

static STOP: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    // SAFETY: the returned string is freed after copying.
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Folders watched: Downloads, Videos and Kinora's own download folder when it is elsewhere.
pub fn folders() -> Vec<PathBuf> {
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, FOLDERID_Videos};
    let mut v: Vec<PathBuf> = Vec::new();
    let custom = settings::get_str("downloads.folder", "");
    let cands = [known_folder(&FOLDERID_Downloads), known_folder(&FOLDERID_Videos), (!custom.trim().is_empty()).then(|| PathBuf::from(custom.trim()))];
    for p in cands.into_iter().flatten() {
        if p.is_dir() && !v.iter().any(|x| util::lower(&x.to_string_lossy()) == util::lower(&p.to_string_lossy())) {
            v.push(p);
        }
    }
    v
}

fn unix(t: SystemTime) -> f64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Is someone still writing the file? (open for reading while denying writers fails)
fn in_use(p: &Path) -> bool {
    const FILE_SHARE_READ: u32 = 1;
    std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(p).is_err()
}

/// Start the watcher thread (any thread). No-op when it runs.
pub fn start() {
    let mut g = STOP.lock();
    if g.is_some() {
        return;
    }
    let dirs = folders();
    if dirs.is_empty() {
        return;
    }
    let stop = Arc::new(AtomicBool::new(false));
    *g = Some(stop.clone());
    let _ = std::thread::Builder::new().name("kinora-hints-watch".into()).spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
        }
        run(dirs, stop);
    });
}

/// Stop the watcher thread (it ends within a second).
pub fn stop() {
    if let Some(s) = STOP.lock().take() {
        s.store(true, Ordering::SeqCst);
    }
}

/// Is the watcher running?
pub fn running() -> bool {
    STOP.lock().is_some()
}

struct Dir {
    path: PathBuf,
    handle: HANDLE,
    dirty: Option<Instant>,
    tries: u32,
}

fn run(dirs: Vec<PathBuf>, stop: Arc<AtomicBool>) {
    let started = unix(SystemTime::now());
    let mut ds: Vec<Dir> = Vec::new();
    for p in dirs {
        let w = util::wide(&p.to_string_lossy());
        if let Ok(h) = unsafe { FindFirstChangeNotificationW(PCWSTR(w.as_ptr()), false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE) } {
            ds.push(Dir { path: p, handle: h, dirty: None, tries: 0 });
        }
    }
    if ds.is_empty() {
        return;
    }
    let handles: Vec<HANDLE> = ds.iter().map(|d| d.handle).collect();
    // file → when it was handled (hinted or rejected for good)
    let mut seen: HashMap<PathBuf, f64> = HashMap::new();
    while !stop.load(Ordering::SeqCst) {
        let r = unsafe { WaitForMultipleObjects(&handles, false, 1000) };
        let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if i < ds.len() {
            ds[i].dirty = Some(Instant::now());
            ds[i].tries = 0;
            if unsafe { FindNextChangeNotification(ds[i].handle) }.is_err() {
                util::log(format!("hints: stopped watching {}", ds[i].path.display()));
                break;
            }
        } else if r != WAIT_TIMEOUT {
            std::thread::sleep(Duration::from_secs(1)); // WAIT_FAILED: never spin
        }
        if services::game_active() {
            continue; // look later; never touch the disk during a game
        }
        let now = unix(SystemTime::now());
        for d in ds.iter_mut() {
            let Some(t) = d.dirty else { continue };
            if t.elapsed() < QUIET {
                continue;
            }
            d.dirty = None;
            let busy = scan(&d.path, started.max(now - 3600.0), now, &mut seen);
            // Files still being written: look again a little later (for ~10 minutes).
            if busy && d.tries < 120 {
                d.tries += 1;
                d.dirty = Some(Instant::now());
            }
        }
        if seen.len() > 1000 {
            seen.retain(|_, t| now - *t < 7200.0);
        }
    }
    for d in ds {
        unsafe {
            let _ = FindCloseChangeNotification(d.handle);
        }
    }
}

/// Look at the files of `dir` that appeared after `since`. Returns true when some are still
/// being written (look again later).
fn scan(dir: &Path, since: f64, now: f64, seen: &mut HashMap<PathBuf, f64>) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    let mut busy = false;
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if !md.is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        if matchers::is_partial(&name) {
            continue;
        }
        let kind = matchers::file_kind(&name);
        let wanted = kind == Some(matchers::FileKind::Archive) || kind == Some(matchers::FileKind::Video);
        if !wanted {
            continue;
        }
        let born = md.created().map(unix).unwrap_or(0.0).max(md.modified().map(unix).unwrap_or(0.0));
        if born < since {
            continue;
        }
        let path = e.path();
        if seen.contains_key(&path) {
            continue;
        }
        // written in the last few seconds or still open for writing: not finished yet
        if now - md.modified().map(unix).unwrap_or(0.0) < 3.0 || in_use(&path) {
            busy = true;
            continue;
        }
        seen.insert(path.clone(), now);
        crate::on_new_file(&path, md.len());
    }
    busy
}
