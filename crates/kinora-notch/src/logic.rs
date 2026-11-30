//! Pure logic of the notch (no Win32, unit tested): quick-add time parsing in English, Arabic
//! and Turkish, task due/reminder logic, durations, recording-event payloads.

use serde::{Deserialize, Serialize};

/// Local wall-clock access, so parsing can be tested with a fixed clock.
pub trait LocalClock {
    /// Now, UTC epoch seconds.
    fn now(&self) -> i64;
    /// Epoch seconds of `hh:mm` local time, `day_offset` days after today.
    fn at_local(&self, day_offset: i32, h: u32, m: u32) -> i64;
}

/// Arabic-Indic / Persian digits → ASCII, Arabic decimal separator `٫` → `:`.
pub fn normalize_digits(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
            '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
            '\u{066B}' => ':',
            _ => c,
        })
        .collect()
}

fn is_num(s: &str) -> bool {
    !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit())
}

const TOMORROW: &[&str] = &["tomorrow", "tmr", "غدا", "غداً", "بكرة", "بكره", "yarın", "yarin"];
const TODAY: &[&str] = &["today", "tonight", "اليوم", "bugün", "bugun"];
const CONNECTORS: &[&str] = &["at", "@", "in", "الساعة", "عند", "بعد", "في", "saat", "sonra", "-"];

/// Seconds per unit word (`m`, `min`, `دقيقة`, `dk`, `h`, `ساعة`, `saat`…), 0 if not a unit.
pub fn unit_secs(u: &str) -> i64 {
    const MIN: &[&str] = &["m", "min", "mins", "minute", "minutes", "د", "دقيقة", "دقائق", "دقيقه", "dk", "dakika"];
    const HOUR: &[&str] = &["h", "hr", "hrs", "hour", "hours", "س", "ساعة", "ساعات", "ساعه", "sa", "saat"];
    if MIN.contains(&u) {
        60
    } else if HOUR.contains(&u) {
        3600
    } else {
        0
    }
}

/// `"17:30"`, `"9.05"`, `"5pm"`, `"11:15am"` → (hour, minute). A bare number is not a time.
pub fn parse_clock(t: &str) -> Option<(u32, u32)> {
    let mut t = t;
    let (mut am, mut pm) = (false, false);
    if t.chars().count() > 2 {
        if let Some(x) = t.strip_suffix("pm") {
            pm = true;
            t = x;
        } else if let Some(x) = t.strip_suffix("am") {
            am = true;
            t = x;
        }
    }
    let (hs, ms, colon) = match t.find([':', '.']) {
        Some(c) => (&t[..c], &t[c + 1..], true),
        None => (t, "0", false),
    };
    let num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !num(hs) || !num(ms) || hs.len() > 2 || ms.len() != if colon { 2 } else { 1 } {
        return None;
    }
    if !colon && !am && !pm {
        return None;
    }
    let mut h: u32 = hs.parse().ok()?;
    let m: u32 = ms.parse().ok()?;
    if pm && h < 12 {
        h += 12;
    }
    if am && h == 12 {
        h = 0;
    }
    (h < 24 && m < 60).then_some((h, m))
}

/// Strip trailing time expressions from a quick-add text. Returns `(task text, due epoch)`,
/// due 0 when there is none. Examples: `"Call Sam 17:30"`, `"Tea in 10m"`,
/// `"tomorrow 9:00 dentist"` (only trailing words count), `"اتصل بأحمد بعد 10 دقائق"`,
/// `"Annemi ara yarın 9:00"`, `"10 dakika sonra çay"`… When the whole text is a time it is
/// kept as the task text.
pub fn parse_quick(text: &str, clock: &impl LocalClock) -> (String, i64) {
    let original = text.trim().to_owned();
    let s = normalize_digits(&original);
    let tok: Vec<&str> = s.split(' ').filter(|t| !t.is_empty()).collect();
    let (mut day, mut h, mut m, mut rel) = (-1i32, -1i32, 0u32, -1i64);
    let mut keep = tok.len();
    while keep > 0 {
        let t = tok[keep - 1].to_lowercase();
        let t = t.as_str();
        if TOMORROW.contains(&t) {
            day = 1;
            keep -= 1;
            continue;
        }
        if TODAY.contains(&t) {
            if day < 0 {
                day = 0;
            }
            keep -= 1;
            continue;
        }
        if CONNECTORS.contains(&t) && keep < tok.len() {
            keep -= 1;
            continue;
        }
        if t == "sonra" {
            keep -= 1;
            continue;
        }
        if h < 0 && rel < 0 {
            if let Some((hh, mm)) = parse_clock(t) {
                (h, m) = (hh as i32, mm);
                keep -= 1;
                continue;
            }
            if (t == "am" || t == "pm") && keep >= 2 {
                if let Some((hh, mm)) = parse_clock(&(tok[keep - 2].to_lowercase() + t)) {
                    (h, m) = (hh as i32, mm);
                    keep -= 2;
                    continue;
                }
            }
            // "10m", "2h", "10 min", "10 دقائق"
            let d = t.bytes().take_while(u8::is_ascii_digit).count();
            if d > 0 && d < t.len() && d <= 6 {
                let u = unit_secs(&t[d..]);
                if u > 0 {
                    rel = t[..d].parse::<i64>().unwrap_or(0) * u;
                    keep -= 1;
                    continue;
                }
            }
            let u = unit_secs(t);
            if u > 0 && keep >= 2 && is_num(tok[keep - 2]) {
                rel = tok[keep - 2].parse::<i64>().unwrap_or(0) * u;
                keep -= 2;
                continue;
            }
        }
        break;
    }
    if h < 0 && rel < 0 && day < 0 {
        return (original, 0);
    }
    let rest = tok[..keep].join(" ");
    if rest.is_empty() {
        return (original, 0);
    }
    if rel >= 0 {
        return (rest, clock.now() + rel);
    }
    if h < 0 {
        (h, m) = (9, 0);
    }
    let mut due = clock.at_local(day.max(0), h as u32, m);
    if day < 0 && due <= clock.now() {
        due = clock.at_local(1, h as u32, m);
    }
    (rest, due)
}

// ---- tasks ------------------------------------------------------------------------------------

/// One task (format of `tasks.json`, compatible with the C++ prototype).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    /// Stable id.
    pub id: i64,
    /// Due time, UTC epoch seconds (0 = none).
    pub due: i64,
    /// Checked off.
    pub done: bool,
    /// Reminder already fired.
    pub notified: bool,
    /// Text.
    pub text: String,
}

/// Parse `tasks.json` (broken entries / empty texts are skipped; missing ids are assigned).
pub fn tasks_from_json(s: &str) -> Vec<Task> {
    let s = s.trim_start_matches('\u{feff}').trim();
    if s.is_empty() {
        return Vec::new();
    }
    let vals: Vec<serde_json::Value> = serde_json::from_str(s).unwrap_or_default();
    let mut out: Vec<Task> = Vec::new();
    for v in vals {
        if let Ok(mut t) = serde_json::from_value::<Task>(v) {
            if t.text.trim().is_empty() {
                continue;
            }
            if t.id == 0 {
                t.id = out.len() as i64 + 1;
            }
            out.push(t);
        }
    }
    out
}

/// Serialize tasks (pretty JSON array).
pub fn tasks_to_json(tasks: &[Task]) -> String {
    serde_json::to_string_pretty(tasks).unwrap_or_else(|_| "[]".into()) + "\n"
}

/// New unique id (time based, above every existing id).
pub fn new_task_id(tasks: &[Task], now: i64) -> i64 {
    tasks.iter().map(|t| t.id + 1).fold(now * 10, i64::max)
}

/// Fire due reminders: every pending task with a due time `<= now + 1` that was not notified yet
/// is marked notified and its id returned. Also returns the next future due time.
pub fn check_due(tasks: &mut [Task], now: i64) -> (Vec<i64>, Option<i64>) {
    let mut fired = Vec::new();
    let mut next: Option<i64> = None;
    for t in tasks.iter_mut() {
        if t.done || t.notified || t.due == 0 {
            continue;
        }
        if t.due <= now + 1 {
            t.notified = true;
            fired.push(t.id);
        } else {
            next = Some(next.map_or(t.due, |n: i64| n.min(t.due)));
        }
    }
    (fired, next)
}

/// Delay (ms) before re-checking reminders: until the next due time, at most an hour (clock
/// changes, sleep), at least a second.
pub fn recheck_delay_ms(next: i64, now: i64) -> u32 {
    ((next - now).clamp(1, 3600) * 1000 + 250) as u32
}

/// The due chip cycles: none → in 15 min → in 1 h → tomorrow 9:00 → none.
pub fn cycle_due(due: i64, now: i64, tomorrow9: i64) -> i64 {
    let in_quarter = ((now + 15 * 60) / 60) * 60;
    let in_hour = ((now + 3600) / 60) * 60;
    if due == 0 {
        in_quarter
    } else if due == in_quarter || due < in_hour - 30 {
        in_hour
    } else if due < tomorrow9 {
        tomorrow9
    } else {
        0
    }
}

/// Minutes left when a due time is less than an hour away (rounded up), else `None`.
pub fn due_minutes(due: i64, now: i64) -> Option<i64> {
    let d = due - now;
    (d > 0 && d < 3600).then(|| (d + 59) / 60)
}

// ---- task export --------------------------------------------------------------------------------

/// File formats of "Export tasks…" (plus plain text for the clipboard).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskFormat {
    /// `- [ ] text (Due: 2026-11-27 17:30)` checklist.
    Markdown,
    /// UTF-8 CSV **with BOM** (Excel shows Arabic correctly), CRLF lines.
    Csv,
    /// Pretty JSON array (`text`, `done`, `due`, `due_epoch`).
    Json,
    /// `☐ text — 2026-11-27 17:30` lines (clipboard).
    Text,
}

impl TaskFormat {
    /// From a file extension (`"md"`, `".CSV"`, …); `None` when unknown.
    pub fn from_ext(ext: &str) -> Option<TaskFormat> {
        match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "md" | "markdown" => Some(TaskFormat::Markdown),
            "csv" => Some(TaskFormat::Csv),
            "json" => Some(TaskFormat::Json),
            "txt" => Some(TaskFormat::Text),
            _ => None,
        }
    }
    /// Default extension (no dot).
    pub fn ext(self) -> &'static str {
        match self {
            TaskFormat::Markdown => "md",
            TaskFormat::Csv => "csv",
            TaskFormat::Json => "json",
            TaskFormat::Text => "txt",
        }
    }
}

/// Translated words used in the export (so this stays pure and testable).
#[derive(Clone, Debug)]
pub struct ExportLabels {
    /// Markdown heading, e.g. "Tasks".
    pub title: String,
    /// "Due" (Markdown suffix and CSV column).
    pub due: String,
    /// CSV column "Task".
    pub task: String,
    /// CSV column "Done".
    pub done: String,
}

/// A CSV cell: quoted when needed (RFC 4180); cells that Excel would run as a formula
/// (`= + - @`, tab, CR) get a leading `'` (CSV injection guard).
fn csv_cell(s: &str) -> String {
    let mut v = s.to_owned();
    if matches!(v.chars().next(), Some('=' | '+' | '-' | '@' | '\t' | '\r')) {
        v.insert(0, '\'');
    }
    if v.contains([',', '"', '\n', '\r', ';']) || v.starts_with(' ') || v.ends_with(' ') {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v
    }
}

/// One line of Markdown: keep the text on its line and stop it from turning into markup.
fn md_text(s: &str) -> String {
    let one: String = s.chars().map(|c| if c == '\r' || c == '\n' { ' ' } else { c }).collect();
    let mut out = String::with_capacity(one.len());
    for c in one.trim().chars() {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>' | '#' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Render `tasks` in `fmt`. `due_str` formats a due epoch as local `YYYY-MM-DD HH:MM`.
/// Returns the file bytes (CSV starts with the UTF-8 BOM; the others have none).
pub fn export_tasks(tasks: &[Task], fmt: TaskFormat, labels: &ExportLabels, due_str: &dyn Fn(i64) -> String) -> Vec<u8> {
    let due = |t: &Task| if t.due != 0 { due_str(t.due) } else { String::new() };
    let text = |t: &Task| t.text.replace(['\r', '\n'], " ").trim().to_owned();
    match fmt {
        TaskFormat::Markdown => {
            let mut s = format!("# {}\n\n", md_text(&labels.title));
            for t in tasks {
                s.push_str(if t.done { "- [x] " } else { "- [ ] " });
                s.push_str(&md_text(&t.text));
                let d = due(t);
                if !d.is_empty() {
                    s.push_str(&format!(" ({}: {d})", labels.due));
                }
                s.push('\n');
            }
            s.into_bytes()
        }
        TaskFormat::Csv => {
            let mut s = String::from("\u{feff}");
            s.push_str(&format!("{},{},{}\r\n", csv_cell(&labels.done), csv_cell(&labels.task), csv_cell(&labels.due)));
            for t in tasks {
                s.push_str(&format!("{},{},{}\r\n", if t.done { "\u{2713}" } else { "" }, csv_cell(&text(t)), csv_cell(&due(t))));
            }
            s.into_bytes()
        }
        TaskFormat::Json => {
            let list: Vec<serde_json::Value> = tasks
                .iter()
                .map(|t| {
                    serde_json::json!({
                        "text": text(t),
                        "done": t.done,
                        "due": if t.due != 0 { serde_json::Value::String(due(t)) } else { serde_json::Value::Null },
                        "due_epoch": if t.due != 0 { serde_json::Value::from(t.due) } else { serde_json::Value::Null },
                    })
                })
                .collect();
            (serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into()) + "\n").into_bytes()
        }
        TaskFormat::Text => {
            let lines: Vec<String> = tasks
                .iter()
                .map(|t| {
                    let d = due(t);
                    let mark = if t.done { "\u{2611}" } else { "\u{2610}" };
                    if d.is_empty() {
                        format!("{mark} {}", text(t))
                    } else {
                        format!("{mark} {} \u{2014} {d}", text(t))
                    }
                })
                .collect();
            lines.join("\r\n").into_bytes()
        }
    }
}

/// `YYYY-MM-DD HH:MM` from local calendar parts.
pub fn fmt_ymd_hm(y: u32, mo: u32, d: u32, h: u32, mi: u32) -> String {
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02}")
}

/// Notch background opacity (`notch.opacity`, percent) as a 0.4..=1 factor.
pub fn notch_opacity(pct: f64) -> f32 {
    if pct.is_finite() {
        (pct / 100.0).clamp(0.4, 1.0) as f32
    } else {
        1.0
    }
}

// ---- formatting ---------------------------------------------------------------------------------

/// `"4:05"` / `"1:02:03"`.
pub fn fmt_dur(secs: f64) -> String {
    let s = if secs.is_finite() && secs > 0.0 { secs as i64 } else { 0 };
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

// ---- events from other parts of Kinora ---------------------------------------------------------

/// State in a `"kinora.recording"` event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecState {
    /// Recording (also sent on resume).
    Recording,
    /// Paused.
    Paused,
    /// Stopped / finished.
    Stopped,
}

/// Parse a `"kinora.recording"` payload: `"start"`, `"pause"`, `"stop"`, optionally followed
/// by the elapsed seconds (`"start 12"`, `"pause:37.5"`, `"start,0"`).
pub fn parse_recording(payload: &str) -> Option<(RecState, Option<f64>)> {
    let p = payload.trim().to_ascii_lowercase();
    let mut parts = p.split([' ', ':', ',', ';', '|']).filter(|s| !s.is_empty());
    let state = match parts.next()? {
        "start" | "resume" | "recording" | "record" => RecState::Recording,
        "pause" | "paused" => RecState::Paused,
        "stop" | "stopped" | "done" | "end" => RecState::Stopped,
        _ => return None,
    };
    let secs = parts.next().and_then(|s| s.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 0.0);
    Some((state, secs))
}

/// A `"kinora.recording"` event.
#[derive(Clone, Debug, PartialEq)]
pub enum RecEvent {
    /// Recording / paused / stopped, with the elapsed seconds when known.
    State(RecState, Option<f64>),
    /// Countdown before the recording starts: whole seconds left (0 = starting now).
    Countdown(u32),
    /// The countdown was cancelled; nothing was recorded.
    Cancelled,
    /// A recording could not start (or could not be saved); human-readable message.
    Failed(String),
}

/// Parse a `"kinora.recording"` payload: everything [`parse_recording`] accepts, plus
/// `"countdown 3"`, `"cancel"` and `"failed <message>"` (the message keeps its case and spaces).
pub fn parse_rec_event(payload: &str) -> Option<RecEvent> {
    let t = payload.trim();
    let (head, rest) = match t.find([' ', ':', ',', ';', '|']) {
        Some(i) => (&t[..i], t[i + 1..].trim()),
        None => (t, ""),
    };
    match head.to_ascii_lowercase().as_str() {
        "countdown" => {
            let n = rest.split_whitespace().next()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)?;
            Some(RecEvent::Countdown(n.ceil().min(99.0) as u32))
        }
        "cancel" | "cancelled" | "canceled" => Some(RecEvent::Cancelled),
        "failed" | "fail" | "error" => Some(RecEvent::Failed(rest.to_owned())),
        _ => parse_recording(t).map(|(s, secs)| RecEvent::State(s, secs)),
    }
}

/// Parse a `"voice.micmute"` payload (`"1"` muted, `"0"` live).
pub fn parse_flag(payload: &str) -> Option<bool> {
    match payload.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "muted" => Some(true),
        "0" | "false" | "off" | "unmuted" => Some(false),
        _ => None,
    }
}

// ---- Quran player snapshot (`"quran.ayah"` / `"quran.state"`) ---------------------------------

/// Play state of the Quran player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuranState {
    /// Nothing playing.
    #[default]
    Stopped,
    /// Fetching the surah before the first ayah plays.
    Loading,
    /// Audible (or buffering the next ayah).
    Playing,
    /// Paused.
    Paused,
}

/// Notch preferences carried in the snapshot (`"notch": {...}`).
#[derive(Clone, Debug, PartialEq)]
pub struct QuranNotchPrefs {
    /// Show the live ayah in the notch.
    pub show: bool,
    /// Show the translation line.
    pub translation: bool,
    /// Arabic text size (px).
    pub size: f32,
}

impl Default for QuranNotchPrefs {
    fn default() -> Self {
        QuranNotchPrefs { show: true, translation: false, size: 16.0 }
    }
}

/// The fields of the Quran player's JSON snapshot the notch uses (others are ignored).
#[derive(Clone, Debug, PartialEq)]
pub struct QuranSnap {
    pub state: QuranState,
    pub buffering: bool,
    pub surah: u32,
    pub surah_name_ar: String,
    pub surah_name_en: String,
    pub surah_meaning: String,
    /// 1-based (1 while the basmala plays).
    pub ayah: u32,
    pub ayah_count: u32,
    /// The basmala before ayah 1 is playing.
    pub basmala: bool,
    pub text_ar: String,
    pub translation: String,
    pub reciter_name: String,
    pub reciter_name_ar: String,
    /// Playback speed factor (> 0).
    pub speed: f32,
    /// Seconds into the current ayah when the snapshot was sent.
    pub elapsed: f32,
    /// Length of the current ayah (0 = unknown).
    pub duration: f32,
    /// 0..=1 through the surah.
    pub progress: f32,
    /// Last error ("" = none).
    pub error: String,
    pub notch: QuranNotchPrefs,
}

impl Default for QuranSnap {
    fn default() -> Self {
        QuranSnap {
            state: QuranState::Stopped,
            buffering: false,
            surah: 0,
            surah_name_ar: String::new(),
            surah_name_en: String::new(),
            surah_meaning: String::new(),
            ayah: 0,
            ayah_count: 0,
            basmala: false,
            text_ar: String::new(),
            translation: String::new(),
            reciter_name: String::new(),
            reciter_name_ar: String::new(),
            speed: 1.0,
            elapsed: 0.0,
            duration: 0.0,
            progress: 0.0,
            error: String::new(),
            notch: QuranNotchPrefs::default(),
        }
    }
}

impl QuranSnap {
    /// Something is (about to be) recited: loading, playing or paused.
    pub fn live(&self) -> bool {
        matches!(self.state, QuranState::Loading | QuranState::Playing | QuranState::Paused)
    }
}

/// Parse a `"quran.ayah"` / `"quran.state"` payload. Lenient: unknown fields are ignored,
/// missing / null / mistyped fields keep their defaults, numbers may be ints or floats.
/// `None` only when the payload is not a JSON object.
pub fn parse_quran_snapshot(json: &str) -> Option<QuranSnap> {
    use serde_json::Value;
    let v: Value = serde_json::from_str(json.trim_start_matches('\u{feff}').trim()).ok()?;
    let o = v.as_object()?;
    let s = |k: &str| o.get(k).and_then(Value::as_str).map(|x| x.trim().to_owned()).unwrap_or_default();
    let num = |v: Option<&Value>| v.and_then(|x| x.as_f64().or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))).filter(|f| f.is_finite());
    let f = |k: &str| num(o.get(k));
    let u = |k: &str| f(k).map(|x| x.clamp(0.0, u32::MAX as f64) as u32).unwrap_or(0);
    let b = |v: Option<&Value>| v.and_then(|x| x.as_bool().or_else(|| x.as_i64().map(|n| n != 0)));
    let playing = b(o.get("playing")).unwrap_or(false);
    let state = match s("state").to_ascii_lowercase().as_str() {
        "loading" => QuranState::Loading,
        "playing" => QuranState::Playing,
        "paused" => QuranState::Paused,
        "stopped" => QuranState::Stopped,
        _ if playing => QuranState::Playing,
        _ => QuranState::Stopped,
    };
    let mut notch = QuranNotchPrefs::default();
    if let Some(n) = o.get("notch").and_then(Value::as_object) {
        notch.show = b(n.get("show")).unwrap_or(true);
        notch.translation = b(n.get("translation")).unwrap_or(false);
        notch.size = num(n.get("size")).map(|x| x as f32).filter(|x| *x > 0.0).unwrap_or(16.0).clamp(10.0, 48.0);
    }
    let duration = f("duration").unwrap_or(0.0).max(0.0) as f32;
    Some(QuranSnap {
        state,
        buffering: b(o.get("buffering")).unwrap_or(false),
        surah: u("surah"),
        surah_name_ar: s("surah_name_ar"),
        surah_name_en: s("surah_name_en"),
        surah_meaning: s("surah_meaning"),
        ayah: u("ayah"),
        ayah_count: u("ayah_count"),
        basmala: b(o.get("basmala")).unwrap_or(false),
        text_ar: s("text_ar"),
        translation: s("translation"),
        reciter_name: s("reciter_name"),
        reciter_name_ar: s("reciter_name_ar"),
        speed: f("speed").map(|x| x as f32).filter(|x| *x > 0.05).unwrap_or(1.0).min(4.0),
        elapsed: (f("elapsed").unwrap_or(0.0).max(0.0) as f32).min(if duration > 0.0 { duration } else { f32::MAX }),
        duration,
        progress: f("progress").unwrap_or(0.0).clamp(0.0, 1.0) as f32,
        error: s("error"),
        notch,
    })
}

/// Fraction (0..=1) of the surah done: the player's `progress`, refined with how far into the
/// current ayah (`within`, 0..=1) the recitation is.
pub fn quran_surah_progress(s: &QuranSnap, within: f32) -> f32 {
    let mut p = s.progress;
    if s.ayah_count > 0 && s.ayah > 0 && !s.basmala {
        let fine = ((s.ayah - 1) as f32 + within.clamp(0.0, 1.0)) / s.ayah_count as f32;
        // Never run ahead into the next ayah, never fall behind the player's own value.
        p = p.max(fine.min(s.ayah as f32 / s.ayah_count as f32));
    }
    p.clamp(0.0, 1.0)
}

/// Ayah for a seek at `frac` (0..=1) of the surah's progress bar.
pub fn quran_seek_ayah(frac: f32, count: u32) -> u32 {
    if count == 0 {
        return 1;
    }
    ((frac.clamp(0.0, 1.0) * count as f32).ceil() as u32).clamp(1, count)
}

/// Vertical scroll fraction (0..=1) of a long ayah, from how far into it the recitation is: holds
/// the first lines briefly, eases through the middle, holds the last lines at the end.
pub fn quran_scroll_frac(within: f32) -> f32 {
    let t = ((within - 0.1) / 0.78).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// ---- network ping (`"net.ping"`) --------------------------------------------------------------

/// A `"net.ping"` reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ping {
    /// Round trip in whole milliseconds (≥ 1).
    Ms(u32),
    /// The ping was lost / the host did not resolve.
    Lost,
    /// Hide the pill.
    Off,
}

/// Parse a `"net.ping"` payload: `"<ms>"`, `"-1"` (lost), `""` / `"off"` (hide). Garbage → `None`.
pub fn parse_ping(payload: &str) -> Option<Ping> {
    let p = normalize_digits(payload.trim()).to_ascii_lowercase();
    let p = p.strip_suffix("ms").unwrap_or(&p).trim();
    match p {
        "" | "off" | "none" | "hide" => return Some(Ping::Off),
        "-1" | "lost" | "loss" | "timeout" => return Some(Ping::Lost),
        _ => {}
    }
    let v: f64 = p.parse().ok().filter(|v: &f64| v.is_finite())?;
    if v < 0.0 {
        return Some(Ping::Lost);
    }
    Some(Ping::Ms((v.round() as u32).clamp(1, 99_999)))
}

/// Pill colour level of a reading: 0 good (< 60 ms), 1 fair (< 120 ms), 2 bad / lost.
pub fn ping_level(p: Ping) -> u8 {
    match p {
        Ping::Ms(ms) if ms < 60 => 0,
        Ping::Ms(ms) if ms < 120 => 1,
        _ => 2,
    }
}

// ---- pointer intent (the notch is click-through until the user means it) --------------------------

/// Resting time over the pill before the notch takes the mouse and expands (s).
pub const DWELL_S: f64 = 0.30;
/// The same over a game / full-screen app, where a flick to the top edge is rarely intent.
pub const DWELL_GAME_S: f64 = 0.45;
/// Resting time with a button held (a file dragged in from elsewhere) before the shelf can take
/// the drop (s).
pub const DROP_DWELL_S: f64 = 0.35;

/// What the notch window does with the mouse (see [`HoverIntent::decide`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PtrDecision {
    /// Click-through: presses, drags and the wheel go to the window below.
    Through,
    /// Still click-through; decide again after this many seconds.
    Wait(f64),
    /// Take the mouse (already expanded / hovered, or our own press is held).
    Interactive,
    /// Take the mouse and expand (the cursor rested on the pill).
    Expand,
    /// Take the mouse without expanding, so a file dragged in can be dropped on the shelf.
    DropReady,
}

/// Pointer intent over the pill, fed from the low-level mouse hook / cursor polls (pure).
#[derive(Clone, Copy, Debug, Default)]
pub struct HoverIntent {
    inside: bool,
    held: bool,
    /// When the cursor entered the pill (or a button was released over it).
    since: f64,
    /// A press started over the pill while it was click-through: that press (and the rest of
    /// this visit) belongs to the app below, e.g. a browser tab under the notch.
    blocked: bool,
    /// The held button was pressed while the notch had the mouse (sliders, drag-out).
    own_press: bool,
}

impl HoverIntent {
    /// Cursor over the pill (last known)?
    pub fn inside(&self) -> bool {
        self.inside
    }

    /// New pointer facts: over the pill, any button held, and whether the notch currently has
    /// the mouse (so a press that starts now is ours).
    pub fn update(&mut self, inside: bool, held: bool, now: f64, interactive: bool) {
        if held && !self.held {
            self.own_press = interactive;
            if !interactive && inside {
                self.blocked = true;
            }
        }
        if !held {
            self.own_press = false;
            if !inside {
                self.blocked = false;
            }
        }
        if inside && (!self.inside || (self.held && !held)) {
            self.since = now;
        }
        self.inside = inside;
        self.held = held;
    }

    /// Decide. `expanded`: the notch is (going) open; `hovered`: it already took the mouse
    /// through hover intent; `drop_ok`: the shelf accepts files; `dwell`: rest time (s).
    pub fn decide(&self, now: f64, expanded: bool, hovered: bool, drop_ok: bool, dwell: f64) -> PtrDecision {
        if self.held && self.own_press {
            return PtrDecision::Interactive;
        }
        if !self.inside || self.blocked {
            return PtrDecision::Through;
        }
        // (A microsecond of slack: timers fire on the dot, floating point does not.)
        let rest = (now - self.since).max(0.0) + 1e-6;
        if self.held {
            if !drop_ok {
                return PtrDecision::Through;
            }
            return if rest >= DROP_DWELL_S { PtrDecision::DropReady } else { PtrDecision::Wait(DROP_DWELL_S - rest) };
        }
        if expanded || hovered {
            return PtrDecision::Interactive;
        }
        if rest >= dwell {
            PtrDecision::Expand
        } else {
            PtrDecision::Wait(dwell - rest)
        }
    }
}

// ---- position along the top edge (`notch.posX`) --------------------------------------------------
//
// The open notch can be dragged along the top edge of its monitor. Positions are the notch's
// centre in physical px from the monitor's left edge; the stored setting is that centre as a
// fraction of the monitor's width (0.5 = centre), so it means the same on any monitor.

/// A press on an empty part of the open notch becomes a move after this many DIPs.
pub const MOVE_START: f32 = 6.0;
/// Dropped within this many DIPs of the monitor's centre, the notch snaps to the centre.
pub const MOVE_SNAP: f32 = 24.0;
/// The shape keeps this many units from the screen's side edges (the attached flares, the
/// shadow), on top of its half width.
pub const EDGE_GAP: f32 = 12.0;

/// The stored `notch.posX` made safe: finite and in 0..=1 (0.5 when it is not).
pub fn pos_frac(v: f64) -> f64 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.5
    }
}

/// Is the stored position the centre?
pub fn pos_centred(v: f64) -> bool {
    (pos_frac(v) - 0.5).abs() < 1e-4
}

/// Keep a notch `half` px wide each side (gap included) fully on a monitor `width` px wide.
/// A notch wider than the monitor sits in the middle.
pub fn clamp_center(width: f32, cx: f32, half: f32) -> f32 {
    if width <= 0.0 {
        return 0.0;
    }
    if half * 2.0 >= width {
        return width / 2.0;
    }
    cx.clamp(half, width - half)
}

/// Centre for the stored fraction `frac`, kept on screen.
pub fn pos_center(width: f32, frac: f64, half: f32) -> f32 {
    clamp_center(width, pos_frac(frac) as f32 * width, half)
}

/// Where a notch dragged to centre `cx` goes: kept on screen, and on the monitor's centre when
/// within `snap` px of it.
pub fn drag_center(width: f32, cx: f32, half: f32, snap: f32) -> f32 {
    let c = clamp_center(width, cx, half);
    if (c - width / 2.0).abs() <= snap {
        width / 2.0
    } else {
        c
    }
}

/// The fraction stored for centre `cx` (exactly 0.5 when centred).
pub fn center_frac(width: f32, cx: f32) -> f64 {
    if width <= 0.0 || (cx - width / 2.0).abs() < 0.5 {
        return 0.5;
    }
    pos_frac((cx / width) as f64)
}

/// Has a press moved far enough (`dx`, `dy` px) to become a move (`threshold` px)?
pub fn move_started(dx: f32, dy: f32, threshold: f32) -> bool {
    dx.hypot(dy) > threshold
}

// ---- quick actions -------------------------------------------------------------------------------

/// Every quick action id, in the default menu order (`notch.actions` stores a subset, ordered).
/// `"focus"` (the Focus panel) came later: it is in the defaults of new users only; existing
/// users' saved lists stay as they are and can add it in the editor.
pub const QA_IDS: [&str; 14] = ["quran", "screenshot", "record", "timer", "focus", "tasbeeh", "note", "clipboard", "search", "prayer", "game", "mic", "listen", "assistant"];
/// Default actions on the side rail (`notch.actions.rail`).
pub const QA_RAIL_DEFAULT: [&str; 3] = ["quran", "focus", "note"];
/// Most actions on the side rail.
pub const RAIL_MAX: usize = 3;

/// Known ids of a stored list, in order, without duplicates.
pub fn clean_actions<S: AsRef<str>>(list: &[S]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    for s in list {
        let s = s.as_ref().trim();
        if let Some(id) = QA_IDS.iter().find(|x| x.eq_ignore_ascii_case(s)) {
            if !out.contains(id) {
                out.push(id);
            }
        }
    }
    out
}

/// The side rail from its stored list (at most [`RAIL_MAX`]).
pub fn clean_rail<S: AsRef<str>>(list: &[S]) -> Vec<&'static str> {
    let mut v = clean_actions(list);
    v.truncate(RAIL_MAX);
    v
}

/// Rows of the editor: the shown actions in their order, then the hidden ones (default order).
pub fn edit_order(shown: &[&'static str]) -> Vec<&'static str> {
    let mut v = shown.to_vec();
    v.extend(QA_IDS.iter().filter(|id| !shown.contains(id)));
    v
}

/// Move `id` one place up (`dir` < 0) or down; false when it cannot move.
pub fn move_action(list: &mut [&'static str], id: &str, dir: i32) -> bool {
    let Some(i) = list.iter().position(|x| *x == id) else { return false };
    let j = i as i64 + dir.signum() as i64;
    if dir == 0 || j < 0 || j >= list.len() as i64 {
        return false;
    }
    list.swap(i, j as usize);
    true
}

/// Show / hide `id` in the menu (shown again at the end).
pub fn toggle_action(list: &mut Vec<&'static str>, id: &'static str) {
    if let Some(i) = list.iter().position(|x| *x == id) {
        list.remove(i);
    } else {
        list.push(id);
    }
}

/// Pin / unpin `id` on the rail; false when the rail is full.
pub fn toggle_pin(rail: &mut Vec<&'static str>, id: &'static str) -> bool {
    if let Some(i) = rail.iter().position(|x| *x == id) {
        rail.remove(i);
        return true;
    }
    if rail.len() >= RAIL_MAX {
        return false;
    }
    rail.push(id);
    true
}

// ---- focus panel ---------------------------------------------------------------------------------

/// State of a group of on / off settings shown as one switch (e.g. "Hide Shorts & Reels" =
/// YouTube Shorts + Instagram Reels + Facebook Reels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupState {
    /// None on (or an empty group).
    Off,
    /// Some, not all, on.
    Partly,
    /// All on.
    On,
}

/// State of a group from its values.
pub fn group_state(values: &[bool]) -> GroupState {
    let n = values.iter().filter(|v| **v).count();
    match n {
        0 => GroupState::Off,
        _ if n == values.len() => GroupState::On,
        _ => GroupState::Partly,
    }
}

/// What clicking a group's switch writes: every key off when all are on, else every key on.
pub fn group_toggle<'a>(keys: &[&'a str], values: &[bool]) -> Vec<(&'a str, bool)> {
    let on = group_state(values) != GroupState::On;
    keys.iter().map(|k| (*k, on)).collect()
}

// ---- surah search --------------------------------------------------------------------------------

/// Latin search key: lower case, accents and Turkish letters folded, letters and digits only.
pub fn fold_latin(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let c = match c {
            'â' | 'á' | 'à' | 'ä' | 'Â' | 'Á' | 'À' | 'Ä' => 'a',
            'î' | 'í' | 'ì' | 'ï' | 'ı' | 'İ' | 'Î' | 'Í' => 'i',
            'û' | 'ú' | 'ù' | 'ü' | 'Û' | 'Ú' | 'Ü' => 'u',
            'ö' | 'ô' | 'ó' | 'Ö' | 'Ô' => 'o',
            'ê' | 'é' | 'è' | 'Ê' | 'É' => 'e',
            'ç' | 'Ç' => 'c',
            'ş' | 'Ş' => 's',
            'ğ' | 'Ğ' => 'g',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// Arabic search key: no diacritics / tatweel / spaces, alef, hamza, taa marbuta and alef
/// maqsura variants unified.
pub fn fold_arabic(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(c, '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{06D6}'..='\u{06ED}' | '\u{0640}') && !c.is_whitespace())
        .map(|c| match c {
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ة' => 'ه',
            'ى' | 'ئ' => 'ي',
            'ؤ' => 'و',
            c => c,
        })
        .collect()
}

/// Surah numbers matching `q` (number prefix, or part of the English / Arabic / Turkish name),
/// in order; all 114 for an empty query.
pub fn surah_search(q: &str) -> Vec<u16> {
    let q = normalize_digits(q.trim());
    if q.is_empty() {
        return (1..=114).collect();
    }
    if q.bytes().all(|b| b.is_ascii_digit()) {
        return (1..=114u16).filter(|n| n.to_string().starts_with(&q)).collect();
    }
    let lat = fold_latin(&q);
    let arabic_query = q.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c));
    let ar = fold_arabic(&q);
    // An Arabic query may start with "ال"; names are compared without it.
    let ar_bare = ar.strip_prefix("ال").filter(|s| !s.is_empty()).unwrap_or(&ar).to_owned();
    crate::surahs::SURAHS
        .iter()
        .enumerate()
        .filter(|(_, (en, arn, trn))| {
            let latin_hit = !lat.is_empty() && (fold_latin(en).contains(&lat) || fold_latin(trn).contains(&lat));
            let ar_hit = arabic_query && !ar_bare.is_empty() && fold_arabic(arn).contains(&ar_bare);
            latin_hit || ar_hit
        })
        .map(|(i, _)| i as u16 + 1)
        .collect()
}

/// Width-stable form of a changing number / time for measuring: every digit becomes `0`
/// (ASCII or Arabic-Indic), so a value ticking over does not resize what it sits in.
pub fn digits_to_zero(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '0'..='9' => '0',
            '\u{0660}'..='\u{0669}' => '\u{0660}',
            '\u{06F0}'..='\u{06F9}' => '\u{06F0}',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod intent_tests {
    use super::*;

    const D: f64 = DWELL_S;

    #[test]
    fn rest_on_pill_expands_after_dwell() {
        let mut h = HoverIntent::default();
        assert_eq!(h.decide(0.0, false, false, true, D), PtrDecision::Through);
        h.update(true, false, 10.0, false);
        assert!(matches!(h.decide(10.1, false, false, true, D), PtrDecision::Wait(w) if (w - 0.2).abs() < 1e-5));
        assert_eq!(h.decide(10.0 + D, false, false, true, D), PtrDecision::Expand);
        // Leaving cancels; re-entering restarts the dwell.
        h.update(false, false, 10.5, false);
        assert_eq!(h.decide(10.6, false, false, true, D), PtrDecision::Through);
        h.update(true, false, 11.0, false);
        assert!(matches!(h.decide(11.1, false, false, true, D), PtrDecision::Wait(_)));
    }

    #[test]
    fn press_through_belongs_to_app_below() {
        // Cursor on a browser tab under the pill: click, rest — the notch stays out of the way.
        let mut h = HoverIntent::default();
        h.update(true, false, 0.0, false);
        h.update(true, true, 0.1, false); // press goes to the tab
        assert_eq!(h.decide(0.2, false, false, true, D), PtrDecision::Through);
        assert_eq!(h.decide(5.0, false, false, true, D), PtrDecision::Through); // a drag held long
        h.update(true, false, 5.1, false); // release over the pill
        assert_eq!(h.decide(9.0, false, false, true, D), PtrDecision::Through);
        // Dragging the tab away and back while held still belongs to the app.
        h.update(true, true, 9.1, false);
        h.update(false, true, 9.2, false);
        h.update(true, true, 9.3, false);
        assert_eq!(h.decide(10.0, false, false, true, D), PtrDecision::Through);
        // Leave with no button: the block ends; a fresh rest opens the notch.
        h.update(false, false, 10.1, false);
        h.update(true, false, 10.2, false);
        assert_eq!(h.decide(10.2 + D, false, false, true, D), PtrDecision::Expand);
    }

    #[test]
    fn file_dragged_in_becomes_drop_ready() {
        let mut h = HoverIntent::default();
        h.update(false, true, 0.0, false); // pressed elsewhere (Explorer)
        h.update(true, true, 1.0, false); // carried over the pill
        assert!(matches!(h.decide(1.1, false, false, true, D), PtrDecision::Wait(_)));
        assert_eq!(h.decide(1.0 + DROP_DWELL_S, false, false, true, D), PtrDecision::DropReady);
        // Shelf off: never.
        assert_eq!(h.decide(9.0, false, false, false, D), PtrDecision::Through);
        // Released over the pill: a normal dwell follows.
        h.update(true, false, 2.0, true);
        assert!(matches!(h.decide(2.1, false, false, true, D), PtrDecision::Wait(_)));
        assert_eq!(h.decide(2.0 + D, false, false, true, D), PtrDecision::Expand);
    }

    #[test]
    fn own_press_keeps_the_mouse_and_open_notch_is_immediate() {
        let mut h = HoverIntent::default();
        h.update(true, false, 0.0, false);
        // Already expanded (hotkey / earlier hover): no dwell.
        assert_eq!(h.decide(0.0, true, false, true, D), PtrDecision::Interactive);
        assert_eq!(h.decide(0.0, false, true, true, D), PtrDecision::Interactive);
        // A slider press while interactive survives leaving the shape.
        h.update(true, true, 1.0, true);
        h.update(false, true, 1.2, true);
        assert_eq!(h.decide(1.3, true, true, true, D), PtrDecision::Interactive);
        h.update(false, false, 1.4, true);
        assert_eq!(h.decide(1.5, true, true, true, D), PtrDecision::Through);
    }

    #[test]
    fn action_lists() {
        let v = clean_actions(&["mic", "bogus", "QURAN", "mic", " note "]);
        assert_eq!(v, vec!["mic", "quran", "note"]);
        assert_eq!(clean_rail(&["quran", "note", "mic", "timer"]), vec!["quran", "note", "mic"]);
        let order = edit_order(&["mic", "quran"]);
        assert_eq!(order.len(), QA_IDS.len());
        assert_eq!(&order[..3], &["mic", "quran", "screenshot"]);
        let mut l = vec!["a1", "b2", "c3"];
        assert!(move_action(&mut l, "b2", -1));
        assert_eq!(l, vec!["b2", "a1", "c3"]);
        assert!(!move_action(&mut l, "b2", -1));
        assert!(!move_action(&mut l, "c3", 1));
        assert!(!move_action(&mut l, "zz", 1));
        let mut s = vec!["quran"];
        toggle_action(&mut s, "mic");
        toggle_action(&mut s, "quran");
        assert_eq!(s, vec!["mic"]);
        let mut r = vec!["quran", "note"];
        assert!(toggle_pin(&mut r, "mic"));
        assert!(!toggle_pin(&mut r, "timer"));
        assert!(toggle_pin(&mut r, "quran"));
        assert_eq!(r, vec!["note", "mic"]);
        // The Focus action is known (editor, saved lists) and in the new-user defaults.
        assert_eq!(clean_actions(&["focus"]), vec!["focus"]);
        assert!(QA_RAIL_DEFAULT.contains(&"focus") && QA_RAIL_DEFAULT.len() <= RAIL_MAX);
        assert!(QA_RAIL_DEFAULT.iter().all(|id| QA_IDS.contains(id)));
    }

    #[test]
    fn focus_groups() {
        assert_eq!(group_state(&[]), GroupState::Off);
        assert_eq!(group_state(&[false, false, false]), GroupState::Off);
        assert_eq!(group_state(&[true, false, true]), GroupState::Partly);
        assert_eq!(group_state(&[true, true, true]), GroupState::On);
        assert_eq!(group_state(&[true]), GroupState::On);
        let keys = ["a", "b", "c"];
        // Off or partly on: everything on.
        assert_eq!(group_toggle(&keys, &[false, false, false]), vec![("a", true), ("b", true), ("c", true)]);
        assert_eq!(group_toggle(&keys, &[true, false, true]), vec![("a", true), ("b", true), ("c", true)]);
        // All on: everything off.
        assert_eq!(group_toggle(&keys, &[true, true, true]), vec![("a", false), ("b", false), ("c", false)]);
        assert_eq!(group_toggle(&["x"], &[true]), vec![("x", false)]);
        assert_eq!(group_toggle(&["x"], &[false]), vec![("x", true)]);
    }

    #[test]
    fn surah_lookup() {
        assert_eq!(surah_search("").len(), 114);
        assert_eq!(surah_search("18"), vec![18]);
        assert_eq!(surah_search("١١٤"), vec![114]);
        assert_eq!(surah_search("11"), vec![11, 110, 111, 112, 113, 114]);
        assert!(surah_search("kahf").contains(&18));
        assert!(surah_search("baqara").contains(&2));
        assert!(surah_search("Bakara").contains(&2));
        assert!(surah_search("ihlas").contains(&112));
        assert!(surah_search("İhlâs").contains(&112));
        assert!(surah_search("الكهف").contains(&18));
        assert!(surah_search("كهف").contains(&18));
        assert!(surah_search("يس").contains(&36));
        assert!(surah_search("الإخلاص").contains(&112));
        assert!(surah_search("الاخلاص").contains(&112));
        assert!(surah_search("zzzz").is_empty());
        assert_eq!(crate::surahs::name(1, "en"), "Al-Fatihah");
        assert_eq!(crate::surahs::name(114, "ar"), "الناس");
        assert_eq!(crate::surahs::name(2, "tr"), "Bakara");
        assert_eq!(crate::surahs::name(0, "en"), "");
        assert_eq!(crate::surahs::name(115, "en"), "");
    }

    #[test]
    fn stable_number_widths() {
        assert_eq!(digits_to_zero("12:59"), "00:00");
        assert_eq!(digits_to_zero("Asr 1:23"), "Asr 0:00");
        assert_eq!(digits_to_zero("١٢"), "٠٠");
    }

    #[test]
    fn position_fraction_round_trip() {
        let w = 1920.0;
        // Centre: exactly 0.5 both ways.
        assert_eq!(pos_center(w, 0.5, 200.0), 960.0);
        assert_eq!(center_frac(w, 960.0), 0.5);
        assert_eq!(center_frac(w, 960.3), 0.5);
        assert!(pos_centred(0.5));
        assert!(!pos_centred(0.3));
        // Elsewhere: the fraction maps back to the same centre.
        let f = center_frac(w, 480.0);
        assert!((f - 0.25).abs() < 1e-9);
        assert!((pos_center(w, f, 200.0) - 480.0).abs() < 1e-3);
        // The same fraction on a smaller monitor.
        assert!((pos_center(1280.0, f, 100.0) - 320.0).abs() < 1e-3);
        // Garbage in the settings file: centre / clamped.
        assert_eq!(pos_frac(f64::NAN), 0.5);
        assert_eq!(pos_frac(7.0), 1.0);
        assert_eq!(pos_frac(-1.0), 0.0);
        assert_eq!(center_frac(0.0, 10.0), 0.5);
    }

    #[test]
    fn position_stays_on_screen() {
        let w = 1920.0;
        // A wide (expanded) notch is held further from the edge than a compact one.
        assert_eq!(pos_center(w, 0.0, 250.0), 250.0);
        assert_eq!(pos_center(w, 0.0, 60.0), 60.0);
        assert_eq!(pos_center(w, 1.0, 250.0), w - 250.0);
        assert_eq!(clamp_center(w, -500.0, 100.0), 100.0);
        assert_eq!(clamp_center(w, 5000.0, 100.0), w - 100.0);
        // Wider than the monitor: middle.
        assert_eq!(clamp_center(300.0, 10.0, 200.0), 150.0);
        assert_eq!(clamp_center(0.0, 10.0, 20.0), 0.0);
    }

    #[test]
    fn drag_snaps_to_centre() {
        let w = 1920.0;
        assert_eq!(drag_center(w, 960.0 + 24.0, 200.0, 24.0), 960.0);
        assert_eq!(drag_center(w, 960.0 - 20.0, 200.0, 24.0), 960.0);
        assert_eq!(drag_center(w, 960.0 + 30.0, 200.0, 24.0), 990.0);
        // Clamped first, then snapped (never snaps from an edge).
        assert_eq!(drag_center(w, -40.0, 200.0, 24.0), 200.0);
        assert_eq!(drag_center(w, 4000.0, 200.0, 24.0), w - 200.0);
        // A notch wider than the monitor stays in the middle.
        assert_eq!(drag_center(300.0, 0.0, 200.0, 24.0), 150.0);
    }

    #[test]
    fn move_needs_a_real_drag() {
        assert!(!move_started(0.0, 0.0, MOVE_START));
        assert!(!move_started(4.0, 4.0, MOVE_START)); // 5.66 px
        assert!(move_started(5.0, 4.0, MOVE_START)); // 6.4 px
        assert!(move_started(-7.0, 0.0, MOVE_START));
        assert!(!move_started(0.0, 9.0, MOVE_START * 1.5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixed clock: "now" is 2026-11-26 14:00 local, local midnight = day 20 000 since the epoch.
    struct Fixed;
    const MIDNIGHT: i64 = 20_000 * 86_400;
    const NOW: i64 = MIDNIGHT + 14 * 3600;
    impl LocalClock for Fixed {
        fn now(&self) -> i64 {
            NOW
        }
        fn at_local(&self, d: i32, h: u32, m: u32) -> i64 {
            MIDNIGHT + d as i64 * 86_400 + h as i64 * 3600 + m as i64 * 60
        }
    }
    fn at(d: i64, h: i64, m: i64) -> i64 {
        MIDNIGHT + d * 86_400 + h * 3600 + m * 60
    }

    #[test]
    fn clock_tokens() {
        assert_eq!(parse_clock("17:30"), Some((17, 30)));
        assert_eq!(parse_clock("9.05"), Some((9, 5)));
        assert_eq!(parse_clock("5pm"), Some((17, 0)));
        assert_eq!(parse_clock("12am"), Some((0, 0)));
        assert_eq!(parse_clock("11:15am"), Some((11, 15)));
        assert_eq!(parse_clock("10"), None);
        assert_eq!(parse_clock("9:5"), None);
        assert_eq!(parse_clock("25:00"), None);
        assert_eq!(parse_clock("ab:cd"), None);
        assert_eq!(parse_clock("pm"), None);
    }

    #[test]
    fn english() {
        assert_eq!(parse_quick("Call Sam 17:30", &Fixed), ("Call Sam".into(), at(0, 17, 30)));
        // Already past today → tomorrow.
        assert_eq!(parse_quick("Call Sam at 9:00", &Fixed), ("Call Sam".into(), at(1, 9, 0)));
        assert_eq!(parse_quick("Tea in 10m", &Fixed), ("Tea".into(), NOW + 600));
        assert_eq!(parse_quick("Stretch in 2 hours", &Fixed), ("Stretch".into(), NOW + 7200));
        assert_eq!(parse_quick("Dentist tomorrow", &Fixed), ("Dentist".into(), at(1, 9, 0)));
        assert_eq!(parse_quick("Dentist tomorrow 4 pm", &Fixed), ("Dentist".into(), at(1, 16, 0)));
        assert_eq!(parse_quick("Gym today 18:15", &Fixed), ("Gym".into(), at(0, 18, 15)));
        assert_eq!(parse_quick("Buy milk", &Fixed), ("Buy milk".into(), 0));
        assert_eq!(parse_quick("Read 10 pages", &Fixed), ("Read 10 pages".into(), 0));
        // A connector without a time after it stays in the text.
        assert_eq!(parse_quick("Meet at", &Fixed), ("Meet at".into(), 0));
        // Only a time: kept as the task text.
        assert_eq!(parse_quick("17:30", &Fixed), ("17:30".into(), 0));
        assert_eq!(parse_quick("  Water   plants  5m ", &Fixed), ("Water plants".into(), NOW + 300));
    }

    #[test]
    fn arabic() {
        assert_eq!(parse_quick("اتصل بأحمد بعد 10 دقائق", &Fixed), ("اتصل بأحمد".into(), NOW + 600));
        assert_eq!(parse_quick("اتصل بأحمد ١٧:٣٠", &Fixed), ("اتصل بأحمد".into(), at(0, 17, 30)));
        assert_eq!(parse_quick("موعد الطبيب غدا الساعة 10:00", &Fixed), ("موعد الطبيب".into(), at(1, 10, 0)));
        assert_eq!(parse_quick("شاي بعد ساعة", &Fixed), ("شاي بعد ساعة".into(), 0));
        assert_eq!(parse_quick("شاي بعد 2 ساعة", &Fixed), ("شاي".into(), NOW + 7200));
        assert_eq!(parse_quick("اجتماع اليوم ١٨٫٣٠", &Fixed), ("اجتماع".into(), at(0, 18, 30)));
        assert_eq!(parse_quick("دواء بكرة", &Fixed), ("دواء".into(), at(1, 9, 0)));
    }

    #[test]
    fn turkish() {
        assert_eq!(parse_quick("Annemi ara yarın 9:00", &Fixed), ("Annemi ara".into(), at(1, 9, 0)));
        assert_eq!(parse_quick("Çay 10 dakika sonra", &Fixed), ("Çay".into(), NOW + 600));
        assert_eq!(parse_quick("Toplantı saat 16:45", &Fixed), ("Toplantı".into(), at(0, 16, 45)));
        assert_eq!(parse_quick("Spor 2 saat", &Fixed), ("Spor".into(), NOW + 7200));
        assert_eq!(parse_quick("Ödev YARIN", &Fixed), ("Ödev".into(), at(1, 9, 0)));
        assert_eq!(parse_quick("Ders bugün 15dk", &Fixed), ("Ders".into(), NOW + 900));
    }

    #[test]
    fn digits() {
        assert_eq!(normalize_digits("١٢٣ ۴۵ ١٧٫٣٠"), "123 45 17:30");
    }

    #[test]
    fn due_logic() {
        let mut tasks = vec![
            Task { id: 1, due: NOW - 10, text: "late".into(), ..Default::default() },
            Task { id: 2, due: NOW + 1, text: "now".into(), ..Default::default() },
            Task { id: 3, due: NOW + 600, text: "later".into(), ..Default::default() },
            Task { id: 4, due: NOW + 300, done: true, text: "done".into(), ..Default::default() },
            Task { id: 5, due: 0, text: "no due".into(), ..Default::default() },
            Task { id: 6, due: NOW + 120, notified: true, text: "snoozed old".into(), ..Default::default() },
        ];
        let (fired, next) = check_due(&mut tasks, NOW);
        assert_eq!(fired, vec![1, 2]);
        assert_eq!(next, Some(NOW + 600));
        assert!(tasks[0].notified && tasks[1].notified && !tasks[2].notified);
        // Second check fires nothing new.
        let (fired, _) = check_due(&mut tasks, NOW + 5);
        assert!(fired.is_empty());
        let (fired, next) = check_due(&mut tasks, NOW + 600);
        assert_eq!(fired, vec![3]);
        assert_eq!(next, None);
        assert_eq!(recheck_delay_ms(NOW + 10, NOW), 10_250);
        assert_eq!(recheck_delay_ms(NOW + 99_999, NOW), 3_600_250);
        assert_eq!(recheck_delay_ms(NOW - 5, NOW), 1_250);
    }

    #[test]
    fn due_chip_cycle() {
        let t9 = at(1, 9, 0);
        let q = cycle_due(0, NOW, t9);
        assert_eq!(q, NOW + 15 * 60);
        let h = cycle_due(q, NOW, t9);
        assert_eq!(h, NOW + 3600);
        assert_eq!(cycle_due(h, NOW, t9), t9);
        assert_eq!(cycle_due(t9, NOW, t9), 0);
        assert_eq!(due_minutes(NOW + 61, NOW), Some(2));
        assert_eq!(due_minutes(NOW + 3600, NOW), None);
        assert_eq!(due_minutes(NOW - 1, NOW), None);
    }

    #[test]
    fn json_roundtrip() {
        let txt = r#"[{"id": 5, "due": 123, "done": false, "notified": true, "text": "a \"q\" ✓"},
                       {"text": ""}, {"id": 0, "text": "no id"}, 42]"#;
        let t = tasks_from_json(txt);
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].text, "a \"q\" ✓");
        assert!(t[0].notified);
        assert_eq!(t[1].id, 2);
        assert_eq!(tasks_from_json(&tasks_to_json(&t)), t);
        assert!(tasks_from_json("").is_empty());
        assert!(tasks_from_json("{broken").is_empty());
        assert_eq!(new_task_id(&t, 1), 10);
        assert_eq!(new_task_id(&t, 100), 1000);
    }

    #[test]
    fn durations() {
        assert_eq!(fmt_dur(0.0), "0:00");
        assert_eq!(fmt_dur(65.9), "1:05");
        assert_eq!(fmt_dur(3723.0), "1:02:03");
        assert_eq!(fmt_dur(-4.0), "0:00");
        assert_eq!(fmt_dur(f64::NAN), "0:00");
    }

    #[test]
    fn events() {
        assert_eq!(parse_recording("start"), Some((RecState::Recording, None)));
        assert_eq!(parse_recording("pause 37"), Some((RecState::Paused, Some(37.0))));
        assert_eq!(parse_recording("start:12.5"), Some((RecState::Recording, Some(12.5))));
        assert_eq!(parse_recording(" STOP "), Some((RecState::Stopped, None)));
        assert_eq!(parse_recording("start x"), Some((RecState::Recording, None)));
        assert_eq!(parse_recording("bogus"), None);
        assert_eq!(parse_rec_event("countdown 3"), Some(RecEvent::Countdown(3)));
        assert_eq!(parse_rec_event("Countdown:2.2"), Some(RecEvent::Countdown(3)));
        assert_eq!(parse_rec_event("countdown 0"), Some(RecEvent::Countdown(0)));
        assert_eq!(parse_rec_event("countdown"), None);
        assert_eq!(parse_rec_event("countdown -1"), None);
        assert_eq!(parse_rec_event("cancel"), Some(RecEvent::Cancelled));
        assert_eq!(
            parse_rec_event("failed ffmpeg was not found. Install it"),
            Some(RecEvent::Failed("ffmpeg was not found. Install it".into()))
        );
        assert_eq!(parse_rec_event("failed"), Some(RecEvent::Failed(String::new())));
        assert_eq!(parse_rec_event("failed: تعذّر"), Some(RecEvent::Failed("تعذّر".into())));
        assert_eq!(parse_rec_event("start 12"), Some(RecEvent::State(RecState::Recording, Some(12.0))));
        assert_eq!(parse_rec_event(" stop "), Some(RecEvent::State(RecState::Stopped, None)));
        assert_eq!(parse_rec_event("bogus"), None);
        assert_eq!(parse_rec_event(""), None);
        assert_eq!(parse_flag("1"), Some(true));
        assert_eq!(parse_flag("0"), Some(false));
        assert_eq!(parse_flag("?"), None);
    }

    const SNAP: &str = r#"{"state":"playing","playing":true,"buffering":false,"surah":1,
        "surah_name_ar":"سُورَةُ ٱلْفَاتِحَةِ","surah_name_en":"Al-Faatiha","surah_meaning":"The Opening",
        "ayah":2,"ayah_count":7,"basmala":false,"text_ar":"ٱلْحَمْدُ لِلَّهِ رَبِّ ٱلْعَٰلَمِينَ",
        "translation":"[All] praise is [due] to Allah, Lord of the worlds -","reciter":"ar.alafasy",
        "reciter_name":"Alafasy","reciter_name_ar":"مشاري العفاسي","from":1,"to":7,"repeat_ayah":1,
        "repeat_range":false,"speed":1.0,"volume":0.8,"sleep":"off","sleep_left":0,"elapsed":0.0,
        "duration":6.2,"progress":0.14,"error":"","notch":{"show":true,"translation":false,"size":16.0},
        "future_field":{"x":[1,2,3]}}"#;

    #[test]
    fn quran_snapshot() {
        let s = parse_quran_snapshot(SNAP).expect("parses");
        assert_eq!(s.state, QuranState::Playing);
        assert!(s.live());
        assert!(!s.buffering);
        assert_eq!((s.surah, s.ayah, s.ayah_count), (1, 2, 7));
        assert_eq!(s.surah_name_en, "Al-Faatiha");
        assert_eq!(s.surah_name_ar, "سُورَةُ ٱلْفَاتِحَةِ");
        assert_eq!(s.reciter_name_ar, "مشاري العفاسي");
        assert!(s.text_ar.starts_with("ٱلْحَمْدُ"));
        assert!((s.duration - 6.2).abs() < 1e-5);
        assert!((s.progress - 0.14).abs() < 1e-5);
        assert_eq!(s.notch, QuranNotchPrefs { show: true, translation: false, size: 16.0 });
        assert!(s.error.is_empty());

        // States, defaults and lenient types.
        let p = parse_quran_snapshot(r#"{"state":"paused","ayah":3.0,"surah":"2","notch":{"show":false,"size":0}}"#).unwrap();
        assert_eq!(p.state, QuranState::Paused);
        assert_eq!((p.surah, p.ayah), (2, 3));
        assert!(!p.notch.show);
        assert_eq!(p.notch.size, 16.0);
        assert_eq!(p.speed, 1.0);
        let l = parse_quran_snapshot(r#"{"state":"loading","error":null,"text_ar":null}"#).unwrap();
        assert_eq!(l.state, QuranState::Loading);
        assert!(l.live() && l.notch.show && l.error.is_empty() && l.text_ar.is_empty());
        let st = parse_quran_snapshot(r#"{"state":"stopped","error":"No connection"}"#).unwrap();
        assert!(!st.live());
        assert_eq!(st.error, "No connection");
        assert_eq!(parse_quran_snapshot(r#"{"playing":true}"#).unwrap().state, QuranState::Playing);
        assert_eq!(parse_quran_snapshot(r#"{"state":"weird"}"#).unwrap().state, QuranState::Stopped);
        assert_eq!(parse_quran_snapshot(r#"{"basmala":true,"notch":{"size":400}}"#).unwrap().notch.size, 48.0);
        assert!(parse_quran_snapshot(r#"{"elapsed":9,"duration":6}"#).unwrap().elapsed <= 6.0);
        assert!(parse_quran_snapshot("").is_none());
        assert!(parse_quran_snapshot("[1,2]").is_none());
        assert!(parse_quran_snapshot("not json").is_none());
    }

    #[test]
    fn quran_progress() {
        let s = parse_quran_snapshot(SNAP).unwrap();
        // Ayah 2 of 7, half way through it.
        assert!((quran_surah_progress(&s, 0.5) - 1.5 / 7.0).abs() < 1e-4);
        // Never ahead of the end of the current ayah.
        assert!((quran_surah_progress(&s, 3.0) - 2.0 / 7.0).abs() < 1e-4);
        // Never behind the player's own value.
        let ahead = QuranSnap { progress: 0.5, ..s.clone() };
        assert_eq!(quran_surah_progress(&ahead, 0.0), 0.5);
        let bas = QuranSnap { basmala: true, ayah: 1, progress: 0.0, ..s };
        assert_eq!(quran_surah_progress(&bas, 0.9), 0.0);
        assert_eq!(quran_seek_ayah(0.0, 7), 1);
        assert_eq!(quran_seek_ayah(0.5, 7), 4);
        assert_eq!(quran_seek_ayah(1.0, 7), 7);
        assert_eq!(quran_seek_ayah(2.0, 7), 7);
        assert_eq!(quran_seek_ayah(0.5, 0), 1);
        assert_eq!(quran_scroll_frac(0.0), 0.0);
        assert_eq!(quran_scroll_frac(1.0), 1.0);
        let mid = quran_scroll_frac(0.49);
        assert!(mid > 0.45 && mid < 0.55);
    }

    #[test]
    fn ping() {
        assert_eq!(parse_ping("24"), Some(Ping::Ms(24)));
        assert_eq!(parse_ping(" 118 "), Some(Ping::Ms(118)));
        assert_eq!(parse_ping("37.6"), Some(Ping::Ms(38)));
        assert_eq!(parse_ping("45ms"), Some(Ping::Ms(45)));
        assert_eq!(parse_ping("٤٥"), Some(Ping::Ms(45)));
        assert_eq!(parse_ping("0"), Some(Ping::Ms(1)));
        assert_eq!(parse_ping("-1"), Some(Ping::Lost));
        assert_eq!(parse_ping("-5"), Some(Ping::Lost));
        assert_eq!(parse_ping(""), Some(Ping::Off));
        assert_eq!(parse_ping("off"), Some(Ping::Off));
        assert_eq!(parse_ping("OFF"), Some(Ping::Off));
        assert_eq!(parse_ping("abc"), None);
        assert_eq!(parse_ping("NaN"), None);
        assert_eq!(ping_level(Ping::Ms(1)), 0);
        assert_eq!(ping_level(Ping::Ms(59)), 0);
        assert_eq!(ping_level(Ping::Ms(60)), 1);
        assert_eq!(ping_level(Ping::Ms(119)), 1);
        assert_eq!(ping_level(Ping::Ms(120)), 2);
        assert_eq!(ping_level(Ping::Lost), 2);
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;

    fn labels() -> ExportLabels {
        ExportLabels { title: "Tasks".into(), due: "Due".into(), task: "Task".into(), done: "Done".into() }
    }

    fn due(e: i64) -> String {
        format!("D{e}")
    }

    fn sample() -> Vec<Task> {
        vec![
            Task { id: 1, due: 0, done: false, notified: false, text: "Call Sam".into() },
            Task { id: 2, due: 1700, done: true, notified: true, text: "اتصل بأحمد، الآن".into() },
            Task { id: 3, due: 0, done: false, notified: false, text: "=HYPERLINK(\"x\") *bold* [a]".into() },
        ]
    }

    #[test]
    fn markdown_checklist() {
        let md = String::from_utf8(export_tasks(&sample(), TaskFormat::Markdown, &labels(), &due)).unwrap();
        assert!(md.starts_with("# Tasks\n\n"));
        assert!(md.contains("- [ ] Call Sam\n"));
        assert!(md.contains("- [x] اتصل بأحمد، الآن (Due: D1700)\n"));
        assert!(md.contains("- [ ] =HYPERLINK(\"x\") \\*bold\\* \\[a\\]\n"));
        assert!(!md.starts_with('\u{feff}'));
    }

    #[test]
    fn csv_has_bom_quotes_and_injection_guard() {
        let b = export_tasks(&sample(), TaskFormat::Csv, &labels(), &due);
        assert_eq!(&b[..3], &[0xEF, 0xBB, 0xBF], "UTF-8 BOM for Excel");
        let s = String::from_utf8(b).unwrap();
        let lines: Vec<&str> = s.trim_start_matches('\u{feff}').split("\r\n").collect();
        assert_eq!(lines[0], "Done,Task,Due");
        assert_eq!(lines[1], ",Call Sam,");
        assert_eq!(lines[2], "\u{2713},اتصل بأحمد، الآن,D1700", "the Arabic comma is not a CSV separator");
        assert_eq!(lines[3], ",\"'=HYPERLINK(\"\"x\"\") *bold* [a]\",");
        assert_eq!(lines[4], "");
    }

    #[test]
    fn json_roundtrips_arabic() {
        let s = String::from_utf8(export_tasks(&sample(), TaskFormat::Json, &labels(), &due)).unwrap();
        assert!(s.contains("اتصل بأحمد"), "Arabic kept as UTF-8, not escaped");
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v[0]["text"], "Call Sam");
        assert_eq!(v[0]["due"], serde_json::Value::Null);
        assert_eq!(v[1]["done"], true);
        assert_eq!(v[1]["due"], "D1700");
        assert_eq!(v[1]["due_epoch"], 1700);
    }

    #[test]
    fn text_and_formats() {
        let s = String::from_utf8(export_tasks(&sample()[..2], TaskFormat::Text, &labels(), &due)).unwrap();
        assert_eq!(s, "\u{2610} Call Sam\r\n\u{2611} اتصل بأحمد، الآن \u{2014} D1700");
        assert_eq!(TaskFormat::from_ext(".CSV"), Some(TaskFormat::Csv));
        assert_eq!(TaskFormat::from_ext("md"), Some(TaskFormat::Markdown));
        assert_eq!(TaskFormat::from_ext("json"), Some(TaskFormat::Json));
        assert_eq!(TaskFormat::from_ext("docx"), None);
        assert_eq!(fmt_ymd_hm(2026, 11, 7, 9, 5), "2026-11-07 09:05");
        assert_eq!(notch_opacity(100.0), 1.0);
        assert_eq!(notch_opacity(10.0), 0.4);
        assert!((notch_opacity(70.0) - 0.7).abs() < 1e-6);
        assert_eq!(notch_opacity(f64::NAN), 1.0);
    }
}
