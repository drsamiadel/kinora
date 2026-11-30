//! Human sentences for triggers, conditions and times (translated with `tr` at call time).

use kinora_shell_core::{tr, trf};

use crate::model::{Condition, Trigger};
use crate::time::{self, Tz};

/// Short day names, Sunday first (English; translate with `tr`).
pub const DAY_NAMES: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

/// `"Mon, Wed"`, `"every day"`, `"weekdays"`, `"weekends"`.
pub fn days_text(days: &[u8]) -> String {
    let mut d: Vec<u8> = days.iter().copied().filter(|d| *d < 7).collect();
    d.sort();
    d.dedup();
    match d.as_slice() {
        [] | [0, 1, 2, 3, 4, 5, 6] => tr("every day"),
        [1, 2, 3, 4, 5] => tr("weekdays"),
        [0, 6] => tr("weekends"),
        _ => d.iter().map(|i| tr(DAY_NAMES[*i as usize])).collect::<Vec<_>>().join(", "),
    }
}

fn prayer_name(p: &str) -> String {
    match p {
        "fajr" => tr("Fajr"),
        "dhuhr" => tr("Dhuhr"),
        "asr" => tr("Asr"),
        "maghrib" => tr("Maghrib"),
        "isha" => tr("Isha"),
        _ => tr("any prayer"),
    }
}

/// `"Every Friday at 22:00"`-style sentence.
pub fn trigger_text(t: &Trigger) -> String {
    let or_any = |n: &str, any: &str| if n.trim().is_empty() { tr(any) } else { n.trim().to_owned() };
    match t {
        Trigger::At { time: at, days } => trf!("At %ls, %ls", at, days_text(days)),
        Trigger::Every { minutes } if *minutes % 60 == 0 && *minutes >= 60 => trf!("Every %d h", minutes / 60),
        Trigger::Every { minutes } => trf!("Every %d min", minutes),
        Trigger::Cron { expr } => trf!("Cron: %ls", expr),
        Trigger::Startup { delay_secs: 0 } => tr("When Kinora starts"),
        Trigger::Startup { delay_secs } => trf!("When Kinora starts, after %d s", delay_secs),
        Trigger::AppStart { name } => trf!("When %ls starts", or_any(name, "an app")),
        Trigger::AppExit { name } => trf!("When %ls exits", or_any(name, "an app")),
        Trigger::GameStart { name } => trf!("When %ls starts", or_any(name, "a game")),
        Trigger::GameExit { name } => trf!("When %ls ends", or_any(name, "a game")),
        Trigger::Idle { minutes } => trf!("After %d min without input", minutes),
        Trigger::BackFromIdle { minutes } => trf!("When I'm back after %d min away", minutes),
        Trigger::OnBattery => tr("When the PC switches to battery"),
        Trigger::PluggedIn => tr("When the PC is plugged in"),
        Trigger::NetworkConnected { wifi } if wifi.trim().is_empty() => tr("When a network connects"),
        Trigger::NetworkConnected { wifi } => trf!("When Wi-Fi %ls connects", wifi.trim()),
        Trigger::NetworkDisconnected => tr("When the network disconnects"),
        Trigger::DownloadFinished { ext } if ext.trim().is_empty() => tr("When a download finishes"),
        Trigger::DownloadFinished { ext } => trf!("When a %ls download finishes", ext.trim()),
        Trigger::Prayer { prayer, offset_min: 0 } => trf!("At %ls", prayer_name(prayer)),
        Trigger::Prayer { prayer, offset_min } if *offset_min < 0 => trf!("%d min before %ls", -offset_min, prayer_name(prayer)),
        Trigger::Prayer { prayer, offset_min } => trf!("%d min after %ls", offset_min, prayer_name(prayer)),
        Trigger::FocusStart => tr("When a focus session starts"),
        Trigger::FocusEnd => tr("When a focus session ends"),
        Trigger::FileAdded { folder, pattern } => {
            let f = if folder.trim().is_empty() { tr("Downloads") } else { folder.trim().to_owned() };
            let p = if pattern.trim().is_empty() { tr("a file") } else { pattern.trim().to_owned() };
            trf!("When %ls lands in %ls", p, f)
        }
    }
}

/// `"Between 09:00 and 17:00"`-style text.
pub fn condition_text(c: &Condition) -> String {
    match c {
        Condition::TimeWindow { from, to } => trf!("Between %ls and %ls", from, to),
        Condition::Days { days } => trf!("On %ls", days_text(days)),
        Condition::OnBattery => tr("On battery"),
        Condition::OnAc => tr("Plugged in"),
        Condition::GameRunning { name } if name.trim().is_empty() => tr("A game is running"),
        Condition::GameRunning { name } => trf!("%ls is running", name.trim()),
        Condition::NoGame => tr("No game is running"),
        Condition::AppRunning { name } => trf!("%ls is running", name.trim()),
        Condition::AppNotRunning { name } => trf!("%ls is not running", name.trim()),
    }
}

/// Local `"Fri 27 Nov, 22:00"` of an instant; `"Today 22:00"` / `"Tomorrow 09:00"` when close.
pub fn when_text(utc: i64, now: i64, tz: &dyn Tz) -> String {
    let l = time::to_local(utc, tz);
    let today = time::to_local(now, tz).day;
    let hm = time::fmt_hm(l.minute);
    match l.day - today {
        0 => trf!("Today %ls", hm),
        1 => trf!("Tomorrow %ls", hm),
        -1 => trf!("Yesterday %ls", hm),
        _ => format!("{} {} {}, {hm}", tr(DAY_NAMES[l.wday as usize]), l.d, tr(MONTHS[l.m as usize - 1])),
    }
}

/// Short month names (English).
pub const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// `"run once"`-style label of a step's `how`.
pub fn how_text(how: &str) -> String {
    tr(match how {
        "ran" => "done",
        "asked" => "you allowed it",
        "approved" => "pre-approved",
        "declined" => "not allowed",
        "not_run" => "not run",
        _ => "failed",
    })
}

/// Label of a run's cause.
pub fn cause_text(cause: &str) -> String {
    tr(match cause {
        "schedule" => "On schedule",
        "missed" => "Missed time, run after wake",
        "manual" => "Run now",
        "startup" => "Kinora started",
        "after_game" => "After the game",
        _ => "Trigger",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::tests::utc;
    use crate::time::Fixed;

    #[test]
    fn sentences() {
        assert_eq!(days_text(&[5]), "Fri");
        assert_eq!(days_text(&[]), "every day");
        assert_eq!(days_text(&[5, 1, 2, 3, 4]), "weekdays");
        assert_eq!(trigger_text(&Trigger::At { time: "22:00".into(), days: vec![5] }), "At 22:00, Fri");
        assert_eq!(trigger_text(&Trigger::Every { minutes: 120 }), "Every 2 h");
        assert_eq!(trigger_text(&Trigger::Every { minutes: 45 }), "Every 45 min");
        assert_eq!(trigger_text(&Trigger::Prayer { prayer: "fajr".into(), offset_min: -15 }), "15 min before Fajr");
        assert_eq!(trigger_text(&Trigger::FileAdded { folder: "".into(), pattern: "*.zip".into() }), "When *.zip lands in Downloads");
        assert_eq!(condition_text(&Condition::TimeWindow { from: "09:00".into(), to: "17:00".into() }), "Between 09:00 and 17:00");
        let now = utc(2026, 11, 28, 10, 0);
        assert_eq!(when_text(utc(2026, 11, 28, 22, 0), now, &Fixed(0)), "Today 22:00");
        assert_eq!(when_text(utc(2026, 11, 29, 9, 0), now, &Fixed(0)), "Tomorrow 09:00");
        assert_eq!(when_text(utc(2026, 12, 4, 22, 0), now, &Fixed(0)), "Fri 4 Dec, 22:00");
    }
}
