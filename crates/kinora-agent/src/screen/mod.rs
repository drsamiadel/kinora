//! Computer use: `look` reads the controls of the window in front through UI Automation (no
//! screenshot, no model on our side: plain text the LLM reads,
//! one control per line, `12 button "Send"`), `act` clicks / types / presses keys / scrolls in one
//! call and answers with a fresh `look`, so
//! one model round trip does a whole step.
//!
//! Safety:
//! * Off until the user turns on Settings → Agent → "Let AI tools see and use the screen".
//! * While `act` runs, a low-level mouse + keyboard hook watches for the user's own input; any
//!   real move or key stops the remaining steps at once, and `act` is refused for a few seconds.
//! * A click on a control named Delete / Send / Pay / … (English and Arabic, [`logic::risky_label`])
//!   or Shift+Delete asks the user on screen first (`needs_confirmation` → the caller's dialog).
//! * Text is never typed into a password box, and password values are never read.
//! * Before a click, the element under the point is checked: a button / link named like the one
//!   from the look is pressed through UI Automation's Invoke (the mouse does not move); a
//!   Delete / Send / … control that appeared on top since the look stops the call.
//! * Typing stops when another window comes to the front.
//! * Kinora's own windows are skipped: `look` reads the first other window in front.

pub(crate) mod logic;

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use kinora_shell_core::{services, settings, tr, trf};
use parking_lot::Mutex;
use serde_json::{json, Value};
use windows::core::{BOOL, BSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::HiDpi::{SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use logic::{Step, Target};

type Res = Result<Value, String>;

/// Settings key: computer use allowed (default off).
pub const KEY: &str = "agent.computerUse";
/// The error while it is off.
pub const OFF: &str = "seeing and using the screen is turned off in Kinora (Settings → Agent → Let AI tools see and use the screen). Ask the user to turn it on";
/// Most elements one `look` returns.
const MAX_ELEMENTS: usize = 250;
/// Longest element list (bytes), so a look fits in one tool result.
const MAX_LIST_BYTES: usize = 5_000;
/// `act` is refused this long after the user took over.
const COOLDOWN: Duration = Duration::from_secs(6);

fn enabled() -> bool {
    settings::get_bool(KEY, false)
}

// ---- the last look -------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Item {
    id: u32,
    role: &'static str,
    name: String,
    rect: (i32, i32, i32, i32),
}

#[derive(Default)]
struct Snap {
    hwnd: isize,
    items: Vec<Item>,
}

static SNAP: LazyLock<Mutex<Snap>> = LazyLock::new(|| Mutex::new(Snap::default()));

fn item(id: u32) -> Result<Item, String> {
    SNAP.lock().items.iter().find(|i| i.id == id).cloned().ok_or_else(|| format!("no element {id} in the last look: call look again"))
}

fn item_at(x: i32, y: i32) -> Option<Item> {
    // The smallest element under the point is the one a click hits.
    SNAP.lock().items.iter().filter(|i| logic::contains(i.rect, x, y)).min_by_key(|i| (i.rect.2 - i.rect.0) as i64 * (i.rect.3 - i.rect.1) as i64).cloned()
}

// ---- windows -------------------------------------------------------------------------------

fn title(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn pid(h: HWND) -> u32 {
    let mut p = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
    p
}

fn exe(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or(&path).to_owned()
    }
}

/// A window an agent may read and use: visible, titled, not a tool window, not Kinora's.
fn usable(h: HWND) -> bool {
    unsafe {
        IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
            && (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) == 0
            && pid(h) != GetCurrentProcessId()
            && !title(h).trim().is_empty()
    }
}

/// Top-level windows, front to back.
fn windows() -> Vec<HWND> {
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
        v.push(h);
        true.into()
    }
    let mut v: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// The window `look` reads: by title, else the one in front (or the first usable one behind
/// Kinora's own windows).
fn target_window(wanted: Option<&str>) -> Result<HWND, String> {
    if let Some(w) = wanted.map(str::to_lowercase).filter(|w| !w.trim().is_empty()) {
        return windows().into_iter().find(|h| usable(*h) && title(*h).to_lowercase().contains(w.trim())).ok_or_else(|| format!("no open window has “{w}” in its title"));
    }
    let fg = unsafe { GetForegroundWindow() };
    if !fg.is_invalid() && usable(fg) {
        return Ok(fg);
    }
    windows().into_iter().find(|h| usable(*h)).ok_or_else(|| "no window is open".into())
}

fn bring_to_front(h: HWND) -> bool {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        if SetForegroundWindow(h).as_bool() {
            return true;
        }
        // Windows lets the thread that owns the foreground window hand it over.
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let me = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, true).as_bool();
        let _ = BringWindowToTop(h);
        let ok = SetForegroundWindow(h).as_bool();
        if attached {
            let _ = AttachThreadInput(me, fg_thread, false);
        }
        ok
    }
}

// ---- look ----------------------------------------------------------------------------------

/// UI Automation rectangles, the cursor and `SendInput` all in physical pixels on this thread,
/// whatever Kinora's own DPI awareness is.
fn physical_pixels() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn rect_of(r: RECT) -> (i32, i32, i32, i32) {
    (r.left, r.top, r.right, r.bottom)
}

/// Read the window's controls (and remember them for `act`).
pub fn look(window: Option<&str>, query: Option<&str>) -> Res {
    if !enabled() {
        return Err(OFF.into());
    }
    physical_pixels();
    let h = target_window(window)?;
    look_at(h, query)
}

fn look_at(h: HWND, query: Option<&str>) -> Res {
    let started = Instant::now();
    let found = collect(h).map_err(|e| format!("could not read the window: {e}"))?;
    let q = query.map(|q| q.trim().to_lowercase()).filter(|q| !q.is_empty());
    let mut items = Vec::new();
    let mut lines = String::new();
    let mut total = 0usize;
    for (role, name, value, enabled, focused, password, rect) in found {
        if let Some(q) = &q {
            if !name.to_lowercase().contains(q.as_str()) && !value.to_lowercase().contains(q.as_str()) {
                continue;
            }
        }
        total += 1;
        if items.len() >= MAX_ELEMENTS || lines.len() >= MAX_LIST_BYTES {
            continue;
        }
        let id = items.len() as u32 + 1;
        let shown_value = if password || value == name { String::new() } else { logic::cut(&value, 80) };
        lines.push_str(&logic::line(id, role, &logic::cut(&name, 80), &shown_value, !enabled, focused, password));
        lines.push('\n');
        items.push(Item { id, role, name, rect });
    }
    let shown = items.len();
    *SNAP.lock() = Snap { hwnd: h.0 as isize, items };
    let (l, t, r, b) = unsafe {
        let mut wr = RECT::default();
        let _ = GetWindowRect(h, &mut wr);
        rect_of(wr)
    };
    let mut v = json!({
        "window": {"title": title(h), "app": exe(pid(h)), "rect": [l, t, r, b]},
        "elements": lines,
        "ms": started.elapsed().as_millis() as u64,
    });
    if total > shown {
        v["more"] = json!(format!("{} more controls not listed: call look with a query", total - shown));
    }
    Ok(v)
}

type Found = (&'static str, String, String, bool, bool, bool, (i32, i32, i32, i32));

fn automation() -> windows::core::Result<IUIAutomation> {
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
}

/// One cross-process round trip: every control-view descendant with its properties cached.
fn collect(h: HWND) -> windows::core::Result<Vec<Found>> {
    unsafe {
        let uia = automation()?;
        let root = uia.ElementFromHandle(h)?;
        let cache = uia.CreateCacheRequest()?;
        for p in [
            UIA_NamePropertyId,
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_ValueValuePropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsPasswordPropertyId,
        ] {
            cache.AddProperty(p)?;
        }
        let cond = uia.ControlViewCondition()?;
        let all = root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache)?;
        let n = all.Length()?;
        let mut out: Vec<Found> = Vec::with_capacity(n.max(0) as usize);
        let mut last_name = String::new();
        for i in 0..n {
            let Ok(e) = all.GetElement(i) else { continue };
            let Some(role) = e.CachedControlType().ok().and_then(|c| logic::role(c.0)) else { continue };
            if e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false) {
                continue;
            }
            let rect = e.CachedBoundingRectangle().map(rect_of).unwrap_or_default();
            if rect.2 <= rect.0 || rect.3 <= rect.1 {
                continue;
            }
            let name = e.CachedName().map(|b| b.to_string()).unwrap_or_default().trim().to_owned();
            if name.is_empty() && !logic::keep_unnamed(role) {
                continue;
            }
            // Browsers repeat a link's or button's name in a text child.
            if role == "text" && name == last_name {
                continue;
            }
            let password = bool_prop(&e, UIA_IsPasswordPropertyId);
            let value = if password { String::new() } else { e.GetCachedPropertyValue(UIA_ValueValuePropertyId).ok().and_then(|v| BSTR::try_from(&v).ok()).map(|b| b.to_string()).unwrap_or_default() };
            let enabled = e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true);
            let focused = bool_prop(&e, UIA_HasKeyboardFocusPropertyId);
            last_name.clone_from(&name);
            out.push((role, name, value, enabled, focused, password, rect));
        }
        Ok(out)
    }
}

fn bool_prop(e: &IUIAutomationElement, p: UIA_PROPERTY_ID) -> bool {
    unsafe { e.GetCachedPropertyValue(p).ok().and_then(|v| bool::try_from(&v).ok()).unwrap_or(false) }
}

/// Is keyboard focus in a password box?
fn focus_is_password() -> bool {
    unsafe { automation().and_then(|u| u.GetFocusedElement()).and_then(|e| e.CurrentIsPassword()).map(|b| b.as_bool()).unwrap_or(false) }
}

// ---- the user takes over ---------------------------------------------------------------------

static TOOK_OVER: AtomicBool = AtomicBool::new(false);
static LAST_TAKEOVER: Mutex<Option<Instant>> = Mutex::new(None);

/// Where Kinora last put the cursor (the user's own moves are measured from here).
static ORIGIN_X: AtomicI32 = AtomicI32::new(0);
static ORIGIN_Y: AtomicI32 = AtomicI32::new(0);
/// Keys already down when the guard started (a held push-to-talk key is not taking over).
static HELD: Mutex<[bool; 256]> = Mutex::new([false; 256]);

fn set_origin(x: i32, y: i32) {
    ORIGIN_X.store(x, Ordering::SeqCst);
    ORIGIN_Y.store(y, Ordering::SeqCst);
}

unsafe extern "system" fn mouse_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(l.0 as *const MSLLHOOKSTRUCT) };
        if info.flags & LLMHF_INJECTED == 0 {
            let moved = w.0 as u32 == WM_MOUSEMOVE;
            let origin = (ORIGIN_X.load(Ordering::SeqCst), ORIGIN_Y.load(Ordering::SeqCst));
            // A button, the wheel, or a real move; jitter and stick drift are not.
            if !moved || logic::moved_too_far(origin, (info.pt.x, info.pt.y)) {
                TOOK_OVER.store(true, Ordering::SeqCst);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

unsafe extern "system" fn key_hook(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(l.0 as *const KBDLLHOOKSTRUCT) };
        let vk = info.vkCode;
        if info.flags.0 & LLKHF_INJECTED.0 == 0 && !logic::gamepad_key(vk) {
            let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let mut held = HELD.lock();
            let i = (vk & 0xFF) as usize;
            if !down {
                held[i] = false;
            } else if !held[i] {
                TOOK_OVER.store(true, Ordering::SeqCst);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, w, l) }
}

/// Watches the user's own mouse and keyboard while it lives.
struct Guard {
    thread: u32,
    join: Option<std::thread::JoinHandle<()>>,
}

impl Guard {
    fn start() -> Guard {
        TOOK_OVER.store(false, Ordering::SeqCst);
        unsafe {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            set_origin(p.x, p.y);
            let mut held = HELD.lock();
            for (vk, h) in held.iter_mut().enumerate() {
                *h = (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0;
            }
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let join = std::thread::Builder::new()
            .name("kinora-agent-takeover".into())
            .spawn(move || unsafe {
                physical_pixels();
                let m = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), None, 0).ok();
                let k = SetWindowsHookExW(WH_KEYBOARD_LL, Some(key_hook), None, 0).ok();
                let _ = tx.send(GetCurrentThreadId());
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {}
                if let Some(m) = m {
                    let _ = UnhookWindowsHookEx(m);
                }
                if let Some(k) = k {
                    let _ = UnhookWindowsHookEx(k);
                }
            })
            .ok();
        let thread = rx.recv_timeout(Duration::from_secs(2)).unwrap_or(0);
        Guard { thread, join }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if self.thread != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn took_over() -> bool {
    TOOK_OVER.load(Ordering::SeqCst)
}

/// Sleep in short slices; false = the user took over meanwhile.
fn pause(ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if took_over() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10).min(end.saturating_duration_since(Instant::now())));
    }
    !took_over()
}

// ---- input ---------------------------------------------------------------------------------

fn send(inputs: &[INPUT]) -> Result<(), String> {
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if n as usize == inputs.len() {
        Ok(())
    } else {
        Err("Windows blocked the input (a window running as administrator, or the lock screen, is in front)".into())
    }
}

fn mouse(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 { mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
    }
}

fn desk() -> (i32, i32, i32, i32) {
    unsafe { (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN)) }
}

fn move_to(x: i32, y: i32) -> INPUT {
    set_origin(x, y);
    let (ax, ay) = logic::absolute(x, y, desk());
    mouse(ax, ay, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, 0)
}

fn click(x: i32, y: i32, right: bool, double: bool) -> Result<(), String> {
    let (down, up) = if right { (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP) } else { (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP) };
    let mut v = vec![move_to(x, y), mouse(0, 0, down, 0), mouse(0, 0, up, 0)];
    if double {
        v.extend([mouse(0, 0, down, 0), mouse(0, 0, up, 0)]);
    }
    send(&v)
}

fn key_input(vk: u16, up: bool) -> INPUT {
    let mut f = KEYBD_EVENT_FLAGS(0);
    if logic::extended(vk) {
        f |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        f |= KEYEVENTF_KEYUP;
    }
    keyboard(vk, 0, f)
}

fn chord(c: &logic::Chord) -> Result<(), String> {
    let mut v: Vec<INPUT> = c.0.iter().map(|k| key_input(k.0, false)).collect();
    v.extend(c.0.iter().rev().map(|k| key_input(k.0, true)));
    send(&v)
}

/// Unicode typing (any language, independent of the keyboard layout), one character at a time:
/// some apps (Notepad) repeat characters that arrive in a burst. Stops if another window comes
/// to the front.
fn type_text(t: &str) -> Result<(), String> {
    let front = unsafe { GetForegroundWindow() };
    for ch in t.chars() {
        if unsafe { GetForegroundWindow() } != front {
            return Err("another window came to the front while typing: call look again".into());
        }
        let v: Vec<INPUT> = match ch {
            '\n' => vec![key_input(logic::VK_RETURN, false), key_input(logic::VK_RETURN, true)],
            '\r' => continue,
            '\t' => vec![key_input(logic::VK_TAB, false), key_input(logic::VK_TAB, true)],
            _ => {
                let mut buf = [0u16; 2];
                let units = ch.encode_utf16(&mut buf);
                let mut v: Vec<INPUT> = units.iter().map(|u| keyboard(0, *u, KEYEVENTF_UNICODE)).collect();
                v.extend(units.iter().map(|u| keyboard(0, *u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP)));
                v
            }
        };
        send(&v)?;
        if !pause(8) {
            return Ok(());
        }
    }
    Ok(())
}

fn scroll(at: Option<(i32, i32)>, lines: i32) -> Result<(), String> {
    let mut v = Vec::new();
    if let Some((x, y)) = at {
        v.push(move_to(x, y));
    }
    v.push(mouse(0, 0, MOUSEEVENTF_WHEEL, -lines * 120));
    send(&v)
}

// ---- act -----------------------------------------------------------------------------------

fn point(t: Target) -> Result<(i32, i32), String> {
    match t {
        Target::Point(x, y) => Ok((x, y)),
        Target::Element(id) => Ok(logic::centre(item(id)?.rect)),
    }
}

/// The name of what a click hits (for the "asks first" check and the confirmation sentence).
fn target_name(t: Target) -> Option<String> {
    match t {
        Target::Element(id) => item(id).ok().map(|i| i.name),
        Target::Point(x, y) => item_at(x, y).map(|i| i.name),
    }
}

/// A COM pointer moved to a helper thread (UI Automation client objects are free-threaded in
/// the multithreaded apartment both threads join).
struct Mta<T>(T);
// SAFETY: see above; the object is only used from MTA threads.
unsafe impl<T> Send for Mta<T> {}

/// What is under a click point now.
enum Under {
    /// The control was pressed through Invoke (the mouse did not move).
    Invoked,
    /// Go ahead with a mouse click.
    Click,
    /// Something that asks first is on top now.
    Blocked(String),
}

/// Check the element under `(x, y)` against the one from the look (`expected` name), and press
/// it through Invoke when `invoke` and it matches.
fn under(x: i32, y: i32, expected: &str, invoke: bool, allow_risky: bool) -> Under {
    let r = (|| -> windows::core::Result<Under> {
        unsafe {
            let uia = automation()?;
            let walker = uia.ControlViewWalker()?;
            let mut e = uia.ElementFromPoint(POINT { x, y })?;
            let mut names = Vec::new();
            for _ in 0..4 {
                let name = e.CurrentName().map(|b| b.to_string()).unwrap_or_default().trim().to_owned();
                if !expected.is_empty() && name == expected {
                    if invoke {
                        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
                            // Invoke can block until a dialog it opens closes: give it a moment, then go on.
                            let p = Mta(p);
                            let (tx, rx) = std::sync::mpsc::channel();
                            let _ = std::thread::Builder::new().name("kinora-agent-invoke".into()).spawn(move || {
                                let _com = crate::sysinfo::Com::init();
                                let p = p;
                                let _ = tx.send(p.0.Invoke().is_ok());
                            });
                            return Ok(match rx.recv_timeout(Duration::from_millis(600)) {
                                Ok(false) => Under::Click,
                                _ => Under::Invoked,
                            });
                        }
                    }
                    return Ok(Under::Click);
                }
                names.push(name);
                match walker.GetParentElement(&e) {
                    Ok(p) => e = p,
                    Err(_) => break,
                }
            }
            Ok(match names.into_iter().find(|n| logic::risky_label(n)) {
                Some(n) if !allow_risky => Under::Blocked(n),
                _ => Under::Click,
            })
        }
    })();
    r.unwrap_or(Under::Click)
}

/// Does this call need the user's OK first?
pub fn needs_ok(steps: &[Step]) -> bool {
    steps.iter().any(|s| match s {
        Step::Click { target, .. } => target_name(*target).is_some_and(|n| logic::risky_label(&n)),
        Step::Keys(cs) => cs.iter().any(logic::risky_chord),
        _ => false,
    })
}

static LAST_ACT: Mutex<Option<Instant>> = Mutex::new(None);

/// Run the steps; `confirmed` = the user allowed this exact call.
pub fn act(a: &Value, confirmed: bool) -> Res {
    if !enabled() {
        return Err(OFF.into());
    }
    if LAST_TAKEOVER.lock().is_some_and(|t| t.elapsed() < COOLDOWN) {
        return Err("the user just took over the mouse or keyboard: stop and ask them before doing more".into());
    }
    physical_pixels();
    let steps = logic::steps(a.get("steps").unwrap_or(&Value::Null))?;
    if !confirmed && needs_ok(&steps) {
        return Err(crate::NEEDS_CONFIRMATION.into());
    }
    let look_after = a.get("look_after").and_then(Value::as_bool).unwrap_or(true);
    {
        let mut last = LAST_ACT.lock();
        if last.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            services::notch_toast("\u{E99A}", &tr("Kinora is using your screen"), &tr("Move the mouse or press a key to take over"), 2500);
        }
        *last = Some(Instant::now());
    }
    let snap_hwnd = SNAP.lock().hwnd;
    let guard = Guard::start();
    let total = steps.len();
    let mut done = 0usize;
    let mut result: Result<(), String> = Ok(());
    for s in &steps {
        if took_over() {
            break;
        }
        let r = run_step(s, snap_hwnd, confirmed);
        if let Err(e) = r {
            result = Err(format!("step {} failed: {e}", done + 1));
            break;
        }
        done += 1;
        // Let the app react before the next step.
        let settle = match s {
            Step::Click { .. } | Step::Focus(_) => 80,
            Step::Keys(_) => 40,
            _ => 15,
        };
        if !pause(settle) {
            break;
        }
    }
    let user = took_over();
    drop(guard);
    if user {
        *LAST_TAKEOVER.lock() = Some(Instant::now());
        services::notch_toast("\u{E99A}", &tr("Kinora stopped"), &tr("You took over the mouse or keyboard"), 2500);
        return Err(format!("stopped after {done} of {total} steps: the user took over the mouse or keyboard. Do not continue; ask the user what to do"));
    }
    result?;
    let mut v = json!({"done": done});
    if look_after {
        std::thread::sleep(Duration::from_millis(150));
        let h = target_window(None)?;
        v["screen"] = look_at(h, None)?;
    }
    Ok(v)
}

fn run_step(s: &Step, snap_hwnd: isize, confirmed: bool) -> Result<(), String> {
    match s {
        Step::Click { target, right, double } => {
            if let Target::Element(_) = target {
                let h = HWND(snap_hwnd as *mut _);
                if snap_hwnd == 0 || !unsafe { IsWindow(Some(h)) }.as_bool() {
                    return Err("the window of the last look was closed: call look again".into());
                }
            }
            let (x, y) = point(*target)?;
            let (expected, role) = match target {
                Target::Element(id) => item(*id).map(|i| (i.name, i.role))?,
                Target::Point(..) => (String::new(), ""),
            };
            match under(x, y, &expected, !*right && !*double && logic::invokable(role), confirmed) {
                Under::Invoked => Ok(()),
                Under::Blocked(n) => Err(format!("“{}” is under that point now (it was not there at the last look): call look again", logic::cut(&n, 40))),
                Under::Click => click(x, y, *right, *double),
            }
        }
        Step::Type(t) => {
            if focus_is_password() {
                return Err("the text box in focus is a password box: Kinora never types into one. Ask the user to type it".into());
            }
            type_text(t)
        }
        Step::Keys(cs) => {
            for c in cs {
                chord(c)?;
                if !pause(20) {
                    break;
                }
            }
            Ok(())
        }
        Step::Scroll { target, lines } => {
            let at = match target {
                Some(t) => Some(point(*t)?),
                None => None,
            };
            scroll(at, *lines)
        }
        Step::Focus(t) => {
            let h = target_window(Some(t))?;
            if bring_to_front(h) {
                Ok(())
            } else {
                Err(format!("Windows did not let Kinora bring “{}” to the front", title(h)))
            }
        }
        Step::Wait(ms) => {
            pause(*ms as u64);
            Ok(())
        }
        Step::WaitTitle(t, ms) => {
            let want = t.to_lowercase();
            let end = Instant::now() + Duration::from_millis(*ms as u64);
            loop {
                if title(unsafe { GetForegroundWindow() }).to_lowercase().contains(&want) {
                    return Ok(());
                }
                if Instant::now() >= end {
                    return Err(format!("no window titled “{t}” came to the front within {ms} ms"));
                }
                if !pause(25) {
                    return Ok(());
                }
            }
        }
    }
}

// ---- describe --------------------------------------------------------------------------------

fn quoted(t: &str) -> String {
    format!("“{}”", logic::cut(t, 40))
}

/// One sentence for an `act` call (confirmation cards and the activity list).
pub fn describe_act(a: &Value) -> String {
    let Ok(steps) = logic::steps(a.get("steps").unwrap_or(&Value::Null)) else { return tr("Use the screen") };
    let phrase = |s: &Step| -> String {
        match s {
            Step::Click { target, right, double } => {
                let what = target_name(*target).filter(|n| !n.trim().is_empty()).map(|n| quoted(&n));
                match (what, right, double) {
                    (Some(w), true, _) => trf!("Right-click %ls", w),
                    (Some(w), _, true) => trf!("Double-click %ls", w),
                    (Some(w), _, _) => trf!("Click %ls", w),
                    (None, _, _) => match point(*target) {
                        Ok((x, y)) => trf!("Click at %d, %d", x, y),
                        Err(_) => tr("Click"),
                    },
                }
            }
            Step::Type(t) => trf!("Type %ls", quoted(t)),
            Step::Keys(_) => trf!("Press %ls", a_keys(a, s)),
            Step::Scroll { lines, .. } => {
                if *lines > 0 {
                    tr("Scroll down")
                } else {
                    tr("Scroll up")
                }
            }
            Step::Focus(t) => trf!("Switch to %ls", quoted(t)),
            Step::Wait(_) | Step::WaitTitle(..) => tr("Wait"),
        }
    };
    // Risky steps first, so the confirmation names what matters.
    let mut order: Vec<&Step> = steps.iter().filter(|s| needs_ok(std::slice::from_ref(*s))).collect();
    order.extend(steps.iter().filter(|s| !needs_ok(std::slice::from_ref(*s)) && !matches!(s, Step::Wait(_) | Step::WaitTitle(..))));
    let shown: Vec<String> = order.iter().take(3).map(|s| phrase(s)).collect();
    let rest = order.len().saturating_sub(3);
    let text = if shown.is_empty() { tr("Wait") } else { shown.join(", ") };
    if rest > 0 {
        trf!("%ls and %d more steps", text, rest)
    } else {
        text
    }
}

/// The `keys` text of a step (as the model wrote it).
fn a_keys(a: &Value, s: &Step) -> String {
    let Some(list) = a.get("steps").and_then(Value::as_array) else { return String::new() };
    let parsed = logic::steps(a.get("steps").unwrap_or(&Value::Null)).unwrap_or_default();
    parsed.iter().position(|p| p == s).and_then(|i| list[i].get("keys")).and_then(Value::as_str).unwrap_or("").to_owned()
}
