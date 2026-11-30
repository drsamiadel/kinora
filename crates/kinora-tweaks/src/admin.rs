//! The elevated helper (`kinora.exe --tweaks-admin …`, one UAC prompt per batch) and the
//! calls that start it.
//!
//! Plans are JSON files in `data_dir`; the helper re-validates everything against the
//! catalogue / the leftover safety rules before touching anything, so a tampered plan can only
//! ever write catalogue values or remove allowed leftovers.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use kinora_clean::fsutil::windows_dir;
use kinora_clean::proc::{self, quote_arg, Elevated};
use kinora_shell_core::util;

use crate::leftovers::{self, Leftover};
use crate::reg::{self, Root, WinReg};
use crate::sys;
use crate::tweaks::{self, Action, AdminOutcome, Write};

/// Command-line switch of the helper.
pub const ARG: &str = "--tweaks-admin";

fn temp_file(kind: &str, ext: &str) -> PathBuf {
    util::data_dir().join(format!("tweaks-{kind}-{}.{ext}", std::process::id()))
}

/// Run the administrator part of a tweak batch through one UAC prompt.
pub fn run_helper(action: Action, ids: &[&'static str], writes: &[Write], restore: bool) -> AdminOutcome {
    let n = writes.len();
    let sid = reg::current_sid();
    // user values go to the user's own hive even when an administrator's password was typed
    let writes: Vec<Write> = writes
        .iter()
        .map(|w| {
            let mut w = w.clone();
            if w.root == Root::Hkcu {
                if let Some(s) = &sid {
                    w.root = Root::Hku(s.clone());
                }
            }
            w
        })
        .collect();
    if writes.iter().any(|w| w.root == Root::Hkcu) {
        return AdminOutcome { results: vec![Some("no user SID".into()); n], ..Default::default() };
    }
    let (plan, out) = (temp_file("plan", "json"), temp_file("out", "json"));
    let Ok(text) = serde_json::to_string(&writes) else { return AdminOutcome { results: vec![Some("plan".into()); n], ..Default::default() } };
    if std::fs::write(&plan, text).is_err() {
        return AdminOutcome { results: vec![Some("cannot write the plan".into()); n], ..Default::default() };
    }
    let _ = std::fs::remove_file(&out);
    let mut args = format!("{ARG} {} {} --plan {} --out {}", action.arg(), ids.join(","), quote_arg(&plan.to_string_lossy()), quote_arg(&out.to_string_lossy()));
    if restore {
        args.push_str(" --restore-point");
    }
    let r = proc::run_elevated_self(&args, Duration::from_secs(20 * 60));
    let _ = std::fs::remove_file(&plan);
    let parsed: Option<AdminOutcome> = util::read_text(&out).and_then(|t| serde_json::from_str(&t).ok());
    let _ = std::fs::remove_file(&out);
    match (r, parsed) {
        (Elevated::Declined, _) => AdminOutcome { declined: true, ..Default::default() },
        (_, Some(o)) if o.results.len() == n => o,
        (Elevated::Exit(2), _) => AdminOutcome { results: vec![Some("plan refused".into()); n], ..Default::default() },
        _ => AdminOutcome { results: vec![Some("the administrator helper failed".into()); n], ..Default::default() },
    }
}

#[derive(Serialize, Deserialize, Default)]
struct LeftoverOut {
    results: Vec<Option<String>>,
}

/// Delete machine-wide leftovers through one UAC prompt. `None` when UAC was declined.
pub fn run_leftovers_helper(items: &[Leftover]) -> Option<Vec<Option<String>>> {
    let n = items.len();
    let (plan, out) = (temp_file("leftovers", "json"), temp_file("leftovers-out", "json"));
    if std::fs::write(&plan, serde_json::to_string(items).unwrap_or_default()).is_err() {
        return Some(vec![Some("cannot write the plan".into()); n]);
    }
    let _ = std::fs::remove_file(&out);
    let args = format!("{ARG} leftovers --plan {} --out {}", quote_arg(&plan.to_string_lossy()), quote_arg(&out.to_string_lossy()));
    let r = proc::run_elevated_self(&args, Duration::from_secs(20 * 60));
    let _ = std::fs::remove_file(&plan);
    let parsed: Option<LeftoverOut> = util::read_text(&out).and_then(|t| serde_json::from_str(&t).ok());
    let _ = std::fs::remove_file(&out);
    match (r, parsed) {
        (Elevated::Declined, _) => None,
        (_, Some(o)) if o.results.len() == n => Some(o.results),
        _ => Some(vec![Some("the administrator helper failed".into()); n]),
    }
}

/// Import every `.reg` backup in `dir` (only files whose keys pass the leftover rules).
pub fn import_backups(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else { return false };
    let reg_exe = windows_dir().join("System32\\reg.exe");
    let mut ok = true;
    let mut any = false;
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().map(|x| !x.eq_ignore_ascii_case("reg")).unwrap_or(true) {
            continue;
        }
        let text = std::fs::read(&p).map(|b| kinora_clean::proc::proc_text(&b)).unwrap_or_default();
        if !leftovers::reg_file_allowed(&text) {
            ok = false;
            continue;
        }
        any = true;
        let r = proc::run(&reg_exe, &format!("import {}", quote_arg(&p.to_string_lossy())), Duration::from_secs(60), None, None, 1 << 16);
        ok &= r.ok();
    }
    ok && any
}

/// Import machine-wide `.reg` backups through one UAC prompt.
pub fn run_reg_import_helper(dir: &str) -> bool {
    proc::run_elevated_self(&format!("{ARG} reg-import {}", quote_arg(dir)), Duration::from_secs(5 * 60)).ok()
}

fn arg_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// Command line of the elevated helper. Call from `main` before the UI starts with the full
/// argument list (program name first):
///
/// ```ignore
/// let args: Vec<String> = std::env::args().collect();
/// if let Some(rc) = kinora_tweaks::cli(&args) { std::process::exit(rc) }
/// ```
///
/// Returns `None` when the arguments are not for this crate. Commands (exit code 0 = all done,
/// 1 = some failed, 2 = refused / bad arguments):
/// * `--tweaks-admin <apply|revert> <id,id,…> --plan <file> --out <file> [--restore-point]`
/// * `--tweaks-admin leftovers --plan <file> --out <file>`
/// * `--tweaks-admin reg-import <backup folder>`
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(ARG) {
        return None;
    }
    let co = unsafe { windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED) }.is_ok();
    let rc = run_cli(args);
    if co {
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
    util::log(format!("tweaks admin helper {:?} → {rc}", args.get(2)));
    Some(rc)
}

fn run_cli(args: &[String]) -> i32 {
    let cmd = args.get(2).map(String::as_str).unwrap_or("");
    match cmd {
        "apply" | "revert" => {
            let action = if cmd == "apply" { Action::Apply } else { Action::Revert };
            let ids: Vec<String> = args.get(3).map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
            let (Some(plan), Some(out)) = (arg_value(args, "--plan"), arg_value(args, "--out")) else { return 2 };
            let writes: Vec<Write> = match util::read_text(Path::new(&plan)).and_then(|t| serde_json::from_str(&t).ok()) {
                Some(w) => w,
                None => return 2,
            };
            if let Err(e) = tweaks::validate(action, &ids, &writes) {
                util::log(format!("tweaks admin helper refused the plan: {e}"));
                return 2;
            }
            let restore = (action == Action::Apply && args.iter().any(|a| a == "--restore-point")).then(|| tweaks::restore_code(sys::create_restore_point()));
            let mut store = WinReg;
            let results: Vec<Option<String>> = writes.iter().map(|w| tweaks::execute(&mut store, w).err()).collect();
            let failed = results.iter().any(Option::is_some);
            let o = AdminOutcome { results, declined: false, restore };
            let _ = std::fs::write(&out, serde_json::to_string(&o).unwrap_or_default());
            i32::from(failed)
        }
        "leftovers" => {
            let (Some(plan), Some(out)) = (arg_value(args, "--plan"), arg_value(args, "--out")) else { return 2 };
            let items: Vec<Leftover> = match util::read_text(Path::new(&plan)).and_then(|t| serde_json::from_str(&t).ok()) {
                Some(w) => w,
                None => return 2,
            };
            // only machine-wide items come here (HKCU would be the administrator's hive)
            let results: Vec<Option<String>> = items
                .iter()
                .map(|l| if l.root == Some(Root::Hkcu) { Some("refused".to_string()) } else { leftovers::delete_one(l).err() })
                .collect();
            let failed = results.iter().any(Option::is_some);
            let _ = std::fs::write(&out, serde_json::to_string(&LeftoverOut { results }).unwrap_or_default());
            i32::from(failed)
        }
        "reg-import" => {
            let Some(dir) = args.get(3) else { return 2 };
            let d = PathBuf::from(dir);
            let inside = d.parent().and_then(|p| p.file_name()).map(|n| n.eq_ignore_ascii_case("uninstall-backups")).unwrap_or(false);
            if !inside {
                return 2;
            }
            if import_backups(&d) {
                0
            } else {
                1
            }
        }
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn not_our_args() {
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), "--clean-admin".into(), "auto".into()]), None);
    }

    #[test]
    fn bad_args_are_refused_without_changes() {
        let a = |v: &[&str]| run_cli(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(a(&["k", ARG, "apply", "ai.recall"]), 2); // no plan
        assert_eq!(a(&["k", ARG, "nonsense"]), 2);
        assert_eq!(a(&["k", ARG, "reg-import", "C:\\Windows"]), 2);
        assert_eq!(a(&["k", ARG, "leftovers", "--plan", "Z:\\does-not-exist.json", "--out", "Z:\\x.json"]), 2);
    }
}
