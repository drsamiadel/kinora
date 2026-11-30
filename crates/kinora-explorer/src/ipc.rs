//! Requests from the menu's command line to the running Kinora.
//!
//! `app/src/instance.rs` only knows "show the hub / open a project / quit", so the menu has its
//! own small channel in the same style: a request file in `<data>\explorer\requests\` (one hub
//! tool id per line) and the auto-reset event `Local\Kinora.Explorer.Wake`, waited on by a
//! blocked thread of the explorer module (no polling). When Kinora is not running, the command
//! line starts `kinora.exe --startup` and the module picks the request up when it starts.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use kinora_shell_core::util;

/// Wake event of the explorer module.
pub const EVENT: &str = "Local\\Kinora.Explorer.Wake";

/// `SECURITY_ATTRIBUTES*` for the wake event (0 = default). Set by the app before the module
/// starts when it runs elevated; the pointee must live for the whole process.
static EVENT_SA: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Give the wake event a security descriptor (`SECURITY_ATTRIBUTES` pointer living for the
/// process), so normal launches can reach an elevated Kinora.
pub fn set_event_security(sa: usize) {
    EVENT_SA.store(sa, std::sync::atomic::Ordering::SeqCst);
}
/// Single-instance mutex of Kinora (`app/src/instance.rs`).
pub const INSTANCE_MUTEX: &str = "Local\\Kinora.Instance";
/// Requests older than this when Kinora starts are dropped.
pub const MAX_AGE: Duration = Duration::from_secs(60);

/// `<data>\explorer`.
pub fn dir() -> PathBuf {
    util::data_dir().join("explorer")
}

/// `<data>\explorer\requests`.
pub fn requests_dir() -> PathBuf {
    dir().join("requests")
}

/// Write a request file (`ids`: one hub tool id each) into `dir`.
pub fn write_request(dir: &Path, ids: &[String]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let nanos = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let file = dir.join(format!("{nanos:024}-{}.req", std::process::id()));
    util::write_atomic(&file, ids.join("\n").as_bytes())?;
    Ok(file)
}

/// Read and delete every request file in `dir` (oldest first); files older than `max_age` are
/// deleted unread.
pub fn take_requests(dir: &Path, max_age: Duration) -> Vec<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "req"))
        .collect();
    files.sort();
    let mut out = Vec::new();
    for p in files {
        let fresh = std::fs::metadata(&p).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age <= max_age);
        let text = if fresh { util::read_text(&p) } else { None };
        let _ = std::fs::remove_file(&p);
        if let Some(t) = text {
            out.extend(t.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned));
        }
    }
    out
}

/// Act on one request (any thread).
pub fn dispatch(id: &str) {
    use kinora_shell_core::services;
    if id == "hub" {
        services::open_hub();
    } else {
        services::open_tool(id);
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use kinora_shell_core::windows::core::PCWSTR;
    use kinora_shell_core::windows::Win32::Foundation::{CloseHandle, HANDLE};
    use kinora_shell_core::windows::Win32::System::Threading::{
        CreateEventW, OpenEventW, OpenMutexW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
    };
    use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

    /// Set the module's wake event. False when no Kinora module is listening.
    pub fn wake() -> bool {
        let name = util::wide(EVENT);
        let Ok(h) = (unsafe { OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(name.as_ptr())) }) else { return false };
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let ok = SetEvent(h).is_ok();
            let _ = CloseHandle(h);
            ok
        }
    }

    /// Is a Kinora instance running (maybe still starting)?
    pub fn kinora_running() -> bool {
        let name = util::wide(INSTANCE_MUTEX);
        match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) } {
            Ok(h) => {
                unsafe {
                    let _ = CloseHandle(h);
                }
                true
            }
            Err(_) => false,
        }
    }

    /// Listener of the running Kinora: handles pending requests now, then each time the event
    /// is set, until [`Listener::stop`].
    pub struct Listener {
        stop: Arc<AtomicBool>,
        event: Arc<AtomicIsize>,
    }

    impl Listener {
        /// Start the thread (`f` gets every tool id).
        pub fn start(f: impl Fn(&str) + Send + 'static) -> Option<Listener> {
            let name = util::wide(EVENT);
            // While Kinora runs as administrator the app provides a descriptor that lets normal
            // (medium integrity) menu launches open the event; otherwise the default applies.
            let sa = EVENT_SA.load(std::sync::atomic::Ordering::SeqCst) as *const kinora_shell_core::windows::Win32::Security::SECURITY_ATTRIBUTES;
            let ev = match unsafe { CreateEventW((!sa.is_null()).then_some(sa), false, false, PCWSTR(name.as_ptr())) } {
                Ok(h) => h,
                Err(e) => {
                    util::log(format!("explorer: no wake event ({e}); menu requests cannot reach Kinora"));
                    return None;
                }
            };
            let stop = Arc::new(AtomicBool::new(false));
            let event = Arc::new(AtomicIsize::new(ev.0 as isize));
            let (s2, e2) = (stop.clone(), event.clone());
            let spawned = std::thread::Builder::new().name("kinora-explorer".into()).spawn(move || {
                let h = HANDLE(e2.load(Ordering::SeqCst) as *mut _);
                // Requests written while Kinora was starting.
                for id in take_requests(&requests_dir(), MAX_AGE) {
                    f(&id);
                }
                loop {
                    unsafe { WaitForSingleObject(h, INFINITE) };
                    if s2.load(Ordering::SeqCst) {
                        break;
                    }
                    for id in take_requests(&requests_dir(), MAX_AGE) {
                        f(&id);
                    }
                }
                unsafe {
                    let _ = CloseHandle(h);
                }
            });
            if spawned.is_err() {
                unsafe {
                    let _ = CloseHandle(ev);
                }
                return None;
            }
            Some(Listener { stop, event })
        }

        /// Ask the thread to end (it closes the event itself).
        pub fn stop(self) {
            self.stop.store(true, Ordering::SeqCst);
            unsafe {
                let _ = SetEvent(HANDLE(self.event.load(Ordering::SeqCst) as *mut _));
            }
        }
    }
}

#[cfg(windows)]
pub use win::{kinora_running, wake, Listener};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_files_roundtrip() {
        let d = std::env::temp_dir().join(format!("kinora-explorer-ipc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        write_request(&d, &["rename:C:\\a b\\ملف.txt|D:\\x".into(), "hub".into()]).unwrap();
        write_request(&d, &["diskmap:C:\\".into()]).unwrap();
        let got = take_requests(&d, MAX_AGE);
        assert_eq!(got, vec!["rename:C:\\a b\\ملف.txt|D:\\x".to_string(), "hub".into(), "diskmap:C:\\".into()]);
        assert!(take_requests(&d, MAX_AGE).is_empty(), "files are consumed");
        // stale files are dropped unread
        let f = write_request(&d, &["hub".into()]).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert!(take_requests(&d, Duration::from_millis(1)).is_empty());
        assert!(!f.exists());
        let _ = std::fs::remove_dir_all(&d);
    }
}
