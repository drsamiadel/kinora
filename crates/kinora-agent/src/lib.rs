//! # kinora-agent
//!
//! The tools an AI agent can use to drive Kinora, in one registry, plus the `kinora.exe --mcp`
//! server that offers them to Claude Desktop / Claude Code (and any MCP client).
//!
//! ```ignore
//! for t in kinora_agent::tools() { /* give t.name / t.description / t.input_schema to the LLM */ }
//! let args = serde_json::json!({ "minutes": 25 });
//! println!("{}", kinora_agent::describe_call("start_timer", &args)); // "Start a 25-minute timer"
//! match kinora_agent::execute("start_timer", &args) {
//!     Ok(result) => { /* small JSON for the LLM */ }
//!     Err(e) if e == kinora_agent::NEEDS_CONFIRMATION => { /* ask the user, then execute_confirmed */ }
//!     Err(e) => { /* plain-text error for the LLM */ }
//! }
//! ```
//!
//! ## Confirmation is owned by the caller
//!
//! [`execute`] refuses every [`Risk::Confirm`] tool with `Err("needs_confirmation")` (before it
//! touches anything). The caller (the in-app agent UI, or the MCP pipe handler in [`pipe`])
//! shows the user [`describe_call`] and only after an explicit OK calls [`execute_confirmed`].
//! [`execute_confirmed`] also honours Settings → Agent → "Allow AI tools to change things"
//! ([`keys::ALLOW_CONFIRM`]): when that is off, Confirm tools are refused outright.
//! [`execute_with`] wraps the whole flow around a confirmation callback; [`confirm::ask`] is the
//! stock callback (the `services::confirm` provider, or Kinora's own dialog).
//!
//! ## Execution
//!
//! Blocking, from any worker thread; on the shell thread (the notch) and the GPUI thread use
//! [`execute_async`] (several tools wait for those threads, and the confirmation UI runs there;
//! on the shell thread the blocking calls refuse with [`ON_SHELL_THREAD`]).
//! Arguments are validated against the tool's schema ([`schema`]) first.
//! Each call runs on its own worker thread (COM initialised) with a per-tool time limit and a
//! panic guard, so `execute` never panics and never waits longer than the limit. Actions that
//! must happen on the shell / GPUI thread are queued there (`runtime::post`, `services::*`) and
//! the call returns once queued. Results are small JSON objects (long lists are cut and say
//! `"truncated": true`); errors are plain English strings.
//!
//! | Module | What |
//! |---|---|
//! | [`schema`] | strict JSON-Schema-subset validator |
//! | [`mcp`] | MCP (JSON-RPC 2.0, newline-delimited stdio) server, transport-independent |
//! | [`pipe`] | `\\.\pipe\Kinora.Agent` (token-authenticated) server + client, the `--mcp` entry |
//! | [`confirm`] | ask the user to allow a Confirm tool (`services::confirm` or Kinora's dialog) |
//! | [`module`] | Settings → Agent page, pipe lifetime, recording-state tracking |
//! | [`screen`] | computer use: `look` (UI Automation elements of the window in front) and `act` (click / type / keys / scroll, stops when the user takes over) |
#![cfg(windows)]
#![warn(missing_docs)]

pub mod confirm;
pub mod mcp;
pub mod module;
pub mod pipe;
pub mod schema;
pub mod screen;

mod describe;
mod exec;
mod specs;
mod sysinfo;

use std::time::Duration;

use kinora_shell_core::{settings, Module};
use serde_json::Value;

pub use specs::{SetKind, CLEANER_CATEGORIES, FOCUS_FEATURES, SETTINGS, TOOL_PAGES};

/// How much a tool can change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Risk {
    /// Only reads state.
    Read,
    /// Changes something harmless / easily undone (opens a page, starts a timer, adds a task).
    Safe,
    /// Needs the user's OK before running (deletes, kills, cleans, changes settings).
    Confirm,
}

impl Risk {
    /// `"read"` / `"safe"` / `"confirm"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Risk::Read => "read",
            Risk::Safe => "safe",
            Risk::Confirm => "confirm",
        }
    }
}

/// One tool the agent can call.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    /// Stable snake_case name (`"start_timer"`).
    pub name: &'static str,
    /// English description for the LLM.
    pub description: &'static str,
    /// JSON Schema (`{"type":"object","properties":{…},"required":[…]}`) of the arguments.
    pub input_schema: Value,
    /// What it can change.
    pub risk: Risk,
    /// Short English UI label (translate with `kinora_shell_core::tr`).
    pub title: &'static str,
}

/// The error [`execute`] returns for a [`Risk::Confirm`] tool.
pub const NEEDS_CONFIRMATION: &str = "needs_confirmation";
/// The error [`execute_with`] (and the MCP server) returns when the user said no / did not answer.
pub const DECLINED: &str = "declined by the user";
/// The error for Confirm tools while Settings → Agent → "Allow AI tools to change things" is off.
pub const NOT_ALLOWED: &str = "changing things is turned off in Kinora (Settings → Agent → Allow AI tools to change things)";
/// `kinora.exe --mcp`: run the MCP server on stdin / stdout.
pub const MCP_ARG: &str = "--mcp";
/// Settings page title (also its id for `services::open_settings`).
pub const PAGE: &str = "Agent";

/// Settings keys (`agent.*`).
pub mod keys {
    /// Confirm tools may run after the user's OK (default on). Off = always refused.
    pub const ALLOW_CONFIRM: &str = "agent.allowConfirm";
    /// Serve `\\.\pipe\Kinora.Agent` for `kinora.exe --mcp` (Claude Desktop / Claude Code), default on.
    pub const MCP: &str = "agent.mcp";
    /// `look` / `act` may read and use the screen (default off).
    pub const COMPUTER_USE: &str = crate::screen::KEY;
}

/// Every tool, in a stable order (Read, then Safe, then Confirm).
pub fn tools() -> Vec<ToolSpec> {
    specs::defs().iter().map(specs::spec).collect()
}

/// One tool by name.
pub fn tool(name: &str) -> Option<ToolSpec> {
    specs::def(name).map(specs::spec)
}

/// A human sentence for a call, in the UI language ("Start a 25-minute timer"). Unknown tools /
/// odd arguments still give a readable sentence.
pub fn describe_call(name: &str, args: &Value) -> String {
    describe::describe(name, &normalize(args))
}

/// Check `args` against the tool's schema (and that the tool exists).
pub fn validate(name: &str, args: &Value) -> Result<(), String> {
    let d = specs::def(name).ok_or_else(|| format!("unknown tool: {name}"))?;
    schema::validate(&(d.schema)(), &normalize(args))
}

/// Are Confirm tools allowed at all (Settings → Agent)?
pub fn confirm_allowed() -> bool {
    settings::get_bool(keys::ALLOW_CONFIRM, true)
}

/// `null` arguments mean "none" (some clients send that for tools without parameters).
fn normalize(args: &Value) -> Value {
    if args.is_null() {
        Value::Object(Default::default())
    } else {
        args.clone()
    }
}

/// The gate between validation and running: `confirmed` = the caller got the user's OK,
/// `allowed` = [`confirm_allowed`].
pub(crate) fn gate(risk: Risk, confirmed: bool, allowed: bool) -> Result<(), &'static str> {
    match risk {
        Risk::Confirm if !confirmed => Err(NEEDS_CONFIRMATION),
        Risk::Confirm if !allowed => Err(NOT_ALLOWED),
        _ => Ok(()),
    }
}

fn prepare(name: &str, args: &Value, confirmed: bool) -> Result<(&'static specs::Def, Value), String> {
    let d = specs::def(name).ok_or_else(|| format!("unknown tool: {name}"))?;
    let args = normalize(args);
    schema::validate(&(d.schema)(), &args)?;
    // The setting is read only when it matters (a confirmed Confirm tool).
    let allowed = d.risk != Risk::Confirm || !confirmed || confirm_allowed();
    gate(d.risk, confirmed, allowed).map_err(str::to_owned)?;
    Ok((d, args))
}

/// The error for a blocking call made on the shell thread.
pub const ON_SHELL_THREAD: &str = "kinora_agent::execute blocks: call execute_async on the shell thread";

/// Run a tool (any thread but the shell thread; may block up to the tool's limit; never
/// panics). Arguments are validated against the tool's schema. [`Risk::Confirm`] tools return
/// `Err("needs_confirmation")` without doing anything. On the shell thread (the notch) or the
/// GPUI thread, use [`execute_async`]: several tools wait for those threads.
/// What kinora-automations provides (set by the app at startup; kinora-automations depends on
/// this crate, so it cannot be called directly).
#[derive(Clone, Copy)]
pub struct AutomationHooks {
    /// Validate and save an automation spec (created by the assistant); returns its id.
    pub add: fn(&Value) -> Result<u64, String>,
    /// JSON schema of a spec.
    pub schema: fn() -> Value,
    /// Dry check of a spec (nothing saved), run before the user is asked.
    pub check: fn(&Value) -> Result<(), String>,
}

static AUTOMATIONS: std::sync::OnceLock<AutomationHooks> = std::sync::OnceLock::new();

/// Connect the automations crate (`add_automation`, `automation_schema`).
pub fn set_automation_hooks(h: AutomationHooks) {
    let _ = AUTOMATIONS.set(h);
}

pub(crate) fn automation_hooks() -> Option<AutomationHooks> {
    AUTOMATIONS.get().copied()
}

pub fn execute(name: &str, args: &Value) -> Result<Value, String> {
    let (d, args) = prepare(name, args, false)?;
    run(d, args, false)
}

/// Run a tool after the caller got the user's explicit OK for exactly this call (also runs
/// Read / Safe tools). Refused while Confirm tools are turned off in Settings → Agent.
pub fn execute_confirmed(name: &str, args: &Value) -> Result<Value, String> {
    let (d, args) = prepare(name, args, true)?;
    run(d, args, true)
}

/// [`execute`] (or [`execute_confirmed`] when `confirmed`) on a worker thread; `done` gets the
/// result **on that worker thread** (forward it with `runtime::post` / a channel). For the shell
/// and GPUI threads, which must never block.
pub fn execute_async(name: &str, args: &Value, confirmed: bool, done: impl FnOnce(Result<Value, String>) + Send + 'static) {
    let (n, a) = (name.to_owned(), args.clone());
    let job = move || done(if confirmed { execute_confirmed(&n, &a) } else { execute(&n, &a) });
    if let Err(e) = std::thread::Builder::new().name("kinora-agent-call".into()).spawn(job) {
        kinora_shell_core::util::log(format!("agent: could not start a worker thread: {e}"));
    }
}

/// The whole flow: Read / Safe tools run at once; for a Confirm tool `ask(describe_call(..))` is
/// called (blocking; e.g. [`confirm::ask`]) and the tool runs only when it returns true
/// (else `Err(DECLINED)`). Validation and the Settings switch are checked before asking.
pub fn execute_with(name: &str, args: &Value, ask: impl FnOnce(&str) -> bool) -> Result<Value, String> {
    let d = specs::def(name).ok_or_else(|| format!("unknown tool: {name}"))?;
    if d.risk != Risk::Confirm {
        // Some calls of a Safe tool ask first (an `act` click on "Delete").
        return match execute(name, args) {
            Err(e) if e == NEEDS_CONFIRMATION => {
                let a = normalize(args);
                if !confirm_allowed() {
                    Err(NOT_ALLOWED.into())
                } else if !ask(&describe_call(name, &a)) {
                    Err(DECLINED.into())
                } else {
                    execute_confirmed(name, &a)
                }
            }
            r => r,
        };
    }
    let a = normalize(args);
    schema::validate(&(d.schema)(), &a)?;
    if !confirm_allowed() {
        return Err(NOT_ALLOWED.into());
    }
    // Never ask the user about something that would fail anyway.
    if name == "add_automation" {
        if let Some(h) = automation_hooks() {
            (h.check)(a.get("spec").unwrap_or(&Value::Null))?;
        }
    }
    if !ask(&describe_call(name, &a)) {
        return Err(DECLINED.into());
    }
    execute_confirmed(name, &a)
}

/// Largest result (serialised bytes) handed back; bigger lists are cut.
pub const MAX_RESULT: usize = 48 * 1024;

fn run(d: &'static specs::Def, args: Value, confirmed: bool) -> Result<Value, String> {
    if kinora_shell_core::runtime::is_shell_thread() {
        return Err(ON_SHELL_THREAD.into());
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let name = d.name;
    let spawned = std::thread::Builder::new().name(format!("kinora-agent-{name}")).spawn(move || {
        let _com = sysinfo::Com::init();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exec::run(name, &args, confirmed)));
        let r = r.unwrap_or_else(|_| Err(format!("{name} failed unexpectedly")));
        let _ = tx.send(r);
    });
    if spawned.is_err() {
        return Err("could not start a worker thread".into());
    }
    match rx.recv_timeout(Duration::from_secs(d.secs)) {
        Ok(Ok(v)) => Ok(fit(v, MAX_RESULT)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(format!("{name} did not finish within {} s (it may still complete)", d.secs)),
    }
}

/// Cut the longest arrays of `v` (by halves) until it serialises to at most `max` bytes, and
/// add `"truncated": true` to the top-level object when anything was cut.
pub fn fit(mut v: Value, max: usize) -> Value {
    fn longest(v: &Value) -> usize {
        match v {
            Value::Array(a) => a.len().max(a.iter().map(longest).max().unwrap_or(0)),
            Value::Object(m) => m.values().map(longest).max().unwrap_or(0),
            _ => 0,
        }
    }
    fn halve(v: &mut Value, n: usize) -> bool {
        match v {
            Value::Array(a) if a.len() == n => {
                a.truncate(n / 2);
                true
            }
            Value::Array(a) => a.iter_mut().any(|x| halve(x, n)),
            Value::Object(m) => m.values_mut().any(|x| halve(x, n)),
            _ => false,
        }
    }
    let size = |v: &Value| serde_json::to_string(v).map(|s| s.len()).unwrap_or(usize::MAX);
    let mut cut = false;
    while size(&v) > max {
        let n = longest(&v);
        if n < 2 || !halve(&mut v, n) {
            break;
        }
        cut = true;
    }
    if size(&v) > max {
        return serde_json::json!({"truncated": true, "error": "the result was too large"});
    }
    if cut {
        if let Value::Object(m) = &mut v {
            m.insert("truncated".into(), Value::Bool(true));
        }
    }
    v
}

/// `kinora.exe --mcp`: the MCP server (stdin / stdout). `full` = every argument including the
/// exe. `None` for any other command line.
pub fn cli(full: &[String]) -> Option<i32> {
    (full.get(1).map(String::as_str) == Some(MCP_ARG)).then(pipe::run_mcp_stdio)
}

/// Shell-thread modules of this crate (started by the app inside `runtime::spawn_with`).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::AgentModule::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn registry_is_consistent() {
        let all = tools();
        assert!(all.len() >= 40, "{}", all.len());
        let mut names = std::collections::HashSet::new();
        for t in &all {
            assert!(names.insert(t.name), "duplicate {}", t.name);
            assert!(t.name.chars().all(|c| c.is_ascii_lowercase() || c == '_'), "{}", t.name);
            assert_eq!(t.input_schema["type"], "object", "{}", t.name);
            assert_eq!(t.input_schema["additionalProperties"], false, "{}", t.name);
            assert!(!t.description.is_empty() && !t.title.is_empty());
            for r in t.input_schema["required"].as_array().unwrap() {
                assert!(t.input_schema["properties"].get(r.as_str().unwrap()).is_some(), "{}: required {r} not a property", t.name);
            }
            assert_eq!(tool(t.name).unwrap().risk, t.risk);
        }
        for n in ["run_cleaner", "empty_recycle_bin", "uninstall_app", "set_setting", "delete_file", "kill_process", "extract_archive", "compress_video"] {
            assert_eq!(tool(n).unwrap().risk, Risk::Confirm, "{n}");
        }
        assert_eq!(tool("look").unwrap().risk, Risk::Read);
        assert_eq!(tool("act").unwrap().risk, Risk::Safe);
        for n in ["system_status", "list_tools", "get_setting", "list_tasks", "list_alarms", "list_downloads", "now_playing", "prayer_times", "search_files", "disk_usage", "scan_cleaner"] {
            assert_eq!(tool(n).unwrap().risk, Risk::Read, "{n}");
        }
        assert!(tool("nope").is_none());
    }

    #[test]
    fn confirm_tools_are_gated() {
        // Nothing runs: the gate answers before any worker starts.
        for t in tools().into_iter().filter(|t| t.risk == Risk::Confirm) {
            let args = match t.name {
                "uninstall_app" => json!({"name": "Some App"}),
                "set_setting" => json!({"key": "notch.enabled", "value": true}),
                "delete_file" => json!({"path": "C:\\nonexistent\\x.txt"}),
                "kill_process" => json!({"name": "notepad.exe"}),
                "extract_archive" | "compress_video" => json!({"path": "C:\\nonexistent\\x.zip"}),
                "add_automation" => json!({"spec": {"name": "test"}}),
                _ => json!({}),
            };
            assert_eq!(execute(t.name, &args).unwrap_err(), NEEDS_CONFIRMATION, "{}", t.name);
            // invalid arguments are reported before the confirmation question
            assert_ne!(execute(t.name, &json!({"bogus": 1})).unwrap_err(), NEEDS_CONFIRMATION, "{}", t.name);
        }
        assert_eq!(gate(Risk::Confirm, false, true), Err(NEEDS_CONFIRMATION));
        assert_eq!(gate(Risk::Confirm, true, false), Err(NOT_ALLOWED));
        assert_eq!(gate(Risk::Confirm, true, true), Ok(()));
        assert_eq!(gate(Risk::Safe, false, false), Ok(()));
        assert_eq!(gate(Risk::Read, false, false), Ok(()));
        // a declined confirmation never runs the tool
        let mut asked = String::new();
        let r = execute_with("empty_recycle_bin", &json!({}), |q| {
            asked = q.to_owned();
            false
        });
        let e = r.unwrap_err();
        assert!(e == DECLINED || e == NOT_ALLOWED, "{e}");
        if e == DECLINED {
            assert!(!asked.is_empty());
        }
    }

    #[test]
    fn validation_errors() {
        assert_eq!(execute("nope", &json!({})).unwrap_err(), "unknown tool: nope");
        assert_eq!(execute("start_timer", &json!({})).unwrap_err(), "missing argument: minutes");
        assert_eq!(execute("start_timer", &json!({"minutes": "5"})).unwrap_err(), "minutes: must be an integer");
        assert_eq!(execute("start_timer", &json!({"minutes": 0})).unwrap_err(), "minutes: must be at least 1");
        assert!(execute("take_screenshot", &json!({"mode": "window"})).unwrap_err().starts_with("mode: must be one of"));
        assert_eq!(validate("list_tools", &Value::Null), Ok(()));
        assert_eq!(execute("open_url", &json!({"url": "file:///C:/Windows/x"})).unwrap_err(), "only http:// and https:// addresses can be opened");
    }

    #[test]
    fn read_tools_run() {
        let v = execute("list_tools", &json!({})).unwrap();
        assert!(v["tools"].as_array().unwrap().iter().any(|t| t["id"] == "clean"));
    }

    #[test]
    fn fit_cuts_lists() {
        let v = json!({"items": (0..10_000).map(|i| format!("item {i}")).collect::<Vec<_>>(), "n": 1});
        let f = fit(v, 4096);
        assert!(serde_json::to_string(&f).unwrap().len() <= 4096);
        assert_eq!(f["truncated"], true);
        assert_eq!(f["n"], 1);
        let small = json!({"a": [1, 2]});
        assert_eq!(fit(small.clone(), 4096), small);
    }

    #[test]
    fn cli_ignores_foreign_args() {
        assert_eq!(cli(&["kinora.exe".into()]), None);
        assert_eq!(cli(&["kinora.exe".into(), "--startup".into()]), None);
    }
}
