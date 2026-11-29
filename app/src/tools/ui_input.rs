//! Card, muted text and the one-line [`Input`] shared by the tool pages (moved out of the Game
//! Mode page so pages that exist on every platform can use them).

use crate::rtl_text::para;
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, tr};

/// Is the UI right-to-left?
pub(crate) fn rtl() -> bool {
    i18n::rtl()
}

/// A horizontal row that mirrors in RTL.
pub(crate) fn hrow() -> Div {
    div().flex().items_center().when(rtl(), |d| d.flex_row_reverse())
}

/// Card with an optional title.
pub(crate) fn card(title: &str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(SP_CARD))
        .rounded(px(R_CARD))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
        .when(!title.is_empty(), |d| d.child(label(tr(title))))
}

/// Small muted text (may wrap). Pass logical text (`tr` / `trf!`).
pub(crate) fn muted(text: impl Into<SharedString>) -> Div {
    div().w_full().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(text))
}

/// Single-line text input edited from the owner's `on_key_down` (typed characters come from the
/// keystroke), on the app-wide editing model ([`crate::text_edit`]): selection, Ctrl+A / C / X /
/// V, word moves, Backspace / Delete replacing the selection, Enter, Esc.
pub(crate) struct Input {
    pub focus: FocusHandle,
    buf: Buffer,
}

pub(crate) enum InputEvent {
    None,
    /// Caret / selection moved: redraw only.
    Moved,
    Changed,
    Submit,
    Cancel,
}

impl Input {
    pub fn new(cx: &mut App) -> Input {
        Input { focus: cx.focus_handle(), buf: Buffer::new(false) }
    }

    pub fn with_text(text: &str, cx: &mut App) -> Input {
        Input { focus: cx.focus_handle(), buf: text_edit::buffer(text, false) }
    }

    pub fn text(&self) -> &str {
        self.buf.text()
    }

    pub fn set_text(&mut self, text: &str) {
        self.buf.set_text(text);
    }

    pub fn clear(&mut self) {
        self.buf.set_text("");
    }

    /// The text, leaving the input empty.
    pub fn take(&mut self) -> String {
        let t = self.buf.text().to_owned();
        self.clear();
        t
    }

    pub fn key(&mut self, ev: &KeyDownEvent, cx: &mut App) -> InputEvent {
        match text_edit::apply_key(&mut self.buf, &ev.keystroke, false, true, cx) {
            KeyResult::Ignored => InputEvent::None,
            KeyResult::Handled => InputEvent::Moved,
            KeyResult::Changed => InputEvent::Changed,
            KeyResult::Submit => InputEvent::Submit,
            KeyResult::Cancel => InputEvent::Cancel,
        }
    }

    /// The input box (the owner adds `.on_key_down` and `.on_click` → focus): the shared field
    /// look — full width, placeholder hidden as soon as the box is focused.
    pub fn render(&self, id: impl Into<ElementId>, placeholder: &str, window: &Window) -> Stateful<Div> {
        let focused = self.focus.is_focused(window);
        field_shell(focused).id(id).track_focus(&self.focus).child(text_edit::line_field(&self.buf, placeholder, focused, 12.5))
    }

    /// [`Input::render`] as a search box (magnifier, same size as every other search field).
    pub fn render_search(&self, id: impl Into<ElementId>, placeholder: &str, window: &Window) -> Stateful<Div> {
        let focused = self.focus.is_focused(window);
        text_edit::search_line(&self.buf, placeholder, focused).id(id).track_focus(&self.focus)
    }
}
