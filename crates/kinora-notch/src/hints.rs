//! "Kinora can help": suggestion cards ([`services::show_hint`] provider). A card shows the
//! hint's icon, title and text with up to two action buttons (the first is the accent "Do it"),
//! "Not now" and "Don't show again". It opens by itself for [`SHOW_MS`] (longer while the
//! pointer rests on it); when it appears, a soft edge wave runs outward from the notch along the
//! top of the screen (`gfx::wave`, unless turned off, during a recording, or Windows animations
//! are off). The decision to show (cooldowns, rate limit, games…) is `kinora-hints`' engine.

use kinora_shell_core::gfx::{self, wave};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::services::Hint;
use kinora_shell_core::tr;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect, WindowFromPoint};

use crate::island::with;
use crate::view::*;

/// How long a card stays open without the pointer on it.
pub const SHOW_MS: u32 = 12_000;
/// Cards waiting at most.
const MAX_QUEUE: usize = 3;

const ID_DO: i32 = 1;
const ID_DO2: i32 = 2;
const ID_LATER: i32 = 3;
const ID_NEVER: i32 = 4;

#[derive(Default)]
pub struct HintCard {
    q: Vec<Hint>,
    timer: TimerId,
    /// The front card already played its wave.
    waved: bool,
}

impl HintCard {
    /// Queue a suggestion (already accepted by the engine), higher priority first.
    pub fn push(&mut self, h: Hint, c: &mut Ctl) {
        if let Some(i) = self.q.iter().position(|x| x.kind == h.kind && x.item == h.item) {
            self.q[i] = h;
            c.redraw();
            return;
        }
        let prios: Vec<i32> = self.q.iter().map(|x| x.priority).collect();
        // never jump in front of the card on screen
        let pos = kinora_hints::engine::insert_pos(&prios, h.priority).max(usize::from(!self.q.is_empty()));
        self.q.insert(pos.min(self.q.len()), h);
        self.q.truncate(MAX_QUEUE);
        if self.q.len() == 1 || pos == 0 {
            self.begin(c);
        } else {
            c.update();
        }
    }

    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.timer));
        self.q.clear();
    }

    fn next(&mut self, c: &mut Ctl) {
        if !self.q.is_empty() {
            self.q.remove(0);
        }
        self.begin(c);
    }

    fn begin(&mut self, c: &mut Ctl) {
        runtime::cancel(std::mem::take(&mut self.timer));
        self.waved = false;
        if self.q.is_empty() {
            c.update();
            return;
        }
        self.timer = runtime::after(SHOW_MS, || with(|n, c| n.acts.hint.timeout(c)));
        c.peek(Act::Hint, SHOW_MS);
        c.update();
        self.wave(c);
    }

    /// Time is up: keep it while the pointer rests on the notch, else go on.
    fn timeout(&mut self, c: &mut Ctl) {
        self.timer = TimerId(0);
        let mut pt = POINT::default();
        let mut b = RECT::default();
        let over = c.is_showing(Act::Hint)
            && unsafe { GetCursorPos(&mut pt).is_ok() && GetWindowRect(c.hwnd, &mut b).is_ok() && WindowFromPoint(pt) == c.hwnd };
        if over {
            self.timer = runtime::after(1500, || with(|n, c| n.acts.hint.timeout(c)));
            c.peek(Act::Hint, 1800);
            return;
        }
        self.next(c);
    }

    /// The soft edge wave, outward from the notch.
    fn wave(&mut self, c: &mut Ctl) {
        if self.waved || !kinora_hints::wave_enabled() {
            return;
        }
        self.waved = true;
        let hwnd = c.hwnd;
        let half_units = self.expanded_size().0 / 2.0 + 8.0;
        runtime::defer(move || {
            let mut b = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut b) }.is_err() {
                return;
            }
            let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let half = (half_units * gfx::dpi_scale_for(mon) * ui()).round() as i32;
            let cx = (b.left + b.right) / 2;
            wave::edge_wave(wave::WaveKind::Top { from: Some((cx - half, cx + half)) }, mon);
        });
    }

    fn act(&mut self, c: &mut Ctl, id: i32) {
        let Some(h) = self.q.first().cloned() else { return };
        match id {
            ID_DO | ID_DO2 => {
                let i = (id - ID_DO) as usize;
                if let Some((_, a)) = h.actions.get(i).cloned() {
                    self.next(c);
                    runtime::defer(move || a.run());
                    return;
                }
            }
            ID_NEVER => {
                let kind = h.kind.clone();
                runtime::defer(move || kinora_hints::never_show(&kind));
            }
            _ => {}
        }
        self.next(c);
    }

    /// Buttons of the front card: `(id, label, accent)`.
    fn buttons(h: &Hint) -> Vec<(i32, String, bool)> {
        let mut v: Vec<(i32, String, bool)> = h.actions.iter().take(2).enumerate().map(|(i, (l, _))| (ID_DO + i as i32, l.clone(), i == 0)).collect();
        v.push((ID_LATER, tr("Not now"), false));
        v
    }
}

fn chip_w(label: &str) -> f32 {
    text_width(label, 12.0, false) + 36.0
}

impl Activity for HintCard {
    fn active(&self) -> bool {
        !self.q.is_empty()
    }
    fn urgency(&self) -> i32 {
        if self.q.is_empty() {
            0
        } else {
            URG_TOAST - 5
        }
    }
    fn cyclable(&self) -> bool {
        false
    }
    fn compact_width(&self) -> f32 {
        match self.q.first() {
            None => 160.0,
            Some(h) => (text_width(&h.title, 12.0, true) + 70.0).clamp(170.0, 320.0),
        }
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let Some(h) = self.q.first() else { return };
        let ac = v.accent(a);
        let fg = v.fg(a);
        v.icon(&h.glyph, v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), ac, 13.0);
        v.label_b(&h.title, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
    }
    fn expanded_size(&self) -> (f32, f32) {
        let Some(h) = self.q.first() else { return (360.0, 96.0) };
        // "Don't show again" sits in the top corner, next to the title; the bottom row only
        // holds the action buttons, so it never runs out of the card.
        let never = text_width(&tr("Don't show again"), 11.0, false) + 16.0;
        let text = (text_width(&h.title, 14.0, true) + never).max(text_width(&h.text, 12.0, false)) + 70.0;
        let row: f32 = HintCard::buttons(h).iter().map(|(_, l, _)| chip_w(l) + 8.0).sum::<f32>() + 8.0;
        (text.max(row).clamp(340.0, 520.0), 96.0)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let Some(h) = self.q.first().cloned() else { return };
        // header: icon, title, text
        let ic = v.mir(rc(r.left, r.top + 2.0, r.left + 38.0, r.top + 40.0), r);
        let bg = v.accent(a * 0.9);
        v.fill_round(ic, 19.0, bg);
        let gc = v.accent_text(a);
        v.icon(&h.glyph, ic, gc, 16.0);
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        // "Don't show again": a small link in the top corner.
        let never = tr("Don't show again");
        let nw = text_width(&never, 11.0, false) + 12.0;
        let nr = v.mir(rc(r.right - nw, r.top, r.right, r.top + 20.0), r);
        v.region(ID_NEVER, nr, Hit::Button);
        let col = if v.hover(nr) { dim } else { faint };
        v.label_ex(&never, nr, col, 11.0, false, kinora_shell_core::gfx::Align::Center, false);
        let (x, right) = (r.left + 50.0, r.right - nw - 6.0);
        v.label_b(&h.title, v.mir(rc(x, r.top, right, r.top + 21.0), r), fg, 14.0);
        let right = r.right - 4.0;
        if !h.text.is_empty() {
            v.label(&h.text, v.mir(rc(x, r.top + 21.0, right, r.top + 40.0), r), dim, 12.0);
        }
        // buttons row
        let (y0, y1) = (r.bottom - 30.0, r.bottom - 2.0);
        let mut bx = r.left;
        for (id, label, accent) in HintCard::buttons(&h) {
            let w = chip_w(&label);
            let br = v.mir(rc(bx, y0, bx + w, y1), r);
            v.chip(id, br, None, &label, a, accent);
            bx += w + 8.0;
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        self.act(c, id);
    }
}
