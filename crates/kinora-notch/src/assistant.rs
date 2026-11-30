//! The assistant card ("Ask Kinora", `kinora-assistant`): talk (Arabic / English, recognised on
//! this PC) or type a request; Kinora answers and uses its tools.
//!
//! States (from [`kinora_assistant::snapshot`]): **Ready** (the "Ask Kinora…" field, the mic
//! button, what is missing: a speech model / an AI provider), **Listening** (live level meter and
//! transcript, Done / Cancel), **Recognising**, **Working** (the steps list: a spinner, then a
//! check or a cross per tool call), **Confirm** (the action as a sentence, big Yes / No — a risky
//! tool never runs without Yes), **Answer** (scrollable text, Copy, the "Ask more…" field and the
//! mic for a follow-up) and **Error** (the message with "Download a speech model" / "Set up an AI
//! provider" / "Try again").
//!
//! Opened by the hotkey (`assistant.hotkey`, handled by `kinora-assistant`, which emits
//! `"assistant.open"`), the mic button of the open clock, the quick action `"assistant"` and
//! `kinora.exe --ask`. Phase changes arrive as `"assistant.changed"`; while the card is on
//! screen and something runs it repaints on a short timer (meter, spinner). A soft edge wave
//! (`gfx::wave`, the "Kinora can help" wave setting) plays when it opens. Arabic is RTL.

use kinora_assistant::agent::StepState;
use kinora_assistant::{Fix, Phase, Snapshot};
use kinora_shell_core::gfx::{self, wave, Align, TextStyle};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{services, settings, tr, trf, util};
use windows::Win32::Foundation::{HGLOBAL, HWND, RECT};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::island::with;
use crate::quran::spinner;
use crate::view::*;

/// Microphone glyph (also the quick action's).
pub const GLYPH: &str = "\u{E720}";

const CF_UNICODETEXT: u32 = 13;
const MAX_INPUT: usize = 1000;
const W: f32 = 440.0;
const HEAD: f32 = 26.0;
const GAP: f32 = 8.0;
const ROW: f32 = 22.0;
const BTN_H: f32 = 28.0;
const FIELD_H: f32 = 32.0;
/// Answer box height limits.
const ANS_MIN: f32 = 22.0;
const ANS_MAX: f32 = 170.0;
const MAX_STEPS_SHOWN: usize = 5;
/// The island's inset of an expanded card's content (see `island.rs`, `paint_activity`), plus
/// a little air so the last row does not touch the rounded edge.
const CARD_PAD_TOP: f32 = 12.0;
const CARD_PAD_BOTTOM: f32 = 16.0;

const ID_CLOSE: i32 = 1;
const ID_MIC: i32 = 2;
const ID_FIELD: i32 = 3;
const ID_SEND: i32 = 4;
const ID_STOP: i32 = 5;
const ID_CANCEL: i32 = 6;
const ID_YES: i32 = 7;
const ID_NO: i32 = 8;
const ID_COPY: i32 = 9;
const ID_FIX: i32 = 10;
const ID_RETRY: i32 = 11;

#[derive(Default)]
pub struct Assistant {
    /// The card is open (Ready shows only while open).
    open: bool,
    snap: Snapshot,
    input: String,
    /// Answer scroll offset (units) and the content's height.
    scroll: f32,
    content_h: f32,
    tick: TimerId,
    shown: bool,
    shown_exp: bool,
    /// "Copied" feedback until this time.
    copied_until: f64,
    /// The wave already played for this opening.
    waved: bool,
}

/// Open the card with the field focused (quick action).
pub fn open(c: &mut Ctl) {
    c.run(|n, c| n.acts.assistant.show(c, true));
}

/// Open the card and start listening (mic button of the clock).
pub fn open_listening(c: &mut Ctl) {
    c.run(|n, c| {
        n.acts.assistant.show(c, false);
        kinora_assistant::listen();
        n.acts.assistant.refresh(c);
    });
}

fn clipboard_text(hwnd: HWND) -> Option<String> {
    // SAFETY: the clipboard is opened, read and closed on this thread; the global memory is
    // locked only while copying.
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT).is_err() || OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let mut out = None;
        if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if !p.is_null() {
                out = Some(util::from_pwstr(p));
                let _ = GlobalUnlock(g);
            }
        }
        let _ = CloseClipboard();
        out
    }
}

fn is_arabic(s: &str) -> bool {
    kinora_assistant::prompt::is_arabic(s)
}

/// Text alignment for content in another direction than the UI (an Arabic answer in an
/// English UI reads from the right, and the other way round).
fn content_align(v: &View, s: &str) -> Align {
    if is_arabic(s) != v.rtl() {
        Align::Trailing
    } else {
        Align::Leading
    }
}

fn wrapped(size: f32) -> TextStyle {
    let mut st = TextStyle::new(size);
    st.wrap = true;
    st.vcenter = false;
    st.ellipsis = false;
    st
}

fn chip_w(t: &str, glyph: bool) -> f32 {
    text_width(t, 12.0, false) + if glyph { 46.0 } else { 28.0 }
}

impl Assistant {
    /// Open the card. `focus`: the user is at the notch (quick action), so the field may take the
    /// keyboard; never for the hotkey, `--ask` or a phase change (no focus stealing from a game).
    fn show(&mut self, c: &mut Ctl, focus: bool) {
        if !kinora_assistant::enabled() {
            c.toast(ToastReq::new(GLYPH, tr("The assistant is off"), tr("Turn it on in Settings → Assistant."), 4000, false));
            return;
        }
        let was_open = self.open;
        self.open = true;
        self.snap = kinora_assistant::snapshot();
        self.scroll = 0.0;
        c.select(Act::Assistant);
        c.stick(true);
        if focus && matches!(self.snap.phase, Phase::Idle | Phase::Answer | Phase::Error) {
            c.focus_text(Act::Assistant, ID_FIELD);
        }
        if !was_open {
            self.waved = false;
            self.wave(c);
        }
        c.update();
        c.redraw();
        self.schedule();
    }

    /// `"assistant.open"`: `"listen"`, `"ask"` or `"show"`.
    pub fn on_open(&mut self, payload: &str, c: &mut Ctl) {
        let _ = payload;
        self.show(c, false);
    }

    /// `"assistant.changed"`: a new phase.
    pub fn on_changed(&mut self, c: &mut Ctl) {
        let before = self.snap.phase;
        self.refresh(c);
        let now = self.snap.phase;
        if now != before {
            self.scroll = 0.0;
            if now != Phase::Idle {
                self.open = true;
                c.select(Act::Assistant);
                c.stick(true);
            }
            if matches!(now, Phase::Confirm | Phase::Answer | Phase::Error) {
                c.peek(Act::Assistant, 8000);
            }
        }
        c.update();
        c.redraw();
        self.schedule();
    }

    fn refresh(&mut self, c: &mut Ctl) {
        self.snap = kinora_assistant::snapshot();
        c.redraw();
    }

    fn close(&mut self, c: &mut Ctl) {
        kinora_assistant::reset();
        self.snap = Snapshot::default();
        self.open = false;
        self.input.clear();
        c.stick(false);
        c.blur_text();
        c.update();
        self.schedule();
    }

    /// Repaint while something moves on screen (meter, spinner).
    fn schedule(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        let ms = match self.snap.phase {
            Phase::Listening => 50,
            Phase::Transcribing | Phase::Thinking => 80,
            _ => return,
        };
        if !self.shown {
            return;
        }
        self.tick = runtime::after(ms, || {
            with(|n, c| {
                n.acts.assistant.tick = TimerId(0);
                n.acts.assistant.refresh(c);
                n.acts.assistant.schedule();
            })
        });
    }

    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
    }

    /// The soft edge wave, outward from the notch (same as the hint cards).
    fn wave(&mut self, c: &mut Ctl) {
        if self.waved || !kinora_hints::wave_enabled() {
            return;
        }
        self.waved = true;
        let hwnd = c.hwnd;
        let half_units = W / 2.0 + 8.0;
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

    fn submit(&mut self, c: &mut Ctl) {
        let t = self.input.trim().to_owned();
        if t.is_empty() {
            return;
        }
        self.input.clear();
        kinora_assistant::ask(&t);
        self.refresh(c);
        self.schedule();
    }

    /// What to say when something is missing before a request can run.
    fn missing(&self) -> Option<(String, Fix)> {
        if let Some(m) = kinora_assistant::provider_missing() {
            return Some((tr(m), Fix::SetupAi));
        }
        if !kinora_assistant::has_speech_model() {
            return Some((tr("No speech model on this PC yet: typed requests work, talking needs one."), Fix::DownloadModel));
        }
        None
    }

    /// Answer plus the results that stayed on this PC.
    fn answer_text(&self) -> String {
        let mut s = if self.snap.answer.trim().is_empty() { tr("Done.") } else { self.snap.answer.clone() };
        for st in &self.snap.steps {
            if let Some(p) = &st.preview {
                s.push_str("\n\n");
                s.push_str(&trf!("%s (not sent to the AI):", st.title));
                s.push('\n');
                s.push_str(p);
            }
        }
        s
    }

    fn answer_h(&self) -> f32 {
        let (_, h) = gfx::measure(&self.answer_text(), W - 8.0, &wrapped(13.0));
        h
    }

    fn body_h(&self) -> f32 {
        let s = &self.snap;
        match s.phase {
            Phase::Idle => FIELD_H + 6.0 + 18.0 + if self.missing().is_some() { GAP + BTN_H } else { 0.0 },
            Phase::Listening => 36.0 + 6.0 + 36.0 + GAP + BTN_H,
            Phase::Transcribing => 40.0 + GAP + BTN_H,
            Phase::Thinking => 18.0 + 6.0 + ROW * s.steps.len().clamp(1, MAX_STEPS_SHOWN) as f32 + GAP + BTN_H,
            Phase::Confirm => 18.0 + 6.0 + 16.0 + 44.0 + 6.0 + 16.0 + GAP + 32.0,
            Phase::Answer => 18.0 + 6.0 + self.answer_h().clamp(ANS_MIN, ANS_MAX) + GAP + FIELD_H,
            Phase::Error => 40.0 + if s.detail.is_empty() { 0.0 } else { 18.0 } + GAP + BTN_H + GAP + FIELD_H,
        }
    }

    fn title(&self) -> String {
        match self.snap.phase {
            Phase::Idle => tr("Ask Kinora"),
            Phase::Listening => tr("Listening…"),
            Phase::Transcribing => tr("Recognising speech…"),
            Phase::Thinking => tr("Working on it…"),
            Phase::Confirm => tr("Confirm this action"),
            Phase::Answer => tr("Kinora"),
            Phase::Error => tr("Something went wrong"),
        }
    }

    // ---- painting ----

    fn paint_header(&mut self, v: &mut View, r: Rect, a: f32) {
        let ic = v.mir(rc(r.left, r.top + 1.0, r.left + 24.0, r.top + 25.0), r);
        let busy = matches!(self.snap.phase, Phase::Transcribing | Phase::Thinking);
        let warn = self.snap.phase == Phase::Confirm;
        let bg = if warn { gfx::rgba(0xFF9F0A, a) } else { v.accent(a) };
        v.fill_round(ic, 12.0, bg);
        if busy {
            spinner(v, (ic.left + ic.right) / 2.0, (ic.top + ic.bottom) / 2.0, 6.0, 0xFFFFFF, a);
        } else {
            let g = match self.snap.phase {
                Phase::Confirm => "\u{E7BA}",
                Phase::Error => "\u{E783}",
                Phase::Answer => "\u{E8BD}",
                _ => GLYPH,
            };
            let gc = v.accent_text(a);
            v.icon(g, ic, gc, 12.0);
        }
        let fg = v.fg(a);
        v.label_b(&self.title(), v.mir(rc(r.left + 32.0, r.top, r.right - 34.0, r.top + HEAD), r), fg, 13.0);
        v.button(ID_CLOSE, v.mir(rc(r.right - 26.0, r.top, r.right, r.top + HEAD), r), "\u{E8BB}", 10.0, a, false);
    }

    /// The "Ask Kinora…" field with the send / mic buttons (trailing).
    fn paint_field(&mut self, v: &mut View, row: Rect, r: Rect, placeholder: &str, a: f32, copy: bool) {
        let mut right = row.right;
        // mic
        let mr = v.mir(rc(right - FIELD_H, row.top, right, row.bottom), r);
        v.region(ID_MIC, mr, Hit::Button);
        let k = if v.pressed(ID_MIC) { 0.75 } else if v.hover(mr) { 0.9 } else { 1.0 };
        let bg = v.accent(a * k);
        v.fill_round(mr, FIELD_H / 2.0, bg);
        let gc = v.accent_text(a);
        v.icon(GLYPH, mr, gc, 13.0);
        right -= FIELD_H + 6.0;
        if copy {
            let cr = v.mir(rc(right - FIELD_H, row.top, right, row.bottom), r);
            let copied = util::now() < self.copied_until;
            v.button(ID_COPY, cr, if copied { "\u{E73E}" } else { "\u{E8C8}" }, 12.0, a, true);
            right -= FIELD_H + 6.0;
        }
        if !self.input.trim().is_empty() {
            let sr = v.mir(rc(right - FIELD_H, row.top, right, row.bottom), r);
            v.button(ID_SEND, sr, if v.rtl() { "\u{E72B}" } else { "\u{E724}" }, 12.0, a, true);
            right -= FIELD_H + 6.0;
        }
        let fr = v.mir(rc(row.left, row.top, right, row.bottom), r);
        let input = self.input.clone();
        v.field(ID_FIELD, fr, &input, placeholder, a);
    }

    fn paint_question(&self, v: &mut View, y: f32, r: Rect, a: f32) {
        let q = if self.snap.question.is_empty() { self.snap.heard.clone() } else { self.snap.question.clone() };
        if q.is_empty() {
            return;
        }
        let dim = v.dim(a);
        let al = content_align(v, &q);
        v.label_ex(&format!("“{q}”"), rc(r.left, y, r.right, y + 18.0), dim, 12.0, false, al, false);
    }

    fn paint_ready(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        let row = rc(r.left, y, r.right, y + FIELD_H);
        self.paint_field(v, row, r, &tr("Ask Kinora…"), a, false);
        let y = row.bottom + 6.0;
        let faint = v.faint(a);
        let hk = settings::get_str(kinora_assistant::keys::HOTKEY, kinora_assistant::DEFAULT_HOTKEY);
        let hint = if hk.trim().is_empty() { tr("Speak or type, in Arabic or English.") } else { trf!("Speak or type, in Arabic or English. Shortcut: %s", hk) };
        v.label(&hint, v.mir(rc(r.left + 4.0, y, r.right, y + 18.0), r), faint, 11.0);
        if let Some((msg, fix)) = self.missing() {
            let y = y + 18.0 + GAP;
            let label = match fix {
                Fix::DownloadModel => tr("Download a speech model"),
                Fix::SetupAi => tr("Set up an AI provider"),
            };
            let w = chip_w(&label, true);
            let glyph = if fix == Fix::DownloadModel { "\u{E896}" } else { "\u{E713}" };
            v.chip(ID_FIX, v.mir(rc(r.right - w, y, r.right, y + BTN_H), r), Some(glyph), &label, a, true);
            let dim = v.dim(a);
            v.label(&msg, v.mir(rc(r.left + 4.0, y, r.right - w - 8.0, y + BTN_H), r), dim, 11.0);
        }
    }

    fn paint_meter(&self, v: &mut View, bx: Rect, a: f32) {
        let n = 28usize;
        let lv = &self.snap.levels;
        let gap = 3.0;
        let bw = ((bx.right - bx.left) - gap * (n as f32 - 1.0)) / n as f32;
        let cy = (bx.top + bx.bottom) / 2.0;
        let full = (bx.bottom - bx.top) / 2.0;
        for i in 0..n {
            // newest at the trailing end
            let src = lv.len() as isize - (n - i) as isize;
            let l = if src >= 0 { lv[src as usize] } else { 0.0 };
            let h = (2.0 + full * (l * 9.0).sqrt().min(1.0)).min(full);
            let x = bx.left + i as f32 * (bw + gap);
            let br = v.mir(rc(x, cy - h, x + bw, cy + h), bx);
            let c = v.accent(a * (0.45 + 0.55 * (h / full)));
            v.fill_round(br, bw / 2.0, c);
        }
    }

    fn paint_listening(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        let meter = rc(r.left + 40.0, y, r.right - 40.0, y + 36.0);
        self.paint_meter(v, meter, a);
        let y = meter.bottom + 6.0;
        let heard = self.snap.heard.clone();
        let tr_ = rc(r.left, y, r.right, y + 36.0);
        if heard.is_empty() {
            let dim = v.dim(a);
            v.label_ex(&tr("Speak now…"), tr_, dim, 13.0, false, Align::Center, false);
        } else {
            let fg = v.fg(a);
            let mut st = wrapped(13.0);
            st.align = Align::Center;
            v.c.text(&heard, tr_, fg, &st);
        }
        let y = tr_.bottom + GAP;
        let done = tr("Done");
        let dw = chip_w(&done, true);
        v.chip(ID_STOP, v.mir(rc(r.left, y, r.left + dw, y + BTN_H), r), Some("\u{E71A}"), &done, a, true);
        let cancel = tr("Cancel");
        let cw = chip_w(&cancel, false);
        v.chip(ID_CANCEL, v.mir(rc(r.left + dw + 8.0, y, r.left + dw + 8.0 + cw, y + BTN_H), r), None, &cancel, a, false);
        let hint = if self.snap.holding { tr("Release the shortcut when you are done") } else { tr("Stops by itself when you pause") };
        let faint = v.faint(a);
        v.label_ex(&hint, v.mir(rc(r.left + dw + cw + 24.0, y, r.right, y + BTN_H), r), faint, 11.0, false, Align::Trailing, false);
    }

    fn paint_transcribing(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        let heard = self.snap.heard.clone();
        let tr_ = rc(r.left, y, r.right, y + 40.0);
        let dim = v.dim(a);
        let mut st = wrapped(13.0);
        st.align = Align::Center;
        let t = if heard.is_empty() { tr("Turning your words into text on this PC…") } else { heard };
        v.c.text(&t, tr_, dim, &st);
        let y = tr_.bottom + GAP;
        let cancel = tr("Cancel");
        v.chip(ID_CANCEL, v.mir(rc(r.left, y, r.left + chip_w(&cancel, false), y + BTN_H), r), None, &cancel, a, false);
    }

    fn paint_thinking(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        self.paint_question(v, y, r, a);
        let mut y = y + 18.0 + 6.0;
        let steps = &self.snap.steps;
        let (fg, dim) = (v.fg(a), v.dim(a));
        if steps.is_empty() {
            spinner(v, v.mir(rc(r.left, y, r.left + 20.0, y + ROW), r).left + 10.0, y + ROW / 2.0, 5.0, 0xFFFFFF, a);
            v.label(&tr("Thinking…"), v.mir(rc(r.left + 26.0, y, r.right, y + ROW), r), dim, 12.0);
            y += ROW;
        } else {
            let first = steps.len().saturating_sub(MAX_STEPS_SHOWN);
            for st in steps.iter().skip(first) {
                let ic = v.mir(rc(r.left, y, r.left + 20.0, y + ROW), r);
                match st.state {
                    StepState::Running => spinner(v, (ic.left + ic.right) / 2.0, y + ROW / 2.0, 5.0, 0xFFFFFF, a),
                    StepState::Done => v.icon("\u{E73E}", ic, gfx::rgba(0x30D158, a), 11.0),
                    StepState::Failed => v.icon("\u{E711}", ic, gfx::rgba(0xFF453A, a), 10.0),
                    StepState::Declined => v.icon("\u{E711}", ic, dim, 10.0),
                }
                let col = if st.state == StepState::Running { fg } else { dim };
                v.label(&st.title, v.mir(rc(r.left + 26.0, y, r.right, y + ROW), r), col, 12.0);
                y += ROW;
            }
        }
        let y = y + GAP;
        let cancel = tr("Cancel");
        v.chip(ID_CANCEL, v.mir(rc(r.left, y, r.left + chip_w(&cancel, false), y + BTN_H), r), None, &cancel, a, false);
    }

    fn paint_confirm(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        self.paint_question(v, y, r, a);
        let y = y + 18.0 + 6.0;
        let faint = v.faint(a);
        v.label(&tr("Kinora wants to:"), v.mir(rc(r.left, y, r.right, y + 16.0), r), faint, 11.0);
        let y = y + 16.0;
        let fg = v.fg(a);
        let mut st = wrapped(14.0).bold();
        st.align = content_align(v, &self.snap.confirm);
        let t = self.snap.confirm.clone();
        v.c.text(&t, rc(r.left, y, r.right, y + 44.0), fg, &st);
        let y = y + 44.0 + 6.0;
        v.label(&tr("Nothing happens unless you press Yes."), v.mir(rc(r.left, y, r.right, y + 16.0), r), faint, 11.0);
        let y = y + 16.0 + GAP;
        let (yes, no) = (tr("Yes"), tr("No"));
        let yw = chip_w(&yes, true).max(110.0);
        let nw = chip_w(&no, true).max(90.0);
        v.chip(ID_YES, v.mir(rc(r.left, y, r.left + yw, y + 32.0), r), Some("\u{E73E}"), &yes, a, true);
        v.chip(ID_NO, v.mir(rc(r.left + yw + 10.0, y, r.left + yw + 10.0 + nw, y + 32.0), r), Some("\u{E711}"), &no, a, false);
    }

    fn paint_answer(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        self.paint_question(v, y, r, a);
        let y = y + 18.0 + 6.0;
        let text = self.answer_text();
        let mut st = wrapped(13.0);
        st.align = content_align(v, &self.snap.answer);
        let (_, h) = gfx::measure(&text, W - 8.0, &st);
        self.content_h = h;
        let box_h = h.clamp(ANS_MIN, ANS_MAX);
        let bx = rc(r.left, y, r.right, y + box_h);
        self.scroll = self.scroll.clamp(0.0, (h - box_h).max(0.0));
        let fg = v.fg(a);
        v.c.push_clip(bx);
        v.c.text(&text, rc(bx.left, bx.top - self.scroll, bx.right - 8.0, bx.top - self.scroll + h + 4.0), fg, &st);
        v.c.pop_clip();
        if h > box_h + 1.0 {
            // scroll indicator
            let track = v.mir(rc(bx.right - 3.0, bx.top, bx.right, bx.bottom), bx);
            let th = (box_h * box_h / h).max(14.0);
            let ty = track.top + (box_h - th) * self.scroll / (h - box_h);
            let tc = v.fill(a * 0.6);
            v.fill_round(track, 1.5, tc);
            let fc = v.faint(a * 1.6);
            v.fill_round(rc(track.left, ty, track.right, ty + th), 1.5, fc);
        }
        let y = bx.bottom + GAP;
        self.paint_field(v, rc(r.left, y, r.right, y + FIELD_H), r, &tr("Ask more…"), a, true);
    }

    fn paint_error(&mut self, v: &mut View, r: Rect, y: f32, a: f32) {
        let fg = v.fg(a);
        let msg = tr(&self.snap.error);
        let st = wrapped(13.0);
        v.c.text(&msg, rc(r.left, y, r.right, y + 40.0), fg, &st);
        let mut y = y + 40.0;
        if !self.snap.detail.is_empty() {
            let faint = v.faint(a);
            v.label(&self.snap.detail, v.mir(rc(r.left, y, r.right, y + 18.0), r), faint, 11.0);
            y += 18.0;
        }
        y += GAP;
        let mut x = r.left;
        if let Some(fix) = self.snap.fix {
            let label = match fix {
                Fix::DownloadModel => tr("Download a speech model"),
                Fix::SetupAi => tr("Set up an AI provider"),
            };
            let w = chip_w(&label, true);
            let glyph = if fix == Fix::DownloadModel { "\u{E896}" } else { "\u{E713}" };
            v.chip(ID_FIX, v.mir(rc(x, y, x + w, y + BTN_H), r), Some(glyph), &label, a, true);
            x += w + 8.0;
        }
        if !self.snap.question.is_empty() && self.snap.fix.is_none() {
            let t = tr("Try again");
            let w = chip_w(&t, true);
            v.chip(ID_RETRY, v.mir(rc(x, y, x + w, y + BTN_H), r), Some("\u{E72C}"), &t, a, false);
        }
        let y = y + BTN_H + GAP;
        self.paint_field(v, rc(r.left, y, r.right, y + FIELD_H), r, &tr("Ask Kinora…"), a, false);
    }
}

impl Activity for Assistant {
    fn active(&self) -> bool {
        self.open || self.snap.phase != Phase::Idle
    }
    fn urgency(&self) -> i32 {
        match self.snap.phase {
            // A question is waiting: show it even over full-screen apps.
            Phase::Confirm => URG_IMPORTANT,
            Phase::Listening | Phase::Transcribing => URG_TOAST + 10,
            _ => 0,
        }
    }
    fn cyclable(&self) -> bool {
        false
    }
    fn compact_width(&self) -> f32 {
        let t = match self.snap.phase {
            Phase::Answer => self.snap.answer.lines().next().unwrap_or("").chars().take(40).collect(),
            Phase::Thinking => self.snap.steps.last().map(|s| s.title.clone()).unwrap_or_else(|| self.title()),
            _ => self.title(),
        };
        (text_width(&t, 12.0, false) + 60.0).clamp(190.0, 320.0)
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let ic = v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r);
        let (fg, dim) = (v.fg(a), v.dim(a));
        match self.snap.phase {
            Phase::Transcribing | Phase::Thinking => spinner(v, (ic.left + ic.right) / 2.0, (ic.top + ic.bottom) / 2.0, 5.0, 0xFFFFFF, a),
            Phase::Confirm => v.icon("\u{E7BA}", ic, gfx::rgba(0xFF9F0A, a), 13.0),
            Phase::Error => v.icon("\u{E783}", ic, gfx::rgba(0xFF453A, a), 13.0),
            _ => {
                let ac = v.accent(a);
                v.icon(GLYPH, ic, ac, 13.0);
            }
        }
        let tr_ = v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r);
        match self.snap.phase {
            Phase::Listening => {
                // a small live meter beside the label
                let mr = v.mir(rc(r.right - 46.0, r.top + 6.0, r.right, r.bottom - 6.0), r);
                self.paint_meter(v, mr, a);
                v.label(&tr("Listening…"), v.mir(rc(r.left + 28.0, r.top, r.right - 52.0, r.bottom), r), fg, 12.0);
            }
            Phase::Thinking => {
                let t = self.snap.steps.last().map(|s| s.title.clone()).unwrap_or_else(|| tr("Working on it…"));
                v.label(&t, tr_, dim, 12.0);
            }
            Phase::Answer => {
                let t = self.snap.answer.lines().next().unwrap_or("").to_owned();
                let t = if t.is_empty() { tr("Done.") } else { t };
                v.label(&t, tr_, fg, 12.0);
            }
            Phase::Error => {
                let t = tr(&self.snap.error);
                v.label(&t, tr_, dim, 12.0);
            }
            _ => {
                let t = self.title();
                v.label(&t, tr_, fg, 12.0);
            }
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        // The island insets the content 10-12 px at the top and 12 px at the bottom of the card:
        // without them the last row (Done / Cancel, the text field) was cut off.
        (W, CARD_PAD_TOP + HEAD + GAP + self.body_h() + CARD_PAD_BOTTOM)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        self.paint_header(v, r, a);
        let y = r.top + HEAD + GAP;
        match self.snap.phase {
            Phase::Idle => self.paint_ready(v, r, y, a),
            Phase::Listening => self.paint_listening(v, r, y, a),
            Phase::Transcribing => self.paint_transcribing(v, r, y, a),
            Phase::Thinking => self.paint_thinking(v, r, y, a),
            Phase::Confirm => self.paint_confirm(v, r, y, a),
            Phase::Answer => self.paint_answer(v, r, y, a),
            Phase::Error => self.paint_error(v, r, y, a),
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_CLOSE => {
                self.close(c);
                return;
            }
            ID_MIC => {
                if self.snap.phase == Phase::Listening {
                    kinora_assistant::stop_listening();
                } else {
                    kinora_assistant::listen();
                }
            }
            ID_SEND => self.submit(c),
            ID_STOP => kinora_assistant::stop_listening(),
            ID_CANCEL => {
                kinora_assistant::cancel();
                c.focus_text(Act::Assistant, ID_FIELD);
            }
            // Only a real click on Yes runs a risky action.
            ID_YES => kinora_assistant::confirm(true),
            ID_NO => kinora_assistant::confirm(false),
            ID_COPY => {
                let t = self.answer_text();
                if crate::export::set_clipboard(&t) {
                    self.copied_until = util::now() + 1.5;
                    runtime::after(1600, || with(|_, c| c.redraw()));
                }
            }
            ID_FIX => {
                let fix = self.snap.fix.or_else(|| self.missing().map(|m| m.1));
                let page = match fix {
                    Some(Fix::DownloadModel) => "Captions",
                    _ => kinora_ai::PAGE,
                };
                runtime::defer(move || services::open_settings(page));
            }
            ID_RETRY => kinora_assistant::retry(),
            _ => {}
        }
        self.refresh(c);
        c.update();
        self.schedule();
    }
    fn on_wheel(&mut self, c: &mut Ctl, _id: i32, delta: f32) -> bool {
        if self.snap.phase != Phase::Answer {
            return false;
        }
        let max = (self.content_h - ANS_MAX).max(0.0);
        if max <= 0.0 {
            return false;
        }
        self.scroll = (self.scroll - delta.signum() * 40.0).clamp(0.0, max);
        c.redraw();
        true
    }
    fn on_char(&mut self, c: &mut Ctl, ch: char) {
        if ch.is_control() || self.input.chars().count() >= MAX_INPUT {
            return;
        }
        self.input.push(ch);
        c.redraw();
    }
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {
        if vk == VK_RETURN.0 as u32 {
            self.submit(c);
        } else if vk == VK_BACK.0 as u32 {
            if ctrl {
                // delete the last word
                let t = self.input.trim_end().to_owned();
                let cut = t.rfind(char::is_whitespace).map(|i| i + 1).unwrap_or(0);
                self.input.truncate(cut);
            } else {
                self.input.pop();
            }
            c.redraw();
        } else if ctrl && vk == 'V' as u32 {
            if let Some(t) = clipboard_text(c.hwnd) {
                let t: String = t.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
                let room = MAX_INPUT.saturating_sub(self.input.chars().count());
                self.input.extend(t.chars().take(room));
                c.redraw();
            }
        }
    }
    fn on_escape(&mut self, c: &mut Ctl) -> bool {
        match self.snap.phase {
            Phase::Confirm => kinora_assistant::confirm(false),
            Phase::Listening | Phase::Transcribing | Phase::Thinking => kinora_assistant::cancel(),
            _ => {
                self.close(c);
                return true;
            }
        }
        self.refresh(c);
        true
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown = shown;
        self.shown_exp = shown && expanded;
        // Collapsed (clicked away) with nothing running: the card closes (typed text stays).
        if self.open && (!shown || !expanded) && self.snap.phase == Phase::Idle && !c.text_focused(Act::Assistant, ID_FIELD) {
            self.open = false;
            c.stick(false);
            c.update();
        }
        if shown {
            self.snap = kinora_assistant::snapshot();
        }
        self.schedule();
    }
}
