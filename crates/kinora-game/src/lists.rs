//! Pure name/path logic shared by detection, boost and profiles (no Win32, unit-tested).
//!
//! Paths are compared lower-case with `\` separators. Library roots carry a trailing `\`.

/// Lower-case file name of a path (`"C:\\Games\\X.exe"` → `"x.exe"`).
pub fn exe_name(path: &str) -> String {
    let p = path.rfind(['\\', '/']).map(|i| &path[i + 1..]).unwrap_or(path);
    p.to_lowercase()
}

/// Lower-case, `/` → `\`, trimmed.
pub fn norm_path(p: &str) -> String {
    p.trim().replace('/', "\\").to_lowercase()
}

/// Normalised folder path with a trailing `\`.
pub fn with_slash(p: &str) -> String {
    let mut s = norm_path(p);
    if !s.is_empty() && !s.ends_with('\\') {
        s.push('\\');
    }
    s
}

/// Does one user entry match the (lower-case) exe path? An entry with a `\` or `/` is a full
/// path or folder prefix; otherwise it is an exe name, with or without `.exe`.
pub fn entry_matches(entry: &str, exe_lower: &str) -> bool {
    let e = norm_path(entry);
    if e.is_empty() || exe_lower.is_empty() {
        return false;
    }
    if e.contains('\\') {
        if exe_lower == e {
            return true;
        }
        let folder = if e.ends_with('\\') { e } else { format!("{e}\\") };
        return exe_lower.starts_with(&folder);
    }
    let name = exe_name(exe_lower);
    name == e || name == format!("{e}.exe")
}

/// Does any entry of `list` match the exe path?
pub fn match_list<S: AsRef<str>>(list: &[S], exe_lower: &str) -> bool {
    list.iter().any(|e| entry_matches(e.as_ref(), exe_lower))
}

/// Specificity of a matching entry (full path > folder > name), used to pick the best profile.
pub fn match_rank(entry: &str, exe_lower: &str) -> Option<usize> {
    if !entry_matches(entry, exe_lower) {
        return None;
    }
    let e = norm_path(entry);
    Some(if e == exe_lower { 10_000 } else if e.contains('\\') { 1000 + e.len() } else { 1 })
}

// ---- protected processes ------------------------------------------------------------------------

/// Windows shell & core processes: never prioritised, closed, trimmed or treated as games.
const SYSTEM: &[&str] = &[
    "system", "registry", "smss.exe", "csrss.exe", "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe",
    "lsaiso.exe", "svchost.exe", "dwm.exe", "fontdrvhost.exe", "audiodg.exe", "explorer.exe", "sihost.exe",
    "ctfmon.exe", "textinputhost.exe", "startmenuexperiencehost.exe", "shellexperiencehost.exe", "searchhost.exe",
    "searchapp.exe", "memory compression", "secure system", "conhost.exe", "dllhost.exe", "runtimebroker.exe",
    "applicationframehost.exe", "lockapp.exe", "logonui.exe", "consent.exe", "taskmgr.exe", "spoolsv.exe",
    "wudfhost.exe", "msmpeng.exe", "securityhealthservice.exe", "kinora.exe",
];

/// Anti-cheat (prefixes). Never touched in any way.
const ANTI_CHEAT: &[&str] = &[
    "vgc", "vgtray", "vanguard", "easyanticheat", "eac_", "eaclauncher", "beservice", "battleye", "faceit", "esea",
    "eaanticheat", "anticheat", "xigncode", "nprotect", "gameguard", "ricochet", "punkbuster", "pnkbstr",
];

/// Game launchers / stores (prefixes). Never games, never closed or re-prioritised (closing
/// Steam/Riot Client can end the game).
const LAUNCHERS: &[&str] = &[
    "riot", "steam", "gameoverlayui", "epicgameslauncher", "epicwebhelper", "epiconlineservices", "battle.net",
    "blizzard", "origin", "eadesktop", "eabackground", "ealauncher", "ea app", "upc.exe", "ubisoftconnect", "uplay",
    "galaxyclient", "goggalaxy", "xboxapp", "gamingservices", "gamebar", "xboxgamebar", "rockstarlauncher",
    "socialclub", "playnite",
];

/// Overlays, voice chat, capture, GPU tools, audio and browsers (prefixes): never games, never
/// trimmed or auto-prioritised by Game Mode (a user profile / close list may name them).
const HELPERS: &[&str] = &[
    "obs", "streamlabs", "discord", "teamspeak", "ts3client", "mumble", "nvcontainer", "nvidia", "nvsphelper",
    "amdrs", "radeon", "rtss", "msiafterburner", "voicemeeter", "chrome", "msedge", "firefox", "brave", "opera",
    "vivaldi", "spotify", "nahimic", "rtkaud", "steelseries", "medal", "overwolf",
];

fn any_prefix(name: &str, list: &[&str]) -> bool {
    list.iter().any(|p| name.starts_with(p))
}

/// Core Windows process (exact names)?
pub fn is_system(name_lower: &str) -> bool {
    SYSTEM.contains(&name_lower)
}

/// Anti-cheat process?
pub fn is_anti_cheat(name_lower: &str) -> bool {
    any_prefix(name_lower, ANTI_CHEAT)
}

/// Launcher / store process?
pub fn is_launcher(name_lower: &str) -> bool {
    any_prefix(name_lower, LAUNCHERS)
}

/// Launchers, anti-cheat, overlays, voice, capture and browsers: never games, never touched by
/// Game Mode's automatic steps (priority, RAM trim). Port of C++ `isProtectedHelper`.
pub fn is_protected_helper(name_lower: &str) -> bool {
    is_anti_cheat(name_lower) || is_launcher(name_lower) || any_prefix(name_lower, HELPERS)
}

/// Never change this process at all (priority, close, trim), even when a user list names it:
/// Windows shell/core, anti-cheat and launchers.
pub fn never_touch(name_lower: &str) -> bool {
    name_lower.is_empty() || is_system(name_lower) || is_anti_cheat(name_lower) || is_launcher(name_lower)
}

/// Never trim this process's working set (Game Mode's optional RAM step).
pub fn never_trim(name_lower: &str) -> bool {
    never_touch(name_lower) || is_protected_helper(name_lower)
}

/// Apps that go full screen but are not games (shell, browsers, players, work apps).
const NON_GAMES: &[&str] = &[
    "explorer.exe", "applicationframehost.exe", "lockapp.exe", "searchhost.exe", "searchapp.exe",
    "startmenuexperiencehost.exe", "shellexperiencehost.exe", "textinputhost.exe", "systemsettings.exe", "taskmgr.exe",
    "dwm.exe", "logonui.exe", "consent.exe", "screenclippinghost.exe", "snippingtool.exe",
    "iexplore.exe", "arc.exe", "waterfox.exe", "librewolf.exe", "thorium.exe", "chromium.exe", "msedgewebview2.exe", "zen.exe",
    "vlc.exe", "mpc-hc.exe", "mpc-hc64.exe", "mpc-be.exe", "mpc-be64.exe", "potplayer.exe", "potplayer64.exe",
    "potplayermini.exe", "potplayermini64.exe", "wmplayer.exe", "video.ui.exe", "microsoft.media.player.exe", "mpv.exe",
    "kodi.exe", "plex.exe", "netflix.exe", "smplayer.exe", "gom.exe", "kmplayer.exe", "stremio.exe", "photos.exe",
    "microsoft.photos.exe", "powerpnt.exe", "mstsc.exe", "msrdc.exe", "vmconnect.exe", "vmware.exe", "vmware-vmx.exe",
    "virtualbox.exe", "virtualboxvm.exe", "code.exe", "cursor.exe", "windowsterminal.exe", "devenv.exe", "zoom.exe",
    "teams.exe", "ms-teams.exe", "kinora.exe", "fluidwinplus.exe",
];

/// Is this exe never a game (by name)?
pub fn is_non_game(exe_lower: &str) -> bool {
    let n = exe_name(exe_lower);
    NON_GAMES.contains(&n.as_str()) || is_system(&n) || is_protected_helper(&n)
}

// ---- game libraries -------------------------------------------------------------------------------

/// Is the exe inside a known game library root (and not a helper / installer / redist)?
pub fn in_library<S: AsRef<str>>(exe_lower: &str, roots: &[S]) -> bool {
    let n = exe_name(exe_lower);
    if is_protected_helper(&n) || is_system(&n) {
        return false; // e.g. Riot Client lives next to VALORANT
    }
    const JUNK: &[&str] = &["crash", "redist", "unins", "setup", "install", "dxsetup", "vcredist", "prereq", "report"];
    if JUNK.iter().any(|j| n.contains(j)) {
        return false;
    }
    if ["\\steamworks shared\\", "\\_commonredist\\", "\\redist\\", "\\__installer\\"].iter().any(|p| exe_lower.contains(p)) {
        return false;
    }
    roots.iter().any(|r| {
        let r = r.as_ref();
        !r.is_empty() && exe_lower.len() > r.len() && exe_lower.starts_with(r)
    })
}

/// The game's install folder: library root + first sub-folder, or the exe's own folder.
pub fn install_root<S: AsRef<str>>(exe_lower: &str, roots: &[S]) -> String {
    for r in roots {
        let r = r.as_ref();
        if !r.is_empty() && exe_lower.len() > r.len() && exe_lower.starts_with(r) {
            if let Some(next) = exe_lower[r.len()..].find('\\') {
                return exe_lower[..r.len() + next + 1].to_owned();
            }
        }
    }
    match exe_lower.rfind('\\') {
        Some(p) => exe_lower[..=p].to_owned(),
        None => exe_lower.to_owned(),
    }
}

/// Which library a root belongs to, for display ("Steam", "Epic Games", …).
pub fn library_kind(root_lower: &str) -> &'static str {
    let r = root_lower;
    if r.contains("steamapps") || r.contains("steamlibrary") {
        "Steam"
    } else if r.contains("epic") {
        "Epic Games"
    } else if r.contains("xboxgames") || r.contains("modifiablewindowsapps") {
        "Xbox / Game Pass"
    } else if r.contains("gog") {
        "GOG"
    } else if r.contains("ubisoft") {
        "Ubisoft"
    } else if r.contains("ea games") || r.contains("\\ea\\") {
        "EA"
    } else if r.contains("riot") {
        "Riot"
    } else {
        "Games folder"
    }
}

/// Every quoted value that follows `"key"` in a VDF / JSON text (crude but robust): only
/// whitespace or `:` may sit between key and value; `\x` escapes are unescaped.
pub fn quoted_values_after(text: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(off) = text[i..].find(key) {
        i += off + key.len();
        let Some(a_off) = text[i..].find('"') else { break };
        let a = i + a_off;
        if !text[i..a].chars().all(|c| c.is_whitespace() || c == ':') {
            continue;
        }
        let mut v = String::new();
        let mut end = text.len();
        let mut it = text[a + 1..].char_indices();
        while let Some((j, c)) = it.next() {
            match c {
                '"' => {
                    end = a + 1 + j + 1;
                    break;
                }
                '\\' => {
                    if let Some((_, n)) = it.next() {
                        v.push(n);
                    }
                }
                _ => v.push(c),
            }
        }
        out.push(v);
        i = end;
    }
    out
}

/// Normalise an exe list entry for "close apps": lower-case file name with `.exe`.
pub fn close_name(entry: &str) -> Option<String> {
    let mut e = exe_name(entry.trim());
    if e.is_empty() {
        return None;
    }
    if !e.ends_with(".exe") {
        e.push_str(".exe");
    }
    Some(e)
}

/// `"512 MB"` / `"1.4 GB"`.
pub fn fmt_mb(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_lists() {
        assert_eq!(exe_name("C:\\Games\\Foo\\Game.EXE"), "game.exe");
        assert_eq!(exe_name("game.exe"), "game.exe");
        assert_eq!(exe_name("c:/x/y.exe"), "y.exe");
        let exe = "c:\\games\\foo\\bin\\game.exe";
        assert!(entry_matches("game.exe", exe));
        assert!(entry_matches("Game", exe));
        assert!(entry_matches("C:\\Games\\Foo", exe));
        assert!(entry_matches("c:/games/foo/", exe));
        assert!(entry_matches("C:\\Games\\Foo\\bin\\game.exe", exe));
        assert!(!entry_matches("C:\\Games\\Fo", exe)); // not a folder boundary
        assert!(!entry_matches("other.exe", exe));
        assert!(!entry_matches("  ", exe));
        assert!(match_list(&["x.exe", " GAME.exe "], exe));
        assert!(!match_list::<&str>(&[], exe));
        assert!(match_rank("c:\\games\\foo\\bin\\game.exe", exe).unwrap() > match_rank("c:\\games", exe).unwrap());
        assert!(match_rank("c:\\games", exe).unwrap() > match_rank("game.exe", exe).unwrap());
        assert_eq!(match_rank("nope.exe", exe), None);
    }

    #[test]
    fn protected_processes() {
        for n in ["vgc.exe", "vgtray.exe", "easyanticheat_eos.exe", "beservice.exe", "faceit.exe"] {
            assert!(is_anti_cheat(n) && never_touch(n) && is_protected_helper(n), "{n}");
        }
        for n in ["riotclientservices.exe", "steam.exe", "steamwebhelper.exe", "epicgameslauncher.exe", "battle.net.exe"] {
            assert!(is_launcher(n) && never_touch(n), "{n}");
        }
        for n in ["dwm.exe", "explorer.exe", "csrss.exe", "audiodg.exe", "kinora.exe"] {
            assert!(never_touch(n) && never_trim(n), "{n}");
        }
        // helpers: protected from automatic steps, but a user list may still close them
        assert!(is_protected_helper("discord.exe") && !never_touch("discord.exe") && never_trim("discord.exe"));
        assert!(is_protected_helper("chrome.exe") && !never_touch("chrome.exe"));
        assert!(!is_protected_helper("valorant-win64-shipping.exe"));
        assert!(!never_touch("onedrive.exe"));
        assert!(never_touch(""));
    }

    #[test]
    fn non_games() {
        assert!(is_non_game("c:\\program files\\google\\chrome\\application\\chrome.exe"));
        assert!(is_non_game("c:\\windows\\explorer.exe"));
        assert!(is_non_game("c:\\x\\vlc.exe"));
        assert!(!is_non_game("c:\\games\\x\\game.exe"));
    }

    #[test]
    fn library_matching() {
        let roots = vec![
            with_slash("D:\\SteamLibrary\\steamapps\\common"),
            with_slash("C:/Riot Games"),
            with_slash("C:\\XboxGames"),
        ];
        assert_eq!(roots[1], "c:\\riot games\\");
        assert!(in_library("d:\\steamlibrary\\steamapps\\common\\cs2\\game\\bin\\win64\\cs2.exe", &roots));
        assert!(in_library("c:\\riot games\\valorant\\live\\shootergame\\binaries\\win64\\valorant-win64-shipping.exe", &roots));
        // the Riot Client sits in the same root but is a launcher
        assert!(!in_library("c:\\riot games\\riot client\\riotclientservices.exe", &roots));
        assert!(!in_library("d:\\steamlibrary\\steamapps\\common\\steamworks shared\\_commonredist\\x.exe", &roots));
        assert!(!in_library("d:\\steamlibrary\\steamapps\\common\\foo\\unins000.exe", &roots));
        assert!(!in_library("d:\\steamlibrary\\steamapps\\common\\foo\\crashreporter.exe", &roots));
        assert!(!in_library("c:\\program files\\foo\\foo.exe", &roots));
        assert!(!in_library("c:\\riot games\\", &roots));
        assert_eq!(
            install_root("d:\\steamlibrary\\steamapps\\common\\cs2\\game\\bin\\cs2.exe", &roots),
            "d:\\steamlibrary\\steamapps\\common\\cs2\\"
        );
        assert_eq!(install_root("c:\\tools\\x\\y.exe", &roots), "c:\\tools\\x\\");
        assert_eq!(library_kind(&roots[0]), "Steam");
        assert_eq!(library_kind(&roots[2]), "Xbox / Game Pass");
    }

    #[test]
    fn vdf_parsing() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t}\n\t\"1\" { \"path\" \"D:\\\\SteamLibrary\" \"label\" \"\" }\n}";
        assert_eq!(quoted_values_after(vdf, "\"path\""), vec!["C:\\Program Files (x86)\\Steam", "D:\\SteamLibrary"]);
        let json = "{ \"InstallLocation\": \"E:\\\\Epic\\\\Fortnite\", \"x\": 1 }";
        assert_eq!(quoted_values_after(json, "\"InstallLocation\""), vec!["E:\\Epic\\Fortnite"]);
        assert!(quoted_values_after("\"path\" x \"no\"", "\"path\"").is_empty());
    }

    #[test]
    fn close_names_and_sizes() {
        assert_eq!(close_name(" OneDrive "), Some("onedrive.exe".into()));
        assert_eq!(close_name("C:\\x\\Teams.exe"), Some("teams.exe".into()));
        assert_eq!(close_name(""), None);
        assert_eq!(fmt_mb(512 * 1024 * 1024), "512 MB");
        assert_eq!(fmt_mb(3 * 1024 * 1024 * 1024 / 2), "1.5 GB");
    }
}
