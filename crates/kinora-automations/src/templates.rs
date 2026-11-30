//! Ready-made automations (one click to add, then editable). Confirm actions start as "Ask me
//! each time"; nothing is pre-approved.

use serde_json::json;

use crate::model::{Action, Automation, Condition, Trigger};
use crate::runner::{GAME_MODE_ON, NOTCH_MESSAGE};

/// `(id, English title)` of every template, in the order shown.
pub const TEMPLATES: [(&str, &str); 6] = [
    ("friday-clean", "Every Friday 22:00 — scan the cleaner and show a summary"),
    ("valorant", "When VALORANT starts — Game Mode on, close Chrome (ask)"),
    ("signin-prayers", "At sign-in — show today's prayer times"),
    ("morning-focus", "Every day 09:00 — focus session with blocked sites"),
    ("zip-extract", "When a .zip lands in Downloads — extract (ask)"),
    ("battery-quiet", "On battery — turn off the edge wave and eye-care sound"),
];

/// The automation of a template (`None` for an unknown id). Names are translated now.
pub fn build(id: &str) -> Option<Automation> {
    let tr = kinora_shell_core::tr;
    let a = match id {
        "friday-clean" => Automation::new(
            &tr("Weekly cleanup check"),
            Trigger::At { time: "22:00".into(), days: vec![5] },
            vec![Action::new("scan_cleaner", json!({})), Action::new("notch_toast", json!({"title": tr("Cleanup check"), "text": "{{previous}}"}))],
        ),
        "valorant" => Automation::new(
            &tr("VALORANT time"),
            Trigger::AppStart { name: "VALORANT".into() },
            vec![Action::new(GAME_MODE_ON, json!({})), Action::new("kill_process", json!({"name": "chrome.exe"}))],
        ),
        "signin-prayers" => Automation::new(
            &tr("Prayer times at sign-in"),
            Trigger::Startup { delay_secs: 20 },
            vec![Action::new("prayer_times", json!({})), Action::new(NOTCH_MESSAGE, json!({"title": tr("Today's prayer times"), "text": "{{previous}}"}))],
        ),
        "morning-focus" => Automation::new(&tr("Morning focus"), Trigger::At { time: "09:00".into(), days: vec![] }, vec![Action::new("start_focus", json!({"block_sites": true}))]),
        "zip-extract" => Automation::new(
            &tr("Extract new zip files"),
            Trigger::FileAdded { folder: String::new(), pattern: "*.zip".into() },
            vec![Action::new("extract_archive", json!({"path": "{{file}}", "dest": "folder"}))],
        ),
        "battery-quiet" => {
            let mut a = Automation::new(
                &tr("Quiet on battery"),
                Trigger::OnBattery,
                vec![
                    Action::new("set_setting", json!({"key": "notch.hints.wave", "value": false})),
                    Action::new("set_setting", json!({"key": "wellbeing.sound", "value": false})),
                ],
            );
            a.conditions.push(Condition::OnBattery);
            a
        }
        _ => return None,
    };
    Some(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{approval, runner};

    #[test]
    fn templates_are_valid() {
        for (id, _) in TEMPLATES {
            let a = build(id).unwrap();
            a.validate_shape().unwrap_or_else(|e| panic!("{id}: {e}"));
            for act in &a.actions {
                runner::validate_action(act).unwrap_or_else(|e| panic!("{id}: {e}"));
                assert!(act.approval.is_none() && !approval::is_valid(act), "{id}: nothing is pre-approved");
            }
        }
        assert!(build("nope").is_none());
        // the Confirm steps the titles promise
        let risk = |t: &str| runner::lookup(t).unwrap().risk;
        assert_eq!(risk(&build("valorant").unwrap().actions[1].tool), kinora_agent::Risk::Confirm);
        assert_eq!(risk(&build("zip-extract").unwrap().actions[0].tool), kinora_agent::Risk::Confirm);
        assert!(build("battery-quiet").unwrap().actions.iter().all(|a| risk(&a.tool) == kinora_agent::Risk::Confirm));
    }
}
