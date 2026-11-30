//! Developer build folders (node_modules, .next, __pycache__, dist…) and stale git worktrees
//! under user-chosen roots (port of FluidWinPlus `devscan.cpp`).
//!
//! Matched folders are never descended into. Skipped: folders holding git-tracked files,
//! Visual Studio / toolchain installs, virtualenvs, `vendor`, `site-packages`, packaged
//! Electron apps (`resources\app`), AppData and system folders. `dist`/`build`/`out`/`target`
//! need a project marker next to them, `bin`/`obj` a .NET project file. CMake build folders
//! are reported unticked.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::fsutil::*;
use crate::proc;
use crate::safety::dev_bad_path;
use kinora_shell_core::{tr, trf};

/// Always build output / caches.
pub const ALWAYS: &[&str] = &[
    "node_modules",
    ".next",
    ".turbo",
    ".nuxt",
    ".svelte-kit",
    ".parcel-cache",
    "__pycache__",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
    ".dart_tool",
    "coverage",
];
/// Build output only next to a project marker (package.json, pyproject.toml, pubspec.yaml, Cargo.toml).
pub const NEED_MARKER: &[&str] = &["dist", "build", "out", "target"];
/// .NET output, only next to a project file.
pub const DOTNET: &[&str] = &["bin", "obj"];
/// Never descended into.
pub const SKIP_DIRS: &[&str] = &[
    "venv",
    "env",
    "vendor",
    "$recycle.bin",
    "system volume information",
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
    "appdata",
    "recovery",
    "$windows.~bt",
    "$windows.~ws",
    "msocache",
    "perflogs",
    "$sysreset",
    "site-packages",
];
const MARKERS: &[&str] = &["package.json", "pyproject.toml", "pubspec.yaml", "cargo.toml"];

/// A build folder found by [`dev_scan`].
#[derive(Clone, Debug)]
pub struct DevItem {
    /// Folder.
    pub path: PathBuf,
    /// Project folder (its parent).
    pub project: PathBuf,
    /// Folder name.
    pub name: String,
    /// Enclosing git repository (empty when none).
    pub repo: PathBuf,
    /// Size.
    pub bytes: u64,
    /// Files.
    pub files: u64,
    /// Newest write time inside.
    pub newest: u64,
    /// Holds CMakeCache.txt.
    pub cmake: bool,
    /// Selected for deletion.
    pub checked: bool,
    /// Deleted.
    pub done: bool,
    /// Result text.
    pub status: String,
}

/// A linked git worktree.
#[derive(Clone, Debug, Default)]
pub struct Worktree {
    /// Main repository.
    pub repo: PathBuf,
    /// Worktree folder.
    pub path: PathBuf,
    /// Branch (or "(detached)").
    pub branch: String,
    /// Folder is missing (git can prune it).
    pub prunable: bool,
    /// Locked: never touched.
    pub locked: bool,
    /// Removed.
    pub done: bool,
    /// Size.
    pub bytes: u64,
    /// Result text.
    pub status: String,
}

/// Callbacks of [`dev_scan`] (called on the worker thread).
pub struct DevCallbacks<'a> {
    /// A build folder.
    pub item: &'a mut dyn FnMut(DevItem),
    /// An earlier item turned out to hold git-tracked files: drop it.
    pub tracked: &'a mut dyn FnMut(&Path),
    /// A linked worktree.
    pub worktree: &'a mut dyn FnMut(Worktree),
    /// Where the scan is.
    pub progress: &'a mut dyn FnMut(&Path),
}

/// Is a sub-folder `name` (lower case) of a folder with these markers a build-folder candidate?
pub fn is_candidate(name: &str, marker: bool, dotnet: bool) -> bool {
    ALWAYS.contains(&name) || (NEED_MARKER.contains(&name) && marker) || (DOTNET.contains(&name) && dotnet)
}

struct Walker<'a, 'b> {
    cancel: Option<&'a Cancel>,
    cb: &'a mut DevCallbacks<'b>,
    by_repo: BTreeMap<PathBuf, Vec<DevItem>>,
    repos: Vec<PathBuf>,
    dirs: usize,
}

impl Walker<'_, '_> {
    fn stop(&self) -> bool {
        cancelled(self.cancel)
    }

    fn walk(&mut self, dir: &Path, repo: &Path, depth: u32) {
        if self.stop() || depth > 40 {
            return;
        }
        self.dirs += 1;
        if self.dirs.is_multiple_of(150) {
            (self.cb.progress)(dir);
        }
        let Ok(it) = list(dir) else { return };
        let entries: Vec<Entry> = it.collect();
        let (mut marker, mut dotnet, mut git_dir, mut git_file) = (false, false, false, false);
        for e in &entries {
            let n = e.lname();
            if e.is_dir() {
                if n == ".git" {
                    git_dir = true;
                }
                continue;
            }
            if n == ".git" {
                git_file = true;
            }
            if MARKERS.contains(&n.as_str()) {
                marker = true;
            }
            if n.ends_with(".csproj") || n.ends_with(".fsproj") || n.ends_with(".vbproj") {
                dotnet = true;
            }
        }
        let cur = if git_dir || git_file { dir.to_path_buf() } else { repo.to_path_buf() };
        if git_dir {
            self.repos.push(dir.to_path_buf());
        }
        for e in &entries {
            if self.stop() {
                return;
            }
            if !e.is_dir() || e.attr & (A_REPARSE | A_SYSTEM) != 0 {
                continue;
            }
            let n = e.lname();
            let path = dir.join(&e.name);
            let lp = lower_slash(&path);
            if is_candidate(&n, marker, dotnet) {
                if dev_bad_path(&lp) {
                    continue;
                }
                let (bytes, files, newest) = tree_size(&path, self.cancel);
                if self.stop() {
                    return;
                }
                let cmake = exists(&path.join("CMakeCache.txt"));
                let it = DevItem {
                    path: path.clone(),
                    project: dir.to_path_buf(),
                    name: e.name.to_string_lossy().into_owned(),
                    repo: cur.clone(),
                    bytes,
                    files,
                    newest,
                    cmake,
                    checked: !cmake,
                    done: false,
                    status: String::new(),
                };
                (self.cb.item)(it.clone());
                if !cur.as_os_str().is_empty() {
                    self.by_repo.entry(cur.clone()).or_default().push(it);
                }
                continue; // never descend into a matched folder
            }
            if n.starts_with('.') || SKIP_DIRS.contains(&n.as_str()) || dev_bad_path(&lp) {
                continue;
            }
            self.walk(&path, &cur, depth + 1);
        }
    }

    fn check_git(&mut self, git: Option<&Path>) {
        let by_repo = std::mem::take(&mut self.by_repo);
        for (repo, items) in by_repo {
            if self.stop() {
                return;
            }
            let Some(git) = git else {
                // Can't verify: keep only folders that are never committed in practice.
                for it in &items {
                    if !ALWAYS.contains(&it.name.to_lowercase().as_str()) {
                        (self.cb.tracked)(&it.path);
                    }
                }
                continue;
            };
            (self.cb.progress)(&repo);
            let mut i = 0;
            while i < items.len() {
                let mut args = format!("-C {} ls-files -z --", proc::quote_arg(&repo.to_string_lossy()));
                let mut rels: Vec<(String, usize)> = Vec::new();
                while i < items.len() && args.len() < 24000 {
                    let rel = items[i].path.strip_prefix(&repo).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                    args.push(' ');
                    args.push_str(&proc::quote_arg(&rel));
                    rels.push((rel, i));
                    i += 1;
                }
                let p = proc::run(git, &args, Duration::from_secs(120), self.cancel, None, 16 << 20);
                if !p.ok() {
                    for (_, k) in &rels {
                        if !ALWAYS.contains(&items[*k].name.to_lowercase().as_str()) {
                            (self.cb.tracked)(&items[*k].path);
                        }
                    }
                    continue;
                }
                let mut hit = HashSet::new();
                for f in p.out.split(|&b| b == 0).filter(|s| !s.is_empty()) {
                    let f = String::from_utf8_lossy(f);
                    for (rel, k) in &rels {
                        if !hit.contains(k) && f.len() > rel.len() && f.starts_with(rel.as_str()) && f.as_bytes()[rel.len()] == b'/' {
                            hit.insert(*k);
                        }
                    }
                }
                for k in hit {
                    (self.cb.tracked)(&items[k].path);
                }
            }
        }
    }

    fn worktrees(&mut self, git: Option<&Path>) {
        let Some(git) = git else { return };
        for repo in self.repos.clone() {
            if self.stop() {
                return;
            }
            let p = proc::run(git, &format!("-C {} worktree list --porcelain", proc::quote_arg(&repo.to_string_lossy())), Duration::from_secs(30), self.cancel, None, 1 << 20);
            if !p.ok() {
                continue;
            }
            let list = parse_worktrees(&repo, &proc::proc_text(&p.out));
            for mut w in list.into_iter().skip(1) {
                // the first entry is the main worktree
                if !w.prunable {
                    w.bytes = tree_size(&w.path, self.cancel).0;
                }
                (self.cb.worktree)(w);
            }
        }
    }
}

/// Parse `git worktree list --porcelain`.
pub fn parse_worktrees(repo: &Path, txt: &str) -> Vec<Worktree> {
    let mut list = Vec::new();
    let mut cur: Option<Worktree> = None;
    for line in txt.lines().map(|l| l.trim_end_matches('\r')) {
        if line.is_empty() {
            if let Some(w) = cur.take() {
                list.push(w);
            }
            continue;
        }
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(w) = cur.take() {
                list.push(w);
            }
            cur = Some(Worktree { repo: repo.to_path_buf(), path: PathBuf::from(p.replace('/', "\\")), ..Default::default() });
        } else if let Some(w) = cur.as_mut() {
            if let Some(b) = line.strip_prefix("branch ") {
                w.branch = b.strip_prefix("refs/heads/").unwrap_or(b).to_string();
            } else if line == "detached" {
                w.branch = "(detached)".into();
            } else if line.starts_with("prunable") {
                w.prunable = true;
            } else if line.starts_with("locked") {
                w.locked = true;
            }
        }
    }
    if let Some(w) = cur.take() {
        list.push(w);
    }
    list
}

/// Scan `roots` for build folders, then drop git-tracked ones and list linked worktrees.
pub fn dev_scan(roots: &[PathBuf], cancel: Option<&Cancel>, cb: &mut DevCallbacks) {
    let mut w = Walker { cancel, cb, by_repo: BTreeMap::new(), repos: Vec::new(), dirs: 0 };
    for r in roots {
        let r = PathBuf::from(r.to_string_lossy().trim());
        let r = if r.as_os_str().len() == 2 && r.to_string_lossy().ends_with(':') { PathBuf::from(format!("{}\\", r.display())) } else { r };
        if r.as_os_str().is_empty() || !is_dir(&r) || dev_bad_path(&lower_slash(&r)) {
            continue;
        }
        if attributes(&r).map(|a| a & A_REPARSE != 0).unwrap_or(true) {
            continue;
        }
        let r = trim_sep(&r);
        w.walk(&r, Path::new(""), 0);
        if w.stop() {
            return;
        }
    }
    let git = proc::which("git");
    w.check_git(git.as_deref());
    w.worktrees(git.as_deref());
}

/// Delete one build folder (small non-cache folders go to the Recycle Bin when `recycle_small`).
pub fn delete_dev_item(it: &mut DevItem, recycle_small: bool, cancel: Option<&Cancel>) {
    if !folder_free(&it.path) {
        it.status = tr("In use, skipped");
        return;
    }
    let to_bin = recycle_small && !ALWAYS.contains(&it.name.to_lowercase().as_str()) && it.bytes < 500 << 20;
    if to_bin {
        let ok = recycle(std::slice::from_ref(&it.path));
        it.done = ok || !exists(&it.path);
        it.status = if it.done { tr("Moved to the Recycle Bin") } else { tr("Failed") };
        return;
    }
    let mut st = Stats::default();
    let ok = delete_tree(&it.path, &mut st, cancel);
    it.done = ok;
    it.status = if ok { trf!("Deleted %ls", fmt_size(st.bytes)) } else { trf!("Partly deleted (%ls)", fmt_size(st.bytes)) };
    log_flush();
}

/// Remove (or prune) a linked worktree through git. Locked worktrees are never touched.
pub fn remove_worktree(w: &mut Worktree, cancel: Option<&Cancel>) {
    let Some(git) = proc::which("git") else {
        w.status = tr("Git not found");
        return;
    };
    if w.locked {
        w.status = tr("Locked worktree, skipped");
        return;
    }
    let repo = proc::quote_arg(&w.repo.to_string_lossy());
    if !w.prunable {
        let p = proc::run(&git, &format!("-C {repo} worktree remove {}", proc::quote_arg(&w.path.to_string_lossy())), Duration::from_secs(600), cancel, None, 1 << 16);
        if !p.ok() {
            let msg = p.text().trim().to_string();
            w.status = if msg.is_empty() { tr("Failed") } else { msg.chars().take(160).collect() };
            return;
        }
    }
    proc::run(&git, &format!("-C {repo} worktree prune"), Duration::from_secs(60), cancel, None, 1 << 16);
    log_line(format!("removed worktree {}", w.path.display()));
    log_flush();
    w.done = true;
    w.status = tr("Removed");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn markers() {
        assert!(is_candidate("node_modules", false, false));
        assert!(is_candidate("__pycache__", false, false));
        assert!(!is_candidate("dist", false, false));
        assert!(is_candidate("dist", true, false));
        assert!(is_candidate("target", true, false));
        assert!(!is_candidate("bin", true, false));
        assert!(is_candidate("bin", false, true));
        assert!(is_candidate("obj", false, true));
        assert!(!is_candidate("src", true, true));
    }

    #[test]
    fn porcelain() {
        let t = "worktree I:/repo\nHEAD abc\nbranch refs/heads/main\n\nworktree I:/wt/one\nHEAD def\nbranch refs/heads/feat\n\nworktree I:/wt/gone\nHEAD 123\ndetached\nprunable gitdir file points to non-existent location\n\nworktree I:/wt/lk\nHEAD 9\nbranch refs/heads/x\nlocked\n";
        let l = parse_worktrees(Path::new("I:\\repo"), t);
        assert_eq!(l.len(), 4);
        assert_eq!(l[1].path, PathBuf::from("I:\\wt\\one"));
        assert_eq!(l[1].branch, "feat");
        assert!(l[2].prunable && l[2].branch == "(detached)");
        assert!(l[3].locked);
    }

    fn scan(root: &Path) -> (Vec<DevItem>, Vec<PathBuf>) {
        let mut items = Vec::new();
        let mut tracked = Vec::new();
        let mut cb = DevCallbacks {
            item: &mut |i| items.push(i),
            tracked: &mut |p: &Path| tracked.push(p.to_path_buf()),
            worktree: &mut |_| {},
            progress: &mut |_: &Path| {},
        };
        dev_scan(&[root.to_path_buf()], None, &mut cb);
        (items, tracked)
    }

    #[test]
    fn scan_rules() {
        let d = crate::test_dir();
        let r = d.path();
        // web project: node_modules (always) + dist (marker)
        fs::create_dir_all(r.join("web/node_modules/pkg/node_modules")).unwrap();
        fs::write(r.join("web/node_modules/pkg/index.js"), "x").unwrap();
        fs::write(r.join("web/package.json"), "{}").unwrap();
        fs::create_dir_all(r.join("web/dist")).unwrap();
        fs::write(r.join("web/dist/a.js"), "abc").unwrap();
        // no marker: dist kept
        fs::create_dir_all(r.join("docs/dist")).unwrap();
        // .NET
        fs::create_dir_all(r.join("cs/bin/Debug")).unwrap();
        fs::write(r.join("cs/app.csproj"), "<Project/>").unwrap();
        fs::create_dir_all(r.join("cs/lib/bin")).unwrap(); // no project file next to it
        // CMake build: reported unticked
        fs::create_dir_all(r.join("cpp/build")).unwrap();
        fs::write(r.join("cpp/Cargo.toml"), "").unwrap();
        fs::write(r.join("cpp/build/CMakeCache.txt"), "").unwrap();
        // venv / vendor / Electron resources: never scanned
        fs::create_dir_all(r.join("py/venv/lib/__pycache__")).unwrap();
        fs::create_dir_all(r.join("go/vendor/x/node_modules")).unwrap();
        fs::create_dir_all(r.join("app/resources/app/node_modules")).unwrap();
        fs::create_dir_all(r.join("vs/Microsoft Visual Studio/2022/node_modules")).unwrap();

        let (items, _) = scan(r);
        let names: Vec<String> = items.iter().map(|i| i.path.strip_prefix(r).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert!(names.contains(&"web/node_modules".to_string()), "{names:?}");
        assert!(names.contains(&"web/dist".to_string()));
        assert!(names.contains(&"cs/bin".to_string()));
        assert!(names.contains(&"cpp/build".to_string()));
        assert!(!names.iter().any(|n| n.starts_with("docs")));
        assert!(!names.iter().any(|n| n == "cs/lib/bin"));
        assert!(!names.iter().any(|n| n.contains("node_modules/pkg")), "never descends into a match");
        assert!(!names.iter().any(|n| n.starts_with("py/") || n.starts_with("go/") || n.starts_with("app/") || n.starts_with("vs/")), "{names:?}");
        let cmake = items.iter().find(|i| i.name == "build").unwrap();
        assert!(cmake.cmake && !cmake.checked);
        let dist = items.iter().find(|i| i.name == "dist").unwrap();
        assert!(dist.checked && dist.bytes == 3);
    }

    #[test]
    fn git_tracked_folders_are_dropped() {
        let Some(git) = proc::which("git") else { return };
        let d = crate::test_dir();
        let r = d.path().join("repo");
        fs::create_dir_all(r.join("dist")).unwrap();
        fs::create_dir_all(r.join("build")).unwrap();
        fs::write(r.join("package.json"), "{}").unwrap();
        fs::write(r.join("dist/committed.js"), "1").unwrap();
        fs::write(r.join("build/local.js"), "2").unwrap();
        let g = |a: &str| proc::run(&git, &format!("-C {} {a}", proc::quote_arg(&r.to_string_lossy())), Duration::from_secs(60), None, None, 1 << 16);
        assert!(g("init -q").ok());
        assert!(g("add package.json dist/committed.js").ok());
        let (items, tracked) = scan(&r);
        assert!(items.iter().any(|i| i.name == "dist"));
        assert!(tracked.iter().any(|p| p.ends_with("dist")), "dist holds tracked files: {tracked:?}");
        assert!(!tracked.iter().any(|p| p.ends_with("build")));
    }
}
