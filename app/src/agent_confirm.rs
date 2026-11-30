//! Kinora's own confirmation window for the AI agent's "Confirm" tools
//! (`kinora_agent::confirm`): opened by `services::open_tool("agent-confirm:<id>")` when no
//! richer `services::confirm` provider (a notch card) is set. Top of the primary display, never
//! focused (no key can answer it by accident), Allow / Deny buttons, a countdown; it closes
//! itself when the request is answered or times out (no answer = no).

use crate::rtl_text::{t, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_agent::confirm;
use std::time::Duration;

const SIZE: (f32, f32) = (420., 150.);

pub struct ConfirmCard {
    id: u64,
    title: String,
    text: String,
}

/// Open the window for request `route` (`agent-confirm:<id>`). Nothing when it is gone already.
pub fn open(cx: &mut App, route: &str) {
    let Some(id) = confirm::route_id(route) else { return };
    let Some((title, text)) = confirm::request(id) else { return };
    let sz = size(px(SIZE.0), px(SIZE.1));
    let disp = cx.primary_display();
    let bounds = match &disp {
        Some(d) => {
            let b = d.bounds();
            Bounds::new(point(b.origin.x + (b.size.width - sz.width) / 2., b.origin.y + px(72.)), sz)
        }
        None => Bounds::centered(None, sz, cx),
    };
    let handle = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: disp.as_ref().map(|d| d.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |window, cx| {
            no_dwm_transitions(native_handle(window).unwrap_or(0));
            cx.new(|_| ConfirmCard { id, title, text })
        },
    );
    let Ok(handle) = handle else {
        confirm::answer(id, false);
        return;
    };
    // Redraw the countdown; close when answered elsewhere or timed out.
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_millis(500)).await;
        let pending = confirm::is_pending(id);
        let r = handle.update(cx, |_, window, cx| {
            if pending {
                cx.notify();
            } else {
                window.remove_window();
            }
        });
        if r.is_err() || !pending {
            // closed by other means (Alt+F4…): that is a no
            confirm::answer(id, false);
            break;
        }
    })
    .detach();
}

impl Render for ConfirmCard {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let rtl = kinora_shell_core::i18n::rtl();
        let id = self.id;
        let left = confirm::seconds_left(id);
        let buttons = div()
            .flex()
            .when(rtl, |d| d.flex_row_reverse())
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().text_size(px(11.)).text_color(rgb(FAINT)).child(v(kinora_shell_core::trf!("No answer in %d s means no", left))))
            .child(button("agent-deny", t("Deny")).on_click(move |_, window, _| {
                confirm::answer(id, false);
                window.remove_window();
            }))
            .child(primary_button("agent-allow", t("Allow")).on_click(move |_, window, _| {
                confirm::answer(id, true);
                window.remove_window();
            }));
        div().size_full().p(px(2.)).font_family(ui_font()).child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(16.))
                .rounded(px(14.))
                .bg(rgba(0x141419f6))
                .border_1()
                .border_color(rgb(LINE))
                .child(
                    div()
                        .flex()
                        .when(rtl, |d| d.flex_row_reverse())
                        .items_center()
                        .gap(px(10.))
                        .child(img(logo()).size(px(22.)).flex_none())
                        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(self.title.clone()))),
                )
                .child(div().flex_1().text_size(px(13.)).text_color(rgb(FG)).line_clamp(3).when(rtl, |d| d.text_right()).child(crate::rtl_text::para(self.text.clone())))
                .child(buttons),
        )
    }
}
