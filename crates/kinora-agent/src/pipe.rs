//! `\\.\pipe\Kinora.Agent`: the running Kinora serves the agent tools to `kinora.exe --mcp`
//! (started by Claude Desktop / Claude Code / any MCP client), so every action happens in the
//! user's session and UI.
//!
//! ```text
//! MCP client ──stdio (JSON-RPC lines)──► kinora.exe --mcp ──\\.\pipe\Kinora.Agent──► running Kinora
//!                                          reads %APPDATA%\Kinora\agent-token        checks the token,
//!                                          starts Kinora when needed                 asks the user (Confirm tools)
//! ```
//!
//! Security: the pipe is created exactly like the browser bridge's (`kinora_bridge::pipe`): the
//! DACL grants only the current user (and SYSTEM), a medium mandatory label lets a normal MCP
//! client reach an elevated Kinora, remote clients are rejected, and the first instance is
//! created with `FILE_FLAG_FIRST_PIPE_INSTANCE`. The client executable is **not** checked (MCP
//! clients are other programs); instead every request carries the per-install random token
//! stored in `%APPDATA%\Kinora\agent-token` ([`token`]), compared in constant time. Confirm
//! tools still need the user's OK on screen ([`crate::confirm`]) and the Settings switch.
//!
//! Requests (framing of `kinora_bridge::frame`: 4-byte little-endian length + JSON):
//! `{"token": "…", "method": "ping"}` → `{"ok": true, "version": "…"}`;
//! `{"token": "…", "method": "call", "name": "start_timer", "args": {…}}` →
//! `{"ok": true, "result": {…}}` or `{"ok": false, "error": "…"}`.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kinora_bridge::pipe::{self as bp, CallError};
use kinora_shell_core::util;
use serde_json::{json, Value};

/// Name of the agent pipe.
pub const PIPE_NAME: &str = r"\\.\pipe\Kinora.Agent";
/// Token file name in Kinora's data folder.
pub const TOKEN_FILE: &str = "agent-token";
/// How long `--mcp` waits for a Kinora it started.
const START_WAIT: Duration = Duration::from_secs(40);
/// … for a Kinora that is already starting.
const RUNNING_WAIT: Duration = Duration::from_secs(20);

/// `%APPDATA%\Kinora\agent-token`.
pub fn token_path() -> PathBuf {
    util::data_dir().join(TOKEN_FILE)
}

fn valid_token(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The per-install token: read it, or create it (64 hex characters, 256 random bits). The file
/// is created exclusively, so two processes starting at once agree on one token.
pub fn token() -> Result<String, String> {
    let p = token_path();
    if let Some(t) = util::read_text(&p).map(|t| t.trim().to_owned()).filter(|t| valid_token(t)) {
        return Ok(t);
    }
    let bytes = crate::sysinfo::random_bytes(32).ok_or("no random numbers")?;
    let t: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
        Ok(mut f) => {
            f.write_all(t.as_bytes()).map_err(|e| e.to_string())?;
            Ok(t)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Created a moment ago by the other side, or an invalid file: re-read / replace.
            std::thread::sleep(Duration::from_millis(50));
            match util::read_text(&p).map(|t| t.trim().to_owned()).filter(|t| valid_token(t)) {
                Some(t) => Ok(t),
                None => {
                    util::write_atomic(&p, t.as_bytes()).map_err(|e| e.to_string())?;
                    Ok(t)
                }
            }
        }
        Err(e) => Err(format!("cannot write {}: {e}", p.display())),
    }
}

/// Make a new token (old MCP configurations keep working: `--mcp` reads the file each start;
/// a running `--mcp` session is refused until it restarts).
pub fn regenerate_token() -> Result<String, String> {
    let _ = std::fs::remove_file(token_path());
    token()
}

/// Constant-time comparison.
pub fn same_token(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn fail(e: impl Into<String>) -> Value {
    json!({"ok": false, "error": e.into()})
}

/// Answer one pipe request (connection thread of the running Kinora). `expected` = the token;
/// `call` runs a tool (confirmation included).
pub fn handle(req: &Value, expected: &str, call: &dyn Fn(&str, &Value) -> Result<Value, String>) -> Value {
    let tok = req.get("token").and_then(Value::as_str).unwrap_or("");
    if expected.is_empty() || !same_token(tok, expected) {
        util::log("agent: refused a pipe request with a wrong token");
        return json!({"ok": false, "error": "forbidden: wrong agent token (restart the MCP client)", "code": "forbidden"});
    }
    match req.get("method").and_then(Value::as_str) {
        Some("ping") => json!({"ok": true, "version": env!("CARGO_PKG_VERSION")}),
        Some("call") => {
            let Some(name) = req.get("name").and_then(Value::as_str) else { return fail("name is required") };
            let args = req.get("args").cloned().unwrap_or(Value::Null);
            match call(name, &args) {
                Ok(v) => json!({"ok": true, "result": v}),
                Err(e) => fail(e),
            }
        }
        _ => fail("unknown method"),
    }
}

/// What the running Kinora does with a call: the full flow with the on-screen confirmation.
pub fn run_call(name: &str, args: &Value) -> Result<Value, String> {
    crate::execute_with(name, args, crate::confirm::ask)
}

/// The pipe server (in the running Kinora).
pub struct Server(bp::Server);

impl Server {
    /// Serve `name` with `token`. `None` when the pipe cannot be created (another Kinora).
    pub fn start(name: &str, token: String, call: fn(&str, &Value) -> Result<Value, String>) -> Option<Server> {
        let handler: bp::Handler = Arc::new(move |v: Value| handle(&v, &token, &call));
        bp::Server::start(name, false, handler).map(Server)
    }

    /// Stop listening.
    pub fn stop(self) {
        self.0.stop();
    }
}

// ---- client (`kinora.exe --mcp`) ---------------------------------------------------------------

fn wait_for_pipe(limit: Duration) -> bool {
    let t = Instant::now();
    while t.elapsed() < limit {
        if bp::available(PIPE_NAME) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// Does Kinora's single-instance mutex exist?
fn kinora_running() -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name = util::wide("Local\\Kinora.Instance");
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

/// Start Kinora in the background (no window) unless it runs, and wait for its agent pipe.
pub fn ensure_running() -> Result<(), String> {
    if bp::available(PIPE_NAME) {
        return Ok(());
    }
    if kinora_running() {
        return if wait_for_pipe(RUNNING_WAIT) {
            Ok(())
        } else {
            Err("Kinora is running but its AI tools are off (Settings → Agent → Let Claude use Kinora), or Kinora needs an update.".into())
        };
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe).arg("--startup").spawn().map_err(|e| format!("could not start Kinora: {e}"))?;
    if wait_for_pipe(START_WAIT) {
        Ok(())
    } else {
        Err("Kinora did not start in time".into())
    }
}

/// Send one request to the running Kinora (starting it when needed).
pub fn request(req: &Value) -> Result<Value, String> {
    request_to(PIPE_NAME, req, true)
}

fn request_to(name: &str, req: &Value, start: bool) -> Result<Value, String> {
    if start {
        ensure_running()?;
    }
    for attempt in 0..2 {
        match bp::call(name, req) {
            Ok(v) => return Ok(v),
            Err(CallError::NotRunning) if attempt == 0 && start => ensure_running()?,
            Err(CallError::NotRunning) => return Err("Kinora is not running".into()),
            Err(CallError::Failed(e)) => return Err(e),
        }
    }
    Err("Kinora is not running".into())
}

/// One tool call through the pipe: the answer's result, or its error text.
pub fn call_remote(pipe: &str, token: &str, name: &str, args: &Value, start: bool) -> Result<Value, String> {
    let v = request_to(pipe, &json!({"token": token, "method": "call", "name": name, "args": args}), start)?;
    if v.get("ok").and_then(Value::as_bool) == Some(true) {
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    } else {
        Err(v.get("error").and_then(Value::as_str).unwrap_or("Kinora sent an unexpected answer").to_owned())
    }
}

/// `kinora.exe --mcp`: MCP over stdin / stdout; every `tools/call` goes to the running Kinora.
pub fn run_mcp_stdio() -> i32 {
    util::log("agent: --mcp session started");
    let backend = |name: &str, args: &Value| -> Result<Value, String> {
        let tok = token()?;
        call_remote(PIPE_NAME, &tok, name, args, true)
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let r = crate::mcp::serve(stdin.lock(), stdout.lock(), backend);
    util::log(format!("agent: --mcp session ended ({r:?})"));
    i32::from(r.is_err())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_call(name: &str, args: &Value) -> Result<Value, String> {
        match name {
            "start_timer" => Ok(json!({"minutes": args["minutes"]})),
            _ => Err(crate::DECLINED.into()),
        }
    }

    #[test]
    fn tokens() {
        assert!(same_token("abc", "abc"));
        assert!(!same_token("abc", "abd"));
        assert!(!same_token("abc", "abcd"));
        assert!(valid_token(&"a1".repeat(32)));
        assert!(!valid_token("short"));
    }

    #[test]
    fn handler_checks_the_token() {
        let good = "f".repeat(64);
        let r = handle(&json!({"token": "0".repeat(64), "method": "call", "name": "start_timer", "args": {"minutes": 1}}), &good, &fake_call);
        assert_eq!(r["ok"], false);
        assert_eq!(r["code"], "forbidden");
        let r = handle(&json!({"method": "ping"}), &good, &fake_call);
        assert_eq!(r["code"], "forbidden");
        // an empty expected token never matches (server without a token file)
        assert_eq!(handle(&json!({"token": "", "method": "ping"}), "", &fake_call)["code"], "forbidden");
        assert_eq!(handle(&json!({"token": good, "method": "ping"}), &good, &fake_call)["ok"], true);
        let r = handle(&json!({"token": good, "method": "call", "name": "start_timer", "args": {"minutes": 3}}), &good, &fake_call);
        assert_eq!(r["result"]["minutes"], 3);
        let r = handle(&json!({"token": good, "method": "call", "name": "delete_file", "args": {}}), &good, &fake_call);
        assert_eq!(r["error"], crate::DECLINED);
    }

    #[test]
    fn pipe_roundtrip_and_token_mismatch() {
        let name = format!(r"\\.\pipe\Kinora.Agent.Test.{}", std::process::id());
        let good = "a".repeat(64);
        let server = Server::start(&name, good.clone(), fake_call).expect("server");
        assert_eq!(call_remote(&name, &good, "start_timer", &json!({"minutes": 7}), false).unwrap()["minutes"], 7);
        let e = call_remote(&name, &"b".repeat(64), "start_timer", &json!({"minutes": 7}), false).unwrap_err();
        assert!(e.starts_with("forbidden"), "{e}");
        assert_eq!(call_remote(&name, &good, "delete_file", &json!({}), false).unwrap_err(), crate::DECLINED);
        server.stop();
        assert!(call_remote(&name, &good, "start_timer", &json!({"minutes": 7}), false).is_err());
    }
}
