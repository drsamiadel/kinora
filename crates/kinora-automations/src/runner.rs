//! Running an automation's actions: kinora-agent tool calls plus three built-ins (`wait`,
//! `notch_message`, `game_mode_on`), in order, stopping at the first failure.
//!
//! ## Confirm tools are never run silently
//!
//! * [`Risk::Read`] / [`Risk::Safe`] tools run directly.
//! * [`Risk::Confirm`] tools run only
//!   - after the user said yes on screen ([`Executor::ask`] → `kinora_agent::confirm`), the
//!     default ("Ask me each time"), or
//!   - with a stored approval that still matches the exact tool + arguments
//!     ([`approval::is_valid`]: "Allowed without asking (I approve now)").
//!
//!   Both also need Settings → Agent → "Allow AI tools to change things"; a "no", no answer or a
//!   stale approval never runs the tool (a stale approval falls back to asking).
//!
//! Everything blocking happens on the caller's (worker) thread; [`AgentExecutor`] is the real
//! executor, tests use a fake one.

use kinora_agent::Risk;
use serde_json::{json, Value};

use crate::approval;
use crate::model::{Action, StepResult};

/// What the runner needs from the outside world.
pub trait Executor {
    /// Risk and argument schema of a kinora-agent tool (`None` = unknown).
    fn spec(&self, tool: &str) -> Option<(Risk, Value)>;
    /// Check arguments against the tool's schema.
    fn validate(&self, tool: &str, args: &Value) -> Result<(), String>;
    /// Run a Read / Safe tool.
    fn run(&self, tool: &str, args: &Value) -> Result<Value, String>;
    /// Run a tool the user allowed (asked now, or a valid stored approval).
    fn run_confirmed(&self, tool: &str, args: &Value) -> Result<Value, String>;
    /// Settings → Agent → "Allow AI tools to change things".
    fn confirm_allowed(&self) -> bool;
    /// Human sentence for a call.
    fn describe(&self, tool: &str, args: &Value) -> String;
    /// Ask the user (blocking, worker thread); true only for an explicit yes.
    fn ask(&self, title: &str, text: &str) -> bool;
    /// Pause.
    fn sleep(&self, secs: u64);
    /// Show a notch message.
    fn toast(&self, title: &str, text: &str);
    /// Is a Game Mode session running?
    fn game_active(&self) -> bool;
}

/// A tool the editor offers.
#[derive(Clone, Debug)]
pub struct ToolInfo {
    /// Name.
    pub name: String,
    /// English title.
    pub title: String,
    /// English description.
    pub description: String,
    /// Risk.
    pub risk: Risk,
    /// Argument schema.
    pub schema: Value,
    /// Implemented here (not a kinora-agent tool).
    pub builtin: bool,
}

/// Built-in action names.
pub const WAIT: &str = "wait";
/// Show a notch message.
pub const NOTCH_MESSAGE: &str = "notch_message";
/// Start Game Mode unless it already runs (`toggle_game_mode` alone would end a running one).
pub const GAME_MODE_ON: &str = "game_mode_on";

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

/// The built-in actions.
pub fn builtins() -> Vec<ToolInfo> {
    let b = |name: &str, title: &str, description: &str, schema: Value| ToolInfo { name: name.into(), title: title.into(), description: description.into(), risk: Risk::Safe, schema, builtin: true };
    vec![
        b(WAIT, "Wait", "Wait a few seconds before the next action.", obj(json!({"seconds": {"type": "integer", "minimum": 1, "maximum": 3600}}), &["seconds"])),
        b(
            NOTCH_MESSAGE,
            "Show a notch message",
            "Show a message in the notch (or as a notification). {{previous}} is the previous action's result.",
            obj(json!({"title": {"type": "string", "minLength": 1, "maxLength": 80}, "text": {"type": "string", "maxLength": 300}}), &["title"]),
        ),
        b(GAME_MODE_ON, "Turn Game Mode on", "Start Game Mode for the app in front, unless a Game Mode session already runs.", obj(json!({}), &[])),
    ]
}

/// One built-in by name.
pub fn builtin(name: &str) -> Option<ToolInfo> {
    builtins().into_iter().find(|t| t.name == name)
}

/// Every action the editor offers: the built-ins, then kinora-agent's tools (Read, Safe, Confirm).
pub fn catalog() -> Vec<ToolInfo> {
    let mut v = builtins();
    v.extend(kinora_agent::tools().into_iter().map(|t| ToolInfo {
        name: t.name.into(),
        title: t.title.into(),
        description: t.description.into(),
        risk: t.risk,
        schema: t.input_schema,
        builtin: false,
    }));
    v
}

/// One action by name (built-in or kinora-agent tool).
pub fn lookup(name: &str) -> Option<ToolInfo> {
    catalog().into_iter().find(|t| t.name == name)
}

/// Check one action's tool and arguments against the real registry.
pub fn validate_action(a: &Action) -> Result<(), String> {
    match builtin(&a.tool) {
        Some(b) => kinora_agent::schema::validate(&b.schema, &norm(&a.args)).map_err(|e| format!("{}: {e}", a.tool)),
        None => kinora_agent::validate(&a.tool, &a.args).map_err(|e| if e.starts_with("unknown tool") { e } else { format!("{}: {e}", a.tool) }),
    }
}

fn norm(args: &Value) -> Value {
    if args.is_null() {
        json!({})
    } else {
        args.clone()
    }
}

/// Run-time values for placeholders.
#[derive(Clone, Debug, Default)]
pub struct Vars {
    /// `{{file}}`: the file of a file / download trigger.
    pub file: String,
    /// `{{app}}`: the app / game of an app trigger.
    pub app: String,
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_owned()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Fill `{{file}}` / `{{app}}` / `{{previous}}` into the string arguments (top-level strings
/// are cut to their schema's `maxLength`).
pub fn substitute(args: &Value, vars: &Vars, previous: &str, schema: Option<&Value>) -> Value {
    fn fill(v: &Value, vars: &Vars, previous: &str) -> Value {
        match v {
            Value::String(s) if approval::has_placeholder(v) => {
                Value::String(s.replace("{{file}}", &vars.file).replace("{{app}}", &vars.app).replace("{{previous}}", previous))
            }
            Value::Array(a) => Value::Array(a.iter().map(|x| fill(x, vars, previous)).collect()),
            Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), fill(x, vars, previous))).collect()),
            other => other.clone(),
        }
    }
    let mut out = fill(&norm(args), vars, previous);
    if let (Some(schema), Value::Object(m)) = (schema, &mut out) {
        for (k, v) in m.iter_mut() {
            let max = schema["properties"][k.as_str()]["maxLength"].as_u64();
            if let (Some(max), Value::String(s)) = (max, &*v) {
                if args.get(k).map(approval::has_placeholder).unwrap_or(false) {
                    *v = Value::String(cut(s, max as usize));
                }
            }
        }
    }
    out
}

/// A short line for a tool result (for the log and `{{previous}}`).
pub fn summarize(v: &Value) -> String {
    let s = match v {
        Value::Object(m) => {
            if let Some(times) = m.get("times").and_then(Value::as_array) {
                let parts: Vec<String> = times.iter().filter_map(|t| Some(format!("{} {}", kinora_shell_core::tr(t["name"].as_str()?), t["time"].as_str()?))).collect();
                parts.join(" · ")
            } else if let (Some(total), Some(cats)) = (m.get("total").and_then(Value::as_str), m.get("categories").and_then(Value::as_array)) {
                let top: Vec<String> = cats
                    .iter()
                    .filter(|c| c["files"].as_u64().unwrap_or(0) > 0)
                    .take(3)
                    .filter_map(|c| Some(format!("{} {}", kinora_shell_core::tr(c["label"].as_str()?), c["size"].as_str()?)))
                    .collect();
                if top.is_empty() {
                    kinora_shell_core::trf!("Can free %ls", total)
                } else {
                    format!("{} ({})", kinora_shell_core::trf!("Can free %ls", total), top.join(", "))
                }
            } else if let Some(t) = ["summary", "message", "text", "result", "status"].iter().find_map(|k| m.get(*k).and_then(Value::as_str)) {
                t.to_owned()
            } else {
                let parts: Vec<String> = m
                    .iter()
                    .filter(|(k, _)| k.as_str() != "truncated")
                    .filter_map(|(k, v)| match v {
                        Value::String(s) => Some(format!("{k}: {s}")),
                        Value::Number(n) => Some(format!("{k}: {n}")),
                        Value::Bool(b) => Some(format!("{k}: {b}")),
                        _ => None,
                    })
                    .collect();
                if parts.is_empty() {
                    "OK".into()
                } else {
                    parts.join(", ")
                }
            }
        }
        Value::Null => "OK".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    cut(&s, 200)
}

/// The confirmation title for an automation step.
pub fn ask_title() -> String {
    kinora_shell_core::tr("Allow this automation step?")
}

fn step(tool: &str, ok: bool, how: &str, text: impl Into<String>) -> StepResult {
    StepResult { tool: tool.into(), ok, how: how.into(), text: text.into() }
}

/// Run one action (placeholders already filled into `args`). `Ok((how, result))`.
fn run_one(name: &str, a: &Action, args: &Value, ex: &dyn Executor) -> Result<(&'static str, Value), (&'static str, String)> {
    if let Some(b) = builtin(&a.tool) {
        kinora_agent::schema::validate(&b.schema, args).map_err(|e| ("failed", e))?;
        return match a.tool.as_str() {
            WAIT => {
                let secs = args["seconds"].as_u64().unwrap_or(1).clamp(1, 3600);
                ex.sleep(secs);
                Ok(("ran", json!({"waited": secs})))
            }
            NOTCH_MESSAGE => {
                ex.toast(args["title"].as_str().unwrap_or("").trim(), args["text"].as_str().unwrap_or("").trim());
                Ok(("ran", json!({"status": "shown"})))
            }
            _ => {
                if ex.game_active() {
                    Ok(("ran", json!({"status": "Game Mode is already on"})))
                } else {
                    ex.run("toggle_game_mode", &json!({})).map(|v| ("ran", v)).map_err(|e| ("failed", e))
                }
            }
        };
    }
    let (risk, _) = ex.spec(&a.tool).ok_or_else(|| ("failed", format!("unknown tool: {}", a.tool)))?;
    ex.validate(&a.tool, args).map_err(|e| ("failed", e))?;
    match risk {
        Risk::Read | Risk::Safe => ex.run(&a.tool, args).map(|v| ("ran", v)).map_err(|e| ("failed", e)),
        Risk::Confirm => {
            if !ex.confirm_allowed() {
                return Err(("failed", kinora_agent::NOT_ALLOWED.into()));
            }
            // The stored approval is checked against the action as saved (no placeholders).
            if approval::is_valid(a) {
                return ex.run_confirmed(&a.tool, args).map(|v| ("approved", v)).map_err(|e| ("failed", e));
            }
            let text = format!("{name}: {}", ex.describe(&a.tool, args));
            if ex.ask(&ask_title(), &text) {
                ex.run_confirmed(&a.tool, args).map(|v| ("asked", v)).map_err(|e| ("failed", e))
            } else {
                Err(("declined", kinora_agent::DECLINED.into()))
            }
        }
    }
}

/// Run `actions` in order (stops at the first failure; the rest are `not_run`). `name`: the
/// automation's name, shown in confirmation questions.
pub fn run_actions(name: &str, actions: &[Action], vars: &Vars, ex: &dyn Executor) -> Vec<StepResult> {
    let mut out = Vec::with_capacity(actions.len());
    let mut previous = String::new();
    let mut stopped = false;
    for a in actions {
        if stopped {
            out.push(step(&a.tool, false, "not_run", ""));
            continue;
        }
        let schema = builtin(&a.tool).map(|b| b.schema).or_else(|| ex.spec(&a.tool).map(|s| s.1));
        let args = substitute(&a.args, vars, &previous, schema.as_ref());
        match run_one(name, a, &args, ex) {
            Ok((how, v)) => {
                previous = summarize(&v);
                out.push(step(&a.tool, true, how, previous.clone()));
            }
            Err((how, e)) => {
                stopped = true;
                out.push(step(&a.tool, false, how, e));
            }
        }
    }
    out
}

/// One-line summary of a run's steps.
pub fn steps_summary(steps: &[StepResult]) -> String {
    let done = steps.iter().filter(|s| s.ok).count();
    match steps.iter().find(|s| !s.ok && s.how != "not_run") {
        Some(f) => format!("{}: {}", f.tool, f.text),
        None => kinora_shell_core::trf!("%d of %d actions done", done, steps.len()),
    }
}

/// The real executor: kinora-agent (worker thread only — every call may block).
pub struct AgentExecutor;

impl Executor for AgentExecutor {
    fn spec(&self, tool: &str) -> Option<(Risk, Value)> {
        kinora_agent::tool(tool).map(|t| (t.risk, t.input_schema))
    }
    fn validate(&self, tool: &str, args: &Value) -> Result<(), String> {
        kinora_agent::validate(tool, args)
    }
    fn run(&self, tool: &str, args: &Value) -> Result<Value, String> {
        kinora_agent::execute(tool, args)
    }
    fn run_confirmed(&self, tool: &str, args: &Value) -> Result<Value, String> {
        kinora_agent::execute_confirmed(tool, args)
    }
    fn confirm_allowed(&self) -> bool {
        kinora_agent::confirm_allowed()
    }
    fn describe(&self, tool: &str, args: &Value) -> String {
        kinora_agent::describe_call(tool, args)
    }
    fn ask(&self, title: &str, text: &str) -> bool {
        kinora_agent::confirm::ask_titled(title, text)
    }
    fn sleep(&self, secs: u64) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
    }
    fn toast(&self, title: &str, text: &str) {
        use kinora_shell_core::services;
        if services::has_notch_toast() {
            services::notch_toast("\u{E8BD}", title, text, 6000);
        } else {
            services::notify(title, text);
        }
    }
    fn game_active(&self) -> bool {
        kinora_shell_core::services::game_active()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::model::Approval;
    use std::cell::RefCell;

    /// Records every call; never touches the PC.
    pub struct Fake {
        pub calls: RefCell<Vec<String>>,
        pub answer: bool,
        pub allowed: bool,
        pub game: bool,
        pub fail: Option<&'static str>,
    }

    impl Fake {
        pub fn new(answer: bool) -> Fake {
            Fake { calls: RefCell::new(Vec::new()), answer, allowed: true, game: false, fail: None }
        }
        pub fn log(&self) -> Vec<String> {
            self.calls.borrow().clone()
        }
    }

    fn risk_of(tool: &str) -> Option<Risk> {
        match tool {
            "scan_cleaner" | "prayer_times" => Some(Risk::Read),
            "notch_toast" | "start_focus" | "toggle_game_mode" => Some(Risk::Safe),
            "kill_process" | "extract_archive" | "set_setting" | "run_cleaner" => Some(Risk::Confirm),
            _ => None,
        }
    }

    impl Executor for Fake {
        fn spec(&self, tool: &str) -> Option<(Risk, Value)> {
            let schema = if tool == "notch_toast" { json!({"properties": {"title": {"type": "string", "maxLength": 10}, "text": {"type": "string", "maxLength": 20}}}) } else { json!({}) };
            risk_of(tool).map(|r| (r, schema))
        }
        fn validate(&self, tool: &str, args: &Value) -> Result<(), String> {
            if args.get("bad").is_some() {
                return Err(format!("{tool}: bad argument"));
            }
            Ok(())
        }
        fn run(&self, tool: &str, args: &Value) -> Result<Value, String> {
            assert_ne!(risk_of(tool), Some(Risk::Confirm), "a Confirm tool ran without confirmation");
            self.calls.borrow_mut().push(format!("run {tool} {}", approval::canonical(args)));
            if self.fail == Some(tool) {
                return Err("boom".into());
            }
            Ok(match tool {
                "scan_cleaner" => json!({"total": "1.5 GB", "categories": [{"label": "Temp files", "size": "1 GB", "files": 9}, {"label": "Thumbnails", "size": "0 B", "files": 0}]}),
                _ => json!({"status": "done"}),
            })
        }
        fn run_confirmed(&self, tool: &str, args: &Value) -> Result<Value, String> {
            self.calls.borrow_mut().push(format!("confirmed {tool} {}", approval::canonical(args)));
            Ok(json!({"status": "done"}))
        }
        fn confirm_allowed(&self) -> bool {
            self.allowed
        }
        fn describe(&self, tool: &str, args: &Value) -> String {
            format!("{tool} {}", approval::canonical(args))
        }
        fn ask(&self, _title: &str, text: &str) -> bool {
            self.calls.borrow_mut().push(format!("ask {text}"));
            self.answer
        }
        fn sleep(&self, secs: u64) {
            self.calls.borrow_mut().push(format!("sleep {secs}"));
        }
        fn toast(&self, title: &str, text: &str) {
            self.calls.borrow_mut().push(format!("toast {title} | {text}"));
        }
        fn game_active(&self) -> bool {
            self.game
        }
    }

    #[test]
    fn read_and_safe_run_directly_with_previous() {
        let ex = Fake::new(false);
        let acts = vec![
            Action::new("scan_cleaner", json!({})),
            Action::new("notch_toast", json!({"title": "Cleanup", "text": "{{previous}}"})),
            Action::new(WAIT, json!({"seconds": 2})),
            Action::new(NOTCH_MESSAGE, json!({"title": "Hi {{app}}", "text": "{{file}}"})),
        ];
        let vars = Vars { file: r"C:\a.zip".into(), app: "chrome".into() };
        let r = run_actions("Weekly", &acts, &vars, &ex);
        assert!(r.iter().all(|s| s.ok && s.how == "ran"), "{r:?}");
        let log = ex.log();
        assert_eq!(log[0], "run scan_cleaner {}");
        // {{previous}} filled in, cut to the schema's maxLength (20)
        assert_eq!(log[1], r#"run notch_toast {"text":"Can free 1.5 GB (Te…","title":"Cleanup"}"#);
        assert_eq!(log[2], "sleep 2");
        assert_eq!(log[3], r"toast Hi chrome | C:\a.zip");
        assert!(!log.iter().any(|l| l.starts_with("ask")));
        assert_eq!(steps_summary(&r), "4 of 4 actions done");
    }

    #[test]
    fn confirm_asks_each_time_by_default() {
        let yes = Fake::new(true);
        let a = vec![Action::new("kill_process", json!({"name": "chrome.exe"}))];
        let r = run_actions("Game time", &a, &Vars::default(), &yes);
        assert_eq!(yes.log(), vec![r#"ask Game time: kill_process {"name":"chrome.exe"}"#.to_string(), r#"confirmed kill_process {"name":"chrome.exe"}"#.to_string()]);
        assert_eq!(r[0].how, "asked");
        // "no" never runs it, and stops the rest
        let no = Fake::new(false);
        let a2 = vec![a[0].clone(), Action::new("notch_toast", json!({"title": "x"}))];
        let r = run_actions("Game time", &a2, &Vars::default(), &no);
        assert_eq!(no.log().len(), 1);
        assert!(no.log()[0].starts_with("ask"));
        assert_eq!((r[0].ok, r[0].how.as_str(), r[0].text.as_str()), (false, "declined", kinora_agent::DECLINED));
        assert_eq!((r[1].ok, r[1].how.as_str()), (false, "not_run"));
        assert!(steps_summary(&r).contains(kinora_agent::DECLINED));
    }

    #[test]
    fn approved_confirm_runs_without_asking_only_for_the_exact_call() {
        let ex = Fake::new(false);
        let mut a = Action::new("set_setting", json!({"key": "notch.hints.wave", "value": false}));
        a.approval = approval::approve(&a, 5);
        let r = run_actions("Battery", &[a.clone()], &Vars::default(), &ex);
        assert_eq!(r[0].how, "approved");
        assert_eq!(ex.log(), vec![r#"confirmed set_setting {"key":"notch.hints.wave","value":false}"#.to_string()]);
        // edited arguments: the old approval does not apply → asks (and the fake says no)
        let ex2 = Fake::new(false);
        let mut edited = a.clone();
        edited.args["value"] = json!(true);
        let r = run_actions("Battery", &[edited], &Vars::default(), &ex2);
        assert_eq!(r[0].how, "declined");
        assert!(ex2.log()[0].starts_with("ask"));
        assert!(!ex2.log().iter().any(|l| l.starts_with("confirmed")));
        // a forged approval is ignored too
        let ex3 = Fake::new(false);
        let mut forged = a.clone();
        forged.approval = Some(Approval { hash: "f".repeat(64), at: 0 });
        assert_eq!(run_actions("Battery", &[forged], &Vars::default(), &ex3)[0].how, "declined");
        // the Settings switch off: refused before asking, even when approved
        let mut off = Fake::new(true);
        off.allowed = false;
        let r = run_actions("Battery", &[a], &Vars::default(), &off);
        assert_eq!(r[0].text, kinora_agent::NOT_ALLOWED);
        assert!(off.log().is_empty());
    }

    #[test]
    fn placeholders_in_confirm_args_always_ask() {
        let ex = Fake::new(true);
        let mut a = Action::new("extract_archive", json!({"path": "{{file}}", "dest": "folder"}));
        a.approval = Some(Approval { hash: approval::hash(&a.tool, &a.args), at: 1 });
        let r = run_actions("Zip", &[a], &Vars { file: r"C:\d\x.zip".into(), app: String::new() }, &ex);
        assert_eq!(r[0].how, "asked");
        assert_eq!(ex.log()[0], r#"ask Zip: extract_archive {"dest":"folder","path":"C:\\d\\x.zip"}"#);
    }

    #[test]
    fn failures_and_unknown_tools() {
        let mut ex = Fake::new(true);
        ex.fail = Some("scan_cleaner");
        let r = run_actions("x", &[Action::new("scan_cleaner", json!({})), Action::new(WAIT, json!({"seconds": 1}))], &Vars::default(), &ex);
        assert_eq!((r[0].how.as_str(), r[0].text.as_str(), r[1].how.as_str()), ("failed", "boom", "not_run"));
        let ex = Fake::new(true);
        let r = run_actions("x", &[Action::new("format_disk", json!({}))], &Vars::default(), &ex);
        assert_eq!(r[0].text, "unknown tool: format_disk");
        let r = run_actions("x", &[Action::new("scan_cleaner", json!({"bad": 1}))], &Vars::default(), &ex);
        assert_eq!(r[0].text, "scan_cleaner: bad argument");
        let r = run_actions("x", &[Action::new(WAIT, json!({"seconds": 0}))], &Vars::default(), &ex);
        assert!(!r[0].ok);
        assert!(ex.log().is_empty());
    }

    #[test]
    fn game_mode_on_does_not_toggle_off() {
        let mut ex = Fake::new(true);
        ex.game = true;
        let r = run_actions("x", &[Action::new(GAME_MODE_ON, json!({}))], &Vars::default(), &ex);
        assert!(r[0].ok && ex.log().is_empty());
        ex.game = false;
        run_actions("x", &[Action::new(GAME_MODE_ON, json!({}))], &Vars::default(), &ex);
        assert_eq!(ex.log(), vec!["run toggle_game_mode {}".to_string()]);
    }

    #[test]
    fn summaries() {
        let p = json!({"times": [{"name": "Fajr", "time": "04:50"}, {"name": "Dhuhr", "time": "11:45"}], "next": null});
        assert_eq!(summarize(&p), "Fajr 04:50 · Dhuhr 11:45");
        assert_eq!(summarize(&json!({"total": "0 B", "categories": []})), "Can free 0 B");
        assert_eq!(summarize(&json!({"muted": true, "truncated": true})), "muted: true");
        assert_eq!(summarize(&json!({})), "OK");
        assert_eq!(summarize(&Value::Null), "OK");
        assert!(summarize(&json!({"status": "x".repeat(500)})).chars().count() <= 200);
    }

    #[test]
    fn registry_validation() {
        assert!(validate_action(&Action::new("scan_cleaner", json!({}))).is_ok());
        assert!(validate_action(&Action::new("start_timer", json!({}))).unwrap_err().contains("minutes"));
        assert!(validate_action(&Action::new("nope", json!({}))).unwrap_err().starts_with("unknown tool"));
        assert!(validate_action(&Action::new(WAIT, json!({"seconds": 5}))).is_ok());
        assert!(validate_action(&Action::new(WAIT, json!({}))).is_err());
        assert!(validate_action(&Action::new("extract_archive", json!({"path": "{{file}}"}))).is_ok());
        let names: Vec<String> = catalog().into_iter().map(|t| t.name).collect();
        assert!(names.contains(&"kill_process".to_string()) && names.contains(&WAIT.to_string()));
        let mut uniq = names.clone();
        uniq.sort();
        uniq.dedup();
        assert_eq!(uniq.len(), names.len(), "a built-in shadows a kinora-agent tool");
    }
}
