//! The native messaging host: `kinora.exe --native-host` / `kinora.exe chrome-extension://<id>/ …`
//! (how Chrome and Edge start it). Reads framed requests from stdin, validates them strictly,
//! forwards the canonical form to the running Kinora over [`crate::pipe`] (starting Kinora when
//! it is not running) and writes the answer to stdout. One process per browser connection;
//! it exits when the browser closes stdin. A `chrome.runtime.connectNative` port keeps one host
//! alive while the extension's push channel is open: it forwards `wait_config` long polls one
//! after the other (each answered by Kinora within [`message::WAIT_MAX_SECS`]).

use std::io::Write;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::frame::{self, FrameError};
use crate::message::{self, Kind, Request};
use crate::pipe::{self, CallError};

/// How long to wait for a Kinora that was just started.
const START_WAIT: Duration = Duration::from_secs(25);
/// How long to wait for a running Kinora whose bridge is not listening yet (still starting).
const RUNNING_WAIT: Duration = Duration::from_secs(10);

/// Is the browser that started us allowed? (`None` = started by hand with `--native-host`.)
pub fn origin_allowed(origin: Option<&str>) -> bool {
    origin.is_none_or(|o| o.trim_end_matches('/') == crate::register::origin().trim_end_matches('/'))
}

/// Run the host until stdin closes. Returns the process exit code.
pub fn run(origin: Option<&str>) -> i32 {
    if !origin_allowed(origin) {
        kinora_shell_core::util::log(format!("bridge: native host refused origin {:?}", origin.unwrap_or_default().chars().take(80).collect::<String>()));
        return 3;
    }
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    serve(&mut input, &mut output, &mut |req| forward(&req))
}

/// The host loop over any streams (unit-tested with in-memory streams). `answer` handles a
/// validated request.
pub fn serve(input: &mut impl std::io::Read, output: &mut impl Write, answer: &mut dyn FnMut(Request) -> Value) -> i32 {
    loop {
        let reply = match frame::read_message(input, frame::MAX_IN) {
            Ok(v) => match Request::parse(&v) {
                Ok(req) => answer(req),
                Err(inv) => inv.response(),
            },
            Err(FrameError::Eof) => return 0,
            Err(FrameError::BadJson(e)) => message::error(None, "bad_request", &format!("invalid JSON: {e}")),
            Err(FrameError::TooLarge(n, max)) => {
                // The body was not read: the stream cannot be resynchronized. Answer and stop.
                let _ = frame::write_message(output, &message::error(None, "too_large", &format!("message of {n} bytes is over the {max} byte limit")), frame::MAX_OUT);
                return 1;
            }
            Err(FrameError::Io(_)) => return 1,
        };
        if frame::write_message(output, &message::fit(reply, frame::MAX_OUT), frame::MAX_OUT).is_err() {
            return 1;
        }
    }
}

/// Answer one request through the running Kinora.
pub fn forward(req: &Request) -> Value {
    let running = pipe::available(pipe::PIPE_NAME);
    if req.kind == Kind::Ping && !running {
        return message::ok(&req.id, json!({"running": false, "host_version": env!("CARGO_PKG_VERSION")}));
    }
    // Background requests (config polling, reports) never start Kinora: the extension keeps
    // using its cached config until Kinora runs.
    let passive = req.kind.is_passive();
    if !running && passive {
        return message::error(Some(&req.id), "not_running", "Kinora is not running");
    }
    if !running {
        if let Err(e) = ensure_running() {
            return message::error(Some(&req.id), "not_running", &e);
        }
    }
    let mut tries = 0;
    loop {
        match pipe::call(pipe::PIPE_NAME, &req.to_json()) {
            Ok(v) if v.get("id").and_then(Value::as_str) == Some(req.id.as_str()) || v.get("ok") == Some(&Value::Bool(false)) => return v,
            Ok(_) => return message::error(Some(&req.id), "failed", "Kinora sent an unexpected answer"),
            Err(CallError::NotRunning) if passive => return message::error(Some(&req.id), "not_running", "Kinora is not running"),
            Err(CallError::NotRunning) if tries == 0 => {
                tries += 1;
                if let Err(e) = ensure_running() {
                    return message::error(Some(&req.id), "not_running", &e);
                }
            }
            Err(CallError::NotRunning) => return message::error(Some(&req.id), "not_running", "Kinora is not running"),
            Err(CallError::Failed(e)) => return message::error(Some(&req.id), "failed", &e),
        }
    }
}

fn wait_for_pipe(limit: Duration) -> bool {
    let t = Instant::now();
    while t.elapsed() < limit {
        if pipe::available(pipe::PIPE_NAME) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Start Kinora (in the background, no window) unless it runs, and wait for its bridge.
fn ensure_running() -> Result<(), String> {
    if pipe::available(pipe::PIPE_NAME) {
        return Ok(());
    }
    if kinora_running() {
        // Starting up, or a Kinora without the bridge (older build).
        return if wait_for_pipe(RUNNING_WAIT) { Ok(()) } else { Err("Kinora is running but its browser connection is off. Restart or update Kinora.".into()) };
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe).arg("--startup").spawn().map_err(|e| format!("could not start Kinora: {e}"))?;
    if wait_for_pipe(START_WAIT) {
        Ok(())
    } else {
        Err("Kinora did not start in time".into())
    }
}

/// Does Kinora's single-instance mutex exist?
fn kinora_running() -> bool {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
        let name = kinora_shell_core::util::wide("Local\\Kinora.Instance");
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
    #[cfg(not(windows))]
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frames(msgs: &[Value]) -> Vec<u8> {
        let mut b = Vec::new();
        for m in msgs {
            frame::write_message(&mut b, m, frame::MAX_IN).unwrap();
        }
        b
    }

    fn answers(out: Vec<u8>) -> Vec<Value> {
        let mut c = Cursor::new(out);
        let mut v = Vec::new();
        while let Ok(m) = frame::read_message(&mut c, frame::MAX_OUT) {
            v.push(m);
        }
        v
    }

    #[test]
    fn loop_validates_and_answers_in_order() {
        let input = frames(&[
            json!({"v": 1, "id": "1", "type": "ping"}),
            json!({"v": 1, "id": "2", "type": "download", "url": "file:///C:/Windows/win.ini"}),
            json!({"v": 1, "id": "3", "type": "ai", "action": "summarize", "text": "hello", "lang": "ar"}),
        ]);
        let mut seen = Vec::new();
        let mut out = Vec::new();
        let code = serve(&mut Cursor::new(input), &mut out, &mut |r| {
            seen.push(r.type_name());
            message::ok(&r.id, json!({}))
        });
        assert_eq!(code, 0);
        assert_eq!(seen, vec!["ping", "ai"], "invalid requests never reach Kinora");
        let a = answers(out);
        assert_eq!(a.len(), 3);
        assert_eq!((a[0]["id"].as_str(), a[0]["ok"].as_bool()), (Some("1"), Some(true)));
        assert_eq!((a[1]["id"].as_str(), a[1]["error"].as_str()), (Some("2"), Some("bad_request")));
        assert_eq!(a[2]["id"], "3");
    }

    #[test]
    fn oversize_frame_ends_the_session() {
        let mut input = ((frame::MAX_IN + 1) as u32).to_le_bytes().to_vec();
        input.extend_from_slice(b"{}");
        let mut out = Vec::new();
        let code = serve(&mut Cursor::new(input), &mut out, &mut |_| panic!("not reached"));
        assert_eq!(code, 1);
        assert_eq!(answers(out)[0]["error"], "too_large");
    }

    #[test]
    fn bad_json_is_answered_and_the_loop_goes_on() {
        let mut input = 3u32.to_le_bytes().to_vec();
        input.extend_from_slice(b"{x}");
        input.extend(frames(&[json!({"v": 1, "id": "ok", "type": "ping"})]));
        let mut out = Vec::new();
        assert_eq!(serve(&mut Cursor::new(input), &mut out, &mut |r| message::ok(&r.id, json!({}))), 0);
        let a = answers(out);
        assert_eq!(a[0]["error"], "bad_request");
        assert_eq!(a[1]["id"], "ok");
    }

    #[test]
    fn long_answers_are_cut_to_1mb() {
        let input = frames(&[json!({"v": 1, "id": "t", "type": "ping"})]);
        let mut out = Vec::new();
        serve(&mut Cursor::new(input), &mut out, &mut |r| message::ok(&r.id, json!({"text": "x".repeat(3 << 20)})));
        assert!(out.len() <= frame::MAX_OUT + 4);
        assert_eq!(answers(out)[0]["truncated"], true);
    }

    #[test]
    fn origins() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some(&crate::register::origin())));
        assert!(origin_allowed(Some(&format!("chrome-extension://{}", crate::EXTENSION_ID))));
        assert!(!origin_allowed(Some("chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/")));
        assert!(!origin_allowed(Some("")));
    }
}
