//! The notch side of the AI agent tools (`kinora-agent`): the [`services::notch_command`]
//! provider. Commands (JSON args):
//!
//! | Command | Args | Does |
//! |---|---|---|
//! | `timer` | `{"minutes": 1..600}` | starts a countdown and shows it |
//! | `stopwatch` | `{}` | starts the stopwatch |
//! | `focus` | `{"minutes": 1..180}` (optional) | starts a Pomodoro focus session (`notch.pomodoro.work`) |
//! | `alarm` | `{"hour", "minute", "label", "days"}` | adds an alarm (`alarms.json`), see [`crate::alarm`] |
//! | `state` | `{}` | `{"timer": {...} \| null, "next_alarm": epoch \| null}` |
//!
//! The provider may be called from any thread: off the shell thread it posts there and waits
//! (at most [`WAIT`]).

use std::sync::mpsc;
use std::time::Duration;

use kinora_shell_core::{runtime, services, settings};
use serde_json::{json, Value};

use crate::alarms::Alarm;
use crate::island;
use crate::timer::{self, Mode};
use crate::view::{Act, Activity};

/// Longest wait for the shell thread.
const WAIT: Duration = Duration::from_secs(3);

/// Become the provider (notch module start).
pub fn install() {
    services::set_notch_command(command);
}

/// Stop providing (notch module stop).
pub fn uninstall() {
    services::clear_notch_command();
}

fn command(cmd: &str, args: &str) -> Result<String, String> {
    let args: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    if runtime::is_shell_thread() {
        return run(cmd, &args);
    }
    let (tx, rx) = mpsc::channel();
    let cmd = cmd.to_owned();
    runtime::post(move || {
        let _ = tx.send(run(&cmd, &args));
    });
    rx.recv_timeout(WAIT).unwrap_or_else(|_| Err("the notch did not answer".into()))
}

fn num(args: &Value, key: &str) -> Option<u64> {
    args.get(key).and_then(Value::as_u64)
}

fn timer_on() -> Result<(), String> {
    if settings::get_bool("notch.timer", true) {
        Ok(())
    } else {
        Err("the notch timer is turned off (Settings → Notch)".into())
    }
}

/// Start the countdown (`setup_mode` ids 21–23, start = 50: the ids of `timer.rs`'s setup page).
fn start_mode(mode: Mode) {
    let id = match mode {
        Mode::Timer => 21,
        Mode::Watch => 22,
        Mode::Pomo => 23,
    };
    island::with(move |n, c| {
        n.acts.timer.on_action(c, id);
        n.acts.timer.on_action(c, 50);
        c.stick(true);
        c.select(Act::Timer);
    });
}

fn run(cmd: &str, args: &Value) -> Result<String, String> {
    if !island::running() {
        return Err("the notch is not running (Settings → Notch → Show the notch)".into());
    }
    match cmd {
        "timer" => {
            timer_on()?;
            let m = num(args, "minutes").unwrap_or(5).clamp(1, 600);
            settings::set_num("notch.timer.minutes", m as f64);
            start_mode(Mode::Timer);
            Ok(json!({"minutes": m}).to_string())
        }
        "stopwatch" => {
            timer_on()?;
            start_mode(Mode::Watch);
            Ok("{}".into())
        }
        "focus" => {
            timer_on()?;
            if let Some(m) = num(args, "minutes") {
                settings::set_num("notch.pomodoro.work", m.clamp(1, 180) as f64);
            }
            island::with(|_, c| timer::start_focus(c));
            let work = settings::get_num("notch.pomodoro.work", 25.0).clamp(1.0, 180.0) as u64;
            Ok(json!({"minutes": work}).to_string())
        }
        "alarm" => {
            if !settings::get_bool(crate::alarm::KEY_ON, true) {
                return Err("alarms are turned off (Settings → Notch)".into());
            }
            let a = Alarm {
                hour: num(args, "hour").unwrap_or(7).min(23) as u32,
                minute: num(args, "minute").unwrap_or(0).min(59) as u32,
                label: args.get("label").and_then(Value::as_str).unwrap_or("").to_owned(),
                days: num(args, "days").unwrap_or(0).min(0x7F) as u8,
                ..Alarm::default()
            };
            let (tx, rx) = mpsc::channel();
            island::with(move |n, c| {
                let _ = tx.send(n.acts.alarm.add_external(c, a));
            });
            // `with` runs now unless the notch is inside its own callback (then on a later turn,
            // which this thread cannot wait for).
            match rx.try_recv() {
                Ok(r) => r.map(|(id, at)| json!({"id": id, "next_at": at}).to_string()),
                Err(_) => Ok(json!({"queued": true}).to_string()),
            }
        }
        "state" => {
            let t = timer::live().map(|l| {
                let mode = match l.mode {
                    Mode::Timer => "timer",
                    Mode::Watch => "stopwatch",
                    Mode::Pomo => "pomodoro",
                };
                json!({"mode": mode, "time": l.text, "running": l.running, "focus": l.focus})
            });
            Ok(json!({"timer": t, "next_alarm": crate::alarm::next_ring()}).to_string())
        }
        other => Err(format!("unknown notch command: {other}")),
    }
}
