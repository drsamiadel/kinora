//! `kinora.exe --explorer <action> <paths…>` (started by the right-click menu) and
//! `kinora.exe --explorer-uninstall` (removes the menu; for uninstallers and scripts).
//!
//! The Windows 11 menu (`kinora_shellext.dll`) has the whole selection at once and passes
//! `--explorer <action> --complete <paths…>`, or `--explorer <action> --list <file>` (one path
//! per line, `<data>\explorer\list-*.txt`, deleted after reading) for long selections; no burst
//! gathering then. `--explorer-modern install|uninstall|trust <cer>|untrust` belongs to
//! [`crate::modern`].
//!
//! Classic command verbs get one item per process: Explorer starts one `kinora.exe` per selected
//! item, even with `MultiSelectModel=Player` (which only raises the limit from 15 to 100 items).
//! [`batch`] gathers them back: the first process of a burst becomes the leader, the others
//! append their paths to `<data>\explorer\batch-<action>.txt` and exit; once no new path arrived
//! for [`QUIET`], the leader sends one request with every path. Paths travel in files, so long
//! selections never hit the command-line limit, and Unicode / Arabic / spaces survive (the menu
//! quotes `"%1"` / `"%V"`; the `"C:\"` quoting quirk of drive roots is undone in [`normalize`]).

use std::path::Path;
use std::time::Duration;

use crate::actions::{Action, Multi};
use crate::shellext_ids::{COMPLETE_ARG, LIST_ARG, LIST_PREFIX};
use crate::{ipc, layout, menu};
use kinora_shell_core::util;

/// First argument of a menu invocation.
pub const ARG: &str = "--explorer";
/// Remove the menu (exit code 0 = removed).
pub const UNINSTALL_ARG: &str = "--explorer-uninstall";
/// Install / refresh the menu with the saved choices (exit code 0 = written).
pub const INSTALL_ARG: &str = "--explorer-install";

/// A burst of invocations ends after this much silence.
pub const QUIET: Duration = Duration::from_millis(350);
/// Upper bound for gathering a burst.
pub const MAX_GATHER: Duration = Duration::from_secs(4);

/// Handle the explorer command lines (`full` = every argument including the exe). `None` for
/// any other command line.
pub fn cli(full: &[String]) -> Option<i32> {
    match full.get(1)?.as_str() {
        UNINSTALL_ARG => Some(match layout::uninstall(&mut layout::WinReg::classes()).and(crate::openwith::uninstall(
            &mut layout::WinReg::classes(),
            &mut layout::WinReg::new(""),
            &menu::exe_path(),
        )) {
            Ok(()) => 0,
            Err(e) => {
                util::log(format!("explorer: uninstall: {e}"));
                1
            }
        }),
        INSTALL_ARG => Some(match menu::apply() {
            Ok(_) => 0,
            Err(_) => 1,
        }),
        crate::modern::ARG => Some(crate::modern::cli(full)),
        ARG => {
            let Some(action) = full.get(2).and_then(|a| Action::from_id(a)) else { return Some(2) };
            Some(match full.get(3).map(String::as_str) {
                // Windows 11 menu (kinora_shellext.dll): the whole selection in one invocation
                Some(COMPLETE_ARG) => run(action, full.iter().skip(4).filter_map(|a| normalize(a)).collect(), false),
                Some(LIST_ARG) => match full.get(4).and_then(|f| read_list(&ipc::dir(), Path::new(f))) {
                    Some(paths) => run(action, paths, false),
                    None => 2,
                },
                _ => run(action, full.iter().skip(3).filter_map(|a| normalize(a)).collect(), true),
            })
        }
        _ => None,
    }
}

/// Read and delete a list file written by the shell extension. Only `list-*.txt` files
/// directly in `dir` (`<data>\explorer`) are accepted (anything else: `None`, untouched).
pub fn read_list(dir: &Path, file: &Path) -> Option<Vec<String>> {
    let name = file.file_name()?.to_string_lossy().to_lowercase();
    if !name.starts_with(LIST_PREFIX) || !name.ends_with(".txt") {
        return None;
    }
    let same_dir = file.parent().zip(dir.canonicalize().ok()).is_some_and(|(p, d)| p.canonicalize().is_ok_and(|p| p == d));
    if !same_dir {
        return None;
    }
    let text = util::read_text(file)?;
    let _ = std::fs::remove_file(file);
    Some(batch::dedup(text.lines().filter_map(normalize).collect()))
}

/// Delete list files older than an hour (a Kinora that never started leaves them behind).
pub fn sweep_lists(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let n = e.file_name().to_string_lossy().to_lowercase();
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a > Duration::from_secs(3600));
        if n.starts_with(LIST_PREFIX) && n.ends_with(".txt") && old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Clean one path argument from the menu.
///
/// * `"C:\"` reaches us as `C:"` (a backslash before the closing quote escapes it): put the
///   backslash back.
/// * `C:` → `C:\`; `\\?\` prefixes dropped; shell namespace items (`::{GUID}`) rejected.
pub fn normalize(arg: &str) -> Option<String> {
    let mut s = arg.trim().to_owned();
    if s.ends_with('"') && !s.starts_with('"') {
        s.pop();
        if !s.ends_with('\\') {
            s.push('\\');
        }
    }
    let s = s.trim_matches('"').trim();
    let s = s.strip_prefix(r"\\?\UNC\").map(|r| format!(r"\\{r}")).unwrap_or_else(|| s.strip_prefix(r"\\?\").unwrap_or(s).to_owned());
    if s.is_empty() || s.starts_with("::") {
        return None;
    }
    let b = s.as_bytes();
    if b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return Some(format!("{s}\\"));
    }
    Some(s)
}

fn run(action: Action, paths: Vec<String>, gather: bool) -> i32 {
    let paths = if gather && action.multi() == Multi::Player {
        match batch::collect(&ipc::dir(), action.id(), &paths, QUIET, MAX_GATHER) {
            Some(all) => all,
            None => return 0, // a follower: the leader sends everything
        }
    } else {
        paths
    };
    if action == Action::CopyPath {
        return if clipboard::set_text(&paths.join("\r\n")) { 0 } else { 1 };
    }
    let ids = action.tool_ids(&paths);
    if let Err(e) = ipc::write_request(&ipc::requests_dir(), &ids) {
        util::log(format!("explorer: cannot write the request: {e}"));
        return 1;
    }
    deliver()
}

/// Wake the running Kinora, or start it; it reads the request file either way.
fn deliver() -> i32 {
    if ipc::wake() {
        return 0;
    }
    if ipc::kinora_running() {
        // Starting up (the module is not listening yet; it reads pending requests when it
        // starts) — or an old build without the module. Keep trying for a few seconds.
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            if ipc::wake() {
                return 0;
            }
        }
        return 0;
    }
    let Ok(exe) = std::env::current_exe() else { return 1 };
    // `--startup`: no hub window of its own; the module opens the requested tool when it starts.
    match std::process::Command::new(exe).arg("--startup").spawn() {
        Ok(_) => 0,
        Err(e) => {
            util::log(format!("explorer: cannot start Kinora: {e}"));
            1
        }
    }
}

/// Gather the processes Explorer starts for one multi-selection.
pub mod batch {
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime};

    /// A batch file older than this belongs to a leader that died.
    pub const STALE: Duration = Duration::from_secs(10);

    fn file(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("batch-{name}.txt"))
    }

    /// Add `mine` to the batch `name`. `Some(all paths)` for the leader (after the burst ended),
    /// `None` for a follower (its paths were handed to the leader).
    pub fn collect(dir: &Path, name: &str, mine: &[String], quiet: Duration, max: Duration) -> Option<Vec<String>> {
        let _ = std::fs::create_dir_all(dir);
        let f = file(dir, name);
        let leader = {
            let _lock = super::lock::Lock::acquire(name);
            let age = std::fs::metadata(&f).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
            let joining = f.exists() && age.is_some_and(|a| a < STALE);
            let text: String = mine.iter().map(|p| format!("{p}\n")).collect();
            if joining {
                match std::fs::OpenOptions::new().append(true).open(&f).and_then(|mut h| h.write_all(text.as_bytes())) {
                    Ok(()) => false,
                    // could not join: act alone
                    Err(_) => return Some(dedup(mine.to_vec())),
                }
            } else if std::fs::write(&f, text.as_bytes()).is_err() {
                return Some(dedup(mine.to_vec()));
            } else {
                true
            }
        };
        if !leader {
            return None;
        }
        let start = Instant::now();
        let len = || std::fs::metadata(&f).map(|m| m.len()).unwrap_or(0);
        let mut last = len();
        let mut changed = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(50));
            let n = len();
            if n != last {
                last = n;
                changed = Instant::now();
            }
            if changed.elapsed() >= quiet || start.elapsed() >= max {
                break;
            }
        }
        let _lock = super::lock::Lock::acquire(name);
        let text = std::fs::read(&f).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let _ = std::fs::remove_file(&f);
        let mut all: Vec<String> = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned).collect();
        if all.is_empty() {
            all = mine.to_vec();
        }
        Some(dedup(all))
    }

    /// Remove repeats (case-insensitive), keeping the first.
    pub fn dedup(v: Vec<String>) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        v.into_iter().filter(|p| seen.insert(p.to_lowercase())).collect()
    }
}

mod lock {
    use kinora_shell_core::util;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

    /// Named mutex `Local\Kinora.Explorer.Batch.<name>`, held while the batch file is touched.
    pub struct Lock(Option<HANDLE>);

    impl Lock {
        pub fn acquire(name: &str) -> Lock {
            let w = util::wide(&format!("Local\\Kinora.Explorer.Batch.{name}"));
            let Ok(h) = (unsafe { CreateMutexW(None, false, PCWSTR(w.as_ptr())) }) else { return Lock(None) };
            // WAIT_OBJECT_0 or WAIT_ABANDONED both give us the mutex; a timeout goes on unlocked.
            let r = unsafe { WaitForSingleObject(h, 5000) };
            if r.0 == 0 || r.0 == 0x80 {
                Lock(Some(h))
            } else {
                unsafe {
                    let _ = CloseHandle(h);
                }
                Lock(None)
            }
        }
    }

    impl Drop for Lock {
        fn drop(&mut self) {
            if let Some(h) = self.0.take() {
                unsafe {
                    let _ = ReleaseMutex(h);
                    let _ = CloseHandle(h);
                }
            }
        }
    }
}

mod clipboard {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::CF_UNICODETEXT;

    /// Put Unicode text on the clipboard (retries while another app holds it).
    pub fn set_text(s: &str) -> bool {
        let w: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
        let mut opened = false;
        for _ in 0..20 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if !opened {
            return false;
        }
        let ok = unsafe {
            let _ = EmptyClipboard();
            match GlobalAlloc(GMEM_MOVEABLE, w.len() * 2) {
                Ok(g) => {
                    let p = GlobalLock(g) as *mut u16;
                    if p.is_null() {
                        let _ = GlobalFree(Some(g));
                        false
                    } else {
                        std::ptr::copy_nonoverlapping(w.as_ptr(), p, w.len());
                        let _ = GlobalUnlock(g);
                        if SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(g.0))).is_err() {
                            let _ = GlobalFree(Some(g));
                            false
                        } else {
                            true
                        }
                    }
                }
                Err(_) => false,
            }
        };
        unsafe {
            let _ = CloseClipboard();
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_paths() {
        assert_eq!(normalize(r#"C:""#).as_deref(), Some(r"C:\"));
        assert_eq!(normalize("D:").as_deref(), Some(r"D:\"));
        assert_eq!(normalize(r"C:\Users\سامي\مستندات\ملف 1.pdf").as_deref(), Some(r"C:\Users\سامي\مستندات\ملف 1.pdf"));
        assert_eq!(normalize(r"\\?\C:\very\long").as_deref(), Some(r"C:\very\long"));
        assert_eq!(normalize(r"\\?\UNC\srv\share\x").as_deref(), Some(r"\\srv\share\x"));
        assert_eq!(normalize(r"\\srv\share\").as_deref(), Some(r"\\srv\share\"));
        assert_eq!(normalize(r#""E:\Türkçe klasör""#).as_deref(), Some(r"E:\Türkçe klasör"));
        assert_eq!(normalize("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), None);
        assert_eq!(normalize("  "), None);
    }

    #[test]
    fn cli_ignores_foreign_args() {
        assert_eq!(cli(&["kinora.exe".into(), "--startup".into()]), None);
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "bogus".into()]), Some(2));
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "bogus".into(), COMPLETE_ARG.into(), r"C:\x".into()]), Some(2));
        // a list file outside <data>\explorer is refused before anything runs
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "rename".into(), LIST_ARG.into(), r"C:\Windows\win.ini".into()]), Some(2));
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "rename".into(), LIST_ARG.into()]), Some(2));
    }

    #[test]
    fn list_files() {
        let d = std::env::temp_dir().join(format!("kinora-explorer-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        let ok = d.join("list-1-2.txt");
        std::fs::write(&ok, "C:\\a b\\ملف.pdf\r\n\r\nD:\nc:\\A B\\ملف.pdf\n").unwrap();
        assert_eq!(read_list(&d, &ok), Some(vec![r"C:\a b\ملف.pdf".to_string(), r"D:\".to_string()]));
        assert!(!ok.exists(), "consumed");
        // wrong name or folder: refused and left alone
        let other = d.join("notes.txt");
        std::fs::write(&other, "x").unwrap();
        assert_eq!(read_list(&d, &other), None);
        assert!(other.exists());
        let nested = d.join("sub").join("list-3.txt");
        std::fs::write(&nested, "x").unwrap();
        assert_eq!(read_list(&d, &nested), None);
        assert!(nested.exists());
        assert_eq!(read_list(&d, &d.join("list-missing.txt")), None);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn batch_leader_gets_followers_paths() {
        let d = std::env::temp_dir().join(format!("kinora-explorer-batch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let name = format!("test{}", std::process::id());
        let (d2, n2) = (d.clone(), name.clone());
        let leader = std::thread::spawn(move || batch::collect(&d2, &n2, &[r"C:\a\ملف.txt".into()], Duration::from_millis(400), Duration::from_secs(3)));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(batch::collect(&d, &name, &[r"C:\b c\x.txt".into()], Duration::from_millis(400), Duration::from_secs(3)), None);
        assert_eq!(batch::collect(&d, &name, &[r"c:\A\ملف.txt".into()], Duration::from_millis(400), Duration::from_secs(3)), None);
        let all = leader.join().unwrap().unwrap();
        assert_eq!(all, vec![r"C:\a\ملف.txt".to_string(), r"C:\b c\x.txt".to_string()]);
        // the burst is over: the next call leads a new batch
        assert_eq!(batch::collect(&d, &name, &["x".into()], Duration::from_millis(60), Duration::from_secs(1)), Some(vec!["x".to_string()]));
        let _ = std::fs::remove_dir_all(&d);
    }
}
