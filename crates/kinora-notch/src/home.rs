//! Home: the idle clock (compact: time, optional date; expanded: big clock, date, battery /
//! Do Not Disturb, a small rail of pinned quick actions on the leading side, and a row with
//! Record, Time, Tasks, the assistant mic (talk to Kinora, see [`crate::assistant`]), Quick actions
//! and Settings).
//!
//! Panels slide in over the clock: Time (Timer / Stopwatch / Focus), Quick actions (a grid of
//! [`crate::actions`]), the surah picker (search + list of the 114 surahs; long-press or
//! right-click the Quran action) and the quick-actions editor (show / hide, order, pin to the
//! rail; also opened from Settings) and Focus (the "focus" quick action: switches for the browser
//! extension's anti-doomscrolling features and a Pomodoro focus session, see [`crate::focus`]).
//! While a timer, stopwatch or Pomodoro is in progress the Time chip shows its live time and opens
//! that activity directly.

use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{i18n, services, settings, tr, trf, util};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DOWN, VK_NEXT, VK_PRIOR, VK_RETURN, VK_UP};

use crate::actions;
use crate::focus;
use crate::island::with;
use crate::logic::{edit_order, move_action, surah_search, toggle_action, toggle_pin, GroupState, RAIL_MAX};
use crate::surahs;
use crate::sys;
use crate::timer::{self, Mode};
use crate::view::*;

// Region ids.
const ID_TASKS: i32 = 4;
const ID_SETTINGS: i32 = 5;
const ID_RECORD: i32 = 6;
const ID_TIME: i32 = 7;
const ID_PRAYER: i32 = 8;
const ID_APPS: i32 = 9;
const ID_EDIT: i32 = 10;
const ID_SEARCH: i32 = 11;
/// Mic button of the clock row: talk to the assistant (`kinora-assistant`).
const ID_ASK: i32 = 12;
const ID_BACK: i32 = 30;
const ID_ITEM: i32 = 31; // ..=33
/// "Alarm" row of the Time panel.
const ID_ALARM: i32 = 34;
/// Focus panel: rows (session, then the switches), End, "More in Settings", the connect note.
const ID_F_ROW: i32 = 40; // ..=46
const ID_F_END: i32 = 47;
const ID_F_MORE: i32 = 48;
const ID_F_NOTE: i32 = 49;
const ID_RAIL: i32 = 60; // ..=62
const ID_TILE: i32 = 100; // ..=199
const ID_E_SHOW: i32 = 200; // ..=299
const ID_E_PIN: i32 = 300;
const ID_E_UP: i32 = 400;
const ID_E_DOWN: i32 = 500;
const ID_SURAH: i32 = 1000;
/// "Continue" (resume the saved Quran position) in the surah picker.
const ID_RESUME: i32 = 1190;

/// Panel slide duration (s).
const SLIDE: f64 = 0.24;
/// Panel slide distance (units).
const SLIDE_DX: f32 = 28.0;
/// Clock glyph of the Time chip.
const CLOCK: &str = "\u{E121}";
/// Quick actions glyph ("all apps").
const APPS: &str = "\u{E71D}";

/// Widths (units) of the home card and of the wider panels.
const HOME_W: f32 = 404.0;
const PANEL_W: f32 = 420.0;
/// Header row of a panel (back button, title).
const HEAD_H: f32 = 28.0;
/// Gap between the header and the body, and between grid tiles.
const GAP: f32 = 8.0;
/// Quick-action tile size (height) and grid columns.
const TILE_H: f32 = 66.0;
const COLS: usize = 4;
/// Visible list rows (surah picker, editor) and their heights.
const ROWS: usize = 6;
const SURAH_ROW: f32 = 28.0;
const EDIT_ROW: f32 = 30.0;
/// Focus panel: row height (two lines), rows (session + switches), note / footer line height.
const FOCUS_ROW: f32 = 38.0;
const FOCUS_N: usize = 1 + focus::ROWS.len();
const FOCUS_LINE: f32 = 22.0;
/// Card padding above / below the content (see `draw_act`): top 10–12, bottom 12.
const PAD_V: f32 = 24.0;

const MENU: [(Mode, &str, &str); 3] = [
    (Mode::Timer, "Timer", "Count down from a set time"),
    (Mode::Watch, "Stopwatch", "Elapsed time, with laps"),
    (Mode::Pomo, "Focus (Pomodoro)", "Focus rounds with breaks"),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Panel {
    #[default]
    Clock,
    Time,
    Apps,
    Surah,
    Edit,
    Focus,
}

fn depth(p: Panel) -> u8 {
    match p {
        Panel::Clock => 0,
        Panel::Time | Panel::Apps | Panel::Focus => 1,
        Panel::Surah | Panel::Edit => 2,
    }
}

#[derive(Default)]
pub struct Home {
    tick: TimerId,
    /// Shown and expanded.
    exp: bool,
    /// Panel shown (or sliding in).
    panel: Panel,
    /// Panel sliding out.
    from: Panel,
    /// When the slide started.
    slide_t: f64,
    /// Surah search text, its matches, the highlighted match.
    query: String,
    matches: Vec<u16>,
    sel: usize,
    /// First visible row of the list panels.
    scroll: usize,
    /// Focus panel: the browser host is registered (read when the panel opens).
    ext_ok: bool,
}

/// Open the quick-actions editor in the notch (Settings → Notch → Quick actions).
pub fn open_editor() {
    with(|n, c| {
        c.select(Act::Home);
        c.stick(true);
        n.acts.home.set_panel(Panel::Edit, c);
    });
}

/// Open the Focus panel (the "focus" quick action).
pub fn open_focus(c: &mut Ctl) {
    c.run(|n, c| {
        c.select(Act::Home);
        c.stick(true);
        n.acts.home.set_panel(Panel::Focus, c);
    });
}

fn label_lang() -> &'static str {
    match i18n::code() {
        "ar" => "ar",
        "tr" => "tr",
        _ => "en",
    }
}

impl Home {
    fn schedule(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        // While expanded with a timer counting, follow its seconds (the Time chip shows it).
        let ms = match timer::live() {
            Some(l) if self.exp && l.running && settings::get_bool("notch.timer", true) => l.next_ms,
            _ => sys::ms_to_next_minute(),
        };
        self.tick = runtime::after(ms, || {
            with(|n, c| {
                n.acts.home.tick = TimerId(0);
                c.update();
                c.redraw();
                if c.is_showing(Act::Home) {
                    n.acts.home.schedule();
                }
            })
        });
    }
    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
    }

    fn set_panel(&mut self, p: Panel, c: &mut Ctl) {
        if self.panel == p {
            return;
        }
        if self.panel == Panel::Surah && c.text_focused(Act::Home, ID_SEARCH) {
            c.blur_text();
        }
        self.from = self.panel;
        self.panel = p;
        self.slide_t = util::now();
        self.scroll = 0;
        if p == Panel::Surah {
            self.query.clear();
            self.matches = surah_search("");
            self.sel = 0;
            c.focus_text(Act::Home, ID_SEARCH);
        }
        if p == Panel::Focus {
            self.ext_ok = focus::connected();
        }
        c.update();
        c.redraw();
    }

    /// Back one level.
    fn back(&mut self, c: &mut Ctl) {
        let to = match self.panel {
            Panel::Surah | Panel::Edit => Panel::Apps,
            _ => Panel::Clock,
        };
        self.set_panel(to, c);
    }

    fn reset(&mut self) {
        self.panel = Panel::Clock;
        self.from = Panel::Clock;
        self.slide_t = 0.0;
        self.scroll = 0;
    }

    /// Slide progress 0..1.
    fn slide_k(&self) -> f32 {
        ((util::now() - self.slide_t) / SLIDE).clamp(0.0, 1.0) as f32
    }

    fn panel_size(&self, p: Panel) -> (f32, f32) {
        match p {
            Panel::Clock => (HOME_W, 136.0),
            Panel::Time => (HOME_W, if alarms_on() { 188.0 } else { 156.0 }),
            Panel::Apps => {
                let n = actions::shown().len().max(1);
                let rows = n.div_ceil(COLS) as f32;
                (PANEL_W, HEAD_H + GAP + rows * TILE_H + (rows - 1.0) * 6.0 + PAD_V)
            }
            Panel::Surah => (PANEL_W, HEAD_H + GAP + ROWS as f32 * SURAH_ROW + PAD_V),
            Panel::Edit => (PANEL_W, HEAD_H + GAP + ROWS as f32 * EDIT_ROW + PAD_V),
            Panel::Focus => {
                let note = if self.ext_ok { 0.0 } else { FOCUS_LINE };
                (PANEL_W, HEAD_H + GAP + FOCUS_N.min(ROWS) as f32 * FOCUS_ROW + 4.0 + note + FOCUS_LINE + PAD_V)
            }
        }
    }

    fn paint_panel(&mut self, p: Panel, v: &mut View, r: Rect, a: f32) {
        match p {
            Panel::Clock => self.paint_home(v, r, a),
            Panel::Time => self.paint_time(v, r, a),
            Panel::Apps => self.paint_apps(v, r, a),
            Panel::Surah => self.paint_surah(v, r, a),
            Panel::Edit => self.paint_edit(v, r, a),
            Panel::Focus => self.paint_focus(v, r, a),
        }
    }

    /// Header: back button, glyph, title; returns the rest of the header row (trailing room).
    fn header(v: &mut View, r: Rect, glyph: &str, title: &str, a: f32) -> Rect {
        let (fg, dim) = (v.fg(a), v.dim(a));
        let back = if v.rtl() { "\u{E72A}" } else { "\u{E72B}" };
        v.button(ID_BACK, v.mir(rc(r.left, r.top, r.left + HEAD_H, r.top + HEAD_H), r), back, 11.0, a, true);
        v.icon(glyph, v.mir(rc(r.left + 36.0, r.top, r.left + 54.0, r.top + HEAD_H), r), dim, 12.0);
        let tw = text_width(title, 13.0, true) + 4.0;
        v.label_b(title, v.mir(rc(r.left + 60.0, r.top, r.left + 60.0 + tw, r.top + HEAD_H), r), fg, 13.0);
        rc(r.left + 60.0 + tw + 8.0, r.top, r.right, r.top + HEAD_H)
    }

    fn paint_home(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fc, dc) = (v.fg(a), v.dim(a));
        // Pinned quick actions: a small vertical rail on the leading side.
        let rail = actions::rail();
        let r = if rail.is_empty() {
            r
        } else {
            let n = rail.len() as f32;
            let (bh, gap) = (28.0, 6.0);
            let y0 = (r.top + r.bottom) / 2.0 - (n * bh + (n - 1.0) * gap) / 2.0;
            for (i, id) in rail.iter().enumerate() {
                let y = y0 + i as f32 * (bh + gap);
                let br = v.mir(rc(r.left, y, r.left + bh, y + bh), r);
                let lk = actions::look(id);
                let rid = ID_RAIL + i as i32;
                v.region(rid, br, Hit::Button);
                let k = if v.pressed(rid) { 2.2 } else if v.hover(br) { 1.6 } else { 1.0 };
                let bg = if lk.on { tile_on(v, &lk, a * if k > 1.0 { 0.85 } else { 1.0 }) } else { v.fill(a * k) };
                v.fill_round(br, bh / 2.0, bg);
                let gc = if lk.on { v.accent_text(a) } else { v.fg(a) };
                v.icon(lk.glyph, br, gc, 12.0);
            }
            let line = v.faint(a * 0.6);
            v.fill_round(v.mir(rc(r.left + bh + 7.0, r.top + 8.0, r.left + bh + 8.0, r.bottom - 8.0), r), 0.0, line);
            v.mir(rc(r.left + bh + 16.0, r.top, r.right, r.bottom), r)
        };
        // Clock and date centred (the status icons sit in the top corner).
        v.label_ex(&sys::time_now(), rc(r.left, r.top, r.right, r.top + 40.0), fc, 30.0, true, Align::Center, false);
        v.label_ex(&sys::date_now(true), rc(r.left, r.top + 40.0, r.right, r.top + 58.0), dc, 13.0, false, Align::Center, false);
        // Status corner: battery and Do Not Disturb (fixed width for the percentage).
        let mut x = r.right;
        if let Some((ac, pct)) = sys::battery() {
            let s = format!("{pct}%");
            let tw = num_width("100%", 12.0, false) + 2.0;
            v.label_ex(&s, v.mir(rc(x - tw, r.top + 4.0, x, r.top + 22.0), r), dc, 12.0, false, Align::Trailing, false);
            x -= tw + 4.0;
            v.icon(if ac { "\u{E945}" } else { "\u{E83F}" }, v.mir(rc(x - 16.0, r.top + 4.0, x, r.top + 22.0), r), dc, 13.0);
            x -= 24.0;
        }
        if services::dnd_active() {
            v.icon("\u{E708}", v.mir(rc(x - 16.0, r.top + 4.0, x, r.top + 22.0), r), dc, 13.0);
        }
        // Next prayer (top-leading corner): opens the prayer panel.
        if let Some(line) = crate::faith::chip_text() {
            let lw = (num_width(&line, 11.0, false) + 30.0).min(118.0);
            let pr = v.mir(rc(r.left - 4.0, r.top + 2.0, r.left + lw, r.top + 24.0), r);
            v.region(ID_PRAYER, pr, Hit::Button);
            if v.hover(pr) {
                let f = v.fill(a);
                v.fill_round(pr, 11.0, f);
            }
            v.icon(crate::faith::MOON, v.mir(rc(pr.left + 4.0, pr.top, pr.left + 20.0, pr.bottom), pr), gfx::rgba(crate::quran::GOLD, a), 11.0);
            v.label(&line, v.mir(rc(pr.left + 22.0, pr.top, pr.right - 4.0, pr.bottom), pr), dc, 11.0);
        }
        let timer_on = settings::get_bool("notch.timer", true);
        let tasks_on = settings::get_bool("notch.tasks", true);
        let rec_on = settings::get_bool("notch.recording", true);
        let live = if timer_on { timer::live() } else { None };
        let time_text = live.as_ref().map(|l| l.text.clone()).unwrap_or_else(|| tr("Time"));
        let time_glyph = live.as_ref().map(|l| timer::glyph_for(l.mode)).unwrap_or(CLOCK);
        // (id, glyph, text, shown); empty text = round icon button.
        let buttons: [(i32, &str, String, bool); 6] = [
            (ID_RECORD, "", String::new(), rec_on),
            (ID_TIME, time_glyph, time_text, timer_on),
            (ID_TASKS, "\u{E762}", tr("Tasks"), tasks_on),
            (ID_ASK, crate::assistant::GLYPH, String::new(), kinora_assistant::enabled()),
            (ID_APPS, APPS, String::new(), true),
            (ID_SETTINGS, "\u{E713}", String::new(), true),
        ];
        let (y, gap, icon_w) = (r.bottom - 28.0, 6.0, 28.0);
        let shown: Vec<_> = buttons.into_iter().filter(|b| b.3).collect();
        let icons = shown.iter().filter(|b| b.2.is_empty()).count() as f32;
        let chips = (shown.len() as f32 - icons).max(1.0);
        let bw = ((r.right - r.left) - icon_w * icons - gap * (shown.len() as f32 - 1.0)) / chips;
        let mut bx = r.left;
        for (id, g, t, _) in shown {
            let w = if t.is_empty() { icon_w } else { bw };
            let br = v.mir(rc(bx, y, bx + w, y + 28.0), r);
            match id {
                ID_RECORD => {
                    v.button(id, br, "", 13.0, a, true);
                    v.dot((br.left + br.right) / 2.0, (br.top + br.bottom) / 2.0, 5.5, gfx::rgba(0xFF453A, a));
                }
                ID_SETTINGS | ID_APPS | ID_ASK => v.button(id, br, g, 13.0, a, true),
                // A counting timer lights the chip up.
                ID_TIME => v.chip(id, br, Some(g), &t, a, live.as_ref().is_some_and(|l| l.running)),
                _ => v.chip(id, br, Some(g), &t, a, false),
            }
            bx += w + gap;
        }
    }

    fn paint_time(&mut self, v: &mut View, r: Rect, a: f32) {
        Self::header(v, r, CLOCK, &tr("Time"), a);
        let alarm_on = alarms_on();
        let name_w = MENU
            .iter()
            .map(|(_, n, _)| text_width(&tr(n), 12.0, true))
            .chain(alarm_on.then(|| text_width(&tr("Alarm"), 12.0, true)))
            .fold(0.0f32, f32::max)
            .min(150.0)
            + 14.0;
        for (i, (m, name, hint)) in MENU.iter().enumerate() {
            let top = r.top + HEAD_H + 6.0 + i as f32 * 32.0;
            menu_row(v, rc(r.left, top, r.right, top + 30.0), ID_ITEM + i as i32, timer::glyph_for(*m), &tr(name), &tr(hint), name_w, a);
        }
        if alarm_on {
            // Alarms: list, add / edit (see `crate::alarm`).
            let top = r.top + HEAD_H + 6.0 + MENU.len() as f32 * 32.0;
            let hint = match crate::alarm::next_ring() {
                Some(at) => trf!("Next alarm %s", sys::due_text(at)),
                None => tr("Ring at a set time, once or on repeat"),
            };
            menu_row(v, rc(r.left, top, r.right, top + 30.0), ID_ALARM, crate::alarm::GLYPH, &tr("Alarm"), &hint, name_w, a);
        }
    }

    fn paint_apps(&mut self, v: &mut View, r: Rect, a: f32) {
        let rest = Self::header(v, r, APPS, &tr("Quick actions"), a);
        let et = tr("Edit");
        let ew = text_width(&et, 12.0, false) + 44.0;
        v.chip(ID_EDIT, v.mir(rc(rest.right - ew, r.top, rest.right, r.top + HEAD_H), r), Some("\u{E70F}"), &et, a, false);
        let list = actions::shown();
        let top = r.top + HEAD_H + GAP;
        if list.is_empty() {
            let dim = v.dim(a);
            v.label_ex(&tr("No quick actions chosen. Pick some with Edit."), rc(r.left, top, r.right, top + TILE_H), dim, 12.0, false, Align::Center, true);
            return;
        }
        let tw = ((r.right - r.left) - 6.0 * (COLS as f32 - 1.0)) / COLS as f32;
        for (i, id) in list.iter().enumerate() {
            let (col, row) = ((i % COLS) as f32, (i / COLS) as f32);
            let x = r.left + col * (tw + 6.0);
            let y = top + row * (TILE_H + 6.0);
            let tr_ = v.mir(rc(x, y, x + tw, y + TILE_H), r);
            tile(v, ID_TILE + i as i32, tr_, &actions::look(id), a);
        }
    }

    fn paint_surah(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let back = if v.rtl() { "\u{E72A}" } else { "\u{E72B}" };
        v.button(ID_BACK, v.mir(rc(r.left, r.top, r.left + HEAD_H, r.top + HEAD_H), r), back, 11.0, a, true);
        // "Continue" resumes where the user stopped listening (shown once something was played).
        let has_last = !kinora_shell_core::settings::get_str("quran.last", "").is_empty();
        let resume_w = if has_last { text_width(&tr("Continue"), 12.0, false) + 46.0 } else { 0.0 };
        let field = v.mir(rc(r.left + HEAD_H + 8.0, r.top, r.right - resume_w - if has_last { 8.0 } else { 0.0 }, r.top + HEAD_H), r);
        v.field(ID_SEARCH, field, &self.query, &tr("Choose surah: name or number"), a);
        if has_last {
            v.chip(ID_RESUME, v.mir(rc(r.right - resume_w, r.top, r.right, r.top + HEAD_H), r), Some("\u{E768}"), &tr("Continue"), a, true);
        }
        let top = r.top + HEAD_H + GAP;
        let list = rc(r.left, top, r.right, top + ROWS as f32 * SURAH_ROW);
        if self.matches.is_empty() {
            v.label_ex(&tr("No surah matches"), list, dim, 12.0, false, Align::Center, false);
            return;
        }
        let lang = label_lang();
        let num_w = num_width("000", 11.0, true) + 14.0;
        let end = (self.scroll + ROWS).min(self.matches.len());
        for (row_i, i) in (self.scroll..end).enumerate() {
            let n = self.matches[i];
            let y = top + row_i as f32 * SURAH_ROW;
            let row = v.mir(rc(r.left, y + 1.0, r.right - 8.0, y + SURAH_ROW - 1.0), r);
            let id = ID_SURAH + n as i32;
            v.region(id, row, Hit::Button);
            let k = if v.pressed(id) { 2.0 } else if v.hover(row) || i == self.sel { 1.3 } else { 0.0 };
            if k > 0.0 {
                let f = v.fill(a * k);
                v.fill_round(row, 8.0, f);
            }
            let nb = v.mir(rc(row.left + 4.0, row.top + 4.0, row.left + num_w, row.bottom - 4.0), row);
            let nf = v.fill(a * 0.9);
            v.fill_round(nb, 6.0, nf);
            v.label_ex(&n.to_string(), nb, dim, 11.0, true, Align::Center, false);
            let primary = surahs::name(n, lang);
            let second = if lang == "ar" { surahs::name(n, "en") } else { surahs::name(n, "ar") };
            let pw = (text_width(primary, 12.0, true) + 8.0).min((row.right - row.left) * 0.55);
            v.label_b(primary, v.mir(rc(row.left + num_w + 10.0, row.top, row.left + num_w + 10.0 + pw, row.bottom), row), fg, 12.0);
            v.label_ex(second, v.mir(rc(row.left + num_w + 18.0 + pw, row.top, row.right - 8.0, row.bottom), row), faint, 11.5, false, Align::Trailing, false);
        }
        scrollbar(v, rc(r.right - 3.0, list.top + 2.0, r.right, list.bottom - 2.0), r, self.scroll, ROWS, self.matches.len(), a);
    }

    fn paint_edit(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let rest = Self::header(v, r, "\u{E70F}", &tr("Edit quick actions"), a);
        let shown = actions::shown();
        let rail = actions::rail();
        let hint = trf!("Side rail %d/%d", rail.len(), RAIL_MAX);
        v.label_ex(&hint, v.mir(rest, r), faint, 11.0, false, Align::Trailing, false);
        let rows = edit_order(&shown);
        let top = r.top + HEAD_H + GAP;
        let end = (self.scroll + ROWS).min(rows.len());
        let bw = 26.0;
        for (row_i, i) in (self.scroll..end).enumerate() {
            let id = rows[i];
            let on = shown.contains(&id);
            let pinned = rail.contains(&id);
            let y = top + row_i as f32 * EDIT_ROW;
            let row = v.mir(rc(r.left, y + 1.0, r.right - 8.0, y + EDIT_ROW - 1.0), r);
            if v.hover(row) {
                let f = v.fill(a * 0.6);
                v.fill_round(row, 8.0, f);
            }
            let ii = i as i32;
            // Shown in the menu (check box).
            let cb = v.mir(rc(row.left + 4.0, row.top + 2.0, row.left + 4.0 + bw, row.bottom - 2.0), row);
            v.region(ID_E_SHOW + ii, cb, Hit::Button);
            let ck = if on { "\u{E73A}" } else { "\u{E739}" };
            let cc = if on { v.accent(a) } else { v.dim(a) };
            v.icon(ck, cb, cc, 14.0);
            v.icon(actions::glyph(id), v.mir(rc(row.left + 34.0, row.top, row.left + 54.0, row.bottom), row), if on { fg } else { faint }, 12.0);
            let lx = row.left + 60.0;
            let btns = 3.0 * bw + 2.0 * 4.0;
            v.label(&tr(actions::name(id)), v.mir(rc(lx, row.top, row.right - btns - 8.0, row.bottom), row), if on { fg } else { dim }, 12.0);
            // Pin to the rail, move up / down (only shown actions move).
            let x0 = row.right - btns;
            let pin_r = v.mir(rc(x0, row.top + 1.0, x0 + bw, row.bottom - 1.0), row);
            let can_pin = pinned || rail.len() < RAIL_MAX;
            small_button(v, ID_E_PIN + ii, pin_r, if pinned { "\u{E77A}" } else { "\u{E718}" }, a, pinned, can_pin);
            let up_r = v.mir(rc(x0 + bw + 4.0, row.top + 1.0, x0 + 2.0 * bw + 4.0, row.bottom - 1.0), row);
            let pos = shown.iter().position(|x| *x == id);
            small_button(v, ID_E_UP + ii, up_r, "\u{E70E}", a, false, pos.is_some_and(|p| p > 0));
            let dn_r = v.mir(rc(x0 + 2.0 * bw + 8.0, row.top + 1.0, x0 + 3.0 * bw + 8.0, row.bottom - 1.0), row);
            small_button(v, ID_E_DOWN + ii, dn_r, "\u{E70D}", a, false, pos.is_some_and(|p| p + 1 < shown.len()));
        }
        let list = rc(r.left, top, r.right, top + ROWS as f32 * EDIT_ROW);
        scrollbar(v, rc(r.right - 3.0, list.top + 2.0, r.right, list.bottom - 2.0), r, self.scroll, ROWS, rows.len(), a);
    }

    fn paint_focus(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        Self::header(v, r, focus::GLYPH, &tr("Focus"), a);
        let top = r.top + HEAD_H + GAP;
        let vis = FOCUS_N.min(ROWS);
        self.scroll = self.scroll.min(FOCUS_N - vis);
        let chev = if v.rtl() { "\u{E76B}" } else { "\u{E76C}" };
        let session = focus::session();
        for k in 0..vis {
            let i = self.scroll + k;
            let y = top + k as f32 * FOCUS_ROW;
            let row = v.mir(rc(r.left, y + 1.0, r.right - 8.0, y + FOCUS_ROW - 1.0), r);
            let id = ID_F_ROW + i as i32;
            v.region(id, row, Hit::Button);
            let kf = if v.pressed(id) { 2.0 } else if v.hover(row) { 1.4 } else { 0.55 };
            let f = v.fill(a * kf);
            v.fill_round(row, 10.0, f);
            // Row 0: the focus session; then the switches.
            let (glyph, name, sub, st) = if i == 0 {
                let name = if session.is_some() { tr("Focus session") } else { tr("Start a focus session") };
                let st = if session.is_some() { GroupState::On } else { GroupState::Off };
                (timer::glyph_for(Mode::Pomo), name, focus::session_text(), st)
            } else {
                let fr = &focus::ROWS[i - 1];
                (fr.glyph, tr(fr.title), focus::subtitle(i - 1), focus::state(i - 1))
            };
            let ic = v.mir(rc(row.left + 6.0, row.top + 5.0, row.left + 32.0, row.bottom - 5.0), row);
            let lit = i == 0 || st != GroupState::Off;
            let ib = if lit { v.accent(a * 0.9) } else { v.fill(a * 1.6) };
            v.fill_round(ic, 8.0, ib);
            let gc = if lit { v.accent_text(a) } else { fg };
            v.icon(glyph, ic, gc, 12.0);
            // Trailing: End (session in progress), chevron (start one) or the switch.
            let mid = (row.top + row.bottom) / 2.0;
            let tw = if i == 0 && session.is_some() {
                let et = tr("End");
                let ew = text_width(&et, 12.0, false) + 34.0;
                v.chip(ID_F_END, v.mir(rc(row.right - ew - 6.0, mid - 13.0, row.right - 6.0, mid + 13.0), row), Some("\u{E71A}"), &et, a, false);
                ew + 14.0
            } else if i == 0 {
                v.icon(chev, v.mir(rc(row.right - 24.0, row.top, row.right - 6.0, row.bottom), row), faint, 9.0);
                28.0
            } else {
                switch(v, v.mir(rc(row.right - 46.0, mid - 10.0, row.right - 10.0, mid + 10.0), row), st, a);
                54.0
            };
            let tx = row.left + 42.0;
            v.label_b(&name, v.mir(rc(tx, row.top + 2.0, row.right - tw, row.top + 19.0), row), fg, 12.0);
            v.label(&sub, v.mir(rc(tx, row.top + 18.0, row.right - tw, row.bottom - 2.0), row), dim, 10.5);
        }
        let list_bottom = top + vis as f32 * FOCUS_ROW;
        scrollbar(v, rc(r.right - 3.0, top + 2.0, r.right, list_bottom - 2.0), r, self.scroll, vis, FOCUS_N, a);
        let mut y = list_bottom + 4.0;
        // The extension only works once Chrome / Edge are connected (Settings → Browser).
        if !self.ext_ok {
            let t = tr("Connect the browser extension in Settings → Browser");
            let w = (text_width(&t, 11.0, false) + 34.0).min(r.right - r.left);
            let nr = v.mir(rc(r.left, y, r.left + w, y + FOCUS_LINE - 2.0), r);
            v.region(ID_F_NOTE, nr, Hit::Button);
            if v.hover(nr) {
                let f = v.fill(a);
                v.fill_round(nr, 8.0, f);
            }
            v.icon("\u{E946}", v.mir(rc(nr.left + 4.0, nr.top, nr.left + 22.0, nr.bottom), nr), gfx::rgba(0xFF9F0A, a * 0.9), 11.0);
            v.label(&t, v.mir(rc(nr.left + 26.0, nr.top, nr.right - 4.0, nr.bottom), nr), dim, 11.0);
            y += FOCUS_LINE;
        }
        // Footer link: the rest (sites, minutes, schedule) lives in Settings → Browser.
        let t = tr("More in Settings → Browser");
        let w = (text_width(&t, 11.0, false) + 48.0).min(r.right - r.left);
        let lr = v.mir(rc(r.left, y, r.left + w, y + FOCUS_LINE - 2.0), r);
        v.region(ID_F_MORE, lr, Hit::Button);
        if v.hover(lr) {
            let f = v.fill(a);
            v.fill_round(lr, 8.0, f);
        }
        v.icon("\u{E713}", v.mir(rc(lr.left + 4.0, lr.top, lr.left + 22.0, lr.bottom), lr), faint, 11.0);
        v.label(&t, v.mir(rc(lr.left + 26.0, lr.top, lr.right - 18.0, lr.bottom), lr), dim, 11.0);
        v.icon(chev, v.mir(rc(lr.right - 18.0, lr.top, lr.right - 4.0, lr.bottom), lr), faint, 8.0);
    }

    fn focus_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_F_ROW => {
                // In progress: show it; else start one (and block the distracting sites during it).
                if focus::session().is_some() {
                    timer::open(c, Mode::Pomo);
                } else {
                    focus::start_session(c);
                }
                self.reset();
            }
            ID_F_END => {
                focus::end_session(c);
                c.redraw();
            }
            ID_F_MORE | ID_F_NOTE => focus::open_settings(),
            _ => {
                focus::toggle((id - ID_F_ROW - 1) as usize);
                c.update();
                c.redraw();
            }
        }
    }

    fn list_len(&self) -> usize {
        match self.panel {
            Panel::Surah => self.matches.len(),
            Panel::Edit => edit_order(&actions::shown()).len(),
            Panel::Focus => FOCUS_N,
            _ => 0,
        }
    }

    fn scroll_by(&mut self, d: i32) -> bool {
        let max = self.list_len().saturating_sub(ROWS);
        let s = (self.scroll as i32 + d).clamp(0, max as i32) as usize;
        let moved = s != self.scroll;
        self.scroll = s;
        moved
    }

    /// Keep the highlighted surah in view.
    fn follow_sel(&mut self) {
        if self.sel < self.scroll {
            self.scroll = self.sel;
        } else if self.sel >= self.scroll + ROWS {
            self.scroll = self.sel + 1 - ROWS;
        }
    }

    fn search_changed(&mut self, c: &mut Ctl) {
        self.matches = surah_search(&self.query);
        self.sel = 0;
        self.scroll = 0;
        c.redraw();
    }

    fn edit_action(&mut self, c: &mut Ctl, id: i32) {
        let rows = edit_order(&actions::shown());
        let (base, i) = match id {
            ID_E_SHOW..=299 => (ID_E_SHOW, id - ID_E_SHOW),
            ID_E_PIN..=399 => (ID_E_PIN, id - ID_E_PIN),
            ID_E_UP..=499 => (ID_E_UP, id - ID_E_UP),
            _ => (ID_E_DOWN, id - ID_E_DOWN),
        };
        let Some(&aid) = rows.get(i as usize) else { return };
        let mut shown = actions::shown();
        match base {
            ID_E_SHOW => {
                toggle_action(&mut shown, aid);
                actions::save_shown(&shown);
            }
            ID_E_PIN => {
                let mut rail = actions::rail();
                if toggle_pin(&mut rail, aid) {
                    actions::save_rail(&rail);
                }
            }
            ID_E_UP => {
                if move_action(&mut shown, aid, -1) {
                    actions::save_shown(&shown);
                }
            }
            _ => {
                if move_action(&mut shown, aid, 1) {
                    actions::save_shown(&shown);
                }
            }
        }
        c.update();
        c.redraw();
    }
}

/// Alarms switched on (Settings → Notch → Alarms)?
fn alarms_on() -> bool {
    settings::get_bool(crate::alarm::KEY_ON, true)
}

/// A row of the Time panel: accent icon, bold name, hint, chevron.
#[allow(clippy::too_many_arguments)]
fn menu_row(v: &mut View, row: Rect, id: i32, glyph: &str, name: &str, hint: &str, name_w: f32, a: f32) {
    let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
    let chev = if v.rtl() { "\u{E76B}" } else { "\u{E76C}" };
    v.region(id, row, Hit::Button);
    let k = if v.pressed(id) { 2.0 } else if v.hover(row) { 1.4 } else { 0.55 };
    let f = v.fill(a * k);
    v.fill_round(row, 10.0, f);
    let ic = v.mir(rc(row.left + 6.0, row.top + 3.0, row.left + 30.0, row.bottom - 3.0), row);
    let ac = v.accent(a * 0.9);
    v.fill_round(ic, 8.0, ac);
    let at = v.accent_text(a);
    v.icon(glyph, ic, at, 12.0);
    v.label_b(name, v.mir(rc(row.left + 40.0, row.top, row.left + 40.0 + name_w, row.bottom), row), fg, 12.0);
    v.label(hint, v.mir(rc(row.left + 40.0 + name_w, row.top, row.right - 26.0, row.bottom), row), dim, 11.0);
    v.icon(chev, v.mir(rc(row.right - 24.0, row.top, row.right - 6.0, row.bottom), row), faint, 9.0);
}

/// On / off switch of a Focus row (half-lit when a group is partly on); mirrored in RTL.
fn switch(v: &mut View, r: Rect, st: GroupState, a: f32) {
    let h = r.bottom - r.top;
    let bg = match st {
        GroupState::On => v.accent(a),
        GroupState::Partly => v.accent(a * 0.45),
        GroupState::Off => v.fill(a * if v.hover(r) { 2.2 } else { 1.6 }),
    };
    v.fill_round(r, h / 2.0, bg);
    let d = h - 6.0;
    let right = (st == GroupState::On) != v.rtl();
    let x = if right { r.right - 3.0 - d } else { r.left + 3.0 };
    v.fill_round(rc(x, r.top + 3.0, x + d, r.bottom - 3.0), d / 2.0, gfx::rgba(0xFFFFFF, a));
}

/// Fill of a lit action (accent, or red for a warning state such as a muted microphone).
fn tile_on(v: &View, lk: &actions::Look, a: f32) -> gfx::Color {
    if lk.warn {
        gfx::rgba(0xFF453A, a)
    } else {
        v.accent(a)
    }
}

/// Quick-action tile: round icon over a label of up to two lines.
fn tile(v: &mut View, id: i32, r: Rect, lk: &actions::Look, a: f32) {
    v.region(id, r, Hit::Button);
    let k = if v.pressed(id) { 2.0 } else if v.hover(r) { 1.4 } else { 0.6 };
    let bg = v.fill(a * k);
    v.fill_round(r, 12.0, bg);
    let cx = (r.left + r.right) / 2.0;
    let ic = rc(cx - 13.0, r.top + 7.0, cx + 13.0, r.top + 33.0);
    let ib = if lk.on { tile_on(v, lk, a) } else { v.fill(a * 1.4) };
    v.fill_round(ic, 13.0, ib);
    let gc = if lk.on { v.accent_text(a) } else { v.fg(a) };
    v.icon(lk.glyph, ic, gc, 13.0);
    let fg = v.fg(a);
    v.label_ex(&lk.label, rc(r.left + 4.0, r.top + 35.0, r.right - 4.0, r.bottom - 3.0), fg, 10.5, false, Align::Center, true);
}

/// Small square icon button for list rows (dimmed and inert when disabled).
fn small_button(v: &mut View, id: i32, r: Rect, g: &str, a: f32, lit: bool, enabled: bool) {
    if !enabled {
        let c = v.faint(a * 0.6);
        v.icon(g, r, c, 11.0);
        return;
    }
    v.region(id, r, Hit::Button);
    let k = if v.pressed(id) { 2.2 } else if v.hover(r) { 1.6 } else { 0.0 };
    if k > 0.0 {
        let f = v.fill(a * k);
        v.fill_round(r, 7.0, f);
    }
    let c = if lit { v.accent(a) } else { v.fg(a * 0.9) };
    v.icon(g, r, c, 11.0);
}

/// Thin scroll indicator at the trailing edge of a list.
fn scrollbar(v: &mut View, track: Rect, bx: Rect, first: usize, visible: usize, total: usize, a: f32) {
    if total <= visible {
        return;
    }
    let track = v.mir(track, bx);
    let h = track.bottom - track.top;
    let th = (h * visible as f32 / total as f32).max(14.0);
    let y = track.top + (h - th) * first as f32 / (total - visible) as f32;
    let tc = v.fill(a * 0.6);
    v.fill_round(track, 1.5, tc);
    let fc = v.faint(a * 1.6);
    v.fill_round(rc(track.left, y, track.right, y + th), 1.5, fc);
}

/// Is region `id` the Quran action (rail button or tile)?
fn is_quran(id: i32) -> bool {
    match id {
        ID_RAIL..=62 => actions::rail().get((id - ID_RAIL) as usize) == Some(&"quran"),
        ID_TILE..=199 => actions::shown().get((id - ID_TILE) as usize) == Some(&"quran"),
        _ => false,
    }
}

fn show_date() -> bool {
    settings::get_bool("notch.showDate", false)
}

/// `r` moved horizontally by `dx` (mirrored in RTL).
fn shifted(v: &View, r: Rect, dx: f32) -> Rect {
    let dx = if v.rtl() { -dx } else { dx };
    rc(r.left + dx, r.top, r.right + dx, r.bottom)
}

impl Activity for Home {
    fn active(&self) -> bool {
        true
    }
    fn compact_width(&self) -> f32 {
        // Digits measured as zeros: the pill does not twitch every minute.
        let mut w = num_width(&sys::time_now(), 13.0, true);
        if show_date() {
            w += num_width(&sys::date_now(false), 12.0, false) + 8.0;
        }
        if let Some(p) = crate::faith::chip_text() {
            w += num_width(&p, 11.0, false) + 24.0;
        }
        if let Some(at) = crate::alarm::next_for_compact() {
            w += num_width(&sys::fmt_clock(at), 11.0, false) + 24.0;
        }
        (if attached() { 190.0f32 } else { 150.0 }).max(w + 44.0)
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        // Next-prayer chip ("Asr 1:23") at the trailing side; the clock centres in the rest.
        let r = match crate::faith::chip_text() {
            Some(p) => {
                let pw = num_width(&p, 11.0, false) + 4.0;
                let dc = v.dim(a);
                v.label_ex(&p, v.mir(rc(r.right - pw, r.top, r.right, r.bottom), r), dc, 11.0, false, Align::Trailing, false);
                v.icon(crate::faith::MOON, v.mir(rc(r.right - pw - 16.0, r.top, r.right - pw, r.bottom), r), gfx::rgba(crate::quran::GOLD, a * 0.9), 10.0);
                v.mir(rc(r.left, r.top, r.right - pw - 20.0, r.bottom), r)
            }
            None => r,
        };
        // Next alarm (optional, Settings → Notch → Alarms): bell and time at the leading side.
        let r = match crate::alarm::next_for_compact() {
            Some(at) => {
                let s = sys::fmt_clock(at);
                let aw = num_width(&s, 11.0, false) + 4.0;
                let dc = v.dim(a);
                v.icon(crate::alarm::GLYPH, v.mir(rc(r.left, r.top, r.left + 16.0, r.bottom), r), gfx::rgba(0xFF9F0A, a * 0.9), 10.0);
                v.label(&s, v.mir(rc(r.left + 18.0, r.top, r.left + 18.0 + aw, r.bottom), r), dc, 11.0);
                v.mir(rc(r.left + aw + 22.0, r.top, r.right, r.bottom), r)
            }
            None => r,
        };
        let t = sys::time_now();
        let tw = num_width(&t, 13.0, true) + 2.0;
        if show_date() {
            let d = sys::date_now(false);
            let dw = text_width(&d, 12.0, false) + 2.0;
            let x0 = (r.left + r.right) / 2.0 - (dw + 8.0 + tw) / 2.0;
            let (dc, fc) = (v.dim(a), v.fg(a));
            v.label(&d, v.mir(rc(x0, r.top, x0 + dw, r.bottom), r), dc, 12.0);
            v.label_ex(&t, v.mir(rc(x0 + dw + 8.0, r.top, x0 + dw + 8.0 + tw, r.bottom), r), fc, 13.0, true, Align::Center, false);
        } else {
            let fc = v.fg(a);
            v.label_ex(&t, r, fc, 13.0, true, Align::Center, false);
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        self.panel_size(self.panel)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let raw = self.slide_k();
        let k = gfx::ease_out_cubic(raw);
        if raw < 1.0 {
            v.c.surface().invalidate(); // keep sliding
        }
        // Deeper panels come in from the trailing side, going back from the leading side.
        let fwd = depth(self.panel) >= depth(self.from);
        let sign = if fwd { 1.0 } else { -1.0 };
        let regs_off = v.no_regs;
        let sliding = self.from != self.panel && k < 0.999;
        if sliding {
            // Only the panel being moved to takes clicks.
            v.no_regs = true;
            let fr = shifted(v, r, -sign * SLIDE_DX * k);
            let from = self.from;
            self.paint_panel(from, v, fr, a * (1.0 - k));
            v.no_regs = regs_off;
        }
        let pr = shifted(v, r, if sliding { sign * SLIDE_DX * (1.0 - k) } else { 0.0 });
        let p = self.panel;
        self.paint_panel(p, v, pr, a * if sliding { k } else { 1.0 });
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_TIME => match timer::live() {
                // Something is counting (or paused): straight to it.
                Some(l) => timer::open(c, l.mode),
                None => self.set_panel(Panel::Time, c),
            },
            ID_BACK => self.back(c),
            ID_ITEM..=33 => {
                let m = MENU[(id - ID_ITEM) as usize].0;
                timer::open(c, m);
                self.reset();
            }
            ID_ALARM => {
                crate::alarm::open(c);
                self.reset();
            }
            ID_F_ROW..=ID_F_NOTE => self.focus_action(c, id),
            ID_TASKS => crate::tasks::quick_add(c),
            ID_PRAYER => c.run(|n, c| n.acts.faith.open_menu(c)),
            ID_SETTINGS => services::open_settings("Notch"),
            ID_RECORD => crate::record::open(c),
            ID_APPS => self.set_panel(Panel::Apps, c),
            ID_ASK => crate::assistant::open_listening(c),
            ID_EDIT => self.set_panel(Panel::Edit, c),
            ID_RAIL..=62 => {
                if let Some(aid) = actions::rail().get((id - ID_RAIL) as usize) {
                    // Quran: choose a surah first (pause when it is already playing).
                    if *aid == "quran" && !crate::quran::is_playing() {
                        self.set_panel(Panel::Surah, c);
                        return;
                    }
                    if *aid == "focus" {
                        self.set_panel(Panel::Focus, c);
                        return;
                    }
                    actions::run(aid, c);
                }
            }
            ID_TILE..=199 => {
                if let Some(aid) = actions::shown().get((id - ID_TILE) as usize) {
                    if *aid == "quran" && !crate::quran::is_playing() {
                        self.set_panel(Panel::Surah, c);
                        return;
                    }
                    if *aid == "focus" {
                        self.set_panel(Panel::Focus, c);
                        return;
                    }
                    // Opening another activity leaves the menu behind.
                    if !matches!(*aid, "mic" | "quran") {
                        self.reset();
                    }
                    actions::run(aid, c);
                }
            }
            ID_E_SHOW..=599 => self.edit_action(c, id),
            ID_SURAH..=1114 => {
                self.reset();
                actions::play_surah((id - ID_SURAH) as u16, c);
            }
            ID_RESUME => {
                self.reset();
                actions::run("quran", c); // not playing → resumes the saved position
            }
            _ => {}
        }
    }
    fn on_long_press(&mut self, c: &mut Ctl, id: i32) -> bool {
        // Holding the Quran action: choose a surah instead of resuming.
        if is_quran(id) {
            self.set_panel(Panel::Surah, c);
            return true;
        }
        false
    }
    fn on_right_click(&mut self, c: &mut Ctl, id: i32) {
        if is_quran(id) {
            self.set_panel(Panel::Surah, c);
        } else if matches!(id, ID_RAIL..=62 | ID_TILE..=199 | ID_APPS) {
            self.set_panel(Panel::Edit, c);
        }
    }
    fn on_wheel(&mut self, c: &mut Ctl, _id: i32, delta: f32) -> bool {
        if !matches!(self.panel, Panel::Surah | Panel::Edit | Panel::Focus) {
            return false;
        }
        let step = if self.panel == Panel::Focus { 1 } else { 2 };
        if self.scroll_by(if delta > 0.0 { -step } else { step }) {
            c.redraw();
        }
        true
    }
    fn on_char(&mut self, c: &mut Ctl, ch: char) {
        if self.panel == Panel::Surah && self.query.chars().count() < 40 {
            self.query.push(ch);
            self.search_changed(c);
        }
    }
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {
        if self.panel != Panel::Surah {
            return;
        }
        let n = self.matches.len();
        if vk == VK_BACK.0 as u32 {
            if ctrl {
                self.query.clear();
            } else {
                self.query.pop();
            }
            self.search_changed(c);
        } else if vk == VK_RETURN.0 as u32 {
            if let Some(&s) = self.matches.get(self.sel) {
                self.reset();
                actions::play_surah(s, c);
            }
        } else if (vk == VK_DOWN.0 as u32 || vk == VK_NEXT.0 as u32) && n > 0 {
            let step = if vk == VK_NEXT.0 as u32 { ROWS } else { 1 };
            self.sel = (self.sel + step).min(n - 1);
            self.follow_sel();
            c.redraw();
        } else if (vk == VK_UP.0 as u32 || vk == VK_PRIOR.0 as u32) && n > 0 {
            let step = if vk == VK_PRIOR.0 as u32 { ROWS } else { 1 };
            self.sel = self.sel.saturating_sub(step);
            self.follow_sel();
            c.redraw();
        }
    }
    fn on_escape(&mut self, c: &mut Ctl) -> bool {
        if self.panel == Panel::Surah {
            self.back(c);
            return true;
        }
        false
    }
    fn on_show(&mut self, _c: &mut Ctl, shown: bool, expanded: bool) {
        self.stop();
        self.exp = shown && expanded;
        if !self.exp {
            // Collapsing goes back to the clock.
            self.reset();
        }
        if shown {
            self.schedule();
        }
    }
}
