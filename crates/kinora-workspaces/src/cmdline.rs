//! Command lines and launch arguments (pure): split / quote Windows command lines, keep the
//! arguments worth replaying (browser profile, a document or folder), `file:` URIs → paths.

use crate::matching::{file_name, is_browser, is_code_editor};

/// Split a command line like `CommandLineToArgvW` (quotes, `\"`, backslash runs before quotes).
pub fn split_args(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;
    let n = chars.len();
    loop {
        while i < n && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= n {
            break;
        }
        let mut cur = String::new();
        let mut quoted = false;
        while i < n {
            let c = chars[i];
            if c == '\\' {
                let mut k = 0;
                while i < n && chars[i] == '\\' {
                    k += 1;
                    i += 1;
                }
                if i < n && chars[i] == '"' {
                    cur.extend(std::iter::repeat_n('\\', k / 2));
                    if k % 2 == 1 {
                        cur.push('"');
                        i += 1;
                    }
                } else {
                    cur.extend(std::iter::repeat_n('\\', k));
                }
                continue;
            }
            if c == '"' {
                if quoted && i + 1 < n && chars[i + 1] == '"' {
                    cur.push('"');
                    i += 2;
                    continue;
                }
                quoted = !quoted;
                i += 1;
                continue;
            }
            if !quoted && (c == ' ' || c == '\t') {
                break;
            }
            cur.push(c);
            i += 1;
        }
        out.push(cur);
    }
    out
}

/// Quote one argument for a Windows command line (only when needed).
pub fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.contains([' ', '\t', '"']) {
        return a.to_owned();
    }
    let mut s = String::from("\"");
    let mut bs = 0;
    for c in a.chars() {
        match c {
            '\\' => bs += 1,
            '"' => {
                s.extend(std::iter::repeat_n('\\', bs * 2 + 1));
                s.push('"');
                bs = 0;
            }
            _ => {
                s.extend(std::iter::repeat_n('\\', bs));
                s.push(c);
                bs = 0;
            }
        }
    }
    s.extend(std::iter::repeat_n('\\', bs * 2));
    s.push('"');
    s
}

/// Join arguments into a command line.
pub fn join_args(args: &[String]) -> String {
    args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ")
}

fn looks_like_path(a: &str) -> bool {
    let b = a.as_bytes();
    (b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || a.starts_with("\\\\")
}

/// The arguments of a running app's command line worth replaying when the workspace launches it
/// again: browser profile switches; for other apps the documents / folders it was opened with
/// (absolute paths that `exists`). Editors get their folder from their own state instead.
pub fn launch_args_from(exe: &str, cmd: &str, exists: &dyn Fn(&str) -> bool) -> String {
    let argv = split_args(cmd);
    if argv.len() <= 1 || is_code_editor(exe) {
        return String::new();
    }
    let rest = &argv[1..];
    let mut keep: Vec<String> = Vec::new();
    if is_browser(exe) {
        let firefox = matches!(file_name(exe).as_str(), "firefox.exe" | "librewolf.exe" | "waterfox.exe" | "floorp.exe" | "zen.exe");
        let mut i = 0;
        while i < rest.len() {
            let a = &rest[i];
            let l = a.to_lowercase();
            if l.starts_with("--profile-directory=") || l.starts_with("--user-data-dir=") || l.starts_with("--app=") || l.starts_with("--app-id=") {
                keep.push(a.clone());
            } else if firefox && (l == "-p" || l == "--profile" || l == "-profile") && i + 1 < rest.len() {
                keep.push(a.clone());
                keep.push(rest[i + 1].clone());
                i += 1;
            }
            i += 1;
        }
        return join_args(&keep);
    }
    for a in rest {
        if a.starts_with('-') || a.starts_with('/') {
            continue;
        }
        if looks_like_path(a) && exists(a) {
            keep.push(a.clone());
        }
    }
    join_args(&keep)
}

/// `%XX` decoding (UTF-8).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `file:///d%3A/Projects/kinora` → `d:\Projects\kinora`; `file://server/share/x` →
/// `\\server\share\x`; other schemes → `None`.
pub fn uri_to_path(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let p = percent_decode(rest);
    if let Some(local) = p.strip_prefix('/') {
        let b = local.as_bytes();
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let mut s = local.replace('/', "\\");
            if s.len() == 2 {
                s.push('\\');
            }
            return Some(s);
        }
        return None;
    }
    if p.is_empty() {
        return None;
    }
    Some(format!("\\\\{}", p.replace('/', "\\")))
}

/// Last path component (`D:\Projects\kinora\` → `kinora`, `C:\` → `C:`).
pub fn base_name(path: &str) -> String {
    let t = path.trim_end_matches(['\\', '/']);
    t.rsplit(['\\', '/']).next().unwrap_or(t).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_like_windows() {
        assert_eq!(split_args(r#""C:\Program Files\App\app.exe" --a=1 "two words""#), vec![r"C:\Program Files\App\app.exe", "--a=1", "two words"]);
        assert_eq!(split_args(r#"a\\\"b "c\\" d"#), vec![r#"a\"b"#, r"c\", "d"]);
        assert_eq!(split_args("  x   y "), vec!["x", "y"]);
        assert!(split_args("").is_empty());
        assert_eq!(split_args(r#""--user-data-dir=C:\a b""#), vec![r"--user-data-dir=C:\a b"]);
    }

    #[test]
    fn quote_round_trip() {
        for a in ["plain", "two words", r"C:\Program Files\", r#"say "hi""#, "", r"trail\"] {
            let line = format!("app.exe {}", quote_arg(a));
            assert_eq!(split_args(&line)[1], a, "{a:?} -> {line}");
        }
    }

    #[test]
    fn keeps_browser_profiles_only() {
        let chrome = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
        let cmd = r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --profile-directory="Profile 2" --flag-switches-begin --restore-last-session"#;
        assert_eq!(launch_args_from(chrome, cmd, &|_| true), r#""--profile-directory=Profile 2""#);
        let ff = r"C:\Program Files\Mozilla Firefox\firefox.exe";
        assert_eq!(launch_args_from(ff, r#"firefox.exe -P "Work Profile" -no-remote"#, &|_| true), r#"-P "Work Profile""#);
        assert_eq!(launch_args_from(chrome, r#"chrome.exe"#, &|_| true), "");
    }

    #[test]
    fn keeps_existing_documents_for_other_apps() {
        let np = r"C:\Windows\notepad.exe";
        let cmd = r#"notepad.exe /A "C:\Users\s\notes today.txt" D:\gone.txt"#;
        let exists = |p: &str| p.contains("notes");
        assert_eq!(launch_args_from(np, cmd, &exists), r#""C:\Users\s\notes today.txt""#);
        // Editors resolve their folder elsewhere.
        assert_eq!(launch_args_from(r"C:\x\Code.exe", r#"Code.exe D:\proj"#, &|_| true), "");
    }

    #[test]
    fn file_uris() {
        assert_eq!(uri_to_path("file:///d%3A/Projects/kinora").as_deref(), Some(r"d:\Projects\kinora"));
        assert_eq!(uri_to_path("file:///C:/Users/S%C3%A1mi/My%20Docs").as_deref(), Some(r"C:\Users\Sámi\My Docs"));
        assert_eq!(uri_to_path("file:///C:").as_deref(), Some(r"C:\"));
        assert_eq!(uri_to_path("file://nas/share/x").as_deref(), Some(r"\\nas\share\x"));
        assert_eq!(uri_to_path("vscode-remote://wsl+ubuntu/home"), None);
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(base_name(r"D:\Projects\kinora\"), "kinora");
        assert_eq!(base_name(r"C:\"), "C:");
    }
}
