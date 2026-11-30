//! Text box of the PDF reader (notes, tags, search, questions) and of the AI settings page: single-
//! or multi-line, optionally masked (API keys). Editing model and drawing are the app-wide ones
//! of [`crate::text_edit`] (`kinora_pdf::edit::Buffer`: caret, Shift selection, word moves,
//! graphemes, IME composition); this file only adds the reader's look.
//!
//! Typing: printable keys are **never** consumed here. GPUI on Windows only turns a key press
//! into `WM_CHAR` (→ [`EntityInputHandler::replace_text_in_range`]) when the key-down event was
//! not handled; stopping propagation of plain letters (as an earlier version did to keep the
//! reader's H / U / N shortcuts away) swallowed every typed character. The reader's shortcuts
//! instead check that the document itself has focus.
//!
//! Keys: arrows (Ctrl = by word, Shift = select; Left/Right follow the text direction),
//! Home / End (Ctrl = whole text), Up / Down between lines, Backspace / Delete (Ctrl = word),
//! Ctrl+A / C / X / V, Enter = new line in multi-line boxes (Ctrl+Enter submits), Enter submits
//! single-line boxes, Esc cancels.

use crate::rtl_text;
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoxEvent {
    Changed,
    Submit,
    Cancel,
    Blur,
}

pub struct TextBox {
    focus: FocusHandle,
    buf: Buffer,
    placeholder: String,
    masked: bool,
    hits: text_edit::Hits,
    mouse: text_edit::MouseSel,
    _blur: Subscription,
}

impl EventEmitter<BoxEvent> for TextBox {}

impl text_edit::MouseText for TextBox {
    fn mouse_parts(&mut self) -> (&mut Buffer, &text_edit::Hits, &mut text_edit::MouseSel) {
        (&mut self.buf, &self.hits, &mut self.mouse)
    }
    fn mouse_focus(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        window.focus(&self.focus);
    }
}

impl TextBox {
    pub fn new(placeholder: &str, multiline: bool, masked: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |this, _, cx| {
            this.buf.unmark();
            cx.emit(BoxEvent::Blur);
            cx.notify();
        });
        TextBox {
            focus,
            buf: Buffer::new(multiline),
            placeholder: placeholder.to_owned(),
            masked,
            hits: text_edit::Hits::new(),
            mouse: text_edit::MouseSel::default(),
            _blur: blur,
        }
    }

    pub fn text(&self) -> &str {
        self.buf.text()
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if self.buf.text() != text {
            self.buf.set_text(&text);
            cx.notify();
        }
    }

    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    #[allow(dead_code)]
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(BoxEvent::Changed);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match text_edit::apply_key(&mut self.buf, &ev.keystroke, self.masked, false, cx) {
            KeyResult::Ignored => return,
            KeyResult::Handled => {}
            KeyResult::Changed => self.changed(cx),
            KeyResult::Submit => cx.emit(BoxEvent::Submit),
            KeyResult::Cancel => cx.emit(BoxEvent::Cancel),
        }
        cx.notify();
        cx.stop_propagation();
    }
}

text_edit::impl_buffer_input_handler!(TextBox, buf, changed);

impl Render for TextBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let ui_rtl = kinora_shell_core::i18n::rtl();
        let multiline = self.buf.multiline();
        let text_rtl = if self.buf.text().is_empty() { ui_rtl } else { rtl_text::starts_rtl(self.buf.text()) };
        let shell = div()
            .id("pdf-text-box")
            .key_context("TextField")
            .track_focus(&self.focus)
            .relative()
            .w_full()
            .when(!multiline, |d| d.h(px(30.)).flex().items_center().when(text_rtl, |d| d.justify_end()))
            .when(multiline, |d| d.min_h(px(64.)).py(px(6.)))
            .px(px(10.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(if focused { ZOOM } else { LINE }))
            .cursor(CursorStyle::IBeam)
            .text_size(px(12.5))
            .overflow_hidden()
            .on_key_down(cx.listener(Self::on_key));
        // Mouse: click places the caret, Shift+click extends, double click = word, triple click =
        // line, dragging selects (the press never reaches the document under the box).
        let (shell, watch) = text_edit::mouse_text(shell, true, cx);
        shell
            .child(text_edit::body_with(&self.buf, &self.placeholder, focused, self.masked, Some(&self.hits)))
            .child(text_edit::input_canvas(&self.focus, cx.entity()))
            .child(watch)
    }
}
