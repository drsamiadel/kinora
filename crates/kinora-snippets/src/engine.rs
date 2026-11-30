//! The live part (shell thread): a raw listener on the core keyboard hook keeps a small rolling
//! buffer of what is typed (translated with the foreground window's keyboard layout through
//! `ToUnicodeEx`), and when it ends with a trigger, the trigger is erased with Backspace and the
//! text is inserted — typed as Unicode for short single-line text, pasted through the clipboard
//! otherwise (the clipboard is put back right after).
//!
//! It stays quiet: while paused, while a game runs (`services::game_active`), in password
//! fields (best effort: `ES_PASSWORD` edit controls), in excluded apps and in Kinora's own
//! windows (so typing a trigger into the snippet editor never expands it). The buffer resets on
//! focus change, mouse click (a mouse hook installed only while something is buffered),
//! navigation keys, shortcuts and after 10 s without typing.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{services, settings, shell, util};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::matcher::{self, Buffer};
use crate::{clip, expand, store};

/// Settings key: text expander on.
pub const KEY_ENABLED: &str = "snippets.enabled";
/// Settings key: pause / resume hotkey (default none).
pub const KEY_PAUSE: &str = "snippets.pauseHotkey";
/// Settings key: excluded programs (exe file names).
pub const KEY_EXCLUDE: &str = "snippets.exclude";
/// Settings key: text longer than this many characters is pasted through the clipboard.
pub const KEY_PASTE_OVER: &str = "snippets.pasteOver";
/// Programs excluded on first use (password managers).
pub const EXCLUDE_DEFAULT: &[&str] = &["keepass.exe", "keepassxc.exe", "1password.exe", "bitwarden.exe", "lastpass.exe"];

/// The same mark the core hotkey hook uses for Kinora's own key events ("KNR1"): they pass
/// through every Kinora hook untouched.
const INJECT_MARK: usize = 0x4B4E_5231;
const LLKHF_INJECTED: u32 = 0x10;
const IDLE_MS: u32 = 10_000;

static PAUSED: AtomicBool = AtomicBool::new(false);
static CLICKED: AtomicBool = AtomicBool::new(false);
/// Caps Lock toggle as seen by the hook (seeded from `GetKeyState` when the listener starts).
static CAPS: AtomicBool = AtomicBool::new(false);
static CAPS_HELD: AtomicBool = AtomicBool::new(false);
static EXPANDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Is the expander paused (pause hotkey / view)?
pub fn paused() -> bool {
    PAUSED.load(Ordering::SeqCst)
}

/// Pause or resume (any thread).
pub fn set_paused(p: bool) {
    PAUSED.store(p, Ordering::SeqCst);
    runtime::post(|| with(|e| e.buf.clear()));
}

/// How many expansions ran since Kinora started.
pub fn expansions() -> u64 {
    EXPANDED.load(Ordering::SeqCst)
}

#[derive(Default)]
struct Engine {
    listener: Option<HotkeyId>,
    pause_key: Option<HotkeyId>,
    focus_listener: Option<shell::ListenerId>,
    buf: Buffer,
    focus: isize,
    blocked: bool,
    last_key: Option<Instant>,
    idle_timer: TimerId,
    mouse: Option<HHOOK>,
    busy: bool,
}

thread_local! {
    static ST: RefCell<Engine> = RefCell::new(Engine::default());
}

fn with<R>(f: impl FnOnce(&mut Engine) -> R) -> R {
    ST.with(|s| f(&mut s.borrow_mut()))
}

/// (Re)install or remove the listener to match the settings and the snippet list. Shell thread.
pub fn sync() {
    let want = settings::get_bool(KEY_ENABLED, true) && store::list().iter().any(|s| s.enabled);
    let has = with(|e| e.listener.is_some());
    if want && !has {
        CAPS.store(unsafe { GetKeyState(0x14) } & 1 != 0, Ordering::SeqCst);
        let id = hotkeys::listen(on_key);
        let fl = shell::listen(|ev, _| {
            if ev == shell::Event::Activated {
                with(reset);
            }
        });
        with(|e| {
            e.listener = Some(id);
            e.focus_listener = Some(fl);
        });
    } else if !want && has {
        let (l, f) = with(|e| {
            reset(e);
            (e.listener.take(), e.focus_listener.take())
        });
        if let Some(l) = l {
            hotkeys::unlisten(l);
        }
        if let Some(f) = f {
            shell::unlisten(f);
        }
    }
    // Pause hotkey (bound only when set).
    let combo = settings::get_str(KEY_PAUSE, "");
    let bound = with(|e| e.pause_key.is_some());
    if !combo.is_empty() && !bound {
        let id = hotkeys::bind(KEY_PAUSE, "", || {
            let p = !paused();
            set_paused(p);
            let (title, text) = if p { ("Text expander paused", "Triggers are not expanded until you resume") } else { ("Text expander resumed", "") };
            services::notch_toast("\u{E765}", &kinora_shell_core::tr(title), &kinora_shell_core::tr(text), 1800);
        });
        with(|e| e.pause_key = Some(id));
    } else if combo.is_empty() && bound {
        if let Some(id) = with(|e| e.pause_key.take()) {
            hotkeys::unbind(id);
        }
    }
    hotkeys::reload();
}

/// Remove everything (module stop). Shell thread.
pub fn shutdown() {
    let (l, f, p) = with(|e| {
        reset(e);
        (e.listener.take(), e.focus_listener.take(), e.pause_key.take())
    });
    if let Some(l) = l {
        hotkeys::unlisten(l);
    }
    if let Some(f) = f {
        shell::unlisten(f);
    }
    if let Some(p) = p {
        hotkeys::unbind(p);
    }
}

fn reset(e: &mut Engine) {
    e.buf.clear();
    runtime::cancel(std::mem::take(&mut e.idle_timer));
    if let Some(h) = e.mouse.take() {
        unsafe {
            let _ = UnhookWindowsHookEx(h);
        }
    }
    CLICKED.store(false, Ordering::SeqCst);
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        let m = wp.0 as u32;
        if m == WM_LBUTTONDOWN || m == WM_RBUTTONDOWN || m == WM_MBUTTONDOWN || m == WM_XBUTTONDOWN {
            CLICKED.store(true, Ordering::SeqCst);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

/// Something is in the buffer: watch clicks and go idle after a while.
fn arm(e: &mut Engine) {
    if e.mouse.is_none() {
        // Installed right after the keyboard hook call returns (not from inside it).
        runtime::defer(|| {
            with(|e| {
                if e.mouse.is_none() && !e.buf.is_empty() {
                    let inst = unsafe { GetModuleHandleW(None) }.ok().map(Into::into);
                    e.mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), inst, 0) }.ok();
                }
            })
        });
    }
    runtime::cancel(std::mem::take(&mut e.idle_timer));
    e.idle_timer = runtime::after(IDLE_MS, || with(reset));
}

fn modifier(vk: u32) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x14 | 0x5B | 0x5C | 0xA0..=0xA5 | 0x90 | 0x91)
}

/// Keys that move the caret or end the "word" being typed.
fn breaks_word(vk: u32) -> bool {
    matches!(vk, 0x09 | 0x0D | 0x1B | 0x21..=0x28 | 0x2D | 0x2E | 0x70..=0x87)
}

fn exe_name(pid: u32) -> String {
    let p = shell::exe_of(pid);
    p.rsplit(['\\', '/']).next().unwrap_or("").to_lowercase()
}

/// Is typing in this control / program off limits?
fn blocked_target(fg: HWND, focus: HWND) -> bool {
    unsafe {
        // Password edit boxes (Win32 / WinForms edit controls).
        let style = GetWindowLongPtrW(focus, GWL_STYLE) as u32;
        let class = util::class_name(focus).to_lowercase();
        if style & 0x20 != 0 && class.contains("edit") {
            return true;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == std::process::id() {
            // Kinora's own windows (the snippet editor itself!) are never expanded into.
            return true;
        }
        let exe = exe_name(pid);
        let mut ex = settings::get_list(KEY_EXCLUDE);
        if !settings::has(KEY_EXCLUDE) {
            ex = EXCLUDE_DEFAULT.iter().map(|s| s.to_string()).collect();
        }
        !exe.is_empty() && ex.iter().any(|x| x.trim().eq_ignore_ascii_case(&exe))
    }
}

/// Translate a key with the foreground thread's layout. Empty for dead keys / no character.
fn translate(vk: u32, scan: u32, fg_thread: u32) -> String {
    let mut ks = [0u8; 256];
    let down = |v: u32| hotkeys::is_down(v);
    if down(0xA0) || down(0xA1) || down(0x10) {
        ks[0x10] = 0x80;
        ks[0xA0] = 0x80;
    }
    let altgr = down(0xA5);
    if altgr {
        ks[0x11] = 0x80;
        ks[0x12] = 0x80;
        ks[0xA2] = 0x80;
        ks[0xA5] = 0x80;
    }
    if CAPS.load(Ordering::SeqCst) {
        ks[0x14] = 1;
    }
    let layout = unsafe { GetKeyboardLayout(fg_thread) };
    let mut out = [0u16; 8];
    // Flag 0x4: do not change the keyboard state (dead keys stay pending for the app).
    let n = unsafe { ToUnicodeEx(vk, scan, &ks, &mut out, 0x4, Some(layout)) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&out[..n as usize])
}

fn on_key(vk: u32, down: bool, k: &KBDLLHOOKSTRUCT) -> bool {
    if vk == 0x14 {
        // Caps Lock toggles on the first key-down (not on auto-repeat).
        if down && !CAPS_HELD.swap(true, Ordering::SeqCst) {
            CAPS.fetch_xor(true, Ordering::SeqCst);
        } else if !down {
            CAPS_HELD.store(false, Ordering::SeqCst);
        }
    }
    if !down || k.flags.0 & LLKHF_INJECTED != 0 || k.dwExtraInfo == INJECT_MARK {
        return false;
    }
    with(|e| {
        if e.busy {
            return;
        }
        if CLICKED.swap(false, Ordering::SeqCst) || e.last_key.is_some_and(|t| t.elapsed() > Duration::from_millis(IDLE_MS as u64)) {
            e.buf.clear();
        }
        e.last_key = Some(Instant::now());
        if paused() || services::game_active() {
            e.buf.clear();
            return;
        }
        if modifier(vk) {
            return;
        }
        let d = hotkeys::is_down;
        let win = d(0x5B) || d(0x5C);
        let ctrl = d(0xA2) || d(0xA3) || d(0x11);
        let altgr = d(0xA5);
        let alt = d(0xA4) || (d(0x12) && !altgr);
        if win || (ctrl && !altgr) || (alt && !ctrl) {
            e.buf.clear();
            return;
        }
        if vk == 0x08 {
            e.buf.backspace();
            return;
        }
        if breaks_word(vk) {
            e.buf.clear();
            return;
        }
        // Focus check: a different control means a fresh buffer.
        let fg = unsafe { GetForegroundWindow() };
        let tid = unsafe { GetWindowThreadProcessId(fg, None) };
        let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let focus = if tid != 0 && unsafe { GetGUIThreadInfo(tid, &mut gi) }.is_ok() && !gi.hwndFocus.is_invalid() { gi.hwndFocus } else { fg };
        if focus.0 as isize != e.focus {
            e.buf.clear();
            e.focus = focus.0 as isize;
            e.blocked = blocked_target(fg, focus);
        }
        if e.blocked {
            return;
        }
        let s = translate(vk, k.scanCode, tid);
        if s.is_empty() {
            return;
        }
        for c in s.chars() {
            e.buf.push(c);
        }
        let list = store::list();
        if let Some(sn) = matcher::find(e.buf.chars(), &list) {
            let back = sn.trigger.chars().count();
            let text = sn.text.clone();
            e.busy = true;
            reset(e);
            // Let the last key of the trigger reach the app first.
            runtime::after(25, move || replace(back, text));
        } else {
            arm(e);
        }
    });
    false
}

fn key_input(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: INJECT_MARK,
            },
        },
    }
}

fn unicode_input(unit: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(0),
                wScan: unit,
                dwFlags: if up { KEYEVENTF_UNICODE | KEYEVENTF_KEYUP } else { KEYEVENTF_UNICODE },
                time: 0,
                dwExtraInfo: INJECT_MARK,
            },
        },
    }
}

fn send(inputs: &[INPUT]) {
    if !inputs.is_empty() {
        unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    }
}

fn taps(vk: u16, n: usize) -> Vec<INPUT> {
    (0..n).flat_map(|_| [key_input(vk, false), key_input(vk, true)]).collect()
}

/// Release Shift if the user still holds it (it would turn arrows into selections).
fn release_shift() -> Vec<INPUT> {
    let mut v = Vec::new();
    for vk in [0xA0u16, 0xA1] {
        if hotkeys::is_down(vk as u32) {
            v.push(key_input(vk, true));
        }
    }
    v
}

/// Erase the trigger and insert the snippet text. Shell thread.
fn replace(back: usize, text: String) {
    let clipboard = if expand::needs_clipboard(&text) { clip::read_text().unwrap_or_default() } else { String::new() };
    let exp = expand::expand(&text, &expand::now_ctx(clipboard));
    let over = settings::get_num(KEY_PASTE_OVER, 40.0).max(1.0) as usize;
    let paste = exp.text.contains('\n') || exp.text.chars().count() > over;
    let mut inputs = release_shift();
    inputs.extend(taps(0x08, back));
    EXPANDED.fetch_add(1, Ordering::SeqCst);
    if !paste {
        for u in exp.text.encode_utf16() {
            inputs.push(unicode_input(u, false));
            inputs.push(unicode_input(u, true));
        }
        inputs.extend(taps(0x25, exp.back));
        send(&inputs);
        with(|e| e.busy = false);
        return;
    }
    send(&inputs);
    let saved = clip::save();
    let crlf = exp.text.replace('\n', "\r\n");
    let seq = clip::set_text(&crlf);
    if seq.is_none() {
        // Could not use the clipboard: type it instead (line breaks as Enter).
        let mut v = Vec::new();
        for (i, line) in exp.text.split('\n').enumerate() {
            if i > 0 {
                v.extend(taps(0x0D, 1));
            }
            for u in line.encode_utf16() {
                v.push(unicode_input(u, false));
                v.push(unicode_input(u, true));
            }
        }
        send(&v);
        with(|e| e.busy = false);
        return;
    }
    let ctrl_held = hotkeys::is_down(0xA2) || hotkeys::is_down(0xA3);
    let mut v = Vec::new();
    if !ctrl_held {
        v.push(key_input(0x11, false));
    }
    v.extend(taps(b'V' as u16, 1));
    if !ctrl_held {
        v.push(key_input(0x11, true));
    }
    send(&v);
    let back_n = exp.back;
    runtime::after(60, move || {
        send(&taps(0x25, back_n));
        // Give slow apps time to read the clipboard before putting the old content back.
        let restore = settings::get_bool("snippets.restoreClipboard", true);
        runtime::after(350, move || {
            if restore {
                if let (Some(saved), Some(seq)) = (saved, seq) {
                    clip::restore_if_unchanged(saved, seq);
                }
            }
            with(|e| e.busy = false);
        });
    });
}
