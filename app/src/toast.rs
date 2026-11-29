//! Small GPUI notification used by `services::notify` when no notch provides toasts.
//!
//! One toast at a time (a new one replaces the old), bottom-right of the primary display,
//! never focused, gone after a few seconds. Normal toasts respect "Show notifications" and
//! Do-not-disturb; nothing is ever shown while a full-screen app or game is in front.

use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use crate::rtl_text::{t, tpara};
use kinora_shell_core::{services, settings, util};
use std::time::Duration;

const SIZE: (f32, f32) = (360., 84.);
const SHOW_FOR: Duration = Duration::from_millis(4500);

pub struct Toast {
    title: String,
    text: String,
}

struct ToastWindow(WindowHandle<Toast>);
impl Global for ToastWindow {}

pub fn show(cx: &mut App, title: String, text: String, important: bool) {
    if !important && (services::dnd_active() || !settings::get_bool("general.notify", true)) {
        return;
    }
    if util::foreground_is_fullscreen(None) {
        util::log(format!("toast skipped (full-screen app in front): {title}"));
        return;
    }
    if let Some(old) = cx.try_global::<ToastWindow>().map(|g| g.0) {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    let sz = size(px(SIZE.0), px(SIZE.1));
    let disp = cx.primary_display();
    let bounds = match &disp {
        Some(d) => {
            let b = d.bounds();
            Bounds::new(point(b.origin.x + b.size.width - sz.width - px(16.), b.origin.y + b.size.height - sz.height - px(64.)), sz)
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
            // No DWM fade: the toast is destroyed by a timer and must not leave a ghost frame.
            no_dwm_transitions(native_handle(window).unwrap_or(0));
            cx.new(|_| Toast { title, text })
        },
    );
    let Ok(handle) = handle else { return };
    cx.set_global(ToastWindow(handle));
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SHOW_FOR).await;
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    })
    .detach();
}

impl Render for Toast {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let rtl = kinora_shell_core::i18n::rtl();
        div().size_full().p(px(2.)).font_family(ui_font()).child(
            div()
                .id("toast")
                .size_full()
                .flex()
                .when(rtl, |d| d.flex_row_reverse())
                .items_center()
                .gap(px(12.))
                .px(px(14.))
                .rounded(px(14.))
                .bg(rgba(0x141419f2))
                .border_1()
                .border_color(rgb(LINE))
                .cursor_pointer()
                .child(img(logo()).size(px(28.)).flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when(rtl, |d| d.items_end())
                        .gap(px(2.))
                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(t(&self.title)))
                        .child(div().text_size(px(12.)).text_color(rgb(MUTED)).line_clamp(2).when(rtl, |d| d.text_right()).child(tpara(&self.text))),
                )
                .on_click(|_, window, cx| {
                    window.remove_window();
                    #[cfg(windows)]
                    crate::hub::open(cx, None);
                    #[cfg(not(windows))]
                    crate::launcher::open_recorder(cx, false);
                }),
        )
    }
}
