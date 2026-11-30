//! Command line of the elevated helper.

use std::path::Path;

use crate::dns;
use crate::traffic;

/// The helper's switch.
pub const ARG: &str = "--net-admin";

/// Command line of the network tools' elevated helper. Call from `main` before the UI starts
/// with the full argument list (`std::env::args()`, program name first):
///
/// ```ignore
/// let args: Vec<String> = std::env::args().collect();
/// if let Some(rc) = kinora_net::cli(&args) { std::process::exit(rc) }
/// ```
///
/// Returns `None` when the arguments are not for this crate. Commands (started by Kinora itself
/// through one UAC prompt):
/// * `--net-admin dns-set <luid> <v4> <v6>` — set an adapter's DNS servers; `<v4>` / `<v6>` are
///   `auto` (DHCP) or a comma-separated list. Exit 0 on success, 2 for bad arguments.
/// * `--net-admin sampler <out.json> <keep-file> <parent-pid>` — per-app traffic sampler; runs
///   while `<keep-file>` is refreshed and the parent lives (see [`crate::traffic`]).
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(ARG) {
        return None;
    }
    let sub = args.get(2).map(String::as_str).unwrap_or("");
    let rc = match sub {
        "dns-set" if args.len() >= 6 => {
            let luid = args[3].parse::<u64>().ok();
            let v4 = dns::from_arg(&args[4], false);
            let v6 = dns::from_arg(&args[5], true);
            match (luid, v4, v6) {
                (Some(l), Ok(v4), Ok(v6)) => {
                    if dns::set_now(l, &dns::Config { v4, v6 }).is_ok() {
                        0
                    } else {
                        1
                    }
                }
                _ => 2,
            }
        }
        "sampler" if args.len() >= 6 => match args[5].parse::<u32>() {
            Ok(ppid) => traffic::helper_main(Path::new(&args[3]), Path::new(&args[4]), ppid),
            Err(_) => 2,
        },
        _ => 2,
    };
    Some(rc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn not_ours() {
        assert_eq!(cli(&a(&["kinora.exe"])), None);
        assert_eq!(cli(&a(&["kinora.exe", "--clean-admin", "x"])), None);
    }

    #[test]
    fn bad_args_change_nothing() {
        assert_eq!(cli(&a(&["kinora.exe", ARG])), Some(2));
        assert_eq!(cli(&a(&["kinora.exe", ARG, "dns-set", "x", "auto", "auto"])), Some(2));
        assert_eq!(cli(&a(&["kinora.exe", ARG, "dns-set", "1", "1.1.1.1;calc", "auto"])), Some(2));
        assert_eq!(cli(&a(&["kinora.exe", ARG, "sampler", "a", "b", "nope"])), Some(2));
    }
}
