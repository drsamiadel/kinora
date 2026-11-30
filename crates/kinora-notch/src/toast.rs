//! Transient toasts (`services::notch_toast` for other tools, apps that flash for attention,
//! battery / charger notices, recording and mic-mute notices).

use std::collections::{HashMap, VecDeque};

use kinora_shell_core::gfx;
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{settings, shell, tr, trf, util};
use windows::core::GUID;
use windows::Win32::Foundation::{HANDLE, HWND, POINT, RECT};
use windows::Win32::System::Power::{RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsWindow, WindowFromPoint,
    DEVICE_NOTIFY_WINDOW_HANDLE,
};

use crate::island::with;
use crate::sys;
use crate::view::*;

/// GUID_BATTERY_PERCENTAGE_REMAINING
const BATTERY_PCT: GUID = GUID::from_u128(0xa7ad8041_b45a_4cae_87a3_eecbb468a9e1);

#[derive(Default)]
pub struct Toasts {
    q: VecDeque<ToastReq>,
    timer: TimerId,
    started: bool,
    pn: Option<HPOWERNOTIFY>,
    last_ac: Option<bool>,
    low_warned: bool,
    crit_warned: bool,
    last_flash: HashMap<isize, f64>,
}

fn battery_glyph(pct: u32) -> &'static str {
    const G: [&str; 11] = [
        "\u{E850}", "\u{E851}", "\u{E852}", "\u{E853}", "\u{E854}", "\u{E855}", "\u{E856}", "\u{E857}", "\u{E858}", "\u{E859}", "\u{E83F}",
    ];
    G[(pct / 10).min(10) as usize]
}

impl Toasts {
    pub fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        let host = runtime::host();
        self.pn = unsafe { RegisterPowerSettingNotification(HANDLE(host.0), &BATTERY_PCT, DEVICE_NOTIFY_WINDOW_HANDLE) }.ok();
        if let Some((ac, _)) = sys::battery() {
            self.last_ac = Some(ac);
        }
    }

    pub fn stop(&mut self) {
        if !self.started {
            return;
        }
        self.started = false;
        if let Some(pn) = self.pn.take() {
            unsafe {
                let _ = UnregisterPowerSettingNotification(pn);
            }
        }
        runtime::cancel(std::mem::take(&mut self.timer));
        self.q.clear();
        self.last_flash.clear();
    }

    /// Queue a toast (DND was already checked by the core).
    pub fn push(&mut self, t: ToastReq, c: &mut Ctl) {
        if !self.started {
            return;
        }
        // Same notice again (e.g. device flapping): replace instead of queueing.
        if let Some(i) = self.q.iter().position(|x| x.title == t.title && x.glyph == t.glyph) {
            self.q[i] = t;
            if i == 0 {
                self.begin(c);
            } else {
                c.redraw();
            }
            return;
        }
        if self.q.len() >= 6 {
            self.q.remove(1);
        }
        if t.important && self.q.front().is_some_and(|f| !f.important) {
            self.q.push_front(t);
            self.begin(c);
            return;
        }
        self.q.push_back(t);
        if self.q.len() == 1 {
            self.begin(c);
        } else {
            c.update();
        }
    }

    fn next(&mut self, c: &mut Ctl) {
        self.q.pop_front();
        self.begin(c);
    }

    fn begin(&mut self, c: &mut Ctl) {
        runtime::cancel(std::mem::take(&mut self.timer));
        let Some(front) = self.q.front() else {
            c.update();
            return;
        };
        let ms = front.ms.max(800);
        self.timer = runtime::after(ms, || {
            with(|n, c| {
                n.acts.toast.timer = TimerId(0);
                // Keep the toast while the pointer rests on it.
                let mut pt = POINT::default();
                let mut b = RECT::default();
                let over = c.is_showing(Act::Toast)
                    && unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(c.hwnd, &mut b).is_ok() && WindowFromPoint(pt) == c.hwnd };
                if over {
                    n.acts.toast.timer = runtime::after(1200, || {
                        with(|n, c| {
                            n.acts.toast.timer = TimerId(0);
                            n.acts.toast.next(c);
                        })
                    });
                    return;
                }
                n.acts.toast.next(c);
            })
        });
        c.peek(Act::Toast, ms);
        c.update();
    }

    fn click(&mut self, c: &mut Ctl) -> bool {
        let Some(f) = self.q.front().and_then(|t| t.click.clone()) else { return false };
        self.next(c);
        runtime::defer(move || f());
        true
    }

    /// Power changed (`"power"` event): charger and battery notices.
    pub fn power(&mut self, c: &mut Ctl) {
        if !self.started {
            return;
        }
        let Some((ac, pct)) = sys::battery() else { return };
        let low = settings::get_num("notch.battery.low", 20.0) as u32;
        if settings::get_bool("notch.battery", true) {
            match (self.last_ac, ac) {
                (Some(false), true) => c.toast(ToastReq::new("\u{E945}", tr("Charging"), trf!("%d%%", pct), 2600, false)),
                (Some(true), false) => c.toast(ToastReq::new(battery_glyph(pct), tr("On battery"), trf!("%d%% remaining", pct), 2600, false)),
                _ => {}
            }
            if !ac {
                if pct <= 10 && !self.crit_warned {
                    self.crit_warned = true;
                    self.low_warned = true;
                    c.toast(ToastReq::new("\u{E850}", tr("Battery critically low"), trf!("%d%% remaining. Plug in your charger.", pct), 8000, true));
                    sys::sound("SystemExclamation");
                } else if pct <= low && !self.low_warned {
                    self.low_warned = true;
                    c.toast(ToastReq::new(battery_glyph(pct), tr("Battery low"), trf!("%d%% remaining", pct), 6000, true));
                }
            }
        }
        if ac || pct > low + 3 {
            self.low_warned = false;
        }
        if ac || pct > 13 {
            self.crit_warned = false;
        }
        self.last_ac = Some(ac);
    }

    /// A window flashed its taskbar button.
    pub fn flash(&mut self, h: HWND, c: &mut Ctl) {
        if !self.started || !settings::get_bool("notch.flash", true) || h.is_invalid() {
            return;
        }
        unsafe {
            if !IsWindow(Some(h)).as_bool() || h == GetForegroundWindow() {
                return;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == GetCurrentProcessId() {
                return;
            }
        }
        let now = util::now();
        self.last_flash.retain(|k, t| unsafe { IsWindow(Some(HWND(*k as *mut _))).as_bool() } && now - *t <= 600.0);
        let key = h.0 as isize;
        if self.last_flash.get(&key).is_some_and(|t| now - *t < 30.0) {
            return;
        }
        self.last_flash.insert(key, now);
        let w = shell::find(h);
        let mut app = w.as_ref().map(|w| shell::display_name_for(&w.app_id)).unwrap_or_default();
        let title = match &w {
            Some(w) => w.title.clone(),
            None => {
                let mut b = [0u16; 256];
                let n = unsafe { GetWindowTextW(h, &mut b) }.max(0) as usize;
                String::from_utf16_lossy(&b[..n])
            }
        };
        if app.is_empty() {
            app = title.clone();
        }
        if app.is_empty() {
            return;
        }
        let hv = h.0 as isize;
        let mut t = ToastReq::new("\u{EA8F}", trf!("%ls needs attention", app), if title != app { title } else { String::new() }, 5000, false);
        t.click = Some(std::rc::Rc::new(move || {
            let h = HWND(hv as *mut _);
            if unsafe { IsWindow(Some(h)) }.as_bool() {
                shell::activate(h);
            }
        }));
        c.toast(t);
    }
}

const TOAST_MAX_W: f32 = 440.0;

/// Lines (1-3) the second line of a toast wraps to (long error messages).
fn text_lines(text: &str) -> f32 {
    let avail = TOAST_MAX_W - 36.0 - 52.0 - 26.0;
    (text_width(text, 12.0, false) / avail).ceil().clamp(1.0, 3.0)
}

impl Activity for Toasts {
    fn active(&self) -> bool {
        self.started && !self.q.is_empty()
    }
    fn urgency(&self) -> i32 {
        match self.q.front() {
            None => 0,
            Some(t) if t.important => URG_IMPORTANT + 5,
            Some(_) => URG_TOAST,
        }
    }
    fn cyclable(&self) -> bool {
        false
    }
    fn compact_width(&self) -> f32 {
        match self.q.front() {
            None => 160.0,
            Some(t) => (text_width(&t.title, 12.0, true) + 70.0).clamp(170.0, 320.0),
        }
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let Some(t) = self.q.front() else { return };
        let g = if t.glyph.is_empty() { "\u{E946}" } else { t.glyph.as_str() };
        let gc = if t.important { gfx::rgba(0xFF9F0A, a) } else { v.accent(a) };
        let fg = v.fg(a);
        v.icon(g, v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), gc, 13.0);
        v.label_b(&t.title, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
    }
    fn expanded_size(&self) -> (f32, f32) {
        let Some(t) = self.q.front() else { return (360.0, 72.0) };
        let w = text_width(&t.title, 14.0, true).max(text_width(&t.text, 12.0, false)) + 110.0;
        let h = if t.text.is_empty() { 64.0 } else { 62.0 + 16.0 * text_lines(&t.text) };
        (w.clamp(300.0, TOAST_MAX_W), h)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let Some(t) = self.q.front().cloned() else { return };
        v.region(1, r, Hit::Button);
        let cy = (r.top + r.bottom) / 2.0;
        let ic = v.mir(rc(r.left, cy - 20.0, r.left + 40.0, cy + 20.0), r);
        let bg = if t.important { gfx::rgba(0xFF9F0A, a * 0.9) } else { v.accent(a * 0.9) };
        v.fill_round(ic, 20.0, bg);
        let gc = if t.important { gfx::rgba(0xFFFFFF, a) } else { v.accent_text(a) };
        v.icon(if t.glyph.is_empty() { "\u{E946}" } else { &t.glyph }, ic, gc, 16.0);
        let (x, right) = (r.left + 52.0, r.right - 26.0);
        let (fg, dim) = (v.fg(a), v.dim(a));
        if t.text.is_empty() {
            v.label_b(&t.title, v.mir(rc(x, r.top, right, r.bottom), r), fg, 14.0);
        } else {
            let lines = text_lines(&t.text);
            let y0 = cy - (20.0 + 16.0 * lines) / 2.0 - 2.0;
            v.label_b(&t.title, v.mir(rc(x, y0, right, y0 + 20.0), r), fg, 14.0);
            let tr_ = v.mir(rc(x, y0 + 20.0, right, y0 + 24.0 + 16.0 * lines), r);
            v.label_ex(&t.text, tr_, dim, 12.0, false, kinora_shell_core::gfx::Align::Leading, lines > 1.0);
        }
        let close = v.mir(rc(r.right - 20.0, cy - 10.0, r.right, cy + 10.0), r);
        if v.hover(r) {
            v.button(2, close, "\u{E711}", 9.0, a, true);
        } else {
            v.region(2, close, Hit::Button);
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        if self.q.is_empty() {
            return;
        }
        if id == 1 && self.click(c) {
            return;
        }
        if id == 1 || id == 2 {
            self.next(c);
        }
    }
    fn on_compact_click(&mut self, c: &mut Ctl) -> bool {
        self.click(c)
    }
}
