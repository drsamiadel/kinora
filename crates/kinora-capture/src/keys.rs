//! Which key presses a recording keeps: keyboard **shortcuts only**, never typing.
//!
//! Kept: a key pressed with Ctrl, Alt or Win held ("Ctrl + Shift + S", "Alt + Tab"); F-keys
//! alone or with Shift ("F5", "Shift + F10"); Esc / Enter / Tab / arrows / navigation keys
//! with Shift ("Shift + Tab"). Dropped: every letter, digit, symbol, space and backspace
//! without Ctrl / Alt / Win (Shift is typing too), AltGr combinations (AltGr types characters
//! such as `@` on Turkish and German layouts), numpad digits (Alt codes type characters),
//! auto-repeat of a held key, and the modifier keys themselves.
//!
//! Platform independent (virtual-key codes are Windows' VK_* values) so it is unit tested.

use std::collections::HashSet;

/// Name shown on the keycap of a virtual key, `None` for keys never shown.
pub fn vk_name(vk: u32) -> Option<String> {
    Some(match vk {
        0x30..=0x39 | 0x41..=0x5A => char::from_u32(vk)?.to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x1B => "Esc".into(),
        0x20 => "Space".into(),
        0x21 => "PgUp".into(),
        0x22 => "PgDn".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "←".into(),
        0x26 => "↑".into(),
        0x27 => "→".into(),
        0x28 => "↓".into(),
        0x2C => "PrtSc".into(),
        0x2D => "Ins".into(),
        0x2E => "Del".into(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        _ => return None,
    })
}

fn is_fkey(vk: u32) -> bool {
    (0x70..=0x87).contains(&vk)
}

/// Keys that never type a character: shown with Shift alone too.
fn is_nav(vk: u32) -> bool {
    matches!(vk, 0x09 | 0x0D | 0x1B | 0x21..=0x28 | 0x2D | 0x2E)
}

/// Modifier state, left and right separately (AltGr = right Alt).
#[derive(Debug, Default, Clone, Copy)]
pub struct Mods {
    pub lctrl: bool,
    pub rctrl: bool,
    pub lshift: bool,
    pub rshift: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub lwin: bool,
    pub rwin: bool,
}

impl Mods {
    /// Track a modifier key; false when `vk` is not a modifier.
    pub fn set(&mut self, vk: u32, down: bool) -> bool {
        match vk {
            0x11 | 0xA2 => self.lctrl = down,
            0xA3 => self.rctrl = down,
            0x10 | 0xA0 => self.lshift = down,
            0xA1 => self.rshift = down,
            0x12 | 0xA4 => self.lalt = down,
            0xA5 => self.ralt = down,
            0x5B => self.lwin = down,
            0x5C => self.rwin = down,
            _ => return false,
        }
        true
    }
    pub fn ctrl(&self) -> bool {
        self.lctrl || self.rctrl
    }
    pub fn shift(&self) -> bool {
        self.lshift || self.rshift
    }
    pub fn alt(&self) -> bool {
        self.lalt || self.ralt
    }
    pub fn win(&self) -> bool {
        self.lwin || self.rwin
    }
    /// "Ctrl + Win + Alt + Shift + key" with only the held modifiers.
    pub fn label(&self, key: &str) -> String {
        let mut parts: Vec<&str> = vec![];
        if self.ctrl() {
            parts.push("Ctrl");
        }
        if self.win() {
            parts.push("Win");
        }
        if self.alt() {
            parts.push("Alt");
        }
        if self.shift() {
            parts.push("Shift");
        }
        parts.push(key);
        parts.join(" + ")
    }
}

/// The label to record for a key press with `m` held, or `None` when the press may be typing.
pub fn shortcut_label(m: &Mods, vk: u32) -> Option<String> {
    let name = vk_name(vk)?;
    // AltGr (reported as LCtrl + RAlt) types characters: never record it.
    if m.ralt && !m.win() {
        return None;
    }
    if m.ctrl() || m.alt() || m.win() {
        return Some(m.label(&name));
    }
    if is_fkey(vk) || (m.shift() && is_nav(vk)) {
        return Some(m.label(&name));
    }
    None
}

/// Turns the raw key stream (down / up per virtual key) into recorded shortcut labels.
#[derive(Debug, Default)]
pub struct ShortcutFilter {
    mods: Mods,
    held: HashSet<u32>,
}

impl ShortcutFilter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed one key event; returns the label to record, if any. `private` = the focused control
    /// is a password field (then nothing is recorded, modifiers are still tracked).
    pub fn key(&mut self, vk: u32, down: bool, private: bool) -> Option<String> {
        self.key_with(vk, down, || private)
    }

    /// Like [`key`](Self::key), asking `private` only for presses that would be recorded.
    pub fn key_with(&mut self, vk: u32, down: bool, private: impl FnOnce() -> bool) -> Option<String> {
        if self.mods.set(vk, down) {
            return None;
        }
        if !down {
            self.held.remove(&vk);
            return None;
        }
        // auto-repeat of a held key: only the first press counts
        if !self.held.insert(vk) {
            return None;
        }
        let label = shortcut_label(&self.mods, vk)?;
        (!private()).then_some(label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTRL: u32 = 0xA2;
    const SHIFT: u32 = 0xA0;
    const LALT: u32 = 0xA4;
    const RALT: u32 = 0xA5;
    const WIN: u32 = 0x5B;

    /// Press `keys` in order, then release them in reverse; collect what is recorded.
    fn chord(f: &mut ShortcutFilter, keys: &[u32]) -> Vec<String> {
        let mut out = vec![];
        for &k in keys {
            out.extend(f.key(k, true, false));
        }
        for &k in keys.iter().rev() {
            out.extend(f.key(k, false, false));
        }
        out
    }

    fn typed(f: &mut ShortcutFilter, s: &str) -> Vec<String> {
        let mut out = vec![];
        for c in s.chars() {
            let vk = c.to_ascii_uppercase() as u32;
            if c.is_ascii_uppercase() {
                out.extend(chord(f, &[SHIFT, vk]));
            } else if c == ' ' {
                out.extend(chord(f, &[0x20]));
            } else {
                out.extend(chord(f, &[vk]));
            }
        }
        out
    }

    #[test]
    fn plain_typing_is_never_recorded() {
        let mut f = ShortcutFilter::new();
        assert!(typed(&mut f, "Hunter2 Password99").is_empty());
        // symbols, backspace, space, enter alone, shift + digits ("!@#"), numpad digits
        for k in [0xBA, 0xBB, 0xBC, 0xBD, 0xBE, 0xBF, 0xC0, 0xDB, 0xDC, 0xDD, 0xDE, 0x08, 0x20, 0x0D, 0x09, 0x1B, 0x25, 0x60, 0x65] {
            assert!(chord(&mut f, &[k]).is_empty(), "{k:#x}");
        }
        for k in [0x31, 0x32, 0x33, 0x08, 0x20, 0xBD] {
            assert!(chord(&mut f, &[SHIFT, k]).is_empty(), "shift {k:#x}");
        }
        // AltGr + Q ('@' on Turkish Q): arrives as LCtrl + RAlt + Q
        assert!(chord(&mut f, &[CTRL, RALT, 0x51]).is_empty());
        assert!(chord(&mut f, &[RALT, 0x45]).is_empty());
        // Alt codes on the numpad
        assert!(chord(&mut f, &[LALT, 0x60, 0x62]).is_empty());
        // modifiers alone
        assert!(chord(&mut f, &[CTRL]).is_empty() && chord(&mut f, &[WIN]).is_empty() && chord(&mut f, &[SHIFT]).is_empty());
    }

    #[test]
    fn shortcuts_are_kept() {
        let mut f = ShortcutFilter::new();
        assert_eq!(chord(&mut f, &[CTRL, 0x53]), ["Ctrl + S"]);
        assert_eq!(chord(&mut f, &[CTRL, SHIFT, 0x53]), ["Ctrl + Shift + S"]);
        assert_eq!(chord(&mut f, &[LALT, 0x09]), ["Alt + Tab"]);
        assert_eq!(chord(&mut f, &[WIN, 0x44]), ["Win + D"]);
        assert_eq!(chord(&mut f, &[WIN, SHIFT, 0x53]), ["Win + Shift + S"]);
        assert_eq!(chord(&mut f, &[0x74]), ["F5"]);
        assert_eq!(chord(&mut f, &[SHIFT, 0x79]), ["Shift + F10"]);
        assert_eq!(chord(&mut f, &[SHIFT, 0x09]), ["Shift + Tab"]);
        assert_eq!(chord(&mut f, &[CTRL, 0x25]), ["Ctrl + ←"]);
        assert_eq!(chord(&mut f, &[CTRL, 0x0D]), ["Ctrl + Enter"]);
        // Win + AltGr-ish combos are still shortcuts
        assert_eq!(chord(&mut f, &[WIN, RALT, 0x4B]), ["Win + Alt + K"]);
        // several keys under one held Ctrl
        let mut out = vec![];
        out.extend(f.key(CTRL, true, false));
        for k in [0x43, 0x56] {
            out.extend(f.key(k, true, false));
            out.extend(f.key(k, false, false));
        }
        out.extend(f.key(CTRL, false, false));
        assert_eq!(out, ["Ctrl + C", "Ctrl + V"]);
    }

    #[test]
    fn auto_repeat_and_password_fields() {
        let mut f = ShortcutFilter::new();
        f.key(CTRL, true, false);
        assert_eq!(f.key(0x5A, true, false).as_deref(), Some("Ctrl + Z"));
        assert_eq!(f.key(0x5A, true, false), None, "auto-repeat");
        f.key(0x5A, false, false);
        assert_eq!(f.key(0x5A, true, false).as_deref(), Some("Ctrl + Z"), "second press");
        f.key(0x5A, false, false);
        assert_eq!(f.key(0x56, true, true), None, "password field");
        f.key(0x56, false, true);
        f.key(CTRL, false, false);
        // the modifier state stays right after a private stretch
        assert!(chord(&mut f, &[0x41]).is_empty());
    }
}
