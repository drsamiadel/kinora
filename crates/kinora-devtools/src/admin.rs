//! The elevated helper and the Ctrl+C helper.
//!
//! * `kinora.exe --devtools-admin <request.json> <result.json>` applies one [`Op`] (write the
//!   hosts file, set / delete a system environment variable) with administrator rights. The app
//!   starts it through one UAC prompt ([`run_op`]) only when it is not elevated itself.
//! * `kinora.exe --devtools-ctrlc <pid>` (not elevated, no window) attaches to the console of a
//!   dev server and sends it Ctrl+C, the polite way to stop `npm run dev` & co.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::envvars::{self, Scope, Value};
use crate::hosts;
use kinora_startup::util::{self as su, quote_arg, Elevated};

/// Command-line switch of the elevated helper.
pub const ARG: &str = "--devtools-admin";
/// Command-line switch of the Ctrl+C helper.
pub const CTRLC_ARG: &str = "--devtools-ctrlc";

/// A change that needs administrator rights.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Op {
    /// Replace the hosts file with this text.
    WriteHosts {
        /// New file text.
        content: String,
    },
    /// Set (Some) or delete (None) a system environment variable.
    SetSystemEnv {
        /// Variable name.
        name: String,
        /// New value.
        value: Option<Value>,
    },
}

#[derive(Serialize, Deserialize, Default)]
struct Response {
    ok: bool,
    error: String,
}

/// Apply in this process (needs the rights already).
pub fn apply(op: &Op) -> Result<(), String> {
    match op {
        Op::WriteHosts { content } => hosts::write(content).map_err(|e| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                "Access denied".to_owned()
            } else {
                e.to_string()
            }
        }),
        Op::SetSystemEnv { name, value } => envvars::set_now(Scope::System, name, value.as_ref()),
    }
}

/// Result of [`run_op`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Done.
    Done,
    /// The user declined the UAC prompt.
    Declined,
    /// Failed (English text).
    Failed(String),
}

/// Apply a change: directly when Kinora is elevated, else through the elevated helper (one UAC
/// prompt). Worker threads only.
pub fn run_op(op: &Op) -> Outcome {
    if su::elevated() {
        return match apply(op) {
            Ok(()) => Outcome::Done,
            Err(e) => Outcome::Failed(e),
        };
    }
    let dir = kinora_shell_core::util::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let n = su::unix_now();
    let req = dir.join(format!("devtools-op-{}-{n}.json", std::process::id()));
    let res = dir.join(format!("devtools-res-{}-{n}.json", std::process::id()));
    if std::fs::write(&req, serde_json::to_vec(op).unwrap_or_default()).is_err() {
        return Outcome::Failed("Could not write the request".into());
    }
    let args = format!("{ARG} {} {}", quote_arg(&req.to_string_lossy()), quote_arg(&res.to_string_lossy()));
    let r = su::run_elevated_self(&args, Duration::from_secs(60));
    let _ = std::fs::remove_file(&req);
    let out: Option<Response> = std::fs::read(&res).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let _ = std::fs::remove_file(&res);
    match (r, out) {
        (Elevated::Declined, _) => Outcome::Declined,
        (_, Some(o)) if o.ok => Outcome::Done,
        (_, Some(o)) => Outcome::Failed(o.error),
        (_, None) => Outcome::Failed("The administrator helper did not finish".into()),
    }
}

/// Ask a console program to stop with Ctrl+C (through a short-lived helper process, so Kinora's
/// own console state is never touched). True when the helper ran and reported success.
pub fn send_ctrl_c(pid: u32) -> bool {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let Ok(mut child) = std::process::Command::new(su::self_exe()).arg(CTRLC_ARG).arg(pid.to_string()).creation_flags(DETACHED_PROCESS).spawn() else {
        return false;
    };
    let t0 = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => return st.success(),
            Ok(None) if t0.elapsed() < Duration::from_secs(4) => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                return false;
            }
        }
    }
}

fn ctrl_c_main(pid: u32) -> i32 {
    use windows::Win32::System::Console::*;
    if pid == 0 || pid == std::process::id() {
        return 2;
    }
    unsafe {
        let _ = FreeConsole();
        if AttachConsole(pid).is_err() {
            return 1;
        }
        // Ignore the Ctrl+C ourselves, then send it to every process of that console.
        let _ = SetConsoleCtrlHandler(None, true);
        let ok = GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0).is_ok();
        std::thread::sleep(Duration::from_millis(200));
        let _ = FreeConsole();
        if ok {
            0
        } else {
            1
        }
    }
}

/// Command line of the helpers. Call from `main` with the full argument list (program name
/// first) before the UI starts; `None` when the arguments are not this crate's.
///
/// ```ignore
/// if let Some(rc) = kinora_devtools::cli(&full) { std::process::exit(rc) }
/// ```
pub fn cli(args: &[String]) -> Option<i32> {
    match args.get(1).map(String::as_str) {
        Some(CTRLC_ARG) => Some(ctrl_c_main(args.get(2).and_then(|p| p.parse().ok()).unwrap_or(0))),
        Some(ARG) => {
            let (Some(req), Some(out)) = (args.get(2), args.get(3)) else { return Some(2) };
            let mut res = Response::default();
            match std::fs::read(req).ok().and_then(|b| serde_json::from_slice::<Op>(&b).ok()) {
                Some(op) => match apply(&op) {
                    Ok(()) => res.ok = true,
                    Err(e) => res.error = e,
                },
                None => res.error = "bad request".into(),
            }
            let _ = std::fs::write(out, serde_json::to_vec(&res).unwrap_or_default());
            Some(if res.ok { 0 } else { 1 })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_our_args() {
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), "--startup-admin".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), ARG.into()]), Some(2));
        assert_eq!(cli(&["kinora.exe".into(), CTRLC_ARG.into(), "0".into()]), Some(2));
    }

    #[test]
    fn op_json_round_trip() {
        let ops = [
            Op::WriteHosts { content: "127.0.0.1 a.test\r\n".into() },
            Op::SetSystemEnv { name: "Path".into(), value: Some(Value { text: "C:\\x;%Y%".into(), expand: true }) },
            Op::SetSystemEnv { name: "OLD".into(), value: None },
        ];
        for op in ops {
            let j = serde_json::to_string(&op).unwrap();
            assert_eq!(serde_json::from_str::<Op>(&j).unwrap(), op);
        }
    }
}
