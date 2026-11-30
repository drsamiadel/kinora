//! The automation format (`%APPDATA%\Kinora\automations.json`, versioned) and its run log
//! (`automation-runs.json`, the last [`MAX_RUNS`] runs of each automation).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cron::Cron;
use crate::time;

/// Version of `automations.json` written by this build.
pub const VERSION: u32 = 1;
/// Runs kept per automation.
pub const MAX_RUNS: usize = 50;
/// Most actions in one automation.
pub const MAX_ACTIONS: usize = 20;
/// Most conditions in one automation.
pub const MAX_CONDITIONS: usize = 10;

fn yes() -> bool {
    true
}

/// Who made an automation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CreatedBy {
    /// The user (editor, template).
    #[default]
    User,
    /// The AI assistant ([`crate::add_from_spec`]).
    Assistant,
}

/// When an automation runs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    /// At a local time on chosen days (`days`: 0 = Sunday … 6 = Saturday; empty = every day).
    At {
        /// `"HH:MM"`, 24-hour.
        time: String,
        /// Days of the week.
        #[serde(default)]
        days: Vec<u8>,
    },
    /// Every N minutes (hours = multiples of 60).
    Every {
        /// Interval in minutes (1 … 10080).
        minutes: u32,
    },
    /// A cron expression `"m h dom mon dow"` in local time.
    Cron {
        /// The expression.
        expr: String,
    },
    /// When Kinora starts (at sign-in when it starts with Windows), after a delay.
    Startup {
        /// Seconds to wait (0 … 3600).
        #[serde(default)]
        delay_secs: u32,
    },
    /// An app starts (its first window appears, or Game Mode detects it).
    AppStart {
        /// Exe name or part of it (`"chrome"`, `"VALORANT"`).
        name: String,
    },
    /// An app exits (its last window closed, or its game session ended).
    AppExit {
        /// Exe name or part of it.
        name: String,
    },
    /// Game Mode detected a game (`name` empty = any game).
    GameStart {
        /// Exe name or part of it; empty = any.
        #[serde(default)]
        name: String,
    },
    /// A game session ended.
    GameExit {
        /// Exe name or part of it; empty = any.
        #[serde(default)]
        name: String,
    },
    /// No keyboard / mouse input for N minutes.
    Idle {
        /// Minutes.
        minutes: u32,
    },
    /// Input again after at least N idle minutes.
    BackFromIdle {
        /// Minutes.
        minutes: u32,
    },
    /// The PC switched to battery.
    OnBattery,
    /// The PC was plugged in.
    PluggedIn,
    /// A network connection came up (`wifi` = only this Wi-Fi name; empty = any).
    NetworkConnected {
        /// Wi-Fi name (SSID); empty = any network.
        #[serde(default)]
        wifi: String,
    },
    /// The PC lost its network connection.
    NetworkDisconnected,
    /// A Kinora download finished (`ext`: only these extensions, comma separated; empty = any).
    DownloadFinished {
        /// Extensions, e.g. `"zip, rar"`.
        #[serde(default)]
        ext: String,
    },
    /// A prayer time arrived (`prayer`: `any`, `fajr`, `dhuhr`, `asr`, `maghrib`, `isha`),
    /// `offset_min` minutes before (negative) or after.
    Prayer {
        /// Which prayer.
        #[serde(default = "any")]
        prayer: String,
        /// Minutes after (negative = before), −120 … 120.
        #[serde(default)]
        offset_min: i32,
    },
    /// A focus (Pomodoro) session started.
    FocusStart,
    /// A focus session ended.
    FocusEnd,
    /// A file appeared in a folder (not its sub-folders).
    FileAdded {
        /// Folder; empty = the Downloads folder.
        #[serde(default)]
        folder: String,
        /// Name pattern with `*` / `?` (`"*.zip"`); empty = any file.
        #[serde(default)]
        pattern: String,
    },
}

fn any() -> String {
    "any".into()
}

/// The prayer names [`Trigger::Prayer`] accepts, with their index in `kinora_faith::NAMES`.
pub const PRAYERS: [(&str, usize); 5] = [("fajr", 0), ("dhuhr", 2), ("asr", 3), ("maghrib", 4), ("isha", 5)];

/// Trigger kinds in editor order: `(type id, English label)`.
pub const TRIGGER_KINDS: [(&str, &str); 19] = [
    ("at", "At a time"),
    ("every", "Every few minutes / hours"),
    ("cron", "Cron schedule"),
    ("startup", "When Kinora starts"),
    ("app_start", "An app starts"),
    ("app_exit", "An app exits"),
    ("game_start", "A game starts"),
    ("game_exit", "A game ends"),
    ("idle", "I'm away (idle)"),
    ("back_from_idle", "I'm back"),
    ("on_battery", "On battery"),
    ("plugged_in", "Plugged in"),
    ("network_connected", "Network connected"),
    ("network_disconnected", "Network disconnected"),
    ("download_finished", "A download finished"),
    ("prayer", "Prayer time"),
    ("focus_start", "Focus session starts"),
    ("focus_end", "Focus session ends"),
    ("file_added", "A file lands in a folder"),
];

impl Trigger {
    /// The `type` id.
    pub fn kind(&self) -> &'static str {
        match self {
            Trigger::At { .. } => "at",
            Trigger::Every { .. } => "every",
            Trigger::Cron { .. } => "cron",
            Trigger::Startup { .. } => "startup",
            Trigger::AppStart { .. } => "app_start",
            Trigger::AppExit { .. } => "app_exit",
            Trigger::GameStart { .. } => "game_start",
            Trigger::GameExit { .. } => "game_exit",
            Trigger::Idle { .. } => "idle",
            Trigger::BackFromIdle { .. } => "back_from_idle",
            Trigger::OnBattery => "on_battery",
            Trigger::PluggedIn => "plugged_in",
            Trigger::NetworkConnected { .. } => "network_connected",
            Trigger::NetworkDisconnected => "network_disconnected",
            Trigger::DownloadFinished { .. } => "download_finished",
            Trigger::Prayer { .. } => "prayer",
            Trigger::FocusStart => "focus_start",
            Trigger::FocusEnd => "focus_end",
            Trigger::FileAdded { .. } => "file_added",
        }
    }

    /// A default trigger of a kind (for the editor).
    pub fn default_of(kind: &str) -> Trigger {
        match kind {
            "every" => Trigger::Every { minutes: 60 },
            "cron" => Trigger::Cron { expr: "0 9 * * 1-5".into() },
            "startup" => Trigger::Startup { delay_secs: 30 },
            "app_start" => Trigger::AppStart { name: String::new() },
            "app_exit" => Trigger::AppExit { name: String::new() },
            "game_start" => Trigger::GameStart { name: String::new() },
            "game_exit" => Trigger::GameExit { name: String::new() },
            "idle" => Trigger::Idle { minutes: 10 },
            "back_from_idle" => Trigger::BackFromIdle { minutes: 10 },
            "on_battery" => Trigger::OnBattery,
            "plugged_in" => Trigger::PluggedIn,
            "network_connected" => Trigger::NetworkConnected { wifi: String::new() },
            "network_disconnected" => Trigger::NetworkDisconnected,
            "download_finished" => Trigger::DownloadFinished { ext: String::new() },
            "prayer" => Trigger::Prayer { prayer: any(), offset_min: 0 },
            "focus_start" => Trigger::FocusStart,
            "focus_end" => Trigger::FocusEnd,
            "file_added" => Trigger::FileAdded { folder: String::new(), pattern: String::new() },
            _ => Trigger::At { time: "09:00".into(), days: Vec::new() },
        }
    }

    /// Scheduled by time (next-due, missed runs) rather than by an event.
    pub fn is_timed(&self) -> bool {
        matches!(self, Trigger::At { .. } | Trigger::Every { .. } | Trigger::Cron { .. } | Trigger::Prayer { .. })
    }

    /// Reacts to games / apps (may run while a game is running).
    pub fn is_game_trigger(&self) -> bool {
        matches!(self, Trigger::GameStart { .. } | Trigger::GameExit { .. } | Trigger::AppStart { .. } | Trigger::AppExit { .. })
    }

    /// The cron equivalent of an `At` / `Cron` trigger.
    pub fn cron(&self) -> Option<Result<Cron, String>> {
        match self {
            Trigger::At { time: t, days } => Some(time::parse_hm(t).map(|m| Cron::daily(m, days)).ok_or_else(|| format!("'{t}' is not a time like 22:00"))),
            Trigger::Cron { expr } => Some(Cron::parse(expr)),
            _ => None,
        }
    }

    /// Check the parameters.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(c) = self.cron() {
            c?;
        }
        match self {
            Trigger::At { days, .. } if days.iter().any(|d| *d > 6) => Err("days are 0 (Sunday) … 6 (Saturday)".into()),
            Trigger::Every { minutes } if *minutes == 0 || *minutes > 10_080 => Err("the interval is 1 minute … 7 days".into()),
            Trigger::Startup { delay_secs } if *delay_secs > 3600 => Err("the delay is at most 3600 seconds".into()),
            Trigger::AppStart { name } | Trigger::AppExit { name } if name.trim().is_empty() => Err("name the app (its exe name, e.g. chrome.exe)".into()),
            Trigger::AppStart { name } | Trigger::AppExit { name } | Trigger::GameStart { name } | Trigger::GameExit { name } if name.len() > 100 => Err("the app name is too long".into()),
            Trigger::Idle { minutes } | Trigger::BackFromIdle { minutes } if *minutes == 0 || *minutes > 1440 => Err("idle minutes are 1 … 1440".into()),
            Trigger::Prayer { prayer, offset_min } => {
                if prayer != "any" && !PRAYERS.iter().any(|p| p.0 == prayer) {
                    return Err(format!("unknown prayer '{prayer}' (any, fajr, dhuhr, asr, maghrib, isha)"));
                }
                if offset_min.abs() > 120 {
                    return Err("the offset is −120 … 120 minutes".into());
                }
                Ok(())
            }
            Trigger::FileAdded { folder, pattern } if folder.len() > 260 || pattern.len() > 100 => Err("the folder or pattern is too long".into()),
            Trigger::NetworkConnected { wifi } if wifi.len() > 32 => Err("a Wi-Fi name has at most 32 characters".into()),
            Trigger::DownloadFinished { ext } if ext.len() > 100 => Err("too many extensions".into()),
            _ => Ok(()),
        }
    }
}

/// An optional check made when the trigger fires.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Condition {
    /// Only between two local times (`to` before `from` wraps past midnight).
    TimeWindow {
        /// `"HH:MM"`.
        from: String,
        /// `"HH:MM"`.
        to: String,
    },
    /// Only on these days (0 = Sunday … 6 = Saturday).
    Days {
        /// Days of the week.
        days: Vec<u8>,
    },
    /// Only while on battery.
    OnBattery,
    /// Only while plugged in.
    OnAc,
    /// Only while a game runs (`name` empty = any game).
    GameRunning {
        /// Exe name or part; empty = any.
        #[serde(default)]
        name: String,
    },
    /// Only while no game runs.
    NoGame,
    /// Only while an app runs.
    AppRunning {
        /// Exe name or part.
        name: String,
    },
    /// Only while an app does not run.
    AppNotRunning {
        /// Exe name or part.
        name: String,
    },
}

/// Condition kinds in editor order: `(type id, English label)`.
pub const CONDITION_KINDS: [(&str, &str); 8] = [
    ("time_window", "Between times"),
    ("days", "On days"),
    ("on_battery", "On battery"),
    ("on_ac", "Plugged in"),
    ("game_running", "A game is running"),
    ("no_game", "No game is running"),
    ("app_running", "An app is running"),
    ("app_not_running", "An app is not running"),
];

impl Condition {
    /// The `type` id.
    pub fn kind(&self) -> &'static str {
        match self {
            Condition::TimeWindow { .. } => "time_window",
            Condition::Days { .. } => "days",
            Condition::OnBattery => "on_battery",
            Condition::OnAc => "on_ac",
            Condition::GameRunning { .. } => "game_running",
            Condition::NoGame => "no_game",
            Condition::AppRunning { .. } => "app_running",
            Condition::AppNotRunning { .. } => "app_not_running",
        }
    }

    /// A default condition of a kind.
    pub fn default_of(kind: &str) -> Condition {
        match kind {
            "days" => Condition::Days { days: vec![1, 2, 3, 4, 5] },
            "on_battery" => Condition::OnBattery,
            "on_ac" => Condition::OnAc,
            "game_running" => Condition::GameRunning { name: String::new() },
            "no_game" => Condition::NoGame,
            "app_running" => Condition::AppRunning { name: String::new() },
            "app_not_running" => Condition::AppNotRunning { name: String::new() },
            _ => Condition::TimeWindow { from: "09:00".into(), to: "17:00".into() },
        }
    }

    /// Check the parameters.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Condition::TimeWindow { from, to } => {
                time::parse_hm(from).ok_or_else(|| format!("'{from}' is not a time like 09:00"))?;
                time::parse_hm(to).ok_or_else(|| format!("'{to}' is not a time like 17:00"))?;
                Ok(())
            }
            Condition::Days { days } if days.is_empty() || days.iter().any(|d| *d > 6) => Err("choose at least one day (0 = Sunday … 6 = Saturday)".into()),
            Condition::AppRunning { name } | Condition::AppNotRunning { name } if name.trim().is_empty() || name.len() > 100 => Err("name the app (its exe name)".into()),
            Condition::GameRunning { name } if name.len() > 100 => Err("the game name is too long".into()),
            _ => Ok(()),
        }
    }

    /// Needs the process list.
    pub fn needs_processes(&self) -> bool {
        matches!(self, Condition::AppRunning { .. } | Condition::AppNotRunning { .. })
    }
}

/// The user's explicit "allowed without asking" for one Confirm action: valid only while the
/// action's tool and arguments still hash to `hash` (see [`crate::approval`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    /// SHA-256 (hex) of the tool name + canonical arguments.
    pub hash: String,
    /// When the user approved (UTC epoch seconds).
    pub at: i64,
}

/// One step: a kinora-agent tool call (or a built-in: `wait`, `notch_message`, `game_mode_on`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// Tool name.
    pub tool: String,
    /// Arguments (JSON object). Strings may hold `{{file}}`, `{{app}}`, `{{previous}}`.
    #[serde(default = "empty_object")]
    pub args: Value,
    /// For Confirm tools: the stored approval ("Allowed without asking"); `None` = ask each time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
}

fn empty_object() -> Value {
    Value::Object(Default::default())
}

impl Action {
    /// A call without approval.
    pub fn new(tool: &str, args: Value) -> Action {
        Action { tool: tool.into(), args, approval: None }
    }
}

/// How the last run ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastResult {
    /// Every action succeeded.
    pub ok: bool,
    /// Short English summary.
    pub text: String,
}

/// One automation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Automation {
    /// Unique id (> 0).
    pub id: u64,
    /// Name.
    pub name: String,
    /// On / off.
    #[serde(default = "yes")]
    pub enabled: bool,
    /// When.
    pub trigger: Trigger,
    /// Extra checks (all must hold).
    #[serde(default)]
    pub conditions: Vec<Condition>,
    /// What to do, in order.
    #[serde(default)]
    pub actions: Vec<Action>,
    /// Time triggers: run once after a missed time (PC asleep / Kinora closed), within the grace period.
    #[serde(default = "yes")]
    pub run_if_missed: bool,
    /// May run while a game is running (game / app triggers always may).
    #[serde(default)]
    pub during_games: bool,
    /// Last run (UTC epoch seconds).
    #[serde(default)]
    pub last_run: Option<i64>,
    /// How the last run ended.
    #[serde(default)]
    pub last_result: Option<LastResult>,
    /// Time triggers: the next due time (kept so missed runs are noticed after a restart).
    #[serde(default)]
    pub next_due: Option<i64>,
    /// Who made it.
    #[serde(default)]
    pub created_by: CreatedBy,
    /// Created (UTC epoch seconds).
    #[serde(default)]
    pub created: i64,
}

impl Automation {
    /// A new automation (id assigned by the store).
    pub fn new(name: &str, trigger: Trigger, actions: Vec<Action>) -> Automation {
        Automation {
            id: 0,
            name: name.into(),
            enabled: true,
            trigger,
            conditions: Vec::new(),
            actions,
            run_if_missed: true,
            during_games: false,
            last_run: None,
            last_result: None,
            next_due: None,
            created_by: CreatedBy::User,
            created: 0,
        }
    }

    /// Copy the user-editable fields of `from` (keeps the id and the run state).
    pub fn take_config(&mut self, from: &Automation) {
        let schedule_changed = self.trigger != from.trigger;
        self.name = from.name.clone();
        self.enabled = from.enabled;
        self.trigger = from.trigger.clone();
        self.conditions = from.conditions.clone();
        self.actions = from.actions.clone();
        self.run_if_missed = from.run_if_missed;
        self.during_games = from.during_games;
        if schedule_changed {
            self.next_due = None;
        }
    }

    /// Check everything but the actions' tools (see [`crate::runner::validate_actions`]).
    pub fn validate_shape(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("give the automation a name".into());
        }
        if self.name.chars().count() > 80 {
            return Err("the name has at most 80 characters".into());
        }
        self.trigger.validate()?;
        if self.conditions.len() > MAX_CONDITIONS {
            return Err(format!("at most {MAX_CONDITIONS} conditions"));
        }
        for c in &self.conditions {
            c.validate()?;
        }
        if self.actions.is_empty() {
            return Err("add at least one action".into());
        }
        if self.actions.len() > MAX_ACTIONS {
            return Err(format!("at most {MAX_ACTIONS} actions"));
        }
        Ok(())
    }
}

/// `automations.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct File {
    /// Format version ([`VERSION`]).
    pub version: u32,
    /// The automations.
    #[serde(default)]
    pub automations: Vec<Automation>,
}

impl File {
    /// Parse; a newer version is refused (never overwritten by an older build).
    pub fn parse(text: &str) -> Result<File, String> {
        let f: File = serde_json::from_str(text).map_err(|e| format!("automations.json: {e}"))?;
        if f.version > VERSION {
            return Err(format!("automations.json is version {} (this Kinora reads {VERSION})", f.version));
        }
        Ok(f)
    }
    /// Pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

/// What one action did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepResult {
    /// Tool name.
    pub tool: String,
    /// Succeeded.
    pub ok: bool,
    /// How it was allowed / why it did not run: `ran`, `asked`, `approved`, `declined`,
    /// `failed`, `not_run`.
    pub how: String,
    /// Result summary or error (English).
    pub text: String,
}

/// One run in the log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    /// Started (UTC epoch seconds).
    pub at: i64,
    /// Why: `schedule`, `missed`, `manual`, `event`, `startup`.
    pub cause: String,
    /// Detail (the app, the file, …).
    #[serde(default)]
    pub detail: String,
    /// Every action succeeded.
    pub ok: bool,
    /// Set when the run was skipped (English reason).
    #[serde(default)]
    pub skipped: String,
    /// Each action.
    #[serde(default)]
    pub steps: Vec<StepResult>,
}

/// `automation-runs.json`: id → newest-last runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunsFile {
    /// Format version.
    pub version: u32,
    /// Runs by automation id (as text).
    #[serde(default)]
    pub runs: std::collections::BTreeMap<String, Vec<RunRecord>>,
}

impl RunsFile {
    /// Add a run (keeps the last [`MAX_RUNS`]).
    pub fn push(&mut self, id: u64, r: RunRecord) {
        let v = self.runs.entry(id.to_string()).or_default();
        v.push(r);
        if v.len() > MAX_RUNS {
            let cut = v.len() - MAX_RUNS;
            v.drain(..cut);
        }
    }
    /// Runs of an automation, newest last.
    pub fn of(&self, id: u64) -> &[RunRecord] {
        self.runs.get(&id.to_string()).map(Vec::as_slice).unwrap_or(&[])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Automation {
        let mut a = Automation::new(
            "Friday cleanup",
            Trigger::At { time: "22:00".into(), days: vec![5] },
            vec![Action::new("scan_cleaner", json!({})), Action::new("notch_toast", json!({"title": "Cleanup", "text": "{{previous}}"}))],
        );
        a.id = 7;
        a.conditions = vec![Condition::TimeWindow { from: "20:00".into(), to: "02:00".into() }, Condition::NoGame];
        a.actions[1].approval = None;
        a.last_run = Some(1_700_000_000);
        a.last_result = Some(LastResult { ok: true, text: "2 steps".into() });
        a
    }

    #[test]
    fn json_round_trip() {
        let mut f = File { version: VERSION, automations: vec![sample()] };
        let mut b = Automation::new("Every trigger", Trigger::FileAdded { folder: "".into(), pattern: "*.zip".into() }, vec![]);
        b.id = 8;
        b.created_by = CreatedBy::Assistant;
        b.actions.push(Action { tool: "extract_archive".into(), args: json!({"path": "{{file}}"}), approval: Some(Approval { hash: "ab".into(), at: 5 }) });
        f.automations.push(b);
        for (k, _) in TRIGGER_KINDS {
            let mut a = Automation::new(k, Trigger::default_of(k), vec![Action::new("wait", json!({"seconds": 1}))]);
            assert_eq!(a.trigger.kind(), k);
            a.id = 100;
            f.automations.push(a);
        }
        for (k, _) in CONDITION_KINDS {
            assert_eq!(Condition::default_of(k).kind(), k);
        }
        let text = f.to_json();
        let back = File::parse(&text).unwrap();
        assert_eq!(back, f);
        // the tagged format the AI writes
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(v["automations"][0]["trigger"], json!({"type": "at", "time": "22:00", "days": [5]}));
        assert_eq!(v["automations"][1]["created_by"], "assistant");
        assert!(v["automations"][0]["actions"][0].get("approval").is_none());
    }

    #[test]
    fn defaults_and_versions() {
        let f = File::parse(r#"{"version":1,"automations":[{"id":1,"name":"x","trigger":{"type":"on_battery"}}]}"#).unwrap();
        let a = &f.automations[0];
        assert!(a.enabled && a.run_if_missed && !a.during_games && a.actions.is_empty() && a.created_by == CreatedBy::User);
        let p = File::parse(r#"{"version":1,"automations":[{"id":1,"name":"x","trigger":{"type":"prayer"}}]}"#).unwrap();
        assert_eq!(p.automations[0].trigger, Trigger::Prayer { prayer: "any".into(), offset_min: 0 });
        assert!(File::parse(r#"{"version":2,"automations":[]}"#).unwrap_err().contains("version 2"));
        assert!(File::parse(r#"{"version":1,"automations":[{"id":1,"name":"x","trigger":{"type":"nope"}}]}"#).is_err());
    }

    #[test]
    fn validation() {
        assert!(sample().validate_shape().is_ok());
        let bad = |t: Trigger| t.validate().is_err();
        assert!(bad(Trigger::At { time: "25:00".into(), days: vec![] }));
        assert!(bad(Trigger::At { time: "10:00".into(), days: vec![7] }));
        assert!(bad(Trigger::Every { minutes: 0 }));
        assert!(bad(Trigger::Cron { expr: "* * *".into() }));
        assert!(bad(Trigger::AppStart { name: " ".into() }));
        assert!(bad(Trigger::Prayer { prayer: "noon".into(), offset_min: 0 }));
        assert!(bad(Trigger::Prayer { prayer: "fajr".into(), offset_min: -200 }));
        assert!(!bad(Trigger::GameStart { name: "".into() }));
        let mut a = sample();
        a.actions.clear();
        assert!(a.validate_shape().is_err());
        a = sample();
        a.name = "  ".into();
        assert!(a.validate_shape().is_err());
        assert!(Condition::Days { days: vec![] }.validate().is_err());
        assert!(Condition::TimeWindow { from: "9".into(), to: "10:00".into() }.validate().is_err());
    }

    #[test]
    fn take_config_keeps_run_state() {
        let mut stored = sample();
        stored.next_due = Some(99);
        let mut edited = sample();
        edited.name = "Renamed".into();
        edited.last_run = None;
        stored.take_config(&edited);
        assert_eq!(stored.name, "Renamed");
        assert_eq!(stored.last_run, Some(1_700_000_000));
        assert_eq!(stored.next_due, Some(99)); // same trigger
        edited.trigger = Trigger::Every { minutes: 5 };
        stored.take_config(&edited);
        assert_eq!(stored.next_due, None);
    }

    #[test]
    fn run_log_is_capped() {
        let mut r = RunsFile { version: 1, ..Default::default() };
        for i in 0..60 {
            r.push(3, RunRecord { at: i, cause: "manual".into(), detail: String::new(), ok: true, skipped: String::new(), steps: vec![] });
        }
        assert_eq!(r.of(3).len(), MAX_RUNS);
        assert_eq!(r.of(3)[0].at, 10);
        assert!(r.of(4).is_empty());
        let back: RunsFile = serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }
}
