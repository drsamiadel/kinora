//! `\\.\pipe\Kinora.Bridge`: the running Kinora serves it, the native host (`kinora.exe
//! --native-host`, started by the browser) connects, writes one request frame and reads one
//! answer frame ([`crate::frame`] framing).
//!
//! Security: the pipe's DACL grants access only to the current user (and SYSTEM), with a
//! medium mandatory label so a normal native host can reach an elevated Kinora; remote clients
//! are rejected; the first instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE` (no
//! squatting by a second server); and the server only answers clients whose executable is the
//! running `kinora.exe` itself (the native host). Each connection runs on its own thread, at
//! most [`MAX_INSTANCES`] at a time.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::frame::{self, FrameError};

/// Name of Kinora's bridge pipe.
pub const PIPE_NAME: &str = r"\\.\pipe\Kinora.Bridge";
/// Simultaneous connections (each browser profile's push channel holds one while it waits).
pub const MAX_INSTANCES: u32 = 16;

/// Handles one request (any thread) and returns the answer.
pub type Handler = Arc<dyn Fn(Value) -> Value + Send + Sync>;

/// Why [`call`] failed.
#[derive(Debug)]
pub enum CallError {
    /// No Kinora is serving the pipe.
    NotRunning,
    /// Transport / framing error.
    Failed(String),
}

/// Send one request to the running Kinora and wait for its answer.
pub fn call(name: &str, req: &Value) -> Result<Value, CallError> {
    let mut f = open(name)?;
    frame::write_message(&mut f, req, frame::MAX_IN).map_err(|e| CallError::Failed(e.to_string()))?;
    match frame::read_message(&mut f, frame::MAX_OUT) {
        Ok(v) => Ok(v),
        Err(FrameError::Eof) => Err(CallError::Failed("Kinora closed the connection".into())),
        Err(e) => Err(CallError::Failed(e.to_string())),
    }
}

/// Is a Kinora serving `name`? (Does not connect.)
pub fn available(name: &str) -> bool {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::System::Pipes::WaitNamedPipeW;
        let w = kinora_shell_core::util::wide(name);
        // Returns at once when no instance exists; 1 ms when one does but all are busy.
        unsafe { WaitNamedPipeW(PCWSTR(w.as_ptr()), 1).as_bool() || windows::Win32::Foundation::GetLastError() == windows::Win32::Foundation::ERROR_SEM_TIMEOUT }
    }
    #[cfg(not(windows))]
    {
        let _ = name;
        false
    }
}

fn open(name: &str) -> Result<std::fs::File, CallError> {
    // All instances busy (ERROR_PIPE_BUSY = 231): wait a little.
    for _ in 0..100 {
        match std::fs::OpenOptions::new().read(true).write(true).open(name) {
            Ok(f) => return Ok(f),
            Err(e) if e.raw_os_error() == Some(231) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(CallError::NotRunning),
            Err(e) => return Err(CallError::Failed(e.to_string())),
        }
    }
    Err(CallError::Failed("Kinora is busy".into()))
}

/// Serve one connection: read a request, answer it.
fn serve(mut stream: impl Read + Write, handler: &Handler) {
    let answer = match frame::read_message(&mut stream, frame::MAX_IN) {
        Ok(v) => handler(v),
        Err(FrameError::Eof) => return,
        Err(FrameError::TooLarge(n, max)) => crate::message::error(None, "too_large", &format!("message of {n} bytes is over the {max} byte limit")),
        Err(FrameError::BadJson(e)) => crate::message::error(None, "bad_request", &format!("invalid JSON: {e}")),
        Err(FrameError::Io(_)) => return,
    };
    let answer = crate::message::fit(answer, frame::MAX_OUT);
    let _ = frame::write_message(&mut stream, &answer, frame::MAX_OUT);
}

#[cfg(windows)]
mod win {
    use super::*;
    use kinora_shell_core::util;
    use std::os::windows::io::FromRawHandle;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows::Win32::Security::{GetTokenInformation, TokenUser, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::Storage::FileSystem::{FlushFileBuffers, FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

    /// String SID of the user running this process.
    pub fn user_sid() -> Option<String> {
        unsafe {
            let mut tok = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
            let mut len = 0u32;
            let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let r = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), len, &mut len);
            let _ = CloseHandle(tok);
            r.ok()?;
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            let mut s = PWSTR::null();
            ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
            let out = s.to_string().ok();
            let _ = LocalFree(Some(HLOCAL(s.0 as *mut _)));
            out
        }
    }

    /// SDDL of the pipe: full access for `sid` and SYSTEM only, protected DACL; optionally a
    /// medium "no write up" label (lets a medium native host reach an elevated Kinora).
    pub fn sddl(sid: &str, label: bool) -> String {
        format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY){}", if label { "S:(ML;;NW;;;ME)" } else { "" })
    }

    /// Security descriptor for the pipe (lives for the process).
    fn security() -> Option<usize> {
        static SD: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
        *SD.get_or_init(|| {
            let sid = user_sid()?;
            for label in [true, false] {
                let w = util::wide(&sddl(&sid, label));
                let mut sd = PSECURITY_DESCRIPTOR::default();
                if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w.as_ptr()), SDDL_REVISION_1, &mut sd, None) }.is_ok() {
                    return Some(sd.0 as usize);
                }
            }
            None
        })
    }

    fn create(name: &str, first: bool) -> Result<HANDLE, windows::core::Error> {
        let sd = security().ok_or_else(|| windows::core::Error::new(windows::core::HRESULT(-1), "no security descriptor"))?;
        let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd as *mut _, bInheritHandle: false.into() };
        let w = util::wide(name);
        let mut mode = PIPE_ACCESS_DUPLEX;
        if first {
            mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
        }
        let h = unsafe { CreateNamedPipeW(PCWSTR(w.as_ptr()), mode, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, MAX_INSTANCES, 64 * 1024, 64 * 1024, 0, Some(&sa)) };
        if h.is_invalid() {
            Err(windows::core::Error::from_thread())
        } else {
            Ok(h)
        }
    }

    fn normalize(p: &str) -> String {
        p.strip_prefix(r"\\?\").unwrap_or(p).to_lowercase()
    }

    /// Executable of the client process at the other end of `pipe`.
    fn client_exe(pipe: HANDLE) -> Option<String> {
        unsafe {
            let mut pid = 0u32;
            GetNamedPipeClientProcessId(pipe, &mut pid).ok()?;
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 1024];
            let mut n = buf.len() as u32;
            let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
            let _ = CloseHandle(h);
            r.ok()?;
            Some(util::from_wide(&buf[..n as usize]))
        }
    }

    fn own_exe() -> Option<String> {
        std::env::current_exe().ok().map(|p| normalize(&p.display().to_string()))
    }

    /// The pipe server of the running Kinora.
    pub struct Server {
        stop: Arc<AtomicBool>,
        name: String,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Server {
        /// Serve `name`. `verify_client`: answer only clients running this same executable.
        /// `None` when the pipe cannot be created (another Kinora serves it).
        pub fn start(name: &str, verify_client: bool, handler: Handler) -> Option<Server> {
            let first = match create(name, true) {
                Ok(h) => h,
                Err(e) => {
                    util::log(format!("bridge: cannot create {name}: {e}"));
                    return None;
                }
            };
            let stop = Arc::new(AtomicBool::new(false));
            let (s2, n2) = (stop.clone(), name.to_owned());
            let first = first.0 as isize;
            let thread = std::thread::Builder::new()
                .name("kinora-bridge".into())
                .spawn(move || {
                    let me = own_exe();
                    let mut next = Some(HANDLE(first as *mut _));
                    loop {
                        let h = match next.take() {
                            Some(h) => h,
                            None => match create(&n2, false) {
                                Ok(h) => h,
                                Err(e) if e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                                    if s2.load(Ordering::SeqCst) {
                                        break;
                                    }
                                    std::thread::sleep(Duration::from_millis(100));
                                    continue;
                                }
                                Err(e) => {
                                    util::log(format!("bridge: pipe error: {e}"));
                                    std::thread::sleep(Duration::from_millis(500));
                                    if s2.load(Ordering::SeqCst) {
                                        break;
                                    }
                                    continue;
                                }
                            },
                        };
                        let connected = unsafe { ConnectNamedPipe(h, None) }.is_ok() || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
                        if s2.load(Ordering::SeqCst) {
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            break;
                        }
                        if !connected {
                            unsafe {
                                let _ = CloseHandle(h);
                            }
                            continue;
                        }
                        let trusted = !verify_client || matches!((client_exe(h).map(|p| normalize(&p)), &me), (Some(c), Some(m)) if &c == m);
                        let handler = handler.clone();
                        let raw = h.0 as isize;
                        let spawned = std::thread::Builder::new().name("kinora-bridge-conn".into()).spawn(move || {
                            let h = HANDLE(raw as *mut _);
                            // SAFETY: the connection thread owns the pipe handle; `File` closes it.
                            let mut f = unsafe { std::fs::File::from_raw_handle(h.0) };
                            if trusted {
                                serve(&mut f, &handler);
                            } else {
                                util::log("bridge: refused a pipe client that is not kinora.exe");
                                let _ = frame::write_message(&mut f, &crate::message::error(None, "forbidden", "only Kinora's native host may use this pipe"), frame::MAX_OUT);
                            }
                            unsafe {
                                let _ = FlushFileBuffers(h);
                                let _ = DisconnectNamedPipe(h);
                            }
                            drop(f);
                        });
                        if spawned.is_err() {
                            unsafe {
                                let _ = DisconnectNamedPipe(h);
                                let _ = CloseHandle(h);
                            }
                        }
                    }
                })
                .ok()?;
            Some(Server { stop, name: name.to_owned(), thread: Some(thread) })
        }

        /// Stop listening (open connections finish on their own threads).
        pub fn stop(mut self) {
            self.stop.store(true, Ordering::SeqCst);
            // Wake the blocked ConnectNamedPipe with a throw-away connection.
            let _ = std::fs::OpenOptions::new().read(true).write(true).open(&self.name);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

#[cfg(windows)]
pub use win::{sddl, user_sid, Server};

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sddl_is_user_only() {
        let sid = user_sid().expect("user sid");
        assert!(sid.starts_with("S-1-5-"), "{sid}");
        let s = sddl(&sid, true);
        assert!(s.starts_with("D:P("), "protected DACL");
        assert!(!s.contains(";;;WD)") && !s.contains(";;;AU)") && !s.contains(";;;BU)"), "no Everyone / Authenticated Users / Users");
        assert!(s.contains(&format!("(A;;GA;;;{sid})")));
    }

    #[test]
    fn server_roundtrip() {
        let name = format!(r"\\.\pipe\Kinora.Bridge.Test.{}", std::process::id());
        assert!(!available(&name));
        assert!(matches!(call(&name, &json!({})), Err(CallError::NotRunning)));
        let handler: Handler = Arc::new(|v: Value| json!({"echo": v, "ok": true}));
        let server = Server::start(&name, false, handler).expect("server");
        assert!(available(&name));
        // a second server on the same name is refused (FILE_FLAG_FIRST_PIPE_INSTANCE)
        assert!(Server::start(&name, false, Arc::new(|v| v)).is_none());
        let threads: Vec<_> = (0..4)
            .map(|i| {
                let n = name.clone();
                std::thread::spawn(move || call(&n, &json!({"i": i, "t": "مرحبا"})).unwrap())
            })
            .collect();
        for (i, t) in threads.into_iter().enumerate() {
            assert_eq!(t.join().unwrap()["echo"]["i"], i);
        }
        // an answer over 1 MB is cut / refused by the server, never sent
        let big_name = format!("{name}.big");
        let big = Server::start(&big_name, false, Arc::new(|_| json!({"blob": "x".repeat(2 << 20)}))).unwrap();
        assert_eq!(call(&big_name, &json!({})).unwrap()["error"], "too_large");
        big.stop();
        // a verifying server answers a client running its own executable (here: the test binary)
        let v_name = format!("{name}.verify");
        let v = Server::start(&v_name, true, Arc::new(|_| json!({"ok": true}))).unwrap();
        assert_eq!(call(&v_name, &json!({})).unwrap()["ok"], true);
        v.stop();
        server.stop();
        assert!(!available(&name));
    }
}
