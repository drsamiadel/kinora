//! Processes Kinora never ends, suspends or re-prioritises (copy of the idea behind
//! `kinora-game`'s protected lists, kept here so this crate does not depend on it): Windows core
//! processes, anti-cheat (Riot Vanguard, EasyAntiCheat, BattlEye, …), game launchers and Kinora.

/// Windows core processes (exact, lower-case names): ending one crashes or logs off Windows.
const CRITICAL: &[&str] = &[
    "system", "system idle process", "idle", "registry", "memory compression", "secure system", "smss.exe", "csrss.exe",
    "wininit.exe", "winlogon.exe", "services.exe", "lsass.exe", "lsaiso.exe", "dwm.exe", "fontdrvhost.exe", "svchost.exe",
    "msmpeng.exe", "nissrv.exe", "mpdefendercoreservice.exe", "securityhealthservice.exe", "sgrmbroker.exe", "audiodg.exe",
];

/// Anti-cheat (prefixes). Touching them can get the player flagged or end the game.
const ANTI_CHEAT: &[&str] = &[
    "vgc", "vgtray", "vgk", "vanguard", "easyanticheat", "eac_", "eaclauncher", "beservice", "bedaisy", "battleye", "faceit",
    "esea", "eaanticheat", "anticheat", "xigncode", "nprotect", "gameguard", "ricochet", "punkbuster", "pnkbstr",
];

/// Game launchers / stores (prefixes): ending them can end the game.
const LAUNCHERS: &[&str] = &[
    "riot", "steam", "gameoverlayui", "epicgameslauncher", "epicwebhelper", "epiconlineservices", "battle.net", "blizzard",
    "origin", "eadesktop", "eabackground", "ealauncher", "upc.exe", "ubisoftconnect", "uplay", "galaxyclient", "goggalaxy",
    "gamingservices", "rockstarlauncher", "socialclub",
];

/// Why a process is locked (English, translate when showing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// Windows needs it.
    Critical,
    /// Anti-cheat.
    AntiCheat,
    /// Game launcher.
    Launcher,
    /// Kinora itself.
    Kinora,
}

impl Lock {
    /// Plain-language reason (English source string).
    pub fn reason(self) -> &'static str {
        match self {
            Lock::Critical => "Windows needs this process to run",
            Lock::AntiCheat => "Anti-cheat: touching it can get you flagged or end your game",
            Lock::Launcher => "Game launcher: closing it can end your game",
            Lock::Kinora => "This is Kinora",
        }
    }
}

/// Is this process locked? `name` is the exe file name (any case); `pid` 0 and 4 are always
/// locked (Idle / System).
pub fn lock_for(name: &str, pid: u32) -> Option<Lock> {
    if pid == 0 || pid == 4 {
        return Some(Lock::Critical);
    }
    let n = name.to_lowercase();
    if n.is_empty() || CRITICAL.contains(&n.as_str()) {
        return Some(Lock::Critical);
    }
    if ANTI_CHEAT.iter().any(|p| n.starts_with(p)) {
        return Some(Lock::AntiCheat);
    }
    if LAUNCHERS.iter().any(|p| n.starts_with(p)) {
        return Some(Lock::Launcher);
    }
    if n == "kinora.exe" || pid == std::process::id() {
        return Some(Lock::Kinora);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn critical_and_anti_cheat_are_locked() {
        for n in ["csrss.exe", "wininit.exe", "smss.exe", "lsass.exe", "services.exe", "dwm.exe", "System", "Registry", "MsMpEng.exe"] {
            assert_eq!(lock_for(n, 100), Some(Lock::Critical), "{n}");
        }
        for n in ["vgc.exe", "vgtray.exe", "EasyAntiCheat_EOS.exe", "BEService.exe"] {
            assert_eq!(lock_for(n, 100), Some(Lock::AntiCheat), "{n}");
        }
        for n in ["RiotClientServices.exe", "Riot Client.exe", "steam.exe"] {
            assert_eq!(lock_for(n, 100), Some(Lock::Launcher), "{n}");
        }
        assert_eq!(lock_for("anything.exe", 0), Some(Lock::Critical));
        assert_eq!(lock_for("kinora.exe", 100), Some(Lock::Kinora));
        assert_eq!(lock_for("chrome.exe", 100), None);
        assert_eq!(lock_for("notepad.exe", 100), None);
    }
}
