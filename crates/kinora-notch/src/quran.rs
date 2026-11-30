//! Quran recitation live activity, fed by the Quran player's runtime events `"quran.ayah"` /
//! `"quran.state"` (JSON snapshot, see [`parse_quran_snapshot`]); controls go back as
//! `"quran.cmd"` (`toggle`, `prev`, `next`, `stop`, `seek:<ayah>`). The notch never links the
//! player crate.
//!
//! Compact: Quran glyph (spinner while loading / buffering), surah name, "Ayah n/N" and a thin
//! progress line through the surah. Expanded: the current ayah in a Quran font (DirectWrite,
//! always right-to-left, wrapped to at most four lines; longer ayahs scroll with the
//! recitation), cross-faded when the ayah changes, the basmala in gold with flourishes, an
//! optional translation, reciter, prev / play-pause / next / stop and a seekable surah bar.
//!
//! Selection rules (which activity the notch shows) live in
//! [`Notch::quran_may_take_focus`](crate::island::Notch::quran_may_take_focus).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f32::consts::PI;

use kinora_shell_core::gfx::{self, Align, Color};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{i18n, services, tr, trf, util};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

use crate::island::with;
use crate::logic::{parse_quran_snapshot, quran_scroll_frac, quran_seek_ayah, quran_surah_progress, QuranSnap, QuranState};
use crate::view::*;

/// Quran gold (same as the Quran tool).
pub(crate) const GOLD: u32 = 0xD9B45A;
const RED: u32 = 0xFF6961;
/// Book glyph (Segoe Fluent / MDL2 "ReadingMode").
const BOOK: &str = "\u{E736}";
/// Shown when the player sends no text with the basmala.
const BASMALA: &str = "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ";
/// Quran fonts, best first.
const FONTS: [&str; 7] = [
    "KFGQPC HAFS Uthmanic Script",
    "KFGQPC Uthmanic Script HAFS",
    "Amiri Quran",
    "Amiri",
    "Scheherazade New",
    "Traditional Arabic",
    "Segoe UI",
];

/// Expanded width (units).
const EXP_W: f32 = 470.0;
/// Width the ayah wraps to (content width minus a margin).
const TEXT_W: f32 = EXP_W - 36.0 - 20.0;
/// Visible ayah lines before it scrolls.
const MAX_LINES: usize = 4;
/// Cap of the visible ayah height (units).
const MAX_VIEW_H: f32 = 230.0;
/// Translation lines shown.
const TR_LINES: usize = 2;
const TR_SIZE: f32 = 12.0;
/// Cross-fade length (s).
const FADE: f64 = 0.38;
const HEADER_H: f32 = 22.0;
const CONTROLS_H: f32 = 30.0;
const PROG_H: f32 = 16.0;

// Region ids.
const ID_PREV: i32 = 1;
const ID_PLAY: i32 = 2;
const ID_NEXT: i32 = 3;
const ID_STOP: i32 = 4;
const ID_OPEN: i32 = 5;
const ID_SEEK: i32 = 6;

thread_local! {
    /// The player is playing (or buffering to play), for the quick actions.
    static PLAYING: Cell<bool> = const { Cell::new(false) };
}

/// Is the Quran playing (last snapshot)?
pub(crate) fn is_playing() -> bool {
    PLAYING.with(Cell::get)
}

/// Send a command to the player (outside the notch state: listeners may answer synchronously).
pub(crate) fn cmd(p: impl Into<String>) {
    let p = p.into();
    runtime::defer(move || runtime::emit("quran.cmd", &p));
}

/// Arabic-script UI (show Arabic names)?
fn arabic_ui() -> bool {
    i18n::rtl() || i18n::code() == "ar"
}

/// Does the text start (first strong character) right-to-left?
pub(crate) fn starts_rtl(s: &str) -> bool {
    for c in s.chars() {
        let u = c as u32;
        if (0x0590..=0x08FF).contains(&u) || (0xFB1D..=0xFDFF).contains(&u) || (0xFE70..=0xFEFF).contains(&u) {
            return true;
        }
        if c.is_alphabetic() {
            return false;
        }
    }
    false
}

// ---- DirectWrite text blocks --------------------------------------------------------------------

/// First installed Quran font (looked up once per thread).
pub(crate) fn quran_family() -> &'static str {
    thread_local! {
        static FAM: Cell<Option<&'static str>> = const { Cell::new(None) };
    }
    if let Some(f) = FAM.with(Cell::get) {
        return f;
    }
    let f = first_installed().unwrap_or("Segoe UI");
    FAM.with(|c| c.set(Some(f)));
    f
}

fn first_installed() -> Option<&'static str> {
    let dw = gfx::dwrite().ok()?;
    let mut fc: Option<IDWriteFontCollection> = None;
    unsafe { dw.GetSystemFontCollection(&mut fc, false) }.ok()?;
    let fc = fc?;
    FONTS.iter().copied().find(|name| {
        let w = util::wide(name);
        let (mut idx, mut exists) = (0u32, BOOL(0));
        unsafe { fc.FindFamilyName(PCWSTR(w.as_ptr()), &mut idx, &mut exists) }.is_ok() && exists.as_bool()
    })
}

type FmtKey = (&'static str, u32, bool, bool);

/// Centred, wrapping text format (cached per thread).
fn format(family: &'static str, size: f32, rtl: bool, trim: bool) -> Option<IDWriteTextFormat> {
    thread_local! {
        static CACHE: RefCell<HashMap<FmtKey, IDWriteTextFormat>> = RefCell::new(HashMap::new());
    }
    let key = (family, size.to_bits(), rtl, trim);
    if let Some(f) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return Some(f);
    }
    let dw = gfx::dwrite().ok()?;
    let fam = util::wide(family);
    let loc = util::wide(if rtl { "ar" } else { "en-us" });
    let make = |fam: &[u16]| unsafe {
        dw.CreateTextFormat(PCWSTR(fam.as_ptr()), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, PCWSTR(loc.as_ptr()))
    };
    let f = make(&fam).or_else(|_| make(&util::wide("Segoe UI"))).ok()?;
    unsafe {
        let _ = f.SetReadingDirection(if rtl { DWRITE_READING_DIRECTION_RIGHT_TO_LEFT } else { DWRITE_READING_DIRECTION_LEFT_TO_RIGHT });
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
        if trim {
            if let Ok(sign) = dw.CreateEllipsisTrimmingSign(&f) {
                let t = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_WORD, delimiter: 0, delimiterCount: 0 };
                let _ = f.SetTrimming(&t, &sign);
            }
        }
    }
    CACHE.with(|c| c.borrow_mut().insert(key, f.clone()));
    Some(f)
}

/// A laid-out paragraph.
pub(crate) struct Block {
    layout: IDWriteTextLayout,
    /// Height of every line.
    pub(crate) h: f32,
    /// Height of the visible lines.
    pub(crate) view_h: f32,
    /// Ink box of the widest line, relative to the layout origin.
    left: f32,
    width: f32,
    pub(crate) lines: usize,
}

impl Block {
    /// Lay `text` out `max_w` wide; at most `max_lines` are visible (`trim`: cut the rest with "…").
    fn new(text: &str, family: &'static str, size: f32, rtl: bool, max_lines: usize, trim: bool) -> Option<Block> {
        Self::with_width(text, family, size, rtl, max_lines, trim, TEXT_W)
    }

    /// Like `new`, wrapped `width` units wide (centred lines).
    pub(crate) fn with_width(text: &str, family: &'static str, size: f32, rtl: bool, max_lines: usize, trim: bool, width: f32) -> Option<Block> {
        let fmt = format(family, size, rtl, trim)?;
        let dw = gfx::dwrite().ok()?;
        let w: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe { dw.CreateTextLayout(&w, &fmt, width, 100_000.0) }.ok()?;
        let mut n = 0u32;
        // First call only reports the line count (E_NOT_SUFFICIENT_BUFFER).
        let _ = unsafe { layout.GetLineMetrics(None, &mut n) };
        let mut lm = vec![DWRITE_LINE_METRICS::default(); n as usize];
        if n > 0 {
            unsafe { layout.GetLineMetrics(Some(&mut lm), &mut n) }.ok()?;
        }
        let view_h = lm.iter().take(max_lines).map(|l| l.height).sum::<f32>().min(MAX_VIEW_H).max(size);
        if trim && lm.len() > max_lines {
            unsafe { layout.SetMaxHeight(view_h + 0.5) }.ok()?;
        }
        let mut tm = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut tm) }.ok()?;
        let h = if trim { tm.height.min(view_h) } else { tm.height };
        Some(Block { layout, h, view_h, left: tm.left, width: tm.width, lines: lm.len() })
    }

    pub(crate) fn long(&self) -> bool {
        self.h > self.view_h + 1.0
    }

    pub(crate) fn draw(&self, v: &mut View, x: f32, y: f32, c: Color) {
        let rt = v.c.rt().clone();
        if let Some(b) = v.c.brush(c) {
            unsafe { rt.DrawTextLayout(Vector2 { X: x, Y: y }, &self.layout, &b, D2D1_DRAW_TEXT_OPTIONS_NONE) };
        }
    }
}

/// Vertical room kept around Quran text for tall marks.
pub(crate) fn pad(size: f32) -> f32 {
    (size * 0.3).clamp(4.0, 12.0)
}

/// A small rotating spinner.
pub(crate) fn spinner(v: &mut View, cx: f32, cy: f32, rad: f32, rgb: u32, a: f32) {
    let head = (util::now() * 11.0) as i64;
    for i in 0..8i64 {
        let ang = i as f32 * PI / 4.0;
        let age = (head - i).rem_euclid(8) as f32;
        let k = 1.0 - age / 8.0;
        v.dot(cx + rad * ang.cos(), cy + rad * ang.sin(), (rad * 0.24).max(1.2), gfx::rgba(rgb, a * (0.2 + 0.8 * k)));
    }
}

// ---- the activity -------------------------------------------------------------------------------

/// What identifies the displayed ayah.
#[derive(Clone, Default, PartialEq)]
struct AyahKey {
    surah: u32,
    ayah: u32,
    basmala: bool,
}

#[derive(Default)]
pub struct Quran {
    snap: Option<QuranSnap>,
    /// When `snap` arrived (its `elapsed` is as of then).
    at: f64,
    key: AyahKey,
    /// Current ayah text and its layout key (text + size).
    cur: Option<Block>,
    cur_src: String,
    cur_basmala: bool,
    /// Previous ayah while cross-fading, with its frozen scroll offset.
    prev: Option<Block>,
    prev_basmala: bool,
    prev_off: f32,
    fade_at: f64,
    tr_block: Option<Block>,
    tr_src: String,
    seek_preview: Option<f32>,
    tick: TimerId,
    shown: bool,
    shown_exp: bool,
    /// Compact width cache: (label key, width).
    cw: RefCell<(String, f32)>,
}

impl Quran {
    fn live(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| s.live() && s.notch.show)
    }

    fn playing(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| s.state == QuranState::Playing && !s.buffering)
    }

    fn busy(&self) -> bool {
        self.snap.as_ref().is_some_and(|s| s.state == QuranState::Loading || (s.state == QuranState::Playing && s.buffering))
    }

    fn text_of(s: &QuranSnap) -> &str {
        if s.basmala && s.text_ar.is_empty() {
            BASMALA
        } else {
            &s.text_ar
        }
    }

    /// How far (0..=1) into the current ayah the recitation is.
    fn within(&self) -> f32 {
        let Some(s) = &self.snap else { return 0.0 };
        let mut e = s.elapsed as f64;
        if s.state == QuranState::Playing && !s.buffering {
            e += (util::now() - self.at).max(0.0);
        }
        let d = if s.duration > 0.0 {
            s.duration as f64
        } else {
            // Unknown length: a rough reading pace.
            (Self::text_of(s).chars().count() as f64 / 13.0).clamp(3.0, 90.0) / s.speed.max(0.25) as f64
        };
        (e / d).clamp(0.0, 1.0) as f32
    }

    fn scroll_off(&self) -> f32 {
        match &self.cur {
            Some(b) if b.long() => (b.h - b.view_h) * quran_scroll_frac(self.within()),
            _ => 0.0,
        }
    }

    /// Apply a `"quran.ayah"` / `"quran.state"` payload.
    pub fn on_event(&mut self, payload: &str, c: &mut Ctl) {
        let Some(s) = parse_quran_snapshot(payload) else {
            util::log("notch: unreadable quran snapshot");
            return;
        };
        self.apply(s, c);
    }

    fn apply(&mut self, s: QuranSnap, c: &mut Ctl) {
        let was_live = self.live();
        let was_playing = self.snap.as_ref().is_some_and(|o| o.state == QuranState::Playing);
        let key = AyahKey { surah: s.surah, ayah: s.ayah, basmala: s.basmala };
        let now = util::now();
        let ayah_changed = key != self.key;
        if ayah_changed {
            if was_live && self.cur.is_some() {
                self.prev_off = self.scroll_off();
                self.prev = self.cur.take();
                self.prev_basmala = self.cur_basmala;
                self.fade_at = now;
            } else {
                self.prev = None;
            }
            self.cur_src.clear();
            self.key = key;
        }
        self.snap = Some(s);
        self.at = now;
        PLAYING.with(|p| p.set(self.snap.as_ref().is_some_and(|s| s.state == QuranState::Playing)));
        self.relayout();
        let live = self.live();
        if !live {
            self.prev = None;
            self.seek_preview = None;
        }
        let starts = live && (!was_live || (self.snap.as_ref().is_some_and(|s| s.state == QuranState::Playing) && !was_playing));
        if live && (starts || ayah_changed) {
            c.run(|n, c| {
                if n.quran_may_take_focus() {
                    c.select(Act::Quran);
                }
            });
        }
        self.schedule();
        c.update();
        c.redraw();
    }

    /// Re-lay out the ayah / translation when their text or size changed.
    fn relayout(&mut self) {
        let Some(s) = &self.snap else { return };
        let text = Self::text_of(s).trim().to_owned();
        let size = s.notch.size;
        let src = format!("{}\u{1f}{}", size, text);
        if src != self.cur_src {
            self.cur = if text.is_empty() { None } else { Block::new(&text, quran_family(), size, true, MAX_LINES, false) };
            self.cur_basmala = s.basmala;
            self.cur_src = src;
        }
        let tr_text = if s.notch.translation { s.translation.trim().to_owned() } else { String::new() };
        if tr_text != self.tr_src {
            self.tr_block = if tr_text.is_empty() { None } else { Block::new(&tr_text, "Segoe UI", TR_SIZE, starts_rtl(&tr_text), TR_LINES, true) };
            self.tr_src = tr_text;
        }
    }

    fn fading(&self) -> bool {
        self.prev.is_some() && util::now() - self.fade_at < FADE
    }

    fn schedule(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        if !self.shown || !self.live() {
            return;
        }
        let scrolling = self.shown_exp && self.playing() && self.cur.as_ref().is_some_and(Block::long);
        let ms = if self.fading() && self.shown_exp {
            16
        } else if self.busy() || scrolling {
            33
        } else if self.playing() {
            if self.shown_exp {
                250
            } else {
                500
            }
        } else {
            return;
        };
        self.tick = runtime::after(ms, || {
            with(|n, c| {
                n.acts.quran.tick = TimerId(0);
                c.redraw();
                n.acts.quran.schedule();
            })
        });
    }

    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        self.prev = None;
    }

    fn surah_name(s: &QuranSnap) -> String {
        let (first, second) = if arabic_ui() { (&s.surah_name_ar, &s.surah_name_en) } else { (&s.surah_name_en, &s.surah_name_ar) };
        if !first.is_empty() {
            first.clone()
        } else if !second.is_empty() {
            second.clone()
        } else {
            tr("Quran")
        }
    }

    fn ayah_label(&self, s: &QuranSnap) -> String {
        if let (Some(f), true) = (self.seek_preview, s.ayah_count > 0) {
            return trf!("Ayah %d/%d", quran_seek_ayah(f, s.ayah_count), s.ayah_count);
        }
        if s.basmala {
            tr("Basmala")
        } else if s.ayah > 0 && s.ayah_count > 0 {
            trf!("Ayah %d/%d", s.ayah, s.ayah_count)
        } else if s.ayah > 0 {
            trf!("Ayah %d", s.ayah)
        } else if s.state == QuranState::Loading {
            tr("Loading…")
        } else {
            String::new()
        }
    }

    fn reciter(s: &QuranSnap) -> String {
        if arabic_ui() && !s.reciter_name_ar.is_empty() {
            s.reciter_name_ar.clone()
        } else {
            s.reciter_name.clone()
        }
    }

    fn progress(&self, s: &QuranSnap) -> f32 {
        quran_surah_progress(s, if s.basmala { 0.0 } else { self.within() })
    }

    /// Heights of the expanded body parts: (ayah area, translation, error line, total).
    fn body(&self) -> (f32, f32, f32, f32) {
        let Some(s) = &self.snap else { return (44.0, 0.0, 0.0, 44.0 + HEADER_H + CONTROLS_H + PROG_H + 20.0) };
        let text_h = match &self.cur {
            Some(b) => b.view_h + 2.0 * pad(s.notch.size),
            None => 44.0,
        };
        let tr_h = self.tr_block.as_ref().map(|b| b.h + 6.0).unwrap_or(0.0);
        let err_h = if !s.error.is_empty() && self.cur.is_some() { 18.0 } else { 0.0 };
        let total = HEADER_H + 4.0 + text_h + 4.0 + tr_h + err_h + CONTROLS_H + 6.0 + PROG_H;
        (text_h, tr_h, err_h, total)
    }

    fn paint_ayah(&mut self, v: &mut View, area: Rect, a: f32) {
        let Some(s) = self.snap.clone() else { return };
        let p = pad(s.notch.size);
        let x0 = (area.left + area.right) / 2.0 - TEXT_W / 2.0;
        let k = if self.prev.is_some() {
            let t = ((util::now() - self.fade_at) / FADE).clamp(0.0, 1.0) as f32;
            if t >= 1.0 {
                self.prev = None;
            }
            gfx::ease_out_cubic(t)
        } else {
            1.0
        };
        v.c.push_clip(area);
        if let Some(b) = &self.prev {
            let col = if self.prev_basmala { gfx::rgba(GOLD, a * (1.0 - k)) } else { v.fg(a * (1.0 - k)) };
            b.draw(v, x0, area.top + p - self.prev_off - 6.0 * k, col);
        }
        let off = self.scroll_off();
        let slide = 6.0 * (1.0 - k);
        if let Some(b) = &self.cur {
            let ca = a * k;
            let col = if self.cur_basmala { gfx::rgba(GOLD, ca) } else { v.fg(ca) };
            let y = area.top + p - off + slide;
            b.draw(v, x0, y, col);
            if self.cur_basmala && b.lines == 1 {
                // Flourishes either side of the basmala.
                let (l, r) = (x0 + b.left, x0 + b.left + b.width);
                let my = y + b.h * 0.56;
                let fc = gfx::rgba(GOLD, ca * 0.75);
                for (from, to) in [(l - 14.0, (l - 70.0).max(area.left + 4.0)), (r + 14.0, (r + 70.0).min(area.right - 4.0))] {
                    if (to - from).abs() < 12.0 {
                        continue;
                    }
                    let (x1, x2) = (from.min(to), from.max(to));
                    v.fill_round(rc(x1, my - 0.6, x2, my + 0.6), 0.6, gfx::rgba(GOLD, ca * 0.45));
                    v.dot(from, my, 2.2, fc);
                    v.dot(to, my, 1.4, fc);
                }
            }
        } else if !s.error.is_empty() {
            let c = gfx::rgba(RED, a);
            v.label_ex(&s.error, gfx::inset(area, 4.0), c, 12.0, false, Align::Center, true);
        } else {
            let cy = (area.top + area.bottom) / 2.0;
            let cx = (area.left + area.right) / 2.0;
            spinner(v, cx, cy - 6.0, 7.0, GOLD, a);
            let d = v.dim(a);
            v.label_ex(&tr("Loading…"), rc(area.left, cy + 4.0, area.right, area.bottom), d, 11.0, false, Align::Center, false);
        }
        v.c.pop_clip();
        // Soft edges while a long ayah scrolls.
        if self.cur.as_ref().is_some_and(Block::long) {
            // Same strength as the notch background (Settings → Notch → Opacity).
            let op = crate::logic::notch_opacity(kinora_shell_core::settings::get_num("notch.opacity", 100.0));
            for (y, up) in [(area.top, true), (area.bottom, false)] {
                for i in 0..4 {
                    let f = i as f32 * 2.0;
                    let r = if up { rc(area.left, y + f, area.right, y + f + 2.0) } else { rc(area.left, y - f - 2.0, area.right, y - f) };
                    v.fill_round(r, 0.0, gfx::rgba(0x000000, a * op * 0.95 * (1.0 - i as f32 / 4.0) * 0.6));
                }
            }
        }
    }
}

impl Activity for Quran {
    fn active(&self) -> bool {
        self.live()
    }
    fn compact_width(&self) -> f32 {
        let Some(s) = &self.snap else { return 180.0 };
        let name = Self::surah_name(s);
        let ayah = self.ayah_label(s);
        // Digits measured as zeros: the pill keeps its width while the ayah number ticks.
        let key = format!("{}\u{1f}{}\u{1f}{}", i18n::code(), name, crate::logic::digits_to_zero(&ayah));
        let mut cw = self.cw.borrow_mut();
        if cw.0 != key {
            let w = 30.0 + text_width(&name, 12.0, true) + 10.0 + num_width(&ayah, 11.0, false) + 6.0;
            *cw = (key, w.clamp(170.0, 330.0));
        }
        cw.1
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.tick.0 == 0 {
            self.schedule();
        }
        let Some(s) = self.snap.clone() else { return };
        let cy = (r.top + r.bottom) / 2.0 - 1.0;
        let gr = v.mir(rc(r.left + 2.0, cy - 9.0, r.left + 20.0, cy + 9.0), r);
        if self.busy() {
            spinner(v, (gr.left + gr.right) / 2.0, cy, 6.0, GOLD, a);
        } else if !s.error.is_empty() {
            v.icon("\u{E7BA}", gr, gfx::rgba(RED, a), 13.0);
        } else {
            v.icon(BOOK, gr, gfx::rgba(GOLD, a), 14.0);
        }
        let ayah = self.ayah_label(&s);
        let aw = if ayah.is_empty() { 0.0 } else { num_width(&ayah, 11.0, false) + 4.0 };
        let (fg, dim) = (v.fg(a), v.dim(a));
        let name = Self::surah_name(&s);
        v.label_b(&name, v.mir(rc(r.left + 26.0, r.top, r.right - aw - 6.0, r.bottom - 2.0), r), fg, 12.0);
        if !ayah.is_empty() {
            v.label_ex(&ayah, v.mir(rc(r.right - aw, r.top, r.right, r.bottom - 2.0), r), dim, 11.0, false, Align::Trailing, false);
        }
        let pr = v.mir(rc(r.left + 26.0, r.bottom - 5.0, r.right, r.bottom - 3.0), r);
        let p = self.progress(&s);
        v.progress(pr, p, a * 0.8, gfx::rgba(GOLD, a));
    }
    fn expanded_size(&self) -> (f32, f32) {
        let (.., total) = self.body();
        (EXP_W, (total + 24.0).min(420.0))
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.tick.0 == 0 || (self.fading() && self.shown_exp) {
            self.schedule();
        }
        let Some(s) = self.snap.clone() else { return };
        let (text_h, tr_h, err_h, _) = self.body();
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let gold = gfx::rgba(GOLD, a);

        // Header: glyph, surah name (+ meaning), ayah number / status.
        let hb = r.top + HEADER_H;
        let gr = v.mir(rc(r.left, r.top, r.left + 20.0, hb), r);
        if self.busy() {
            spinner(v, (gr.left + gr.right) / 2.0, (gr.top + gr.bottom) / 2.0, 6.5, GOLD, a);
        } else {
            v.icon(BOOK, gr, gold, 15.0);
        }
        let ayah = self.ayah_label(&s);
        let status = match s.state {
            QuranState::Paused => tr("Paused"),
            _ if s.buffering => tr("Buffering…"),
            _ => String::new(),
        };
        let right = if status.is_empty() { ayah.clone() } else if ayah.is_empty() { status } else { format!("{status}  ·  {ayah}") };
        let rw = num_width(&right, 11.5, false) + 4.0;
        if !right.is_empty() {
            v.label_ex(&right, v.mir(rc(r.right - rw, r.top, r.right, hb), r), if s.basmala { gold } else { dim }, 11.5, false, Align::Trailing, false);
        }
        let name = Self::surah_name(&s);
        let nx = r.left + 28.0;
        let nmax = r.right - rw - 10.0;
        let nw = text_width(&name, 13.5, true).min(nmax - nx);
        v.label_ex(&name, v.mir(rc(nx, r.top, nmax, hb), r), fg, 13.5, true, Align::Leading, false);
        if !arabic_ui() && !s.surah_meaning.is_empty() && nx + nw + 40.0 < nmax {
            v.label(&s.surah_meaning, v.mir(rc(nx + nw + 8.0, r.top + 1.0, nmax, hb), r), faint, 11.0);
        }

        // The ayah.
        let mut y = hb + 4.0;
        let area = rc(r.left, y, r.right, y + text_h);
        self.paint_ayah(v, area, a);
        y += text_h + 4.0;

        if let Some(b) = &self.tr_block {
            let x0 = (r.left + r.right) / 2.0 - TEXT_W / 2.0;
            v.c.push_clip(rc(r.left, y, r.right, y + b.h + 2.0));
            b.draw(v, x0, y, dim);
            v.c.pop_clip();
            y += tr_h;
        }
        if err_h > 0.0 {
            v.label_ex(&s.error, rc(r.left, y, r.right, y + err_h), gfx::rgba(RED, a), 11.0, false, Align::Center, false);
            y += err_h;
        }

        // Controls: reciter | prev / play-pause / next | open, stop.
        let cb = y + CONTROLS_H;
        let rtl = v.rtl();
        let reciter = Self::reciter(&s);
        if !reciter.is_empty() {
            v.icon("\u{E77B}", v.mir(rc(r.left, y, r.left + 16.0, cb), r), faint, 11.0);
            v.label(&reciter, v.mir(rc(r.left + 20.0, y, r.left + 150.0, cb), r), dim, 11.0);
        }
        let cx = (r.left + r.right) / 2.0;
        let (g_prev, g_next) = if rtl { ("\u{E893}", "\u{E892}") } else { ("\u{E892}", "\u{E893}") };
        v.button(ID_PREV, v.mir(rc(cx - 58.0, y + 1.0, cx - 26.0, cb - 1.0), r), g_prev, 13.0, a, false);
        let playing_now = s.state == QuranState::Playing;
        v.button(ID_PLAY, rc(cx - 17.0, y - 2.0, cx + 17.0, cb + 2.0), if playing_now { "\u{E769}" } else { "\u{E768}" }, 16.0, a, true);
        v.button(ID_NEXT, v.mir(rc(cx + 26.0, y + 1.0, cx + 58.0, cb - 1.0), r), g_next, 13.0, a, false);
        v.button(ID_STOP, v.mir(rc(r.right - 28.0, y + 1.0, r.right, cb - 1.0), r), "\u{E71A}", 11.0, a, false);
        v.button(ID_OPEN, v.mir(rc(r.right - 60.0, y + 1.0, r.right - 32.0, cb - 1.0), r), "\u{E8A7}", 11.0, a, false);
        y = cb + 6.0;

        // Progress through the surah (drag to jump to an ayah).
        let pb = y + PROG_H;
        let frac = self.seek_preview.unwrap_or_else(|| self.progress(&s));
        if s.ayah_count > 0 {
            let first = if s.basmala { "0".to_owned() } else { s.ayah.min(s.ayah_count).to_string() };
            v.label(&first, v.mir(rc(r.left, y, r.left + 26.0, pb), r), faint, 10.0);
            v.label_ex(&s.ayah_count.to_string(), v.mir(rc(r.right - 26.0, y, r.right, pb), r), faint, 10.0, false, Align::Trailing, false);
            v.slider(ID_SEEK, v.mir(rc(r.left + 30.0, y, r.right - 30.0, pb), r), frac, a, gfx::rgba(GOLD, 1.0));
        } else {
            let cyy = (y + pb) / 2.0;
            v.progress(rc(r.left, cyy - 1.5, r.right, cyy + 1.5), frac, a, gold);
        }
    }
    fn on_action(&mut self, _c: &mut Ctl, id: i32) {
        match id {
            ID_PREV => cmd("prev"),
            ID_PLAY => cmd("toggle"),
            ID_NEXT => cmd("next"),
            ID_STOP => cmd("stop"),
            ID_OPEN => runtime::defer(|| services::open_tool("quran")),
            _ => {}
        }
    }
    fn on_slider(&mut self, c: &mut Ctl, id: i32, frac: f32, done: bool) {
        if id != ID_SEEK {
            return;
        }
        let Some(count) = self.snap.as_ref().map(|s| s.ayah_count).filter(|n| *n > 0) else { return };
        if done {
            self.seek_preview = None;
            cmd(format!("seek:{}", quran_seek_ayah(frac, count)));
        } else {
            self.seek_preview = Some(frac);
        }
        c.redraw();
    }
    fn on_show(&mut self, _c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown = shown;
        self.shown_exp = expanded;
        if !shown {
            self.seek_preview = None;
        }
        self.schedule();
    }
}
