//! Countdown timer, stopwatch and Pomodoro (focus / break cycles).

use std::cell::Cell;

use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{settings, tr, trf, util};

use crate::island::with;
use crate::logic::fmt_dur;
use crate::sys;
use crate::view::*;

/// Timer kinds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// Countdown.
    #[default]
    Timer,
    /// Stopwatch.
    Watch,
    /// Pomodoro.
    Pomo,
}

const PRESETS: [i32; 6] = [1, 5, 10, 15, 30, 60];

fn pomo_work() -> i32 {
    settings::get_num("notch.pomodoro.work", 25.0).clamp(1.0, 180.0) as i32
}
fn pomo_break() -> i32 {
    settings::get_num("notch.pomodoro.break", 5.0).clamp(1.0, 60.0) as i32
}
fn minutes() -> i32 {
    settings::get_num("notch.timer.minutes", 5.0).clamp(1.0, 600.0) as i32
}
fn set_minutes(m: i32) {
    settings::set_num("notch.timer.minutes", m.clamp(1, 600) as f64);
}
/// Icon-font glyph of a mode.
pub fn glyph_for(m: Mode) -> &'static str {
    match m {
        Mode::Watch => "\u{E916}",
        Mode::Pomo => "\u{E7C1}",
        Mode::Timer => "\u{E823}",
    }
}

/// What the running (or paused) timer looks like, for the home page's Time chip.
#[derive(Clone, Copy)]
struct Live {
    mode: Mode,
    running: bool,
    end_at: f64,
    remaining: f64,
    sw_start: f64,
    sw_acc: f64,
    /// Pomodoro: in a focus phase (not a break).
    focus: bool,
}

thread_local! {
    static LIVE: Cell<Option<Live>> = const { Cell::new(None) };
}

/// A timer / stopwatch / Pomodoro in progress (running or paused).
pub struct LiveInfo {
    /// Kind.
    pub mode: Mode,
    /// Remaining (timer, Pomodoro) or elapsed (stopwatch) time, `m:ss`.
    pub text: String,
    /// Counting (not paused).
    pub running: bool,
    /// Milliseconds until `text` changes.
    pub next_ms: u32,
    /// Pomodoro: a focus phase (false during a break).
    pub focus: bool,
}

/// The timer in progress, if any (shell thread).
pub fn live() -> Option<LiveInfo> {
    let l = LIVE.with(Cell::get)?;
    let now = util::now();
    let watch = l.mode == Mode::Watch;
    let v = if watch {
        l.sw_acc + if l.running { now - l.sw_start } else { 0.0 }
    } else if l.running {
        (l.end_at - now).max(0.0)
    } else {
        l.remaining
    };
    let text = if watch { fmt_dur(v) } else { fmt_dur((v - 0.001).ceil()) };
    let frac = v - v.floor();
    let mut ms = if watch { (1.0 - frac) * 1000.0 } else { frac * 1000.0 };
    if ms < 20.0 {
        ms += 1000.0;
    }
    Some(LiveInfo { mode: l.mode, text, running: l.running, next_ms: ms as u32 + 5, focus: l.focus })
}

/// Open the timer page in `mode` (from the home buttons).
pub fn open(c: &mut Ctl, mode: Mode) {
    c.run(move |n, c| n.acts.timer.open(c, mode));
}

/// Start a Pomodoro focus session right away (the notch's Focus panel) and show it. Replaces a
/// timer or stopwatch in progress.
pub fn start_focus(c: &mut Ctl) {
    c.run(|n, c| n.acts.timer.start_focus(c));
}

/// End the timer / stopwatch / Pomodoro in progress.
pub fn end(c: &mut Ctl) {
    c.run(|n, c| {
        n.acts.timer.reset(c);
        c.redraw();
    });
}

#[derive(Default)]
pub struct Timer {
    mode: Option<Mode>,
    setup: bool,
    setup_mode: Mode,
    running: bool,
    end_at: f64,
    remaining: f64,
    total: f64,
    sw_start: f64,
    sw_acc: f64,
    lap: Option<f64>,
    focus: bool,
    rounds: i32,
    done_until: f64,
    /// 0 timer finished, 1 break starts, 2 focus starts.
    done_kind: i32,
    tick_t: TimerId,
    end_t: TimerId,
    done_t: TimerId,
    shown: bool,
    shown_exp: bool,
}

impl Timer {
    /// Share the state with the home page's Time chip ([`live`]).
    fn publish(&self) {
        let l = self.mode.map(|mode| Live {
            mode,
            running: self.running,
            end_at: self.end_at,
            remaining: self.remaining,
            sw_start: self.sw_start,
            sw_acc: self.sw_acc,
            focus: self.focus,
        });
        LIVE.with(|c| c.set(l));
        self.publish_focus();
    }

    /// Tell the browser extension (kinora-bridge, shell event `focus.state`) when a Pomodoro
    /// focus phase runs: payload = its end in unix ms, `""` when none (paused, break, stopped).
    fn publish_focus(&self) {
        thread_local! {
            static SENT: Cell<i64> = const { Cell::new(0) };
        }
        let until = if self.mode == Some(Mode::Pomo) && self.focus && self.running {
            let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
            unix_ms + ((self.end_at - util::now()).max(0.0) * 1000.0) as i64
        } else {
            0
        };
        let sent = SENT.with(Cell::get);
        // The end is recomputed on every tick: only a real change (> 2 s) is sent.
        if (until == 0) != (sent == 0) || (until - sent).abs() > 2000 {
            SENT.with(|c| c.set(until));
            runtime::emit("focus.state", &if until > 0 { until.to_string() } else { String::new() });
        }
    }

    fn alerting(&self) -> bool {
        util::now() < self.done_until
    }

    fn open(&mut self, c: &mut Ctl, m: Mode) {
        if !settings::get_bool("notch.timer", true) {
            return;
        }
        if self.mode == Some(m) {
            self.setup = false;
        } else {
            self.setup = true;
            self.setup_mode = m;
        }
        c.stick(true); // expanded first, so the setup page never shows up collapsed
        c.select(Act::Timer);
    }

    fn start_focus(&mut self, c: &mut Ctl) {
        if !settings::get_bool("notch.timer", true) {
            return;
        }
        if self.alerting() {
            self.dismiss_alert(c);
        }
        self.setup_mode = Mode::Pomo;
        self.start(c);
        c.stick(true);
        c.select(Act::Timer);
        c.redraw();
    }

    fn value(&self) -> f64 {
        let now = util::now();
        if self.mode == Some(Mode::Watch) {
            return self.sw_acc + if self.running { now - self.sw_start } else { 0.0 };
        }
        if self.running {
            (self.end_at - now).max(0.0)
        } else {
            self.remaining
        }
    }

    fn start(&mut self, c: &mut Ctl) {
        let m = self.setup_mode;
        self.mode = Some(m);
        self.setup = false;
        self.lap = None;
        self.running = true;
        let now = util::now();
        match m {
            Mode::Timer => {
                self.total = minutes() as f64 * 60.0;
                self.end_at = now + self.total;
            }
            Mode::Watch => {
                self.sw_acc = 0.0;
                self.sw_start = now;
            }
            Mode::Pomo => {
                self.focus = true;
                self.rounds = 0;
                self.total = pomo_work() as f64 * 60.0;
                self.end_at = now + self.total;
            }
        }
        self.schedule_end();
        self.retick();
        c.update();
    }

    fn pause(&mut self, c: &mut Ctl) {
        if !self.running {
            return;
        }
        let now = util::now();
        if self.mode == Some(Mode::Watch) {
            self.sw_acc += now - self.sw_start;
        } else {
            self.remaining = (self.end_at - now).max(0.0);
        }
        self.running = false;
        runtime::cancel(std::mem::take(&mut self.end_t));
        self.retick();
        c.redraw();
    }

    fn resume(&mut self, c: &mut Ctl) {
        if self.running || self.mode.is_none() {
            return;
        }
        let now = util::now();
        if self.mode == Some(Mode::Watch) {
            self.sw_start = now;
        } else {
            self.end_at = now + self.remaining;
        }
        self.running = true;
        self.schedule_end();
        self.retick();
        c.redraw();
    }

    fn reset(&mut self, c: &mut Ctl) {
        self.mode = None;
        self.running = false;
        self.setup = false;
        self.lap = None;
        runtime::cancel(std::mem::take(&mut self.end_t));
        runtime::cancel(std::mem::take(&mut self.tick_t));
        self.publish();
        c.update();
    }

    fn add_minute(&mut self, c: &mut Ctl) {
        if self.mode != Some(Mode::Timer) {
            return;
        }
        self.total += 60.0;
        if self.running {
            self.end_at += 60.0;
            self.schedule_end();
        } else {
            self.remaining += 60.0;
        }
        self.publish();
        c.redraw();
    }

    fn schedule_end(&mut self) {
        runtime::cancel(std::mem::take(&mut self.end_t));
        if !self.running || self.mode == Some(Mode::Watch) || self.mode.is_none() {
            return;
        }
        let left = self.end_at - util::now();
        self.end_t = runtime::after((left * 1000.0 + 20.0).max(1.0) as u32, || {
            with(|n, c| {
                n.acts.timer.end_t = TimerId(0);
                n.acts.timer.finish(c);
            })
        });
    }

    fn finish(&mut self, c: &mut Ctl) {
        match self.mode {
            Some(Mode::Timer) => {
                self.mode = None;
                self.running = false;
                self.done_kind = 0;
                self.alert(c, 10_000);
            }
            Some(Mode::Pomo) => {
                if self.focus {
                    self.rounds += 1;
                }
                self.focus = !self.focus;
                self.total = if self.focus { pomo_work() } else { pomo_break() } as f64 * 60.0;
                self.end_at = util::now() + self.total;
                self.done_kind = if self.focus { 2 } else { 1 };
                self.schedule_end();
                self.alert(c, 6000);
            }
            _ => {}
        }
        self.publish();
    }

    fn alert(&mut self, c: &mut Ctl, ms: u32) {
        self.done_until = util::now() + ms as f64 / 1000.0;
        if settings::get_bool("notch.timer.sound", true) {
            sys::sound("Notification.Looping.Alarm");
        }
        runtime::cancel(self.done_t);
        self.done_t = runtime::after(ms + 30, || {
            with(|n, c| {
                n.acts.timer.done_t = TimerId(0);
                sys::stop_sound();
                c.update();
            })
        });
        c.peek(Act::Timer, ms);
        self.retick();
    }

    fn dismiss_alert(&mut self, c: &mut Ctl) {
        self.done_until = 0.0;
        sys::stop_sound();
        runtime::cancel(std::mem::take(&mut self.done_t));
        c.update();
    }

    /// Repaint exactly when the shown seconds change (only while displayed and running).
    fn retick(&mut self) {
        self.publish();
        runtime::cancel(std::mem::take(&mut self.tick_t));
        if !self.shown || !self.running || self.mode.is_none() {
            return;
        }
        let v = self.value();
        let frac = v - v.floor();
        let mut ms = if self.mode == Some(Mode::Watch) {
            if self.shown_exp {
                100.0
            } else {
                (1.0 - frac) * 1000.0
            }
        } else {
            frac * 1000.0
        };
        if ms < 20.0 {
            ms += 1000.0;
        }
        self.tick_t = runtime::after(ms as u32 + 5, || {
            with(|n, c| {
                n.acts.timer.tick_t = TimerId(0);
                c.redraw();
                n.acts.timer.retick();
            })
        });
    }

    pub fn stop(&mut self) {
        for t in [&mut self.tick_t, &mut self.end_t, &mut self.done_t] {
            runtime::cancel(std::mem::take(t));
        }
        if self.alerting() {
            sys::stop_sound();
        }
        self.mode = None;
        self.running = false;
        self.setup = false;
        self.done_until = 0.0;
        self.publish();
    }

    fn display(&self) -> String {
        let v = self.value();
        if self.mode == Some(Mode::Watch) {
            let mut s = fmt_dur(v);
            if self.shown_exp {
                s.push_str(&format!(".{}", ((v - v.floor()) * 10.0) as i32));
            }
            return s;
        }
        fmt_dur((v - 0.001).ceil())
    }

    fn mode_label(&self) -> String {
        match self.mode {
            Some(Mode::Watch) => tr("Stopwatch"),
            Some(Mode::Pomo) if self.focus => trf!("Focus · round %d", self.rounds + 1),
            Some(Mode::Pomo) => tr("Break"),
            _ => tr("Timer"),
        }
    }

    fn alert_title(&self) -> String {
        match self.done_kind {
            1 => tr("Take a break"),
            2 => tr("Back to focus"),
            _ => tr("Time's up"),
        }
    }

    fn paint_alert(&mut self, v: &mut View, r: Rect, a: f32) {
        let ic = v.mir(rc(r.left, r.top + 4.0, r.left + 44.0, r.top + 48.0), r);
        v.fill_round(ic, 22.0, gfx::rgba(0xFF9F0A, a * 0.9));
        v.icon("\u{EA8F}", ic, gfx::rgba(0xFFFFFF, a), 18.0);
        let (fg, dim) = (v.fg(a), v.dim(a));
        v.label_b(&self.alert_title(), v.mir(rc(r.left + 56.0, r.top + 4.0, r.right, r.top + 28.0), r), fg, 16.0);
        let sub = match self.done_kind {
            0 => trf!("%d min timer finished", (self.total / 60.0).round() as i32),
            1 => trf!("%d min break", pomo_break()),
            _ => trf!("%d min focus", pomo_work()),
        };
        v.label(&sub, v.mir(rc(r.left + 56.0, r.top + 28.0, r.right, r.top + 48.0), r), dim, 12.0);
        let y = r.bottom - 30.0;
        if self.done_kind == 0 {
            v.chip(61, v.mir(rc(r.right - 220.0, y, r.right - 116.0, y + 28.0), r), Some("\u{E710}"), &tr("1 min"), a, false);
            v.chip(60, v.mir(rc(r.right - 108.0, y, r.right, y + 28.0), r), None, &tr("Dismiss"), a, true);
        } else {
            v.chip(62, v.mir(rc(r.right - 220.0, y, r.right - 116.0, y + 28.0), r), None, &tr("Stop"), a, false);
            v.chip(60, v.mir(rc(r.right - 108.0, y, r.right, y + 28.0), r), None, &tr("OK"), a, true);
        }
    }

    fn paint_setup(&mut self, v: &mut View, r: Rect, a: f32) {
        let names = [(Mode::Timer, "Timer"), (Mode::Watch, "Stopwatch"), (Mode::Pomo, "Pomodoro")];
        let tw = (r.right - r.left - 12.0) / 3.0;
        for (i, (m, name)) in names.iter().enumerate() {
            let x = r.left + i as f32 * (tw + 6.0);
            v.chip(21 + i as i32, v.mir(rc(x, r.top, x + tw, r.top + 26.0), r), Some(glyph_for(*m)), &tr(name), a, self.setup_mode == *m);
        }
        let y = r.top + 38.0;
        let (fg, dim) = (v.fg(a), v.dim(a));
        match self.setup_mode {
            Mode::Timer => {
                v.button(31, v.mir(rc(r.left, y + 4.0, r.left + 32.0, y + 36.0), r), "\u{E738}", 12.0, a, true);
                let val = v.mir(rc(r.left + 40.0, y, r.left + 150.0, y + 40.0), r);
                v.region(33, val, Hit::Button);
                v.label_ex(&fmt_dur(minutes() as f64 * 60.0), val, fg, 28.0, true, Align::Center, false);
                v.button(32, v.mir(rc(r.left + 158.0, y + 4.0, r.left + 190.0, y + 36.0), r), "\u{E710}", 12.0, a, true);
                let px = r.left + 204.0;
                let pw = (r.right - px - 10.0) / 3.0;
                for (i, p) in PRESETS.iter().enumerate() {
                    let cx = px + (i % 3) as f32 * (pw + 5.0);
                    let cy = y + (i / 3) as f32 * 24.0;
                    v.chip(41 + i as i32, v.mir(rc(cx, cy, cx + pw, cy + 20.0), r), None, &trf!("%d min", p), a, minutes() == *p);
                }
            }
            Mode::Watch => {
                v.label_ex("0:00.0", v.mir(rc(r.left, y, r.right, y + 40.0), r), dim, 28.0, true, Align::Center, false);
            }
            Mode::Pomo => {
                let row = |v: &mut View, yy: f32, lbl: &str, val: i32, minus: i32, plus: i32| {
                    v.label(&tr(lbl), v.mir(rc(r.left, yy, r.left + 120.0, yy + 26.0), r), dim, 12.0);
                    v.button(minus, v.mir(rc(r.left + 124.0, yy + 1.0, r.left + 148.0, yy + 25.0), r), "\u{E738}", 10.0, a, true);
                    v.label_ex(&trf!("%d min", val), v.mir(rc(r.left + 150.0, yy, r.left + 214.0, yy + 26.0), r), fg, 13.0, true, Align::Center, false);
                    v.button(plus, v.mir(rc(r.left + 216.0, yy + 1.0, r.left + 240.0, yy + 25.0), r), "\u{E710}", 10.0, a, true);
                };
                row(v, y - 2.0, "Focus", pomo_work(), 34, 35);
                row(v, y + 22.0, "Break", pomo_break(), 36, 37);
                v.chip(47, v.mir(rc(r.right - 92.0, y, r.right, y + 20.0), r), None, "25 / 5", a, pomo_work() == 25 && pomo_break() == 5);
                v.chip(48, v.mir(rc(r.right - 92.0, y + 24.0, r.right, y + 44.0), r), None, "50 / 10", a, pomo_work() == 50 && pomo_break() == 10);
            }
        }
        let by = r.bottom - 30.0;
        v.chip(50, v.mir(rc(r.right - 110.0, by, r.right, by + 28.0), r), Some("\u{E768}"), &tr("Start"), a, true);
        v.chip(51, v.mir(rc(r.right - 210.0, by, r.right - 118.0, by + 28.0), r), None, &tr("Cancel"), a, false);
    }

    fn run_color(&self, v: &View, a: f32) -> gfx::Color {
        if self.mode == Some(Mode::Pomo) && !self.focus {
            gfx::rgba(0x30D158, a)
        } else {
            v.accent(a)
        }
    }

    fn paint_running(&mut self, v: &mut View, r: Rect, a: f32) {
        let c = self.run_color(v, a);
        let mode = self.mode.unwrap_or_default();
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        v.icon(glyph_for(mode), v.mir(rc(r.left, r.top, r.left + 20.0, r.top + 20.0), r), c, 12.0);
        v.label(&self.mode_label(), v.mir(rc(r.left + 24.0, r.top, r.right - 100.0, r.top + 20.0), r), dim, 12.0);
        if let (Mode::Watch, Some(lap)) = (mode, self.lap) {
            v.label_ex(&trf!("Lap %ls", fmt_dur(lap)), v.mir(rc(r.right - 140.0, r.top, r.right, r.top + 20.0), r), faint, 11.0, false, Align::Trailing, false);
        }
        v.label_b(&self.display(), v.mir(rc(r.left, r.top + 22.0, r.left + 200.0, r.top + 64.0), r), if self.running { fg } else { dim }, 34.0);
        if mode != Mode::Watch && self.total > 0.0 {
            let frac = (1.0 - self.value() / self.total).clamp(0.0, 1.0) as f32;
            v.progress(rc(r.left, r.bottom - 6.0, r.right, r.bottom - 2.0), frac, a, c);
        }
        // Buttons (trailing).
        let (y, mut x) = (r.top + 28.0, r.right);
        v.button(2, v.mir(rc(x - 34.0, y, x, y + 34.0), r), "\u{E71A}", 13.0, a, true);
        x -= 42.0;
        v.button(1, v.mir(rc(x - 34.0, y, x, y + 34.0), r), if self.running { "\u{E769}" } else { "\u{E768}" }, 14.0, a, true);
        x -= 42.0;
        let cr = v.mir(rc(x - 64.0, y + 3.0, x, y + 31.0), r);
        match mode {
            Mode::Timer => v.chip(3, cr, Some("\u{E710}"), &tr("1 min"), a, false),
            Mode::Watch => v.chip(4, cr, None, &tr("Lap"), a, false),
            Mode::Pomo => v.chip(5, cr, Some("\u{E893}"), &tr("Skip"), a, false),
        }
    }
}

impl Activity for Timer {
    fn active(&self) -> bool {
        settings::get_bool("notch.timer", true) && (self.mode.is_some() || self.setup || self.alerting())
    }
    fn urgency(&self) -> i32 {
        if self.alerting() {
            URG_IMPORTANT
        } else {
            0
        }
    }
    fn compact_width(&self) -> f32 {
        if self.alerting() {
            230.0
        } else {
            190.0
        }
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        if self.alerting() {
            v.icon("\u{EA8F}", v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), gfx::rgba(0xFF9F0A, a), 14.0);
            v.label_b(&self.alert_title(), v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
            return;
        }
        let Some(mode) = self.mode else {
            v.icon(glyph_for(self.setup_mode), v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), fg, 13.0);
            v.label(&tr("Set a timer"), v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), dim, 12.0);
            return;
        };
        let c = if self.running { self.run_color(v, a) } else { dim };
        v.icon(glyph_for(mode), v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), c, 13.0);
        if mode == Mode::Pomo {
            let l = if self.focus { tr("Focus") } else { tr("Break") };
            v.label(&l, v.mir(rc(r.left + 26.0, r.top, r.right - 60.0, r.bottom), r), dim, 11.0);
        }
        v.label_ex(&self.display(), v.mir(rc(r.left + 26.0, r.top, r.right, r.bottom), r), if self.running { fg } else { dim }, 13.0, true, Align::Trailing, false);
    }
    fn expanded_size(&self) -> (f32, f32) {
        if self.alerting() {
            (380.0, 104.0)
        } else if self.setup && self.mode.is_none() {
            (400.0, 168.0)
        } else {
            (380.0, 122.0)
        }
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.alerting() {
            self.paint_alert(v, r, a);
        } else if self.mode.is_none() {
            self.paint_setup(v, r, a);
        } else {
            self.paint_running(v, r, a);
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            1 => {
                if self.running {
                    self.pause(c)
                } else {
                    self.resume(c)
                }
            }
            2 => self.reset(c),
            3 => self.add_minute(c),
            4 => {
                if self.running {
                    self.lap = Some(self.value());
                }
                c.redraw();
            }
            5 => {
                if self.running {
                    runtime::cancel(std::mem::take(&mut self.end_t));
                    self.finish(c);
                }
            }
            21..=23 => {
                self.setup_mode = [Mode::Timer, Mode::Watch, Mode::Pomo][(id - 21) as usize];
                c.update();
            }
            31 => set_minutes(minutes() - if minutes() > 10 { 5 } else { 1 }),
            32 => set_minutes(minutes() + if minutes() >= 10 { 5 } else { 1 }),
            34 => settings::set_num("notch.pomodoro.work", (pomo_work() - 5).max(5) as f64),
            35 => settings::set_num("notch.pomodoro.work", (pomo_work() + 5).min(90) as f64),
            36 => settings::set_num("notch.pomodoro.break", (pomo_break() - 1).max(1) as f64),
            37 => settings::set_num("notch.pomodoro.break", (pomo_break() + 1).min(30) as f64),
            41..=46 => set_minutes(PRESETS[(id - 41) as usize]),
            47 => {
                settings::set_num("notch.pomodoro.work", 25.0);
                settings::set_num("notch.pomodoro.break", 5.0);
            }
            48 => {
                settings::set_num("notch.pomodoro.work", 50.0);
                settings::set_num("notch.pomodoro.break", 10.0);
            }
            50 => self.start(c),
            51 => {
                self.setup = false;
                c.stick(false);
                c.update();
            }
            60 => self.dismiss_alert(c),
            61 => {
                self.dismiss_alert(c);
                self.setup_mode = Mode::Timer;
                set_minutes(1);
                self.start(c);
            }
            62 => {
                self.dismiss_alert(c);
                self.reset(c);
            }
            _ => {}
        }
        self.publish();
        c.redraw();
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, d: f32) -> bool {
        if id == 33 {
            set_minutes(minutes() + d as i32);
            c.redraw();
            return true;
        }
        false
    }
    fn on_compact_click(&mut self, c: &mut Ctl) -> bool {
        if self.alerting() {
            self.dismiss_alert(c);
            return true;
        }
        false
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown = shown;
        self.shown_exp = expanded;
        if (!shown || !expanded) && self.setup && self.mode.is_none() {
            self.setup = false;
            c.update();
        }
        self.retick();
    }
}
