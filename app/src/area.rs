//! Full-screen overlay to drag-select a recording area.

use crate::launcher::Launcher;
use crate::theme::*;
use crate::CloseOverlay;
use gpui::prelude::*;
use gpui::*;
use kinora_capture::DisplayInfo;
use crate::rtl_text::t;

pub struct AreaSelector {
    launcher: WeakEntity<Launcher>,
    display: DisplayInfo,
    start: Option<Point<Pixels>>,
    end: Option<Point<Pixels>>,
    dragging: bool,
    focus: FocusHandle,
}

/// GPUI display matching a capture display (by logical origin).
pub fn gpui_display(d: &DisplayInfo, cx: &App) -> Option<std::rc::Rc<dyn PlatformDisplay>> {
    let (lx, ly) = (d.x as f32 / d.scale as f32, d.y as f32 / d.scale as f32);
    cx.displays().into_iter().find(|g| {
        let b = g.bounds();
        (f32::from(b.origin.x) - lx).abs() < 4.0 && (f32::from(b.origin.y) - ly).abs() < 4.0
    })
}

pub fn open_area_selector(launcher: WeakEntity<Launcher>, d: DisplayInfo, cx: &mut App) {
    let disp = gpui_display(&d, cx).or_else(|| cx.primary_display());
    let Some(g) = disp else { return };
    let b = g.bounds();
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(b)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            display_id: Some(g.id()),
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        },
        |window, cx| {
            if let Some(h) = crate::theme::native_handle(window) {
                kinora_capture::set_window_topmost(h);
            }
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                AreaSelector { launcher, display: d, start: None, end: None, dragging: false, focus }
            })
        },
    );
}

impl AreaSelector {
    fn rect(&self) -> Option<Bounds<Pixels>> {
        let (a, b) = (self.start?, self.end?);
        let o = point(a.x.min(b.x), a.y.min(b.y));
        let s = size((a.x - b.x).abs(), (a.y - b.y).abs());
        (f32::from(s.width) > 8.0 && f32::from(s.height) > 8.0).then(|| Bounds::new(o, s))
    }

    fn finish(&mut self, record: bool, window: &mut Window, cx: &mut Context<Self>) {
        let scale = window.scale_factor();
        let area = self.rect().map(|r| {
            let x = (f32::from(r.origin.x) * scale).round() as i32;
            let y = (f32::from(r.origin.y) * scale).round() as i32;
            let w = ((f32::from(r.size.width) * scale).round() as u32).max(16) & !1;
            let h = ((f32::from(r.size.height) * scale).round() as u32).max(16) & !1;
            let w = w.min(self.display.width.saturating_sub(x.max(0) as u32));
            let h = h.min(self.display.height.saturating_sub(y.max(0) as u32));
            (self.display.id, x, y, w & !1, h & !1)
        });
        let l = self.launcher.clone();
        window.remove_window();
        let _ = l.update(cx, |l, cx| l.set_area(area, record, cx));
    }
}

impl Render for AreaSelector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ws = window.bounds().size;
        let dim = rgba(0x0a0a0e99);
        let r = self.rect();
        let mut root = div()
            .id("area-root")
            .key_context("Area")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .font_family(ui_font())
            .cursor(CursorStyle::Crosshair)
            .on_action(cx.listener(|s, _: &CloseOverlay, window, cx| {
                s.start = None;
                s.end = None;
                s.finish(false, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, e: &MouseDownEvent, _, cx| {
                    s.start = Some(e.position);
                    s.end = Some(e.position);
                    s.dragging = true;
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                if s.dragging {
                    s.end = Some(e.position);
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|s, e: &MouseUpEvent, _, cx| {
                    if s.dragging {
                        s.end = Some(e.position);
                        s.dragging = false;
                        cx.notify();
                    }
                }),
            );
        match r {
            None => {
                root = root.bg(dim).child(
                    div().absolute().top(px(40.)).left_0().w_full().flex().justify_center().child(
                        div()
                            .px(px(16.))
                            .py(px(10.))
                            .rounded(px(12.))
                            .bg(rgba(0x141419ee))
                            .text_color(rgb(FG))
                            .text_size(px(14.))
                            .child(t("Drag to select the area to record · Esc to cancel")),
                    ),
                );
            }
            Some(r) => {
                let (x, y, w, h) = (r.origin.x, r.origin.y, r.size.width, r.size.height);
                let scale = window.scale_factor();
                let label = format!("{} × {}", (f32::from(w) * scale) as u32, (f32::from(h) * scale) as u32);
                root = root
                    // four dim panels around the selection
                    .child(div().absolute().left_0().top_0().w_full().h(y).bg(dim))
                    .child(div().absolute().left_0().top(y + h).w_full().h(ws.height - y - h).bg(dim))
                    .child(div().absolute().left_0().top(y).w(x).h(h).bg(dim))
                    .child(div().absolute().left(x + w).top(y).w(ws.width - x - w).h(h).bg(dim))
                    .child(div().absolute().left(x - px(1.)).top(y - px(1.)).w(w + px(2.)).h(h + px(2.)).border_2().border_color(rgb(0xffffff)).rounded(px(3.)))
                    .child(
                        div()
                            .absolute()
                            .left(x)
                            .top(if f32::from(y) > 40.0 { y - px(32.) } else { y + px(8.) })
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .bg(rgba(0x141419ee))
                            .text_size(px(12.))
                            .text_color(rgb(FG))
                            .child(label),
                    );
                if !self.dragging {
                    let by = if f32::from(y + h) + 60.0 < f32::from(ws.height) { y + h + px(12.) } else { y + h - px(52.) };
                    root = root.child(
                        div()
                            .absolute()
                            .left(x)
                            .top(by)
                            .flex()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("area-rec")
                                    .flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .px(px(14.))
                                    .py(px(9.))
                                    .rounded(px(10.))
                                    .bg(rgb(REC))
                                    .cursor_pointer()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xffffff))
                                    .child(icon("record", 12., 0xffffff))
                                    .child(t("Record this area"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|s, _, window, cx| s.finish(true, window, cx))),
                            )
                            .child(
                                div()
                                    .id("area-save")
                                    .px(px(14.))
                                    .py(px(9.))
                                    .rounded(px(10.))
                                    .bg(rgba(0x141419ee))
                                    .cursor_pointer()
                                    .text_size(px(13.))
                                    .text_color(rgb(FG))
                                    .child(t("Use area"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|s, _, window, cx| s.finish(false, window, cx))),
                            )
                            .child(
                                div()
                                    .id("area-cancel")
                                    .px(px(14.))
                                    .py(px(9.))
                                    .rounded(px(10.))
                                    .bg(rgba(0x141419ee))
                                    .cursor_pointer()
                                    .text_size(px(13.))
                                    .text_color(rgb(MUTED))
                                    .child(t("Cancel"))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(|s, _, window, cx| {
                                        s.start = None;
                                        s.end = None;
                                        s.finish(false, window, cx);
                                    })),
                            ),
                    );
                }
            }
        }
        root
    }
}
