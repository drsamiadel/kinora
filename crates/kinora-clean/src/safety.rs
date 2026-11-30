//! Safety rules for anything destructive (spec rule 7): never inside Windows, program folders,
//! Visual Studio / toolchain installs, a drive root, a git metadata folder or git-tracked files.
//!
//! * [`protected`]: hard refusal used by [`fsutil::delete_tree`](crate::fsutil::delete_tree)
//!   and the disk map's "Move to Recycle Bin".
//! * [`dev_bad_path`]: the stricter developer-scan exclusion list (also AppData, venvs,
//!   site-packages, packaged Electron apps…), ported from FluidWinPlus `devscan.cpp`.
//! * [`git_tracked`]: does a path hold files that git tracks?

use std::path::{Path, PathBuf};

use crate::fsutil::{self, lower_slash};
use crate::proc;

/// Path fragments (lower case, `\`-delimited) of Visual Studio / toolchain installs and
/// metadata folders that are never deleted or recycled.
pub const TOOLCHAIN_PARTS: &[&str] = &[
    "\\microsoft visual studio\\",
    "\\vs20",
    "\\buildtools",
    "\\toolchain\\",
    "\\windows kits\\",
    "\\msys64\\",
    "\\scoop\\",
    "\\android\\sdk",
    "\\.rustup\\",
    "\\.git\\",
    "\\$recycle.bin\\",
    "\\system volume information\\",
];

/// Developer-scan exclusions: [`TOOLCHAIN_PARTS`]-like plus AppData, virtualenvs,
/// site-packages and packaged Electron apps (`resources\app`).
pub const DEV_BAD_PARTS: &[&str] = &[
    "\\microsoft visual studio\\",
    "\\vs20",
    "\\buildtools",
    "\\toolchain\\",
    "\\program files",
    "\\windows kits\\",
    "\\msys64\\",
    "\\scoop\\",
    "\\resources\\app",
    "\\appdata\\",
    "\\.git\\",
    "\\site-packages\\",
    "\\android\\sdk",
    "\\.venv\\",
    "\\venv\\",
];

/// Does a lower-case, `\`-terminated path hit the developer-scan exclusion list?
pub fn dev_bad_path(lower_with_slash: &str) -> bool {
    DEV_BAD_PARTS.iter().any(|p| lower_with_slash.contains(p))
}

fn under(p: &str, root: &Path) -> bool {
    let r = lower_slash(root);
    r.len() > 3 && p.starts_with(&r)
}

/// Why a path must never be deleted or recycled (English reason), `None` when allowed.
pub fn protected(p: &Path) -> Option<&'static str> {
    let s = lower_slash(p);
    if fsutil::is_drive_root(p) || s.len() <= 4 {
        return Some("Drive root");
    }
    let win = fsutil::windows_dir();
    if under(&s, &win) || s == lower_slash(&win) {
        return Some("Windows folder");
    }
    for env in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432", "ProgramData"] {
        if let Some(v) = std::env::var_os(env) {
            let r = PathBuf::from(v);
            if under(&s, &r) || s == lower_slash(&r) {
                return Some("Program folder");
            }
        }
    }
    if s.contains("\\program files\\") || s.contains("\\program files (x86)\\") {
        return Some("Program folder");
    }
    if TOOLCHAIN_PARTS.iter().any(|t| s.contains(t)) || s.ends_with("\\.git\\") {
        return Some("Visual Studio, toolchain or system folder");
    }
    // The user folder itself, AppData itself, the Users folder.
    let up = fsutil::user_profile();
    if !up.as_os_str().is_empty() {
        let u = lower_slash(&up);
        if s == u || s == format!("{u}appdata\\") || s == format!("{u}appdata\\local\\") || s == format!("{u}appdata\\roaming\\") {
            return Some("User folder");
        }
        if let Some(parent) = up.parent() {
            if s == lower_slash(parent) {
                return Some("User folder");
            }
        }
    }
    None
}

/// Nearest ancestor (or the path itself) holding a `.git` folder or file.
pub fn git_root(p: &Path) -> Option<PathBuf> {
    let mut cur = Some(p);
    while let Some(d) = cur {
        if fsutil::exists(&d.join(".git")) {
            return Some(d.to_path_buf());
        }
        cur = d.parent();
    }
    None
}

/// Does `p` (file or folder) hold files tracked by git? Conservative: inside a repository
/// with git missing or failing counts as tracked.
pub fn git_tracked(p: &Path) -> bool {
    let Some(repo) = git_root(p) else { return false };
    let Some(git) = proc::which("git") else { return true };
    let rel = p.strip_prefix(&repo).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
    let rel = if rel.is_empty() { ".".to_string() } else { rel };
    let args = format!("-C {} ls-files -z -- {}", proc::quote_arg(&repo.to_string_lossy()), proc::quote_arg(&rel));
    let r = proc::run(&git, &args, std::time::Duration::from_secs(60), None, None, 1 << 16);
    if !r.started || r.code != Some(0) {
        return true;
    }
    !r.out.is_empty()
}

/// Check before recycling / deleting something the user picked (disk map): protected
/// locations and git-tracked files are refused with an English reason.
pub fn check_user_delete(p: &Path) -> Result<(), &'static str> {
    if let Some(r) = protected(p) {
        return Err(r);
    }
    if git_tracked(p) {
        return Err("Holds files tracked by git");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths() {
        assert!(protected(Path::new("C:\\")).is_some());
        assert!(protected(Path::new("D:")).is_some());
        assert!(protected(&fsutil::windows_dir()).is_some());
        assert!(protected(&fsutil::windows_dir().join("Temp")).is_some());
        assert!(protected(Path::new("C:\\Program Files\\Foo")).is_some());
        assert!(protected(Path::new("C:\\Program Files (x86)\\Microsoft Visual Studio\\2022")).is_some());
        assert!(protected(Path::new("D:\\Microsoft Visual Studio\\2022\\Community")).is_some());
        assert!(protected(Path::new("D:\\BuildTools\\VC")).is_some());
        assert!(protected(Path::new("E:\\Windows Kits\\10\\bin")).is_some());
        assert!(protected(Path::new("C:\\msys64\\usr")).is_some());
        assert!(protected(Path::new("I:\\proj\\.git\\objects")).is_some());
        assert!(protected(Path::new("I:\\proj\\.git")).is_some());
        assert!(protected(&fsutil::user_profile()).is_some());
        assert!(protected(&fsutil::user_profile().join("AppData")).is_some());
        // allowed
        assert!(protected(Path::new("I:\\proj\\node_modules")).is_none());
        assert!(protected(&fsutil::user_profile().join(".codex\\worktrees\\abc")).is_none());
        assert!(protected(Path::new("D:\\Games\\old-installer.iso")).is_none());
    }

    #[test]
    fn dev_exclusions() {
        let t = |s: &str| dev_bad_path(&lower_slash(Path::new(s)));
        assert!(t("C:\\Users\\me\\AppData\\Local\\foo\\node_modules"));
        assert!(t("D:\\Microsoft Visual Studio\\2022\\x\\dist"));
        assert!(t("I:\\app\\resources\\app\\node_modules"));
        assert!(t("I:\\py\\.venv\\lib\\build"));
        assert!(t("I:\\py\\venv\\build"));
        assert!(t("I:\\py\\lib\\site-packages\\pkg\\build"));
        assert!(t("I:\\repo\\.git\\modules\\x"));
        assert!(t("C:\\Program Files\\nodejs\\node_modules"));
        assert!(!t("I:\\kinora\\target"));
        assert!(!t("I:\\web\\node_modules"));
    }
}
