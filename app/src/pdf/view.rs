//! Drawing of the reader window: top bar, search bar, sidebars, the continuous page view with
//! its overlays (search hits, annotations, selection, clip rectangle), the floating selection
//! toolbar and the context menu. Pages are never mirrored; the chrome is mirrored in RTL.

use super::reader::*;
use crate::rtl_text::{t, tf, v};
use crate::theme::*;
use crate::titlebar::{self, TitleDrag};
use gpui::prelude::*;
use gpui::*;
use kinora_pdf::ai::Action;
use kinora_pdf::geom::{self, NRect};
use kinora_pdf::store::{Color, Kind};
use kinora_shell_core::{i18n, tr};

pub(super) fn rtl() -> bool {
    i18n::rtl()
}

/// Horizontal row, mirrored in RTL.
pub(super) fn hrow() -> Div {
    let d = div().flex().items_center();
    if rtl() {
        d.flex_row_reverse()
    } else {
        d.flex_row()
    }
}

fn rgba_of(c: u32, a: u8) -> Rgba {
    rgba((c << 8) | a as u32)
}

pub(super) fn small_btn(id: impl Into<ElementId>, label: SharedString, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .h(px(28.))
        .rounded(px(7.))
        .text_size(px(12.))
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(RAISE2)).text_color(rgb(FG)))
        .when(!active, |d| d.text_color(rgb(MUTED)).hover(|s| s.bg(rgb(RAISE)).text_color(rgb(FG))))
        .child(label)
}

pub(super) fn tool_icon(id: impl Into<ElementId>, name: &str, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(30.))
        .rounded(px(7.))
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(RAISE2)))
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(icon(name, 15., if active { FG } else { MUTED }))
}

/// Origin (viewport coordinates) of a `w` × `h` popover wanted at `(x, y)`, moved so that it
/// lies fully inside the `vw` × `vh` page area with an 8 px margin (pinned to the top-left when
/// it is larger than the area).
pub(super) fn popover_origin(x: f32, y: f32, w: f32, h: f32, vw: f32, vh: f32) -> (f32, f32) {
    const M: f32 = 8.0;
    (x.min(vw - w - M).max(M), y.min(vh - h - M).max(M))
}

/// Width (px) the selection toolbar needs on one row; a narrower page area gets two rows.
const BAR_ONE_ROW_W: f32 = 700.0;

/// Invisible canvas recording the size of its parent (absolute, full size) into `cell`.
fn measure_size(cell: std::rc::Rc<std::cell::Cell<Option<Size<Pixels>>>>) -> impl IntoElement {
    canvas(
        move |b, window, _| {
            if cell.get() != Some(b.size) {
                cell.set(Some(b.size));
                window.on_next_frame(|w, _| w.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// A reader popover (selection toolbar, right-click menu) in the window's top layer: drawn after
/// every panel (so never under the notes / AI panel and not clipped by the page area) at
/// viewport position `(x, y)`, kept inside the window.
fn top_layer(vp: Bounds<Pixels>, x: f32, y: f32, el: impl IntoElement) -> AnyElement {
    deferred(anchored().position(point(vp.origin.x + px(x), vp.origin.y + px(y))).snap_to_window_with_margin(px(8.)).child(el)).with_priority(2).into_any_element()
}

pub(super) fn color_dot(id: impl Into<ElementId>, c: Color, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(18.))
        .rounded_full()
        .bg(rgb(c.rgb()))
        .border_2()
        .border_color(rgb(if selected { FG } else { PANEL }))
        .cursor_pointer()
}

fn sep() -> Div {
    div().flex_none().w(px(1.)).h(px(20.)).bg(rgb(LINE))
}

/// Invisible canvas that records the viewport bounds and schedules a redraw when they change.
fn measure(cell: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement {
    canvas(
        move |b, window, _| {
            if cell.get() != Some(b) {
                cell.set(Some(b));
                window.on_next_frame(|w, _| w.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

impl PdfReader {
    fn top_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.page_count();
        let cur = self.current_page() + 1;
        let zoom_label = format!("{}%", (self.zoom * 100.0).round() as i32);
        let left_on = self.left;
        let right_on = self.right;
        let tools = hrow()
            .flex_none()
            .gap(px(2.))
            .child(tool_icon("pdf-thumbs", "image", left_on == Some(LeftTab::Thumbs)).on_press(cx.listener(|r, _, _, cx| {
                r.left = if r.left == Some(LeftTab::Thumbs) { None } else { Some(LeftTab::Thumbs) };
                cx.notify();
            })))
            .child(tool_icon("pdf-outline", "file", left_on == Some(LeftTab::Outline)).on_press(cx.listener(|r, _, _, cx| {
                r.left = if r.left == Some(LeftTab::Outline) { None } else { Some(LeftTab::Outline) };
                cx.notify();
            })))
            .child(sep())
            .child(tool_icon("pdf-zoom-out", "minus", false).on_press(cx.listener(|r, _, _, cx| {
                let z = geom::zoom_out(r.zoom);
                r.set_zoom(z, None, cx)
            })))
            .child(small_btn("pdf-zoom-100", zoom_label.into(), false).min_w(px(48.)).justify_center().on_click(cx.listener(|r, _, _, cx| r.set_zoom(1.0, None, cx))))
            .child(tool_icon("pdf-zoom-in", "plus", false).on_press(cx.listener(|r, _, _, cx| {
                let z = geom::zoom_in(r.zoom);
                r.set_zoom(z, None, cx)
            })))
            .child(small_btn("pdf-fit-w", t("Fit width"), self.fit == Fit::Width).on_click(cx.listener(|r, _, _, cx| r.set_fit(Fit::Width, cx))))
            .child(small_btn("pdf-fit-p", t("Fit page"), self.fit == Fit::Page).on_click(cx.listener(|r, _, _, cx| r.set_fit(Fit::Page, cx))))
            .child(sep())
            .child(tool_icon("pdf-clip", "scissors", self.clip_mode).on_press(cx.listener(|r, _, _, cx| {
                r.clip_mode = !r.clip_mode;
                r.sel = None;
                cx.notify();
            })))
            .child(tool_icon("pdf-search", "search", self.search_open).on_press(cx.listener(|r, _, window, cx| {
                if r.search_open {
                    r.close_search(cx)
                } else {
                    r.open_search(window, cx)
                }
            })))
            .child(tool_icon("pdf-notes", "pdf-note", right_on == Some(RightTab::Notes)).on_press(cx.listener(|r, _, _, cx| {
                r.right = if r.right == Some(RightTab::Notes) { None } else { Some(RightTab::Notes) };
                cx.notify();
            })))
            .child(tool_icon("pdf-ai", "sparkle", right_on == Some(RightTab::Ai)).on_press(cx.listener(|r, _, _, cx| {
                r.right = if r.right == Some(RightTab::Ai) { None } else { Some(RightTab::Ai) };
                cx.notify();
            })));
        let title = hrow()
            .gap(px(10.))
            .flex_1()
            .min_w_0()
            .h_full()
            .px(px(14.))
            .when(NATIVE_WINDOW_BUTTONS && !rtl(), |d| d.pl(px(TITLEBAR_PAD_LEFT)))
            .title_drag()
            .child(img(logo()).size(px(20.)))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(self.name.clone())))
            .when(n > 0, |d| d.child(div().flex_none().text_size(px(12.)).text_color(rgb(MUTED)).child(tf!("Page %d of %d", cur, n))));
        let win = hrow()
            .flex_none()
            .when(NATIVE_WINDOW_BUTTONS, |d| d.hidden())
            .child(icon_button("pdf-wmin", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, w, _| w.minimize_window())))
            .child(icon_button("pdf-wmax", "area", 13.).window_control_area(WindowControlArea::Max).on_click(cx.listener(|_, _, w, _| titlebar::toggle_maximize(w))))
            .child(icon_button("pdf-wclose", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|_, _, w, _| w.remove_window())));
        hrow().h(px(46.)).flex_none().gap(px(6.)).px(px(4.)).border_b_1().border_color(rgb(LINE)).bg(rgb(PANEL)).child(title).child(tools).child(sep()).child(win)
    }

    fn search_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (done, total, finished) = {
            let d = self.doc();
            (d.done, d.pages.len(), d.finished)
        };
        let count = if self.searched.0.is_empty() {
            SharedString::default()
        } else if self.hits.is_empty() {
            t("No matches")
        } else {
            tf!("%d of %d", self.hit + 1, self.hits.len())
        };
        hrow()
            .flex_none()
            .gap(px(8.))
            .px(px(12.))
            .py(px(6.))
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(div().w(px(300.)).child(self.search.clone()))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(count))
            .child(tool_icon("pdf-prev-hit", "chevron", false).on_press(cx.listener(|r, _, _, cx| r.next_hit(-1, cx))))
            .child(tool_icon("pdf-next-hit", "chevron", false).on_press(cx.listener(|r, _, _, cx| r.next_hit(1, cx))))
            .when(!finished && total > 0, |d| d.child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(tf!("Reading text… %d / %d pages", done, total))))
            .child(div().flex_1())
            .child(tool_icon("pdf-close-search", "x", false).on_press(cx.listener(|r, _, _, cx| r.close_search(cx))))
    }

    fn left_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        match self.left {
            Some(LeftTab::Thumbs) => self.thumbs_panel(cx).into_any_element(),
            Some(LeftTab::Outline) => self.outline_panel(cx).into_any_element(),
            None => div().into_any_element(),
        }
    }

    /// Range of thumbnails visible in the sidebar (± a few).
    pub(super) fn thumb_range(&self) -> std::ops::Range<usize> {
        if self.left != Some(LeftTab::Thumbs) || self.sizes.is_empty() {
            return 0..0;
        }
        let off = -f32::from(self.thumb_scroll.offset().y);
        let (_, vh) = self.vp_size();
        let mut y = 8.0;
        let mut a = None;
        let mut b = self.sizes.len();
        for (i, (w, h)) in self.sizes.iter().enumerate() {
            let th = THUMB_W * h / w.max(1.0) + 30.0;
            if a.is_none() && y + th >= off - 200.0 {
                a = Some(i);
            }
            if y > off + vh + 300.0 {
                b = i;
                break;
            }
            y += th;
        }
        a.unwrap_or(0)..b
    }

    fn thumbs_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let cur = self.current_page();
        let range = self.thumb_range();
        let items = self.sizes.iter().enumerate().map(|(i, (w, h))| {
            let th = THUMB_W * h / w.max(1.0);
            let image = if range.contains(&i) { self.thumbs.get(&(i as u32)).cloned() } else { None };
            div()
                .id(("pdf-thumb", i))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .py(px(4.))
                .cursor_pointer()
                .on_click(cx.listener(move |r, _, _, cx| r.go_to_page(i, cx)))
                .child(
                    div()
                        .w(px(THUMB_W))
                        .h(px(th))
                        .bg(rgb(0xffffff))
                        .rounded(px(2.))
                        .border_2()
                        .border_color(rgb(if i == cur { ZOOM } else { LINE }))
                        .overflow_hidden()
                        .when_some(image, |d, im| d.child(img(ImageSource::Render(im)).size_full())),
                )
                .child(div().text_size(px(11.)).text_color(rgb(if i == cur { FG } else { MUTED })).child(format!("{}", i + 1)))
        });
        div()
            .id("pdf-thumbs")
            .w(px(152.))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .track_scroll(&self.thumb_scroll)
            .bg(rgb(PANEL))
            .border_color(rgb(LINE))
            .when(rtl(), |d| d.border_l_1())
            .when(!rtl(), |d| d.border_r_1())
            .py(px(8.))
            .on_scroll_wheel(cx.listener(|_, _, _, cx| cx.notify()))
            .children(items)
    }

    fn outline_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let d = self.doc();
        let cur = self.current_page() as u32;
        let current_idx = d.outline.iter().rposition(|o| o.page.is_some_and(|p| p <= cur));
        let rows: Vec<AnyElement> = d
            .outline
            .iter()
            .enumerate()
            .map(|(i, o)| {
                let page = o.page;
                let y = o.y;
                let indent = 10.0 + o.depth.min(6) as f32 * 12.0;
                div()
                    .id(("pdf-ol", i))
                    .w_full()
                    .flex()
                    .when(rtl(), |d| d.flex_row_reverse().pr(px(indent)).pl(px(8.)))
                    .when(!rtl(), |d| d.pl(px(indent)).pr(px(8.)))
                    .items_center()
                    .gap(px(6.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(Some(i) == current_idx, |d| d.bg(rgb(RAISE)))
                    .hover(|s| s.bg(rgb(RAISE2)))
                    .on_click(cx.listener(move |r, _, _, cx| {
                        if let Some(p) = page {
                            r.scroll_to_page(p as usize, y.unwrap_or(0.0), if y.is_some() { 24.0 } else { geom::GAP });
                            r.index.prioritize(p as usize);
                            cx.notify();
                        }
                    }))
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(if o.depth == 0 { FG } else { MUTED })).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para_auto(o.title.clone())))
                    .when_some(page, |d, p| d.child(div().flex_none().text_size(px(11.)).text_color(rgb(FAINT)).child(format!("{}", p + 1))))
                    .into_any_element()
            })
            .collect();
        let empty = rows.is_empty();
        let finished = d.finished;
        drop(d);
        div()
            .id("pdf-outline")
            .w(px(250.))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .track_scroll(&self.outline_scroll)
            .bg(rgb(PANEL))
            .border_color(rgb(LINE))
            .when(rtl(), |d| d.border_l_1())
            .when(!rtl(), |d| d.border_r_1())
            .p(px(8.))
            .child(div().px(px(6.)).pb(px(6.)).child(label(t("Contents"))))
            .when(empty, |d| d.child(div().px(px(6.)).text_size(px(12.)).text_color(rgb(FAINT)).child(if finished { t("This document has no outline.") } else { t("Reading…") })))
            .children(rows)
    }

    // ============================================================================================
    // The page view
    // ============================================================================================

    fn page_element(&self, i: usize, cx: &mut Context<Self>) -> AnyElement {
        let (x, y, w, h) = self.layout.pages[i];
        let (sx, sy) = self.scroll;
        let full = geom::render_width(w, self.scale);
        let image = self.page_image(i, full.min(MAX_FULL));
        let detail = self.detail.get(&(i as u32)).filter(|(_, pw, _)| (*pw as f32 - full as f32).abs() <= full as f32 * 0.02).map(|(r, _, im)| (*r, im.clone()));
        let mut overlays: Vec<AnyElement> = Vec::new();
        let rect_div = |r: &NRect| div().absolute().left(px(r.x0 * w)).top(px(r.y0 * h)).w(px((r.w() * w).max(1.0))).h(px((r.h() * h).max(1.0)));
        // Annotations.
        if let Some(s) = &self.store {
            let flash = self.flash.map(|f| f.0);
            for a in s.on_page(i as u32) {
                let c = a.color.rgb();
                let fl = flash == Some(a.id);
                match a.kind {
                    Kind::Highlight => {
                        for r in &a.rects {
                            overlays.push(rect_div(r).bg(rgba_of(c, if fl { 0x99 } else { 0x5c })).into_any_element());
                        }
                    }
                    Kind::Underline | Kind::Strike => {
                        for r in &a.rects {
                            let th = (r.h() * h * 0.09).clamp(1.2, 3.0);
                            let top = if a.kind == Kind::Underline { r.y1 * h - th } else { (r.y0 + r.y1) * 0.5 * h - th * 0.5 };
                            overlays.push(div().absolute().left(px(r.x0 * w)).top(px(top)).w(px(r.w() * w)).h(px(th)).bg(rgb(c)).into_any_element());
                            if fl {
                                overlays.push(rect_div(r).bg(rgba_of(c, 0x40)).into_any_element());
                            }
                        }
                    }
                    Kind::Note => {
                        for r in &a.rects {
                            overlays.push(rect_div(r).border_b_2().border_color(rgba_of(c, 0xcc)).bg(rgba_of(c, if fl { 0x66 } else { 0x22 })).into_any_element());
                        }
                        let (nx, ny) = a.point.map(|p| (p[0], p[1])).or(a.rects.last().map(|r| (r.x1, r.y0))).unwrap_or((0.0, 0.0));
                        let id = a.id;
                        overlays.push(
                            div()
                                .id(("pdf-note-pin", id as usize))
                                .absolute()
                                .left(px(nx * w - 2.0))
                                .top(px(ny * h - 18.0))
                                .size(px(20.))
                                .rounded(px(5.))
                                .bg(rgb(c))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .shadow_sm()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |r, _, window, cx| {
                                    r.right = Some(RightTab::Notes);
                                    r.begin_edit(id, window, cx);
                                }))
                                .child(icon("pdf-note", 12., 0x1d1d22))
                                .into_any_element(),
                        );
                    }
                    Kind::Clip => {
                        for r in &a.rects {
                            overlays.push(rect_div(r).border_1().border_color(rgba_of(c, if fl { 0xff } else { 0x99 })).into_any_element());
                        }
                    }
                    Kind::PageNote => {
                        let id = a.id;
                        overlays.push(
                            div()
                                .id(("pdf-page-note", id as usize))
                                .absolute()
                                .top(px(6.))
                                .right(px(6.))
                                .size(px(22.))
                                .rounded(px(6.))
                                .bg(rgb(c))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .shadow_sm()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(move |r, _, window, cx| {
                                    r.right = Some(RightTab::Notes);
                                    r.begin_edit(id, window, cx);
                                }))
                                .child(icon("pdf-note", 13., 0x1d1d22))
                                .into_any_element(),
                        );
                    }
                }
            }
        }
        // Search hits on this page.
        if self.search_open && !self.hits.is_empty() {
            let d = self.doc();
            if let Some(pt) = d.page(i) {
                let lo = self.hits.partition_point(|h| h.0 < i);
                for (k, &(p, a, b)) in self.hits[lo..].iter().enumerate() {
                    if p != i {
                        break;
                    }
                    let current = lo + k == self.hit;
                    for r in pt.rects(a, b) {
                        overlays.push(rect_div(&r).bg(if current { rgba(0xff8a00aa) } else { rgba(0xffd84d77) }).into_any_element());
                    }
                }
            }
        }
        // Selection.
        for (p, rects) in self.sel_rects() {
            if p == i {
                for r in rects {
                    overlays.push(rect_div(&r).bg(rgba(0x3d7bff55)).into_any_element());
                }
            }
        }
        // Clip rectangle being dragged.
        if let Some(Drag::Clip { page, start, end }) = self.drag {
            if page == i {
                let r = NRect::new(start.0, start.1, end.0, end.1);
                overlays.push(rect_div(&r).border_2().border_color(rgb(ZOOM)).bg(rgba(0x8b6cff22)).into_any_element());
            }
        }
        div()
            .absolute()
            .left(px(x - sx))
            .top(px(y - sy))
            .w(px(w))
            .h(px(h))
            .bg(rgb(0xffffff))
            .shadow_md()
            .overflow_hidden()
            .child(match image {
                Some(im) => img(ImageSource::Render(im)).size_full().into_any_element(),
                None => div().size_full().flex().items_center().justify_center().text_size(px(13.)).text_color(rgb(0x9a9aa5)).child(format!("{}", i + 1)).into_any_element(),
            })
            .when_some(detail, |d, (r, im)| d.child(img(ImageSource::Render(im)).absolute().left(px(r.x0 * w)).top(px(r.y0 * h)).w(px(r.w() * w)).h(px(r.h() * h))))
            .children(overlays)
            .into_any_element()
    }

    /// Floating toolbar above the selection.
    fn selection_toolbar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.drag.is_some() || self.menu.is_some() {
            return None;
        }
        let rects = self.sel_rects();
        let (page, r) = rects.first().map(|(p, r)| (*p, r[0]))?;
        let (px0, py0) = self.layout.to_doc(page, r.x0, r.y0)?;
        let vp = self.viewport.get()?;
        let (vw, vh) = self.vp_size();
        // Size measured on the previous frame (first frame: an estimate). The bar wraps onto a
        // second row when the page area is narrower than it.
        let max_w = (vw - 16.0).max(120.0);
        let (bar_w, bar_h) = self.bar_size.get().map(|s| (f32::from(s.width), f32::from(s.height))).unwrap_or((max_w.min(700.0), 40.0));
        let x = px0 - self.scroll.0;
        let above = py0 - self.scroll.1 - bar_h - 6.0;
        let (lp, lr) = rects.last().map(|(p, r)| (*p, *r.last().unwrap()))?;
        let (_, ly) = self.layout.to_doc(lp, lr.x0, lr.y1)?;
        let below = ly - self.scroll.1 + 8.0;
        // Above the selection; below its last line when there is no room above.
        let y = if above >= 6.0 { above } else { below };
        if y > vh - 20.0 || y + bar_h < 0.0 {
            return None; // the selection is scrolled out of view
        }
        // Fully inside the page area (never under the side panels or outside the window).
        let (x, y) = popover_origin(x, y, bar_w, bar_h, vw, vh);
        let ai = |id: &'static str, label: &str, a: Action| small_btn(id, t(label), false).on_click(cx.listener(move |r, _, window, cx| r.ai_action(a, window, cx)));
        let size = self.bar_size.clone();
        // Flex wrapping is not reliable inside the anchored top layer (the row overflows its
        // max width instead), so a page area narrower than the one-row bar gets two explicit
        // rows: marks on the first, smart help on the second.
        let two_rows = max_w < BAR_ONE_ROW_W;
        let marks = hrow()
            .gap(px(4.))
            .children(Color::ALL.iter().enumerate().map(|(k, c)| {
                let c = *c;
                color_dot(("pdf-sel-color", k), c, c == self.color).on_click(cx.listener(move |r, _, _, cx| r.mark_selection(Kind::Highlight, Some(c), cx)))
            }))
            .child(sep())
            .child(small_btn("pdf-sel-u", t("Underline"), false).on_click(cx.listener(|r, _, _, cx| r.mark_selection(Kind::Underline, None, cx))))
            .child(small_btn("pdf-sel-s", t("Strike"), false).on_click(cx.listener(|r, _, _, cx| r.mark_selection(Kind::Strike, None, cx))))
            .child(tool_icon("pdf-sel-note", "pdf-note", false).on_press(cx.listener(|r, _, window, cx| r.add_note(window, cx))))
            .child(tool_icon("pdf-sel-copy", "copy", false).on_press(cx.listener(|r, _, _, cx| r.copy_selection(cx))));
        let smart = hrow()
            .gap(px(4.))
            .child(icon("sparkle", 13., ZOOM))
            .child(ai("pdf-ai-define", "Define", Action::Define))
            .child(ai("pdf-ai-explain", "Explain", Action::Explain))
            .child(ai("pdf-ai-translate", "Translate", Action::Translate))
            .child(ai("pdf-ai-summarize", "Summarize", Action::Summarize))
            .child(ai("pdf-ai-ask", "Ask", Action::AskSelection));
        let bar = div()
            .id("pdf-sel-bar")
            .relative()
            .flex()
            .when(two_rows, |d| d.flex_col().items_start())
            .when(!two_rows, |d| d.flex_row().items_center())
            .gap(px(4.))
            .p(px(5.))
            .rounded(px(10.))
            .bg(rgb(RAISE))
            .border_1()
            .border_color(rgb(LINE))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(marks)
            .when(!two_rows, |d| d.child(sep()))
            .child(smart)
            .child(measure_size(size));
        Some(top_layer(vp, x, y, bar))
    }

    fn context_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let m = self.menu.as_ref()?;
        let has_sel = self.sel.is_some();
        let target = m.target;
        let vp = self.viewport.get()?;
        let (vw, vh) = self.vp_size();
        let w = 230.0;
        let h = self.menu_size.get().map(|s| f32::from(s.height)).unwrap_or(360.0);
        // Open right / below the pointer; flip to the left / above when there is no room.
        let x = if m.at.0 + w > vw - 8.0 { m.at.0 - w } else { m.at.0 };
        let y = if m.at.1 + h > vh - 8.0 { m.at.1 - h } else { m.at.1 };
        let (x, y) = popover_origin(x, y, w, h, vw, vh);
        let size = self.menu_size.clone();
        let item = |id: &'static str, label: &str, hint: &str| {
            hrow()
                .id(id)
                .w_full()
                .justify_between()
                .gap(px(10.))
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .text_size(px(12.5))
                .text_color(rgb(FG))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISE2)))
                .child(t(label))
                .when(!hint.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(hint.to_owned())))
        };
        let line = || div().h(px(1.)).my(px(3.)).bg(rgb(LINE));
        let mut col = div()
            .id("pdf-menu")
            .relative()
            .w(px(w))
            .max_h(px((vh - 16.0).max(80.0)))
            .overflow_hidden()
            .p(px(4.))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .bg(rgb(RAISE))
            .border_1()
            .border_color(rgb(LINE))
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        if has_sel {
            col = col
                .child(item("pdf-m-copy", "Copy", "Ctrl+C").on_click(cx.listener(|r, _, _, cx| {
                    r.copy_selection(cx);
                    r.menu = None;
                })))
                .child(item("pdf-m-hl", "Highlight", "H").on_click(cx.listener(|r, _, _, cx| r.mark_selection(Kind::Highlight, None, cx))))
                .child(item("pdf-m-ul", "Underline", "U").on_click(cx.listener(|r, _, _, cx| r.mark_selection(Kind::Underline, None, cx))))
                .child(item("pdf-m-st", "Strikethrough", "").on_click(cx.listener(|r, _, _, cx| r.mark_selection(Kind::Strike, None, cx))))
                .child(item("pdf-m-note", "Add note", "N").on_click(cx.listener(|r, _, window, cx| r.add_note(window, cx))))
                .child(line())
                .child(item("pdf-m-define", "Define", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::Define, window, cx))))
                .child(item("pdf-m-explain", "Explain", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::Explain, window, cx))))
                .child(item("pdf-m-translate", "Translate (Arabic ⇄ English)", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::Translate, window, cx))))
                .child(item("pdf-m-summarize", "Summarize", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::Summarize, window, cx))))
                .child(item("pdf-m-ask", "Ask about the selection…", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::AskSelection, window, cx))))
                .child(line());
        } else {
            col = col
                .when(target.is_some(), |d| d.child(item("pdf-m-note-here", "Add note here", "N").on_click(cx.listener(|r, _, window, cx| r.add_note(window, cx)))))
                .child(item("pdf-m-page-note", "Add page note", "").on_click(cx.listener(|r, _, window, cx| r.add_page_note(window, cx))))
                .child(item("pdf-m-clip", "Clip a region", "Alt+drag").on_click(cx.listener(|r, _, _, cx| {
                    r.clip_mode = true;
                    r.menu = None;
                    cx.notify();
                })))
                .when_some(target, |d, tg| d.child(item("pdf-m-select-page", "Select page text", "").on_click(cx.listener(move |r, _, _, cx| r.select_page(tg.0, cx)))))
                .child(line());
        }
        col = col
            .child(item("pdf-m-ask-doc", "Ask about the document…", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::AskDocument, window, cx))))
            .child(item("pdf-m-sum-ch", "Summarize this chapter", "").on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::SummarizeChapter, window, cx))));
        let col = col.child(measure_size(size));
        Some(top_layer(vp, x, y, col))
    }

    fn viewport(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (_, vh) = self.vp_size();
        let vis = self.layout.visible(self.scroll.1, self.scroll.1 + vh);
        let pages: Vec<AnyElement> = vis.map(|i| self.page_element(i, cx)).collect();
        let error = self.info.as_ref().and_then(|i| i.error.clone().map(|e| (e, i.password)));
        let loading = self.info.is_none();
        let toolbar = self.selection_toolbar(cx);
        let menu = self.context_menu(cx);
        let toast = self.toast.as_ref().map(|t| t.0.clone());
        let clip_hint = self.clip_mode;
        let image_only = !loading && self.image_only();
        let _ = window;
        div()
            .id("pdf-viewport")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(0x2b2b33))
            .cursor(if self.clip_mode { CursorStyle::Crosshair } else { CursorStyle::IBeam })
            .child(measure(self.viewport.clone()))
            .on_scroll_wheel(cx.listener(|r, ev: &ScrollWheelEvent, _, cx| {
                let d = ev.delta.pixel_delta(px(48.));
                let (dx, dy) = (f32::from(d.x), f32::from(d.y));
                if ev.modifiers.control {
                    let anchor = r.to_view(ev.position);
                    let z = if dy > 0.0 { r.zoom * 1.1 } else { r.zoom / 1.1 };
                    r.set_zoom(z, anchor, cx);
                } else if ev.modifiers.shift {
                    r.scroll_by(-dy, 0.0, cx);
                } else {
                    r.scroll_by(-dx, -dy, cx);
                }
                r.menu = None;
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(|r, ev: &MouseDownEvent, window, cx| r.mouse_down(ev, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|r, ev: &MouseDownEvent, window, cx| r.right_click(ev, window, cx)))
            .children(pages)
            .when(loading, |d| d.child(div().absolute().inset_0().flex().items_center().justify_center().text_color(rgb(MUTED)).text_size(px(13.)).child(t("Opening…"))))
            .when_some(error, |d, (e, password)| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .items_center()
                        .justify_center()
                        .p(px(40.))
                        .child(div().text_size(px(15.)).text_color(rgb(FG)).child(t("This PDF could not be opened.")))
                        .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(if password { t("Password-protected PDFs are not supported yet.") } else { v(e) })),
                )
            })
            .when(image_only && !clip_hint, |d| {
                d.child(
                    div().absolute().top(px(10.)).left_0().right_0().flex().justify_center().child(
                        div()
                            .max_w(px(560.))
                            .px(px(12.))
                            .py(px(6.))
                            .rounded(px(8.))
                            .bg(rgb(RAISE))
                            .border_1()
                            .border_color(rgb(LINE))
                            .text_size(px(12.))
                            .text_color(rgb(FG))
                            .child(crate::rtl_text::para(tr("This PDF has no text layer (it is a scanned image), so its text can't be selected or searched. Use OCR in the screenshot tool to read it."))),
                    ),
                )
            })
            .when(clip_hint, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(10.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(div().px(px(12.)).py(px(6.)).rounded(px(8.)).bg(rgb(RAISE)).border_1().border_color(rgb(ZOOM)).text_size(px(12.)).text_color(rgb(FG)).child(t("Drag a rectangle on a page to clip it (Esc to cancel)"))),
                )
            })
            .children(toolbar)
            .children(menu)
            .when_some(toast, |d, msg| {
                d.child(
                    div().absolute().bottom(px(18.)).left_0().right_0().flex().justify_center().child(
                        div().px(px(14.)).py(px(8.)).rounded(px(10.)).bg(rgb(RAISE2)).border_1().border_color(rgb(LINE)).shadow_lg().text_size(px(12.5)).text_color(rgb(FG)).child(v(msg)),
                    ),
                )
            })
    }
}

impl Render for PdfReader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.scale = window.scale_factor();
        self.update_layout();
        self.restore_position();
        let thumbs = self.thumb_range();
        for img in self.plan_renders(thumbs) {
            cx.drop_image(img, Some(window));
        }
        let left = self.left.map(|_| self.left_panel(cx));
        let right = self.right.map(|tab| match tab {
            RightTab::Notes => self.notes_panel(window, cx),
            RightTab::Ai => self.ai_panel(window, cx),
        });
        let search = self.search_open.then(|| self.search_bar(cx).into_any_element());
        let viewport = self.viewport(window, cx);
        let body = hrow().flex_1().min_h_0().items_start().children(left).child(viewport).children(right);
        div()
            .id("pdf-reader")
            .key_context("PdfReader")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(|r, ev: &MouseMoveEvent, _, cx| r.mouse_move(ev, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|r, _: &MouseUpEvent, _, cx| r.mouse_up(cx)))
            // Released outside the window: end the drag too.
            .on_mouse_up_out(MouseButton::Left, cx.listener(|r, _: &MouseUpEvent, _, cx| {
                if r.drag.is_some() {
                    r.mouse_up(cx)
                }
            }))
            .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| {
                super::open_dropped(paths, cx);
            }))
            .child(self.top_bar(cx))
            .children(search)
            .child(body)
    }
}
