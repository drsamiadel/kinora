//! Kinora recording status (runtime event `"kinora.recording"`, see
//! [`parse_rec_event`](crate::logic::parse_rec_event)): the 3-2-1 countdown (expanded, with
//! Cancel), then a red dot + timer with Pause / Resume, Stop and "open Kinora"; failures show
//! an important toast. Also microphone-mute notices (event `"voice.micmute"`: `"1"|"0"`).

use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{services, settings, tr, util};

use crate::island::{with, Notch};
use crate::logic::{fmt_dur, parse_flag, parse_rec_event, RecEvent, RecState};
use crate::view::*;

/// Urgency of the countdown: over the user's chosen activity, under toasts' important level
/// (so it never shows over a full-screen game).
const URG_COUNTDOWN: i32 = 80;
/// A countdown with no news for this long is dropped (the recorder went away).
const COUNTDOWN_STALE_MS: u32 = 9000;

#[derive(Default)]
pub struct Rec {
    state: Option<RecState>,
    /// Seconds left before the recording starts (0 = starting).
    countdown: Option<u32>,
    countdown_t: TimerId,
    /// Elapsed seconds at `since`.
    base: f64,
    since: f64,
    tick: TimerId,
    shown: bool,
}

impl Rec {
    fn recording(&self) -> bool {
        self.state == Some(RecState::Recording)
    }

    fn elapsed(&self) -> f64 {
        self.base + if self.recording() { util::now() - self.since } else { 0.0 }
    }

    /// A recording is running or about to start.
    pub fn busy(&self) -> bool {
        self.state.is_some() || self.countdown.is_some()
    }

    fn clear_countdown(&mut self) {
        self.countdown = None;
        runtime::cancel(std::mem::take(&mut self.countdown_t));
    }

    /// Apply a `"kinora.recording"` payload.
    pub fn on_event(&mut self, payload: &str, c: &mut Ctl) {
        let Some(ev) = parse_rec_event(payload) else {
            util::log(format!("notch: unknown kinora.recording payload {payload:?}"));
            return;
        };
        let was = self.state;
        match ev {
            RecEvent::Countdown(n) => {
                self.countdown = Some(n);
                runtime::cancel(std::mem::take(&mut self.countdown_t));
                self.countdown_t = runtime::after(COUNTDOWN_STALE_MS, || {
                    with(|n, c| {
                        n.acts.rec.countdown_t = TimerId(0);
                        n.acts.rec.countdown = None;
                        c.update();
                    })
                });
                if settings::get_bool("notch.recording", true) {
                    c.select(Act::Rec);
                    c.peek(Act::Rec, 1300);
                }
            }
            RecEvent::Cancelled => {
                self.clear_countdown();
                if was.is_none() {
                    self.base = 0.0;
                }
            }
            RecEvent::Failed(msg) => {
                self.clear_countdown();
                self.state = None;
                self.base = 0.0;
                let text = if msg.trim().is_empty() { tr("Something went wrong") } else { msg };
                let mut t = ToastReq::new("\u{E783}", tr("Recording failed"), text, 8000, true);
                t.click = Some(std::rc::Rc::new(|| services::open_tool("record")));
                c.toast(t);
            }
            RecEvent::State(RecState::Stopped, _) => {
                self.clear_countdown();
                self.state = None;
                self.base = 0.0;
                if was.is_some() && settings::get_bool("notch.recording", true) {
                    let mut t = ToastReq::new("\u{E7C8}", tr("Recording saved"), tr("Open Kinora to edit it"), 3500, false);
                    t.click = Some(std::rc::Rc::new(services::open_hub));
                    c.toast(t);
                }
            }
            RecEvent::State(st, secs) => {
                self.clear_countdown();
                self.base = secs.unwrap_or_else(|| self.elapsed());
                self.since = util::now();
                self.state = Some(st);
                if was.is_none() {
                    c.select(Act::Rec);
                }
            }
        }
        self.retick();
        c.update();
        c.redraw();
    }

    fn retick(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        if !self.shown || !self.recording() || self.countdown.is_some() {
            return;
        }
        let e = self.elapsed();
        let ms = ((1.0 - (e - e.floor())) * 1000.0) as u32 + 5;
        self.tick = runtime::after(ms.max(20), || {
            with(|n, c| {
                n.acts.rec.tick = TimerId(0);
                c.redraw();
                n.acts.rec.retick();
            })
        });
    }

    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        self.clear_countdown();
    }

    fn dot_color(&self, a: f32) -> gfx::Color {
        if self.recording() {
            // Gentle pulse while recording.
            let p = 0.65 + 0.35 * (util::now() * 3.0).sin().abs() as f32;
            gfx::rgba(0xFF453A, a * p)
        } else {
            gfx::rgba(0xFF9F0A, a)
        }
    }

    fn countdown_text(n: u32) -> String {
        if n == 0 {
            tr("Starting…")
        } else {
            n.to_string()
        }
    }
}

/// Apply a `"voice.micmute"` payload.
pub fn on_micmute(n: &mut Notch, payload: &str, c: &mut Ctl) {
    let Some(muted) = parse_flag(payload) else { return };
    if muted == n.core.mic_muted {
        return;
    }
    n.core.mic_muted = muted;
    crate::actions::set_mic_muted(muted);
    if settings::get_bool("notch.micmute", true) {
        let t = if muted {
            ToastReq::new("\u{F781}", tr("Microphone muted"), String::new(), 1600, false)
        } else {
            ToastReq::new("\u{E720}", tr("Microphone on"), String::new(), 1600, false)
        };
        c.toast(t);
    }
    c.update();
    c.redraw();
}

impl Activity for Rec {
    fn active(&self) -> bool {
        self.busy() && settings::get_bool("notch.recording", true)
    }
    fn urgency(&self) -> i32 {
        if self.countdown.is_some() {
            URG_COUNTDOWN
        } else {
            0
        }
    }
    fn compact_width(&self) -> f32 {
        190.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let cy = (r.top + r.bottom) / 2.0;
        let (fg, dim) = (v.fg(a), v.dim(a));
        if let Some(n) = self.countdown {
            let d = v.mir(rc(r.left + 6.0, cy - 5.0, r.left + 16.0, cy + 5.0), r);
            v.dot((d.left + d.right) / 2.0, cy, 5.0, gfx::rgba(0xFF453A, a * 0.6));
            v.label(&tr("Recording starts in"), v.mir(rc(r.left + 26.0, r.top, r.right - 44.0, r.bottom), r), dim, 12.0);
            v.label_ex(&Self::countdown_text(n), v.mir(rc(r.left + 26.0, r.top, r.right, r.bottom), r), fg, 13.0, true, Align::Trailing, false);
            return;
        }
        let dc = self.dot_color(a);
        let d = v.mir(rc(r.left + 6.0, cy - 5.0, r.left + 16.0, cy + 5.0), r);
        v.dot((d.left + d.right) / 2.0, cy, 5.0, dc);
        let label = if self.recording() { tr("Recording") } else { tr("Paused") };
        v.label(&label, v.mir(rc(r.left + 26.0, r.top, r.right - 60.0, r.bottom), r), dim, 12.0);
        v.label_ex(&fmt_dur(self.elapsed()), v.mir(rc(r.left + 26.0, r.top, r.right, r.bottom), r), fg, 13.0, true, Align::Trailing, false);
    }
    fn expanded_size(&self) -> (f32, f32) {
        if self.countdown.is_some() {
            (300.0, 150.0)
        } else {
            (360.0, 104.0)
        }
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        if let Some(n) = self.countdown {
            v.label_ex(&tr("Recording starts in"), rc(r.left, r.top, r.right, r.top + 18.0), dim, 12.0, false, Align::Center, false);
            let cx = (r.left + r.right) / 2.0;
            let ring = rc(cx - 30.0, r.top + 22.0, cx + 30.0, r.top + 82.0);
            v.fill_round(ring, 30.0, gfx::rgba(0xFF453A, a * 0.22));
            v.stroke_round(gfx::inset(ring, 1.0), 29.0, gfx::rgba(0xFF453A, a * 0.9), 2.0);
            let size = if n == 0 { 12.0 } else { 30.0 };
            v.label_ex(&Self::countdown_text(n), ring, fg, size, true, Align::Center, false);
            let y = r.bottom - 28.0;
            v.chip(4, rc(cx - 60.0, y, cx + 60.0, y + 28.0), Some("\u{E711}"), &tr("Cancel"), a, false);
            return;
        }
        let dc = self.dot_color(a);
        let ic = v.mir(rc(r.left, r.top + 4.0, r.left + 44.0, r.top + 48.0), r);
        v.fill_round(ic, 22.0, gfx::rgba(0xFF453A, a * 0.22));
        v.dot((ic.left + ic.right) / 2.0, (ic.top + ic.bottom) / 2.0, 8.0, dc);
        let title = if self.recording() { tr("Kinora is recording") } else { tr("Recording paused") };
        v.label(&title, v.mir(rc(r.left + 56.0, r.top + 2.0, r.right, r.top + 20.0), r), dim, 12.0);
        v.label_b(&fmt_dur(self.elapsed()), v.mir(rc(r.left + 56.0, r.top + 18.0, r.right, r.top + 50.0), r), fg, 26.0);
        let y = r.bottom - 30.0;
        let (pause_g, pause_t) = if self.recording() { ("\u{E769}", tr("Pause")) } else { ("\u{E768}", tr("Resume")) };
        v.chip(2, v.mir(rc(r.left + 56.0, y, r.left + 156.0, y + 28.0), r), Some(pause_g), &pause_t, a, false);
        v.chip(3, v.mir(rc(r.left + 162.0, y, r.left + 252.0, y + 28.0), r), Some("\u{E71A}"), &tr("Stop"), a, true);
        v.button(1, v.mir(rc(r.right - 30.0, y, r.right, y + 28.0), r), "\u{E8A7}", 13.0, a, true);
    }
    fn on_action(&mut self, _c: &mut Ctl, id: i32) {
        match id {
            1 => runtime::defer(services::open_hub),
            2 => runtime::defer(|| services::open_tool("record-pause")),
            // Stop, or cancel the countdown (the recorder answers with "stop" / "cancel").
            3 | 4 => runtime::defer(|| services::open_tool("record-toggle")),
            _ => {}
        }
    }
    fn on_compact_click(&mut self, _c: &mut Ctl) -> bool {
        if self.countdown.is_some() {
            return false; // expand: shows Cancel
        }
        runtime::defer(services::open_hub);
        true
    }
    fn on_show(&mut self, _c: &mut Ctl, shown: bool, _expanded: bool) {
        self.shown = shown;
        self.retick();
    }
}
