//! Shared editing for every text field of the app (settings / hub / tool fields, search boxes,
//! the PDF reader's boxes, multi-line areas, the notes editor).
//!
//! One editing model for all of them: [`kinora_pdf::edit::Buffer`] — logical text, caret and
//! selection by grapheme, word moves, IME composition. This module maps keys to it
//! ([`apply_key`]) and draws it ([`body`], [`line_field`], [`search_line`]), so every field has
//! the same keys: Ctrl+A, Shift+arrows / Home / End (Ctrl = by word / whole text), typing,
//! Backspace / Delete replacing the selection (Ctrl = word), Ctrl+C / X / V, Enter, Esc.
//!
//! Fields come in two kinds:
//! - entities with a platform input handler (`EntityInputHandler`, see
//!   [`impl_buffer_input_handler!`]): typed characters arrive through `WM_CHAR` /
//!   `replace_text_in_range`, so IMEs and Arabic layouts work. Their key handler must never
//!   consume printable keys (`typed = false`).
//! - simple fields edited from a parent's `on_key_down` (popups, game / notes inputs): typed
//!   characters are taken from `Keystroke::key_char` (`typed = true`).

use crate::rtl_text::{self, para_auto, t, v_auto};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
pub use kinora_pdf::edit::Buffer;
use std::ops::Range;

/// What a key press did to a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyResult {
    /// Not an editing key: let it propagate (and, for input-handler fields, reach `WM_CHAR`).
    Ignored,
    /// Caret / selection moved, or the clipboard was written: redraw, stop propagation.
    Handled,
    /// The text changed.
    Changed,
    /// Enter (Ctrl+Enter in multi-line fields).
    Submit,
    /// Escape.
    Cancel,
}

impl KeyResult {
    /// The key was used by the field (stop propagation, redraw).
    pub fn used(self) -> bool {
        self != KeyResult::Ignored
    }
}

/// Is the visual direction of the field's text right-to-left (Left / Right follow it)?
fn text_rtl(buf: &Buffer) -> bool {
    if buf.text().is_empty() {
        kinora_shell_core::i18n::rtl()
    } else {
        rtl_text::starts_rtl(buf.text())
    }
}

/// Apply one key press to `buf`. `masked`: never copy / cut (password-like fields). `typed`:
/// insert `key_char` for printable keys (fields without a platform input handler).
pub fn apply_key(buf: &mut Buffer, ks: &Keystroke, masked: bool, typed: bool, cx: &mut App) -> KeyResult {
    let m = &ks.modifiers;
    let ctrl = m.control || m.platform;
    let shift = m.shift;
    if buf.marked().is_some() {
        return KeyResult::Ignored; // the IME owns the keys while composing
    }
    let rtl = text_rtl(buf);
    let changed = |c: bool| if c { KeyResult::Changed } else { KeyResult::Handled };
    match ks.key.as_str() {
        "left" if !m.alt => {
            if rtl {
                buf.right(shift, ctrl)
            } else {
                buf.left(shift, ctrl)
            }
            KeyResult::Handled
        }
        "right" if !m.alt => {
            if rtl {
                buf.left(shift, ctrl)
            } else {
                buf.right(shift, ctrl)
            }
            KeyResult::Handled
        }
        "up" | "down" if buf.multiline() && !m.alt => {
            buf.vertical(ks.key == "down", shift);
            KeyResult::Handled
        }
        "home" => {
            buf.home(shift, ctrl);
            KeyResult::Handled
        }
        "end" => {
            buf.end(shift, ctrl);
            KeyResult::Handled
        }
        "backspace" => changed(buf.backspace(ctrl)),
        "delete" => changed(buf.delete(ctrl)),
        "enter" => {
            if buf.multiline() && !ctrl {
                buf.insert("\n");
                KeyResult::Changed
            } else {
                KeyResult::Submit
            }
        }
        "escape" => KeyResult::Cancel,
        "a" if ctrl && !m.alt => {
            buf.select_all();
            KeyResult::Handled
        }
        "c" if ctrl && !m.alt => {
            if !masked && buf.has_selection() {
                cx.write_to_clipboard(ClipboardItem::new_string(buf.selected_text().to_owned()));
            }
            KeyResult::Handled
        }
        "x" if ctrl && !m.alt => {
            if !masked {
                if let Some(s) = buf.cut() {
                    cx.write_to_clipboard(ClipboardItem::new_string(s));
                    return KeyResult::Changed;
                }
            }
            KeyResult::Handled
        }
        "v" if ctrl && !m.alt => {
            let pasted = cx.read_from_clipboard().and_then(|c| c.text()).map(|t| {
                if buf.multiline() {
                    t
                } else {
                    t.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned()
                }
            });
            changed(pasted.is_some_and(|t| buf.insert(&t)))
        }
        "space" if typed && !ctrl => changed(buf.insert(" ")),
        _ if typed => {
            // AltGr arrives as Ctrl+Alt on Windows: allow it, refuse plain Ctrl / Alt shortcuts.
            if m.control != m.alt || m.platform {
                return KeyResult::Ignored;
            }
            match ks.key_char.as_deref() {
                Some(s) if !s.is_empty() && !s.chars().any(char::is_control) => changed(buf.insert(s)),
                _ => KeyResult::Ignored,
            }
        }
        // Printable keys must reach WM_CHAR (the platform input handler).
        _ => KeyResult::Ignored,
    }
}

/// Markers inserted around the selection / composition / caret before reordering for display
/// (bidi class ON, never in typed text in practice), removed again afterwards.
const SEL_A: char = '\u{2E00}';
const SEL_B: char = '\u{2E01}';
const IME_A: char = '\u{2E02}';
const IME_B: char = '\u{2E03}';
const CARET: char = '\u{2E04}';

/// Display text and highlights of one logical line: the line with markers, reordered for
/// display, then the markers turned into highlight ranges.
fn styled(line: &str, sel: Option<Range<usize>>, ime: Option<Range<usize>>, caret: Option<usize>) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let (s, hl, _) = styled_map(line, sel, ime, caret, None);
    (s, hl)
}

/// [`styled`] with an explicit paragraph direction (`None` = from the text) that also returns,
/// for every drawn character, the byte range of `line` it shows (empty for the caret bar and
/// the bidi wrapper: not hittable) — for mouse hit-testing.
fn styled_map(
    line: &str,
    sel: Option<Range<usize>>,
    ime: Option<Range<usize>>,
    caret: Option<usize>,
    dir: Option<bool>,
) -> (String, Vec<(Range<usize>, HighlightStyle)>, Vec<rtl_text::VisChar>) {
    let mut marks: Vec<(usize, char)> = vec![];
    if let Some(r) = sel.filter(|r| !r.is_empty()) {
        marks.push((r.start, SEL_A));
        marks.push((r.end, SEL_B));
    }
    if let Some(r) = ime.filter(|r| !r.is_empty()) {
        marks.push((r.start, IME_A));
        marks.push((r.end, IME_B));
    }
    if let Some(c) = caret {
        marks.push((c, CARET));
    }
    marks.sort_by_key(|m| m.0);
    let mut logical = String::with_capacity(line.len() + 16);
    // Line offset of every byte of `logical` (markers: their insertion point), and where the
    // caret bar was inserted (not hittable).
    let mut lmap: Vec<usize> = Vec::with_capacity(line.len() + 16);
    let mut bar_at: Option<usize> = None;
    let mut last = 0;
    let push_line = |logical: &mut String, lmap: &mut Vec<usize>, a: usize, b: usize| {
        logical.push_str(&line[a..b]);
        lmap.extend(a..b);
    };
    for (at, m) in &marks {
        push_line(&mut logical, &mut lmap, last, *at);
        let p = logical.len();
        logical.push(*m);
        lmap.extend(std::iter::repeat_n(*at, logical.len() - p));
        if *m == CARET {
            bar_at = Some(logical.len());
            logical.push('|');
            lmap.push(*at);
        }
        last = *at;
    }
    push_line(&mut logical, &mut lmap, last, line.len());
    lmap.push(line.len());
    let (visual, vmap) = rtl_text::visual_map(&logical, dir);
    let mut out = String::with_capacity(visual.len());
    let mut map: Vec<rtl_text::VisChar> = Vec::with_capacity(vmap.len());
    let (mut sa, mut sb, mut ia, mut ib, mut cp) = (None, None, None, None, None);
    for vc in &vmap {
        let ch = visual[vc.vis.clone()].chars().next().unwrap_or(' ');
        match ch {
            SEL_A => sa = Some(out.len()),
            SEL_B => sb = Some(out.len()),
            IME_A => ia = Some(out.len()),
            IME_B => ib = Some(out.len()),
            CARET => cp = Some(out.len()),
            c => {
                let a = out.len();
                out.push(c);
                let src = if vc.src.is_empty() || Some(vc.src.start) == bar_at {
                    0..0
                } else {
                    lmap[vc.src.start.min(lmap.len() - 1)]..lmap[vc.src.end.min(lmap.len() - 1)]
                };
                map.push(rtl_text::VisChar { vis: a..out.len(), src, rtl: vc.rtl });
            }
        }
    }
    let mut hl: Vec<(Range<usize>, HighlightStyle)> = vec![];
    if let (Some(a), Some(b)) = (sa, sb) {
        hl.push((a.min(b)..a.max(b), HighlightStyle { background_color: Some(rgba(0x3d7bff66).into()), ..Default::default() }));
    }
    if let (Some(a), Some(b)) = (ia, ib) {
        hl.push((a.min(b)..a.max(b), HighlightStyle { underline: Some(UnderlineStyle { thickness: px(1.), color: Some(rgb(FG).into()), wavy: false }), ..Default::default() }));
    }
    if let Some(p) = cp {
        // The bar sits right after the marker (or right before it in a reversed run).
        let p = if out[p..].starts_with('|') { Some(p) } else { out[..p].ends_with('|').then(|| p - 1) };
        if let Some(p) = p {
            hl.push((p..p + 1, HighlightStyle { color: Some(rgb(ZOOM).into()), font_weight: Some(FontWeight::BOLD), ..Default::default() }));
        }
    }
    hl.retain(|(r, _)| !r.is_empty() && r.end <= out.len());
    hl.sort_by_key(|(r, _)| r.start);
    // Non-overlapping runs only.
    let mut clean: Vec<(Range<usize>, HighlightStyle)> = vec![];
    for (r, s) in hl {
        match clean.last() {
            Some((p, _)) if r.start < p.end => {}
            _ => clean.push((r, s)),
        }
    }
    if out.is_empty() {
        out.push(' ');
    }
    (out, clean, map)
}

/// The content of a field: placeholder (only while empty **and** unfocused), caret, selection
/// highlight, IME underline, right-to-left text in visual order. Text size and colour are
/// inherited. Multi-line buffers wrap; single-line ones stay on one line.
#[allow(dead_code)] // shared API (fields without mouse selection)
pub fn body(buf: &Buffer, placeholder: &str, focused: bool, masked: bool) -> AnyElement {
    body_with(buf, placeholder, focused, masked, None)
}

/// [`body`] that records where its text is drawn in `hits` (mouse caret placement and
/// selection, see [`MouseText`]). Every logical line is drawn piece by wrapped piece.
pub fn body_with(buf: &Buffer, placeholder: &str, focused: bool, masked: bool, hits: Option<&Hits>) -> AnyElement {
    let text = buf.text();
    let ui_rtl = kinora_shell_core::i18n::rtl();
    if let Some(h) = hits {
        h.clear();
        if !(text.is_empty() && buf.marked().is_none()) && !masked {
            return hit_lines(buf, focused, ui_rtl, h);
        }
    }
    if text.is_empty() && buf.marked().is_none() {
        return div()
            .flex()
            .items_center()
            .when(ui_rtl, |d| d.flex_row_reverse())
            .when(focused, |d| d.child(text_caret(15.)))
            .when(!focused, |d| d.child(div().text_color(rgb(FAINT)).whitespace_nowrap().child(t(placeholder))))
            .into_any_element();
    }
    if masked {
        let dots = "•".repeat(text.chars().count().min(48));
        let sel = buf.has_selection();
        let s = if focused && !sel { format!("{dots}|") } else { dots };
        return div()
            .text_color(rgb(FG))
            .whitespace_nowrap()
            .when(focused && sel, |d| d.bg(rgba(0x3d7bff66)))
            .child(s)
            .into_any_element();
    }
    let sel = buf.selection();
    let ime = buf.marked();
    let caret = (focused && sel.is_empty()).then(|| buf.caret());
    let wrap = buf.multiline();
    let sel = if focused { sel } else { buf.caret()..buf.caret() };
    // Right-to-left text without a selection: wrapped paragraph with the caret as a neutral
    // character (bidi places it), so long Arabic text still wraps in reading order.
    if rtl_text::has_rtl(text) && sel.is_empty() && ime.is_none() {
        let mut s = text.to_owned();
        if let Some(c) = caret {
            s.insert(c, '|');
        }
        return if wrap {
            div().w_full().text_color(rgb(FG)).text_right().child(para_auto(s)).into_any_element()
        } else {
            div().flex_none().text_color(rgb(FG)).whitespace_nowrap().child(v_auto(s)).into_any_element()
        };
    }
    // Otherwise one styled text per logical line (highlights for selection / IME / caret).
    let mut lines: Vec<AnyElement> = vec![];
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        let clip = |r: &Range<usize>| -> Option<Range<usize>> {
            let a = r.start.max(start);
            let b = r.end.min(end);
            (a < b).then(|| a - start..b - start)
        };
        let line_sel = clip(&sel);
        let line_ime = ime.as_ref().and_then(clip);
        let line_caret = caret.filter(|c| *c >= start && *c <= end).map(|c| c - start);
        let (s, hl) = styled(line, line_sel, line_ime, line_caret);
        let rtl_line = rtl_text::starts_rtl(line) || (line.is_empty() && ui_rtl);
        lines.push(
            div()
                .when(wrap, |d| d.w_full())
                .when(!wrap, |d| d.flex_none())
                .text_color(rgb(FG))
                .when(rtl_line && wrap, |d| d.text_right())
                .when(!wrap, |d| d.whitespace_nowrap())
                .child(StyledText::new(s).with_highlights(hl))
                .into_any_element(),
        );
        start = end + 1;
    }
    div().flex().flex_col().when(wrap, |d| d.w_full()).children(lines).into_any_element()
}

/// The lines of a non-empty field as hit-testable [`EditLine`]s.
fn hit_lines(buf: &Buffer, focused: bool, ui_rtl: bool, hits: &Hits) -> AnyElement {
    let text = buf.text();
    let sel = buf.selection();
    let ime = buf.marked();
    let caret = (focused && sel.is_empty()).then(|| buf.caret());
    let wrap = buf.multiline();
    let sel = if focused { sel } else { buf.caret()..buf.caret() };
    let field_rtl = text_rtl(buf);
    let mut lines: Vec<AnyElement> = vec![];
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        let clip = |r: &Range<usize>| -> Option<Range<usize>> {
            let a = r.start.max(start);
            let b = r.end.min(end);
            (a < b).then(|| a - start..b - start)
        };
        let rtl = if wrap { rtl_text::starts_rtl(line) || (line.is_empty() && ui_rtl) } else { field_rtl };
        let el = EditLine {
            text: line.to_owned(),
            base: start,
            sel: clip(&sel),
            ime: ime.as_ref().and_then(clip),
            caret: caret.filter(|c| *c >= start && *c <= end).map(|c| c - start),
            wrap,
            rtl,
            hits: hits.clone(),
            state: Default::default(),
        };
        lines.push(div().when(wrap, |d| d.w_full()).when(!wrap, |d| d.flex_none().whitespace_nowrap()).text_color(rgb(FG)).child(el).into_any_element());
        start = end + 1;
    }
    div().flex().flex_col().when(wrap, |d| d.w_full()).children(lines).into_any_element()
}

// ================================================================================================
// Mouse: caret placement, drag selection, double click = word, triple click = line
// ================================================================================================

/// One drawn piece of text (a wrapped part of a logical line) and how to map points into it.
struct HitPiece {
    origin: Point<Pixels>,
    height: Pixels,
    line: ShapedLine,
    map: Vec<rtl_text::VisChar>,
    /// Buffer offset of the piece's first byte.
    base: usize,
    /// Buffer offset just past the piece (its last caret position).
    end: usize,
}

/// Hit-test data of a field's drawn text: filled while painting ([`body_with`]), read by the
/// mouse handlers ([`MouseText`]).
#[derive(Clone, Default)]
pub struct Hits(std::rc::Rc<std::cell::RefCell<Vec<HitPiece>>>);

impl Hits {
    pub fn new() -> Hits {
        Hits::default()
    }

    fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    /// Buffer position under `pos`: (caret boundary nearest to the point, start of the character
    /// under it). `None` when nothing is drawn (empty field).
    pub fn at(&self, pos: Point<Pixels>) -> Option<(usize, usize)> {
        let pieces = self.0.borrow();
        // The piece on that row (else the nearest row); on a row, the nearest piece.
        let mut best: Option<(&HitPiece, f32)> = None;
        for p in pieces.iter() {
            let top = p.origin.y;
            let bottom = p.origin.y + p.height;
            let dy = if pos.y < top {
                f32::from(top - pos.y)
            } else if pos.y >= bottom {
                f32::from(pos.y - bottom) + 0.01
            } else {
                0.0
            };
            let left = p.origin.x;
            let right = p.origin.x + p.line.width;
            let dx = if pos.x < left {
                f32::from(left - pos.x)
            } else if pos.x > right {
                f32::from(pos.x - right)
            } else {
                0.0
            };
            let d = dy * 1000.0 + dx;
            if best.is_none_or(|(_, b)| d < b) {
                best = Some((p, d));
            }
        }
        let (p, _) = best?;
        Some(piece_hit(p, pos.x - p.origin.x))
    }
}

/// (caret boundary, character start) at `x` (relative to the piece's left edge).
fn piece_hit(p: &HitPiece, x: Pixels) -> (usize, usize) {
    let real: Vec<usize> = (0..p.map.len()).filter(|&k| !p.map[k].src.is_empty()).collect();
    let Some(&last) = real.last() else { return (p.base, p.base) };
    if x >= p.line.width {
        // Past the right edge: the rightmost character's outer side.
        let vc = &p.map[last];
        let b = if vc.rtl { vc.src.start } else { vc.src.end };
        return ((p.base + b).min(p.end), p.base + vc.src.start);
    }
    let vi = p.line.index_for_x(x.max(px(0.))).unwrap_or(0);
    // The drawn character containing that byte, or the nearest real one.
    let k = p.map.iter().position(|m| m.vis.start <= vi && vi < m.vis.end).unwrap_or(0);
    let k = real.iter().copied().min_by_key(|&r| (r as isize - k as isize).unsigned_abs()).unwrap_or(k);
    let vc = &p.map[k];
    let x0 = p.line.x_for_index(vc.vis.start);
    let x1 = p.line.x_for_index(vc.vis.end).max(x0);
    let left_half = x < (x0 + x1) / 2.;
    let b = if vc.rtl == left_half { vc.src.end } else { vc.src.start };
    ((p.base + b).min(p.end), p.base + vc.src.start)
}

/// Unit of a mouse selection: plain drag, word (after a double click), line (triple click).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unit {
    Char,
    Word,
    Line,
}

/// Mouse selection state of a field (between press and release).
#[derive(Clone, Default)]
pub struct MouseSel {
    drag: Option<(Unit, Range<usize>)>,
}

impl MouseSel {
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }
    pub fn end(&mut self) {
        self.drag = None;
    }
}

/// The range a press / drag of `unit` covers at `(boundary, char)`.
fn unit_range(buf: &Buffer, unit: Unit, b: usize, ch: usize) -> Range<usize> {
    match unit {
        Unit::Char => b..b,
        Unit::Word => buf.word_at(ch),
        Unit::Line if buf.multiline() => buf.line_at(ch),
        Unit::Line => 0..buf.text().len(),
    }
}

/// A press at `(boundary, char)` (from [`Hits::at`]): 1 click places the caret (Shift: extends
/// the selection), 2 select the word under the pointer, 3 the line (single-line fields:
/// everything); a drag that follows extends by that unit.
pub fn press_at(buf: &mut Buffer, ms: &mut MouseSel, b: usize, ch: usize, clicks: usize, shift: bool) {
    buf.unmark();
    let unit = match clicks {
        0 | 1 => Unit::Char,
        2 => Unit::Word,
        _ => Unit::Line,
    };
    if shift && unit == Unit::Char {
        let sel = buf.selection();
        let anchor = if buf.caret() == sel.start { sel.end } else { sel.start };
        buf.select_range(anchor, b);
        ms.drag = Some((Unit::Char, anchor..anchor));
        return;
    }
    let r = unit_range(buf, unit, b, ch);
    buf.select_range(r.start, r.end);
    ms.drag = Some((unit, r));
}

/// [`press_at`] at a window position.
pub fn press(buf: &mut Buffer, hits: &Hits, ms: &mut MouseSel, pos: Point<Pixels>, clicks: usize, shift: bool) {
    match hits.at(pos) {
        Some((b, ch)) => press_at(buf, ms, b, ch, clicks, shift),
        // Nothing drawn as text (empty or masked field): double click selects everything.
        None if clicks >= 2 => {
            buf.select_all();
            ms.end();
        }
        None => {
            let end = buf.text().len();
            press_at(buf, ms, end, end, 1, shift);
        }
    }
}

/// The pointer moved to `(boundary, char)` with the button held: extend from the press by its
/// unit. True when the selection changed.
pub fn drag_to(buf: &mut Buffer, ms: &MouseSel, b: usize, ch: usize) -> bool {
    let Some((unit, origin)) = ms.drag.clone() else { return false };
    let r = unit_range(buf, unit, b, ch);
    let (before, caret) = (buf.selection(), buf.caret());
    if r.start < origin.start {
        buf.select_range(origin.end, r.start);
    } else {
        buf.select_range(origin.start, r.end.max(origin.end));
    }
    before != buf.selection() || caret != buf.caret()
}

/// [`drag_to`] at a window position.
pub fn drag(buf: &mut Buffer, hits: &Hits, ms: &MouseSel, pos: Point<Pixels>) -> bool {
    match hits.at(pos) {
        Some((b, ch)) => drag_to(buf, ms, b, ch),
        None => false,
    }
}

/// An entity with an editable [`Buffer`] that takes mouse selection ([`mouse_text`]).
pub trait MouseText: 'static + Sized {
    /// The buffer, its drawn text and the mouse state.
    fn mouse_parts(&mut self) -> (&mut Buffer, &Hits, &mut MouseSel);
    /// A press on the field: focus it.
    fn mouse_focus(&mut self, window: &mut Window, cx: &mut Context<Self>);
}

/// Mouse selection for a field's root element: press / Shift+press / double / triple click, and
/// dragging — also outside the field, through window-level listeners registered by the returned
/// canvas (add it as a child of the field). `stop`: the press does not reach the parents.
pub fn mouse_text<V: MouseText>(el: Stateful<Div>, stop: bool, cx: &mut Context<V>) -> (Stateful<Div>, impl IntoElement) {
    let el = el.on_mouse_down(
        MouseButton::Left,
        cx.listener(move |v: &mut V, ev: &MouseDownEvent, window, cx| {
            v.mouse_focus(window, cx);
            let (buf, hits, ms) = v.mouse_parts();
            press(buf, hits, ms, ev.position, ev.click_count, ev.modifiers.shift);
            if stop {
                cx.stop_propagation();
            }
            cx.notify();
        }),
    );
    let entity = cx.entity().downgrade();
    let watch = canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let e = entity.clone();
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Bubble {
                    return;
                }
                let _ = e.update(cx, |v, cx| {
                    let (buf, hits, ms) = v.mouse_parts();
                    if !ms.dragging() {
                        return;
                    }
                    if ev.pressed_button != Some(MouseButton::Left) {
                        ms.end();
                        return;
                    }
                    if drag(buf, hits, ms, ev.position) {
                        cx.notify();
                    }
                });
            });
            let e = entity.clone();
            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    let _ = e.update(cx, |v, _| v.mouse_parts().2.end());
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    (el, watch)
}

/// One logical line of a field, drawn wrapped piece by piece so every piece can be hit-tested:
/// wrapped in logical order, each piece put in visual order on its own (right-to-left lines keep
/// their reading order across rows), selection / IME / caret highlighted.
struct EditLine {
    text: String,
    base: usize,
    sel: Option<Range<usize>>,
    ime: Option<Range<usize>>,
    caret: Option<usize>,
    wrap: bool,
    rtl: bool,
    hits: Hits,
    state: std::rc::Rc<std::cell::RefCell<Option<EditLineState>>>,
}

struct EditLineState {
    /// (shaped piece, its map, piece start in the line, piece end)
    pieces: Vec<(ShapedLine, Vec<rtl_text::VisChar>, usize, usize)>,
    line_height: Pixels,
}

impl IntoElement for EditLine {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for EditLine {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _id: Option<&GlobalElementId>, _iid: Option<&InspectorElementId>, window: &mut Window, _cx: &mut App) -> (LayoutId, ()) {
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = style.line_height.to_pixels(font_size.into(), window.rem_size());
        let text = self.text.clone();
        let (sel, ime, caret, wrap, rtl) = (self.sel.clone(), self.ime.clone(), self.caret, self.wrap, self.rtl);
        let state = self.state.clone();
        let mut layout_style = Style::default();
        if wrap {
            layout_style.size.width = relative(1.).into();
        }
        let id = window.request_measured_layout(layout_style, move |known, available, window, cx| {
            let wrap_width = if wrap {
                known.width.or(match available.width {
                    AvailableSpace::Definite(x) => Some(x),
                    _ => None,
                })
            } else {
                None
            };
            // Wrap in logical order.
            let mut bounds: Vec<(usize, usize)> = vec![];
            match wrap_width {
                Some(w) if !text.is_empty() => {
                    let mut wrapper = cx.text_system().line_wrapper(style.font(), font_size);
                    let mut start = 0;
                    for b in wrapper.wrap_line(&[LineFragment::text(&text)], w) {
                        let ix = b.ix;
                        if ix > start && ix <= text.len() && text.is_char_boundary(ix) {
                            bounds.push((start, ix));
                            start = ix;
                        }
                    }
                    bounds.push((start, text.len()));
                }
                _ => bounds.push((0, text.len())),
            }
            let clip = |r: &Range<usize>, a: usize, b: usize| -> Option<Range<usize>> {
                let s = r.start.max(a);
                let e = r.end.min(b);
                (s < e).then(|| s - a..e - a)
            };
            let n = bounds.len();
            let mut pieces = Vec::with_capacity(n);
            let mut size: Size<Pixels> = Size::default();
            for (i, (a, b)) in bounds.into_iter().enumerate() {
                let last = i + 1 == n;
                let piece = &text[a..b];
                let psel = sel.as_ref().and_then(|r| clip(r, a, b));
                let pime = ime.as_ref().and_then(|r| clip(r, a, b));
                // The caret belongs to the piece it is in (at a wrap point: the next piece).
                let pcaret = caret.filter(|c| *c >= a && (*c < b || last)).map(|c| c - a);
                let (s, hl, map) = styled_map(piece, psel, pime, pcaret, Some(rtl));
                let mut runs: Vec<TextRun> = vec![];
                let mut ix = 0;
                for (r, h) in &hl {
                    if ix < r.start {
                        runs.push(style.to_run(r.start - ix));
                    }
                    runs.push(style.clone().highlight(*h).to_run(r.len()));
                    ix = r.end;
                }
                if ix < s.len() {
                    runs.push(style.to_run(s.len() - ix));
                }
                let shaped = window.text_system().shape_line(SharedString::from(s), font_size, &runs, None);
                size.width = size.width.max(shaped.width);
                size.height += line_height;
                pieces.push((shaped, map, a, b));
            }
            if let Some(w) = wrap_width {
                size.width = w;
            }
            size.width = size.width.ceil();
            *state.borrow_mut() = Some(EditLineState { pieces, line_height });
            size
        });
        (id, ())
    }

    fn prepaint(&mut self, _id: Option<&GlobalElementId>, _iid: Option<&InspectorElementId>, _b: Bounds<Pixels>, _: &mut (), _w: &mut Window, _cx: &mut App) {}

    fn paint(&mut self, _id: Option<&GlobalElementId>, _iid: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        let state = self.state.borrow();
        let Some(s) = state.as_ref() else { return };
        let mut y = bounds.origin.y;
        let mut hits = self.hits.0.borrow_mut();
        for (line, map, a, b) in &s.pieces {
            let x = if self.rtl && self.wrap { bounds.origin.x + bounds.size.width - line.width } else { bounds.origin.x };
            let origin = point(x, y);
            let _ = line.paint_background(origin, s.line_height, window, cx);
            let _ = line.paint(origin, s.line_height, window, cx);
            hits.push(HitPiece { origin, height: s.line_height, line: line.clone(), map: map.clone(), base: self.base + a, end: self.base + b });
            y += s.line_height;
        }
    }
}

/// Single-line field content for a row (inside [`field_shell`]): takes the remaining width (`flex_1`), one line, clipped, right-aligned for RTL text.
pub fn line_field(buf: &Buffer, placeholder: &str, focused: bool, size: f32) -> Div {
    line_field_with(buf, placeholder, focused, size, None)
}

/// [`line_field`] recording its drawn text in `hits` (see [`body_with`]).
pub fn line_field_with(buf: &Buffer, placeholder: &str, focused: bool, size: f32, hits: Option<&Hits>) -> Div {
    let rtl = text_rtl(buf);
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .items_center()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_size(px(size))
        .when(rtl, |d| d.justify_end())
        .child(body_with(buf, placeholder, focused, false, hits))
}

/// UI text (logical) with some byte ranges highlighted (search matches), in visual order for the
/// UI direction; the highlight follows the characters through the right-to-left reordering.
pub fn highlighted(text: &str, ranges: &[Range<usize>], style: HighlightStyle) -> StyledText {
    let dir = kinora_shell_core::i18n::rtl().then_some(true);
    let (vis, map) = rtl_text::visual_map(text, dir);
    let mut hl: Vec<(Range<usize>, HighlightStyle)> = vec![];
    if !ranges.is_empty() {
        for vc in &map {
            let on = !vc.src.is_empty() && ranges.iter().any(|r| vc.src.start < r.end && r.start < vc.src.end);
            if !on {
                continue;
            }
            match hl.last_mut() {
                Some((r, _)) if r.end == vc.vis.start => r.end = vc.vis.end,
                _ => hl.push((vc.vis.clone(), style)),
            }
        }
    }
    StyledText::new(vis).with_highlights(hl)
}

/// A search box (magnifier + [`line_field`]) drawn from a [`Buffer`]: the shared look of every
/// search field; the owner edits it in its key handler ([`apply_key`] with `typed = true`).
pub fn search_line(buf: &Buffer, placeholder: &str, focused: bool) -> Div {
    field_shell(focused).child(icon("search", 14., if focused { FG } else { MUTED })).child(line_field(buf, placeholder, focused, 13.))
}

/// A buffer holding `text` (caret at the end).
pub fn buffer(text: &str, multiline: bool) -> Buffer {
    let mut b = Buffer::new(multiline);
    b.set_text(text);
    b
}

/// `EntityInputHandler` for an entity whose editing state is a [`Buffer`] field: typed text and
/// IME compositions go to the buffer; `$changed(&mut self, cx)` is called when the text changed.
macro_rules! impl_buffer_input_handler {
    ($ty:ty, $buf:ident, $changed:ident) => {
        impl gpui::EntityInputHandler for $ty {
            fn text_for_range(
                &mut self,
                range: std::ops::Range<usize>,
                adjusted: &mut Option<std::ops::Range<usize>>,
                _w: &mut gpui::Window,
                _cx: &mut gpui::Context<Self>,
            ) -> Option<String> {
                let r = self.$buf.resolve(Some(range));
                *adjusted = Some(self.$buf.range_to_utf16(&r));
                Some(self.$buf.text()[r].to_owned())
            }

            fn selected_text_range(&mut self, _ignore_disabled_input: bool, _w: &mut gpui::Window, _cx: &mut gpui::Context<Self>) -> Option<gpui::UTF16Selection> {
                let r = self.$buf.selection();
                let reversed = self.$buf.caret() < r.end && !r.is_empty();
                Some(gpui::UTF16Selection { range: self.$buf.range_to_utf16(&r), reversed })
            }

            fn marked_text_range(&self, _w: &mut gpui::Window, _cx: &mut gpui::Context<Self>) -> Option<std::ops::Range<usize>> {
                self.$buf.marked().map(|r| self.$buf.range_to_utf16(&r))
            }

            fn unmark_text(&mut self, _w: &mut gpui::Window, _cx: &mut gpui::Context<Self>) {
                self.$buf.unmark();
            }

            fn replace_text_in_range(&mut self, range: Option<std::ops::Range<usize>>, text: &str, _w: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
                if self.$buf.replace(range, text) {
                    self.$changed(cx);
                }
                cx.notify();
            }

            fn replace_and_mark_text_in_range(
                &mut self,
                range: Option<std::ops::Range<usize>>,
                new_text: &str,
                _sel: Option<std::ops::Range<usize>>,
                _w: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) {
                self.$buf.replace_and_mark(range, new_text);
                cx.notify();
            }

            fn bounds_for_range(
                &mut self,
                _range: std::ops::Range<usize>,
                element_bounds: gpui::Bounds<gpui::Pixels>,
                _w: &mut gpui::Window,
                _cx: &mut gpui::Context<Self>,
            ) -> Option<gpui::Bounds<gpui::Pixels>> {
                Some(element_bounds)
            }

            fn character_index_for_point(&mut self, _point: gpui::Point<gpui::Pixels>, _w: &mut gpui::Window, _cx: &mut gpui::Context<Self>) -> Option<usize> {
                None
            }
        }
    };
}
pub(crate) use impl_buffer_input_handler;

/// The invisible canvas that registers an entity as the platform input handler of its field.
pub fn input_canvas<V: EntityInputHandler>(focus: &FocusHandle, entity: Entity<V>) -> impl IntoElement {
    let focus = focus.clone();
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            window.handle_input(&focus, ElementInputHandler::new(bounds, entity.clone()), cx);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{buffer, drag_to, press_at, styled, styled_map, MouseSel};

    #[test]
    fn styled_map_points_back_to_the_line() {
        // Caret bar and LTR text: the bar is not hittable, letters map to themselves.
        let (s, _, map) = styled_map("ab", None, None, Some(1), None);
        assert_eq!(s, "a|b");
        let srcs: Vec<_> = map.iter().map(|m| m.src.clone()).collect();
        assert_eq!(srcs, vec![0..1, 0..0, 1..2]);
        // Arabic with a selection: every drawn letter maps to its logical bytes, right to left.
        let line = "سلم كتب";
        let (_, _, map) = styled_map(line, Some(0..6), None, None, None);
        let letters: Vec<&str> = map.iter().filter(|m| !m.src.is_empty()).map(|m| &line[m.src.clone()]).collect();
        assert_eq!(letters, vec!["ب", "ت", "ك", " ", "م", "ل", "س"]);
    }

    #[test]
    fn mouse_word_line_and_drag() {
        let mut b = buffer("one two three\nfour five", true);
        let mut ms = MouseSel::default();
        // Double click in "two", then drag into "three": extends by whole words.
        press_at(&mut b, &mut ms, 5, 5, 2, false);
        assert_eq!(b.selected_text(), "two");
        assert!(drag_to(&mut b, &ms, 10, 10));
        assert_eq!(b.selected_text(), "two three");
        // Dragging back before the word keeps the word and extends to the left.
        drag_to(&mut b, &ms, 1, 1);
        assert_eq!(b.selected_text(), "one two");
        // Triple click: the line; single click: caret; Shift+click extends.
        press_at(&mut b, &mut ms, 16, 16, 3, false);
        assert_eq!(b.selected_text(), "four five");
        press_at(&mut b, &mut ms, 4, 4, 1, false);
        assert!(!b.has_selection());
        press_at(&mut b, &mut ms, 13, 13, 1, true);
        assert_eq!(b.selected_text(), "two three");
        // Single-line field: triple click selects everything.
        let mut s = buffer("a b c", false);
        press_at(&mut s, &mut ms, 2, 2, 3, false);
        assert_eq!(s.selected_text(), "a b c");
    }

    #[test]
    fn selection_highlight_and_caret_markers() {
        let (s, hl) = styled("hello", Some(1..3), None, None);
        assert_eq!(s, "hello");
        assert_eq!(hl.len(), 1);
        assert_eq!(hl[0].0, 1..3);
        let (s, hl) = styled("ab", None, None, Some(1));
        assert_eq!(s, "a|b");
        assert_eq!(hl[0].0, 1..2);
    }

    #[test]
    fn select_all_then_backspace_clears() {
        let mut b = buffer("Kinora search", false);
        b.select_all();
        assert!(b.backspace(false));
        assert_eq!(b.text(), "");
        let mut b = buffer("abc def", false);
        b.home(false, false);
        b.right(true, true); // Ctrl+Shift+Right selects the word
        assert_eq!(b.selected_text(), "abc");
        assert!(b.insert("x"));
        assert_eq!(b.text(), "x def");
    }
}
