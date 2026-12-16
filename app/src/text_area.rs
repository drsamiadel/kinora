//! A small multi-line text box shared by the editor (text overlays) and the text expander.

use crate::settings_ui::TextEvent;
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::i18n;

fn rtl() -> bool {
    i18n::rtl()
}

// ---- multi-line text box -------------------------------------------------------------------------

/// A small multi-line text box on the shared editing model ([`crate::text_edit`]): selection,
/// Ctrl+A / C / X / V, word moves, typing through the platform input handler (Arabic layouts,
/// IMEs); Enter = new line.
pub struct TextArea {
    focus: FocusHandle,
    buf: Buffer,
    placeholder: String,
    hits: text_edit::Hits,
    mouse: text_edit::MouseSel,
}

impl EventEmitter<TextEvent> for TextArea {}

impl text_edit::MouseText for TextArea {
    fn mouse_parts(&mut self) -> (&mut Buffer, &text_edit::Hits, &mut text_edit::MouseSel) {
        (&mut self.buf, &self.hits, &mut self.mouse)
    }
    fn mouse_focus(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        window.focus(&self.focus);
    }
}

impl TextArea {
    pub(crate) fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        TextArea {
            focus: cx.focus_handle(),
            buf: Buffer::new(true),
            placeholder: placeholder.to_owned(),
            hits: text_edit::Hits::new(),
            mouse: text_edit::MouseSel::default(),
        }
    }

    pub(crate) fn text(&self) -> &str {
        self.buf.text()
    }

    pub(crate) fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        // Same line-ending rule as kinora_snippets::store::normalize (CRLF / CR -> LF).
        self.buf.set_text(&text.replace("\r\n", "\n").replace('\r', "\n"));
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(TextEvent::Changed);
    }

    /// Insert at the caret (replacing the selection): the placeholder chips.
    pub(crate) fn push(&mut self, s: &str, cx: &mut Context<Self>) {
        if self.buf.insert(s) {
            self.changed(cx);
        }
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match text_edit::apply_key(&mut self.buf, &ev.keystroke, false, false, cx) {
            KeyResult::Ignored => return,
            KeyResult::Handled => {}
            KeyResult::Changed => self.changed(cx),
            KeyResult::Submit => cx.emit(TextEvent::Submit),
            KeyResult::Cancel => cx.emit(TextEvent::Cancel),
        }
        cx.notify();
        cx.stop_propagation();
    }
}

text_edit::impl_buffer_input_handler!(TextArea, buf, changed);

impl Render for TextArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let shell = div()
            .id("text-area")
            .key_context("TextArea")
            .track_focus(&self.focus)
            .relative()
            .w_full()
            .min_h(px(110.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(if focused { ZOOM } else { LINE }))
            .cursor(CursorStyle::IBeam)
            .text_size(px(12.5))
            .text_color(rgb(FG))
            .overflow_hidden()
            .on_key_down(cx.listener(Self::on_key));
        // Mouse: click places the caret, Shift+click extends, double click = word, triple click =
        // line, dragging selects.
        let (shell, watch) = text_edit::mouse_text(shell, false, cx);
        shell
            .child(div().w_full().when(rtl() && self.buf.text().is_empty(), |d| d.flex().flex_col().items_end()).child(text_edit::body_with(&self.buf, &self.placeholder, focused, false, Some(&self.hits))))
            .child(text_edit::input_canvas(&self.focus, cx.entity()))
            .child(watch)
    }
}
