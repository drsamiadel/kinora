//! Game detection: known game libraries (Steam, Epic, GOG, Ubisoft, Xbox / Game Pass, EA, Riot,
//! "Games" folders), the user's lists and full-screen heuristics.

use parking_lot::RwLock;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetFileAttributesW, GetFileVersionInfoSizeW, GetFileVersionInfoW, GetLogicalDrives, VerQueryValueW,
    FILE_ATTRIBUTE_DIRECTORY, INVALID_FILE_ATTRIBUTES,
};
use windows::Win32::System::Registry::{RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, GWL_STYLE,
    WS_CAPTION,
};

use kinora_shell_core::{settings, shell, util};

use crate::lists;

/// Why a window counts as a game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Not a game.
    None,
    /// Inside a known game library.
    Library,
    /// In the user's "extra games" list.
    User,
    /// Windows reports an exclusive Direct3D full-screen app.
    D3D,
    /// Borderless window covering its monitor.
    Fullscreen,
    /// Started with the hotkey.
    Manual,
}

impl Why {
    /// English label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            Why::None => "",
            Why::Library => "Game library",
            Why::User => "Your games list",
            Why::D3D => "Exclusive full screen",
            Why::Fullscreen => "Full-screen app",
            Why::Manual => "Started with the shortcut",
        }
    }
}

static ROOTS: RwLock<Vec<String>> = RwLock::new(Vec::new());

/// Library roots found by the last [`refresh_libraries`] (lower-case, trailing `\`).
pub fn roots() -> Vec<String> {
    ROOTS.read().clone()
}

fn is_dir(p: &str) -> bool {
    let w = util::wide(p);
    let a = unsafe { GetFileAttributesW(PCWSTR(w.as_ptr())) };
    a != INVALID_FILE_ATTRIBUTES && a & FILE_ATTRIBUTE_DIRECTORY.0 != 0
}

fn reg_str(root: HKEY, key: &str, name: &str) -> String {
    util::reg_string(root, key, name).unwrap_or_default()
}

fn fixed_drives() -> Vec<String> {
    let mask = unsafe { GetLogicalDrives() };
    (2..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| format!("{}:\\", (b'A' + i as u8) as char))
        .filter(|root| unsafe { GetDriveTypeW(PCWSTR(util::wide(root).as_ptr())) } == 3) // DRIVE_FIXED
        .collect()
}

fn read(p: &str) -> String {
    util::read_text(std::path::Path::new(p)).unwrap_or_default()
}

/// Re-read every game library folder. Blocking (registry + a few small files): call from a
/// worker thread ([`refresh_libraries_async`]).
pub fn refresh_libraries() {
    let mut roots: Vec<String> = Vec::new();
    let mut add = |p: &str| {
        if !p.trim().is_empty() && is_dir(p) {
            roots.push(lists::with_slash(p));
        }
    };
    // Steam: main install + every library in libraryfolders.vdf
    let mut steam = reg_str(HKEY_CURRENT_USER, r"Software\Valve\Steam", "SteamPath");
    if steam.is_empty() {
        steam = reg_str(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath");
    }
    if !steam.is_empty() {
        let s = lists::with_slash(&steam);
        add(&format!("{s}steamapps\\common"));
        for f in ["steamapps\\libraryfolders.vdf", "config\\libraryfolders.vdf"] {
            for p in lists::quoted_values_after(&read(&format!("{s}{f}")), "\"path\"") {
                add(&format!("{}steamapps\\common", lists::with_slash(&p)));
            }
        }
    }
    // Epic Games manifests
    let pd = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    if let Ok(dir) = std::fs::read_dir(format!("{pd}\\Epic\\EpicGamesLauncher\\Data\\Manifests")) {
        for e in dir.flatten() {
            if e.path().extension().map(|x| x.eq_ignore_ascii_case("item")).unwrap_or(false) {
                for p in lists::quoted_values_after(&read(&e.path().to_string_lossy()), "\"InstallLocation\"") {
                    add(&p);
                }
            }
        }
    }
    // GOG Galaxy
    unsafe {
        let mut k = HKEY::default();
        let key = util::wide(r"SOFTWARE\WOW6432Node\GOG.com\Games");
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr()), None, KEY_READ, &mut k).is_ok() {
            for i in 0..512u32 {
                let mut name = [0u16; 256];
                let mut n = name.len() as u32;
                if RegEnumKeyExW(k, i, Some(windows::core::PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                    break;
                }
                let sub = util::from_wide(&name);
                add(&reg_str(k, &sub, "path"));
            }
            let _ = RegCloseKey(k);
        }
    }
    // Ubisoft Connect
    let ubi = reg_str(HKEY_LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Ubisoft\Launcher", "InstallDir");
    if !ubi.is_empty() {
        add(&format!("{}games", lists::with_slash(&ubi)));
    }
    // Xbox / Game Pass, EA, Riot and generic "Games" folders on every fixed drive
    for d in fixed_drives() {
        for sub in [
            "XboxGames",
            "Riot Games",
            "Games",
            "Program Files\\EA Games",
            "Program Files\\Epic Games",
            "Program Files\\ModifiableWindowsApps",
            "Program Files (x86)\\Steam\\steamapps\\common",
            "SteamLibrary\\steamapps\\common",
            "Program Files (x86)\\GOG Galaxy\\Games",
            "Program Files (x86)\\Ubisoft\\Ubisoft Game Launcher\\games",
        ] {
            add(&format!("{d}{sub}"));
        }
    }
    roots.sort();
    roots.dedup();
    *ROOTS.write() = roots;
    crate::api::bump();
}

/// [`refresh_libraries`] on a background-mode thread.
pub fn refresh_libraries_async() {
    let _ = std::thread::Builder::new().name("kinora-game-libs".into()).spawn(|| {
        crate::boost::background_thread(true);
        refresh_libraries();
    });
}

/// Is the exe in the user's "never a game" list?
pub fn is_excluded(exe_lower: &str) -> bool {
    lists::match_list(&settings::get_list("game.exclude"), exe_lower)
}

/// Is the exe in the user's "extra games" list?
pub fn is_user_game(exe_lower: &str) -> bool {
    lists::match_list(&settings::get_list("game.list"), exe_lower)
}

/// Inside a known library (and not a helper)?
pub fn in_library(exe_lower: &str) -> bool {
    lists::in_library(exe_lower, &ROOTS.read())
}

/// The game's install folder.
pub fn install_root(exe_lower: &str) -> String {
    lists::install_root(exe_lower, &ROOTS.read())
}

/// Process id of a window.
pub fn pid_of(h: HWND) -> u32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Borderless window covering its whole monitor (not a normal maximised window)?
pub fn covers_monitor(h: HWND) -> bool {
    unsafe {
        if h.0.is_null() || !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return false;
        }
        let st = GetWindowLongW(h, GWL_STYLE) as u32;
        if st & WS_CAPTION.0 == WS_CAPTION.0 {
            return false;
        }
        let cls = util::class_name(h);
        if cls == "WorkerW" || cls == "Progman" || cls == "Shell_TrayWnd" {
            return false;
        }
        let m = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut mi).as_bool() {
            return false;
        }
        let mut r = RECT::default();
        if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut RECT as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            let _ = GetWindowRect(h, &mut r);
        }
        let mr = mi.rcMonitor;
        r.left <= mr.left && r.top <= mr.top && r.right >= mr.right && r.bottom >= mr.bottom
    }
}

/// Windows says an exclusive Direct3D full-screen app is in front.
pub fn d3d_fullscreen() -> bool {
    unsafe { SHQueryUserNotificationState() }.map(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN).unwrap_or(false)
}

/// Classify a window of process `pid` running `exe_lower`.
pub fn classify(h: HWND, pid: u32, exe_lower: &str) -> Why {
    if exe_lower.is_empty() || pid == std::process::id() {
        return Why::None;
    }
    if is_excluded(exe_lower) {
        return Why::None;
    }
    if is_user_game(exe_lower) {
        return Why::User;
    }
    if lists::is_non_game(exe_lower) {
        return Why::None;
    }
    if in_library(exe_lower) {
        return Why::Library;
    }
    if unsafe { GetForegroundWindow() } == h && d3d_fullscreen() {
        return Why::D3D;
    }
    // App shells (Electron/CEF/Chromium apps like Claude, Discord, Spotify, VS Code) and Store
    // apps go full screen for videos all the time: never a game from the "covers the screen" rule.
    if is_app_shell(exe_lower) {
        return Why::None;
    }
    if settings::get_bool("game.detectFullscreen", true) && covers_monitor(h) {
        return Why::Fullscreen;
    }
    Why::None
}

/// Is this exe a web-view based app (Electron, CEF, Chromium) or a Store app outside the Xbox
/// games folders? Decided from the files next to the exe (cached per exe), not from its name.
pub fn is_app_shell(exe_lower: &str) -> bool {
    static CACHE: RwLock<Option<std::collections::HashMap<String, bool>>> = RwLock::new(None);
    if let Some(v) = CACHE.read().as_ref().and_then(|m| m.get(exe_lower).copied()) {
        return v;
    }
    let v = app_shell_uncached(exe_lower);
    CACHE.write().get_or_insert_with(Default::default).insert(exe_lower.to_owned(), v);
    v
}

fn app_shell_uncached(exe_lower: &str) -> bool {
    let p = exe_lower.replace('/', "\\");
    if p.contains("\\windowsapps\\") && !p.contains("\\xboxgames\\") && !p.contains("\\modifiablewindowsapps\\") {
        return true;
    }
    let Some(dir) = std::path::Path::new(&p).parent() else { return false };
    const MARKERS: &[&str] = &[
        "resources\\app.asar",
        "resources\\app",
        "chrome_100_percent.pak",
        "resources.pak",
        "libcef.dll",
        "v8_context_snapshot.bin",
        "snapshot_blob.bin",
        "msedge_elf.dll",
        "electron.exe",
    ];
    MARKERS.iter().any(|m| dir.join(m).exists())
}

fn version_string(exe: &str) -> Option<String> {
    unsafe {
        let w = util::wide(exe);
        let sz = GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None);
        if sz == 0 {
            return None;
        }
        let mut buf = vec![0u8; sz as usize];
        GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, sz, buf.as_mut_ptr() as *mut _).ok()?;
        let mut lc: *mut u16 = std::ptr::null_mut();
        let mut n = 0u32;
        let q = util::wide("\\VarFileInfo\\Translation");
        if !VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut lc as *mut *mut u16 as *mut _, &mut n).as_bool() || n < 4 || lc.is_null() {
            return None;
        }
        let (lang, cp) = (*lc, *lc.add(1));
        for key in ["ProductName", "FileDescription"] {
            let q = util::wide(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\{key}"));
            let mut v: *mut u16 = std::ptr::null_mut();
            let mut len = 0u32;
            if VerQueryValueW(buf.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut v as *mut *mut u16 as *mut _, &mut len).as_bool() && !v.is_null() && len > 1 {
                let s = util::from_pwstr(v).trim().to_owned();
                if !s.is_empty() {
                    return Some(s);
                }
            }
        }
        None
    }
}

/// Human name of the app: Start-menu name, else the exe's version info, else the file name.
pub fn friendly_name(h: Option<HWND>, exe_path: &str) -> String {
    let mut name = String::new();
    if let Some(h) = h {
        if kinora_shell_core::runtime::is_shell_thread() {
            if let Some(w) = shell::find(h) {
                name = shell::display_name_for(&w.app_id);
            }
        }
    }
    if name.is_empty() && !exe_path.is_empty() {
        name = shell::display_name_for(&util::lower(exe_path));
    }
    if name.is_empty() || name.to_lowercase().contains(".exe") {
        if let Some(v) = version_string(exe_path) {
            name = v;
        }
    }
    if name.is_empty() || name.to_lowercase().ends_with(".exe") {
        let n = exe_path.rsplit(['\\', '/']).next().unwrap_or(exe_path);
        name = n.strip_suffix(".exe").or_else(|| n.strip_suffix(".EXE")).unwrap_or(n).to_owned();
    }
    if name.chars().count() > 48 {
        name = name.chars().take(47).collect::<String>() + "…";
    }
    name
}

#[cfg(test)]
mod app_shell_tests {
    use super::*;

    #[test]
    fn electron_and_store_apps_are_not_games() {
        let dir = std::env::temp_dir().join("kinora-appshell-test");
        let _ = std::fs::create_dir_all(dir.join("resources"));
        std::fs::write(dir.join("resources").join("app.asar"), b"x").unwrap();
        let exe = dir.join("someapp.exe").to_string_lossy().to_lowercase();
        assert!(app_shell_uncached(&exe));
        assert!(app_shell_uncached(r"c:\program files\windowsapps\claude_6.2_x64__abc\app\claude.exe"));
        assert!(!app_shell_uncached(r"c:\xboxgames\forza\content\forza.exe"));
        assert!(!app_shell_uncached(r"i:\last games\riot games\valorant\live\shootergame\binaries\win64\valorant-win64-shipping.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
