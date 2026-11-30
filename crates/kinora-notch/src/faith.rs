//! Faith activity: prayer-time alert, the prayer panel (today's times, Hijri date), tasbeeh
//! counter, adhkar reader with per-item counters, and the ayah of the day with its tafsir.
//! Fed by `kinora-faith` events (`"faith.prayer"`, `"faith.pre"`, `"faith.adhkar"`,
//! `"faith.ayah"`, `"faith.tasbeeh"`, `"faith.changed"`); data comes from its public API.
//!
//! In a game session a prayer alert is a small, silent compact notice (no expansion, no sound;
//! the faith module skips the adhan) that leaves after 20 seconds.

use std::cell::RefCell;
use std::rc::Rc;

use kinora_faith::{self as faith, adhkar, store::AyahEntry, NAMES};
use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{i18n, services, settings, tr, trf, util};

use crate::island::with;
use crate::quran::{pad, quran_family, Block, GOLD};
use crate::view::*;

/// Crescent (Segoe "QuietHours").
pub const MOON: &str = "\u{E708}";
const BOOK: &str = "\u{E736}";
const COUNTER: &str = "\u{E8EF}";
const GREEN: u32 = 0x30D158;

/// Phrases offered by the tasbeeh counter.
const PHRASES: [&str; 6] = ["سُبْحَانَ اللَّهِ", "الْحَمْدُ لِلَّهِ", "اللَّهُ أَكْبَرُ", "لَا إِلَهَ إِلَّا اللَّهُ", "أَسْتَغْفِرُ اللَّهَ", "اللَّهُمَّ صَلِّ عَلَى مُحَمَّدٍ"];

// Region ids.
const ID_TAP: i32 = 1;
const ID_RESET: i32 = 2;
const ID_CLOSE: i32 = 3;
const ID_PHRASE: i32 = 4;
const ID_TASBEEH: i32 = 10;
const ID_ADHKAR: i32 = 11;
const ID_AYAH: i32 = 12;
const ID_TOOL: i32 = 13;
const ID_STOP: i32 = 20;
const ID_AFTER: i32 = 21;
const ID_DISMISS: i32 = 22;
const ID_LISTEN: i32 = 30;
const ID_OPENQ: i32 = 31;
const ID_SET: i32 = 40; // ..=43
const ID_PREV: i32 = 50;
const ID_NEXT: i32 = 51;
const ID_COUNT: i32 = 52;
const ID_TEXT: i32 = 53;

const ALERT_URGENT_S: f64 = 90.0;
const ALERT_SILENT_S: f64 = 20.0;
const ALERT_KEEP_MS: u32 = 20 * 60 * 1000;

const ADHKAR_W: f32 = 470.0;
const AYAH_W: f32 = 470.0;

// ---- cached prayer data (painting runs every frame while animating) ---------------------------------

#[derive(Default)]
struct Cache {
    until: i64,
    next: Option<(usize, i64)>,
    today: Option<faith::Day>,
    hijri: String,
    place: String,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

fn refresh(c: &mut Cache) {
    let now = faith::tz::now();
    if now < c.until && c.next.is_some_and(|n| n.1 > now) {
        return;
    }
    let loc = faith::location();
    c.next = faith::next_prayer();
    c.today = Some(faith::day_at(&loc, faith::today_date(&loc)));
    c.hijri = faith::hijri_today().format(i18n::code());
    c.place = loc.name;
    c.until = now + 60;
}

/// Forget the cached times (settings changed).
pub fn invalidate() {
    CACHE.with(|c| c.borrow_mut().until = 0);
}

/// Next prayer (index into [`NAMES`], epoch).
pub fn next() -> Option<(usize, i64)> {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        refresh(&mut c);
        c.next
    })
}

fn today() -> Option<faith::Day> {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        refresh(&mut c);
        c.today.clone()
    })
}

fn hijri() -> (String, String) {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        refresh(&mut c);
        (c.hijri.clone(), c.place.clone())
    })
}

/// Text of the clock chip ("Asr 1:23"), when it is on.
pub fn chip_text() -> Option<String> {
    if !settings::get_bool(faith::keys::NOTCH_CHIP, true) {
        return None;
    }
    let (i, t) = next()?;
    Some(format!("{} {}", tr(NAMES[i]), faith::fmt_countdown(t - faith::tz::now())))
}

/// Line for the expanded clock ("Asr 15:44 · in 1:23").
pub fn clock_line() -> Option<String> {
    let (i, t) = next()?;
    let day = today()?;
    let local = if day.times[i] == t { day.local[i] } else { faith::tz::local_parts(&faith::location().tz, t).1 };
    Some(format!("{} {}  ·  {}", tr(NAMES[i]), faith::fmt_hm(local), trf!("in %s", faith::fmt_countdown(t - faith::tz::now()))))
}

// ---- activity ---------------------------------------------------------------------------------------

type AyahParts = (Option<Rc<Block>>, Option<Rc<Block>>, Option<Rc<Block>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Mode {
    #[default]
    None,
    Menu,
    Alert,
    Tasbeeh,
    Adhkar,
    Ayah,
}

#[derive(Default)]
pub struct Faith {
    mode: Mode,
    /// Mode to go back to after the adhkar opened from an alert / the menu.
    alert_prayer: usize,
    alert_at: f64,
    alert_silent: bool,
    alert_t: TimerId,
    // tasbeeh
    count: u32,
    rounds: u32,
    phrase: usize,
    today_total: u32,
    // adhkar
    set: usize,
    idx: usize,
    done: Vec<u32>,
    scroll: f32,
    // ayah
    ayah: Option<AyahEntry>,
    shown_exp: bool,
    blocks: RefCell<Vec<(String, Rc<Block>)>>,
}

fn open_tool(id: &'static str) {
    runtime::defer(move || services::open_tool(id));
}

impl Faith {
    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.alert_t));
        self.blocks.borrow_mut().clear();
    }

    fn block(&self, text: &str, size: f32, width: f32, max_lines: usize, trim: bool, family: &'static str) -> Option<Rc<Block>> {
        let key = format!("{family}|{size}|{width}|{max_lines}|{trim}|{text}");
        if let Some((_, b)) = self.blocks.borrow().iter().find(|(k, _)| *k == key) {
            return Some(b.clone());
        }
        let b = Rc::new(Block::with_width(text, family, size, true, max_lines, trim, width)?);
        let mut v = self.blocks.borrow_mut();
        v.push((key, b.clone()));
        if v.len() > 8 {
            v.remove(0);
        }
        Some(b)
    }

    fn open(&mut self, m: Mode, c: &mut Ctl) {
        self.mode = m;
        self.scroll = 0.0;
        c.select(Act::Faith);
        c.stick(true);
        c.update();
        c.redraw();
    }

    fn close(&mut self, c: &mut Ctl) {
        if self.mode == Mode::Alert {
            runtime::cancel(std::mem::take(&mut self.alert_t));
        }
        self.mode = Mode::None;
        c.stick(false);
        c.update();
    }

    /// Prayer panel (from the clock).
    pub fn open_menu(&mut self, c: &mut Ctl) {
        invalidate();
        self.open(Mode::Menu, c);
    }

    /// Tasbeeh hotkey: open the counter, or count when it is open.
    pub fn on_tasbeeh_key(&mut self, c: &mut Ctl) {
        if self.mode == Mode::Tasbeeh {
            self.count_one(c);
            c.peek(Act::Faith, 2500);
        } else {
            self.open_tasbeeh(c);
        }
    }

    /// Open the tasbeeh counter.
    pub fn open_tasbeeh(&mut self, c: &mut Ctl) {
        self.today_total = faith::tasbeeh_today();
        self.open(Mode::Tasbeeh, c);
    }

    fn count_one(&mut self, c: &mut Ctl) {
        self.count += 1;
        self.today_total = faith::tasbeeh_add(1);
        let target = faith::tasbeeh_target();
        if self.count >= target {
            self.count = 0;
            self.rounds += 1;
            // 33 × subhanallah → alhamdulillah → allahu akbar.
            if target == 33 && self.phrase < 2 {
                self.phrase += 1;
            }
        }
        c.redraw();
    }

    /// Open the adhkar reader on a set (`None` = the one that fits the time of day).
    pub fn open_adhkar(&mut self, set: Option<&str>, c: &mut Ctl) {
        let i = set.and_then(|s| adhkar::IDS.iter().position(|x| *x == s)).unwrap_or_else(default_set);
        self.select_set(i);
        self.open(Mode::Adhkar, c);
    }

    fn select_set(&mut self, i: usize) {
        self.set = i.min(adhkar::IDS.len() - 1);
        self.idx = 0;
        self.scroll = 0.0;
        let n = adhkar::set(adhkar::IDS[self.set]).map(|s| s.items.len()).unwrap_or(0);
        self.done = vec![0; n];
    }

    /// `"faith.prayer"`.
    pub fn on_prayer(&mut self, i: usize, c: &mut Ctl) {
        invalidate();
        self.alert_prayer = i.min(5);
        self.alert_at = util::now();
        self.alert_silent = services::game_active();
        self.mode = Mode::Alert;
        self.scroll = 0.0;
        c.select(Act::Faith);
        if !self.alert_silent {
            c.peek(Act::Faith, 20_000);
        }
        runtime::cancel(std::mem::take(&mut self.alert_t));
        let first = if self.alert_silent { ALERT_SILENT_S } else { ALERT_URGENT_S };
        self.alert_t = runtime::after((first * 1000.0) as u32 + 50, || with(|n, c| n.acts.faith.alert_step(c)));
        c.update();
        c.redraw();
    }

    fn alert_step(&mut self, c: &mut Ctl) {
        self.alert_t = TimerId(0);
        if self.mode != Mode::Alert {
            return;
        }
        if self.alert_silent {
            // Silent notice over a game: gone after its few seconds.
            self.close(c);
            return;
        }
        // No longer urgent; stays (cyclable) until dismissed or 20 minutes passed.
        let left = ALERT_KEEP_MS.saturating_sub((ALERT_URGENT_S * 1000.0) as u32);
        self.alert_t = runtime::after(left, || {
            with(|n, c| {
                n.acts.faith.alert_t = TimerId(0);
                if n.acts.faith.mode == Mode::Alert {
                    n.acts.faith.close(c);
                }
            })
        });
        c.update();
    }

    /// `"faith.pre"`: a gentle toast.
    pub fn on_pre(&mut self, i: usize, minutes: i64, c: &mut Ctl) {
        let mut t = ToastReq::new(MOON, tr(NAMES[i.min(5)]), trf!("in %d min", minutes), 6000, false);
        t.click = Some(Rc::new(|| with(|n, c| n.acts.faith.open_menu(c))));
        c.toast(t);
    }

    /// `"faith.adhkar"`: a gentle toast that opens the reader.
    pub fn on_adhkar(&mut self, id: &str, c: &mut Ctl) {
        let Some(s) = adhkar::set(id) else { return };
        let id = s.id.clone();
        let mut t = ToastReq::new(BOOK, s.title(i18n::code()).to_owned(), tr("Click to read them here"), 8000, false);
        t.click = Some(Rc::new(move || {
            let id = id.clone();
            with(move |n, c| n.acts.faith.open_adhkar(Some(&id), c))
        }));
        c.toast(t);
    }

    /// `"faith.ayah"`: today's ayah is ready.
    pub fn on_ayah(&mut self, c: &mut Ctl) {
        let Some(e) = faith::store::ayah_on(&faith::today_key()) else { return };
        if matches!(self.mode, Mode::Alert | Mode::Tasbeeh) {
            // Don't push those away; it waits in the hub history.
            return;
        }
        self.ayah = Some(e);
        self.mode = Mode::Ayah;
        self.scroll = 0.0;
        c.select(Act::Faith);
        if !services::game_active() {
            c.peek(Act::Faith, 20_000);
        }
        c.update();
        c.redraw();
    }

    // ---- painting -----------------------------------------------------------------------------------

    fn paint_menu(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let (hij, place) = hijri();
        v.icon(MOON, v.mir(rc(r.left, r.top, r.left + 18.0, r.top + 20.0), r), gfx::rgba(GOLD, a), 13.0);
        v.label(&hij, v.mir(rc(r.left + 24.0, r.top, r.left + 230.0, r.top + 20.0), r), dim, 11.5);
        v.label_ex(&place, v.mir(rc(r.left + 230.0, r.top, r.right, r.top + 20.0), r), faint, 11.0, false, Align::Trailing, false);
        let Some(day) = today() else { return };
        let next = next();
        let y = r.top + 26.0;
        let w = (r.right - r.left) / 5.0;
        for (k, i) in faith::PRAYERS.iter().enumerate() {
            let col = v.mir(rc(r.left + k as f32 * w + 2.0, y, r.left + (k + 1) as f32 * w - 2.0, y + 44.0), r);
            let is_next = next.is_some_and(|n| n.0 == *i && n.1 == day.times[*i]);
            if is_next {
                let f = v.accent(a * 0.9);
                v.fill_round(col, 10.0, f);
            }
            let (tc, nc) = if is_next { (v.accent_text(a), v.accent_text(a * 0.85)) } else { (fg, dim) };
            v.label_ex(&tr(NAMES[*i]), rc(col.left, col.top + 3.0, col.right, col.top + 20.0), nc, 11.0, false, Align::Center, false);
            v.label_ex(&faith::fmt_hm(day.local[*i]), rc(col.left, col.top + 19.0, col.right, col.bottom - 3.0), tc, 14.0, true, Align::Center, false);
        }
        if let Some(line) = clock_line() {
            v.label_ex(&line, rc(r.left, y + 48.0, r.right, y + 66.0), dim, 11.5, false, Align::Center, false);
        }
        let by = r.bottom - 28.0;
        let bw = (r.right - r.left - 34.0 - 12.0) / 3.0;
        let mut x = r.left;
        for (id, g, t) in [(ID_TASBEEH, COUNTER, tr("Tasbeeh")), (ID_ADHKAR, BOOK, tr("Adhkar")), (ID_AYAH, BOOK, tr("Ayah of the day"))] {
            v.chip(id, v.mir(rc(x, by, x + bw, by + 28.0), r), Some(g), &t, a, false);
            x += bw + 6.0;
        }
        v.button(ID_TOOL, v.mir(rc(r.right - 28.0, by, r.right, by + 28.0), r), "\u{E713}", 12.0, a, true);
    }

    fn paint_alert(&mut self, v: &mut View, r: Rect, a: f32) {
        let i = self.alert_prayer;
        let ic = v.mir(rc(r.left, r.top + 4.0, r.left + 44.0, r.top + 48.0), r);
        v.fill_round(ic, 22.0, gfx::rgba(GOLD, a * 0.9));
        v.icon(MOON, ic, gfx::rgba(0x000000, a * 0.85), 18.0);
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        v.label(&tr("It is time for prayer"), v.mir(rc(r.left + 56.0, r.top + 2.0, r.right, r.top + 18.0), r), dim, 11.0);
        let time = today().map(|d| faith::fmt_hm(d.local[i])).unwrap_or_default();
        v.label_b(&format!("{}  ·  {}", tr(NAMES[i]), time), v.mir(rc(r.left + 56.0, r.top + 18.0, r.right, r.top + 44.0), r), fg, 17.0);
        v.label(&hijri().0, v.mir(rc(r.left + 56.0, r.top + 44.0, r.right, r.top + 60.0), r), faint, 11.0);
        let y = r.bottom - 30.0;
        let mut x = r.right;
        let dw = text_width(&tr("Dismiss"), 12.0, false) + 44.0;
        v.chip(ID_DISMISS, v.mir(rc(x - dw, y, x, y + 28.0), r), Some("\u{E73E}"), &tr("Dismiss"), a, true);
        x -= dw + 8.0;
        let aw = text_width(&tr("Adhkar after prayer"), 12.0, false) + 44.0;
        v.chip(ID_AFTER, v.mir(rc(x - aw, y, x, y + 28.0), r), Some(BOOK), &tr("Adhkar after prayer"), a, false);
        x -= aw + 8.0;
        if faith::audio::playing() {
            let sw = text_width(&tr("Stop adhan"), 12.0, false) + 44.0;
            v.chip(ID_STOP, v.mir(rc(x - sw, y, x, y + 28.0), r), Some("\u{E71A}"), &tr("Stop adhan"), a, false);
        }
    }

    fn paint_tasbeeh(&mut self, v: &mut View, r: Rect, a: f32) {
        // The whole card counts; buttons on top take their own clicks.
        v.region(ID_TAP, r, Hit::Button);
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let pressed = v.pressed(ID_TAP);
        let ph = PHRASES[self.phrase % PHRASES.len()];
        let pw = text_width(ph, 13.0, false) + 30.0;
        let pr = v.mir(rc(r.left, r.top, r.left + pw.max(120.0), r.top + 26.0), r);
        v.region(ID_PHRASE, pr, Hit::Button);
        let pf = v.fill(a * if v.hover(pr) { 1.6 } else { 1.0 });
        v.fill_round(pr, 13.0, pf);
        v.label_ex(ph, pr, gfx::rgba(GOLD, a), 13.0, false, Align::Center, false);
        v.button(ID_CLOSE, v.mir(rc(r.right - 26.0, r.top, r.right, r.top + 26.0), r), "\u{E711}", 10.0, a, false);
        v.button(ID_RESET, v.mir(rc(r.right - 56.0, r.top, r.right - 30.0, r.top + 26.0), r), "\u{E72C}", 11.0, a, false);
        let target = faith::tasbeeh_target();
        let cy = r.top + 34.0;
        let big = if pressed { 36.0 } else { 38.0 };
        v.label_ex(&self.count.to_string(), rc(r.left, cy, r.right, cy + 46.0), fg, big, true, Align::Center, false);
        let sub = if self.rounds > 0 { trf!("of %d  ·  round %d", target, self.rounds + 1) } else { trf!("of %d", target) };
        v.label_ex(&sub, rc(r.left, cy + 46.0, r.right, cy + 62.0), dim, 11.5, false, Align::Center, false);
        let pb = rc(r.left + 40.0, cy + 70.0, r.right - 40.0, cy + 74.0);
        v.progress(pb, self.count as f32 / target.max(1) as f32, a, gfx::rgba(GOLD, a));
        let foot = trf!("Today: %d", self.today_total);
        v.label_ex(&foot, rc(r.left, r.bottom - 16.0, r.right, r.bottom), faint, 10.5, false, Align::Center, false);
    }

    fn adhkar_text_h(&self) -> f32 {
        let Some(it) = self.cur_item() else { return 40.0 };
        self.block(&it.text, 17.0, ADHKAR_W - 56.0, 6, false, quran_family()).map(|b| b.view_h + 2.0 * pad(17.0)).unwrap_or(40.0)
    }

    fn cur_item(&self) -> Option<&'static adhkar::Item> {
        adhkar::set(adhkar::IDS[self.set]).and_then(|s| s.items.get(self.idx))
    }

    fn paint_adhkar(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let Some(set) = adhkar::set(adhkar::IDS[self.set]) else { return };
        // Set tabs.
        let lang = i18n::code();
        let mut x = r.left;
        for (k, id) in adhkar::IDS.iter().enumerate() {
            let Some(s) = adhkar::set(id) else { continue };
            let t = s.title(lang);
            let w = text_width(t, 12.0, false) + 22.0;
            v.chip(ID_SET + k as i32, v.mir(rc(x, r.top, x + w, r.top + 24.0), r), None, t, a, k == self.set);
            x += w + 6.0;
        }
        v.button(ID_CLOSE, v.mir(rc(r.right - 24.0, r.top, r.right, r.top + 24.0), r), "\u{E711}", 10.0, a, false);
        let total = set.items.len();
        let all_done = self.done.iter().zip(&set.items).all(|(d, it)| *d >= it.count);
        let y = r.top + 30.0;
        let text_h = self.adhkar_text_h();
        let area = rc(r.left, y, r.right, y + text_h);
        v.region(ID_TEXT, area, Hit::Button);
        if let Some(it) = self.cur_item() {
            if let Some(b) = self.block(&it.text, 17.0, ADHKAR_W - 56.0, 6, false, quran_family()) {
                let max = (b.h - b.view_h).max(0.0);
                self.scroll = self.scroll.clamp(0.0, max);
                let x0 = (r.left + r.right) / 2.0 - (ADHKAR_W - 56.0) / 2.0;
                v.c.push_clip(area);
                b.draw(v, x0, y + pad(17.0) - self.scroll, fg);
                v.c.pop_clip();
                if max > 0.0 {
                    v.label_ex("\u{2195}", v.mir(rc(r.right - 14.0, y, r.right, y + 14.0), r), faint, 10.0, false, Align::Center, false);
                }
            }
            v.label_ex(&it.source, rc(r.left, area.bottom, r.right, area.bottom + 16.0), faint, 10.5, false, Align::Center, false);
        }
        let by = r.bottom - 32.0;
        let cx = (r.left + r.right) / 2.0;
        let (g_prev, g_next) = if v.rtl() { ("\u{E76C}", "\u{E76B}") } else { ("\u{E76B}", "\u{E76C}") };
        v.button(ID_PREV, v.mir(rc(cx - 110.0, by + 2.0, cx - 82.0, by + 30.0), r), g_prev, 11.0, a, false);
        v.button(ID_NEXT, v.mir(rc(cx + 82.0, by + 2.0, cx + 110.0, by + 30.0), r), g_next, 11.0, a, false);
        let need = self.cur_item().map(|i| i.count).unwrap_or(1);
        let have = self.done.get(self.idx).copied().unwrap_or(0).min(need);
        let label = if all_done { tr("Done — may Allah accept") } else { format!("{have} / {need}") };
        let cw = if all_done { text_width(&label, 12.0, false) + 44.0 } else { 140.0 };
        let cr = rc(cx - cw / 2.0, by, cx + cw / 2.0, by + 32.0);
        if all_done {
            v.fill_round(cr, 16.0, gfx::rgba(GREEN, a * 0.85));
            v.label_ex(&label, cr, gfx::rgba(0xFFFFFF, a), 12.0, true, Align::Center, false);
        } else {
            v.chip(ID_COUNT, cr, Some(COUNTER), &label, a, true);
        }
        v.label_ex(&format!("{}/{}", self.idx + 1, total), v.mir(rc(r.right - 60.0, by, r.right, by + 32.0), r), dim, 11.0, false, Align::Trailing, false);
    }

    /// Laid-out ayah, tafsir and translation.
    fn ayah_parts(&self) -> AyahParts {
        let Some(e) = &self.ayah else { return (None, None, None) };
        let w = AYAH_W - 56.0;
        let ab = self.block(&e.text, 18.0, w, 5, false, quran_family());
        let tb = if e.tafsir.is_empty() { None } else { self.block(&e.tafsir, 12.5, w, 4, true, "Segoe UI") };
        let show_tr = !i18n::rtl() && i18n::code() != "ar" && !e.translation.is_empty();
        let trb = if show_tr {
            let fmt_tr = e.translation.trim().to_owned();
            Block::with_width(&fmt_tr, "Segoe UI", 12.0, crate::quran::starts_rtl(&fmt_tr), 3, true, w).map(Rc::new)
        } else {
            None
        };
        (ab, tb, trb)
    }

    fn ayah_height(&self) -> f32 {
        let (ab, tb, trb) = self.ayah_parts();
        24.0 + ab.map(|b| b.view_h + 2.0 * pad(18.0)).unwrap_or(40.0) + tb.map(|b| b.h + 22.0).unwrap_or(0.0) + trb.map(|b| b.h + 8.0).unwrap_or(0.0) + 40.0
    }

    fn paint_ayah(&mut self, v: &mut View, r: Rect, a: f32) {
        let Some(e) = self.ayah.clone() else { return };
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        v.icon(BOOK, v.mir(rc(r.left, r.top, r.left + 18.0, r.top + 20.0), r), gfx::rgba(GOLD, a), 13.0);
        v.label_b(&tr("Ayah of the day"), v.mir(rc(r.left + 24.0, r.top, r.left + 220.0, r.top + 20.0), r), fg, 13.0);
        let name = if i18n::code() == "ar" && !e.surah_ar.is_empty() { e.surah_ar.clone() } else { e.surah_en.clone() };
        v.label_ex(&format!("{name}  ·  {}", e.ayah), v.mir(rc(r.left + 200.0, r.top, r.right, r.top + 20.0), r), dim, 11.5, false, Align::Trailing, false);
        let (ab, tb, trb) = self.ayah_parts();
        let w = AYAH_W - 56.0;
        let x0 = (r.left + r.right) / 2.0 - w / 2.0;
        let mut y = r.top + 24.0;
        if let Some(b) = ab {
            let h = b.view_h + 2.0 * pad(18.0);
            let area = rc(r.left, y, r.right, y + h);
            v.region(ID_TEXT, area, Hit::Button);
            self.scroll = self.scroll.clamp(0.0, (b.h - b.view_h).max(0.0));
            v.c.push_clip(area);
            b.draw(v, x0, y + pad(18.0) - self.scroll, fg);
            v.c.pop_clip();
            y += h;
        }
        if let Some(b) = tb {
            v.label_ex(&tr("Tafsir al-Muyassar"), rc(r.left, y, r.right, y + 16.0), gfx::rgba(GOLD, a * 0.8), 10.5, false, Align::Center, false);
            y += 18.0;
            b.draw(v, x0, y, dim);
            y += b.h + 4.0;
        }
        if let Some(b) = trb {
            b.draw(v, x0, y + 4.0, faint);
        }
        let by = r.bottom - 30.0;
        let mut x = r.right;
        for (id, g, t, acc) in [(ID_DISMISS, "\u{E73E}", tr("Dismiss"), true), (ID_OPENQ, "\u{E8A7}", tr("Open in Quran"), false), (ID_LISTEN, "\u{E768}", tr("Listen"), false)] {
            let w = text_width(&t, 12.0, false) + 44.0;
            v.chip(id, v.mir(rc(x - w, by, x, by + 28.0), r), Some(g), &t, a, acc);
            x -= w + 8.0;
        }
    }
}

/// Adhkar set that fits now: after a prayer (within 40 min) → after-prayer; Fajr–Dhuhr →
/// morning; Asr–Isha+1 h → evening; night → sleep.
fn default_set() -> usize {
    let Some(d) = today() else { return 0 };
    let now = faith::tz::now();
    if faith::PRAYERS.iter().any(|&i| d.times[i] != 0 && now >= d.times[i] && now - d.times[i] < 40 * 60) {
        return 2;
    }
    if now >= d.times[0] && now < d.times[2] {
        0
    } else if now >= d.times[3] && now < d.times[5] + 3600 {
        1
    } else if now >= d.times[5] || now < d.times[0] {
        3
    } else {
        0
    }
}

impl Activity for Faith {
    fn active(&self) -> bool {
        self.mode != Mode::None
    }
    fn urgency(&self) -> i32 {
        if self.mode != Mode::Alert {
            return 0;
        }
        let limit = if self.alert_silent { ALERT_SILENT_S } else { ALERT_URGENT_S };
        if util::now() - self.alert_at < limit {
            URG_IMPORTANT
        } else {
            0
        }
    }
    fn compact_width(&self) -> f32 {
        match self.mode {
            Mode::Alert => 230.0,
            Mode::Tasbeeh => 190.0,
            _ => 240.0,
        }
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        let gold = gfx::rgba(GOLD, a);
        let (glyph, title, right) = match self.mode {
            Mode::Alert => {
                let t = today().map(|d| faith::fmt_hm(d.local[self.alert_prayer])).unwrap_or_default();
                (MOON, tr(NAMES[self.alert_prayer]), t)
            }
            Mode::Tasbeeh => (COUNTER, PHRASES[self.phrase % PHRASES.len()].to_owned(), format!("{} / {}", self.count, faith::tasbeeh_target())),
            Mode::Adhkar => {
                let t = adhkar::set(adhkar::IDS[self.set]).map(|s| s.title(i18n::code()).to_owned()).unwrap_or_default();
                (BOOK, t, format!("{}/{}", self.idx + 1, self.done.len()))
            }
            Mode::Ayah => {
                let n = self.ayah.as_ref().map(|e| if i18n::code() == "ar" { e.surah_ar.clone() } else { e.surah_en.clone() }).unwrap_or_default();
                (BOOK, tr("Ayah of the day"), n)
            }
            _ => (MOON, next().map(|n| tr(NAMES[n.0])).unwrap_or_default(), chip_text().unwrap_or_default()),
        };
        v.icon(glyph, v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), gold, 13.0);
        let rw = num_width(&right, 11.5, false) + 4.0;
        v.label_b(&title, v.mir(rc(r.left + 28.0, r.top, r.right - rw - 6.0, r.bottom), r), fg, 12.0);
        v.label_ex(&right, v.mir(rc(r.right - rw, r.top, r.right, r.bottom), r), dim, 11.5, false, Align::Trailing, false);
    }
    fn expanded_size(&self) -> (f32, f32) {
        match self.mode {
            Mode::Alert => (420.0, 124.0),
            Mode::Tasbeeh => (380.0, 170.0),
            Mode::Adhkar => (ADHKAR_W, (30.0 + self.adhkar_text_h() + 18.0 + 40.0 + 24.0).min(440.0)),
            Mode::Ayah => (AYAH_W, (self.ayah_height() + 24.0).min(460.0)),
            _ => (420.0, 160.0),
        }
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        match self.mode {
            Mode::Alert => self.paint_alert(v, r, a),
            Mode::Tasbeeh => self.paint_tasbeeh(v, r, a),
            Mode::Adhkar => self.paint_adhkar(v, r, a),
            Mode::Ayah => self.paint_ayah(v, r, a),
            _ => self.paint_menu(v, r, a),
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_TAP => self.count_one(c),
            ID_RESET => {
                self.count = 0;
                self.rounds = 0;
                c.redraw();
            }
            ID_PHRASE => {
                self.phrase = (self.phrase + 1) % PHRASES.len();
                c.redraw();
            }
            ID_CLOSE | ID_DISMISS => {
                if self.mode == Mode::Alert {
                    faith::audio::stop();
                }
                self.close(c);
            }
            ID_TASBEEH => self.open_tasbeeh(c),
            ID_ADHKAR => self.open_adhkar(None, c),
            ID_AYAH => {
                let key = faith::today_key();
                match faith::store::ayah_on(&key) {
                    Some(e) => {
                        self.ayah = Some(e);
                        self.open(Mode::Ayah, c);
                    }
                    // Not loaded yet (offline at Fajr): the hub tool loads and shows it.
                    None => open_tool("prayer"),
                }
            }
            ID_TOOL => open_tool("prayer"),
            ID_STOP => {
                faith::audio::stop();
                c.redraw();
            }
            ID_AFTER => {
                faith::audio::stop();
                runtime::cancel(std::mem::take(&mut self.alert_t));
                self.open_adhkar(Some("after"), c);
            }
            ID_LISTEN => {
                if let Some(e) = &self.ayah {
                    let p = format!("play-one:{}:{}", e.surah, e.ayah);
                    runtime::defer(move || runtime::emit("quran.cmd", &p));
                }
            }
            ID_OPENQ => open_tool("quran"),
            ID_SET..=43 => {
                self.select_set((id - ID_SET) as usize);
                c.update();
            }
            ID_PREV => {
                self.idx = self.idx.saturating_sub(1);
                self.scroll = 0.0;
                c.update();
            }
            ID_NEXT => {
                if self.idx + 1 < self.done.len() {
                    self.idx += 1;
                    self.scroll = 0.0;
                }
                c.update();
            }
            ID_COUNT => {
                let need = self.cur_item().map(|i| i.count).unwrap_or(1);
                if let Some(d) = self.done.get_mut(self.idx) {
                    *d = (*d + 1).min(need);
                    if *d >= need {
                        // On to the next one not finished yet.
                        let next = (self.idx + 1..self.done.len()).find(|&k| {
                            let n = adhkar::set(adhkar::IDS[self.set]).and_then(|s| s.items.get(k)).map(|i| i.count).unwrap_or(1);
                            self.done[k] < n
                        });
                        if let Some(k) = next {
                            self.idx = k;
                            self.scroll = 0.0;
                        }
                    }
                }
                c.update();
                c.redraw();
            }
            _ => {}
        }
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, d: f32) -> bool {
        if id == ID_TEXT && matches!(self.mode, Mode::Adhkar | Mode::Ayah) {
            self.scroll = (self.scroll - d * 24.0).max(0.0);
            c.redraw();
            return true;
        }
        false
    }
    fn on_compact_click(&mut self, c: &mut Ctl) -> bool {
        if self.mode == Mode::Tasbeeh {
            self.count_one(c);
            return true;
        }
        false
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        let was = self.shown_exp;
        self.shown_exp = shown && expanded;
        // Collapsing closes the prayer panel; the tasbeeh, adhkar, an alert and the ayah stay
        // (compact) until closed / dismissed.
        if was && !self.shown_exp && self.mode == Mode::Menu {
            self.mode = Mode::None;
            c.update();
        }
    }
}
