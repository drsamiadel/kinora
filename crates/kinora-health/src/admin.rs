//! One-shot elevated helper for the reads Windows reserves to administrators (disk reliability
//! counters and ATA SMART). It only **reads**: nothing on the machine changes, so there is
//! nothing to journal or undo.
//!
//! `kinora.exe --health-admin disks <out.json>` — read every disk with administrator rights and
//! write the JSON list to `out.json`. Wire [`cli`] in `main.rs` next to `kinora_clean::cli`.

use std::time::Duration;

use crate::disks::{self, Disk};
use crate::util::{self, Elevated, Worker};

/// Command-line switch of the helper.
pub const ARG: &str = "--health-admin";

/// Handle `kinora.exe --health-admin …` (full `std::env::args()`, program name first).
/// None when the arguments are not ours.
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(ARG) {
        return None;
    }
    let rc = match (args.get(2).map(String::as_str), args.get(3)) {
        (Some("disks"), Some(out)) => {
            let _w = Worker::enter(true);
            match disks::read_all(true) {
                Ok(v) => match serde_json::to_string(&v) {
                    Ok(text) if std::fs::write(out, &text).is_ok() => 0,
                    _ => 3,
                },
                Err(_) => 2,
            }
        }
        _ => 1,
    };
    Some(rc)
}

/// Run the helper elevated and read its result. Worker thread. Err is an English message.
pub fn read_disks_elevated() -> Result<Vec<Disk>, &'static str> {
    let out = kinora_shell_core::util::data_dir().join("health-disks.json");
    let _ = std::fs::remove_file(&out);
    let args = format!("{ARG} disks {}", util::quote_arg(&out.to_string_lossy()));
    match util::run_elevated_self(&args, Duration::from_secs(90)) {
        Elevated::Exit(0) => {}
        Elevated::Declined => return Err("Cancelled"),
        _ => return Err("Could not read detailed health"),
    }
    let text = std::fs::read_to_string(&out).map_err(|_| "Could not read detailed health")?;
    let _ = std::fs::remove_file(&out);
    let mut v: Vec<Disk> = serde_json::from_str(&text).map_err(|_| "Could not read detailed health")?;
    for d in &mut v {
        d.detailed = true;
        disks::judge(d); // re-judge with this build's rules
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_ignores_other_args() {
        assert_eq!(cli(&["kinora.exe".into(), "--quit".into()]), None);
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), ARG.into(), "nope".into()]), Some(1));
    }

    #[test]
    fn disks_json_roundtrip() {
        let mut d = Disk { model: "M".into(), health: Some(0), ..Default::default() };
        disks::judge(&mut d);
        let text = serde_json::to_string(&vec![d.clone()]).unwrap();
        let back: Vec<Disk> = serde_json::from_str(&text).unwrap();
        assert_eq!(back, vec![d]);
    }
}
