//! Event triggers and conditions, as pure functions over plain facts (the engine gathers the
//! facts; tests feed them directly).

use crate::model::{Condition, Trigger};
use crate::time;

/// Something that happened (from the engine's sensors).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An app's first window appeared (exe path or name).
    AppStart(String),
    /// An app's last window closed.
    AppExit(String),
    /// Game Mode detected a game (exe path).
    GameStart(String),
    /// The game session ended (exe of the game that ran, may be empty).
    GameExit(String),
    /// Idle time went from `prev` to `now` seconds between two checks.
    Idle {
        /// Idle seconds at the previous check.
        prev: u64,
        /// Idle seconds now.
        now: u64,
    },
    /// Input again after `idle` seconds without.
    Back {
        /// How long the user was away (s).
        idle: u64,
    },
    /// Power source changed.
    Power {
        /// Now on battery.
        on_battery: bool,
    },
    /// Network state changed.
    Net {
        /// Connected now.
        connected: bool,
        /// Wi-Fi name when on Wi-Fi.
        wifi: String,
    },
    /// A Kinora download finished (its file path).
    Download(String),
    /// Focus session started (`true`) or ended.
    Focus(bool),
    /// A new file in a watched folder.
    File {
        /// Normalised folder ([`norm_folder`]).
        folder: String,
        /// Full path.
        path: String,
    },
}

impl Event {
    /// Detail for the run log / `{{app}}` / `{{file}}`.
    pub fn detail(&self) -> String {
        match self {
            Event::AppStart(e) | Event::AppExit(e) | Event::GameStart(e) | Event::GameExit(e) => exe_base(e),
            Event::Download(p) | Event::File { path: p, .. } => p.clone(),
            Event::Net { wifi, .. } => wifi.clone(),
            _ => String::new(),
        }
    }
}

/// Lower-case exe file name without folder and `.exe`.
pub fn exe_base(path: &str) -> String {
    let n = path.rsplit(['\\', '/']).next().unwrap_or(path).trim().to_lowercase();
    n.strip_suffix(".exe").map(str::to_owned).unwrap_or(n)
}

/// Does an app pattern (`"chrome"`, `"VALORANT.exe"`; empty = any) match an exe?
pub fn name_matches(pattern: &str, exe: &str) -> bool {
    let p = exe_base(pattern);
    if p.is_empty() {
        return true;
    }
    let e = exe_base(exe);
    e == p || (p.chars().count() >= 3 && e.contains(&p))
}

/// Case-insensitive `*` / `?` match of a file name (empty pattern = any).
pub fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_lowercase().chars().collect();
    if p.is_empty() {
        return true;
    }
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni, mut star, mut mark) = (0usize, 0usize, None::<usize>, 0usize);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Lower-case folder path with `\` and no trailing separator.
pub fn norm_folder(p: &str) -> String {
    let s = p.trim().trim_matches('"').replace('/', "\\").to_lowercase();
    let s = s.trim_end_matches('\\');
    if s.len() == 2 && s.ends_with(':') {
        format!("{s}\\")
    } else {
        s.to_owned()
    }
}

/// Is `path`'s extension in a list like `"zip, .rar 7z"` (empty list = any)?
pub fn ext_matches(list: &str, path: &str) -> bool {
    let exts: Vec<String> = list.split([',', ' ', ';']).map(|e| e.trim().trim_start_matches('.').to_lowercase()).filter(|e| !e.is_empty()).collect();
    if exts.is_empty() {
        return true;
    }
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase();
    exts.iter().any(|e| name.ends_with(&format!(".{e}")))
}

/// Does an event fire this trigger? `downloads_dir`: what an empty `FileAdded` folder means.
pub fn matches(t: &Trigger, e: &Event, downloads_dir: &str) -> bool {
    match (t, e) {
        (Trigger::AppStart { name }, Event::AppStart(x) | Event::GameStart(x)) => !name.trim().is_empty() && name_matches(name, x),
        (Trigger::AppExit { name }, Event::AppExit(x) | Event::GameExit(x)) => !name.trim().is_empty() && name_matches(name, x),
        (Trigger::GameStart { name }, Event::GameStart(x)) => name_matches(name, x),
        (Trigger::GameExit { name }, Event::GameExit(x)) => name_matches(name, x),
        (Trigger::Idle { minutes }, Event::Idle { prev, now }) => {
            let n = *minutes as u64 * 60;
            *prev < n && *now >= n
        }
        (Trigger::BackFromIdle { minutes }, Event::Back { idle }) => *idle >= *minutes as u64 * 60,
        (Trigger::OnBattery, Event::Power { on_battery }) => *on_battery,
        (Trigger::PluggedIn, Event::Power { on_battery }) => !*on_battery,
        (Trigger::NetworkConnected { wifi }, Event::Net { connected, wifi: w }) => *connected && (wifi.trim().is_empty() || wifi.trim().eq_ignore_ascii_case(w.trim())),
        (Trigger::NetworkDisconnected, Event::Net { connected, .. }) => !*connected,
        (Trigger::DownloadFinished { ext }, Event::Download(p)) => ext_matches(ext, p),
        (Trigger::FocusStart, Event::Focus(on)) => *on,
        (Trigger::FocusEnd, Event::Focus(on)) => !*on,
        (Trigger::FileAdded { folder, pattern }, Event::File { folder: f, path }) => {
            let want = if folder.trim().is_empty() { norm_folder(downloads_dir) } else { norm_folder(folder) };
            let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
            want == *f && glob(pattern, name)
        }
        _ => false,
    }
}

/// Edge detection over the idle-time sensor: feed it the idle seconds at each check.
#[derive(Clone, Debug, Default)]
pub struct IdleTracker {
    prev: u64,
}

/// Idle seconds below this count as "active" (a back-from-idle needs at least a minute away).
const AWAY_MIN: u64 = 60;

impl IdleTracker {
    /// The events for a new reading.
    pub fn update(&mut self, idle: u64) -> Vec<Event> {
        let prev = std::mem::replace(&mut self.prev, idle);
        let mut out = Vec::new();
        if idle < prev {
            if prev >= AWAY_MIN {
                out.push(Event::Back { idle: prev });
            }
        } else if idle > prev {
            out.push(Event::Idle { prev, now: idle });
        }
        out
    }
}

/// What the conditions are checked against.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Local minute of the day.
    pub minute: u32,
    /// 0 = Sunday … 6 = Saturday.
    pub wday: u8,
    /// On battery (`None` = unknown / desktop without battery → plugged in).
    pub on_battery: Option<bool>,
    /// The running game's exe (Game Mode), when one runs.
    pub game: Option<String>,
    /// Running process names (only gathered when a condition needs them).
    pub running: Vec<String>,
}

/// Is `minute` inside `from`–`to` (wrapping past midnight; `from == to` = all day)?
pub fn in_window(from: u32, to: u32, minute: u32) -> bool {
    if from == to {
        true
    } else if from < to {
        minute >= from && minute < to
    } else {
        minute >= from || minute < to
    }
}

/// Does one condition hold?
pub fn check(c: &Condition, f: &Facts) -> bool {
    let running = |name: &str| f.running.iter().any(|p| name_matches(name, p));
    match c {
        Condition::TimeWindow { from, to } => match (time::parse_hm(from), time::parse_hm(to)) {
            (Some(a), Some(b)) => in_window(a, b, f.minute),
            _ => false,
        },
        Condition::Days { days } => days.contains(&f.wday),
        Condition::OnBattery => f.on_battery == Some(true),
        Condition::OnAc => f.on_battery != Some(true),
        Condition::GameRunning { name } => f.game.as_deref().map(|g| name_matches(name, g)).unwrap_or(false),
        Condition::NoGame => f.game.is_none(),
        Condition::AppRunning { name } => running(name),
        Condition::AppNotRunning { name } => !running(name),
    }
}

/// All conditions hold; else the index of the first that does not.
pub fn check_all(cs: &[Condition], f: &Facts) -> Result<(), usize> {
    match cs.iter().position(|c| !check(c, f)) {
        Some(i) => Err(i),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_globs() {
        assert!(name_matches("VALORANT", r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe"));
        assert!(name_matches("chrome.exe", "chrome.exe") && name_matches("Chrome", r"C:\x\chrome.exe"));
        assert!(!name_matches("chrome", "firefox.exe"));
        assert!(!name_matches("ch", "chrome.exe")); // too short for a part match
        assert!(name_matches("", "anything.exe"));
        assert_eq!(exe_base(r"D:\Games\Foo.EXE"), "foo");
        assert!(glob("*.zip", "Setup.ZIP") && glob("report-??.pdf", "report-07.pdf") && glob("", "x"));
        assert!(!glob("*.zip", "a.zip.part") && !glob("a*b", "ac"));
        assert!(glob("*a*b*", "xxaYYbzz") && glob("*", ""));
        assert!(ext_matches("zip, .rar", r"C:\d\a.RAR") && !ext_matches("zip", "a.zip.kpart") && ext_matches("", "x"));
        assert_eq!(norm_folder(r"C:/Users/Me/Downloads\"), r"c:\users\me\downloads");
        assert_eq!(norm_folder("D:"), r"d:\");
    }

    #[test]
    fn trigger_matching() {
        let dl = r"C:\Users\Me\Downloads";
        let m = |t: Trigger, e: Event| matches(&t, &e, dl);
        assert!(m(Trigger::AppStart { name: "VALORANT".into() }, Event::AppStart(r"C:\Riot\VALORANT.exe".into())));
        assert!(m(Trigger::AppStart { name: "valorant".into() }, Event::GameStart(r"C:\Riot\VALORANT-Win64-Shipping.exe".into())));
        assert!(!m(Trigger::AppStart { name: "".into() }, Event::AppStart("x.exe".into())));
        assert!(!m(Trigger::AppStart { name: "chrome".into() }, Event::AppExit("chrome.exe".into())));
        assert!(m(Trigger::AppExit { name: "chrome".into() }, Event::AppExit("chrome.exe".into())));
        assert!(m(Trigger::GameStart { name: "".into() }, Event::GameStart("any.exe".into())));
        assert!(!m(Trigger::GameStart { name: "".into() }, Event::AppStart("any.exe".into())));
        assert!(m(Trigger::GameExit { name: "".into() }, Event::GameExit("".into())));
        assert!(m(Trigger::Idle { minutes: 10 }, Event::Idle { prev: 590, now: 610 }));
        assert!(!m(Trigger::Idle { minutes: 10 }, Event::Idle { prev: 610, now: 630 })); // once per idle period
        assert!(m(Trigger::BackFromIdle { minutes: 10 }, Event::Back { idle: 900 }));
        assert!(!m(Trigger::BackFromIdle { minutes: 10 }, Event::Back { idle: 300 }));
        assert!(m(Trigger::OnBattery, Event::Power { on_battery: true }) && !m(Trigger::OnBattery, Event::Power { on_battery: false }));
        assert!(m(Trigger::PluggedIn, Event::Power { on_battery: false }));
        assert!(m(Trigger::NetworkConnected { wifi: "".into() }, Event::Net { connected: true, wifi: "".into() }));
        assert!(m(Trigger::NetworkConnected { wifi: "HomeNet".into() }, Event::Net { connected: true, wifi: "homenet".into() }));
        assert!(!m(Trigger::NetworkConnected { wifi: "HomeNet".into() }, Event::Net { connected: true, wifi: "Cafe".into() }));
        assert!(m(Trigger::NetworkDisconnected, Event::Net { connected: false, wifi: "".into() }));
        assert!(m(Trigger::DownloadFinished { ext: "zip".into() }, Event::Download(r"C:\d\a.zip".into())));
        assert!(!m(Trigger::DownloadFinished { ext: "zip".into() }, Event::Download(r"C:\d\a.mp4".into())));
        assert!(m(Trigger::FocusStart, Event::Focus(true)) && m(Trigger::FocusEnd, Event::Focus(false)) && !m(Trigger::FocusEnd, Event::Focus(true)));
        let file = Event::File { folder: norm_folder(dl), path: format!(r"{dl}\pack.zip") };
        assert!(m(Trigger::FileAdded { folder: "".into(), pattern: "*.zip".into() }, file.clone()));
        assert!(m(Trigger::FileAdded { folder: r"c:\users\me\downloads\".into(), pattern: "".into() }, file.clone()));
        assert!(!m(Trigger::FileAdded { folder: r"C:\Other".into(), pattern: "*.zip".into() }, file.clone()));
        assert!(!m(Trigger::FileAdded { folder: "".into(), pattern: "*.rar".into() }, file.clone()));
        assert!(!m(Trigger::At { time: "10:00".into(), days: vec![] }, file));
        assert_eq!(Event::GameStart(r"C:\G\Foo.exe".into()).detail(), "foo");
    }

    #[test]
    fn idle_edges() {
        let mut t = IdleTracker::default();
        assert_eq!(t.update(20), vec![Event::Idle { prev: 0, now: 20 }]);
        assert_eq!(t.update(620), vec![Event::Idle { prev: 20, now: 620 }]);
        assert_eq!(t.update(5), vec![Event::Back { idle: 620 }]);
        assert_eq!(t.update(3), vec![]); // active, short gaps are not "back"
        assert_eq!(t.update(3), vec![]);
        let fired: Vec<bool> = [10u64, 300, 650, 700, 2].iter().map(|s| t.update(*s).iter().any(|e| matches(&Trigger::Idle { minutes: 10 }, e, ""))).collect();
        assert_eq!(fired, vec![false, false, true, false, false]);
    }

    #[test]
    fn conditions() {
        let mut f = Facts { minute: 23 * 60, wday: 5, on_battery: Some(false), game: None, running: vec!["chrome.exe".into(), "explorer.exe".into()] };
        let tw = |a: &str, b: &str| Condition::TimeWindow { from: a.into(), to: b.into() };
        assert!(check(&tw("22:00", "02:00"), &f));
        assert!(!check(&tw("09:00", "17:00"), &f));
        assert!(check(&tw("00:00", "00:00"), &f));
        assert!(in_window(540, 1020, 540) && !in_window(540, 1020, 1020));
        assert!(check(&Condition::Days { days: vec![5, 6] }, &f) && !check(&Condition::Days { days: vec![0] }, &f));
        assert!(check(&Condition::OnAc, &f) && !check(&Condition::OnBattery, &f));
        f.on_battery = None;
        assert!(check(&Condition::OnAc, &f));
        assert!(check(&Condition::NoGame, &f) && !check(&Condition::GameRunning { name: "".into() }, &f));
        f.game = Some(r"C:\G\VALORANT-Win64-Shipping.exe".into());
        assert!(!check(&Condition::NoGame, &f));
        assert!(check(&Condition::GameRunning { name: "".into() }, &f) && check(&Condition::GameRunning { name: "valorant".into() }, &f));
        assert!(!check(&Condition::GameRunning { name: "fortnite".into() }, &f));
        assert!(check(&Condition::AppRunning { name: "Chrome".into() }, &f));
        assert!(check(&Condition::AppNotRunning { name: "obs64".into() }, &f));
        assert!(!check(&Condition::AppNotRunning { name: "chrome.exe".into() }, &f));
        let cs = vec![Condition::AppRunning { name: "chrome".into() }, Condition::NoGame];
        assert_eq!(check_all(&cs, &f), Err(1));
        assert_eq!(check_all(&cs[..1], &f), Ok(()));
        assert_eq!(check_all(&[], &f), Ok(()));
    }
}
