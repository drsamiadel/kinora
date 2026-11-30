//! Single instance, a tiny IPC between `kinora.exe` launches, and "Start with Windows".
//!
//! * The first Kinora owns the named mutex `Local\Kinora.Instance` and waits on the auto-reset
//!   event `Local\Kinora.Instance.Wake` (a blocked thread, no polling).
//! * A later launch (`kinora.exe`, `kinora.exe <project>`, `kinora.exe --quit`) writes one
//!   request file to `<data>\ipc\`, sets the event and exits. The first instance reads and
//!   deletes the files and acts on them.

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use kinora_shell_core::util;
use kinora_shell_core::windows::core::PCWSTR;
use kinora_shell_core::windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE};
use kinora_shell_core::windows::Win32::System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
use kinora_shell_core::windows::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject, INFINITE};
use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

const MUTEX: &str = "Local\\Kinora.Instance";
const EVENT: &str = "Local\\Kinora.Instance.Wake";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Kinora";

static MUTEX_HANDLE: AtomicIsize = AtomicIsize::new(0);

/// What a second launch asks the running Kinora to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Show the hub (plain second launch).
    Hub,
    /// Open a project folder in the editor.
    Open(String),
    /// Quit (`kinora.exe --quit`).
    Quit,
    /// A download hand-over (`kinora.exe --download <url>` / `--download-video <url>`): the hub
    /// tool request `download:<url>` / `download-video:<url>` (see `kinora_downloads::take_cli`).
    Download(String),
    /// Play a page's audio (`kinora.exe --listen <url>`, see `kinora_listen::take_cli`).
    Listen(String),
    /// Ask the assistant (`kinora.exe --ask "<text>"`, see `kinora_assistant::take_cli`).
    Ask(String),
}

impl Request {
    fn encode(&self) -> String {
        match self {
            Request::Hub => "hub".into(),
            Request::Open(p) => format!("open\t{p}"),
            Request::Quit => "quit".into(),
            Request::Download(id) => format!("download\t{id}"),
            Request::Listen(url) => format!("listen\t{url}"),
            Request::Ask(text) => format!("ask\t{text}"),
        }
    }
    fn decode(s: &str) -> Option<Request> {
        let s = s.trim_start_matches('\u{feff}').trim_end();
        match s.split_once('\t') {
            Some(("open", p)) if !p.is_empty() => Some(Request::Open(p.to_owned())),
            Some(("download", id)) if kinora_downloads::parse_request(id).is_some() => Some(Request::Download(id.to_owned())),
            Some(("listen", url)) if kinora_listen::is_page_url(url) => Some(Request::Listen(url.to_owned())),
            Some(("ask", text)) if !text.trim().is_empty() => Some(Request::Ask(text.chars().take(2000).collect())),
            _ => match s {
                "hub" => Some(Request::Hub),
                "quit" => Some(Request::Quit),
                _ => None,
            },
        }
    }
}

fn ipc_dir() -> PathBuf {
    util::data_dir().join("ipc")
}

fn wake_event() -> Option<HANDLE> {
    let name = util::wide(EVENT);
    // Opens the existing event when another instance created it. While elevated, created
    // so that normal launches may still set it (see `elevation::instance_sa`).
    let sa = crate::elevation::instance_sa().map(|s| s.as_ptr());
    unsafe { CreateEventW(sa, false, false, PCWSTR(name.as_ptr())) }.ok()
}

/// Try to become the running instance. `false` = another Kinora is already running.
pub fn acquire() -> bool {
    let name = util::wide(MUTEX);
    let sa = crate::elevation::instance_sa().map(|s| s.as_ptr());
    let h = match unsafe { CreateMutexW(sa, false, PCWSTR(name.as_ptr())) } {
        Ok(h) => h,
        // An elevated Kinora (older build, default security) owns it: it is running.
        Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => return false,
        Err(_) => return true, // cannot tell: behave as the only instance
    };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // Not ours: close it, or a `--replace` start that retries would keep the object alive
        // after the old Kinora quit and never become the instance.
        unsafe {
            let _ = CloseHandle(h);
        }
        return false;
    }
    // Kept open for the life of the process (released by Windows at exit).
    MUTEX_HANDLE.store(h.0 as isize, Ordering::SeqCst);
    // Stale requests from a previous run must not act now (e.g. an old "quit").
    if let Ok(rd) = std::fs::read_dir(ipc_dir()) {
        for e in rd.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
    true
}

/// Send a request to the running instance. Returns false when none answers.
pub fn send(req: &Request) -> bool {
    let dir = ipc_dir();
    let _ = std::fs::create_dir_all(&dir);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let file = dir.join(format!("{nanos}-{}.cmd", std::process::id()));
    if util::write_atomic(&file, req.encode().as_bytes()).is_err() {
        return false;
    }
    let Some(ev) = wake_event() else { return false };
    unsafe {
        // Let the running instance bring its window to the front.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        SetEvent(ev).is_ok()
    }
}

/// Start the listener thread of the running instance; `f` runs on that thread for every
/// request (forward it to the UI).
pub fn listen(f: impl Fn(Request) + Send + 'static) {
    let Some(ev) = wake_event() else {
        util::log("instance: no wake event; second launches cannot reach this one");
        crate::trace("instance: no wake event");
        return;
    };
    crate::trace(&format!("instance listener ready, ipc={}", ipc_dir().display()));
    let ev = ev.0 as isize;
    let _ = std::thread::Builder::new().name("kinora-instance".into()).spawn(move || loop {
        unsafe { WaitForSingleObject(HANDLE(ev as *mut _), INFINITE) };
        crate::trace("instance: woke");
        let mut files: Vec<PathBuf> = std::fs::read_dir(ipc_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "cmd"))
            .collect();
        files.sort();
        for p in files {
            let text = util::read_text(&p);
            let _ = std::fs::remove_file(&p);
            if let Some(r) = text.as_deref().and_then(Request::decode) {
                f(r);
            }
        }
    });
}

// ---- Start with Windows ------------------------------------------------------------------

/// Command line written to `HKCU\...\Run`.
fn run_command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" --startup", exe.display()))
}

/// Is Kinora registered to start with Windows?
pub fn autostart_registered() -> bool {
    util::reg_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).is_some()
}

/// Add / remove the `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` entry.
pub fn set_autostart(on: bool) {
    let key = util::wide(RUN_KEY);
    let name = util::wide(RUN_VALUE);
    unsafe {
        if on {
            let Some(cmd) = run_command() else { return };
            if util::reg_string(HKEY_CURRENT_USER, RUN_KEY, RUN_VALUE).as_deref() == Some(cmd.as_str()) {
                return;
            }
            let w = util::wide(&cmd);
            let r = RegSetKeyValueW(
                HKEY_CURRENT_USER,
                PCWSTR(key.as_ptr()),
                PCWSTR(name.as_ptr()),
                REG_SZ.0,
                Some(w.as_ptr() as *const _),
                (w.len() * 2) as u32,
            );
            if r.is_err() {
                util::log(format!("autostart: could not write the Run entry ({r:?})"));
            }
        } else if autostart_registered() {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr()), PCWSTR(name.as_ptr()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip() {
        for r in [Request::Hub, Request::Quit, Request::Open(r"C:\Users\x\Videos\Kinora\rec 1".into()), Request::Download("download:https://example.com/a.zip".into())] {
            assert_eq!(Request::decode(&r.encode()), Some(r));
        }
        assert_eq!(Request::decode("nope"), None);
        assert_eq!(Request::decode("open\t"), None);
        assert_eq!(Request::decode("download\tfile:///C:/x"), None);
        let l = Request::Listen("https://www.youtube.com/watch?v=x".into());
        assert_eq!(Request::decode(&l.encode()), Some(l));
        assert_eq!(Request::decode("listen\tjavascript:x"), None);
    }
}
