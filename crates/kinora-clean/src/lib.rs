//! # kinora-clean
//!
//! Kinora's cleaner and disk space map (port of FluidWinPlus `src/cleaner`; see
//! `docs/specs/2026-11-26-kinora-shell-design.md`, rules 6 and 7).
//!
//! | Module | What |
//! |---|---|
//! | [`fsutil`] | safe walkers / deletion (never follow reparse points, never leave the root), `cleaner.log` |
//! | [`safety`] | protected paths (Windows, program folders, VS / toolchains, drive roots, `.git`), git-tracked check |
//! | [`categories`] | the safe cleanup categories + runner (admin ones through one UAC prompt) |
//! | [`bigitems`] | WSL disk compaction, Codex worktrees, Antigravity backup, hiberfil, Docker, empty root files, duplicates |
//! | [`devscan`] | developer build folders + git worktrees |
//! | [`admin`] | services, elevated Task Scheduler task, `--compact-vhdx`, the helper command line ([`cli`]) |
//! | [`engine`] | Cleaner window state + jobs (one background-mode worker at a time) |
//! | [`diskmap`] / [`layout`] | disk space map scanner, size tree, squarified treemap |
//! | [`module`] | shell-thread module: settings page, schedule, `services::run_cleaner` |
//!
//! Destructive actions only run from an explicit, confirmed click in the UI (or the user's
//! schedule, which only uses the safe categories). Workers run in background mode.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod admin;
pub mod bigitems;
pub mod categories;
pub mod devscan;
pub mod diskmap;
pub mod engine;
pub mod fsutil;
pub mod layout;
pub mod module;
pub mod proc;
pub mod safety;
pub mod signal;

pub use admin::cli;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::CleanerModule::default())]
}

/// Temp folder for tests, outside AppData (developer scans skip AppData).
#[cfg(test)]
pub(crate) fn test_dir() -> tempfile::TempDir {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().parent().unwrap().join("target").join("tmp-kinora-clean");
    std::fs::create_dir_all(&base).unwrap();
    tempfile::Builder::new().prefix("kc").tempdir_in(base).unwrap()
}

/// Create a directory junction (no admin needed). False if it could not be made.
#[cfg(test)]
pub(crate) fn make_junction(link: &std::path::Path, target: &std::path::Path) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("cmd.exe")
        .raw_arg(format!("/d /c mklink /J \"{}\" \"{}\"", link.display(), target.display()))
        .creation_flags(0x0800_0000)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        && fsutil::attributes(link).map(|a| a & fsutil::A_REPARSE != 0).unwrap_or(false)
}

#[cfg(test)]
mod reparse_tests {
    use super::fsutil::*;
    use super::*;
    use std::fs;

    #[test]
    fn walkers_never_follow_junctions() {
        let d = test_dir();
        let root = d.path().join("cache");
        let target = d.path().join("precious");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(root.join("junk.tmp"), b"12345").unwrap();
        fs::write(target.join("keep.txt"), b"keep me").unwrap();
        assert!(make_junction(&root.join("link"), &target), "mklink /J failed");

        // tree_size skips the link
        assert_eq!(tree_size(&root, None).0, 5);

        // dry run measures only the real file
        let mut c = Ctx::new(true, None);
        assert!(clean_dir_all(&mut c, &root));
        assert_eq!((c.st.bytes, c.st.files), (5, 1));

        // real clean deletes the real file, never the link nor its target
        let mut c = Ctx::new(false, None);
        clean_dir_all(&mut c, &root);
        assert_eq!(c.st.files, 1);
        assert!(!root.join("junk.tmp").exists());
        assert!(exists(&root.join("link")));
        assert!(target.join("keep.txt").exists());

        // cleaning *through* a linked root does nothing
        let mut c = Ctx::new(false, None);
        assert!(clean_dir_all(&mut c, &root.join("link")));
        assert_eq!(c.st.files, 0);
        assert!(target.join("keep.txt").exists());

        // delete_tree unlinks the junction inside, keeps the target
        let mut st = Stats::default();
        assert!(delete_tree(&root, &mut st, None));
        assert!(!exists(&root));
        assert!(target.join("keep.txt").exists());

        // delete_tree on a linked root only removes the link
        let link2 = d.path().join("link2");
        assert!(make_junction(&link2, &target));
        let mut st = Stats::default();
        assert!(delete_tree(&link2, &mut st, None));
        assert!(!exists(&link2));
        assert!(target.join("keep.txt").exists());
        assert_eq!(st.files, 0);
    }

    #[test]
    fn clean_dir_respects_age_and_patterns() {
        let d = test_dir();
        let root = d.path().join("t");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("fresh.txt"), b"abc").unwrap();
        fs::write(root.join("trace.etl"), b"abcd").unwrap();
        fs::write(root.join("sub/fresh2.txt"), b"x").unwrap();
        let o = DirOpts { min_age_hours: 24.0, any_age_patterns: vec!["*.etl"], ..Default::default() };
        let mut c = Ctx::new(false, None);
        clean_dir(&mut c, &root, &o);
        // fresh files stay, the trace goes regardless of age, the young subfolder stays
        assert!(root.join("fresh.txt").exists());
        assert!(root.join("sub/fresh2.txt").exists());
        assert!(!root.join("trace.etl").exists());
        assert_eq!((c.st.bytes, c.st.files), (4, 1));
        // the root itself is never removed
        let mut c = Ctx::new(false, None);
        clean_dir_all(&mut c, &root);
        assert!(root.exists());
        assert!(!root.join("sub").exists());
    }

    #[test]
    fn never_drive_roots_or_protected() {
        let mut c = Ctx::new(true, None);
        assert!(!clean_dir_all(&mut c, std::path::Path::new("C:\\")));
        assert_eq!(c.st.files, 0);
        let mut st = Stats::default();
        assert!(!delete_tree(std::path::Path::new("C:\\"), &mut st, None));
        assert!(!delete_tree(&windows_dir().join("Temp"), &mut st, None));
        assert!(!delete_tree(std::path::Path::new("C:\\Program Files\\Kinora-test-does-not-exist"), &mut st, None));
        assert_eq!(st.files, 0);
    }

    #[test]
    fn folder_free_and_recycle_are_safe_on_missing() {
        let d = test_dir();
        let p = d.path().join("busy");
        fs::create_dir_all(&p).unwrap();
        assert!(folder_free(&p));
        assert!(p.exists());
        assert!(!folder_free(&d.path().join("missing")));
    }
}
