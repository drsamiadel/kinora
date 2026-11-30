//! Right-to-left text for GPUI.
//!
//! GPUI 0.2.2 lays text out with DirectWrite but its glyph-run callback ignores the run's bidi
//! level: every run is drawn left to right in logical order, so Arabic shows up reversed and,
//! because the (correctly joined) glyphs then face the wrong neighbours, looks unjoined.
//!
//! So every string GPUI draws is converted to **visual order** first ([`visual`]):
//! 1. Arabic letters are replaced by their contextual presentation forms (`ar-reshaper`:
//!    initial/medial/final/isolated, lam-alef ligatures, Persian/Urdu letters; tashkeel is kept
//!    and stays attached to its letter),
//! 2. each line is reordered with the Unicode bidi algorithm (`unicode-bidi`), so embedded
//!    Latin words and digits keep their left-to-right order; brackets in RTL runs are mirrored,
//! 3. every line that contains RTL text is wrapped in LRO … PDF, so DirectWrite treats the
//!    already-visual line as one left-to-right run and does not reorder or mirror it again.
//!
//! Pure ASCII (and any text without RTL characters) is returned borrowed, untouched. The
//! conversion is idempotent: text that already went through it (contains LRO) is passed through.
//!
//! Wrapped paragraphs: GPUI wraps a visual string from its left edge, which for RTL text would
//! put the *end* of the sentence on the first line. Text that may wrap goes through [`para`]
//! instead: it shapes the logical text, wraps it with GPUI's own line wrapper, then reorders
//! each wrapped line separately.
//!
//! Text fields keep the logical string for editing and draw [`visual_auto`]; the caret sits at
//! the logical end of the text (left side when the text's paragraph direction is RTL). Exact
//! mid-string caret placement inside mixed-direction text is not attempted (the fields only
//! edit at the end).

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

use ar_reshaper::{ArabicReshaper, ReshaperConfig};
use gpui::*;
use unicode_bidi::{BidiInfo, Level};

const LRO: char = '\u{202D}';
const PDF: char = '\u{202C}';

/// Strong right-to-left script character (Hebrew, Arabic, Syriac, Thaana, N'Ko, … and their
/// presentation forms).
pub fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFC | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

/// Does `s` contain right-to-left characters?
pub fn has_rtl(s: &str) -> bool {
    !s.is_ascii() && s.chars().any(is_rtl_char)
}

/// Is the paragraph direction of `s` (first strong character) right-to-left?
pub fn starts_rtl(s: &str) -> bool {
    if s.is_ascii() {
        return false;
    }
    unicode_bidi::get_base_direction(s) == unicode_bidi::Direction::Rtl
}

/// Arabic-script code points handled by the reshaper.
fn is_arabic(c: char) -> bool {
    matches!(c as u32, 0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFC)
}

/// Harakat as the reshaper sees them (a run must not start with one: the crate underflows).
fn is_haraka(c: char) -> bool {
    matches!(c as u32, 0x0610..=0x061A | 0x064B..=0x065F | 0x0670 | 0x06D6..=0x06DC | 0x06DF..=0x06E8 | 0x06EA..=0x06ED | 0x08D3..=0x08FF)
}

/// Combining marks that must stay after their base character when a run is reversed.
fn is_mark(c: char) -> bool {
    is_haraka(c)
        || matches!(c as u32,
            0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7
            | 0x0711 | 0x0730..=0x074A | 0x07A6..=0x07B0 | 0x07EB..=0x07F3 | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF
            | 0x200C..=0x200D | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F)
}

/// Explicit bidi controls (dropped from the visual output; we add our own LRO/PDF).
fn is_bidi_control(c: char) -> bool {
    matches!(c as u32, 0x200E | 0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069)
}

fn mirror(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        '⟨' => '⟩',
        '⟩' => '⟨',
        '≤' => '≥',
        '≥' => '≤',
        '“' => '”',
        '”' => '“',
        _ => c,
    }
}

static RESHAPER: LazyLock<ArabicReshaper> = LazyLock::new(|| {
    // Keep tashkeel: it stays attached to its letter through the reordering (see `push_reversed`).
    ArabicReshaper::new(ReshaperConfig { delete_harakat: false, ..Default::default() })
});

/// Arabic contextual shaping only (presentation forms, logical order kept).
pub fn shape(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| is_arabic(c) && !is_haraka(c)) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 8);
    let mut rest = s;
    while !rest.is_empty() {
        // Non-Arabic stretch: copied as is (joining never crosses it).
        let n = rest.find(is_arabic).unwrap_or(rest.len());
        out.push_str(&rest[..n]);
        rest = &rest[n..];
        if rest.is_empty() {
            break;
        }
        let n = rest.find(|c: char| !is_arabic(c)).unwrap_or(rest.len());
        let mut seg = &rest[..n];
        rest = &rest[n..];
        // Orphan marks at the start of a run have no letter to attach to; keep them as they are.
        let lead = seg.find(|c: char| !is_haraka(c)).unwrap_or(seg.len());
        out.push_str(&seg[..lead]);
        seg = &seg[lead..];
        if !seg.is_empty() {
            out.push_str(&RESHAPER.reshape(seg));
        }
    }
    Cow::Owned(out)
}

/// Reverse a right-to-left run, keeping combining marks after their base and mirroring brackets.
fn push_reversed(out: &mut String, run: &str) {
    let mut clusters: Vec<(usize, usize)> = Vec::new();
    for (i, c) in run.char_indices() {
        match clusters.last_mut() {
            Some(last) if is_mark(c) => last.1 = i + c.len_utf8(),
            _ => clusters.push((i, i + c.len_utf8())),
        }
    }
    for &(a, b) in clusters.iter().rev() {
        let cl = &run[a..b];
        let mut it = cl.chars();
        if let Some(base) = it.next() {
            out.push(mirror(base));
            out.push_str(it.as_str());
        }
    }
}

/// Visual order of one line of (already shaped) text. `rtl`: paragraph direction, `None` = from
/// the first strong character.
fn reorder_line(line: &str, rtl: Option<bool>) -> String {
    let level = rtl.map(|r| if r { Level::rtl() } else { Level::ltr() });
    let info = BidiInfo::new(line, level);
    let mut out = String::with_capacity(line.len() + 8);
    out.push(LRO);
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for run in runs {
            let text = &line[run.clone()];
            if levels[run.start].is_rtl() {
                push_reversed(&mut out, text);
            } else {
                out.push_str(text);
            }
        }
    }
    out.retain(|c| !is_bidi_control(c) || c == LRO);
    out.push(PDF);
    out
}

/// Visual (display) order of `s` with an explicit paragraph direction (`None` = from the text).
/// Lines (`\n`) are handled separately. See the module docs.
pub fn visual_dir(s: &str, rtl: Option<bool>) -> Cow<'_, str> {
    if !has_rtl(s) || s.contains(LRO) {
        return Cow::Borrowed(s);
    }
    let shaped = shape(s);
    let mut out = String::with_capacity(shaped.len() + 8);
    for (i, line) in shaped.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        if has_rtl(line) {
            out.push_str(&reorder_line(line, rtl));
        } else {
            out.push_str(line);
        }
    }
    Cow::Owned(out)
}

/// One character of a visual-order string ([`visual_map`]) and the logical text it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisChar {
    /// Byte range in the visual string.
    pub vis: std::ops::Range<usize>,
    /// Byte range in the logical string (empty for our LRO / PDF wrapper).
    pub src: std::ops::Range<usize>,
    /// Drawn in a right-to-left run (its logical start is on its right side).
    pub rtl: bool,
}

/// Lengths of the logical letters a presentation-form ligature stands for (1 = no ligature).
fn ligature_letters(c: char) -> usize {
    match c as u32 {
        0xFEF5..=0xFEFC => 2, // lam-alef
        0xFDF2 => 4,          // Allah
        0xFC5E..=0xFC63 => 2, // shadda + haraka
        _ => 1,
    }
}

/// [`shape`] that keeps, for every output character, its logical byte range in `s`.
fn shape_tracked(s: &str) -> Vec<(char, std::ops::Range<usize>)> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        let n = rest.find(is_arabic).unwrap_or(rest.len());
        for (k, c) in rest[..n].char_indices() {
            out.push((c, i + k..i + k + c.len_utf8()));
        }
        i += n;
        if i >= s.len() {
            break;
        }
        let rest = &s[i..];
        let n = rest.find(|c: char| !is_arabic(c)).unwrap_or(rest.len());
        let seg = &rest[..n];
        let lead = seg.find(|c: char| !is_haraka(c)).unwrap_or(seg.len());
        for (k, c) in seg[..lead].char_indices() {
            out.push((c, i + k..i + k + c.len_utf8()));
        }
        let base = i + lead;
        let body = &seg[lead..];
        if !body.is_empty() {
            let input: Vec<(usize, char)> = body.char_indices().collect();
            let shaped: Vec<char> = RESHAPER.reshape(body).chars().collect();
            // Align output characters with the input ones (ligatures take several letters).
            let mut aligned = Vec::with_capacity(shaped.len());
            let mut k = 0;
            let mut ok = true;
            for &o in &shaped {
                let want = ligature_letters(o);
                let start = k;
                let mut got = 0;
                while got < want && k < input.len() {
                    if want == 1 || !is_haraka(input[k].1) || ligature_letters(o) == 2 && (0xFC5E..=0xFC63).contains(&(o as u32)) {
                        got += 1;
                    }
                    k += 1;
                }
                if got < want {
                    ok = false;
                    break;
                }
                aligned.push((o, start, k));
            }
            if ok && k == input.len() {
                for (o, a, b) in aligned {
                    let from = input[a].0;
                    let to = input.get(b).map(|x| x.0).unwrap_or(body.len());
                    out.push((o, base + from..base + to));
                }
            } else {
                // Unknown ligature: spread the output over the input proportionally.
                let (ni, no) = (input.len(), shaped.len().max(1));
                for (j, &o) in shaped.iter().enumerate() {
                    let a = (j * ni / no).min(ni.saturating_sub(1));
                    let b = (((j + 1) * ni) / no).max(a + 1).min(ni);
                    let from = input[a].0;
                    let to = input.get(b).map(|x| x.0).unwrap_or(body.len());
                    out.push((o, base + from..base + to));
                }
            }
        }
        i += n;
    }
    out
}

/// [`visual_dir`] plus, for every character of the result, where it comes from in `s` — for
/// mouse hit-testing and highlighting inside drawn text. The string is identical to
/// `visual_dir(s, rtl)`.
pub fn visual_map(s: &str, rtl: Option<bool>) -> (String, Vec<VisChar>) {
    let mut vis = String::with_capacity(s.len() + 8);
    let mut map = Vec::with_capacity(s.len());
    let mut push = |vis: &mut String, c: char, src: std::ops::Range<usize>, r: bool| {
        let a = vis.len();
        vis.push(c);
        map.push(VisChar { vis: a..vis.len(), src, rtl: r });
    };
    if !has_rtl(s) || s.contains(LRO) {
        for (i, c) in s.char_indices() {
            push(&mut vis, c, i..i + c.len_utf8(), false);
        }
        return (vis, map);
    }
    let shaped = shape_tracked(s);
    // Split into lines on '\n' (dropping a '\r' before it, as `visual_dir` does).
    let mut lines: Vec<&[(char, std::ops::Range<usize>)]> = Vec::new();
    let mut nl: Vec<std::ops::Range<usize>> = Vec::new();
    let mut start = 0;
    for (k, (c, r)) in shaped.iter().enumerate() {
        if *c == '\n' {
            lines.push(&shaped[start..k]);
            nl.push(r.clone());
            start = k + 1;
        }
    }
    lines.push(&shaped[start..]);
    for (li, line) in lines.iter().enumerate() {
        if li > 0 {
            push(&mut vis, '\n', nl[li - 1].clone(), false);
        }
        let line = match line.last() {
            Some(('\r', _)) => &line[..line.len() - 1],
            _ => line,
        };
        let text: String = line.iter().map(|(c, _)| *c).collect();
        let at = |byte: usize| -> usize {
            // index in `line` of the char at byte offset `byte` of `text`
            let mut b = 0;
            for (k, (c, _)) in line.iter().enumerate() {
                if b == byte {
                    return k;
                }
                b += c.len_utf8();
            }
            line.len()
        };
        if !has_rtl(&text) {
            for (c, r) in line.iter() {
                push(&mut vis, *c, r.clone(), false);
            }
            continue;
        }
        let edge = line.first().map(|x| x.1.start).unwrap_or(0);
        let end = line.last().map(|x| x.1.end).unwrap_or(edge);
        push(&mut vis, LRO, edge..edge, false);
        let level = rtl.map(|r| if r { Level::rtl() } else { Level::ltr() });
        let info = BidiInfo::new(&text, level);
        for para in &info.paragraphs {
            let (levels, runs) = info.visual_runs(para, para.range.clone());
            for run in runs {
                let (a, b) = (at(run.start), at(run.end));
                let chars = &line[a..b];
                if levels[run.start].is_rtl() {
                    // clusters (base + marks) in reverse, brackets mirrored
                    let mut clusters: Vec<(usize, usize)> = Vec::new();
                    for (k, (c, _)) in chars.iter().enumerate() {
                        match clusters.last_mut() {
                            Some(last) if is_mark(*c) => last.1 = k + 1,
                            _ => clusters.push((k, k + 1)),
                        }
                    }
                    for &(ca, cb) in clusters.iter().rev() {
                        for (j, (c, r)) in chars[ca..cb].iter().enumerate() {
                            if is_bidi_control(*c) {
                                continue;
                            }
                            push(&mut vis, if j == 0 { mirror(*c) } else { *c }, r.clone(), true);
                        }
                    }
                } else {
                    for (c, r) in chars {
                        if !is_bidi_control(*c) {
                            push(&mut vis, *c, r.clone(), false);
                        }
                    }
                }
            }
        }
        push(&mut vis, PDF, end..end, false);
    }
    (vis, map)
}

/// Visual order, paragraph direction taken from the text itself (first strong character).
#[allow(dead_code)] // public API; the app draws through `t` / `v` / `para`
pub fn visual(s: &str) -> Cow<'_, str> {
    visual_dir(s, None)
}

/// Paragraph direction for UI text: right-to-left when the UI language is, otherwise from the text.
fn ui_dir() -> Option<bool> {
    kinora_shell_core::i18n::rtl().then_some(true)
}

/// Visual order for UI text (labels, names, previews): RTL paragraphs in an RTL UI.
#[allow(dead_code)]
pub fn visual_ui(s: &str) -> Cow<'_, str> {
    visual_dir(s, ui_dir())
}

/// Visual order with the direction from the text (search boxes, text fields: like `dir=auto`).
#[allow(dead_code)]
pub fn visual_auto(s: &str) -> Cow<'_, str> {
    visual_dir(s, None)
}

thread_local! {
    static CACHE: RefCell<HashMap<(bool, String), SharedString>> = RefCell::new(HashMap::new());
}

fn cached(s: &str, ui: bool) -> SharedString {
    let dir = if ui { ui_dir() } else { None };
    let key = (dir.is_some(), s.to_owned());
    if let Some(v) = CACHE.with(|c| c.borrow().get(&key).cloned()) {
        return v;
    }
    let v = SharedString::from(visual_dir(s, dir).into_owned());
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(key, v.clone());
    });
    v
}

/// Translate an English UI string for drawing with GPUI (translation + visual order).
pub fn t(english: &str) -> SharedString {
    let s = kinora_shell_core::tr(english);
    if !has_rtl(&s) {
        return s.into();
    }
    cached(&s, true)
}

/// Any text for drawing with GPUI (file / window / app names, previews, composed messages).
pub fn v(s: impl Into<SharedString>) -> SharedString {
    let s: SharedString = s.into();
    if !has_rtl(&s) || s.contains(LRO) {
        return s;
    }
    cached(&s, true)
}

/// Like [`v`] but with the paragraph direction from the text (typed queries, edited text).
pub fn v_auto(s: impl Into<SharedString>) -> SharedString {
    let s: SharedString = s.into();
    if !has_rtl(&s) || s.contains(LRO) {
        return s;
    }
    cached(&s, false)
}

/// Typed text with a text caret at its logical end (left of RTL text, right of LTR text).
/// (Fields draw the caret as an element now: `theme::field_text`; kept for its tests.)
#[allow(dead_code)]
pub fn with_caret(logical: &str, caret: &str) -> SharedString {
    if !has_rtl(logical) {
        return format!("{logical}{caret}").into();
    }
    // The caret is a neutral at the end of the paragraph: bidi puts it on the paragraph's end side.
    visual_auto(&format!("{logical}{caret}")).into_owned().into()
}

/// `tf!("%d items", n)`: translate + format (like `trf!`) + visual order, for GPUI.
macro_rules! tf {
    ($fmt:expr $(, $arg:expr)* $(,)?) => {
        $crate::rtl_text::v(::kinora_shell_core::trf!($fmt $(, $arg)*))
    };
}
pub(crate) use tf;

// ================================================================================================
// Wrapped paragraphs
// ================================================================================================

/// Text that may wrap onto several lines. Plain GPUI text unless it contains RTL characters;
/// then it is wrapped in logical order and each line reordered (see the module docs). Honours the
/// inherited text style (size, alignment, `line_clamp`, `whitespace_nowrap`).
pub fn para(text: impl Into<SharedString>) -> AnyElement {
    let text: SharedString = text.into();
    if !has_rtl(&text) || text.contains(LRO) {
        return text.into_any_element();
    }
    RtlPara { text, dir: ui_dir(), state: Rc::default() }.into_any_element()
}

/// [`para`] with the paragraph direction taken from the text (pasted / user text).
pub fn para_auto(text: impl Into<SharedString>) -> AnyElement {
    let text: SharedString = text.into();
    if !has_rtl(&text) || text.contains(LRO) {
        return text.into_any_element();
    }
    RtlPara { text, dir: None, state: Rc::default() }.into_any_element()
}

/// Translated [`para`].
pub fn tpara(english: &str) -> AnyElement {
    para(kinora_shell_core::tr(english))
}

struct ParaState {
    lines: Vec<WrappedLine>,
    line_height: Pixels,
    wrap_width: Option<Pixels>,
    size: Size<Pixels>,
}

struct RtlPara {
    text: SharedString,
    dir: Option<bool>,
    state: Rc<RefCell<Option<ParaState>>>,
}

impl IntoElement for RtlPara {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for RtlPara {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = style.line_height.to_pixels(font_size.into(), window.rem_size());
        let text = self.text.clone();
        let dir = self.dir;
        let state = self.state.clone();
        let id = window.request_measured_layout(Style::default(), move |known, available, window, cx| {
            let wrap_width = if style.white_space == WhiteSpace::Normal {
                known.width.or(match available.width {
                    AvailableSpace::Definite(x) => Some(x),
                    _ => None,
                })
            } else {
                None
            };
            if let Some(s) = state.borrow().as_ref() {
                if s.wrap_width == wrap_width {
                    return s.size;
                }
            }
            let shaped = shape(&text);
            // (logical line, paragraph direction): wrapped pieces keep the direction of their
            // source line, so a piece starting with a Latin word still lays out right-to-left.
            let mut logical: Vec<(String, Option<bool>)> = Vec::new();
            {
                let mut wrapper = cx.text_system().line_wrapper(style.font(), font_size);
                for line in shaped.split('\n') {
                    let line = line.strip_suffix('\r').unwrap_or(line);
                    let d = dir.or_else(|| Some(starts_rtl(line)));
                    match wrap_width {
                        Some(w) => {
                            let mut start = 0;
                            let bounds: Vec<usize> = wrapper.wrap_line(&[LineFragment::text(line)], w).map(|b| b.ix).collect();
                            for ix in bounds {
                                if ix > start && ix <= line.len() && line.is_char_boundary(ix) {
                                    logical.push((line[start..ix].trim().to_owned(), d));
                                    start = ix;
                                }
                            }
                            logical.push((line[start..].trim().to_owned(), d));
                        }
                        None => logical.push((line.to_owned(), d)),
                    }
                }
            }
            if let Some(max) = style.line_clamp {
                if max > 0 && logical.len() > max {
                    logical.truncate(max);
                    if let Some((l, _)) = logical.last_mut() {
                        l.push('…');
                    }
                }
            }
            let visual = logical
                .iter()
                .map(|(l, d)| if has_rtl(l) { reorder_line(l, *d) } else { l.clone() })
                .collect::<Vec<_>>()
                .join("\n");
            let visual = SharedString::from(visual);
            let runs = [style.to_run(visual.len())];
            let lines: Vec<WrappedLine> =
                window.text_system().shape_text(visual, font_size, &runs, None, None).map(|l| l.into_vec()).unwrap_or_default();
            let mut size: Size<Pixels> = Size::default();
            for l in &lines {
                let ls = l.size(line_height);
                size.height += ls.height;
                size.width = size.width.max(ls.width).ceil();
            }
            *state.borrow_mut() = Some(ParaState { lines, line_height, wrap_width, size });
            size
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _: &mut (),
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let state = self.state.borrow();
        let Some(s) = state.as_ref() else { return };
        let align = window.text_style().text_align;
        let mut origin = bounds.origin;
        for line in &s.lines {
            let _ = line.paint(origin, s.line_height, align, Some(bounds), window, cx);
            origin.y += line.size(s.line_height).height;
        }
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: that would pull in `gpui::test`, which shadows the built-in `#[test]`.
    use super::{visual, visual_dir, with_caret, LRO, PDF};
    use std::borrow::Cow;

    /// Strip our LRO/PDF wrapper for readable assertions.
    fn bare(s: &str) -> String {
        s.chars().filter(|&c| c != LRO && c != PDF).collect()
    }

    #[test]
    fn ascii_passthrough() {
        assert!(matches!(visual("Kinora 2026 (beta)"), Cow::Borrowed(_)));
        assert!(matches!(visual(""), Cow::Borrowed(_)));
        assert!(matches!(visual("Türkçe — ‹›"), Cow::Borrowed(_)));
    }

    #[test]
    fn arabic_word_joined_and_reversed() {
        // العربية: alef-isolated, lam-initial, ain-medial, reh-final, beh-initial, yeh-medial, teh marbuta-final
        // (alef + lam: alef does not join forward, so lam starts a new joined group.)
        let v = visual("العربية");
        assert!(v.starts_with(LRO) && v.ends_with(PDF));
        let expected: String = ['\u{FE94}', '\u{FEF4}', '\u{FE91}', '\u{FEAE}', '\u{FECC}', '\u{FEDF}', '\u{FE8D}'].iter().collect();
        assert_eq!(bare(&v), expected);
        // Idempotent.
        assert_eq!(visual(&v), v);
    }

    #[test]
    fn mixed_keeps_ltr_order() {
        // برنامج shaped: beh-initial, reh-final, noon-initial, alef-final, meem-initial, jeem-final.
        let word: String = ['\u{FE91}', '\u{FEAE}', '\u{FEE7}', '\u{FE8E}', '\u{FEE3}', '\u{FE9E}'].iter().collect();
        let word_rev: String = word.chars().rev().collect();
        // LTR paragraph (starts with Latin): digits after Arabic belong to the RTL run (UBA W2),
        // so they sit left of the Arabic word, as in any browser.
        assert_eq!(bare(&visual("Kinora برنامج 2026")), format!("Kinora 2026 {word_rev}"));
        // RTL paragraph (RTL UI): Latin and digits keep their order, words swap sides.
        assert_eq!(bare(&visual_dir("Kinora برنامج 2026", Some(true))), format!("2026 {word_rev} Kinora"));
        // Arabic first: digits stay left-to-right.
        assert_eq!(bare(&visual("برنامج 2026")), format!("2026 {word_rev}"));
    }

    #[test]
    fn lam_alef_ligature() {
        // لا → one isolated lam-alef ligature; سلام → seen-initial, lam-alef-final, meem-isolated.
        assert_eq!(bare(&visual("لا")), "\u{FEFB}");
        assert_eq!(bare(&visual("سلام")), "\u{FEE1}\u{FEFC}\u{FEB3}");
        // With hamza: لأ
        assert_eq!(bare(&visual("لأ")), "\u{FEF7}");
    }

    #[test]
    fn tashkeel_stays_on_its_letter() {
        // بَ (beh + fatha) then ت: after reversal the fatha still follows the beh.
        let v = bare(&visual("بَت"));
        let chars: Vec<char> = v.chars().collect();
        assert_eq!(chars.len(), 3);
        assert_eq!(chars[2], '\u{064E}');
        assert_eq!(chars[1], '\u{FE91}');
        // Orphan marks and ZWJ do not panic.
        let _ = visual("\u{064E}ب");
        let _ = visual("\u{200D}لا");
        let _ = visual("a\u{064E}لا\u{200D}");
    }

    #[test]
    fn persian_letters() {
        // پ (peh) گ (gaf) are shaped too: "پگ" → peh-initial, gaf-final, reversed.
        assert_eq!(bare(&visual("پگ")), "\u{FB93}\u{FB58}");
    }

    #[test]
    fn brackets_mirror_and_lines() {
        assert_eq!(bare(&visual("(ب)")), "(\u{FE8F})");
        let v = visual("ا\nKinora\nب");
        let lines: Vec<&str> = v.split('\n').collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[1], "Kinora");
    }

    #[test]
    fn visual_map_matches_visual_and_maps_back() {
        use super::visual_map;
        for (s, d) in [
            ("Kinora 2026", None),
            ("العربية", None),
            ("Kinora برنامج 2026", None),
            ("Kinora برنامج 2026", Some(true)),
            ("سلام لا (ب) بَت", None),
            ("ا\nKinora\nب", None),
            ("\u{064E}ب \u{200D}لا", None),
            ("الله أكبر", None),
        ] {
            let (vis, map) = visual_map(s, d);
            assert_eq!(vis, visual_dir(s, d).into_owned(), "{s}");
            // Every logical character is covered exactly by the map's source ranges.
            let mut covered: Vec<bool> = vec![false; s.len()];
            for vc in &map {
                for b in vc.src.clone() {
                    covered[b] = true;
                }
                assert_eq!(&vis[vc.vis.clone()].chars().count(), &1);
            }
            for (i, _) in s.char_indices() {
                assert!(covered[i] || s[i..].starts_with('\r'), "{s}: byte {i} not mapped");
            }
        }
        // سلام: visual is meem, lam-alef, seen (right to left); the ligature maps to "لا".
        let s = "سلام";
        let (_, map) = visual_map(s, None);
        let srcs: Vec<&str> = map.iter().filter(|m| !m.src.is_empty()).map(|m| &s[m.src.clone()]).collect();
        assert_eq!(srcs, vec!["م", "لا", "س"]);
        assert!(map.iter().filter(|m| !m.src.is_empty()).all(|m| m.rtl));
    }

    #[test]
    fn caret_side() {
        assert_eq!(with_caret("abc", "|").as_ref(), "abc|");
        let s = bare(with_caret("اب", "|").as_ref());
        assert!(s.starts_with('|'), "{s}");
        let s = bare(with_caret("ab ا", "|").as_ref());
        assert!(s.ends_with('|'), "{s}");
    }
}
