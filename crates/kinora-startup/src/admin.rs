//! The elevated helper: `kinora.exe --startup-admin <request.json> <result.json>` applies one
//! [`Op`] with administrator rights and writes back the undo steps. The app starts it through
//! one UAC prompt ([`run_op`]) only for changes that need it (HKLM, the all-users Startup
//! folder, services, tasks owned by the system).

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ops::{self, Op, OpError, Undo};
use crate::util::{self, quote_arg, Elevated};

/// Command-line switch of the helper.
pub const ARG: &str = "--startup-admin";

#[derive(Serialize, Deserialize)]
struct Request {
    op: Op,
    backup_dir: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Response {
    ok: bool,
    denied: bool,
    error: String,
    undo: Vec<Undo>,
}

/// Result of running a change.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    /// Done; undo steps.
    Done(Vec<Undo>),
    /// The user declined the UAC prompt.
    Declined,
    /// Failed (English text).
    Failed(String),
}

/// Run a change: in this process when it has the rights, else through the elevated helper.
/// Worker threads only (may wait for a UAC prompt).
pub fn run_op(op: &Op) -> Outcome {
    let backup = ops::backup_dir();
    if util::elevated() || !op.needs_admin() {
        match ops::apply(op, &backup) {
            Ok(u) => return Outcome::Done(u),
            Err(OpError::Denied) if !util::elevated() => {}
            Err(OpError::Denied) => return Outcome::Failed("Access denied".into()),
            Err(OpError::Failed(e)) => return Outcome::Failed(e),
        }
    }
    run_elevated(op, &backup)
}

fn run_elevated(op: &Op, backup: &Path) -> Outcome {
    let dir = kinora_shell_core::util::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let n = util::unix_now();
    let req_path = dir.join(format!("startup-op-{}-{n}.json", std::process::id()));
    let res_path = dir.join(format!("startup-res-{}-{n}.json", std::process::id()));
    let req = Request { op: op.clone(), backup_dir: backup.to_string_lossy().to_string() };
    if std::fs::write(&req_path, serde_json::to_vec(&req).unwrap_or_default()).is_err() {
        return Outcome::Failed("Could not write the request".into());
    }
    let args = format!("{ARG} {} {}", quote_arg(&req_path.to_string_lossy()), quote_arg(&res_path.to_string_lossy()));
    let r = util::run_elevated_self(&args, Duration::from_secs(120));
    let _ = std::fs::remove_file(&req_path);
    let res: Option<Response> = std::fs::read(&res_path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    let _ = std::fs::remove_file(&res_path);
    match (r, res) {
        (Elevated::Declined, _) => Outcome::Declined,
        (_, Some(res)) if res.ok => Outcome::Done(res.undo),
        (_, Some(res)) => Outcome::Failed(if res.denied { "Access denied".into() } else { res.error }),
        (_, None) => Outcome::Failed("The administrator helper did not finish".into()),
    }
}

/// Command line of the helper. Call from `main` with the full argument list (program name
/// first), before the UI starts:
///
/// ```ignore
/// let full: Vec<String> = std::env::args().collect();
/// if let Some(rc) = kinora_startup::cli(&full) { std::process::exit(rc) }
/// ```
///
/// Returns `None` when the arguments are not this crate's. Exit code 0 = applied.
///
/// Also handles `--startup-restore <list>`: the watchdog's crash restore of processes Kinora
/// suspended or lowered ([`crate::actions::restore_from_arg`]).
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) == Some(crate::actions::RESTORE_ARG) {
        crate::actions::restore_from_arg(args.get(2).map(String::as_str).unwrap_or(""));
        return Some(0);
    }
    if args.get(1).map(String::as_str) != Some(ARG) {
        return None;
    }
    let (Some(req), Some(out)) = (args.get(2), args.get(3)) else { return Some(2) };
    let co = util::com_init();
    let mut res = Response::default();
    match std::fs::read(req).ok().and_then(|b| serde_json::from_slice::<Request>(&b).ok()) {
        Some(r) => match ops::apply(&r.op, &PathBuf::from(&r.backup_dir)) {
            Ok(u) => {
                res.ok = true;
                res.undo = u;
            }
            Err(OpError::Denied) => res.denied = true,
            Err(OpError::Failed(e)) => res.error = e,
        },
        None => res.error = "bad request".into(),
    }
    let _ = std::fs::write(out, serde_json::to_vec(&res).unwrap_or_default());
    if co {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
    Some(if res.ok { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_our_args() {
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), "--clean-admin".into(), "auto".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), ARG.into()]), Some(2));
    }
}
