//! "Now listening": the audio of a video page playing in Kinora (`kinora-listen`).
//!
//! Compact: thumbnail, title, a small level wave while playing and a thin progress line.
//! Expanded: thumbnail, title, channel, the data-saver note ("Audio only · about 1 MB per
//! minute"), a seek bar (click / drag; chapter marks), −10 s / play-pause / +10 s, speed,
//! volume (wheel), the chapters list, "Play the playlist", errors with "Install yt-dlp" /
//! "Install ffmpeg" / "Try again", and a field to paste another link. Opened empty from the
//! quick action "Listen to a video" (the field, plus "Continue" for the last item).
//!
//! State comes from `kinora_listen::player()` whenever `"listen.state"` fires; commands go
//! straight to the player (non-blocking).

use std::sync::Arc;

use kinora_listen::{player, Snapshot, State};
use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{tr, trf, util};
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_RETURN};

use crate::island::with;
use crate::logic::fmt_dur;
use crate::quran::spinner;
use crate::view::*;

const CF_UNICODETEXT: u32 = 13;
const MAX_INPUT: usize = 2048;
/// Headphones glyph.
const PHONES: &str = "\u{E7F6}";
const RED: u32 = 0xFF6961;

const EXP_W: f32 = 460.0;
const HEAD_H: f32 = 58.0;
const SEEK_H: f32 = 20.0;
const CTRL_H: f32 = 32.0;
const LINE_H: f32 = 18.0;
const CHIPS_H: f32 = 28.0;
const FIELD_H: f32 = 28.0;
const ROW_H: f32 = 22.0;
const MAX_ROWS: usize = 6;
const GAP: f32 = 6.0;

// Region ids.
const ID_CLOSE: i32 = 1;
const ID_PLAY: i32 = 2;
const ID_BACK10: i32 = 3;
const ID_FWD10: i32 = 4;
const ID_SPEED: i32 = 5;
const ID_CHAPTERS: i32 = 6;
const ID_VOLUME: i32 = 7;
const ID_SEEK: i32 = 8;
const ID_FIELD: i32 = 9;
const ID_GO: i32 = 10;
const ID_INSTALL: i32 = 11;
const ID_RETRY: i32 = 12;
const ID_PLAYLIST: i32 = 13;
const ID_CONTINUE: i32 = 14;
const ID_NEXT: i32 = 15;
const ID_PREV: i32 = 16;
const ID_PAGE: i32 = 17;
const ID_ROW: i32 = 100; // + chapter index

#[derive(Default)]
pub struct Listen {
    snap: Snapshot,
    /// Opened from the quick action (shown even with nothing playing).
    open: bool,
    input: String,
    thumb: Option<Arc<Vec<u8>>>,
    thumb_key: String,
    seek_preview: Option<f32>,
    show_chapters: bool,
    /// First visible chapter row.
    scroll: usize,
    tick: TimerId,
    shown: bool,
    shown_exp: bool,
}

/// Open the panel (quick action): the link field focused, prefilled from the clipboard.
pub fn open(c: &mut Ctl) {
    c.run(|n, c| n.acts.listen.show(c));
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

/// One line, no control characters.
fn one_line(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().trim().to_owned()
}

impl Listen {
    fn live(&self) -> bool {
        self.snap.live()
    }

    fn playing(&self) -> bool {
        self.snap.state == State::Playing && !self.snap.buffering
    }

    fn busy(&self) -> bool {
        self.snap.state == State::Resolving || (self.snap.state == State::Playing && self.snap.buffering)
    }

    fn show(&mut self, c: &mut Ctl) {
        self.open = true;
        if self.input.is_empty() {
            if let Some(t) = clipboard_text(c.hwnd).map(|t| one_line(&t)) {
                if kinora_listen::is_page_url(&t) && t != self.snap.page_url {
                    self.input = t.chars().take(MAX_INPUT).collect();
                }
            }
        }
        self.snap = player().snapshot();
        c.select(Act::Listen);
        c.stick(true);
        c.focus_text(Act::Listen, ID_FIELD);
        c.update();
        c.redraw();
    }

    fn close_panel(&mut self, c: &mut Ctl) {
        self.open = false;
        c.stick(false);
        c.blur_text();
        c.update();
    }

    /// `"listen.state"` fired: take the player's snapshot.
    pub fn on_event(&mut self, c: &mut Ctl) {
        let was_live = self.live();
        let was_state = self.snap.state;
        let s = player().snapshot();
        if s.thumb_ver != self.snap.thumb_ver || self.thumb.is_none() {
            self.thumb = player().thumbnail();
        }
        if s.chapters.len() != self.snap.chapters.len() {
            self.scroll = 0;
            if s.chapters.is_empty() {
                self.show_chapters = false;
            }
        }
        self.snap = s;
        let live = self.live();
        if live && !was_live && !self.open && !self.shown_exp {
            // Started from elsewhere (browser, Downloads, command line): show it for a moment.
            c.peek(Act::Listen, 4500);
        }
        if live && was_state != State::Playing && self.snap.state == State::Playing {
            c.select(Act::Listen);
        }
        if !live {
            self.seek_preview = None;
        }
        self.schedule();
        c.update();
        c.redraw();
    }

    fn schedule(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        if !self.shown || !self.live() {
            return;
        }
        let ms = if self.busy() {
            40
        } else if self.playing() {
            if self.shown_exp {
                250
            } else {
                90
            }
        } else {
            return;
        };
        self.tick = runtime::after(ms, || {
            with(|n, c| {
                n.acts.listen.tick = TimerId(0);
                c.redraw();
                n.acts.listen.schedule();
            })
        });
    }

    fn position(&self) -> f64 {
        self.snap.position_now(util::now())
    }

    fn frac(&self) -> f32 {
        if self.snap.duration <= 0.0 {
            return 0.0;
        }
        (self.position() / self.snap.duration).clamp(0.0, 1.0) as f32
    }

    fn title(&self) -> String {
        if !self.snap.title.is_empty() {
            self.snap.title.clone()
        } else if self.live() {
            tr("Opening…")
        } else {
            tr("Listen in Kinora")
        }
    }

    /// The faint line under the channel: status, data saver, playlist place.
    fn status_line(&self) -> String {
        let s = &self.snap;
        let mut parts: Vec<String> = Vec::new();
        match s.state {
            State::Resolving => parts.push(tr("Opening…")),
            State::Playing if s.buffering => parts.push(tr("Buffering…")),
            State::Paused => parts.push(tr("Paused")),
            State::Ended => parts.push(tr("Finished")),
            _ => {}
        }
        if s.live && s.state != State::Resolving {
            parts.push(tr("Live"));
        }
        if matches!(s.state, State::Playing | State::Paused | State::Ended) {
            if s.mb_per_min > 0.0 {
                let mb = kinora_listen::resolve::fmt_mb(s.mb_per_min);
                parts.push(if s.audio_only { trf!("Audio only · about %s MB per minute", mb) } else { trf!("About %s MB per minute", mb) });
            } else if s.audio_only {
                parts.push(tr("Audio only"));
            }
        }
        if s.queue_len > 0 {
            if let Some(p) = s.queue_pos {
                parts.push(trf!("%d of %d", p + 1, s.queue_len));
            }
        }
        parts.join("  ·  ")
    }

    /// Action chips for the current state: (id, glyph, label, accent).
    fn chips(&self) -> Vec<(i32, &'static str, String, bool)> {
        let s = &self.snap;
        let mut v = Vec::new();
        match s.missing.as_str() {
            "yt-dlp" => v.push((ID_INSTALL, "\u{E896}", tr("Install yt-dlp"), true)),
            "ffmpeg" => v.push((ID_INSTALL, "\u{E896}", tr("Install ffmpeg"), true)),
            _ => {}
        }
        if s.state == State::Error {
            v.push((ID_RETRY, "\u{E72C}", tr("Try again"), s.missing.is_empty()));
        }
        if s.playlist && s.queue_len == 0 && matches!(s.state, State::Playing | State::Paused | State::Ended) {
            v.push((ID_PLAYLIST, "\u{E8FD}", if s.playlist_loading { tr("Reading the playlist…") } else { tr("Play the playlist") }, false));
        }
        if !self.live() && !s.resume_title.is_empty() {
            let at = if s.resume_at > 1.0 { format!("  {}", fmt_dur(s.resume_at)) } else { String::new() };
            v.push((ID_CONTINUE, "\u{E768}", format!("{}{}", trf!("Continue: %s", s.resume_title), at), true));
        }
        v
    }

    fn chapter_rows(&self) -> usize {
        if self.show_chapters {
            self.snap.chapters.len().min(MAX_ROWS)
        } else {
            0
        }
    }

    /// Height of the expanded content.
    fn content_h(&self) -> f32 {
        let mut h = 0.0;
        if self.live() {
            h += HEAD_H + GAP;
            if self.snap.duration > 0.0 || self.snap.live {
                h += SEEK_H + 2.0;
            }
            h += CTRL_H + GAP;
            let rows = self.chapter_rows();
            if rows > 0 {
                h += rows as f32 * ROW_H + GAP;
            }
        } else {
            h += 26.0 + LINE_H + GAP;
        }
        if !self.snap.error.is_empty() {
            h += LINE_H + 2.0;
        }
        if !self.chips().is_empty() {
            h += CHIPS_H + GAP;
        }
        h + FIELD_H
    }

    fn thumb_or_glyph(&mut self, v: &mut View, r: Rect, rad: f32, a: f32, gsize: f32) {
        let key = format!("listen:thumb:{}", self.snap.thumb_ver);
        if key != self.thumb_key {
            if !self.thumb_key.is_empty() {
                v.c.surface().drop_bitmap(&self.thumb_key);
            }
            self.thumb_key = key.clone();
        }
        let bmp = self.thumb.as_ref().and_then(|b| v.c.bitmap_from_bytes(&key, b, 320));
        match bmp {
            Some(b) => v.image(&b, r, rad, a),
            None => {
                let f = v.fill(a * 1.4);
                v.fill_round(r, rad, f);
                let ac = v.accent(a);
                v.icon(PHONES, r, ac, gsize);
            }
        }
    }

    /// Small level bars (compact pill).
    fn wave(&self, v: &mut View, r: Rect, a: f32) {
        let cy = (r.top + r.bottom) / 2.0;
        let t = util::now() as f32;
        let lvl = if self.playing() { (player().level() * 1.6).clamp(0.25, 1.0) } else { 0.0 };
        let col = if self.playing() { v.accent(a) } else { v.faint(a) };
        for i in 0..4 {
            let fi = i as f32;
            let hgt = if self.playing() { 3.0 + 9.0 * lvl * (0.45 + 0.55 * (t * (5.3 + fi * 1.9) + fi * 1.1).sin().abs()) } else { 3.0 };
            let x = r.left + fi * 5.0;
            v.fill_round(v.mir(rc(x, cy - hgt / 2.0, x + 3.0, cy + hgt / 2.0), r), 1.5, col);
        }
    }

    /// A ±10 s button: a round arrow with a small "10".
    fn skip_button(&self, v: &mut View, id: i32, r: Rect, forward: bool, a: f32) {
        v.region(id, r, Hit::Button);
        let rad = (r.right - r.left).min(r.bottom - r.top) / 2.0;
        if v.hover(r) || v.pressed(id) {
            let f = v.fill(a * if v.pressed(id) { 2.2 } else { 1.6 });
            v.fill_round(r, rad, f);
        }
        // Undo / redo arrows; mirrored in RTL so "back" points back.
        let back = forward == v.rtl();
        let fg = v.fg(a);
        v.icon(if back { "\u{E7A7}" } else { "\u{E7A6}" }, rc(r.left, r.top - 2.0, r.right, r.bottom - 2.0), fg, 15.0);
        v.label_ex("10", rc(r.left, r.bottom - 11.0, r.right, r.bottom + 1.0), fg, 7.5, true, Align::Center, false);
    }

    fn paint_seek(&mut self, v: &mut View, r: Rect, a: f32) {
        let s = self.snap.clone();
        let faint = v.faint(a);
        if s.live || s.duration <= 0.0 {
            let cy = (r.top + r.bottom) / 2.0;
            let ac = v.accent(a);
            v.label(&fmt_dur(self.position()), v.mir(rc(r.left, r.top, r.left + 52.0, r.bottom), r), faint, 10.0);
            v.progress(v.mir(rc(r.left + 56.0, cy - 1.5, r.right, cy + 1.5), r), if s.live { 1.0 } else { 0.0 }, a, ac);
            return;
        }
        let frac = self.seek_preview.unwrap_or_else(|| self.frac());
        let shown = frac as f64 * s.duration;
        v.label(&fmt_dur(shown), v.mir(rc(r.left, r.top, r.left + 52.0, r.bottom), r), faint, 10.0);
        v.label_ex(&format!("-{}", fmt_dur(s.duration - shown)), v.mir(rc(r.right - 56.0, r.top, r.right, r.bottom), r), faint, 10.0, false, Align::Trailing, false);
        let sr = v.mir(rc(r.left + 56.0, r.top, r.right - 60.0, r.bottom), r);
        let ac = v.accent(1.0);
        v.slider(ID_SEEK, sr, frac, a, ac);
        // Chapter marks.
        if s.chapters.len() > 1 && !(v.hover(sr) || v.pressed(ID_SEEK)) {
            let cy = (sr.top + sr.bottom) / 2.0;
            let mark = gfx::rgba(0x000000, a * 0.85);
            for c in s.chapters.iter().skip(1) {
                let f = (c.start / s.duration).clamp(0.0, 1.0) as f32;
                let x = if v.rtl() { sr.right - f * (sr.right - sr.left) } else { sr.left + f * (sr.right - sr.left) };
                v.fill_round(rc(x - 0.75, cy - 3.0, x + 0.75, cy + 3.0), 0.0, mark);
            }
        }
    }

    fn paint_controls(&mut self, v: &mut View, r: Rect, a: f32) {
        let s = self.snap.clone();
        let (y, b) = (r.top, r.bottom);
        let rtl = v.rtl();
        // Speed (left).
        let sp = format!("{}\u{00D7}", trim_num(s.speed));
        let spw = text_width(&sp, 12.0, false) + 22.0;
        v.chip(ID_SPEED, v.mir(rc(r.left, y + 3.0, r.left + spw.max(52.0), b - 3.0), r), None, &sp, a, false);
        // Transport (centre).
        let cx = (r.left + r.right) / 2.0;
        let seekable = !s.live && s.duration > 0.0;
        if seekable {
            let rb = v.mir(rc(cx - 62.0, y + 1.0, cx - 28.0, b - 1.0), r);
            self.skip_button(v, ID_BACK10, rb, false, a);
            let rf = v.mir(rc(cx + 28.0, y + 1.0, cx + 62.0, b - 1.0), r);
            self.skip_button(v, ID_FWD10, rf, true, a);
        }
        let playing_now = s.state == State::Playing;
        let g = if playing_now { "\u{E769}" } else if s.state == State::Ended { "\u{E72C}" } else { "\u{E768}" };
        v.button(ID_PLAY, rc(cx - 18.0, y - 1.0, cx + 18.0, b + 1.0), g, 16.0, a, true);
        if s.queue_len > 0 {
            let (g_prev, g_next) = if rtl { ("\u{E893}", "\u{E892}") } else { ("\u{E892}", "\u{E893}") };
            if s.queue_pos.is_some_and(|p| p > 0) {
                v.button(ID_PREV, v.mir(rc(cx - 96.0, y + 3.0, cx - 70.0, b - 3.0), r), g_prev, 11.0, a, false);
            }
            if s.queue_pos.map(|p| p + 1 < s.queue_len).unwrap_or(true) {
                v.button(ID_NEXT, v.mir(rc(cx + 70.0, y + 3.0, cx + 96.0, b - 3.0), r), g_next, 11.0, a, false);
            }
        }
        // Volume, chapters, page (right).
        let mut x = r.right;
        let vol_g = if s.volume <= 0.001 {
            "\u{E74F}"
        } else if s.volume < 0.34 {
            "\u{E993}"
        } else if s.volume < 0.67 {
            "\u{E994}"
        } else {
            "\u{E995}"
        };
        let vr = v.mir(rc(x - 28.0, y + 2.0, x, b - 2.0), r);
        v.button(ID_VOLUME, vr, vol_g, 12.0, a, false);
        if v.hover(vr) {
            // Volume level while the wheel turns it.
            let pr = v.mir(rc(x - 26.0, b - 3.0, x - 2.0, b - 1.0), r);
            let ac = v.accent(a);
            v.progress(pr, s.volume, a, ac);
        }
        x -= 30.0;
        if !s.chapters.is_empty() {
            v.button(ID_CHAPTERS, v.mir(rc(x - 28.0, y + 2.0, x, b - 2.0), r), "\u{E8FD}", 12.0, a, self.show_chapters);
            x -= 30.0;
        }
        if !s.page_url.is_empty() {
            v.button(ID_PAGE, v.mir(rc(x - 28.0, y + 2.0, x, b - 2.0), r), "\u{E8A7}", 11.0, a, false);
        }
    }

    fn paint_chapters(&mut self, v: &mut View, r: Rect, a: f32) {
        let s = &self.snap;
        let n = s.chapters.len();
        let rows = self.chapter_rows();
        self.scroll = self.scroll.min(n.saturating_sub(rows));
        // Keep the playing chapter in view unless the user scrolled.
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let ac = v.accent(a);
        for k in 0..rows {
            let i = self.scroll + k;
            let Some(c) = s.chapters.get(i) else { break };
            let row = rc(r.left, r.top + k as f32 * ROW_H, r.right, r.top + (k + 1) as f32 * ROW_H);
            v.region(ID_ROW + i as i32, row, Hit::Button);
            let cur = s.chapter == Some(i);
            if v.hover(row) || cur {
                let f = v.fill(a * if cur { 1.2 } else { 0.8 });
                v.fill_round(row, 6.0, f);
            }
            let t = fmt_dur(c.start);
            let tw = crate::view::num_width(&t, 10.5, false) + 12.0;
            v.label_ex(&t, v.mir(rc(row.left + 8.0, row.top, row.left + 8.0 + tw, row.bottom), row), if cur { ac } else { faint }, 10.5, false, Align::Leading, false);
            let title = if c.title.is_empty() { trf!("Chapter %d", i + 1) } else { c.title.clone() };
            v.label_ex(&title, v.mir(rc(row.left + 14.0 + tw, row.top, row.right - 8.0, row.bottom), row), if cur { fg } else { dim }, 11.5, cur, Align::Leading, false);
        }
        if n > rows {
            // Scroll position.
            let track = v.mir(rc(r.right - 2.0, r.top + 2.0, r.right, r.top + rows as f32 * ROW_H - 2.0), r);
            let th = (track.bottom - track.top) * rows as f32 / n as f32;
            let ty = track.top + (track.bottom - track.top - th) * self.scroll as f32 / (n - rows).max(1) as f32;
            v.fill_round(rc(track.left, ty, track.right, ty + th), 1.0, faint);
        }
    }

    fn go(&mut self, c: &mut Ctl) {
        let url = one_line(&self.input);
        if !kinora_listen::is_page_url(&url) {
            c.toast(ToastReq::new("\u{E7BA}", tr("Listen in Kinora"), tr("Paste the address of a video page (https://…)."), 3500, false));
            return;
        }
        player().play_url(&url, None);
        self.input.clear();
        self.open = false;
        c.blur_text();
        c.stick(false);
        c.select(Act::Listen);
        c.update();
    }
}

/// `1`, `1.25`, `0.75`.
fn trim_num(x: f32) -> String {
    let s = format!("{:.2}", x);
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

impl Activity for Listen {
    fn active(&self) -> bool {
        self.live() || self.open
    }
    fn compact_width(&self) -> f32 {
        let w = 34.0 + text_width(&self.title(), 12.0, false) + 34.0;
        w.clamp(190.0, 300.0)
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.tick.0 == 0 {
            self.schedule();
        }
        let cy = (r.top + r.bottom) / 2.0 - 1.0;
        let tr_ = v.mir(rc(r.left, cy - 10.0, r.left + 20.0, cy + 10.0), r);
        if self.busy() {
            spinner(v, (tr_.left + tr_.right) / 2.0, cy, 6.0, 0xFFFFFF, a);
        } else if self.snap.state == State::Error {
            v.icon("\u{E7BA}", tr_, gfx::rgba(RED, a), 13.0);
        } else {
            self.thumb_or_glyph(v, tr_, 5.0, a, 12.0);
        }
        let fg = v.fg(a);
        let title = self.title();
        v.label(&title, v.mir(rc(r.left + 28.0, r.top, r.right - 30.0, r.bottom - 2.0), r), fg, 12.0);
        if self.snap.state == State::Paused {
            let d = v.dim(a);
            v.icon("\u{E769}", v.mir(rc(r.right - 22.0, cy - 8.0, r.right - 4.0, cy + 8.0), r), d, 11.0);
        } else {
            self.wave(v, v.mir(rc(r.right - 22.0, r.top, r.right - 2.0, r.bottom - 2.0), r), a);
        }
        if self.snap.duration > 0.0 {
            let pr = v.mir(rc(r.left + 28.0, r.bottom - 5.0, r.right, r.bottom - 3.0), r);
            let ac = v.accent(a);
            v.progress(pr, self.frac(), a * 0.8, ac);
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        (EXP_W, (self.content_h() + 24.0).min(460.0))
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.tick.0 == 0 {
            self.schedule();
        }
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let mut y = r.top;
        if self.live() {
            // Header: thumbnail, title, channel, status; close.
            let tr_ = v.mir(rc(r.left, y + 2.0, r.left + 96.0, y + 56.0), r);
            self.thumb_or_glyph(v, tr_, 8.0, a, 20.0);
            if self.busy() {
                let sc = gfx::rgba(0x000000, a * 0.45);
                v.fill_round(tr_, 8.0, sc);
                spinner(v, (tr_.left + tr_.right) / 2.0, (tr_.top + tr_.bottom) / 2.0, 8.0, 0xFFFFFF, a);
            }
            let x = r.left + 106.0;
            let title = self.title();
            v.label_b(&title, v.mir(rc(x, y, r.right - 30.0, y + 20.0), r), fg, 13.5);
            let ch = self.snap.channel.clone();
            if !ch.is_empty() {
                v.label(&ch, v.mir(rc(x, y + 20.0, r.right - 4.0, y + 38.0), r), dim, 11.5);
            }
            let st = self.status_line();
            v.label(&st, v.mir(rc(x, y + 38.0, r.right - 4.0, y + 56.0), r), faint, 10.5);
            v.button(ID_CLOSE, v.mir(rc(r.right - 24.0, y, r.right, y + 24.0), r), "\u{E711}", 10.0, a, false);
            y += HEAD_H + GAP;
            if self.snap.duration > 0.0 || self.snap.live {
                // Inset: the notch draws its previous/next card arrows on the side edges at this height.
                self.paint_seek(v, rc(r.left + 16.0, y, r.right - 16.0, y + SEEK_H), a);
                y += SEEK_H + 2.0;
            }
            self.paint_controls(v, rc(r.left + 16.0, y, r.right - 16.0, y + CTRL_H), a);
            y += CTRL_H + GAP;
            let rows = self.chapter_rows();
            if rows > 0 {
                self.paint_chapters(v, rc(r.left, y, r.right, y + rows as f32 * ROW_H), a);
                y += rows as f32 * ROW_H + GAP;
            }
        } else {
            // Opened empty: what this is, and the last item.
            let ac = v.accent(a);
            v.icon(PHONES, v.mir(rc(r.left, y, r.left + 24.0, y + 26.0), r), ac, 15.0);
            v.label_b(&tr("Listen in Kinora"), v.mir(rc(r.left + 30.0, y, r.right - 30.0, y + 26.0), r), fg, 13.5);
            v.button(ID_CLOSE, v.mir(rc(r.right - 24.0, y + 1.0, r.right, y + 25.0), r), "\u{E711}", 10.0, a, false);
            y += 26.0;
            v.label(&tr("Plays only the sound of a video page: less data, no browser needed."), v.mir(rc(r.left, y, r.right, y + LINE_H), r), dim, 11.0);
            y += LINE_H + GAP;
        }
        if !self.snap.error.is_empty() {
            let e = match self.snap.error.split_once(" — ") {
                Some((m, d)) => format!("{} ({d})", tr(m)),
                None => tr(&self.snap.error),
            };
            v.label_ex(&e, rc(r.left, y, r.right, y + LINE_H), gfx::rgba(RED, a), 11.0, false, if v.rtl() { Align::Trailing } else { Align::Leading }, false);
            y += LINE_H + 2.0;
        }
        let chips = self.chips();
        if !chips.is_empty() {
            let mut x = r.left;
            for (id, g, label, accent) in chips {
                let w = (text_width(&label, 12.0, false) + 44.0).min(r.right - x);
                if w < 60.0 {
                    break;
                }
                v.chip(id, v.mir(rc(x, y + 1.0, x + w, y + CHIPS_H - 1.0), r), Some(g), &label, a, accent);
                x += w + 6.0;
            }
            y += CHIPS_H + GAP;
        }
        // Paste a link.
        let input = self.input.clone();
        v.field(ID_FIELD, v.mir(rc(r.left, y, r.right - 84.0, y + FIELD_H), r), &input, &tr("Paste a video link"), a);
        v.chip(ID_GO, v.mir(rc(r.right - 78.0, y, r.right, y + FIELD_H), r), Some(PHONES), &tr("Listen"), a, !input.trim().is_empty());
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        let p = player();
        match id {
            ID_CLOSE => {
                if self.live() {
                    p.close();
                }
                self.show_chapters = false;
                self.close_panel(c);
            }
            ID_PLAY => p.toggle(),
            ID_BACK10 => p.skip(-10.0),
            ID_FWD10 => p.skip(10.0),
            ID_SPEED => p.set_speed(kinora_listen::next_speed(self.snap.speed)),
            ID_CHAPTERS => {
                self.show_chapters = !self.show_chapters;
                if self.show_chapters {
                    // Start the list at the playing chapter.
                    let cur = self.snap.chapter.unwrap_or(0);
                    self.scroll = cur.saturating_sub(1);
                }
                c.update();
            }
            ID_VOLUME => p.set_volume(if self.snap.volume > 0.001 { 0.0 } else { 0.8 }),
            ID_GO => self.go(c),
            ID_INSTALL => {
                let ffmpeg = self.snap.missing == "ffmpeg";
                let ok = if ffmpeg { kinora_listen::install_ffmpeg() } else { kinora_listen::install_ytdlp() };
                if !ok && !ffmpeg {
                    runtime::defer(|| {
                        util::open(kinora_listen::YTDLP_RELEASES, "", false);
                    });
                }
                c.toast(ToastReq::new("\u{E896}", tr("Listen in Kinora"), tr("When the installation has finished, press Try again."), 6000, false));
            }
            ID_RETRY => p.retry(),
            ID_PLAYLIST => p.queue_playlist(),
            ID_CONTINUE => {
                p.resume_last();
                self.open = false;
                c.blur_text();
                c.stick(false);
                c.update();
            }
            ID_NEXT => p.next(),
            ID_PREV => p.prev(),
            ID_PAGE => {
                let u = self.snap.page_url.clone();
                if kinora_listen::is_page_url(&u) {
                    runtime::defer(move || {
                        util::open(&u, "", false);
                    });
                }
            }
            id if id >= ID_ROW => p.chapter((id - ID_ROW) as usize),
            _ => {}
        }
        c.redraw();
    }
    fn on_slider(&mut self, c: &mut Ctl, id: i32, frac: f32, done: bool) {
        if id != ID_SEEK || self.snap.duration <= 0.0 {
            return;
        }
        if done {
            self.seek_preview = None;
            player().seek(frac as f64 * self.snap.duration);
            // Show the new place at once (the player confirms it).
            self.snap.position = frac as f64 * self.snap.duration;
            self.snap.at = util::now();
        } else {
            self.seek_preview = Some(frac);
        }
        c.redraw();
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, delta: f32) -> bool {
        if id == ID_VOLUME {
            let v = (self.snap.volume + delta * 0.05).clamp(0.0, 1.0);
            self.snap.volume = v;
            player().set_volume(v);
            c.redraw();
            return true;
        }
        if id >= ID_ROW && self.show_chapters {
            let n = self.snap.chapters.len();
            let rows = self.chapter_rows();
            let max = n.saturating_sub(rows);
            self.scroll = if delta > 0.0 { self.scroll.saturating_sub(1) } else { (self.scroll + 1).min(max) };
            c.redraw();
            return true;
        }
        false
    }
    fn on_compact_click(&mut self, _c: &mut Ctl) -> bool {
        false
    }
    fn on_char(&mut self, _c: &mut Ctl, ch: char) {
        if !ch.is_control() && self.input.chars().count() < MAX_INPUT {
            self.input.push(ch);
        }
    }
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {
        if vk == VK_RETURN.0 as u32 {
            self.go(c);
        } else if vk == VK_BACK.0 as u32 {
            if ctrl {
                self.input.clear();
            } else {
                self.input.pop();
            }
        } else if ctrl && vk == 'V' as u32 {
            if let Some(t) = clipboard_text(c.hwnd) {
                let t = one_line(&t);
                let room = MAX_INPUT.saturating_sub(self.input.chars().count());
                self.input.extend(t.chars().take(room));
            }
        }
        c.redraw();
    }
    fn on_escape(&mut self, c: &mut Ctl) -> bool {
        if self.open && !self.live() {
            self.close_panel(c);
            return true;
        }
        false
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown = shown;
        self.shown_exp = expanded;
        if !shown {
            self.seek_preview = None;
        }
        // Collapsed (clicked away): an empty panel closes, a typed link stays.
        if self.open && (!shown || !expanded) && !c.text_focused(Act::Listen, ID_FIELD) {
            self.open = false;
            c.stick(false);
            c.update();
        }
        self.schedule();
    }
}

/// Stop timers (the notch is going away).
impl Listen {
    pub fn stop(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(trim_num(1.0), "1");
        assert_eq!(trim_num(1.25), "1.25");
        assert_eq!(trim_num(0.75), "0.75");
        assert_eq!(trim_num(1.5), "1.5");
        assert_eq!(one_line(" https://x\r\n "), "https://x");
    }
}
