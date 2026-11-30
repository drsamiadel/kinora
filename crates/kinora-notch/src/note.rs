//! Quick note box: hotkey `notes.hotkey` (the `"notes.quick"` event) opens a multi-line field in
//! the notch. Type (Arabic / English), Enter = new line, Ctrl+Enter = save as a Markdown file
//! (`kinora_notes::save_new`), Esc = close (the draft stays for next time; "Discard" clears it).
//!
//! Editing: a caret and a selection. Click places the caret (Shift+click extends), double click
//! selects the word under the pointer (letters with their tashkeel / tatweel, digits; Arabic and
//! Latin punctuation split words), triple click the line; Left / Right / Home / End (Shift =
//! select, Ctrl = by word / whole text), Backspace / Delete (Ctrl = word), Ctrl+A / C / X / V.
//! Positions come from DirectWrite hit-testing of the very text that is drawn, so they follow
//! wrapping and right-to-left text.

use std::rc::Rc;

use kinora_shell_core::gfx::{self, Align, TextStyle};
use kinora_shell_core::runtime;
use kinora_shell_core::{i18n, services, tr, util};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HGLOBAL, HWND};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, VK_BACK, VK_DELETE, VK_END, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB,
};


use crate::view::*;

const CF_UNICODETEXT: u32 = 13;
const MAX: usize = 20_000;
const W: f32 = 470.0;
const BOX_H: f32 = 132.0;
const SIZE: f32 = 13.0;
const CARET: char = '\u{258F}';

const ID_FIELD: i32 = 1;
const ID_SAVE: i32 = 2;
const ID_DISCARD: i32 = 3;
const ID_FOLDER: i32 = 4;

#[derive(Default)]
pub struct Note {
    open: bool,
    text: String,
    /// Caret and selection anchor (byte offsets on char boundaries).
    caret: usize,
    anchor: usize,
    /// The text as last drawn (with the caret character) and where: for mouse hit-testing.
    drawn: String,
    drawn_rect: Option<Rect>,
    /// UTF-16 index of the drawn caret character.
    drawn_caret: Option<usize>,
    /// Last click (time in ms, x, y, count) to count double / triple clicks.
    last_click: (u64, f32, f32, u32),
}

/// Open the note box (hotkey / event).
pub fn open(c: &mut Ctl) {
    c.run(|n, c| n.acts.note.show(c));
}

// ---- text model ------------------------------------------------------------------------------

/// Part of a word: letters of any script with their marks (Arabic tashkeel, tatweel), digits,
/// `_`, ZWNJ / ZWJ. Arabic comma / semicolon / question mark / percent are punctuation.
pub(crate) fn is_word(c: char) -> bool {
    if matches!(c, '\u{060C}' | '\u{061B}' | '\u{061F}' | '\u{066A}'..='\u{066D}' | '\u{06D4}') {
        return false;
    }
    c.is_alphanumeric() || c == '_' || matches!(c as u32, 0x0300..=0x036F | 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF | 0x200C..=0x200D)
}

fn class(c: char) -> u8 {
    if is_word(c) {
        0
    } else if c.is_whitespace() {
        1
    } else {
        2
    }
}

/// The word (or run of spaces, or single punctuation mark) at the character starting at `i`;
/// never crosses a line break.
pub(crate) fn word_at(s: &str, i: usize) -> (usize, usize) {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    if chars.is_empty() {
        return (0, 0);
    }
    let mut k = chars.iter().rposition(|(p, _)| *p <= i.min(s.len())).unwrap_or(0);
    if chars[k].1 == '\n' {
        if k == 0 || chars[k - 1].1 == '\n' {
            return (chars[k].0, chars[k].0);
        }
        k -= 1;
    }
    let cls = class(chars[k].1);
    if cls == 2 {
        return (chars[k].0, chars[k].0 + chars[k].1.len_utf8());
    }
    let same = |c: char| c != '\n' && class(c) == cls;
    let mut a = k;
    while a > 0 && same(chars[a - 1].1) {
        a -= 1;
    }
    let mut b = k + 1;
    while b < chars.len() && same(chars[b].1) {
        b += 1;
    }
    (chars[a].0, chars.get(b).map(|x| x.0).unwrap_or(s.len()))
}

/// The line (between line breaks) containing byte `i`.
pub(crate) fn line_at(s: &str, i: usize) -> (usize, usize) {
    let i = i.min(s.len());
    let a = s[..i].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let b = s[i..].find('\n').map(|p| i + p).unwrap_or(s.len());
    (a, b)
}

fn prev_char(s: &str, i: usize) -> usize {
    s[..i].char_indices().next_back().map(|(p, _)| p).unwrap_or(0)
}

fn next_char(s: &str, i: usize) -> usize {
    s[i..].chars().next().map(|c| i + c.len_utf8()).unwrap_or(s.len())
}

fn prev_word(s: &str, i: usize) -> usize {
    let mut k = i;
    while k > 0 && !is_word(s[..k].chars().next_back().unwrap_or(' ')) {
        k = prev_char(s, k);
    }
    while k > 0 && is_word(s[..k].chars().next_back().unwrap_or(' ')) {
        k = prev_char(s, k);
    }
    k
}

fn next_word(s: &str, i: usize) -> usize {
    let mut k = i;
    while k < s.len() && !is_word(s[k..].chars().next().unwrap_or(' ')) {
        k = next_char(s, k);
    }
    while k < s.len() && is_word(s[k..].chars().next().unwrap_or(' ')) {
        k = next_char(s, k);
    }
    k
}

fn utf16_to_byte(s: &str, u: usize) -> usize {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= u {
            return i;
        }
        n += c.len_utf16();
    }
    s.len()
}

fn byte_to_utf16(s: &str, b: usize) -> usize {
    s[..b.min(s.len())].encode_utf16().count()
}

fn shift_down() -> bool {
    (unsafe { GetKeyState(VK_SHIFT.0 as i32) }) < 0
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// The DirectWrite layout of the note's text box (same format as `Canvas::text` with the box's
/// style), for hit-testing.
fn layout(s: &str, r: &Rect) -> Option<IDWriteTextLayout> {
    let dw = gfx::dwrite().ok()?;
    let locale = util::wide(&i18n::locale());
    let make = |fam: &str| unsafe {
        let fam = util::wide(fam);
        dw.CreateTextFormat(PCWSTR(fam.as_ptr()), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, SIZE, PCWSTR(locale.as_ptr()))
    };
    let f = make("Segoe UI Variable Text").or_else(|_| make("Segoe UI")).ok()?;
    unsafe {
        let _ = f.SetReadingDirection(if i18n::rtl() { DWRITE_READING_DIRECTION_RIGHT_TO_LEFT } else { DWRITE_READING_DIRECTION_LEFT_TO_RIGHT });
        let _ = f.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
        let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
        let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP);
    }
    let w: Vec<u16> = s.encode_utf16().collect();
    unsafe { dw.CreateTextLayout(&w, &f, (r.right - r.left).max(1.0), (r.bottom - r.top).max(1.0)) }.ok()
}

impl Note {
    fn show(&mut self, c: &mut Ctl) {
        self.open = true;
        self.caret = self.text.len();
        self.anchor = self.caret;
        c.select(Act::Note);
        c.stick(true);
        c.focus_text(Act::Note, ID_FIELD);
        c.update();
    }

    fn close(&mut self, c: &mut Ctl) {
        self.open = false;
        c.stick(false);
        c.blur_text();
        c.update();
    }

    fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.anchor = 0;
    }

    fn save(&mut self, c: &mut Ctl) {
        let text = self.text.trim().to_owned();
        if text.is_empty() {
            self.close(c);
            return;
        }
        match kinora_notes::save_new(&text) {
            Ok(p) => {
                self.clear();
                self.close(c);
                let name = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                let mut t = ToastReq::new("\u{E70B}", tr("Note saved"), name, 3500, false);
                t.click = Some(Rc::new(|| runtime::defer(|| services::open_tool("notes"))));
                c.toast(t);
            }
            Err(e) => {
                util::log(format!("notch: could not save the note ({e})"));
                c.toast(ToastReq::new("\u{E7BA}", tr("Could not save the note"), e.to_string(), 5000, true));
            }
        }
    }

    fn sel(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    /// Keep caret and anchor on char boundaries inside the text.
    fn fix(&mut self) {
        let fix = |s: &str, mut i: usize| {
            i = i.min(s.len());
            while !s.is_char_boundary(i) {
                i -= 1;
            }
            i
        };
        self.caret = fix(&self.text, self.caret);
        self.anchor = fix(&self.text, self.anchor);
    }

    /// Insert at the caret, replacing the selection (the note keeps at most `MAX` characters).
    fn insert(&mut self, s: &str) {
        self.fix();
        let (a, b) = self.sel();
        let room = MAX.saturating_sub(self.text.chars().count() - self.text[a..b].chars().count());
        let s: String = s.chars().take(room).collect();
        self.text.replace_range(a..b, &s);
        self.caret = a + s.len();
        self.anchor = self.caret;
    }

    fn place(&mut self, to: usize, extend: bool) {
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
    }

    fn paste(&mut self, hwnd: HWND) {
        let mut pasted = None;
        unsafe {
            if OpenClipboard(Some(hwnd)).is_err() {
                return;
            }
            if let Ok(h) = GetClipboardData(CF_UNICODETEXT) {
                let g = HGLOBAL(h.0);
                let p = GlobalLock(g) as *const u16;
                if !p.is_null() {
                    let s = util::from_pwstr(p).replace("\r\n", "\n").replace('\r', "\n");
                    let _ = GlobalUnlock(g);
                    pasted = Some(s.chars().filter(|c| *c == '\n' || !c.is_control()).collect::<String>());
                }
            }
            let _ = CloseClipboard();
        }
        if let Some(s) = pasted {
            self.insert(&s);
        }
    }

    /// (caret boundary, start of the character under the point) at a view position, from the
    /// last drawn layout.
    fn hit(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let r = self.drawn_rect?;
        let l = layout(&self.drawn, &r)?;
        let (mut trailing, mut inside) = (BOOL(0), BOOL(0));
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe { l.HitTestPoint(x - r.left, y - r.top, &mut trailing, &mut inside, &mut m) }.ok()?;
        let pos = m.textPosition as usize;
        // Positions in the drawn text → positions in the note (the caret character is not text).
        let to_text = |u: usize| match self.drawn_caret {
            Some(cu) if u > cu => u - 1,
            _ => u,
        };
        let ch = utf16_to_byte(&self.text, to_text(pos));
        let edge = if trailing.as_bool() { pos + m.length as usize } else { pos };
        let b = utf16_to_byte(&self.text, to_text(edge));
        Some((b, ch))
    }

    /// A click in the text box: count it (double / triple click) and place / select.
    fn click(&mut self, c: &mut Ctl, x: f32, y: f32) {
        let t = now_ms();
        let dbl = unsafe { GetDoubleClickTime() } as u64;
        let (lt, lx, ly, n) = self.last_click;
        let count = if t.saturating_sub(lt) <= dbl && (x - lx).abs() < 5.0 && (y - ly).abs() < 5.0 { (n % 3) + 1 } else { 1 };
        self.last_click = (t, x, y, count);
        let Some((b, ch)) = self.hit(x, y) else { return };
        match count {
            1 if shift_down() => self.caret = b,
            1 => self.place(b, false),
            2 => {
                let (a, e) = word_at(&self.text, ch);
                self.anchor = a;
                self.caret = e;
            }
            _ => {
                let (a, e) = line_at(&self.text, ch);
                self.anchor = a;
                self.caret = e;
            }
        }
        self.fix();
        c.redraw();
    }
}

impl Activity for Note {
    fn active(&self) -> bool {
        self.open
    }
    fn compact_width(&self) -> f32 {
        220.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        let ac = v.accent(a);
        v.icon("\u{E70B}", v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r), ac, 13.0);
        let first = self.text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        if first.is_empty() {
            v.label(&tr("Quick note"), v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), dim, 12.0);
        } else {
            v.label(first, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        (W, 24.0 + 22.0 + BOX_H + 8.0 + 30.0 + 22.0)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let ac = v.accent(a);
        v.icon("\u{E70B}", v.mir(rc(r.left, r.top, r.left + 18.0, r.top + 20.0), r), ac, 13.0);
        v.label_b(&tr("Quick note"), v.mir(rc(r.left + 24.0, r.top, r.left + 180.0, r.top + 20.0), r), fg, 13.0);
        v.label_ex(&tr("Ctrl+Enter to save · Esc to close"), v.mir(rc(r.left + 150.0, r.top, r.right, r.top + 20.0), r), faint, 10.5, false, Align::Trailing, false);
        let bx = rc(r.left, r.top + 26.0, r.right, r.top + 26.0 + BOX_H);
        v.region(ID_FIELD, bx, Hit::Text);
        let focused = v.focused(ID_FIELD);
        let bg = v.fill(a * if focused { 1.5 } else { 1.0 });
        v.fill_round(bx, 10.0, bg);
        if focused {
            v.stroke_round(bx, 10.0, ac, 1.5);
        }
        let inner = rc(bx.left + 12.0, bx.top + 8.0, bx.right - 12.0, bx.bottom - 8.0);
        let mut st = TextStyle::new(SIZE);
        st.wrap = true;
        st.vcenter = false;
        st.ellipsis = false;
        if self.text.is_empty() && !focused {
            v.c.text(&tr("Write anything… The first line becomes the title."), inner, faint, &st);
            self.drawn_rect = None;
        } else {
            self.fix();
            let (sa, sb) = self.sel();
            // Caret drawn as a character, so it follows wrapping and Arabic; hidden while a
            // selection is shown.
            let mut shown = self.text.clone();
            self.drawn_caret = None;
            if focused && sa == sb {
                shown.insert(self.caret, CARET);
                self.drawn_caret = Some(byte_to_utf16(&self.text, self.caret));
            }
            let (_, h) = gfx::measure(&shown, inner.right - inner.left, &st);
            // Keep the caret (or the end) in view: scroll so the caret line shows.
            let off = (h - (inner.bottom - inner.top)).max(0.0);
            let tr_ = rc(inner.left, inner.top - off, inner.right, inner.top - off + h.max(inner.bottom - inner.top) + 4.0);
            v.c.push_clip(inner);
            if focused && sa < sb {
                if let Some(l) = layout(&shown, &tr_) {
                    let (ua, ub) = (byte_to_utf16(&self.text, sa) as u32, byte_to_utf16(&self.text, sb) as u32);
                    let mut ms = vec![DWRITE_HIT_TEST_METRICS::default(); 64];
                    let mut n = 0u32;
                    if unsafe { l.HitTestTextRange(ua, ub - ua, 0.0, 0.0, Some(&mut ms), &mut n) }.is_ok() {
                        let hl = ac.with_alpha(0.38 * a);
                        for m in ms.iter().take(n as usize) {
                            let w = m.width.max(3.0);
                            v.fill_round(rc(tr_.left + m.left, tr_.top + m.top, tr_.left + m.left + w, tr_.top + m.top + m.height), 2.0, hl);
                        }
                    }
                }
            }
            v.c.text(&shown, tr_, fg, &st);
            v.c.pop_clip();
            self.drawn = shown;
            self.drawn_rect = Some(tr_);
        }
        let y = r.bottom - 30.0;
        let sw = text_width(&tr("Save"), 12.0, false) + 44.0;
        v.chip(ID_SAVE, v.mir(rc(r.right - sw, y, r.right, y + 28.0), r), Some("\u{E74E}"), &tr("Save"), a, true);
        let dw = text_width(&tr("Discard"), 12.0, false) + 44.0;
        v.chip(ID_DISCARD, v.mir(rc(r.right - sw - 8.0 - dw, y, r.right - sw - 8.0, y + 28.0), r), Some("\u{E74D}"), &tr("Discard"), a, false);
        let fw = text_width(&tr("All notes"), 12.0, false) + 44.0;
        v.chip(ID_FOLDER, v.mir(rc(r.left, y, r.left + fw, y + 28.0), r), Some("\u{E8B7}"), &tr("All notes"), a, false);
        let n = self.text.chars().count();
        if n > 0 {
            v.label(&n.to_string(), v.mir(rc(r.left + fw + 10.0, y, r.left + fw + 80.0, y + 28.0), r), dim, 10.5);
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_SAVE => self.save(c),
            ID_DISCARD => {
                self.clear();
                self.close(c);
            }
            ID_FOLDER => {
                self.close(c);
                runtime::defer(|| services::open_tool("notes"));
            }
            _ => {}
        }
    }
    fn on_text_click(&mut self, c: &mut Ctl, id: i32, x: f32, y: f32) {
        if id == ID_FIELD {
            self.click(c, x, y);
        }
    }
    fn on_char(&mut self, c: &mut Ctl, ch: char) {
        let mut b = [0u8; 4];
        self.insert(ch.encode_utf8(&mut b));
        c.redraw();
    }
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {
        self.fix();
        let shift = shift_down();
        let (sa, sb) = self.sel();
        // Left / Right follow the text direction.
        let rtl_text = self.text.chars().find(|c| c.is_alphabetic()).is_some_and(|c| matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC));
        let k = |v: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY| v.0 as u32;
        if vk == k(VK_RETURN) {
            if ctrl {
                self.save(c);
            } else {
                self.insert("\n");
            }
        } else if vk == k(VK_TAB) {
            self.insert("    ");
        } else if vk == k(VK_BACK) {
            if sa == sb && self.caret > 0 {
                self.anchor = if ctrl { prev_word(&self.text, self.caret) } else { prev_char(&self.text, self.caret) };
            }
            self.insert("");
        } else if vk == k(VK_DELETE) {
            if sa == sb && self.caret < self.text.len() {
                self.anchor = if ctrl { next_word(&self.text, self.caret) } else { next_char(&self.text, self.caret) };
            }
            self.insert("");
        } else if vk == k(VK_LEFT) || vk == k(VK_RIGHT) {
            let back = (vk == k(VK_LEFT)) != rtl_text;
            let to = if sa != sb && !shift {
                if back {
                    sa
                } else {
                    sb
                }
            } else if back {
                if ctrl {
                    prev_word(&self.text, self.caret)
                } else {
                    prev_char(&self.text, self.caret)
                }
            } else if ctrl {
                next_word(&self.text, self.caret)
            } else {
                next_char(&self.text, self.caret)
            };
            self.place(to, shift);
        } else if vk == k(VK_HOME) {
            let to = if ctrl { 0 } else { line_at(&self.text, self.caret).0 };
            self.place(to, shift);
        } else if vk == k(VK_END) {
            let to = if ctrl { self.text.len() } else { line_at(&self.text, self.caret).1 };
            self.place(to, shift);
        } else if ctrl && vk == 'A' as u32 {
            self.anchor = 0;
            self.caret = self.text.len();
        } else if ctrl && (vk == 'C' as u32 || vk == 'X' as u32) {
            if sa < sb {
                crate::export::set_clipboard(&self.text[sa..sb]);
                if vk == 'X' as u32 {
                    self.insert("");
                }
            }
        } else if ctrl && vk == 'V' as u32 {
            self.paste(c.hwnd);
        }
    }
    fn on_escape(&mut self, c: &mut Ctl) -> bool {
        self.close(c);
        true
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        // Collapsed (clicked away): the box closes, the draft stays.
        if self.open && (!shown || !expanded) && !c.text_focused(Act::Note, ID_FIELD) {
            self.open = false;
            c.update();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_lines_and_moves() {
        let s = "مَرْحَبًا، كيـف الحال؟\nhello world";
        let at = |x: &str| s.find(x).unwrap();
        let w = word_at(s, at("رْ"));
        assert_eq!(&s[w.0..w.1], "مَرْحَبًا");
        let w = word_at(s, at("يـ"));
        assert_eq!(&s[w.0..w.1], "كيـف");
        let w = word_at(s, at("؟"));
        assert_eq!(&s[w.0..w.1], "؟");
        let w = word_at(s, at("world") + 2);
        assert_eq!(&s[w.0..w.1], "world");
        let l = line_at(s, at("hello"));
        assert_eq!(&s[l.0..l.1], "hello world");
        assert_eq!(prev_word("one two", 7), 4);
        assert_eq!(next_word("one two", 0), 3);
        assert_eq!(utf16_to_byte("😀ab", 2), 4);
        assert_eq!(byte_to_utf16("😀ab", 5), 3);
    }

    #[test]
    fn insert_replaces_selection() {
        let mut n = Note { text: "hello world".into(), ..Default::default() };
        n.anchor = 6;
        n.caret = 11;
        n.insert("there");
        assert_eq!(n.text, "hello there");
        assert_eq!(n.caret, 11);
    }
}
