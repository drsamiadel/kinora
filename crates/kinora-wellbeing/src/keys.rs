//! Settings keys (all prefixed `wellbeing.`) and their defaults.

/// Settings page "Screen time".
pub const PAGE_SCREEN: &str = "Screen time";
/// Settings page "Eye care & breaks".
pub const PAGE_EYES: &str = "Eye care & breaks";

/// Track screen time (bool, true).
pub const ENABLED: &str = "wellbeing.enabled";
/// Tracking paused by the user (bool, false).
pub const PAUSED: &str = "wellbeing.paused";
/// Track sites in browsers (bool, true).
pub const SITES: &str = "wellbeing.sites";
/// Minutes without input before the clock stops (number, 3).
pub const IDLE_MIN: &str = "wellbeing.idleMin";
/// History retention (choice index into [`KEEP_CHOICES`], 2 = 1 year).
pub const KEEP: &str = "wellbeing.keep";
/// Retention choices.
pub const KEEP_CHOICES: [&str; 4] = ["30 days", "90 days", "1 year", "Forever"];
/// Weekend days (choice index into [`crate::goals::WEEKENDS`]).
pub const WEEKEND: &str = "wellbeing.weekend";
/// Goals (list of `target|minutes|days`).
pub const GOALS: &str = "wellbeing.goals";
/// Notify when a goal is exceeded (bool, true).
pub const GOAL_TOASTS: &str = "wellbeing.goalToasts";
/// Goals already notified today (list: first item the date, then goal strings).
pub const GOALS_NOTIFIED: &str = "wellbeing.goalsNotified";
/// User category mapping (list of `key=category`).
pub const CATEGORY_MAP: &str = "wellbeing.categoryMap";
/// Exe paths Game Mode reported as games (list).
pub const LEARNED_GAMES: &str = "wellbeing.learnedGames";
/// Apps not tracked (list of app ids).
pub const EXCLUDE: &str = "wellbeing.exclude";

/// 20-20-20 reminders (bool, true).
pub const EYE_ON: &str = "wellbeing.eye.enabled";
/// 20-20-20 interval in minutes (20).
pub const EYE_EVERY: &str = "wellbeing.eye.every";
/// Stand-up reminders (bool, true).
pub const STAND_ON: &str = "wellbeing.stand.enabled";
/// Stand-up interval in minutes (50).
pub const STAND_EVERY: &str = "wellbeing.stand.every";
/// Water reminders (bool, false).
pub const WATER_ON: &str = "wellbeing.water.enabled";
/// Water interval in minutes (60).
pub const WATER_EVERY: &str = "wellbeing.water.every";
/// Hold reminders while the microphone is in use (bool, true).
pub const QUIET_CALLS: &str = "wellbeing.quiet.calls";
/// Hotkey: skip the current / next break (combo, none).
pub const SKIP_HOTKEY: &str = "wellbeing.skipHotkey";
/// Evening Night light reminder (bool, false).
pub const NIGHT_ON: &str = "wellbeing.night.enabled";
/// Time of the Night light reminder (`HH:MM`, "19:00").
pub const NIGHT_AT: &str = "wellbeing.night.time";
/// Play the Windows notification sound with each break reminder (default on).
pub const SOUND: &str = "wellbeing.sound";
