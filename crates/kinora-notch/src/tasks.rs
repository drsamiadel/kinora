//! Tasks & reminders: a small to-do list in `<data dir>\tasks.json`, quick-add with natural due
//! times ("Call Sam 17:30", "Tea in 10m", "اتصل بأحمد بعد 10 دقائق", "Annemi ara yarın 9:00"),
//! reminders that expand the notch with a sound and offer Done / Snooze 10 min.

use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{settings, tr, trf, util};
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_RETURN};

use crate::island::with;
use crate::logic::{self, Task};
use crate::sys;
use crate::view::*;

const CF_UNICODETEXT: u32 = 13;
const MAX_INPUT: usize = 200;

/// Open the quick-add field (home button, Win+Alt+J).
pub fn quick_add(c: &mut Ctl) {
    c.run(|n, c| n.acts.tasks.quick_add(c));
}

fn file_path() -> std::path::PathBuf {
    util::data_dir().join("tasks.json")
}

#[derive(Default)]
pub struct Tasks {
    tasks: Vec<Task>,
    alerts: Vec<i64>,
    loaded: bool,
    started: bool,
    open: bool,
    shown_exp: bool,
    input: String,
    scroll: usize,
    rem_t: TimerId,
}

impl Tasks {
    fn load(&mut self) {
        self.tasks = util::read_text(&file_path()).map(|s| logic::tasks_from_json(&s)).unwrap_or_default();
    }

    fn save(&self) {
        if let Err(e) = util::write_atomic(&file_path(), logic::tasks_to_json(&self.tasks).as_bytes()) {
            util::log(format!("notch: could not save tasks.json ({e})"));
        }
    }

    pub fn start(&mut self, c: &mut Ctl) {
        if self.started {
            return;
        }
        if !self.loaded {
            self.load();
            self.loaded = true;
        }
        self.started = true;
        self.schedule(c);
    }

    pub fn stop(&mut self) {
        if !self.started {
            return;
        }
        self.started = false;
        runtime::cancel(std::mem::take(&mut self.rem_t));
        self.open = false;
    }

    /// Clock / power changes: re-check due times.
    pub fn recheck(&mut self, c: &mut Ctl) {
        if self.started {
            self.schedule(c);
        }
    }

    pub fn quick_add(&mut self, c: &mut Ctl) {
        if !self.started || !settings::get_bool("notch.tasks", true) {
            return;
        }
        self.open = true;
        c.stick(true);
        c.select(Act::Tasks);
        c.focus_text(Act::Tasks, 1);
    }

    fn pending(&self) -> usize {
        self.tasks.iter().filter(|t| !t.done).count()
    }

    fn find(&self, id: i64) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    fn next_due(&self) -> Option<&Task> {
        self.tasks.iter().filter(|t| !t.done && t.due != 0).min_by_key(|t| t.due)
    }

    fn visible_rows(&self) -> usize {
        self.tasks.len().clamp(1, 5)
    }

    fn schedule(&mut self, c: &mut Ctl) {
        runtime::cancel(std::mem::take(&mut self.rem_t));
        if !self.started {
            return;
        }
        let now = sys::epoch_now();
        let (fired, next) = logic::check_due(&mut self.tasks, now);
        if !fired.is_empty() {
            for id in fired {
                if !self.alerts.contains(&id) {
                    self.alerts.push(id);
                }
            }
            self.save();
            if settings::get_bool("notch.tasks", true) {
                if settings::get_bool("notch.tasks.sound", true) {
                    sys::sound("Notification.Reminder");
                }
                c.peek(Act::Tasks, 15_000);
            }
            c.update();
        }
        if let Some(next) = next {
            self.rem_t = runtime::after(logic::recheck_delay_ms(next, now), || {
                with(|n, c| {
                    n.acts.tasks.rem_t = TimerId(0);
                    n.acts.tasks.schedule(c);
                })
            });
        }
    }

    /// Add a task from outside the notch (the browser extension's "Add to Kinora tasks").
    pub(crate) fn add_text(&mut self, c: &mut Ctl, text: &str) {
        let s = text.trim();
        if s.is_empty() {
            return;
        }
        let (text, due) = logic::parse_quick(s, &sys::WinClock);
        let id = logic::new_task_id(&self.tasks, sys::epoch_now());
        self.tasks.push(Task { id, due, text, ..Default::default() });
        self.save();
        self.schedule(c);
        c.update();
    }

    fn commit(&mut self, c: &mut Ctl) {
        let s = self.input.trim().to_owned();
        if s.is_empty() {
            return;
        }
        let (text, due) = logic::parse_quick(&s, &sys::WinClock);
        let id = logic::new_task_id(&self.tasks, sys::epoch_now());
        self.tasks.push(Task { id, due, text, ..Default::default() });
        self.input.clear();
        self.scroll = self.tasks.len().saturating_sub(self.visible_rows());
        self.save();
        self.schedule(c);
        c.update();
    }

    fn resolve_alert(&mut self, c: &mut Ctl, done: bool) {
        if self.alerts.is_empty() {
            return;
        }
        let id = self.alerts.remove(0);
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            if done {
                t.done = true;
            } else {
                t.due = sys::epoch_now() + 600;
                t.notified = false;
            }
        }
        sys::stop_sound();
        self.save();
        self.schedule(c);
        if !self.alerts.is_empty() {
            c.peek(Act::Tasks, 15_000);
        }
        c.update();
    }

    fn paste(&mut self, hwnd: HWND) {
        unsafe {
            if OpenClipboard(Some(hwnd)).is_err() {
                return;
            }
            if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if !p.is_null() {
                    let s = util::from_pwstr(p);
                    let _ = GlobalUnlock(g);
                    let s: String = s.chars().map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c }).collect();
                    let room = MAX_INPUT.saturating_sub(self.input.chars().count());
                    self.input.extend(s.chars().take(room));
                }
            }
            let _ = CloseClipboard();
        }
    }

    fn paint_alert(&mut self, v: &mut View, r: Rect, a: f32) {
        let t = self.alerts.first().and_then(|id| self.find(*id)).cloned();
        let ic = v.mir(rc(r.left, r.top + 4.0, r.left + 44.0, r.top + 48.0), r);
        v.fill_round(ic, 22.0, gfx::rgba(0xFF9F0A, a * 0.9));
        v.icon("\u{EA8F}", ic, gfx::rgba(0xFFFFFF, a), 18.0);
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        v.label(&tr("Reminder"), v.mir(rc(r.left + 56.0, r.top + 2.0, r.right, r.top + 18.0), r), dim, 11.0);
        v.label_b(t.as_ref().map(|t| t.text.as_str()).unwrap_or(""), v.mir(rc(r.left + 56.0, r.top + 18.0, r.right, r.top + 44.0), r), fg, 16.0);
        if let Some(t) = t.as_ref().filter(|t| t.due != 0) {
            v.label(&sys::fmt_clock(t.due), v.mir(rc(r.left + 56.0, r.top + 44.0, r.right, r.top + 60.0), r), faint, 11.0);
        }
        let y = r.bottom - 30.0;
        v.chip(102, v.mir(rc(r.right - 250.0, y, r.right - 116.0, y + 28.0), r), Some("\u{E708}"), &tr("Snooze 10 min"), a, false);
        v.chip(101, v.mir(rc(r.right - 108.0, y, r.right, y + 28.0), r), Some("\u{E73E}"), &tr("Done"), a, true);
        if self.alerts.len() > 1 {
            v.label(&trf!("+%d more", self.alerts.len() - 1), v.mir(rc(r.left, y, r.left + 100.0, y + 28.0), r), faint, 11.0);
        }
    }
}

impl Activity for Tasks {
    fn active(&self) -> bool {
        self.started && settings::get_bool("notch.tasks", true) && (self.pending() > 0 || self.open || self.shown_exp || !self.alerts.is_empty())
    }
    fn urgency(&self) -> i32 {
        if self.alerts.is_empty() {
            0
        } else {
            URG_IMPORTANT
        }
    }
    fn compact_width(&self) -> f32 {
        if self.alerts.is_empty() {
            250.0
        } else {
            280.0
        }
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        if let Some(id) = self.alerts.first() {
            let text = self.find(*id).map(|t| t.text.clone()).unwrap_or_default();
            v.icon("\u{EA8F}", v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), gfx::rgba(0xFF9F0A, a), 14.0);
            v.label_b(&text, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
            return;
        }
        let ac = v.accent(a);
        v.icon("\u{E762}", v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), ac, 13.0);
        if let Some(n) = self.next_due().cloned() {
            let when = sys::due_text(n.due);
            let ww = num_width(&when, 11.0, false) + 4.0;
            v.label(&n.text, v.mir(rc(r.left + 28.0, r.top, r.right - ww - 6.0, r.bottom), r), fg, 12.0);
            v.label_ex(&when, v.mir(rc(r.right - ww, r.top, r.right, r.bottom), r), dim, 11.0, false, Align::Trailing, false);
        } else {
            let p = self.pending();
            let s = match p {
                0 => tr("Tasks"),
                1 => trf!("%d task", p),
                _ => trf!("%d tasks", p),
            };
            v.label(&s, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        if !self.alerts.is_empty() {
            (400.0, 124.0)
        } else {
            (420.0, 70.0 + self.visible_rows() as f32 * 30.0 + 10.0)
        }
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if !self.alerts.is_empty() {
            self.paint_alert(v, r, a);
            return;
        }
        // Quick-add row (+ export / copy once there is something to export).
        let input = self.input.clone();
        let tools = if self.tasks.is_empty() { 0.0 } else { 68.0 };
        v.field(1, v.mir(rc(r.left, r.top, r.right - 38.0 - tools, r.top + 30.0), r), &input, &tr("Add a task…  e.g. Call Sam 17:30"), a);
        if tools > 0.0 {
            // Save as Markdown / CSV / JSON, copy as text.
            v.button(3, v.mir(rc(r.right - 102.0, r.top, r.right - 72.0, r.top + 30.0), r), "\u{E74E}", 12.0, a * 0.85, false);
            v.button(4, v.mir(rc(r.right - 68.0, r.top, r.right - 38.0, r.top + 30.0), r), "\u{E8C8}", 12.0, a * 0.85, false);
        }
        v.button(2, v.mir(rc(r.right - 30.0, r.top, r.right, r.top + 30.0), r), "\u{E710}", 12.0, a, true);
        let y = r.top + 40.0;
        v.region(5, rc(r.left, y, r.right, r.bottom), Hit::Button); // wheel scrolling
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        if self.tasks.is_empty() {
            v.label_ex(&tr("No tasks. Enjoy your day!"), rc(r.left, y, r.right, y + 30.0), faint, 12.0, false, Align::Center, false);
            return;
        }
        let rows = self.visible_rows();
        self.scroll = self.scroll.min(self.tasks.len().saturating_sub(rows));
        let now = sys::epoch_now();
        for k in 0..rows {
            let i = self.scroll + k;
            let Some(t) = self.tasks.get(i).cloned() else { break };
            let ry = y + k as f32 * 30.0;
            let row = rc(r.left, ry, r.right, ry + 28.0);
            let hov = v.hover(row);
            if hov {
                let f = v.fill(a * 0.6);
                v.fill_round(row, 8.0, f);
            }
            let cb = v.mir(rc(r.left + 4.0, ry + 4.0, r.left + 24.0, ry + 24.0), r);
            v.region(1000 + i as i32, cb, Hit::Button);
            if t.done {
                let ac = v.accent(a);
                v.fill_round(cb, 10.0, ac);
                let at = v.accent_text(a);
                v.icon("\u{E73E}", cb, at, 10.0);
            } else {
                v.stroke_round(cb, 10.0, dim, 1.5);
            }
            let when = sys::due_text(t.due);
            let chip_w = if when.is_empty() { 26.0 } else { num_width(&when, 11.0, false) + 30.0 };
            let right = r.right - if hov { 30.0 } else { 2.0 };
            let chip = v.mir(rc(right - chip_w, ry + 3.0, right, ry + 25.0), r);
            if when.is_empty() {
                if hov {
                    v.button(2000 + i as i32, chip, "\u{E823}", 11.0, a * 0.8, false);
                } else {
                    v.region(2000 + i as i32, chip, Hit::Button);
                }
            } else {
                let overdue = t.due <= now && !t.done;
                v.region(2000 + i as i32, chip, Hit::Button);
                let bg = if overdue { gfx::rgba(0xFF453A, a * 0.25) } else { v.fill(a * if v.hover(chip) { 1.6 } else { 1.0 }) };
                v.fill_round(chip, 11.0, bg);
                v.icon("\u{E823}", v.mir(rc(chip.left + 4.0, chip.top, chip.left + 22.0, chip.bottom), chip), dim, 10.0);
                let tc = if overdue { gfx::rgba(0xFF6961, a) } else { dim };
                v.label(&when, v.mir(rc(chip.left + 22.0, chip.top, chip.right - 4.0, chip.bottom), chip), tc, 11.0);
            }
            v.label(&t.text, v.mir(rc(r.left + 32.0, ry, right - chip_w - 6.0, ry + 28.0), r), if t.done { faint } else { fg }, 13.0);
            if t.done {
                let tw = text_width(&t.text, 13.0, false).min(right - chip_w - 6.0 - (r.left + 32.0));
                let line = v.mir(rc(r.left + 32.0, ry + 13.5, r.left + 32.0 + tw, ry + 14.5), r);
                v.fill_round(line, 0.0, faint);
            }
            if hov {
                v.button(3000 + i as i32, v.mir(rc(r.right - 26.0, ry + 2.0, r.right - 2.0, ry + 26.0), r), "\u{E711}", 10.0, a, false);
            }
        }
        if self.tasks.len() > rows {
            let more = trf!("%d of %d", (self.scroll + rows).min(self.tasks.len()), self.tasks.len());
            v.label_ex(&more, v.mir(rc(r.right - 80.0, r.bottom - 4.0, r.right, r.bottom + 8.0), r), faint, 9.0, false, Align::Trailing, false);
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        let n = self.tasks.len();
        match id {
            2 => self.commit(c),
            3 => {
                self.save();
                crate::export::save_dialog();
            }
            4 => {
                self.save();
                crate::export::copy_text();
            }
            101 => self.resolve_alert(c, true),
            102 => self.resolve_alert(c, false),
            1000..=1999 if ((id - 1000) as usize) < n => {
                let t = &mut self.tasks[(id - 1000) as usize];
                t.done = !t.done;
                self.save();
                self.schedule(c);
                c.update();
            }
            2000..=2999 if ((id - 2000) as usize) < n => {
                let now = sys::epoch_now();
                let t = &mut self.tasks[(id - 2000) as usize];
                t.due = logic::cycle_due(t.due, now, sys::at_local(1, 9, 0));
                t.notified = false;
                self.save();
                self.schedule(c);
                c.redraw();
            }
            3000..=3999 if ((id - 3000) as usize) < n => {
                let t = self.tasks.remove((id - 3000) as usize);
                self.alerts.retain(|x| *x != t.id);
                self.save();
                self.schedule(c);
                c.update();
            }
            _ => {}
        }
    }
    fn on_right_click(&mut self, c: &mut Ctl, id: i32) {
        if (1000..2000).contains(&id) {
            self.on_action(c, id + 2000); // right-click the checkbox = delete
        }
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, d: f32) -> bool {
        if id != 5 && id < 1000 {
            return false;
        }
        let max = self.tasks.len().saturating_sub(self.visible_rows()) as i32;
        let ns = (self.scroll as i32 - d as i32).clamp(0, max);
        if ns as usize == self.scroll {
            return max > 0;
        }
        self.scroll = ns as usize;
        c.redraw();
        true
    }
    fn on_char(&mut self, _c: &mut Ctl, ch: char) {
        if self.input.chars().count() < MAX_INPUT {
            self.input.push(ch);
        }
    }
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {
        if vk == VK_RETURN.0 as u32 {
            self.commit(c);
        } else if vk == VK_BACK.0 as u32 && !self.input.is_empty() {
            if ctrl {
                let t = self.input.trim_end_matches(' ').len();
                self.input.truncate(t);
                let cut = self.input.rfind(' ').map(|i| i + 1).unwrap_or(0);
                self.input.truncate(cut);
            } else {
                self.input.pop();
            }
        } else if ctrl && vk == 'V' as u32 {
            self.paste(c.hwnd);
        }
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        let was_exp = self.shown_exp;
        self.shown_exp = shown && expanded;
        if !shown || !expanded {
            // Collapsing: drop finished tasks and close the empty list.
            let mut changed = false;
            let before = self.tasks.len();
            self.tasks.retain(|t| !t.done);
            if self.tasks.len() != before {
                self.save();
                changed = true;
            }
            if self.open && !c.text_focused(Act::Tasks, 1) {
                self.open = false;
                changed = true;
            }
            if changed || was_exp {
                c.update();
            }
        }
    }
}
