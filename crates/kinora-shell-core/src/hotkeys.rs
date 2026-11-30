//! Global keyboard handling through **one** `WH_KEYBOARD_LL` hook on the shell thread.
//!
//! Combos are strings: `"Win+Space"`, `"Ctrl+Alt+T"`, `"Win"` (tap of the Win key alone),
//! `"Alt+Tab"`, `"Win+Shift+F12"`. Every binding stores its combo in a settings key so the user
//! can change it in Settings ([`settings::hotkey`]); an empty combo
//! disables the binding. Bindings are re-read automatically when a key containing `.hotkey`
//! (or starting with `hotkey.`) changes.
//!
//! The hook is installed only while something needs it (a binding, a raw listener or a
//! capture) and removed otherwise. Matched combos are swallowed; Win-alone taps and swallowed
//! Win combos inject an unassigned dummy key (0xE8) so the Start menu does not open, and
//! `Alt` combos do the same so the menu bar does not activate.
//!
//! Thread rules: [`bind`], [`unbind`], [`listen`], [`unlisten`], [`reload`] on the shell
//! thread; [`capture`], [`end_capture`], [`is_down`] from any thread.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_SYSKEYDOWN,
};

use crate::{runtime, settings, util};

/// Marks our own injected events so the hook ignores them ("KNR1").
const INJECT_MARK: usize = 0x4B4E_5231;
/// Unassigned virtual key: cancels Start-menu / menu-bar activation.
const DUMMY_VK: u16 = 0xE8;

// Virtual-key codes used by the pure logic (kept as u32 so parse/format need no Win32 types).
const K_LWIN: u32 = 0x5B;
const K_RWIN: u32 = 0x5C;
const K_SHIFT: u32 = 0x10;
const K_CONTROL: u32 = 0x11;
const K_MENU: u32 = 0x12;
const K_LSHIFT: u32 = 0xA0;
const K_RSHIFT: u32 = 0xA1;
const K_LCONTROL: u32 = 0xA2;
const K_RCONTROL: u32 = 0xA3;
const K_LMENU: u32 = 0xA4;
const K_RMENU: u32 = 0xA5;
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

fn is_mod(vk: u32) -> bool {
    matches!(vk, K_LWIN | K_RWIN | K_CONTROL | K_LCONTROL | K_RCONTROL | K_MENU | K_LMENU | K_RMENU | K_SHIFT | K_LSHIFT | K_RSHIFT)
}

// ---- state --------------------------------------------------------------------------------------

/// Id of a binding or raw listener.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HotkeyId(pub u64);

/// Raw listener: `(vk, down, event) -> swallow`. Runs inside the hook: keep it fast.
pub type RawFn = dyn FnMut(u32, bool, &KBDLLHOOKSTRUCT) -> bool;

struct Binding {
    id: u64,
    key: String,
    def: String,
    combo: Combo,
    f: Rc<dyn Fn()>,
}

type CaptureFn = Rc<RefCell<Box<dyn FnMut(Combo) + Send>>>;

#[derive(Default)]
struct State {
    bindings: Vec<Binding>,
    raw: Vec<(u64, Rc<RefCell<Box<RawFn>>>)>,
    next_id: u64,
    hook: Option<HHOOK>,
    swallow_up: Vec<bool>,
    win_other: bool,
    win_swallowed: bool,
    capture: Option<CaptureFn>,
}

thread_local! {
    static ST: RefCell<State> = RefCell::new(State { swallow_up: vec![false; 256], ..Default::default() });
}

static DOWN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];

fn down(vk: u32) -> bool {
    DOWN[(vk & 0xFF) as usize].load(Ordering::Relaxed)
}

/// Physical key state as tracked by the hook (only meaningful while the hook is installed).
/// Any thread.
pub fn is_down(vk: u32) -> bool {
    down(vk)
}

fn current(vk: u32) -> Combo {
    Combo {
        win: down(K_LWIN) || down(K_RWIN),
        ctrl: down(K_LCONTROL) || down(K_RCONTROL) || down(K_CONTROL),
        alt: down(K_LMENU) || down(K_RMENU) || down(K_MENU),
        shift: down(K_LSHIFT) || down(K_RSHIFT) || down(K_SHIFT),
        vk,
    }
}

fn send_dummy() {
    let ki = |up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(DUMMY_VK),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: INJECT_MARK,
            },
        },
    };
    unsafe { SendInput(&[ki(false), ki(true)], std::mem::size_of::<INPUT>() as i32) };
}

fn ensure_hook() {
    ST.with(|s| {
        let mut s = s.borrow_mut();
        let need = !s.bindings.is_empty() || !s.raw.is_empty() || s.capture.is_some();
        if need && s.hook.is_none() {
            let inst = unsafe { GetModuleHandleW(None) }.ok().map(Into::into);
            match unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), inst, 0) } {
                Ok(h) => s.hook = Some(h),
                Err(e) => util::log(format!("hotkeys: SetWindowsHookEx failed: {e}")),
            }
        } else if !need {
            if let Some(h) = s.hook.take() {
                unsafe {
                    let _ = UnhookWindowsHookEx(h);
                }
                for d in &DOWN {
                    d.store(false, Ordering::Relaxed);
                }
            }
        }
    });
}

enum Outcome {
    Pass,
    Swallow,
}

fn handle(vk: u32, is_down: bool, k: &KBDLLHOOKSTRUCT) -> Outcome {
    let was_down = down(vk);
    DOWN[vk as usize].store(is_down, Ordering::Relaxed);
    let win_key = vk == K_LWIN || vk == K_RWIN;
    let win_held = down(K_LWIN) || down(K_RWIN);

    ST.with(|s| {
        let mut s = s.borrow_mut();
        if win_key && is_down && !was_down {
            s.win_other = false;
            s.win_swallowed = false;
        }
        if is_down && !win_key && win_held {
            s.win_other = true;
        }
    });

    // Capture mode (Settings records a combo): bindings are suspended.
    if let Some(cb) = ST.with(|s| s.borrow().capture.clone()) {
        let deliver = |c: Combo| {
            let cb = cb.clone();
            runtime::defer(move || {
                if let Ok(mut f) = cb.try_borrow_mut() {
                    f(c)
                }
            });
        };
        if is_down && !is_mod(vk) {
            deliver(current(vk));
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.swallow_up[vk as usize] = true;
                if win_held {
                    s.win_swallowed = true;
                }
            });
            return Outcome::Swallow;
        }
        let (win_other, win_swallowed) = ST.with(|s| (s.borrow().win_other, s.borrow().win_swallowed));
        if !is_down && win_key && !win_other {
            deliver(Combo { win: true, ..Default::default() });
            send_dummy();
        } else if !is_down && win_key && win_swallowed {
            send_dummy();
        }
        return ST.with(|s| {
            let mut s = s.borrow_mut();
            if !is_down && s.swallow_up[vk as usize] {
                s.swallow_up[vk as usize] = false;
                Outcome::Swallow
            } else {
                Outcome::Pass
            }
        });
    }

    // Raw listeners first.
    let raws: Vec<_> = ST.with(|s| s.borrow().raw.iter().map(|(_, f)| f.clone()).collect());
    for f in raws {
        let swallow = f.try_borrow_mut().map(|mut f| f(vk, is_down, k)).unwrap_or(false);
        if swallow {
            ST.with(|s| {
                let mut s = s.borrow_mut();
                if is_down {
                    s.swallow_up[vk as usize] = true;
                    if win_held {
                        s.win_swallowed = true;
                    }
                } else {
                    s.swallow_up[vk as usize] = false;
                }
            });
            return Outcome::Swallow;
        }
    }

    // Bindings on key-down.
    if is_down && !is_mod(vk) {
        let c = current(vk);
        let hit = ST.with(|s| s.borrow().bindings.iter().find(|b| b.combo.vk != 0 && b.combo == c).map(|b| b.f.clone()));
        if let Some(f) = hit {
            runtime::defer(move || f());
            ST.with(|s| {
                let mut s = s.borrow_mut();
                s.swallow_up[vk as usize] = true;
                if win_held {
                    s.win_swallowed = true;
                }
            });
            if c.alt && !c.win && !c.ctrl {
                send_dummy(); // avoid menu-bar activation on Alt up
            }
            return Outcome::Swallow;
        }
    }
    let swallowed_up = ST.with(|s| {
        let mut s = s.borrow_mut();
        if !is_down && s.swallow_up[vk as usize] {
            s.swallow_up[vk as usize] = false;
            true
        } else {
            false
        }
    });
    if swallowed_up {
        return Outcome::Swallow;
    }

    // Win released: Win-alone tap?
    if !is_down && win_key {
        let (win_other, win_swallowed) = ST.with(|s| (s.borrow().win_other, s.borrow().win_swallowed));
        if !win_other && !down(K_LCONTROL) && !down(K_LMENU) && !down(K_LSHIFT) {
            let tap = ST.with(|s| s.borrow().bindings.iter().find(|b| b.combo.is_win_tap()).map(|b| b.f.clone()));
            if let Some(f) = tap {
                send_dummy(); // keep the Start menu closed
                runtime::defer(move || f());
                return Outcome::Pass;
            }
        }
        if win_swallowed {
            send_dummy();
        }
    }
    Outcome::Pass
}

unsafe extern "system" fn hook_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let hook = ST.with(|s| s.try_borrow().ok().and_then(|s| s.hook));
    if code != HC_ACTION as i32 || lp.0 == 0 {
        return unsafe { CallNextHookEx(hook, code, wp, lp) };
    }
    let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
    if k.dwExtraInfo == INJECT_MARK {
        return unsafe { CallNextHookEx(hook, code, wp, lp) };
    }
    let vk = k.vkCode & 0xFF;
    let is_down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
    match runtime::guard("keyboard hook", || handle(vk, is_down, k)) {
        Some(Outcome::Swallow) => LRESULT(1),
        _ => unsafe { CallNextHookEx(hook, code, wp, lp) },
    }
}

// ---- public API -----------------------------------------------------------------------------

fn next_id(s: &mut State) -> u64 {
    s.next_id += 1;
    s.next_id
}

/// Bind the combo stored in `settings_key` (default `def`). `f` runs on the shell thread
/// right after the key-down (outside the hook). The key event is swallowed. Shell thread only.
pub fn bind(settings_key: &str, def: &str, f: impl Fn() + 'static) -> HotkeyId {
    let combo = Combo::parse(&settings::get_str(settings_key, def));
    let id = ST.with(|s| {
        let mut s = s.borrow_mut();
        let id = next_id(&mut s);
        s.bindings.push(Binding { id, key: settings_key.to_owned(), def: def.to_owned(), combo, f: Rc::new(f) });
        id
    });
    ensure_hook();
    HotkeyId(id)
}

/// Remove a binding.
pub fn unbind(id: HotkeyId) {
    ST.with(|s| s.borrow_mut().bindings.retain(|b| b.id != id.0));
    ensure_hook();
}

/// Re-read every binding's combo from settings (automatic on hotkey setting changes).
pub fn reload() {
    let _ = ST.try_with(|s| {
        for b in s.borrow_mut().bindings.iter_mut() {
            b.combo = Combo::parse(&settings::get_str(&b.key, &b.def));
        }
    });
}

/// Raw listener called for every key event before bindings; return true to swallow it.
/// Runs inside the hook: keep it fast. Shell thread only.
pub fn listen(f: impl FnMut(u32, bool, &KBDLLHOOKSTRUCT) -> bool + 'static) -> HotkeyId {
    let id = ST.with(|s| {
        let mut s = s.borrow_mut();
        let id = next_id(&mut s);
        let f: Box<RawFn> = Box::new(f);
        s.raw.push((id, Rc::new(RefCell::new(f))));
        id
    });
    ensure_hook();
    HotkeyId(id)
}

/// Remove a raw listener.
pub fn unlisten(id: HotkeyId) {
    ST.with(|s| s.borrow_mut().raw.retain(|(i, _)| *i != id.0));
    ensure_hook();
}

/// Start recording combos (Settings → "record hotkey"). Callable from any thread; while
/// capturing, all bindings are suspended and every combo pressed is passed to `on_combo` on
/// the shell thread (send it to your UI through a channel). Ends with [`end_capture`].
pub fn capture(on_combo: impl FnMut(Combo) + Send + 'static) {
    let f: Box<dyn FnMut(Combo) + Send> = Box::new(on_combo);
    runtime::post(move || {
        ST.with(|s| s.borrow_mut().capture = Some(Rc::new(RefCell::new(f))));
        ensure_hook();
    });
}

/// Stop recording combos. Any thread.
pub fn end_capture() {
    runtime::post(|| {
        ST.with(|s| s.borrow_mut().capture = None);
        ensure_hook();
    });
}

/// Remove everything and unhook (runtime shutdown).
pub(crate) fn shutdown() {
    let _ = ST.try_with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            s.bindings.clear();
            s.raw.clear();
            s.capture = None;
        }
    });
    ensure_hook();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format() {
        let c = Combo::parse("Win+Shift+S");
        assert_eq!(c, Combo { win: true, shift: true, vk: b'S' as u32, ..Default::default() });
        assert_eq!(c.to_string(), "Win+Shift+S");
        assert_eq!(Combo::parse("ctrl+alt+t").to_string(), "Ctrl+Alt+T");
        assert_eq!(Combo::parse("Alt + Shift + Ctrl + Win + f12").to_string(), "Win+Ctrl+Alt+Shift+F12");
        let w = Combo::parse("Win");
        assert!(w.is_win_tap() && w.valid());
        assert!(!Combo::parse("").valid());
        assert_eq!(Combo::parse("Alt+Tab").vk, 0x09);
        assert_eq!(Combo::parse("Win+Space").to_string(), "Win+Space");
        assert_eq!(Combo::parse("Ctrl+0x5D").to_string(), "Ctrl+0x5D");
        assert_eq!(Combo::parse("Win+`").to_string(), "Win+`");
        assert_eq!(Combo::parse("Ctrl+F25").vk, 0);
        assert_eq!("Win+V".parse::<Combo>().unwrap().vk, b'V' as u32);
    }

    #[test]
    fn roundtrip_all_named_keys() {
        for (name, vk) in KEY_NAMES {
            let c = Combo::parse(&format!("Ctrl+{name}"));
            assert_eq!(c.vk, *vk, "{name}");
            assert_eq!(Combo::parse(&c.to_string()), c);
        }
        for n in 1..=24 {
            let c = Combo::parse(&format!("F{n}"));
            assert_eq!(key_name(c.vk), format!("F{n}"));
        }
    }
}
