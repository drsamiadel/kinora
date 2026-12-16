//! [`crate::describe_call`]: one sentence per call in the UI language, shown in confirmation
//! cards and the agent's activity list. English source strings; translations in
//! `lang/<code>.agent.txt`.

use kinora_shell_core::{tr, trf};
use serde_json::Value;

use crate::specs::{FOCUS_FEATURES, TOOL_PAGES};

fn s<'a>(a: &'a Value, k: &str) -> &'a str {
    a.get(k).and_then(Value::as_str).map(str::trim).unwrap_or("")
}

fn n(a: &Value, k: &str) -> Option<i64> {
    a.get(k).and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

/// Shorten long user text (paths, notes) for a one-line sentence.
fn short(t: &str, max: usize) -> String {
    if t.chars().count() <= max {
        t.to_owned()
    } else {
        let head: String = t.chars().take(max.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn file_name(p: &str) -> String {
    let p = p.trim_end_matches(['\\', '/']);
    let name = p.rsplit(['\\', '/']).next().unwrap_or(p);
    short(if name.is_empty() { p } else { name }, 60)
}

fn cleaner_list(a: &Value) -> Option<String> {
    let list = a.get("categories")?.as_array()?;
    let names: Vec<String> = list.iter().filter_map(Value::as_str).map(|id| kinora_clean::categories::category(id).map(|c| tr(c.label)).unwrap_or_else(|| id.to_owned())).collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// The sentence (never empty).
pub fn describe(name: &str, a: &Value) -> String {
    match name {
        "system_status" => tr("Check the PC's status"),
        "list_tools" => tr("List Kinora's tools"),
        "get_setting" => match s(a, "key") {
            "" => tr("Read Kinora's settings"),
            k => trf!("Read the setting %ls", k),
        },
        "list_tasks" => tr("Read your tasks"),
        "list_alarms" => tr("Read your alarms"),
        "timer_status" => tr("Check the timer"),
        "list_downloads" => tr("Read your downloads"),
        "now_playing" => tr("Check what is playing"),
        "prayer_times" => tr("Read today's prayer times"),
        "search_files" => trf!("Search files for “%ls”", short(s(a, "query"), 60)),
        "disk_usage" => match s(a, "path") {
            "" => tr("Measure the space used in your profile folder"),
            p => trf!("Measure the space used in %ls", short(p, 80)),
        },
        "scan_cleaner" => tr("Measure how much space a cleanup would free"),
        "look" => match s(a, "window") {
            "" => tr("Read the window in front"),
            w => trf!("Read the window “%ls”", short(w, 60)),
        },
        "act" => crate::screen::describe_act(a),
        "open_tool" => {
            let id = s(a, "id");
            let title = TOOL_PAGES.iter().find(|t| t.0 == id).map(|t| tr(t.1)).unwrap_or_else(|| id.to_owned());
            trf!("Open %ls", title)
        }
        "open_settings" => match s(a, "page") {
            "" => tr("Open Settings"),
            p => trf!("Open Settings → %ls", tr(p)),
        },
        "start_timer" => {
            let m = n(a, "minutes").unwrap_or(5);
            match s(a, "label") {
                "" => trf!("Start a %d-minute timer", m),
                l => trf!("Start a %d-minute timer for “%ls”", m, short(l, 40)),
            }
        }
        "start_stopwatch" => tr("Start the stopwatch"),
        "start_focus" => match n(a, "minutes") {
            Some(m) => trf!("Start a %d-minute focus session", m),
            None => tr("Start a focus session"),
        },
        "add_task" => match s(a, "due") {
            "" => trf!("Add the task “%ls”", short(s(a, "text"), 60)),
            d => trf!("Add the task “%ls” (%ls)", short(s(a, "text"), 60), short(d, 30)),
        },
        "add_alarm" => {
            let t = s(a, "time");
            let rep = match s(a, "repeat") {
                "daily" => tr("every day"),
                "weekdays" => tr("on weekdays"),
                "weekends" => tr("on weekends"),
                _ => String::new(),
            };
            match (s(a, "label"), rep.is_empty()) {
                ("", true) => trf!("Set an alarm for %ls", t),
                ("", false) => trf!("Set an alarm for %ls %ls", t, rep),
                (l, true) => trf!("Set an alarm for %ls: “%ls”", t, short(l, 40)),
                (l, false) => trf!("Set an alarm for %ls %ls: “%ls”", t, rep, short(l, 40)),
            }
        }
        "save_note" => match s(a, "title") {
            "" => trf!("Save a note: “%ls”", short(s(a, "text"), 50)),
            t => trf!("Save the note “%ls”", short(t, 50)),
        },
        "play_quran" => match n(a, "surah").filter(|n| (1..=114).contains(n)) {
            Some(s) => trf!("Play surah number %d of the Quran", s),
            None => tr("Play the Quran"),
        },
        "pause_media" => tr("Pause what is playing"),
        "listen" => trf!("Listen to %ls", short(s(a, "url"), 80)),
        "download" => trf!("Download %ls", short(s(a, "url"), 80)),
        "download_video" => trf!("Download the video from %ls", short(s(a, "url"), 80)),
        "take_screenshot" => match s(a, "mode") {
            "screen" => tr("Take a screenshot of the whole screen"),
            _ => tr("Take a screenshot of an area"),
        },
        "record_screen" => match s(a, "action") {
            "start" => tr("Start recording the screen"),
            "stop" => tr("Stop the screen recording"),
            _ => tr("Pause or resume the screen recording"),
        },
        "toggle_game_mode" => tr("Turn Game Mode on or off"),
        "mute_mic" => {
            if a.get("on").and_then(Value::as_bool).unwrap_or(true) {
                tr("Mute the microphone")
            } else {
                tr("Unmute the microphone")
            }
        }
        "open_url" => trf!("Open %ls", short(s(a, "url"), 80)),
        "open_app" => trf!("Open %ls", short(s(a, "name"), 60)),
        "focus_feature" => {
            let f = s(a, "feature");
            let label = FOCUS_FEATURES.iter().find(|x| x.0 == f).map(|x| tr(x.2)).unwrap_or_else(|| f.to_owned());
            if a.get("on").and_then(Value::as_bool).unwrap_or(true) {
                trf!("Turn on: %ls", label)
            } else {
                trf!("Turn off: %ls", label)
            }
        }
        "notch_toast" => trf!("Show the message “%ls”", short(s(a, "title"), 60)),
        "run_cleaner" => match cleaner_list(a) {
            Some(list) => trf!("Clean up: %ls", list),
            None => tr("Clean up junk files (the categories switched on in Settings → Cleaner)"),
        },
        "empty_recycle_bin" => tr("Empty the Recycle Bin (this cannot be undone)"),
        "add_automation" => {
            let name = a.get("spec").and_then(|s| s.get("name")).and_then(|n| n.as_str()).unwrap_or("");
            kinora_shell_core::trf!("Create the automation \"%ls\" (it runs on its own until you turn it off)", name)
        }
        "automation_schema" => tr("Read the automation format"),
        "uninstall_app" => trf!("Start the uninstaller of %ls", short(s(a, "name"), 60)),
        "set_setting" => {
            let v = a.get("value").map(|v| match v {
                Value::String(t) => short(t, 40),
                Value::Bool(true) => tr("on"),
                Value::Bool(false) => tr("off"),
                other => short(&other.to_string(), 40),
            });
            trf!("Change the setting %ls to %ls", s(a, "key"), v.unwrap_or_default())
        }
        "delete_file" => trf!("Move %ls to the Recycle Bin", file_name(s(a, "path"))),
        "kill_process" => match (s(a, "name"), n(a, "pid")) {
            ("", Some(pid)) => trf!("End the process with id %d", pid),
            (name, _) => trf!("End %ls (unsaved work in it is lost)", short(name, 60)),
        },
        "extract_archive" => trf!("Extract %ls", file_name(s(a, "path"))),
        "compress_video" => trf!("Compress the video %ls", file_name(s(a, "path"))),
        other => trf!("Use the tool %ls", other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sentences() {
        // English (tests run without language files for "en")
        if kinora_shell_core::i18n::code() != "en" {
            return;
        }
        assert_eq!(describe("start_timer", &json!({"minutes": 25})), "Start a 25-minute timer");
        assert_eq!(describe("start_timer", &json!({"minutes": 5, "label": "tea"})), "Start a 5-minute timer for “tea”");
        assert_eq!(describe("add_alarm", &json!({"time": "06:30", "repeat": "weekdays"})), "Set an alarm for 06:30 on weekdays");
        assert_eq!(describe("delete_file", &json!({"path": "C:\\Users\\me\\Downloads\\big.iso"})), "Move big.iso to the Recycle Bin");
        assert_eq!(describe("kill_process", &json!({"name": "notepad.exe"})), "End notepad.exe (unsaved work in it is lost)");
        assert_eq!(describe("kill_process", &json!({"pid": 42})), "End the process with id 42");
        assert_eq!(describe("mute_mic", &json!({"on": false})), "Unmute the microphone");
        assert_eq!(describe("set_setting", &json!({"key": "notch.enabled", "value": false})), "Change the setting notch.enabled to off");
        assert_eq!(describe("open_tool", &json!({"id": "clean"})), "Open Cleaner");
        assert_eq!(describe("empty_recycle_bin", &json!({})), "Empty the Recycle Bin (this cannot be undone)");
        assert_eq!(describe("focus_feature", &json!({"feature": "tiktok", "on": true})), "Turn on: Block TikTok");
        assert_eq!(describe("bogus_tool", &json!({})), "Use the tool bogus_tool");
        let long = "x".repeat(500);
        assert!(describe("save_note", &json!({"text": long})).chars().count() < 80);
    }

    #[test]
    fn every_tool_has_a_sentence() {
        for t in crate::tools() {
            let d = describe(t.name, &json!({}));
            assert!(!d.is_empty() && !d.starts_with("Use the tool"), "{}", t.name);
        }
    }
}
