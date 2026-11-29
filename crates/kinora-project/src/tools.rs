//! Locating external tools (ffmpeg / ffprobe).
//!
//! Kinora is often started by a process whose `PATH` predates the ffmpeg install (the shell that
//! launched Explorer, a tray autostart, an IDE...). `winget install ffmpeg` only updates the
//! *registry* PATH and adds a symlink in `%LOCALAPPDATA%\Microsoft\WinGet\Links`, so a plain
//! `Command::new("ffmpeg")` fails until the user logs off. We therefore search, in order:
//!
//! 1. next to `kinora.exe` (and its `bin\`),
//! 2. the process `PATH`,
//! 3. the *current* user + machine `PATH` read from the registry (`%VAR%` expanded),
//! 4. `%LOCALAPPDATA%\Microsoft\WinGet\Links`,
//! 5. winget package folders (`...\WinGet\Packages\*FFmpeg*\**\bin`, user and machine scope),
//! 6. well-known folders: `C:\ffmpeg\bin`, `%ProgramFiles%\ffmpeg\bin`, scoop and chocolatey shims.
//!
//! Hits are cached for the life of the process; misses are not, so installing ffmpeg while Kinora
//! runs is picked up on the next lookup.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static CACHE: Mutex<Option<HashMap<String, PathBuf>>> = Mutex::new(None);

/// Executable file name for a tool (`ffmpeg` -> `ffmpeg.exe` on Windows).
pub fn exe_name(name: &str) -> String {
    if cfg!(windows) && !name.to_ascii_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Full path of an external tool, or `None` if it is nowhere to be found. Cached on success.
pub fn locate(name: &str) -> Option<PathBuf> {
    if let Some(p) = CACHE.lock().ok().and_then(|c| c.as_ref().and_then(|m| m.get(name).cloned())) {
        if p.is_file() {
            return Some(p);
        }
    }
    // WinGet "Links" entries are symbolic links: run the real file behind them.
    let found = search(&exe_name(name), &candidate_dirs(name)).map(real_file);
    if let Some(p) = &found {
        log::info!("{name}: using {}", p.display());
        if let Ok(mut c) = CACHE.lock() {
            c.get_or_insert_with(HashMap::new).insert(name.to_string(), p.clone());
        }
    }
    found
}

/// The file a symbolic link points to (plain path, no `\\?\` prefix); `p` itself otherwise.
fn real_file(p: PathBuf) -> PathBuf {
    let is_link = std::fs::symlink_metadata(&p).map(|m| m.file_type().is_symlink()).unwrap_or(false);
    if !is_link {
        return p;
    }
    match std::fs::canonicalize(&p) {
        Ok(t) if t.is_file() => {
            let s = t.to_string_lossy();
            s.strip_prefix(r"\\?\").map(PathBuf::from).unwrap_or(t)
        }
        _ => p,
    }
}

/// Forget cached locations (e.g. after the user installs ffmpeg and presses "retry").
pub fn clear_cache() {
    if let Ok(mut c) = CACHE.lock() {
        *c = None;
    }
}

/// The console command that installs ffmpeg with winget (user scope, no administrator), keeps
/// the window open so the user sees the result, and points to the download page when winget is
/// missing. The user reads and accepts winget's agreements in that window themselves.
pub fn ffmpeg_install_command() -> String {
    "winget install --id Gyan.FFmpeg -e --scope user || (echo. & echo winget could not install ffmpeg. Opening the download page... & start \"\" https://www.gyan.dev/ffmpeg/builds/) & echo. & echo You can close this window. Kinora picks up ffmpeg by itself. & pause".to_string()
}

/// Open a visible console running [`ffmpeg_install_command`]. False if it could not start.
#[cfg(windows)]
pub fn start_ffmpeg_install() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    clear_cache();
    std::process::Command::new("cmd.exe")
        .arg("/d")
        .arg("/c")
        .raw_arg(ffmpeg_install_command())
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .is_ok()
}

/// macOS: open Terminal running `brew install ffmpeg` (or the Homebrew page when brew is
/// missing). The user watches and confirms it there. False if Terminal could not be asked.
#[cfg(target_os = "macos")]
pub fn start_ffmpeg_install() -> bool {
    start_brew_install("ffmpeg")
}

/// macOS: open Terminal running `brew install <formula>` (or https://brew.sh when Homebrew is
/// missing). Clears the tool cache so the new binary is found. False if Terminal could not be
/// asked.
#[cfg(target_os = "macos")]
pub fn start_brew_install(formula: &str) -> bool {
    clear_cache();
    let formula: String = formula.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '@').collect();
    let script = format!("if command -v brew >/dev/null || [ -x /opt/homebrew/bin/brew ]; then PATH=/opt/homebrew/bin:/usr/local/bin:$PATH brew install {formula}; echo; echo 'You can close this window. Kinora picks up {formula} by itself.'; else echo 'Homebrew is not installed: opening https://brew.sh'; open https://brew.sh; fi");
    std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(format!("tell application \"Terminal\" to do script \"{}\"", script.replace('\\', "\\\\").replace('"', "\\\"")))
        .arg("-e")
        .arg("tell application \"Terminal\" to activate")
        .spawn()
        .is_ok()
}

/// First `dir/exe` that is an existing file.
pub fn search(exe: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().map(|d| d.join(exe)).find(|p| p.is_file())
}

/// Every directory worth looking in, in priority order (may contain duplicates / missing dirs).
pub fn candidate_dirs(name: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        dirs.push(dir.join("bin"));
        dirs.insert(0, dir);
    }
    if let Some(p) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&p));
    }
    for p in registry_paths() {
        dirs.extend(split_path_list(&expand_env(&p)));
    }
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let local = env("LOCALAPPDATA");
    if let Some(l) = &local {
        dirs.push(l.join(r"Microsoft\WinGet\Links"));
    }
    let mut package_roots = Vec::new();
    if let Some(l) = &local {
        package_roots.push(l.join(r"Microsoft\WinGet\Packages"));
    }
    if let Some(pf) = env("ProgramFiles") {
        dirs.push(pf.join(r"WinGet\Links"));
        package_roots.push(pf.join(r"WinGet\Packages"));
    }
    for root in package_roots {
        dirs.extend(package_bin_dirs(&root, name));
    }
    // Apps launched from Finder / the Dock do not inherit the shell PATH: Homebrew / MacPorts.
    #[cfg(target_os = "macos")]
    for d in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
        dirs.push(PathBuf::from(d));
    }
    dirs.push(PathBuf::from(r"C:\ffmpeg\bin"));
    if let Some(pf) = env("ProgramFiles") {
        dirs.push(pf.join(r"ffmpeg\bin"));
    }
    if let Some(s) = env("SCOOP") {
        dirs.push(s.join("shims"));
    }
    if let Some(u) = env("USERPROFILE") {
        dirs.push(u.join(r"scoop\shims"));
    }
    if let Some(pd) = env("ProgramData") {
        dirs.push(pd.join(r"scoop\shims"));
        dirs.push(pd.join(r"chocolatey\bin"));
    }
    if let Some(c) = env("ChocolateyInstall") {
        dirs.push(c.join("bin"));
    }
    dedup(dirs)
}

fn dedup(dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    dirs.into_iter()
        .filter(|d| !d.as_os_str().is_empty())
        .filter(|d| seen.insert(d.to_string_lossy().to_ascii_lowercase()))
        .collect()
}

/// `bin` folders inside winget packages whose id mentions ffmpeg (e.g.
/// `Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe\ffmpeg-7.1-full_build\bin`). Newest first.
pub fn package_bin_dirs(root: &Path, tool: &str) -> Vec<PathBuf> {
    let exe = exe_name(tool);
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(root) else { return out };
    let mut pkgs: Vec<PathBuf> = rd
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("ffmpeg"))
        .map(|e| e.path())
        .collect();
    pkgs.sort();
    pkgs.reverse();
    for pkg in pkgs {
        find_bins(&pkg, &exe, 4, &mut out);
    }
    out
}

fn find_bins(dir: &Path, exe: &str, depth: u32, out: &mut Vec<PathBuf>) {
    if dir.join(exe).is_file() {
        out.push(dir.to_path_buf());
    }
    if depth == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut subs: Vec<PathBuf> = rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect();
    subs.sort();
    subs.reverse();
    for s in subs {
        find_bins(&s, exe, depth - 1, out);
    }
}

/// Split a `;`-separated PATH value (quotes stripped, empties dropped).
pub fn split_path_list(s: &str) -> Vec<PathBuf> {
    s.split(';')
        .map(|p| p.trim().trim_matches('"').trim())
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Expand `%VAR%` references from the process environment; unknown ones are left as-is.
pub fn expand_env(s: &str) -> String {
    expand_with(s, |k| std::env::var(k).ok())
}

fn expand_with(s: &str, get: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let key = &after[..end];
                match get(key) {
                    Some(v) => out.push_str(&v),
                    None => {
                        out.push('%');
                        out.push_str(key);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Raw (unexpanded) `Path` values of HKCU\Environment and the machine environment.
#[cfg(windows)]
fn registry_paths() -> Vec<String> {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    fn read(root: HKEY, sub: &str) -> Option<String> {
        let sub = wide(sub);
        let val = wide("Path");
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut len: u32 = 0;
        // SAFETY: valid NUL-terminated strings; first call only queries the size.
        let rc = unsafe {
            RegGetValueW(root, sub.as_ptr(), val.as_ptr(), flags, std::ptr::null_mut(), std::ptr::null_mut(), &mut len)
        };
        if rc != 0 || len == 0 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `bytes` bytes.
        let rc = unsafe {
            RegGetValueW(root, sub.as_ptr(), val.as_ptr(), flags, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut bytes)
        };
        if rc != 0 {
            return None;
        }
        let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..n]))
    }
    [
        read(HKEY_CURRENT_USER, "Environment"),
        read(HKEY_LOCAL_MACHINE, r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment"),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(not(windows))]
fn registry_paths() -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("kinora-tools-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn search_takes_first_existing_dir() {
        let root = temp_dir("search");
        let (a, b, c) = (root.join("a"), root.join("b"), root.join("c"));
        for d in [&a, &b, &c] {
            std::fs::create_dir_all(d).unwrap();
        }
        let exe = exe_name("ffmpeg");
        std::fs::write(b.join(&exe), b"").unwrap();
        std::fs::write(c.join(&exe), b"").unwrap();
        let dirs = vec![root.join("missing"), a.clone(), b.clone(), c.clone()];
        assert_eq!(search(&exe, &dirs), Some(b.join(&exe)));
        assert_eq!(search(&exe, &[a.clone()]), None);
        // A directory named like the exe is not a hit.
        std::fs::create_dir_all(a.join(&exe)).unwrap();
        assert_eq!(search(&exe, &[a, c.clone()]), Some(c.join(&exe)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finds_winget_package_bin() {
        let root = temp_dir("winget");
        let exe = exe_name("ffmpeg");
        let bin = root.join("Gyan.FFmpeg_Microsoft.Winget.Source_8wekyb3d8bbwe").join("ffmpeg-7.1-full_build").join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(&exe), b"").unwrap();
        // Unrelated package with an ffmpeg.exe must be ignored.
        let other = root.join("Some.Other_abc").join("bin");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join(&exe), b"").unwrap();
        let dirs = package_bin_dirs(&root, "ffmpeg");
        assert_eq!(dirs, vec![bin.clone()]);
        assert_eq!(search(&exe, &dirs), Some(bin.join(&exe)));
        assert!(package_bin_dirs(&root.join("nope"), "ffmpeg").is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn expands_and_splits_path() {
        let get = |k: &str| (k == "LOCALAPPDATA").then(|| r"C:\Users\x\AppData\Local".to_string());
        assert_eq!(
            expand_with(r"%LOCALAPPDATA%\Microsoft\WinGet\Links;%NOPE%\bin;50%", get),
            r"C:\Users\x\AppData\Local\Microsoft\WinGet\Links;%NOPE%\bin;50%"
        );
        assert_eq!(
            split_path_list(r#"C:\a; "C:\b c" ;;C:\d;"#),
            vec![PathBuf::from(r"C:\a"), PathBuf::from(r"C:\b c"), PathBuf::from(r"C:\d")]
        );
        assert_eq!(dedup(vec![PathBuf::from(r"C:\A"), PathBuf::from(r"c:\a"), PathBuf::new()]), vec![PathBuf::from(r"C:\A")]);
    }

    #[test]
    fn exe_suffix() {
        if cfg!(windows) {
            assert_eq!(exe_name("ffmpeg"), "ffmpeg.exe");
            assert_eq!(exe_name("ffprobe.exe"), "ffprobe.exe");
        }
    }
}
