//! Editing model of the reader's text fields (notes, tags, search, questions): a logical string
//! with a caret and an optional selection (byte offsets on grapheme boundaries), plus the IME
//! composition range. All movement is logical and by grapheme cluster, so emoji, combining marks
//! and Arabic tashkeel move as one unit. UTF-16 conversions serve the platform input handler.
//!
//! The view (`app/src/pdf/input.rs`) maps keys to these operations and draws the result.

use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Buffer {
    text: String,
    /// Caret (byte offset). The selection is `anchor..caret` (either order).
    caret: usize,
    anchor: usize,
    /// IME composition (byte range).
    marked: Option<Range<usize>>,
    multiline: bool,
}

/// Part of a word: letters (any script, with their combining marks — Arabic tashkeel, tatweel,
/// ZWNJ / ZWJ inside Persian words), digits (incl. Arabic-Indic) and `_`. Arabic punctuation
/// (، ؛ ؟ ٪ …) is not.
pub fn is_word_char(g: &str) -> bool {
    g.chars().any(|c| {
        if matches!(c, '\u{060C}' | '\u{061B}' | '\u{061F}' | '\u{066A}'..='\u{066D}' | '\u{06D4}') {
            return false;
        }
        c.is_alphanumeric()
            || c == '_'
            || matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF | 0x200C..=0x200D)
    })
}

/// Class of a grapheme for double-click selection: word, white space, other.
fn class_of(g: &str) -> u8 {
    if is_word_char(g) {
        0
    } else if g.chars().all(char::is_whitespace) {
        1
    } else {
        2
    }
}

impl Buffer {
    pub fn new(multiline: bool) -> Buffer {
        Buffer { multiline, ..Default::default() }
    }

    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn caret(&self) -> usize {
        self.caret
    }
    pub fn multiline(&self) -> bool {
        self.multiline
    }
    pub fn marked(&self) -> Option<Range<usize>> {
        self.marked.clone()
    }

    /// Replace everything; the caret goes to the end.
    pub fn set_text(&mut self, text: &str) {
        self.text = self.clean(text);
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.marked = None;
    }

    /// Selected byte range (empty at the caret).
    pub fn selection(&self) -> Range<usize> {
        self.anchor.min(self.caret)..self.anchor.max(self.caret)
    }
    pub fn has_selection(&self) -> bool {
        self.anchor != self.caret
    }
    pub fn selected_text(&self) -> &str {
        &self.text[self.selection()]
    }

    /// Keep only what the field accepts: no control characters (newlines in multi-line fields,
    /// spaces instead of newlines / tabs in single-line ones).
    fn clean(&self, s: &str) -> String {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        s.chars()
            .filter_map(|c| match c {
                '\n' if self.multiline => Some('\n'),
                '\n' | '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .collect()
    }

    /// Insert (replacing the selection). Returns false when nothing changed.
    pub fn insert(&mut self, s: &str) -> bool {
        let s = self.clean(s);
        if s.is_empty() && !self.has_selection() {
            return false;
        }
        let r = self.selection();
        self.text.replace_range(r.clone(), &s);
        self.caret = r.start + s.len();
        self.anchor = self.caret;
        self.marked = None;
        true
    }

    fn prev_boundary(&self, i: usize) -> usize {
        self.text[..i].grapheme_indices(true).next_back().map(|(p, _)| p).unwrap_or(0)
    }
    fn next_boundary(&self, i: usize) -> usize {
        self.text[i..].graphemes(true).next().map(|g| i + g.len()).unwrap_or(self.text.len())
    }
    fn prev_word(&self, i: usize) -> usize {
        let gs: Vec<(usize, &str)> = self.text[..i].grapheme_indices(true).collect();
        let mut k = gs.len();
        while k > 0 && !is_word_char(gs[k - 1].1) {
            k -= 1;
        }
        while k > 0 && is_word_char(gs[k - 1].1) {
            k -= 1;
        }
        gs.get(k).map(|g| g.0).unwrap_or(if k == 0 { 0 } else { i })
    }
    fn next_word(&self, i: usize) -> usize {
        let mut pos = i;
        let mut seen_word = false;
        for (p, g) in self.text[i..].grapheme_indices(true) {
            let w = is_word_char(g);
            if seen_word && !w {
                return i + p;
            }
            seen_word |= w;
            pos = i + p + g.len();
        }
        pos
    }
    fn line_start(&self, i: usize) -> usize {
        self.text[..i].rfind('\n').map(|p| p + 1).unwrap_or(0)
    }
    fn line_end(&self, i: usize) -> usize {
        self.text[i..].find('\n').map(|p| i + p).unwrap_or(self.text.len())
    }

    fn place(&mut self, to: usize, extend: bool) {
        self.caret = to;
        if !extend {
            self.anchor = to;
        }
        self.marked = None;
    }

    /// One grapheme (or word) back. Without `extend`, a selection collapses to its start.
    pub fn left(&mut self, extend: bool, word: bool) {
        if self.has_selection() && !extend {
            let s = self.selection().start;
            return self.place(s, false);
        }
        let to = if word { self.prev_word(self.caret) } else { self.prev_boundary(self.caret) };
        self.place(to, extend);
    }
    pub fn right(&mut self, extend: bool, word: bool) {
        if self.has_selection() && !extend {
            let e = self.selection().end;
            return self.place(e, false);
        }
        let to = if word { self.next_word(self.caret) } else { self.next_boundary(self.caret) };
        self.place(to, extend);
    }
    /// Start of the line (or of the text with `doc`).
    pub fn home(&mut self, extend: bool, doc: bool) {
        let to = if doc { 0 } else { self.line_start(self.caret) };
        self.place(to, extend);
    }
    pub fn end(&mut self, extend: bool, doc: bool) {
        let to = if doc { self.text.len() } else { self.line_end(self.caret) };
        self.place(to, extend);
    }
    /// Previous / next line at the same grapheme column (multi-line fields).
    pub fn vertical(&mut self, down: bool, extend: bool) {
        let ls = self.line_start(self.caret);
        let col = self.text[ls..self.caret].graphemes(true).count();
        let target_start = if down {
            let le = self.line_end(self.caret);
            if le >= self.text.len() {
                return self.place(self.text.len(), extend);
            }
            le + 1
        } else {
            if ls == 0 {
                return self.place(0, extend);
            }
            self.line_start(ls - 1)
        };
        let te = self.line_end(target_start);
        let to = self.text[target_start..te].grapheme_indices(true).nth(col).map(|(p, _)| target_start + p).unwrap_or(te);
        self.place(to, extend);
    }
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
        self.marked = None;
    }

    /// Select `anchor..caret` (either order; byte offsets, snapped to grapheme boundaries).
    pub fn select_range(&mut self, anchor: usize, caret: usize) {
        self.anchor = self.snap(anchor);
        self.caret = self.snap(caret);
        self.marked = None;
    }

    /// The grapheme boundary at or before `i`.
    fn snap(&self, i: usize) -> usize {
        let i = i.min(self.text.len());
        if i == self.text.len() {
            return i;
        }
        let mut last = 0;
        for (p, _) in self.text.grapheme_indices(true) {
            if p > i {
                break;
            }
            last = p;
        }
        last
    }

    /// The word around the grapheme that starts at (or contains) byte `i` — double click. Letters
    /// with their marks, digits and `_` form words (Arabic included); a run of spaces or of
    /// punctuation is selected as one piece. Never crosses a line break.
    pub fn word_at(&self, i: usize) -> Range<usize> {
        if self.text.is_empty() {
            return 0..0;
        }
        let gs: Vec<(usize, &str)> = self.text.grapheme_indices(true).collect();
        let i = i.min(self.text.len());
        let mut k = gs.iter().rposition(|(p, _)| *p <= i).unwrap_or(0);
        if gs[k].1 == "\n" || gs[k].1 == "\r\n" {
            // on a line end: the word before it, if any
            if k == 0 || gs[k - 1].1 == "\n" {
                return gs[k].0..gs[k].0;
            }
            k -= 1;
        }
        let cls = class_of(gs[k].1);
        let same = |g: &str| g != "\n" && g != "\r\n" && class_of(g) == cls;
        let mut a = k;
        while a > 0 && same(gs[a - 1].1) {
            a -= 1;
        }
        let mut b = k + 1;
        while b < gs.len() && same(gs[b].1) {
            b += 1;
        }
        // A lone punctuation mark between words: just that mark.
        if cls == 2 && b - a > 1 && gs[a..b].iter().any(|(_, g)| *g != gs[k].1) {
            return gs[k].0..gs[k].0 + gs[k].1.len();
        }
        gs[a].0..gs.get(b).map(|g| g.0).unwrap_or(self.text.len())
    }

    /// The line (paragraph, between line breaks) containing byte `i` — triple click. A
    /// single-line buffer is one line.
    pub fn line_at(&self, i: usize) -> Range<usize> {
        let i = i.min(self.text.len());
        self.line_start(i)..self.line_end(i)
    }

    /// Delete the selection, or the grapheme / word before the caret.
    pub fn backspace(&mut self, word: bool) -> bool {
        if !self.has_selection() {
            if self.caret == 0 {
                return false;
            }
            self.anchor = if word { self.prev_word(self.caret) } else { self.prev_boundary(self.caret) };
        }
        self.insert("")
    }
    /// Delete the selection, or the grapheme / word after the caret.
    pub fn delete(&mut self, word: bool) -> bool {
        if !self.has_selection() {
            if self.caret >= self.text.len() {
                return false;
            }
            self.anchor = if word { self.next_word(self.caret) } else { self.next_boundary(self.caret) };
        }
        self.insert("")
    }
    /// Remove and return the selection.
    pub fn cut(&mut self) -> Option<String> {
        if !self.has_selection() {
            return None;
        }
        let s = self.selected_text().to_owned();
        self.insert("");
        Some(s)
    }

    // ---- IME / platform input handler (UTF-16 offsets) ----

    pub fn utf16_to_byte(&self, u: usize) -> usize {
        let mut n = 0;
        for (i, c) in self.text.char_indices() {
            if n >= u {
                return i;
            }
            n += c.len_utf16();
        }
        self.text.len()
    }
    pub fn byte_to_utf16(&self, b: usize) -> usize {
        let mut b = b.min(self.text.len());
        while !self.text.is_char_boundary(b) {
            b -= 1;
        }
        self.text[..b].encode_utf16().count()
    }
    pub fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.byte_to_utf16(r.start)..self.byte_to_utf16(r.end)
    }
    /// Byte range for a platform range; `None` = the composition, else the selection.
    pub fn resolve(&self, r: Option<Range<usize>>) -> Range<usize> {
        match r.map(|r| self.utf16_to_byte(r.start)..self.utf16_to_byte(r.end)).or_else(|| self.marked.clone()) {
            Some(r) if r.start <= r.end && r.end <= self.text.len() => r,
            _ => self.selection(),
        }
    }
    /// Commit text from the platform (typed characters, finished IME composition).
    pub fn replace(&mut self, r: Option<Range<usize>>, s: &str) -> bool {
        let r = self.resolve(r);
        self.anchor = r.start;
        self.caret = r.end;
        let changed = self.insert(s);
        self.marked = None;
        changed || !r.is_empty()
    }
    /// IME composition in progress: replace and mark.
    pub fn replace_and_mark(&mut self, r: Option<Range<usize>>, s: &str) {
        let r = self.resolve(r);
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        self.text.replace_range(r.clone(), &s);
        self.caret = r.start + s.len();
        self.anchor = self.caret;
        self.marked = (!s.is_empty()).then(|| r.start..r.start + s.len());
    }
    pub fn unmark(&mut self) {
        self.marked = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buf(s: &str, multiline: bool) -> Buffer {
        let mut b = Buffer::new(multiline);
        b.set_text(s);
        b
    }

    #[test]
    fn insert_delete_and_caret() {
        let mut b = buf("hello", false);
        b.left(false, false);
        b.insert("X");
        assert_eq!(b.text(), "hellXo");
        b.backspace(false);
        assert_eq!(b.text(), "hello");
        b.delete(false);
        assert_eq!(b.text(), "hell");
        b.home(false, false);
        b.delete(false);
        assert_eq!(b.text(), "ell");
        assert!(!b.backspace(false));
        b.end(false, false);
        assert_eq!(b.caret(), 3);
    }

    #[test]
    fn arabic_and_emoji_graphemes() {
        // "مَرحبا" with a fatha (combining mark) and a family emoji (ZWJ sequence).
        let mut b = buf("مَرحبا 👨‍👩‍👧", false);
        b.backspace(false);
        assert_eq!(b.text(), "مَرحبا ", "the whole emoji goes at once");
        b.home(false, false);
        b.right(false, false);
        assert_eq!(&b.text()[..b.caret()], "مَ", "letter + fatha is one step");
        b.right(true, false);
        assert_eq!(b.selected_text(), "ر");
        b.insert("ل");
        assert_eq!(b.text(), "مَلحبا ");
        b.select_all();
        assert_eq!(b.cut().as_deref(), Some("مَلحبا "));
        assert_eq!(b.text(), "");
    }

    #[test]
    fn selection_with_shift_and_words() {
        let mut b = buf("one two three", false);
        b.left(true, true);
        assert_eq!(b.selected_text(), "three");
        b.left(true, true);
        assert_eq!(b.selected_text(), "two three");
        b.left(false, false);
        assert_eq!(b.caret(), 4, "collapses to the selection start");
        b.right(false, true);
        assert_eq!(b.caret(), 7);
        b.backspace(true);
        assert_eq!(b.text(), "one  three");
        b.delete(true);
        assert_eq!(b.text(), "one ");
    }

    #[test]
    fn multiline_lines_and_cleaning() {
        let mut b = buf("ab\ncdef\ng", true);
        b.home(false, true);
        b.right(false, false);
        b.vertical(true, false);
        assert_eq!(b.caret(), 4); // "c|def"
        b.end(false, false);
        b.vertical(true, true);
        assert_eq!(b.selected_text(), "\ng");
        b.insert("\r\nx");
        assert_eq!(b.text(), "ab\ncdef\nx");
        let mut s = buf("", false);
        s.insert("a\nb\tc\u{7}");
        assert_eq!(s.text(), "a b c");
    }

    #[test]
    fn word_and_line_selection() {
        let b = buf("hello, world_2 42", false);
        assert_eq!(&b.text()[b.word_at(1)], "hello");
        assert_eq!(&b.text()[b.word_at(5)], ",");
        assert_eq!(&b.text()[b.word_at(6)], " ");
        assert_eq!(&b.text()[b.word_at(9)], "world_2");
        assert_eq!(&b.text()[b.word_at(b.text().len())], "42", "past the end: the last word");
        // Arabic with tashkeel and tatweel stays one word; Arabic comma and question mark split.
        let b = buf("مَرْحَبًا، كيـف الحال؟", false);
        let at = |s: &str| b.text().find(s).unwrap();
        assert_eq!(&b.text()[b.word_at(at("رْ"))], "مَرْحَبًا");
        assert_eq!(&b.text()[b.word_at(at("يـ"))], "كيـف");
        assert_eq!(&b.text()[b.word_at(at("الحال"))], "الحال");
        assert_eq!(&b.text()[b.word_at(at("؟"))], "؟");
        // Lines.
        let mut m = buf("one two\nthree four\n\nfive", true);
        let r = m.line_at(10);
        assert_eq!(&m.text()[r.clone()], "three four");
        assert_eq!(&m.text()[m.word_at(7)], "two", "on a line end: the word before it");
        assert_eq!(m.word_at(19), 19..19, "empty line");
        m.select_range(r.end, r.start);
        assert_eq!(m.selected_text(), "three four");
        assert_eq!(m.caret(), r.start);
        let s = buf("single line", false);
        assert_eq!(s.line_at(3), 0..11);
    }

    #[test]
    fn ime_composition_and_utf16() {
        let mut b = buf("😀ab", false);
        assert_eq!(b.byte_to_utf16(4), 2);
        assert_eq!(b.utf16_to_byte(3), 5);
        b.replace_and_mark(None, "سل");
        assert_eq!(b.marked(), Some(6..10));
        b.replace_and_mark(None, "سلا");
        assert_eq!(b.text(), "😀abسلا");
        b.replace(None, "سلام");
        assert_eq!(b.text(), "😀abسلام");
        assert!(b.marked().is_none());
        assert_eq!(b.caret(), b.text().len());
        // Platform replacing an explicit UTF-16 range (the emoji).
        b.replace(Some(0..2), "x");
        assert_eq!(b.text(), "xabسلام");
    }
}
