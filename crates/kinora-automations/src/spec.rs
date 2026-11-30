//! The AI hook: the automation format as a JSON schema, and [`add_from_spec`] that validates a
//! spec and adds it as `created_by: "assistant"`.
//!
//! What an assistant can **not** do through this: set approvals (the field is refused, so
//! every Confirm action asks the user on screen each time it runs), set ids / run state, or
//! use unknown tools / arguments (checked against kinora-agent's registry).

use serde::Deserialize;
use serde_json::{json, Value};

use crate::model::{Action, Automation, Condition, CreatedBy, Trigger, PRAYERS, TRIGGER_KINDS};
use crate::runner;

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    name: String,
    #[serde(default = "yes")]
    enabled: bool,
    trigger: Trigger,
    #[serde(default)]
    conditions: Vec<Condition>,
    actions: Vec<SpecAction>,
    #[serde(default = "yes")]
    run_if_missed: bool,
    #[serde(default)]
    during_games: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecAction {
    tool: String,
    #[serde(default)]
    args: Value,
}

/// Parse and check a spec (no store change). Approvals cannot be given.
pub fn parse_spec(v: &Value) -> Result<Automation, String> {
    let s: Spec = serde_json::from_value(v.clone()).map_err(|e| format!("invalid automation: {e}"))?;
    let actions: Vec<Action> = s.actions.into_iter().map(|a| Action::new(&a.tool, if a.args.is_null() { json!({}) } else { a.args })).collect();
    let mut a = Automation::new(s.name.trim(), s.trigger, actions);
    a.enabled = s.enabled;
    a.conditions = s.conditions;
    a.run_if_missed = s.run_if_missed;
    a.during_games = s.during_games;
    a.created_by = CreatedBy::Assistant;
    a.validate_shape()?;
    for act in &a.actions {
        runner::validate_action(act)?;
    }
    Ok(a)
}

/// Add an automation from an assistant's JSON spec (see [`schema`]). Returns its id.
pub fn add_from_spec(json: &str) -> Result<u64, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("not JSON: {e}"))?;
    add_from_value(&v)
}

/// [`add_from_spec`] for an already parsed value.
pub fn add_from_value(v: &Value) -> Result<u64, String> {
    let a = parse_spec(v)?;
    let id = crate::store::insert(a);
    crate::engine::reload();
    Ok(id)
}

fn days() -> Value {
    json!({"type": "array", "items": {"type": "integer", "minimum": 0, "maximum": 6}, "description": "Days of the week, 0 = Sunday … 6 = Saturday; empty = every day"})
}

fn trigger_schema(kind: &str) -> Value {
    let o = |props: Value, req: &[&str]| {
        let mut p = props.as_object().cloned().unwrap_or_default();
        p.insert("type".into(), json!({"const": kind}));
        let mut r = vec!["type".to_string()];
        r.extend(req.iter().map(|s| s.to_string()));
        json!({"type": "object", "properties": p, "required": r, "additionalProperties": false})
    };
    let name = json!({"type": "string", "maxLength": 100, "description": "Exe name or part of it, e.g. chrome.exe or VALORANT"});
    match kind {
        "at" => o(json!({"time": {"type": "string", "description": "Local 24-hour time HH:MM"}, "days": days()}), &["time"]),
        "every" => o(json!({"minutes": {"type": "integer", "minimum": 1, "maximum": 10080}}), &["minutes"]),
        "cron" => o(json!({"expr": {"type": "string", "description": "Cron 'minute hour day month weekday' in local time, e.g. '*/30 9-17 * * 1-5'"}}), &["expr"]),
        "startup" => o(json!({"delay_secs": {"type": "integer", "minimum": 0, "maximum": 3600}}), &[]),
        "app_start" | "app_exit" => o(json!({"name": name}), &["name"]),
        "game_start" | "game_exit" => o(json!({"name": {"type": "string", "maxLength": 100, "description": "Game exe name or part; empty = any game"}}), &[]),
        "idle" | "back_from_idle" => o(json!({"minutes": {"type": "integer", "minimum": 1, "maximum": 1440}}), &["minutes"]),
        "network_connected" => o(json!({"wifi": {"type": "string", "maxLength": 32, "description": "Only this Wi-Fi name; empty = any network"}}), &[]),
        "download_finished" => o(json!({"ext": {"type": "string", "maxLength": 100, "description": "Only these extensions, comma separated (zip, rar); empty = any"}}), &[]),
        "prayer" => {
            let mut names: Vec<&str> = vec!["any"];
            names.extend(PRAYERS.iter().map(|p| p.0));
            o(json!({"prayer": {"type": "string", "enum": names}, "offset_min": {"type": "integer", "minimum": -120, "maximum": 120, "description": "Minutes after (negative = before)"}}), &[])
        }
        "file_added" => o(
            json!({
                "folder": {"type": "string", "maxLength": 260, "description": "Folder (not its sub-folders); empty = Downloads"},
                "pattern": {"type": "string", "maxLength": 100, "description": "Name pattern with * and ?, e.g. *.zip; empty = any file"}
            }),
            &[],
        ),
        _ => o(json!({}), &[]),
    }
}

/// JSON schema of the spec [`add_from_spec`] takes (for an `add_automation` tool).
pub fn schema() -> Value {
    let triggers: Vec<Value> = TRIGGER_KINDS.iter().map(|(k, _)| trigger_schema(k)).collect();
    let hm = json!({"type": "string", "description": "HH:MM"});
    let app = json!({"type": "string", "maxLength": 100});
    let conditions = json!([
        {"type": "object", "properties": {"type": {"const": "time_window"}, "from": hm, "to": hm}, "required": ["type", "from", "to"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "days"}, "days": days()}, "required": ["type", "days"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "on_battery"}}, "required": ["type"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "on_ac"}}, "required": ["type"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "game_running"}, "name": app}, "required": ["type"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "no_game"}}, "required": ["type"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "app_running"}, "name": app}, "required": ["type", "name"], "additionalProperties": false},
        {"type": "object", "properties": {"type": {"const": "app_not_running"}, "name": app}, "required": ["type", "name"], "additionalProperties": false},
    ]);
    let tools: Vec<String> = runner::catalog().into_iter().map(|t| t.name).collect();
    json!({
        "type": "object",
        "description": "A Kinora automation: when <trigger> [and every condition holds] do <actions> in order. Actions are Kinora agent tool calls (same names and arguments) plus 'wait' {seconds}, 'notch_message' {title, text} and 'game_mode_on' {}. String arguments may use {{file}} (file / download triggers), {{app}} (app / game triggers) and {{previous}} (the previous action's result). Tools that need confirmation always ask the user on screen when the automation runs.",
        "properties": {
            "name": {"type": "string", "minLength": 1, "maxLength": 80},
            "enabled": {"type": "boolean", "description": "Default true"},
            "trigger": {"oneOf": triggers},
            "conditions": {"type": "array", "maxItems": crate::model::MAX_CONDITIONS, "items": {"oneOf": conditions}},
            "actions": {
                "type": "array",
                "minItems": 1,
                "maxItems": crate::model::MAX_ACTIONS,
                "items": {
                    "type": "object",
                    "properties": {"tool": {"type": "string", "enum": tools}, "args": {"type": "object", "description": "The tool's arguments (its input schema)"}},
                    "required": ["tool"],
                    "additionalProperties": false
                }
            },
            "run_if_missed": {"type": "boolean", "description": "Time triggers: run once after a time missed while the PC slept (default true)"},
            "during_games": {"type": "boolean", "description": "May run while a game is running (default false; game / app triggers always may)"}
        },
        "required": ["name", "trigger", "actions"],
        "additionalProperties": false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_from_an_assistant() {
        let v = json!({
            "name": "Friday cleanup",
            "trigger": {"type": "at", "time": "22:00", "days": [5]},
            "conditions": [{"type": "no_game"}],
            "actions": [{"tool": "scan_cleaner"}, {"tool": "notch_toast", "args": {"title": "Cleanup", "text": "{{previous}}"}}]
        });
        let a = parse_spec(&v).unwrap();
        assert_eq!(a.created_by, CreatedBy::Assistant);
        assert!(a.enabled && a.run_if_missed && !a.during_games);
        assert_eq!(a.actions[0].args, json!({}));
        assert!(a.actions.iter().all(|x| x.approval.is_none()));
        // approvals are refused outright
        let forged = json!({"name": "x", "trigger": {"type": "on_battery"}, "actions": [{"tool": "kill_process", "args": {"name": "chrome.exe"}, "approval": {"hash": "00", "at": 1}}]});
        assert!(parse_spec(&forged).unwrap_err().contains("approval"));
        // ids / run state are not part of a spec
        assert!(parse_spec(&json!({"name": "x", "id": 5, "trigger": {"type": "on_battery"}, "actions": [{"tool": "scan_cleaner"}]})).is_err());
        // registry checks
        assert!(parse_spec(&json!({"name": "x", "trigger": {"type": "on_battery"}, "actions": [{"tool": "format_c"}]})).unwrap_err().contains("unknown tool"));
        assert!(parse_spec(&json!({"name": "x", "trigger": {"type": "every", "minutes": 5}, "actions": [{"tool": "start_timer", "args": {}}]})).unwrap_err().contains("minutes"));
        assert!(parse_spec(&json!({"name": "x", "trigger": {"type": "cron", "expr": "61 * * * *"}, "actions": [{"tool": "scan_cleaner"}]})).is_err());
        assert!(parse_spec(&json!({"name": "x", "trigger": {"type": "on_battery"}, "actions": []})).is_err());
        assert!(add_from_spec("not json").unwrap_err().starts_with("not JSON"));
    }

    #[test]
    fn schema_lists_every_trigger_and_tool() {
        let s = schema();
        assert_eq!(s["properties"]["trigger"]["oneOf"].as_array().unwrap().len(), TRIGGER_KINDS.len());
        let tools = s["properties"]["actions"]["items"]["properties"]["tool"]["enum"].as_array().unwrap();
        assert!(tools.iter().any(|t| t == "wait") && tools.iter().any(|t| t == "run_cleaner"));
        // every example in the schema's own trigger list parses as a trigger
        for (k, _) in TRIGGER_KINDS {
            let t = Trigger::default_of(k);
            let v = serde_json::to_value(&t).unwrap();
            assert_eq!(v["type"], *k);
            let props = s["properties"]["trigger"]["oneOf"].as_array().unwrap().iter().find(|x| x["properties"]["type"]["const"] == *k).unwrap();
            for key in v.as_object().unwrap().keys() {
                assert!(props["properties"].get(key).is_some(), "{k}: {key} missing in the schema");
            }
        }
    }
}
