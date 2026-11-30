//! Positioned page text: lines in reading (logical) order, word / line boundaries, selection
//! rectangles, search with Arabic-aware folding.
//!
//! The extractor ([`crate::extract`]) hands over the glyphs of a page in content-stream order with
//! their normalized boxes. [`PageText::build`] then
//! 1. groups them into lines (same baseline band, no big horizontal jump),
//! 2. drops duplicated glyphs (fake-bold PDFs draw text twice),
//! 3. sorts each line visually (left → right) and converts it to **logical order**: right-to-left
//!    lines (more Arabic/Hebrew than Latin) are reversed and their Latin/digit runs flipped back;
//!    in left-to-right lines only the RTL runs are reversed. This fixes PDFs whose extracted
//!    Arabic comes out reversed (glyphs drawn in visual order),
//! 4. turns Arabic presentation forms (U+FB50–U+FEFC, e.g. the lam-alef ligature) back into
//!    plain letters,
//! 5. inserts synthetic spaces where glyphs are far apart and a newline at the end of each line.

use crate::geom::NRect;
use unicode_normalization::UnicodeNormalization;

/// One glyph (or synthetic space / newline) with its byte range in [`PageText::text`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glyph {
    pub start: u32,
    pub end: u32,
    pub rect: NRect,
    pub line: u32,
    /// Inserted by the builder (space between words, newline at line end).
    pub synthetic: bool,
}

/// Raw glyph from the extractor.
#[derive(Clone, Debug)]
pub struct RawGlyph {
    pub text: String,
    pub rect: NRect,
}

#[derive(Clone, Debug, Default)]
pub struct PageText {
    pub text: String,
    pub glyphs: Vec<Glyph>,
    /// Glyph index ranges of the lines (newline glyph included).
    pub lines: Vec<(u32, u32)>,
    /// Line is right-to-left.
    pub line_rtl: Vec<bool>,
}

pub fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC)
}

fn is_ltr_strong(c: char) -> bool {
    c.is_alphanumeric() && !is_rtl_char(c)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    Rtl,
    Ltr,
    Neutral,
}

pub fn dir_of(s: &str) -> Dir {
    let mut r = 0;
    let mut l = 0;
    for c in s.chars() {
        if is_rtl_char(c) {
            r += 1;
        } else if is_ltr_strong(c) {
            l += 1;
        }
    }
    if r > 0 && r >= l {
        Dir::Rtl
    } else if l > 0 {
        Dir::Ltr
    } else {
        Dir::Neutral
    }
}

/// Logical order of items given in visual (left → right) order. `base_rtl`: paragraph direction.
/// Runs of the opposite direction (with the neutrals *between* their strong items) keep their
/// internal order; the rest follows the base direction.
pub fn visual_to_logical(dirs: &[Dir], base_rtl: bool) -> Vec<usize> {
    let n = dirs.len();
    let mut order: Vec<usize> = if base_rtl { (0..n).rev().collect() } else { (0..n).collect() };
    let opposite = if base_rtl { Dir::Ltr } else { Dir::Rtl };
    // In `order` (base-direction sequence), find maximal runs that start and end with an
    // opposite-direction item and contain no base-direction item; reverse them.
    let base = if base_rtl { Dir::Rtl } else { Dir::Ltr };
    let mut i = 0;
    while i < n {
        if dirs[order[i]] != opposite {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut last_strong = i;
        while j + 1 < n && dirs[order[j + 1]] != base {
            j += 1;
            if dirs[order[j]] == opposite {
                last_strong = j;
            }
        }
        order[i..=last_strong].reverse();
        i = last_strong + 1;
    }
    order
}

/// Arabic presentation forms → base letters (NFKC on those code points only).
pub fn normalize_glyph_text(s: &str) -> String {
    if !s.chars().any(|c| matches!(c as u32, 0xFB50..=0xFDFF | 0xFE70..=0xFEFC)) {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        if matches!(c as u32, 0xFB50..=0xFDFF | 0xFE70..=0xFEFC) {
            out.extend(std::iter::once(c).nfkc());
        } else {
            out.push(c);
        }
    }
    out
}

fn overlap_ratio(a: &NRect, b: &NRect) -> f32 {
    let w = (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0);
    let h = (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0);
    let inter = w * h;
    let area = (a.w() * a.h()).max(b.w() * b.h()).max(1e-9);
    inter / area
}

impl PageText {
    /// Build from glyphs in content-stream order (see the module docs).
    pub fn build(raw: Vec<RawGlyph>) -> PageText {
        // 1. Clean.
        let raw: Vec<RawGlyph> = raw
            .into_iter()
            .filter_map(|g| {
                let t: String = g.text.chars().filter(|c| !c.is_control() || *c == ' ').collect();
                if t.is_empty() || g.rect.h() <= 0.0 {
                    return None;
                }
                Some(RawGlyph { text: normalize_glyph_text(&t), rect: g.rect })
            })
            .collect();
        // 2. Group into lines: first into baseline bands (content-stream order, a new band when
        //    the baseline changes), then split each band where the *visual* gap between
        //    neighbouring glyphs is a column jump.
        //
        //    The horizontal test must not compare a glyph with the previous glyph of the
        //    stream: right-to-left lines are usually written right → left, but an embedded
        //    number or date ("الكادر: 1/1/0001") is written left → right, so its first glyph
        //    lies a whole run-width to the left of the previous one (the colon). Measured that
        //    way the jump looked like a new column, the date became a line of its own and a
        //    selection of the visual line copied only "…:\n1".
        let mut bands: Vec<Vec<(usize, RawGlyph)>> = Vec::new();
        for (si, g) in raw.into_iter().enumerate() {
            let start_new = match bands.last().and_then(|l| l.last()) {
                None => true,
                Some((_, p)) => {
                    let h = p.rect.h().max(g.rect.h()).max(1e-6);
                    (p.rect.cy() - g.rect.cy()).abs() > 0.5 * h
                }
            };
            if start_new {
                bands.push(Vec::new());
            }
            let band = bands.last_mut().unwrap();
            // Drop duplicates (same text drawn again on top).
            if band.iter().rev().take(4).any(|(_, p)| p.text == g.text && overlap_ratio(&p.rect, &g.rect) > 0.7) {
                continue;
            }
            band.push((si, g));
        }
        let mut segments: Vec<(usize, Vec<RawGlyph>)> = Vec::new();
        let mut flush = |cur: &mut Vec<(usize, RawGlyph)>| {
            if !cur.is_empty() {
                let first = cur.iter().map(|(i, _)| *i).min().unwrap_or(0);
                segments.push((first, std::mem::take(cur).into_iter().map(|(_, g)| g).collect()));
            }
        };
        for mut band in bands {
            band.sort_by(|a, b| a.1.rect.cx().total_cmp(&b.1.rect.cx()));
            let mut cur: Vec<(usize, RawGlyph)> = Vec::new();
            let mut right_edge = f32::MIN;
            for (si, g) in band {
                if let Some((_, p)) = cur.last() {
                    let h = p.rect.h().max(g.rect.h()).max(1e-6);
                    // Column jump: a gap that is large compared to the text height (height is
                    // in page-height units, x in page-width units; pages are roughly portrait,
                    // so the factor is generous).
                    if g.rect.x0 - right_edge > 6.0 * h {
                        flush(&mut cur);
                        right_edge = f32::MIN;
                    }
                }
                right_edge = right_edge.max(g.rect.x1);
                cur.push((si, g));
            }
            flush(&mut cur);
        }
        // Lines keep the content-stream order of their first glyph.
        segments.sort_by_key(|(first, _)| *first);
        let mut lines: Vec<Vec<RawGlyph>> = segments.into_iter().map(|(_, l)| l).collect();
        lines.retain(|l| !l.is_empty() && l.iter().any(|g| !g.text.trim().is_empty()));

        let mut pt = PageText::default();
        for (li, mut line) in lines.into_iter().enumerate() {
            // 3. Visual order, then logical order.
            line.sort_by(|a, b| a.rect.cx().total_cmp(&b.rect.cx()));
            let dirs: Vec<Dir> = line.iter().map(|g| dir_of(&g.text)).collect();
            let rtl_n = dirs.iter().filter(|d| **d == Dir::Rtl).count();
            // Digits are weak: only letters decide the paragraph direction.
            let ltr_n = line.iter().filter(|g| g.text.chars().any(|c| c.is_alphabetic() && !is_rtl_char(c))).count();
            let base_rtl = rtl_n > 0 && rtl_n >= ltr_n;
            let order = visual_to_logical(&dirs, base_rtl);
            let line_start = pt.glyphs.len() as u32;
            let mut prev: Option<NRect> = None;
            let mut prev_space = true;
            for &i in &order {
                let g = &line[i];
                let is_space = g.text.trim().is_empty();
                if let Some(p) = prev {
                    let h = p.h().max(g.rect.h());
                    let gap = (g.rect.x0 - p.x1).max(p.x0 - g.rect.x1);
                    if !is_space && !prev_space && gap > 0.12 * h * page_aspect_hint() {
                        // Synthetic space spanning the gap.
                        let (x0, x1) = if g.rect.x0 >= p.x1 { (p.x1, g.rect.x0) } else { (g.rect.x1, p.x0) };
                        let r = NRect::new(x0, p.y0.min(g.rect.y0), x1, p.y1.max(g.rect.y1));
                        pt.push(" ", r, li as u32, true);
                    }
                }
                if is_space {
                    if !prev_space {
                        pt.push(" ", g.rect, li as u32, false);
                    }
                } else {
                    pt.push(&g.text, g.rect, li as u32, false);
                }
                prev_space = is_space;
                prev = Some(g.rect);
            }
            // Newline glyph: zero-width at the logical end of the line.
            if let Some(last) = pt.glyphs.last().copied() {
                let r = last.rect;
                let x = if base_rtl { r.x0 } else { r.x1 };
                pt.push("\n", NRect::new(x, r.y0, x, r.y1), li as u32, true);
            }
            pt.lines.push((line_start, pt.glyphs.len() as u32));
            pt.line_rtl.push(base_rtl);
        }
        pt
    }

    fn push(&mut self, s: &str, rect: NRect, line: u32, synthetic: bool) {
        let start = self.text.len() as u32;
        self.text.push_str(s);
        self.glyphs.push(Glyph { start, end: self.text.len() as u32, rect, line, synthetic });
    }

    pub fn is_empty(&self) -> bool {
        self.glyphs.is_empty()
    }

    /// Selection focus on the glyph that is visually at the *end* side of its line (leftmost
    /// in a right-to-left line, rightmost in a left-to-right one): the logical end of the line
    /// instead. In a mixed line the visually last glyph can be logically in the middle of the
    /// line's last run (the first digit of "1/1/0001" at the left end of an Arabic line), so a
    /// drag across the whole visual line would otherwise stop inside that run.
    pub fn snap_line_end(&self, i: usize) -> usize {
        let Some(g) = self.glyphs.get(i) else { return i };
        let li = g.line as usize;
        let (Some(&(a, b)), Some(&rtl)) = (self.lines.get(li), self.line_rtl.get(li)) else { return i };
        let (a, b) = (a as usize, b as usize);
        // Last glyph before the line's newline.
        let last = (a..b).rev().find(|&k| !(self.glyphs[k].synthetic && self.slice(k, k) == "\n")).unwrap_or(i);
        let extreme = (a..=last).filter(|&k| !self.glyphs[k].synthetic).min_by(|&x, &y| {
            let (cx, cy) = (self.glyphs[x].rect.cx(), self.glyphs[y].rect.cx());
            if rtl {
                cx.total_cmp(&cy)
            } else {
                cy.total_cmp(&cx)
            }
        });
        if extreme == Some(i) {
            last
        } else {
            i
        }
    }

    /// Text of glyphs `a..=b` (inclusive, any order).
    pub fn slice(&self, a: usize, b: usize) -> &str {
        if self.glyphs.is_empty() {
            return "";
        }
        let (a, b) = (a.min(b).min(self.glyphs.len() - 1), a.max(b).min(self.glyphs.len() - 1));
        &self.text[self.glyphs[a].start as usize..self.glyphs[b].end as usize]
    }

    /// Glyph nearest to a normalized point (prefers the glyph that contains it, then the nearest
    /// one on the same line band).
    pub fn nearest(&self, x: f32, y: f32) -> Option<usize> {
        let mut best: Option<(f32, usize)> = None;
        for (i, g) in self.glyphs.iter().enumerate() {
            if g.synthetic && self.text.as_bytes()[g.start as usize] == b'\n' {
                continue;
            }
            // Vertical distance counts more (pick the right line first).
            let r = g.rect;
            let dx = (r.x0 - x).max(0.0).max(x - r.x1);
            let dy = (r.y0 - y).max(0.0).max(y - r.y1);
            let d = dx + dy * 4.0;
            if best.is_none_or(|b| d < b.0) {
                best = Some((d, i));
                if d == 0.0 {
                    break;
                }
            }
        }
        best.map(|b| b.1)
    }

    fn is_word_glyph(&self, i: usize) -> bool {
        let g = &self.glyphs[i];
        self.text[g.start as usize..g.end as usize].chars().any(|c| c.is_alphanumeric() || is_rtl_char(c) || c == '\'' || c == '-' || c == '_')
    }

    /// Glyph range `(first, last)` of the word around glyph `i` (just `i` for punctuation).
    pub fn word_at(&self, i: usize) -> (usize, usize) {
        if i >= self.glyphs.len() || !self.is_word_glyph(i) {
            return (i, i);
        }
        let line = self.glyphs[i].line;
        let mut a = i;
        while a > 0 && self.glyphs[a - 1].line == line && self.is_word_glyph(a - 1) {
            a -= 1;
        }
        let mut b = i;
        while b + 1 < self.glyphs.len() && self.glyphs[b + 1].line == line && self.is_word_glyph(b + 1) {
            b += 1;
        }
        (a, b)
    }

    /// Glyph range of the line containing glyph `i` (without the newline).
    pub fn line_at(&self, i: usize) -> (usize, usize) {
        let li = self.glyphs.get(i).map(|g| g.line as usize).unwrap_or(0);
        match self.lines.get(li) {
            Some(&(a, b)) => (a as usize, (b as usize).saturating_sub(2).max(a as usize)),
            None => (i, i),
        }
    }

    /// Highlight rectangles of glyphs `a..=b`, merged per line.
    pub fn rects(&self, a: usize, b: usize) -> Vec<NRect> {
        if self.glyphs.is_empty() {
            return vec![];
        }
        let (a, b) = (a.min(b), a.max(b).min(self.glyphs.len() - 1));
        let mut out: Vec<(u32, NRect)> = Vec::new();
        for g in &self.glyphs[a..=b] {
            if g.rect.w() <= 0.0 {
                continue;
            }
            match out.last_mut() {
                Some((l, r)) if *l == g.line => *r = r.union(&g.rect),
                _ => out.push((g.line, g.rect)),
            }
        }
        out.into_iter().map(|x| x.1).collect()
    }

    /// Search with folding (case, Arabic diacritics / letter variants, Turkish dotted i).
    /// Returns inclusive glyph ranges.
    pub fn find(&self, folded_query: &str) -> Vec<(usize, usize)> {
        if folded_query.is_empty() || self.glyphs.is_empty() {
            return vec![];
        }
        let mut folded = String::with_capacity(self.text.len());
        let mut owner: Vec<u32> = Vec::with_capacity(self.text.len());
        for (gi, g) in self.glyphs.iter().enumerate() {
            let before = folded.len();
            fold_into(&self.text[g.start as usize..g.end as usize], &mut folded);
            // Collapse whitespace runs.
            if folded.ends_with("  ") {
                folded.pop();
            }
            owner.resize(folded.len(), gi as u32);
            let _ = before;
        }
        let mut out = Vec::new();
        let mut from = 0;
        while let Some(pos) = folded[from..].find(folded_query) {
            let s = from + pos;
            let e = s + folded_query.len() - 1;
            out.push((owner[s] as usize, owner[e] as usize));
            from = s + folded_query.len().max(1);
            // Keep on a char boundary.
            while from < folded.len() && !folded.is_char_boundary(from) {
                from += 1;
            }
            if from >= folded.len() {
                break;
            }
        }
        out
    }
}

/// Compensates for page-width vs page-height units in gap tests (portrait pages: a horizontal
/// unit is ~0.77 of a vertical one). Kept as a function so tests and builder agree.
fn page_aspect_hint() -> f32 {
    0.77
}

/// Fold text for matching: lowercase, drop Arabic tashkeel and tatweel, unify alef / yeh / teh
/// marbuta variants, dotless/dotted i, whitespace → single space.
pub fn fold(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    fold_into(s, &mut out);
    let t = out.trim().to_owned();
    // collapse inner whitespace
    let mut res = String::with_capacity(t.len());
    let mut sp = false;
    for c in t.chars() {
        if c == ' ' {
            if !sp {
                res.push(' ');
            }
            sp = true;
        } else {
            res.push(c);
            sp = false;
        }
    }
    res
}

fn fold_into(s: &str, out: &mut String) {
    for c in s.chars() {
        let c = match c {
            '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}' | '\u{06D6}'..='\u{06ED}' | '\u{00AD}' => continue,
            'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
            'ى' => 'ي',
            'ة' => 'ه',
            'ؤ' => 'و',
            'ئ' => 'ي',
            'İ' | 'ı' => 'i',
            '\n' | '\r' | '\t' => ' ',
            c => c,
        };
        if c.is_uppercase() {
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
}

/// Text of a selection that may span pages: `pages` gives `(page_text, from, to)` per page.
pub fn join_selection(parts: &[(&PageText, usize, usize)]) -> String {
    let mut out = String::new();
    for (pt, a, b) in parts {
        let s = pt.slice(*a, *b);
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(s);
    }
    out.trim_end_matches('\n').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(t: &str, x0: f32, y: f32) -> RawGlyph {
        RawGlyph { text: t.into(), rect: NRect::new(x0, y, x0 + 0.01, y + 0.02) }
    }

    #[test]
    fn ltr_line_with_spaces_and_words() {
        // "Hi you" with a wide gap instead of a space glyph.
        let raw = vec![g("H", 0.10, 0.1), g("i", 0.11, 0.1), g("y", 0.13, 0.1), g("o", 0.14, 0.1), g("u", 0.15, 0.1)];
        let pt = PageText::build(raw);
        assert_eq!(pt.text, "Hi you\n");
        assert_eq!(pt.lines.len(), 1);
        let (a, b) = pt.word_at(3);
        assert_eq!(pt.slice(a, b), "you");
        let (a, b) = pt.line_at(0);
        assert_eq!(pt.slice(a, b), "Hi you");
    }

    #[test]
    fn reversed_arabic_is_fixed() {
        // "سلام" drawn in visual order (left → right = م ا ل س) and emitted in that order.
        let raw = vec![g("م", 0.10, 0.1), g("ا", 0.11, 0.1), g("ل", 0.12, 0.1), g("س", 0.13, 0.1)];
        let pt = PageText::build(raw);
        assert_eq!(pt.text, "سلام\n");
        assert!(pt.line_rtl[0]);
        // Logical order emitted right-to-left gives the same result.
        let raw = vec![g("س", 0.13, 0.1), g("ل", 0.12, 0.1), g("ا", 0.11, 0.1), g("م", 0.10, 0.1)];
        assert_eq!(PageText::build(raw).text, "سلام\n");
    }

    #[test]
    fn rtl_line_keeps_numbers_and_latin() {
        // Visual: "2026 PDF ملف" ... as glyphs left→right: 2 0 2 6 _ P D F _ ف ل م
        let mut raw = vec![];
        let mut x = 0.1;
        for t in ["2", "0", "2", "6", " ", "P", "D", "F", " ", "ف", "ل", "م"] {
            raw.push(g(t, x, 0.2));
            x += 0.01;
        }
        let pt = PageText::build(raw);
        // In a right-to-left line the left-to-right run "2026 PDF" keeps its visual order.
        assert_eq!(pt.text, "ملف 2026 PDF\n");
    }

    /// An RTL line written the way word processors emit it: the Arabic runs right → left, the
    /// embedded number / date left → right (so its first glyph is far left of the previous one).
    fn rtl_line_with_ltr_run(arabic: &str, run: &str, y: f32) -> Vec<RawGlyph> {
        let w = 0.01;
        let run_n = run.chars().count() as f32;
        // Visual layout (left → right): run, gap, Arabic.
        let run_x0 = 0.10;
        let arabic_x1 = run_x0 + run_n * w + 0.06 + arabic.chars().count() as f32 * w;
        let mut raw = vec![];
        let mut x = arabic_x1;
        for c in arabic.chars() {
            x -= w;
            raw.push(g(&c.to_string(), x, y));
        }
        for (i, c) in run.chars().enumerate() {
            raw.push(g(&c.to_string(), run_x0 + i as f32 * w, y));
        }
        raw
    }

    #[test]
    fn rtl_line_keeps_date_and_number_runs() {
        // "تاريخ الوظيفة على الكادر: 1/1/0001": the date must stay on the line, complete.
        let mut raw = rtl_line_with_ltr_run("تاريخ الوظيفة على الكادر: ", "1/1/0001", 0.1);
        // And a second line with a plain number: "عدد الأيام: 365".
        raw.extend(rtl_line_with_ltr_run("عدد الأيام: ", "365", 0.2));
        let pt = PageText::build(raw);
        assert_eq!(pt.lines.len(), 2, "{:?}", pt.text);
        assert_eq!(pt.text, "تاريخ الوظيفة على الكادر: 1/1/0001\nعدد الأيام: 365\n");
        assert!(pt.line_rtl[0] && pt.line_rtl[1]);
        // Selecting the whole visual line copies the date too.
        let (a, b) = pt.line_at(0);
        assert_eq!(pt.slice(a, b), "تاريخ الوظيفة على الكادر: 1/1/0001");
        // A selection dragged from the right end to the leftmost glyph (the date's first digit,
        // logically inside the last run) ends at the line's logical end: the whole date.
        let leftmost = pt.nearest(0.1, 0.11).unwrap();
        assert_eq!(pt.slice(leftmost, leftmost), "1");
        assert_eq!(pt.slice(0, pt.snap_line_end(leftmost)), "تاريخ الوظيفة على الكادر: 1/1/0001");
        // Other glyphs are left alone.
        assert_eq!(pt.snap_line_end(2), 2);
    }

    #[test]
    fn same_baseline_columns_still_split() {
        // Two columns on one baseline, far apart: two lines, in content-stream order.
        let raw = vec![g("a", 0.1, 0.1), g("b", 0.11, 0.1), g("c", 0.6, 0.1), g("d", 0.61, 0.1)];
        let pt = PageText::build(raw);
        assert_eq!(pt.text, "ab\ncd\n");
    }

    #[test]
    fn ligature_and_presentation_forms() {
        // U+FEFB lam-alef isolated, U+FEB3 seen initial, U+FEE1 meem isolated: visual "ﻡﻼﺳ"
        let raw = vec![g("\u{FEE1}", 0.10, 0.1), g("\u{FEFC}", 0.11, 0.1), g("\u{FEB3}", 0.12, 0.1)];
        let pt = PageText::build(raw);
        assert_eq!(pt.text, "سلام\n");
    }

    #[test]
    fn lines_split_and_duplicates_dropped() {
        let raw = vec![g("a", 0.1, 0.1), g("a", 0.1, 0.1), g("b", 0.11, 0.1), g("c", 0.1, 0.3)];
        let pt = PageText::build(raw);
        assert_eq!(pt.text, "ab\nc\n");
        assert_eq!(pt.lines.len(), 2);
        assert_eq!(pt.rects(0, 3).len(), 2);
    }

    #[test]
    fn search_folds() {
        let raw = vec![g("İ", 0.1, 0.1), g("s", 0.11, 0.1), g("t", 0.12, 0.1)];
        let pt = PageText::build(raw);
        assert_eq!(pt.find(&fold("ist")), vec![(0, 2)]);
        let raw = vec![g("ة", 0.10, 0.1), g("ب", 0.11, 0.1), g("ت", 0.12, 0.1), g("ك", 0.13, 0.1), g("م", 0.14, 0.1)];
        let pt = PageText::build(raw);
        assert_eq!(pt.text, "مكتبة\n");
        assert_eq!(pt.find(&fold("مكتبه")).len(), 1);
        assert_eq!(fold("  Hello\n  World "), "hello world");
        assert_eq!(fold("مَكْتَبَةٌ"), "مكتبه");
    }

    #[test]
    fn visual_to_logical_runs() {
        use Dir::*;
        // LTR base with an RTL run in the middle: a [R1 R2] b → a R2 R1 b
        assert_eq!(visual_to_logical(&[Ltr, Rtl, Rtl, Ltr], false), vec![0, 2, 1, 3]);
        // RTL base, visual: L1 _ L2 R → logical R, L1 _ L2
        assert_eq!(visual_to_logical(&[Ltr, Neutral, Ltr, Rtl], true), vec![3, 0, 1, 2]);
    }

    #[test]
    fn nearest_glyph() {
        let pt = PageText::build(vec![g("a", 0.1, 0.1), g("b", 0.11, 0.1), g("c", 0.1, 0.5)]);
        assert_eq!(pt.nearest(0.105, 0.11), Some(0));
        assert_eq!(pt.slice(pt.nearest(0.1, 0.49).unwrap(), pt.nearest(0.1, 0.49).unwrap()), "c");
    }
}
