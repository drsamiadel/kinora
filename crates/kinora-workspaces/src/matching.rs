//! Window matching rules (pure): which open window belongs to which workspace item.
//!
//! * **Same app**: equal app ids (case-insensitive), or — when at least one side is a plain exe
//!   path rather than an AppUserModelID — the same exe file name (Discord, Slack and other
//!   self-updating apps move to a new versioned folder after each update). Two different
//!   AUMIDs never match, so two browser profiles stay apart.
//! * **Title**: [`Item::title_pattern`] is a case-insensitive glob (`*`, `?`). Pass 1 gives each
//!   item the first free window (in z-order) of its app whose title matches; pass 2 gives the
//!   items still without a window any free window of their app, except [`Item::strict`] items
//!   (folders, projects, apps opened with a file or profile), which only take a title match.
//! * Each window is used once.

use crate::model::Item;

/// An open window, as seen by the matcher.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cand {
    /// Window handle (as an integer).
    pub hwnd: isize,
    /// App id (AUMID or lower-case exe path).
    pub app_id: String,
    /// Exe path.
    pub exe: String,
    /// Title.
    pub title: String,
}

/// Lower-case file name of a path (`"C:\\x\\Code.exe"` → `"code.exe"`).
pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_lowercase()
}

fn is_path(app_id: &str) -> bool {
    app_id.contains('\\') || app_id.contains('/')
}

/// Do the item and the window belong to the same app?
pub fn same_app(item: &Item, c: &Cand) -> bool {
    if !item.app_id.is_empty() && item.app_id.eq_ignore_ascii_case(&c.app_id) {
        return true;
    }
    let ie = if item.exe.is_empty() && is_path(&item.app_id) { file_name(&item.app_id) } else { file_name(&item.exe) };
    let ce = if c.exe.is_empty() && is_path(&c.app_id) { file_name(&c.app_id) } else { file_name(&c.exe) };
    if ie.is_empty() || ce.is_empty() || ie != ce {
        return false;
    }
    // Same exe: fine unless both carry (different) AppUserModelIDs.
    item.app_id.is_empty() || is_path(&item.app_id) || is_path(&c.app_id)
}

/// Case-insensitive glob match with `*` (any run) and `?` (one char). Empty pattern matches all.
pub fn glob(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.trim().to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    if p.is_empty() {
        return true;
    }
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Browsers: their window title is the current tab, useless for matching.
pub fn is_browser(exe: &str) -> bool {
    const B: &[&str] = &[
        "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "launcher.exe", "vivaldi.exe", "arc.exe", "zen.exe",
        "librewolf.exe", "waterfox.exe", "chromium.exe", "thorium.exe", "floorp.exe",
    ];
    let n = file_name(exe);
    B.contains(&n.as_str()) && !(n == "launcher.exe" && !exe.to_lowercase().contains("opera"))
}

/// VS Code family editors.
pub fn is_code_editor(exe: &str) -> bool {
    matches!(file_name(exe).as_str(), "code.exe" | "code - insiders.exe" | "cursor.exe" | "windsurf.exe" | "vscodium.exe" | "codium.exe" | "trae.exe")
}

/// Escape glob characters in literal text.
fn lit(s: &str) -> String {
    s.replace(['*', '?'], "?")
}

const SEPS: [&str; 3] = [" - ", " — ", " – "];

/// Split a title on the usual " - " separators.
fn segments(title: &str) -> Vec<(String, &'static str)> {
    // (segment, separator that precedes it) left to right.
    let mut out = Vec::new();
    let mut rest = title;
    let mut sep_before = "";
    loop {
        let next = SEPS.iter().filter_map(|s| rest.find(s).map(|i| (i, *s))).min_by_key(|(i, _)| *i);
        match next {
            Some((i, s)) => {
                out.push((rest[..i].to_owned(), sep_before));
                sep_before = s;
                rest = &rest[i + s.len()..];
            }
            None => {
                out.push((rest.to_owned(), sep_before));
                break;
            }
        }
    }
    out
}

/// A title pattern that will still match the window after its content changes: browsers →
/// any window; `"doc - folder - App"` → `"*folder - App"`; `"name - App"` → `"*name - App"`;
/// one-part titles are kept as they are. Leading unsaved markers (`●`, `*`) are dropped by
/// the leading `*`.
pub fn pattern_from_title(title: &str, exe: &str) -> String {
    let title = title.trim();
    if title.is_empty() || is_browser(exe) {
        return String::new();
    }
    let segs = segments(title);
    match segs.len() {
        0 | 1 => lit(title),
        n => {
            let (a, _) = &segs[n - 2];
            let (b, sep) = &segs[n - 1];
            format!("*{}{}{}", lit(a.trim_start_matches(['●', '*', ' '])), sep, lit(b))
        }
    }
}

/// The folder name an editor window shows (`"main.rs - kinora - Visual Studio Code"` →
/// `"kinora"`); `None` for an empty window.
pub fn editor_folder(title: &str) -> Option<String> {
    let segs = segments(title.trim());
    if segs.len() < 2 {
        return None;
    }
    let s = segs[segs.len() - 2].0.trim_start_matches(['●', '*', ' ']).trim();
    let s = s.strip_suffix(" (Workspace)").unwrap_or(s);
    let s = s.strip_suffix(" [Administrator]").unwrap_or(s);
    (!s.is_empty()).then(|| s.to_owned())
}

/// Assign windows to items. `cands` in z-order (front first); returns, for each item, the index
/// of its window in `cands`. `taken[i]` marks windows already used (by earlier assignment rounds).
pub fn assign(items: &[&Item], cands: &[Cand], taken: &[bool]) -> Vec<Option<usize>> {
    let mut used: Vec<bool> = (0..cands.len()).map(|i| taken.get(i).copied().unwrap_or(false)).collect();
    let mut out: Vec<Option<usize>> = vec![None; items.len()];
    // Pass 1: title matches.
    for (ii, it) in items.iter().enumerate() {
        if it.title_pattern.trim().is_empty() {
            continue;
        }
        if let Some(ci) = (0..cands.len()).find(|&ci| !used[ci] && same_app(it, &cands[ci]) && glob(&it.title_pattern, &cands[ci].title)) {
            out[ii] = Some(ci);
            used[ci] = true;
        }
    }
    // Pass 2: any window of the app, for items that allow it.
    for (ii, it) in items.iter().enumerate() {
        if out[ii].is_some() || it.strict() {
            continue;
        }
        if let Some(ci) = (0..cands.len()).find(|&ci| !used[ci] && same_app(it, &cands[ci])) {
            out[ii] = Some(ci);
            used[ci] = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;

    fn item(app_id: &str, exe: &str, pat: &str) -> Item {
        Item { app_id: app_id.into(), exe: exe.into(), title_pattern: pat.into(), ..Item::default() }
    }
    fn cand(h: isize, app_id: &str, exe: &str, title: &str) -> Cand {
        Cand { hwnd: h, app_id: app_id.into(), exe: exe.into(), title: title.into() }
    }

    const CODE: &str = r"c:\users\s\appdata\local\programs\microsoft vs code\code.exe";

    #[test]
    fn glob_rules() {
        assert!(glob("", "anything"));
        assert!(glob("*kinora - Visual Studio Code", "● main.rs - kinora - visual studio code"));
        assert!(glob("Calc?lator", "Calculator"));
        assert!(glob("a*b*c", "aXXbYYc"));
        assert!(!glob("a*b*c", "aXXbYY"));
        assert!(!glob("Documents - File Explorer", "Downloads - File Explorer"));
        assert!(glob("*", ""));
        assert!(glob("مرحبا*", "مرحبا بالعالم"));
    }

    #[test]
    fn patterns_from_titles() {
        assert_eq!(pattern_from_title("● main.rs - kinora - Visual Studio Code", CODE), "*kinora - Visual Studio Code");
        assert_eq!(pattern_from_title("Documents - File Explorer", r"c:\windows\explorer.exe"), "*Documents - File Explorer");
        assert_eq!(pattern_from_title("Calculator", ""), "Calculator");
        assert_eq!(pattern_from_title("Inbox - Gmail - Google Chrome", r"C:\Program Files\Google\Chrome\Application\chrome.exe"), "");
        assert_eq!(pattern_from_title("What? *now*", ""), "What? ?now?");
        // The pattern made from a title matches that title.
        for t in ["a - b - c - App", "x — Notes", "صورة - المستكشف"] {
            assert!(glob(&pattern_from_title(t, ""), t), "{t}");
        }
    }

    #[test]
    fn editor_folder_from_title() {
        assert_eq!(editor_folder("● main.rs - kinora - Visual Studio Code").as_deref(), Some("kinora"));
        assert_eq!(editor_folder("clinic (Workspace) - Visual Studio Code").as_deref(), Some("clinic"));
        assert_eq!(editor_folder("Visual Studio Code"), None);
        assert_eq!(editor_folder("Welcome - Visual Studio Code").as_deref(), Some("Welcome"));
    }

    #[test]
    fn same_app_rules() {
        // Exact app id.
        assert!(same_app(&item(CODE, CODE, ""), &cand(1, CODE, CODE, "")));
        assert!(same_app(&item("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "", ""), &cand(1, "microsoft.windowsterminal_8wekyb3d8bbwe!app", "", "")));
        // Updated Discord: new versioned folder, same exe name.
        let old = r"c:\users\s\appdata\local\discord\app-1.0.9001\discord.exe";
        let new = r"c:\users\s\appdata\local\discord\app-1.0.9002\discord.exe";
        assert!(same_app(&item(old, old, ""), &cand(1, new, new, "")));
        // Two browser profiles (different AUMIDs, same exe) stay apart.
        let chrome = r"c:\program files\google\chrome\application\chrome.exe";
        assert!(!same_app(&item("Chrome.Profile2", chrome, ""), &cand(1, "Chrome", chrome, "")));
        // A window that has no AUMID yet still matches by exe.
        assert!(same_app(&item("Chrome.Profile2", chrome, ""), &cand(1, chrome, chrome, "")));
        // Different apps.
        assert!(!same_app(&item(CODE, CODE, ""), &cand(1, r"c:\windows\notepad.exe", r"c:\windows\notepad.exe", "")));
        // Nothing to compare.
        assert!(!same_app(&item("", "", ""), &cand(1, "", "", "")));
    }

    #[test]
    fn assign_prefers_title_matches_and_never_reuses_a_window() {
        let a = Item { kind: Kind::Project, target: r"D:\kinora".into(), ..item(CODE, CODE, "*kinora - Visual Studio Code") };
        let b = Item { kind: Kind::Project, target: r"D:\clinic".into(), ..item(CODE, CODE, "*clinic - Visual Studio Code") };
        let term = item("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "", "");
        let cands = vec![
            cand(10, CODE, CODE, "lib.rs - clinic - Visual Studio Code"),
            cand(11, CODE, CODE, "● main.rs - kinora - Visual Studio Code"),
            cand(12, "Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", "", "PowerShell"),
        ];
        let got = assign(&[&a, &b, &term], &cands, &[]);
        assert_eq!(got, vec![Some(1), Some(0), Some(2)]);
    }

    #[test]
    fn strict_items_wait_for_their_own_window() {
        let proj = Item { kind: Kind::Project, ..item(CODE, CODE, "*kinora - Visual Studio Code") };
        let cands = vec![cand(10, CODE, CODE, "x - other - Visual Studio Code")];
        assert_eq!(assign(&[&proj], &cands, &[]), vec![None], "a project never grabs another project's window");
        // A plain app whose title changed still gets its window.
        let disc = item(r"c:\d\discord.exe", r"c:\d\discord.exe", "*general - Discord");
        let cands = vec![cand(5, r"c:\d\discord.exe", r"c:\d\discord.exe", "Friends - Discord")];
        assert_eq!(assign(&[&disc], &cands, &[]), vec![Some(0)]);
        // An app opened with a file (args) is strict too.
        let note = Item { args: r"C:\notes.txt".into(), ..item(r"c:\windows\notepad.exe", "", "*notes.txt - Notepad") };
        assert!(note.strict());
        let cands = vec![cand(7, r"c:\windows\notepad.exe", "", "todo.txt - Notepad")];
        assert_eq!(assign(&[&note], &cands, &[]), vec![None]);
    }

    #[test]
    fn two_windows_of_one_app_go_in_z_order_and_taken_windows_are_skipped() {
        let x = item(r"c:\a\app.exe", "", "");
        let y = item(r"c:\a\app.exe", "", "");
        let cands = vec![cand(1, r"c:\a\app.exe", "", "front"), cand(2, r"c:\a\app.exe", "", "back"), cand(3, r"c:\a\app.exe", "", "third")];
        assert_eq!(assign(&[&x, &y], &cands, &[]), vec![Some(0), Some(1)]);
        assert_eq!(assign(&[&x, &y], &cands, &[true, false, false]), vec![Some(1), Some(2)]);
    }

    #[test]
    fn browsers_and_editors_are_recognised() {
        assert!(is_browser(r"C:\Program Files\Google\Chrome\Application\chrome.exe"));
        assert!(is_browser(r"C:\Users\s\AppData\Local\Programs\Opera\launcher.exe"));
        assert!(!is_browser(r"C:\Riot Games\Riot Client\launcher.exe"));
        assert!(is_code_editor(CODE));
        assert!(!is_code_editor(r"c:\windows\notepad.exe"));
    }
}
