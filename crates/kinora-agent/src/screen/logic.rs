//! The parts of computer use that make no Windows call: `act` steps, key chords, UI Automation
//! roles, the "asks first" word list and screen-coordinate maths. Tested on any OS.

use serde_json::Value;

/// Where a click or scroll lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// An element id from the last `look`.
    Element(u32),
    /// A screen point in physical pixels.
    Point(i32, i32),
}

/// One key: a virtual-key code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key(pub u16);

/// Keys held together (`ctrl+shift+t`): modifiers first, the last key last.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chord(pub Vec<Key>);

/// One `act` step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Click { target: Target, right: bool, double: bool },
    Type(String),
    Keys(Vec<Chord>),
    /// Wheel lines, positive = down.
    Scroll { target: Option<Target>, lines: i32 },
    /// Bring the window whose title contains this to the front.
    Focus(String),
    Wait(u32),
    /// Wait until the window in front has a title containing this (ms limit).
    WaitTitle(String, u32),
}

/// Most steps in one `act` call.
pub const MAX_STEPS: usize = 30;
/// Longest single wait (ms).
pub const MAX_WAIT_MS: u32 = 5_000;
/// Longest wait for a window title (ms).
pub const MAX_TITLE_WAIT_MS: u32 = 15_000;
/// Longest text one `type` step sends.
pub const MAX_TYPE: usize = 2_000;
/// How far (physical pixels) the user's own mouse may drift before it counts as taking over.
pub const MOVE_TOLERANCE: i32 = 10;

pub const VK_SHIFT: u16 = 0x10;
pub const VK_CONTROL: u16 = 0x11;
pub const VK_MENU: u16 = 0x12;
pub const VK_LWIN: u16 = 0x5B;
pub const VK_RETURN: u16 = 0x0D;
pub const VK_TAB: u16 = 0x09;
pub const VK_DELETE: u16 = 0x2E;

/// The virtual key of a key name (`enter`, `f5`, `l`, `,`). Letters and digits are layout
/// independent (`ctrl+l` works with an Arabic keyboard too).
pub fn key(name: &str) -> Option<Key> {
    let n = name.trim().to_ascii_lowercase();
    let vk = match n.as_str() {
        "ctrl" | "control" => VK_CONTROL,
        "shift" => VK_SHIFT,
        "alt" => VK_MENU,
        "win" | "windows" | "meta" | "super" => VK_LWIN,
        "enter" | "return" => VK_RETURN,
        "tab" => VK_TAB,
        "esc" | "escape" => 0x1B,
        "space" => 0x20,
        "backspace" => 0x08,
        "delete" | "del" => VK_DELETE,
        "insert" | "ins" => 0x2D,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "menu" | "apps" => 0x5D,
        "printscreen" | "prtsc" => 0x2C,
        "plus" | "=" => 0xBB,
        "minus" | "-" => 0xBD,
        "comma" | "," => 0xBC,
        "period" | "." => 0xBE,
        "slash" | "/" => 0xBF,
        ";" => 0xBA,
        "'" => 0xDE,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        "`" => 0xC0,
        _ => {
            let mut cs = n.chars();
            match (cs.next(), cs.next()) {
                (Some(c), None) if c.is_ascii_alphabetic() => c.to_ascii_uppercase() as u16,
                (Some(c), None) if c.is_ascii_digit() => c as u16,
                (Some('f'), Some(_)) => match n[1..].parse::<u16>() {
                    Ok(i @ 1..=24) => 0x70 + i - 1,
                    _ => return None,
                },
                _ => return None,
            }
        }
    };
    Some(Key(vk))
}

/// Keys that need `KEYEVENTF_EXTENDEDKEY`.
pub fn extended(vk: u16) -> bool {
    matches!(vk, 0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5D | 0x2C)
}

fn is_modifier(vk: u16) -> bool {
    matches!(vk, VK_SHIFT | VK_CONTROL | VK_MENU | VK_LWIN)
}

/// `"ctrl+a delete"` → two chords. Each chord: modifiers, then exactly one other key.
pub fn chords(text: &str) -> Result<Vec<Chord>, String> {
    let mut out = Vec::new();
    for part in text.split_whitespace() {
        // "ctrl++" means ctrl and plus.
        let names: Vec<&str> = if let Some(head) = part.strip_suffix("++") { head.split('+').chain(["plus"]).collect() } else { part.split('+').collect() };
        let mut keys = Vec::new();
        for n in names.iter().filter(|n| !n.is_empty()) {
            keys.push(key(n).ok_or_else(|| format!("unknown key: {n}"))?);
        }
        let others = keys.iter().filter(|k| !is_modifier(k.0)).count();
        if keys.is_empty() || others > 1 || (others == 1 && is_modifier(keys.last().unwrap().0)) {
            return Err(format!("bad key chord: {part} (modifiers first, then one key, e.g. ctrl+shift+t)"));
        }
        out.push(Chord(keys));
    }
    if out.is_empty() {
        return Err("keys: name at least one key".into());
    }
    if out.len() > 20 {
        return Err("keys: at most 20 chords per step".into());
    }
    Ok(out)
}

fn int(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64))
}

fn element(v: &Value, what: &str) -> Result<Target, String> {
    match int(v) {
        Some(n) if (1..=100_000).contains(&n) => Ok(Target::Element(n as u32)),
        _ => Err(format!("{what}: an element id from look")),
    }
}

/// The action keys of a step object (exactly one per step).
pub const ACTIONS: &[&str] = &["click", "right_click", "double_click", "click_at", "type", "keys", "scroll", "focus", "wait_ms", "wait_for_title"];

/// Parse the `steps` argument.
pub fn steps(v: &Value) -> Result<Vec<Step>, String> {
    let list = v.as_array().ok_or("steps: must be an array")?;
    if list.is_empty() || list.len() > MAX_STEPS {
        return Err(format!("steps: 1 to {MAX_STEPS} steps"));
    }
    list.iter().enumerate().map(|(i, s)| step(s).map_err(|e| format!("step {}: {e}", i + 1))).collect()
}

fn step(s: &Value) -> Result<Step, String> {
    let o = s.as_object().ok_or("must be an object")?;
    let acts: Vec<&str> = ACTIONS.iter().copied().filter(|k| o.contains_key(*k)).collect();
    if acts.len() != 1 {
        return Err(format!("give exactly one of {}", ACTIONS.join(", ")));
    }
    let v = &o[acts[0]];
    Ok(match acts[0] {
        "click" => Step::Click { target: element(v, "click")?, right: false, double: false },
        "right_click" => Step::Click { target: element(v, "right_click")?, right: true, double: false },
        "double_click" => Step::Click { target: element(v, "double_click")?, right: false, double: true },
        "click_at" => {
            let p = v.as_array().filter(|a| a.len() == 2).ok_or("click_at: [x, y] in screen pixels")?;
            let (x, y) = (int(&p[0]).ok_or("click_at: x must be an integer")?, int(&p[1]).ok_or("click_at: y must be an integer")?);
            Step::Click { target: Target::Point(x as i32, y as i32), right: false, double: false }
        }
        "type" => {
            let t = v.as_str().ok_or("type: must be text")?;
            if t.is_empty() || t.chars().count() > MAX_TYPE {
                return Err(format!("type: 1 to {MAX_TYPE} characters"));
            }
            Step::Type(t.to_owned())
        }
        "keys" => Step::Keys(chords(v.as_str().ok_or("keys: must be text, e.g. \"ctrl+l\"")?)?),
        "scroll" => {
            let lines = int(v).filter(|n| (-50..=50).contains(n) && *n != 0).ok_or("scroll: lines from -50 (up) to 50 (down), not 0")?;
            let target = match o.get("on") {
                Some(e) => Some(element(e, "on")?),
                None => None,
            };
            Step::Scroll { target, lines: lines as i32 }
        }
        "focus" => {
            let t = v.as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or("focus: part of a window title")?;
            Step::Focus(t.to_owned())
        }
        "wait_ms" => Step::Wait(int(v).filter(|n| (1..=MAX_WAIT_MS as i64).contains(n)).ok_or(format!("wait_ms: 1 to {MAX_WAIT_MS}"))? as u32),
        "wait_for_title" => {
            let t = v.as_str().map(str::trim).filter(|t| !t.is_empty()).ok_or("wait_for_title: part of a window title")?;
            let ms = match o.get("timeout_ms") {
                Some(m) => int(m).filter(|n| (1..=MAX_TITLE_WAIT_MS as i64).contains(n)).ok_or(format!("timeout_ms: 1 to {MAX_TITLE_WAIT_MS}"))? as u32,
                None => 5_000,
            };
            Step::WaitTitle(t.to_owned(), ms)
        }
        _ => unreachable!(),
    })
}

/// The short role name of a UI Automation control type, `None` for kinds `look` leaves out
/// (panes, groups, scroll bars, separators, …).
pub fn role(control_type: i32) -> Option<&'static str> {
    Some(match control_type {
        50000 => "button",
        50002 => "checkbox",
        50003 => "combobox",
        50004 => "edit",
        50005 => "link",
        50007 => "listitem",
        50011 => "menuitem",
        50013 => "radio",
        50015 => "slider",
        50016 => "spinner",
        50019 => "tab",
        50020 => "text",
        50024 => "treeitem",
        50029 => "dataitem",
        50030 => "document",
        50031 => "splitbutton",
        50035 => "header",
        _ => return None,
    })
}

/// Roles that are kept even without a name (a text box often has none).
pub fn keep_unnamed(role: &str) -> bool {
    matches!(role, "edit" | "document" | "combobox")
}

/// English words (whole words or phrases) on buttons whose click asks the user first.
const RISKY_EN: &[&str] = &[
    "delete", "remove", "erase", "discard", "trash", "send", "submit", "pay", "purchase", "buy", "checkout", "check out", "place order",
    "order now", "confirm", "publish", "post", "tweet", "uninstall", "format", "sign out", "log out", "logout", "transfer", "unsubscribe",
    "reset", "wipe", "close account", "deactivate", "approve", "accept", "agree", "install", "merge", "deploy", "share",
];
/// Arabic stems (substring match).
const RISKY_AR: &[&str] = &[
    "حذف", "احذف", "امسح", "مسح", "إزالة", "ازالة", "إرسال", "ارسال", "أرسل", "ارسل", "دفع", "ادفع", "شراء", "اشتر", "نشر", "انشر",
    "تأكيد", "تاكيد", "أكد", "اكد", "تحويل", "إلغاء التثبيت", "الغاء التثبيت", "تسجيل الخروج", "إفراغ", "افراغ", "موافق", "أوافق", "اوافق",
    "تثبيت", "مشاركة", "شارك",
];

/// Does a click on a control with this name ask the user first (delete, send, pay, …)?
pub fn risky_label(name: &str) -> bool {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let joined = format!(" {} ", words.join(" "));
    RISKY_EN.iter().any(|w| joined.contains(&format!(" {w} "))) || RISKY_AR.iter().any(|w| lower.contains(w))
}

/// Key chords that ask first (permanent delete).
pub fn risky_chord(c: &Chord) -> bool {
    let has = |vk| c.0.iter().any(|k| k.0 == vk);
    has(VK_SHIFT) && has(VK_DELETE)
}

/// A screen point → `SendInput` absolute coordinates (0..=65535) on the virtual desktop
/// `(left, top, width, height)`.
pub fn absolute(x: i32, y: i32, desk: (i32, i32, i32, i32)) -> (i32, i32) {
    let (l, t, w, h) = desk;
    let n = |v: i32, o: i32, size: i32| (((v - o) as i64 * 65_535) / (size.max(2) - 1) as i64).clamp(0, 65_535) as i32;
    (n(x, l, w), n(y, t, h))
}

/// Centre of a `(left, top, right, bottom)` rectangle.
pub fn centre(r: (i32, i32, i32, i32)) -> (i32, i32) {
    ((r.0 + r.2) / 2, (r.1 + r.3) / 2)
}

/// Does the rectangle contain the point?
pub fn contains(r: (i32, i32, i32, i32), x: i32, y: i32) -> bool {
    x >= r.0 && x < r.2 && y >= r.1 && y < r.3
}

/// One control of a look: `12 edit "To" = "sam@x.com" focused`.
pub fn line(id: u32, role: &str, name: &str, value: &str, disabled: bool, focused: bool, password: bool) -> String {
    let mut s = format!("{id} {role} {}", serde_json::Value::String(name.to_owned()));
    if !value.is_empty() {
        s.push_str(" = ");
        s.push_str(&serde_json::Value::String(value.to_owned()).to_string());
    }
    for (on, word) in [(password, " password"), (disabled, " disabled"), (focused, " focused")] {
        if on {
            s.push_str(word);
        }
    }
    s
}

/// Did the user's own mouse move far enough from where Kinora left it to count as taking over
/// (a few pixels of jitter or a gamepad stick's drift do not)?
pub fn moved_too_far(origin: (i32, i32), now: (i32, i32)) -> bool {
    let (dx, dy) = ((now.0 - origin.0) as i64, (now.1 - origin.1) as i64);
    dx * dx + dy * dy > (MOVE_TOLERANCE as i64) * (MOVE_TOLERANCE as i64)
}

/// Gamepad virtual keys (`VK_GAMEPAD_A` … ): a controller's state, not the user typing.
pub fn gamepad_key(vk: u32) -> bool {
    (0xC3..=0xDA).contains(&vk)
}

/// Roles whose click can use UI Automation's Invoke (no mouse move).
pub fn invokable(role: &str) -> bool {
    matches!(role, "button" | "link" | "menuitem" | "splitbutton")
}

/// Cut text to `max` characters (adds "…").
pub fn cut(t: &str, max: usize) -> String {
    let t = t.trim();
    if t.chars().count() <= max {
        t.to_owned()
    } else {
        let mut s: String = t.chars().take(max.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keys_parse() {
        assert_eq!(key("Enter"), Some(Key(VK_RETURN)));
        assert_eq!(key("l"), Some(Key(0x4C)));
        assert_eq!(key("7"), Some(Key(0x37)));
        assert_eq!(key("f5"), Some(Key(0x74)));
        assert_eq!(key("f24"), Some(Key(0x87)));
        assert_eq!(key("f25"), None);
        assert_eq!(key("foo"), None);
        let c = chords("ctrl+shift+t").unwrap();
        assert_eq!(c, vec![Chord(vec![Key(VK_CONTROL), Key(VK_SHIFT), Key(0x54)])]);
        assert_eq!(chords("ctrl+a delete").unwrap().len(), 2);
        assert_eq!(chords("ctrl++").unwrap(), vec![Chord(vec![Key(VK_CONTROL), Key(0xBB)])]);
        assert_eq!(chords("ctrl").unwrap(), vec![Chord(vec![Key(VK_CONTROL)])]);
        assert!(chords("a+b").is_err());
        assert!(chords("t+ctrl").is_err());
        assert!(chords("").is_err());
        assert!(chords("ctrl+nope").unwrap_err().contains("nope"));
        assert!(extended(0x25) && !extended(0x41));
        assert!(risky_chord(&chords("shift+delete").unwrap()[0]));
        assert!(!risky_chord(&chords("delete").unwrap()[0]));
    }

    #[test]
    fn steps_parse() {
        let s = steps(&json!([
            {"click": 3}, {"double_click": 4}, {"right_click": 5}, {"click_at": [10, -20]},
            {"type": "مرحبا\n"}, {"keys": "ctrl+l"}, {"scroll": 5, "on": 2}, {"scroll": -3},
            {"focus": "Chrome"}, {"wait_ms": 300}, {"wait_for_title": "Gmail"}, {"wait_for_title": "x", "timeout_ms": 900}
        ]))
        .unwrap();
        assert_eq!(s[0], Step::Click { target: Target::Element(3), right: false, double: false });
        assert_eq!(s[1], Step::Click { target: Target::Element(4), right: false, double: true });
        assert_eq!(s[2], Step::Click { target: Target::Element(5), right: true, double: false });
        assert_eq!(s[3], Step::Click { target: Target::Point(10, -20), right: false, double: false });
        assert_eq!(s[4], Step::Type("مرحبا\n".into()));
        assert_eq!(s[6], Step::Scroll { target: Some(Target::Element(2)), lines: 5 });
        assert_eq!(s[7], Step::Scroll { target: None, lines: -3 });
        assert_eq!(s[10], Step::WaitTitle("Gmail".into(), 5000));
        assert_eq!(s[11], Step::WaitTitle("x".into(), 900));
        assert!(steps(&json!([])).is_err());
        assert!(steps(&json!([{"click": 1, "type": "x"}])).unwrap_err().starts_with("step 1: give exactly one"));
        assert!(steps(&json!([{"click": 0}])).is_err());
        assert!(steps(&json!([{"scroll": 0}])).is_err());
        assert!(steps(&json!([{"wait_ms": 99999}])).is_err());
        assert!(steps(&json!([{"click_at": [1]}])).is_err());
        assert!(steps(&json!([{"type": ""}])).is_err());
        assert!(steps(&json!((0..31).map(|_| json!({"wait_ms": 1})).collect::<Vec<_>>())).is_err());
    }

    #[test]
    fn risky_words() {
        for n in ["Delete", "Send", "Send now", "Place order", "Pay $20", "Sign out", "حذف الرسالة", "إرسال", "ادفع الآن", "Move to trash"] {
            assert!(risky_label(n), "{n}");
        }
        for n in ["Search", "Postpone", "Sender", "Compose", "Reply", "Settings", "Inbox", "بحث", "الإعدادات", ""] {
            assert!(!risky_label(n), "{n}");
        }
    }

    #[test]
    fn coordinates() {
        assert_eq!(absolute(0, 0, (0, 0, 1920, 1080)), (0, 0));
        assert_eq!(absolute(1919, 1079, (0, 0, 1920, 1080)), (65535, 65535));
        assert_eq!(absolute(-1920, 0, (-1920, 0, 3840, 1080)), (0, 0));
        assert_eq!(absolute(5000, -5, (0, 0, 1920, 1080)), (65535, 0));
        assert_eq!(centre((10, 20, 30, 40)), (20, 30));
        assert!(contains((0, 0, 10, 10), 5, 5) && !contains((0, 0, 10, 10), 10, 5));
        assert_eq!(cut("abcdef", 4), "abc…");
        assert!(!moved_too_far((100, 100), (106, 108)));
        assert!(moved_too_far((100, 100), (107, 108)));
        assert!(gamepad_key(0xC3) && gamepad_key(0xDA) && !gamepad_key(0x41));
        assert!(invokable("button") && !invokable("edit"));
        assert_eq!(cut(" ab ", 4), "ab");
        assert_eq!(role(50000), Some("button"));
        assert_eq!(role(50033), None);
        assert_eq!(line(3, "edit", "To", "a\"b", false, true, false), "3 edit \"To\" = \"a\\\"b\" focused");
        assert_eq!(line(4, "button", "إرسال", "", true, false, false), "4 button \"إرسال\" disabled");
    }
}
