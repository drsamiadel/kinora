//! Row, note and confirm helpers shared by the tool pages (moved out of the cleaner page so
//! pages that exist on every platform can use them).

use crate::rtl_text::{self, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, tr};

/// Horizontal row that mirrors in RTL.
pub(crate) fn hrow() -> Div {
    let d = div().flex().items_center();
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

pub(crate) fn title_text(t: impl Into<SharedString>) -> Div {
    div().text_size(px(13.)).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(t))
}

pub(crate) fn detail_text(t: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(t))
}

/// A muted paragraph (may wrap). Pass the logical text (`tr`, not `t`): RTL lines are reordered
/// after wrapping.
pub(crate) fn note(t: impl Into<SharedString>) -> Div {
    div().py(px(6.)).text_size(px(12.)).text_color(rgb(MUTED)).when(i18n::rtl(), |d| d.text_right()).child(rtl_text::para(t))
}

pub(crate) fn row_shell(id: impl Into<ElementId>) -> Stateful<Div> {
    let d = div().id(id).flex().items_center().gap(px(10.)).px(px(10.)).py(px(7.)).rounded(px(8.)).hover(|s| s.bg(rgb(RAISE)));
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

pub(crate) fn text_col(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    let d = div().flex_1().min_w_0().flex().flex_col().gap(px(1.)).child(title_text(title)).child(detail_text(detail));
    if i18n::rtl() {
        d.items_end()
    } else {
        d
    }
}

/// Ask before something destructive; run `then` on "yes".
pub(crate) fn confirm<V: 'static>(window: &mut Window, cx: &mut Context<V>, msg: String, detail: String, yes: String, then: impl FnOnce() + 'static) {
    let rx = window.prompt(PromptLevel::Warning, &msg, Some(&detail), &[PromptButton::ok(yes), PromptButton::cancel(tr("Cancel"))], cx);
    cx.spawn(async move |_, _| {
        if let Ok(0) = rx.await {
            then();
        }
    })
    .detach();
}
