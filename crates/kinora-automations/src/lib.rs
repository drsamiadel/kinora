//! # kinora-automations
//!
//! "When <trigger> [and <conditions>] do <actions>": schedules and event reactions whose actions
//! are [`kinora_agent`] tool calls (plus `wait`, `notch_message`, `game_mode_on`). The hub page is
//! `app/src/tools/automations.rs`; Settings → Automations holds the master switch.
//!
//! | Module | What |
//! |---|---|
//! | [`model`] | the format (`automations.json`, versioned) and the run log (`automation-runs.json`) |
//! | [`cron`] | `"m h dom mon dow"` parser and DST-correct next-run search |
//! | [`time`] | civil time over a [`time::Tz`] (Windows zones, fakes for tests) |
//! | [`schedule`] | next due time of time / prayer triggers, missed-run rules, rate limit |
//! | [`matching`] | event triggers and conditions as pure functions |
//! | [`approval`] | "Allowed without asking": SHA-256 of the exact tool + arguments |
//! | [`runner`] | runs actions, Confirm handling, placeholders, the [`runner::Executor`] seam |
//! | [`forms`] | editor fields from a tool's input schema |
//! | [`templates`] | one-click starters |
//! | [`spec`] | the AI hook: [`add_from_spec`] + [`schema`] |
//! | [`sensors`] | idle, power, network / Wi-Fi, processes, folder and download watchers |
//! | `engine` | the shell-thread module |
//!
//! ## Confirm tools
//!
//! A [`kinora_agent::Risk::Confirm`] action runs only after the user's on-screen yes
//! (`kinora_agent::confirm`, the default "Ask me each time"), or with an explicit stored
//! approval whose hash still matches the exact tool + arguments ("Allowed without asking (I
//! approve now)"); editing the arguments resets it. See [`runner`].
//!
//! ## Thread rules
//!
//! The API below works from any thread (the store is a mutex; engine work is posted to the
//! shell thread). Actions run on worker threads.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod approval;
pub mod cron;
mod engine;
pub mod forms;
pub mod matching;
pub mod model;
pub mod runner;
pub mod schedule;
pub mod sensors;
pub mod spec;
pub mod store;
pub mod templates;
pub mod text;
pub mod time;

use kinora_shell_core::Module;

pub use model::{Action, Approval, Automation, Condition, CreatedBy, RunRecord, StepResult, Trigger};
pub use spec::{add_from_spec, add_from_value, parse_spec, schema};

/// Settings page title.
pub const PAGE: &str = "Automations";
/// Hub tool id (`services::open_tool`).
pub const TOOL_ID: &str = "automations";

/// Settings keys (`automations.*`).
pub mod keys {
    /// Master switch (default on).
    pub const ENABLED: &str = "automations.enabled";
    /// Run missed time triggers after wake (default on).
    pub const RUN_MISSED: &str = "automations.runMissed";
    /// Notify on runs: 0 never, 1 failures (default), 2 every run.
    pub const NOTIFY: &str = "automations.notify";
}

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(engine::AutomationsModule)]
}

/// Changes on every edit / run (poll it from the view).
pub fn version() -> u64 {
    store::version()
}

/// Every automation.
pub fn list() -> Vec<Automation> {
    store::with(|s| s.file.automations.clone())
}

/// One automation.
pub fn get(id: u64) -> Option<Automation> {
    store::get(id)
}

/// Its runs, newest first.
pub fn runs(id: u64) -> Vec<RunRecord> {
    store::with(|s| s.runs.of(id).iter().rev().cloned().collect())
}

/// Are its actions running now?
pub fn is_running(id: u64) -> bool {
    store::is_running(id)
}

/// Why the file could not be read (shown in the view).
pub fn load_error() -> Option<String> {
    store::with(|s| s.error.clone())
}

/// Check an automation (shape + every action against the registry).
pub fn validate(a: &Automation) -> Result<(), String> {
    a.validate_shape()?;
    for act in &a.actions {
        runner::validate_action(act)?;
    }
    Ok(())
}

/// Save an edited automation (`id == 0` or unknown = new). Stale approvals are dropped.
/// Returns the id.
pub fn upsert(a: &Automation) -> Result<u64, String> {
    validate(a)?;
    let mut a = a.clone();
    approval::reset_stale(&mut a.actions);
    let id = if a.id != 0 && store::get(a.id).is_some() {
        let id = a.id;
        store::update(id, |x| x.take_config(&a));
        id
    } else {
        store::insert(a)
    };
    engine::reload();
    Ok(id)
}

/// Delete an automation and its log.
pub fn delete(id: u64) {
    store::remove(id);
    engine::reload();
}

/// Copy an automation (switched off, approvals not copied). Returns the new id.
pub fn duplicate(id: u64) -> Option<u64> {
    let mut a = store::get(id)?;
    a.name = kinora_shell_core::trf!("%ls (copy)", a.name);
    a.enabled = false;
    a.created_by = CreatedBy::User;
    a.created = 0;
    for act in &mut a.actions {
        act.approval = None;
    }
    let id = store::insert(a);
    engine::reload();
    Some(id)
}

/// Switch an automation on / off.
pub fn set_enabled(id: u64, on: bool) {
    store::update(id, |a| {
        a.enabled = on;
        // a time that passed while it was off is not "missed"
        a.next_due = None;
    });
    engine::reload();
}

/// Add a template (see [`templates::TEMPLATES`]). Returns the new id.
pub fn add_template(template: &str) -> Option<u64> {
    let a = templates::build(template)?;
    let id = store::insert(a);
    engine::reload();
    Some(id)
}

/// Run an automation now (conditions and the game rule are skipped; Confirm actions still ask).
pub fn run_now(id: u64) {
    engine::fire(id, "manual", runner::Vars::default(), String::new());
}

/// The next `n` times a time trigger runs (UTC epoch seconds; empty for event triggers or an
/// invalid schedule).
pub fn preview(t: &Trigger, n: usize) -> Vec<i64> {
    let mut out = Vec::new();
    let mut after = time::now();
    let anchor = matches!(t, Trigger::Every { .. }).then_some(after);
    while out.len() < n {
        match engine::next_due(t, after, anchor) {
            Some(x) if x > after => {
                out.push(x);
                after = x;
            }
            _ => break,
        }
    }
    out
}
