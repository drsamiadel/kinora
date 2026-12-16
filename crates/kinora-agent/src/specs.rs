//! The tool registry: names, LLM descriptions, argument schemas, risk, time limits.

use serde_json::{json, Value};

use crate::{Risk, ToolSpec};

/// Hub pages `open_tool` accepts: `(id, English title)` (the app's `tools::all()` plus the two
/// studio windows the hub adds itself).
pub const TOOL_PAGES: &[(&str, &str)] = &[
    ("record", "Screen recorder"),
    ("audio-studio", "Audio studio"),
    ("game", "Game Mode"),
    ("profiles", "App profiles"),
    ("startup", "Startup apps"),
    ("processes", "What's slowing my PC"),
    ("network", "Network"),
    ("health", "Temperatures & health"),
    ("tweaks", "Windows tweaks"),
    ("clean", "Cleaner"),
    ("diskmap", "Disk space"),
    ("uninstall", "Uninstaller"),
    ("clipboard", "Clipboard"),
    ("search", "Quick search"),
    ("shot", "Screenshot"),
    ("share", "Send to phone"),
    ("downloads", "Downloads"),
    ("snippets", "Text expander"),
    ("wintools", "Window tools"),
    ("pdf", "PDF reader"),
    ("ai", "AI"),
    ("pdftools", "PDF tools"),
    ("archives", "Archives"),
    ("images", "Image tools"),
    ("compress", "Compress videos"),
    ("workspaces", "Workspaces"),
    ("screentime", "Screen time"),
    ("eyecare", "Eye care & breaks"),
    ("rename", "Bulk renamer"),
    ("organizer", "Downloads organizer"),
    ("explorer-menu", "Explorer menu"),
    ("quran", "Quran"),
    ("prayer", "Prayer times"),
    ("notes", "Notes"),
    ("audio", "Mic & audio"),
    ("devtools", "Developer tools"),
];

/// Browser-extension focus switches `focus_feature` accepts: `(feature, settings key, English)`.
pub const FOCUS_FEATURES: &[(&str, &str, &str)] = {
    use kinora_bridge::config::keys as k;
    &[
        ("youtube_shorts", k::YT_SHORTS, "Hide YouTube Shorts"),
        ("youtube_recommendations", k::YT_RECS, "Hide YouTube recommendations"),
        ("youtube_autoplay", k::YT_AUTOPLAY, "Turn off YouTube autoplay"),
        ("youtube_comments", k::YT_COMMENTS, "Hide YouTube comments"),
        ("youtube_audio_only", k::AUDIO_ONLY, "Audio only on YouTube"),
        ("instagram_reels", k::IG_REELS, "Hide Instagram Reels and Explore"),
        ("instagram_feed", k::IG_FEED, "Hide the Instagram home feed"),
        ("facebook_reels", k::FB_REELS, "Hide Facebook Reels and Watch"),
        ("facebook_feed", k::FB_FEED, "Hide the Facebook home feed"),
        ("tiktok", k::TIKTOK, "Block TikTok"),
        ("x_following", k::X_FOLLOWING, "X: Following instead of For you"),
        ("hide_counts", k::HIDE_COUNTS, "Hide like and view counts"),
        ("scroll_brake", k::SCROLL_BRAKE, "Infinite scroll brake"),
        ("mindful_pause", k::PAUSE, "Mindful pause on distracting sites"),
        ("grayscale", k::GRAYSCALE, "Grayscale on distracting sites"),
        ("daily_limits", k::LIMITS, "Daily time limits"),
        ("block_during_pomodoro", k::FOCUS_POMODORO, "Block distracting sites during Pomodoro focus"),
        ("focus_schedule", k::FOCUS_SCHEDULE, "Block distracting sites on a schedule"),
    ]
};

/// What a setting key holds (the `get_setting` / `set_setting` allowlist).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SetKind {
    /// true / false.
    Bool(bool),
    /// Whole number in range, default.
    Int(i64, i64, i64),
    /// Number in range, default.
    Num(f64, f64, f64),
    /// Text up to this many characters, default.
    Str(usize, &'static str),
}

/// `(key, kind, writable by set_setting, English meaning)`. Nothing secret (API keys live in the
/// credential store, never in settings) and nothing that weakens a protection.
pub const SETTINGS: &[(&str, SetKind, bool, &str)] = {
    use kinora_bridge::config::keys as k;
    use SetKind::*;
    &[
        ("general.language", Int(0, 0, 20), true, "UI language (0 = like Windows; see Settings → General)"),
        ("general.notify", Bool(true), true, "Show notifications"),
        ("general.tray", Bool(true), false, "Icon in the notification area"),
        ("general.startup", Bool(false), false, "Start with Windows"),
        ("notch.enabled", Bool(true), true, "Show the notch"),
        ("notch.showDate", Bool(false), true, "Show the date next to the time in the notch"),
        ("notch.hideIdle", Bool(false), true, "Notch hidden until something happens"),
        ("notch.timer", Bool(true), true, "Notch timer, stopwatch and Pomodoro"),
        ("notch.timer.minutes", Num(5.0, 1.0, 600.0), true, "Default countdown minutes"),
        ("notch.pomodoro.work", Num(25.0, 1.0, 180.0), true, "Pomodoro focus minutes"),
        ("notch.pomodoro.break", Num(5.0, 1.0, 60.0), true, "Pomodoro break minutes"),
        ("notch.alarms", Bool(true), true, "Alarms in the notch"),
        ("notch.hints.wave", Bool(true), true, "Edge wave with Kinora suggestions"),
        ("wellbeing.sound", Bool(true), true, "Sound with eye-care and break reminders"),
        ("quran.reciter", Str(64, kinora_quran::DEFAULT_RECITER), true, "Quran reciter id (e.g. ar.alafasy)"),
        (k::SITES, Str(1000, kinora_bridge::config::DEFAULT_SITES), true, "Distracting sites (comma separated)"),
        (k::FOCUS_HOURS, Str(200, "09:00-12:00, 14:00-17:00"), true, "Focus schedule hours"),
        (k::LIMIT_LIST, Str(1000, kinora_bridge::config::DEFAULT_LIMITS), true, "Daily limits, site=minutes"),
        (k::PAUSE_SECONDS, Num(5.0, 3.0, 30.0), true, "Mindful pause seconds"),
        (k::SCROLL_SCREENS, Num(20.0, 5.0, 100.0), true, "Scroll brake after this many screens"),
        (k::TO_KINORA, Bool(false), true, "Browser downloads go to Kinora"),
    ]
};

/// The allowlist entry of a settings key.
pub fn setting(key: &str) -> Option<(&'static str, SetKind, bool, &'static str)> {
    SETTINGS.iter().copied().find(|s| s.0 == key)
}

/// Cleaner categories an agent may scan / run (none that needs administrator rights or takes
/// hours; "Old downloads" moves user files and stays a UI-only choice).
pub const CLEANER_CATEGORIES: &[&str] = &["recycle", "temp", "browser", "shaders", "pkg", "thumbs", "dumps", "appcache", "oldversions", "updaters", "gamelogs"];

pub(crate) struct Def {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub risk: Risk,
    /// Time limit of one call (s); Confirm tools: after the user's OK.
    pub secs: u64,
    pub schema: fn() -> Value,
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

fn none() -> Value {
    obj(json!({}), &[])
}

fn ids(list: impl Iterator<Item = &'static str>) -> Value {
    Value::Array(list.map(|s| Value::String(s.into())).collect())
}

const URL_DESC: &str = "An http:// or https:// address";

macro_rules! def {
    ($name:literal, $title:literal, $risk:ident, $secs:expr, $desc:literal, $schema:expr) => {
        Def { name: $name, title: $title, description: $desc, risk: Risk::$risk, secs: $secs, schema: $schema }
    };
}

pub(crate) fn defs() -> &'static [Def] {
    static D: &[Def] = &[
        // ---- Read ------------------------------------------------------------------------------
        def!("automation_schema", "Automation format", Read, 3,
            "The JSON schema of a Kinora automation (triggers, conditions, actions). Read it before add_automation.",
            none),
        def!("system_status", "System status", Read, 8,
            "Current PC status: CPU load, memory use, GPU load / temperature (when available), free space on every drive, battery and whether the internet is reachable.",
            none),
        def!("list_tools", "List Kinora tools", Read, 3,
            "List Kinora's tool pages (id and title) that open_tool can open.",
            none),
        def!("get_setting", "Read a setting", Read, 3,
            "Read one Kinora setting. Only these keys are allowed: general.language, general.notify, general.tray, general.startup, notch.enabled, notch.showDate, notch.hideIdle, notch.timer, notch.timer.minutes, notch.pomodoro.work, notch.pomodoro.break, notch.alarms, quran.reciter, browser.sites, browser.focus.hours, browser.limits.list, browser.pause.seconds, browser.scrollBrake.screens, browser.toKinora. Leave key empty to list them all with their values.",
            || obj(json!({"key": {"type": "string", "maxLength": 64, "description": "Setting key; empty = all allowed keys"}}), &[])),
        def!("list_tasks", "List tasks", Read, 3,
            "List the user's tasks and reminders (the notch's task list): text, due time (local, when set) and whether done.",
            || obj(json!({"include_done": {"type": "boolean", "description": "Also list finished tasks (default false)"}}), &[])),
        def!("list_alarms", "List alarms", Read, 3,
            "List the alarms set in the notch (time, label, repeat days, on/off) and the next ring.",
            none),
        def!("timer_status", "Timer status", Read, 4,
            "What the notch's timer / stopwatch / Pomodoro is doing now, and the next alarm.",
            none),
        def!("list_downloads", "List downloads", Read, 3,
            "List Kinora's downloads (newest first): name, status, progress, speed and file path.",
            || obj(json!({"limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "At most this many (default 15)"}}), &[])),
        def!("now_playing", "Now playing", Read, 6,
            "What is playing: Kinora's Quran player, Kinora's audio player (Listen) and the Windows media session (Spotify, browsers, …).",
            none),
        def!("prayer_times", "Prayer times", Read, 4,
            "Today's prayer times at the location set in Kinora (Fajr, Sunrise, Dhuhr, Asr, Maghrib, Isha) and the next prayer.",
            none),
        def!("search_files", "Search files", Read, 9,
            "Search the user's files and folders by name with Windows Search (the index Kinora's quick search uses). Returns paths.",
            || obj(json!({
                "query": {"type": "string", "minLength": 1, "maxLength": 200, "description": "Words of the file or folder name"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "description": "At most this many (default 20)"}
            }), &["query"])),
        def!("disk_usage", "Disk usage", Read, 20,
            "Size summary of a folder or drive: the biggest sub-folders and files (quick, bounded scan; sizes may be partial on huge drives).",
            || obj(json!({"path": {"type": "string", "minLength": 1, "maxLength": 260, "description": "Folder or drive, e.g. C:\\ or C:\\Users\\me\\Downloads (default: the user's profile folder)"}}), &[])),
        def!("scan_cleaner", "Measure cleanup", Read, 90,
            "Measure how much space Kinora's cleaner could free, per category, without deleting anything. Run this before run_cleaner.",
            || obj(json!({"categories": {"type": "array", "items": {"type": "string", "enum": ids(CLEANER_CATEGORIES.iter().copied())}, "maxItems": 20, "description": "Categories (default: the ones switched on in Settings → Cleaner)"}}), &[])),
        def!("look", "Read the screen", Read, 15,
            "Read the window in front (or the one whose title contains `window`) as text, one control per line: `id role \"name\" = \"value\" [password] [disabled] [focused]`. Use the ids with act. Kinora's own windows are skipped. Much faster and cheaper than a screenshot; pass `query` to list only controls whose name or value contains it. Needs Settings → Agent → 'Let AI tools see and use the screen'.",
            || obj(json!({
                "window": {"type": "string", "maxLength": 100, "description": "Part of the window title; empty = the window in front"},
                "query": {"type": "string", "maxLength": 100, "description": "Only controls whose name or value contains this"}
            }), &[])),
        // ---- Safe ------------------------------------------------------------------------------
        def!("act", "Use the screen", Safe, 60,
            "Click, type, press keys and scroll in the window from the last look, several steps in one call, then read the screen again (the result's `screen` is a fresh look, so you rarely need a separate look). Steps run in order; each step has exactly one action: {\"click\": id} | {\"double_click\": id} | {\"right_click\": id} | {\"click_at\": [x, y]} | {\"type\": text} (\\n presses Enter) | {\"keys\": \"ctrl+l\"} (space-separated chords, e.g. \"ctrl+a delete\") | {\"scroll\": lines, \"on\": id} (positive = down) | {\"focus\": window title part} | {\"wait_ms\": ms} | {\"wait_for_title\": text, \"timeout_ms\": ms}. Batch the steps you are sure of to save round trips. A click on Delete / Send / Pay and similar buttons asks the user on screen first (the answer may be 'declined by the user'). If the user moves the mouse or presses a key, the call stops and says so: then stop and ask the user. Never types into password boxes.",
            || obj(json!({
                "steps": {"type": "array", "minItems": 1, "maxItems": 30, "items": {"type": "object"}, "description": "The actions, in order"},
                "look_after": {"type": "boolean", "description": "Read the screen again at the end (default true)"}
            }), &["steps"])),
        def!("open_tool", "Open a tool", Safe, 3,
            "Open a Kinora tool page in the hub window (ids from list_tools, e.g. clean, diskmap, game, quran, downloads, notes).",
            || obj(json!({"id": {"type": "string", "enum": ids(TOOL_PAGES.iter().map(|t| t.0))}}), &["id"])),
        def!("open_settings", "Open Settings", Safe, 3,
            "Open Kinora's Settings window, optionally on a page by its English title (General, Notch, Cleaner, Browser, Agent, …).",
            || obj(json!({"page": {"type": "string", "maxLength": 60, "description": "Page title; empty = General"}}), &[])),
        def!("start_timer", "Start a timer", Safe, 4,
            "Start a countdown timer in the notch.",
            || obj(json!({
                "minutes": {"type": "integer", "minimum": 1, "maximum": 600},
                "label": {"type": "string", "maxLength": 60, "description": "What it is for (shown in the confirmation toast)"}
            }), &["minutes"])),
        def!("start_stopwatch", "Start the stopwatch", Safe, 4,
            "Start the stopwatch in the notch.",
            none),
        def!("start_focus", "Start a focus session", Safe, 4,
            "Start a Pomodoro focus session in the notch. While it runs, the browser extension blocks distracting sites when 'block during Pomodoro' is on.",
            || obj(json!({
                "minutes": {"type": "integer", "minimum": 1, "maximum": 180, "description": "Focus length (default: the user's Pomodoro setting)"},
                "block_sites": {"type": "boolean", "description": "Also switch on blocking distracting sites during focus"}
            }), &[])),
        def!("add_task", "Add a task", Safe, 4,
            "Add a task / reminder to the notch's task list. A due time in the text (e.g. 'call mom tomorrow 5pm') becomes a reminder.",
            || obj(json!({
                "text": {"type": "string", "minLength": 1, "maxLength": 300},
                "due": {"type": "string", "maxLength": 40, "description": "Optional due time in words or HH:MM, e.g. 'tomorrow 9am', '18:30'"}
            }), &["text"])),
        def!("add_alarm", "Set an alarm", Safe, 4,
            "Set an alarm in the notch.",
            || obj(json!({
                "time": {"type": "string", "minLength": 4, "maxLength": 5, "description": "Local 24-hour time HH:MM"},
                "label": {"type": "string", "maxLength": 60},
                "repeat": {"type": "string", "enum": ["once", "daily", "weekdays", "weekends"], "description": "Default once"}
            }), &["time"])),
        def!("save_note", "Save a note", Safe, 4,
            "Save a quick note in Kinora's notes folder.",
            || obj(json!({
                "title": {"type": "string", "maxLength": 100},
                "text": {"type": "string", "minLength": 1, "maxLength": 20000}
            }), &["text"])),
        def!("play_quran", "Play Quran", Safe, 4,
            "Play the Quran recitation in Kinora's player (shown in the notch).",
            || obj(json!({
                "surah": {"type": "integer", "minimum": 1, "maximum": 114, "description": "Surah number (default: resume / Al-Fatihah)"},
                "reciter": {"type": "string", "maxLength": 64, "description": "Reciter id, e.g. ar.alafasy, ar.abdulbasitmurattal"}
            }), &[])),
        def!("pause_media", "Pause media", Safe, 5,
            "Pause what is playing: Kinora's Quran and audio players and the Windows media session.",
            none),
        def!("listen", "Listen to a page", Safe, 4,
            "Play the audio of a video page (YouTube, …) in Kinora's audio player, without the video.",
            || obj(json!({"url": {"type": "string", "minLength": 8, "maxLength": 2000, "description": URL_DESC}}), &["url"])),
        def!("download", "Download a file", Safe, 4,
            "Queue a file in Kinora's download manager.",
            || obj(json!({"url": {"type": "string", "minLength": 8, "maxLength": 2000, "description": URL_DESC}}), &["url"])),
        def!("download_video", "Download a video", Safe, 4,
            "Open Kinora's 'Download video' window for a video page; the user picks the quality there.",
            || obj(json!({
                "url": {"type": "string", "minLength": 8, "maxLength": 2000, "description": URL_DESC},
                "quality": {"type": "string", "enum": ["best", "1080p", "720p", "480p", "audio"], "description": "Preferred quality (a hint shown to the user)"}
            }), &["url"])),
        def!("take_screenshot", "Take a screenshot", Safe, 6,
            "Take a screenshot: 'area' lets the user select a region in Kinora's overlay; 'screen' saves the whole primary screen at once.",
            || obj(json!({"mode": {"type": "string", "enum": ["area", "screen"]}}), &["mode"])),
        def!("record_screen", "Screen recording", Safe, 4,
            "Start, stop or pause / resume Kinora's screen recording.",
            || obj(json!({"action": {"type": "string", "enum": ["start", "stop", "pause"]}}), &["action"])),
        def!("toggle_game_mode", "Toggle Game Mode", Safe, 3,
            "Start Game Mode for the app in front, or end the running Game Mode session.",
            none),
        def!("mute_mic", "Mute the microphone", Safe, 4,
            "Mute or unmute the microphone (system wide).",
            || obj(json!({"on": {"type": "boolean", "description": "true = mute, false = unmute"}}), &["on"])),
        def!("open_url", "Open a web page", Safe, 3,
            "Open a web address in the default browser.",
            || obj(json!({"url": {"type": "string", "minLength": 8, "maxLength": 2000, "description": URL_DESC}}), &["url"])),
        def!("open_app", "Open an app", Safe, 5,
            "Start an installed app by name (Kinora's quick search picks the best match).",
            || obj(json!({"name": {"type": "string", "minLength": 1, "maxLength": 100}}), &["name"])),
        def!("focus_feature", "Browser focus switch", Safe, 3,
            "Switch one of the browser extension's focus features on or off (hide Shorts, block TikTok, scroll brake, …).",
            || obj(json!({
                "feature": {"type": "string", "enum": ids(FOCUS_FEATURES.iter().map(|f| f.0))},
                "on": {"type": "boolean"}
            }), &["feature", "on"])),
        def!("notch_toast", "Show a message", Safe, 3,
            "Show a short message in the notch (or as a notification).",
            || obj(json!({
                "title": {"type": "string", "minLength": 1, "maxLength": 80},
                "text": {"type": "string", "maxLength": 200}
            }), &["title"])),
        // ---- Confirm ---------------------------------------------------------------------------
        def!("run_cleaner", "Clean up", Confirm, 600,
            "Delete junk with Kinora's cleaner (caches, temp files, Recycle Bin, …). Call scan_cleaner first and tell the user what would be freed. Needs the user's confirmation.",
            || obj(json!({"categories": {"type": "array", "items": {"type": "string", "enum": ids(CLEANER_CATEGORIES.iter().copied())}, "minItems": 1, "maxItems": 20, "description": "Categories (default: the ones switched on in Settings → Cleaner)"}}), &[])),
        def!("empty_recycle_bin", "Empty the Recycle Bin", Confirm, 60,
            "Permanently empty the Recycle Bin. Needs the user's confirmation.",
            none),
        def!("add_automation", "Create an automation", Confirm, 10,
            "Create a Kinora automation (\"when <trigger> [and conditions] do <actions>\"; actions are calls of these same tools). Call automation_schema first for the exact format. It keeps running on its own, so it needs the user's confirmation; risky steps inside it still ask each time.",
            || obj(json!({"spec": {"type": "object", "description": "The automation, in the format returned by automation_schema"}}), &["spec"])),
        def!("uninstall_app", "Uninstall an app", Confirm, 40,
            "Start the official uninstaller of an installed program (the user goes through its own wizard; never silent). Needs the user's confirmation.",
            || obj(json!({"name": {"type": "string", "minLength": 2, "maxLength": 100, "description": "Program name as in Settings → Apps"}}), &["name"])),
        def!("set_setting", "Change a setting", Confirm, 3,
            "Change one Kinora setting (same allowlist as get_setting). Needs the user's confirmation.",
            || obj(json!({
                "key": {"type": "string", "minLength": 1, "maxLength": 64},
                "value": {"description": "New value: boolean, number or string matching the setting"}
            }), &["key", "value"])),
        def!("delete_file", "Delete a file", Confirm, 30,
            "Move a file or folder to the Recycle Bin (never deleted permanently; system and program folders are refused). Needs the user's confirmation.",
            || obj(json!({"path": {"type": "string", "minLength": 3, "maxLength": 260, "description": "Full path"}}), &["path"])),
        def!("kill_process", "End a process", Confirm, 10,
            "End a running program by name (all its processes) or by pid. Windows, anti-cheat, game launchers and Kinora are never ended. Needs the user's confirmation.",
            || obj(json!({
                "name": {"type": "string", "minLength": 1, "maxLength": 100, "description": "Executable name, e.g. notepad.exe"},
                "pid": {"type": "integer", "minimum": 1, "maximum": 4294967295u64}
            }), &[])),
        def!("extract_archive", "Extract an archive", Confirm, 5,
            "Extract a .zip / .7z / .rar / .tar… archive with Kinora's Archives tool (progress and questions show there). Needs the user's confirmation.",
            || obj(json!({
                "path": {"type": "string", "minLength": 3, "maxLength": 260},
                "dest": {"type": "string", "enum": ["folder", "here"], "description": "folder = into a new folder named like the archive (default), here = next to it"}
            }), &["path"])),
        def!("compress_video", "Compress a video", Confirm, 5,
            "Open Kinora's video compressor with this video queued; the user starts it there. Needs the user's confirmation.",
            || obj(json!({
                "path": {"type": "string", "minLength": 3, "maxLength": 260},
                "preset": {"type": "string", "enum": ["high", "medium", "small"], "description": "Suggested preset (High keeps ~60 % of the bitrate, Medium 40 %, Small 25 %)"}
            }), &["path"])),
    ];
    D
}

pub(crate) fn def(name: &str) -> Option<&'static Def> {
    defs().iter().find(|d| d.name == name)
}

pub(crate) fn spec(d: &Def) -> ToolSpec {
    ToolSpec { name: d.name, description: d.description, input_schema: (d.schema)(), risk: d.risk, title: d.title }
}
