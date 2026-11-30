//! Environment variables of the user (`HKCU\Environment`) and of the system
//! (`HKLM\…\Session Manager\Environment`), PATH split into rows, and the `WM_SETTINGCHANGE`
//! "Environment" broadcast that tells Explorer and new terminals about a change.

use serde::{Deserialize, Serialize};
use windows::core::w;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_EXPAND_SZ, REG_SZ};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE};

use kinora_startup::util::{expand_env, reg_sz_bytes, reg_text, Key};

/// Whose variables.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Scope {
    /// Current user (no administrator rights needed).
    User,
    /// Every user (administrator rights needed).
    System,
}

impl Scope {
    fn root(self) -> HKEY {
        match self {
            Scope::User => HKEY_CURRENT_USER,
            Scope::System => HKEY_LOCAL_MACHINE,
        }
    }
    fn path(self) -> &'static str {
        match self {
            Scope::User => "Environment",
            Scope::System => r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        }
    }
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Scope::User => "User",
            Scope::System => "System",
        }
    }
}

/// A value with its registry type.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Value {
    /// Text (not expanded).
    pub text: String,
    /// `REG_EXPAND_SZ` (may contain `%VAR%`).
    pub expand: bool,
}

/// One variable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Var {
    /// Name as stored.
    pub name: String,
    /// Value.
    pub value: Value,
}

/// Is this the PATH-like variable we show as rows?
pub fn is_path_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("Path")
}

/// Split a PATH value into entries: `;`-separated, quotes keep a `;` inside an entry, blanks
/// dropped, surrounding spaces trimmed.
pub fn split_path(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            ';' if !quoted => {
                let t = cur.trim();
                if !t.is_empty() {
                    out.push(t.to_owned());
                }
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    let t = cur.trim();
    if !t.is_empty() {
        out.push(t.to_owned());
    }
    out
}

/// Join entries back into a PATH value (entries containing `;` are quoted).
pub fn join_path(entries: &[String]) -> String {
    entries
        .iter()
        .map(|e| e.trim())
        .filter(|e| !e.is_empty())
        .map(|e| if e.contains(';') && !e.starts_with('"') { format!("\"{e}\"") } else { e.to_owned() })
        .collect::<Vec<_>>()
        .join(";")
}

/// Does a PATH entry point at an existing folder (after `%VAR%` expansion)?
pub fn entry_exists(entry: &str) -> bool {
    let e = expand_env(entry.trim().trim_matches('"'));
    !e.is_empty() && std::path::Path::new(&e).exists()
}

/// Duplicate entries (case-insensitive, trailing `\` ignored): indexes of the later copies.
pub fn duplicates(entries: &[String]) -> Vec<usize> {
    let norm = |s: &str| s.trim().trim_matches('"').trim_end_matches('\\').to_lowercase();
    let mut seen = std::collections::HashSet::new();
    entries.iter().enumerate().filter(|(_, e)| !seen.insert(norm(e))).map(|(i, _)| i).collect()
}

/// Every variable of a scope, sorted by name.
pub fn read_all(scope: Scope) -> Vec<Var> {
    let Some(k) = Key::open(scope.root(), scope.path(), false) else { return Vec::new() };
    let mut v: Vec<Var> = k
        .values()
        .into_iter()
        .filter(|(_, ty, _)| *ty == REG_SZ.0 || *ty == REG_EXPAND_SZ.0)
        .map(|(name, ty, data)| Var { name, value: Value { text: reg_text(&data), expand: ty == REG_EXPAND_SZ.0 } })
        .collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v
}

/// One variable (None when missing).
pub fn get(scope: Scope, name: &str) -> Option<Value> {
    let k = Key::open(scope.root(), scope.path(), false)?;
    let (ty, data) = k.get(name)?;
    (ty == REG_SZ.0 || ty == REG_EXPAND_SZ.0).then(|| Value { text: reg_text(&data), expand: ty == REG_EXPAND_SZ.0 })
}

/// Write (Some) or delete (None) a variable in this process. System scope needs administrator
/// rights (use [`crate::admin::run_op`] otherwise). Does not broadcast.
pub fn set_now(scope: Scope, name: &str, value: Option<&Value>) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() || name.contains('=') {
        return Err("Invalid variable name".into());
    }
    let k = match value {
        Some(_) => Key::create(scope.root(), scope.path()),
        None => Key::open(scope.root(), scope.path(), true),
    };
    let Some(k) = k else { return Err(if scope == Scope::System { "Access denied".into() } else { "Could not open the registry key".into() }) };
    let r = match value {
        Some(v) => {
            let ty = if v.expand || v.text.contains('%') { REG_EXPAND_SZ.0 } else { REG_SZ.0 };
            k.set(name, ty, &reg_sz_bytes(&v.text))
        }
        None => k.delete(name),
    };
    r.map_err(|c| if c == 5 { "Access denied".to_owned() } else { format!("Windows error {c}") })
}

/// Tell running programs (Explorer, new terminals) that the environment changed. Blocks up to a
/// few seconds: worker threads only.
pub fn broadcast() {
    unsafe {
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("Environment").as_ptr() as isize), SMTO_ABORTIFHUNG, 3000, Some(&mut res));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_split_join() {
        let p = r"C:\Windows\system32;C:\Windows;;  %USERPROFILE%\bin ;C:\Program Files\nodejs\;";
        let v = split_path(p);
        assert_eq!(v, vec![r"C:\Windows\system32", r"C:\Windows", r"%USERPROFILE%\bin", r"C:\Program Files\nodejs\"]);
        assert_eq!(join_path(&v), r"C:\Windows\system32;C:\Windows;%USERPROFILE%\bin;C:\Program Files\nodejs\");
        assert_eq!(split_path(&join_path(&v)), v);
        assert!(split_path("").is_empty() && split_path(" ; ;").is_empty());
    }

    #[test]
    fn quoted_entries_keep_semicolons() {
        let v = split_path(r#"C:\a;"C:\odd;dir";C:\b"#);
        assert_eq!(v, vec![r"C:\a", r#""C:\odd;dir""#, r"C:\b"]);
        assert_eq!(join_path(&v), r#"C:\a;"C:\odd;dir";C:\b"#);
        assert_eq!(join_path(&[r"C:\x;y".to_owned()]), r#""C:\x;y""#);
    }

    #[test]
    fn duplicate_entries() {
        let v: Vec<String> = [r"C:\A", r"c:\a\", r"C:\B", r#""C:\A""#].iter().map(|s| s.to_string()).collect();
        assert_eq!(duplicates(&v), vec![1, 3]);
    }

    #[test]
    fn path_name() {
        assert!(is_path_name("PATH") && is_path_name("Path") && !is_path_name("PATHEXT"));
    }
}
