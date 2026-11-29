//! Hotkeys on macOS (and other non-Windows targets): the same [`Combo`] type and settings
//! format as Windows (`"Win+Shift+S"`, where Win maps to Cmd), so settings pages and stored
//! values work unchanged. The global keyboard hook is Windows-only: [`bind`] records nothing
//! and [`capture`] never reports a combo. Kinora's recording shortcuts on macOS come from the
//! capture crate's Carbon hotkeys instead.

use std::fmt;

const K_F1: u32 = 0x70;

/// A key combination.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Combo {
    /// Win held.
    pub win: bool,
    /// Ctrl held.
    pub ctrl: bool,
    /// Alt held.
    pub alt: bool,
    /// Shift held.
    pub shift: bool,
    /// Main key (virtual-key code). 0 together with `win` = "tap Win alone".
    pub vk: u32,
}

impl Combo {
    /// Parse `"Win+Shift+S"` (case-insensitive). Unknown parts are ignored; `""` → invalid.
    pub fn parse(s: &str) -> Combo {
        let mut c = Combo::default();
        let chars: Vec<char> = s.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            // Search for '+' from i+1 so a leading "+" can itself be a key.
            let e = (i + 1..chars.len()).find(|&k| chars[k] == '+').unwrap_or(chars.len());
            let part: String = chars[i..e].iter().collect::<String>().trim().to_lowercase();
            i = e + 1;
            match part.as_str() {
                "win" => c.win = true,
                "ctrl" | "control" => c.ctrl = true,
                "alt" => c.alt = true,
                "shift" => c.shift = true,
                _ => {
                    if let Some((_, vk)) = KEY_NAMES.iter().find(|(n, _)| n.to_lowercase() == part) {
                        c.vk = *vk;
                    } else if part.chars().count() == 1 && part.chars().all(|ch| ch.is_ascii_alphanumeric()) {
                        c.vk = part.to_ascii_uppercase().as_bytes()[0] as u32;
                    } else if let Some(n) = part.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=24).contains(n)) {
                        c.vk = K_F1 + n - 1;
                    } else if let Some(h) = part.strip_prefix("0x") {
                        c.vk = u32::from_str_radix(h, 16).unwrap_or(0);
                    }
                }
            }
        }
        c
    }
    /// Does this combo do anything?
    pub fn valid(&self) -> bool {
        self.vk != 0 || self.win
    }
    /// Is this "tap Win alone"?
    pub fn is_win_tap(&self) -> bool {
        self.win && self.vk == 0 && !self.ctrl && !self.alt && !self.shift
    }
}

impl fmt::Display for Combo {
    /// `Win+Ctrl+Alt+Shift+Key` (the format stored in settings).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        if self.win {
            parts.push("Win".into());
        }
        if self.ctrl {
            parts.push("Ctrl".into());
        }
        if self.alt {
            parts.push("Alt".into());
        }
        if self.shift {
            parts.push("Shift".into());
        }
        if self.vk != 0 {
            parts.push(key_name(self.vk));
        }
        f.write_str(&parts.join("+"))
    }
}

impl std::str::FromStr for Combo {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Combo::parse(s))
    }
}

const KEY_NAMES: &[(&str, u32)] = &[
    ("Space", 0x20), ("Tab", 0x09), ("Enter", 0x0D), ("Esc", 0x1B), ("Backspace", 0x08),
    ("Delete", 0x2E), ("Insert", 0x2D), ("Home", 0x24), ("End", 0x23), ("PageUp", 0x21),
    ("PageDown", 0x22), ("Left", 0x25), ("Right", 0x27), ("Up", 0x26), ("Down", 0x28),
    ("PrintScreen", 0x2C), ("Pause", 0x13), ("`", 0xC0), ("-", 0xBD), ("=", 0xBB),
    ("[", 0xDB), ("]", 0xDD), (";", 0xBA), ("'", 0xDE), (",", 0xBC), (".", 0xBE),
    ("/", 0xBF), ("\\", 0xDC),
];

/// Display name of a virtual key (`"Space"`, `"A"`, `"F5"`, `"0x5D"`).
pub fn key_name(vk: u32) -> String {
    if let Some((n, _)) = KEY_NAMES.iter().find(|(_, v)| *v == vk) {
        return (*n).to_owned();
    }
    if (b'A' as u32..=b'Z' as u32).contains(&vk) || (b'0' as u32..=b'9' as u32).contains(&vk) {
        return char::from(vk as u8).to_string();
    }
    if (K_F1..K_F1 + 24).contains(&vk) {
        return format!("F{}", vk - K_F1 + 1);
    }
    format!("0x{vk:02X}")
}

/// Id of a binding or raw listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyId(pub u64);

/// Is this virtual key held down? (Not tracked on this platform.)
pub fn is_down(_vk: u32) -> bool {
    false
}

/// Bind the combo stored at `settings_key` (default `def`). Not active on this platform.
pub fn bind(_settings_key: &str, _def: &str, _f: impl Fn() + 'static) -> HotkeyId {
    HotkeyId(0)
}

/// Remove a binding.
pub fn unbind(_id: HotkeyId) {}

/// Re-read every bound combo from settings.
pub fn reload() {}

/// Record the next combo the user presses (Settings → hotkey field). Not available here.
pub fn capture(_on_combo: impl FnMut(Combo) + Send + 'static) {}

/// Stop a [`capture`].
pub fn end_capture() {}
