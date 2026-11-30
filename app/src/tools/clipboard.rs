//! Clipboard history: the quick picker popup near the caret (`open_popup`, opened by the
//! `clipboard.hotkey` binding through `services::open_tool("clipboard-popup")`) and the full tool
//! view (history with pins, search, type filters, settings). Logic: `kinora_productivity::clipboard`.

use super::search::{align, edit_query, hint_footer, hrow, key_hint, open_panel_popup, popup_panel, query_field, rtl, text_rtl, SHADOW_M};
use super::{Group, ToolInfo};
use crate::text_edit::{Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_productivity::clipboard::{self, Filter, Item, ItemKind, Smart};
use kinora_productivity::popup;
use crate::rtl_text::{self, t, tpara, v};
use kinora_shell_core::{services, settings, tr, trf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "clipboard", title: "Clipboard", icon: "copy", group: Group::Productivity };

/// `(item id, plain text, window, app)`: what a click on a card does.
type Pick = Rc<dyn Fn(u64, bool, &mut Window, &mut App)>;

// ---- shared card ---------------------------------------------------------------------------------

fn small_button(id: impl Into<ElementId>, name: &'static str, color: u32, f: impl Fn(&mut Window, &mut App) + 'static) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(24.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(icon(name, 12., color))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            f(window, cx);
            window.refresh();
        })
}

fn smart_icon(s: &Smart) -> &'static str {
    match s {
        Smart::Url(_) => "link",
        Smart::Path(_) => "folder",
        _ => "export",
    }
}

fn file_name(p: &str) -> String {
    p.rsplit('\\').next().unwrap_or(p).to_owned()
}

/// One history entry as a card. `compact`: popup size.
fn card(it: &Arc<Item>, selected: bool, compact: bool, pick: Pick) -> Stateful<Div> {
    let id = it.id;
    let hovered_cls = if selected { RAISE2 } else { RAISE };
    let src = it.source_name().to_owned();
    let meta = if src.is_empty() { clipboard::when(it.time) } else { format!("{src} · {}", clipboard::when(it.time)) };
    let extra = match it.kind {
        ItemKind::Image => format!("{} × {}", it.width, it.height),
        _ if it.formatted() => tr("Formatted"),
        _ => String::new(),
    };
    let pinned = it.pinned;
    let header = hrow()
        .gap(px(6.))
        .child(align(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().text_size(px(10.5)).text_color(rgb(FAINT))).child(v(meta)))
        .when(!extra.is_empty(), |d| d.child(div().flex_none().text_size(px(10.)).text_color(rgb(FAINT)).child(v(extra))))
        .child(small_button(("pin", id as usize), "pin", if pinned { ZOOM } else { FAINT }, move |_, _| clipboard::toggle_pin(id)))
        .child(small_button(("del", id as usize), "trash", FAINT, move |_, _| clipboard::remove(id)));

    let body: AnyElement = match it.kind {
        ItemKind::Image => img(it.image_path())
            .h(px(if compact { 84. } else { 120. }))
            .w_full()
            .object_fit(ObjectFit::Contain)
            .rounded(px(4.))
            .into_any_element(),
        ItemKind::Files => {
            let files = it.files();
            let first = files.first().copied().unwrap_or("");
            let sub = if files.len() > 1 { trf!("and %d more", files.len() - 1) } else { first.to_owned() };
            let path = first.to_owned();
            hrow()
                .gap(px(10.))
                .child(icon(if std::path::Path::new(first).extension().is_some() { "file" } else { "folder" }, 22., MUTED))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(align(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().overflow_hidden().text_ellipsis()).child(v(file_name(first))))
                        .child(align(div().text_size(px(10.5)).text_color(rgb(MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis()).child(v(sub))),
                )
                .child(small_button(("reveal", id as usize), "folder", MUTED, move |window, _| {
                    window.remove_window_if_popup();
                    clipboard::reveal(&path);
                }))
                .into_any_element()
        }
        ItemKind::Text => {
            let smart = it.smart();
            let preview: String = it.text.chars().take(600).map(|c| if c == '\t' { ' ' } else { c }).collect();
            let is_url = matches!(smart, Smart::Url(_));
            let text_right = text_rtl(&preview) || (rtl() && !preview.chars().any(|c| c.is_ascii_alphabetic()));
            hrow()
                .items_start()
                .gap(px(8.))
                .when_some(match &smart {
                    Smart::Color(c, a) => Some((*c, *a)),
                    _ => None,
                }, |d, (c, a)| {
                    d.child(div().size(px(28.)).flex_none().rounded(px(6.)).border_1().border_color(rgb(LINE)).bg(rgba((c << 8) | ((a * 255.0).round() as u32))))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .line_clamp(if compact { 3 } else { 5 })
                        .overflow_hidden()
                        .when(text_right, |d| d.text_right())
                        .text_color(rgb(if is_url { CLIP } else { FG }))
                        .child(rtl_text::para_auto(preview)),
                )
                .when(smart.target().is_some(), |d| {
                    let s = smart.clone();
                    d.child(small_button(("smart", id as usize), smart_icon(&smart), MUTED, move |window, _| {
                        window.remove_window_if_popup();
                        clipboard::open_smart(&s);
                    }))
                })
                .into_any_element()
        }
    };

    let (p1, p2) = (pick.clone(), pick);
    div()
        .id(("clip", id as usize))
        .flex()
        .flex_col()
        .gap(px(6.))
        .p(px(10.))
        .mb(px(8.))
        .rounded(px(10.))
        .bg(rgb(if selected { RAISE2 } else { PANEL }))
        .border_1()
        .border_color(rgb(if selected { ZOOM } else { LINE }))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(hovered_cls)))
        .child(header)
        .child(body)
        .on_click(move |e: &ClickEvent, window, cx| p1(id, e.modifiers().shift, window, cx))
        .on_mouse_down(MouseButton::Right, move |_, window, cx| p2(id, true, window, cx))
}

/// Close the window when it is one of our popups (cards are shared with the hub view).
trait RemoveIfPopup {
    fn remove_window_if_popup(&mut self);
}
impl RemoveIfPopup for Window {
    fn remove_window_if_popup(&mut self) {
        if let Some(h) = native_handle(self) {
            if popup::is_own_popup(h) {
                self.remove_window();
            }
        }
    }
}

fn empty_text(filter: Filter, query: &str) -> String {
    if !clipboard::is_running() {
        tr("Clipboard history is off.")
    } else if clipboard::items().is_empty() {
        tr("Nothing copied yet. Copy something and it will show up here.")
    } else if filter == Filter::All && query.is_empty() {
        String::new()
    } else {
        tr("No matches")
    }
}

fn chips<V: 'static>(cur: Filter, cx: &mut Context<V>, set: fn(&mut V, Filter)) -> Div {
    hrow().flex_wrap().gap(px(6.)).children(Filter::ALL.iter().enumerate().map(|(i, f)| {
        let f = *f;
        chip(("clip-filter", i), t(f.label()), f == cur).on_click(cx.listener(move |v, _, _, cx| {
            set(v, f);
            cx.notify();
        }))
    }))
}

/// Re-render while the view lives whenever the history changes (cheap atomic check).
fn watch<V: 'static>(cx: &mut Context<V>) {
    cx.spawn(async move |this, cx| {
        let mut seen = clipboard::revision();
        loop {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let now = clipboard::revision();
            if now != seen {
                seen = now;
                if this.update(cx, |_, cx: &mut Context<V>| cx.notify()).is_err() {
                    break;
                }
            } else if this.upgrade().is_none() {
                break;
            }
        }
    })
    .detach();
}

// ---- popup -----------------------------------------------------------------------------------------

const POP_W: f32 = 380.;
const POP_H: f32 = 540.;

struct ClipPopupWindow(Option<WindowHandle<ClipPopup>>);
impl Global for ClipPopupWindow {}

/// Toggle the clipboard quick picker near the caret / mouse (main thread). The app calls this
/// for `services::open_tool("clipboard-popup")`.
pub fn open_popup(cx: &mut App) {
    if let Some(h) = cx.try_global::<ClipPopupWindow>().and_then(|g| g.0) {
        cx.set_global(ClipPopupWindow(None));
        if h.update(cx, |_, window, _| window.remove_window()).is_ok() {
            return;
        }
    }
    let handle = open_panel_popup(cx, |a, w, h| popup::near_anchor(a, w, h, rtl()), POP_W, POP_H, ClipPopup::new);
    cx.set_global(ClipPopupWindow(handle));
}

pub struct ClipPopup {
    focus: FocusHandle,
    query: Buffer,
    filter: Filter,
    sel: usize,
    scroll: ScrollHandle,
    hwnd: isize,
    was_active: bool,
    _subs: Vec<Subscription>,
}

impl ClipPopup {
    fn new(window: &mut Window, cx: &mut Context<Self>, hwnd: isize) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let subs = vec![
            cx.observe_window_activation(window, |p: &mut ClipPopup, window, cx| {
                if window.is_window_active() {
                    p.was_active = true;
                    cx.notify(); // caret instead of the placeholder
                } else if p.was_active {
                    window.remove_window();
                }
            }),
            cx.on_release(|p: &mut ClipPopup, _| popup::unregister_popup(p.hwnd)),
        ];
        watch(cx);
        ClipPopup { focus, query: Buffer::default(), filter: Filter::All, sel: 0, scroll: ScrollHandle::new(), hwnd, was_active: false, _subs: subs }
    }

    fn visible(&self) -> Vec<Arc<Item>> {
        clipboard::visible(self.filter, self.query.text())
    }

    fn reset_sel(&mut self) {
        self.sel = 0;
        self.scroll.scroll_to_item(0);
    }

    fn move_sel(&mut self, d: isize) {
        let n = self.visible().len() as isize;
        if n == 0 {
            return;
        }
        self.sel = (self.sel as isize + d).clamp(0, n - 1) as usize;
        self.scroll.scroll_to_item(self.sel);
    }

    fn selected(&self) -> Option<Arc<Item>> {
        self.visible().get(self.sel).cloned()
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &e.keystroke;
        let m = &ks.modifiers;
        match ks.key.as_str() {
            "escape" => {
                if self.query.text().is_empty() {
                    window.remove_window();
                    return;
                }
                self.query.set_text("");
                self.reset_sel();
            }
            "up" => self.move_sel(-1),
            "down" => self.move_sel(1),
            "pageup" => self.move_sel(-5),
            "pagedown" => self.move_sel(5),
            "home" => self.move_sel(-100_000),
            "end" => self.move_sel(100_000),
            "enter" => {
                if let Some(it) = self.selected() {
                    cx.stop_propagation();
                    window.remove_window();
                    clipboard::paste(it.id, m.shift);
                    return;
                }
            }
            "delete" => {
                if let Some(it) = self.selected() {
                    clipboard::remove(it.id);
                    let n = self.visible().len();
                    self.sel = self.sel.min(n.saturating_sub(1));
                }
            }
            "tab" => {
                self.filter = self.filter.cycle(m.shift);
                self.reset_sel();
            }
            "p" if m.control && !m.alt => {
                if let Some(it) = self.selected() {
                    clipboard::toggle_pin(it.id);
                }
            }
            _ => match edit_query(&mut self.query, ks, cx) {
                KeyResult::Ignored => return,
                KeyResult::Changed => self.reset_sel(),
                _ => {}
            },
        }
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for ClipPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = self.visible();
        if self.sel >= items.len() {
            self.sel = items.len().saturating_sub(1);
        }
        let pick: Pick = Rc::new(|id: u64, plain: bool, window: &mut Window, _: &mut App| {
            window.remove_window();
            clipboard::paste(id, plain);
        });
        let cards: Vec<_> = items.iter().enumerate().map(|(i, it)| card(it, i == self.sel, true, pick.clone())).collect();
        let empty = empty_text(self.filter, self.query.text());
        let focused = self.focus.is_focused(window);
        let header = hrow()
            .gap(px(6.))
            .child(div().flex_1().min_w_0().child(query_field(&self.query, "Type to search", focused)))
            .child(
                icon_button("clip-clear", "trash", 14.).on_click(|_, window, _| {
                    clipboard::clear_unpinned();
                    window.refresh();
                }),
            )
            .child(icon_button("clip-settings", "gear", 14.).on_click(|_, window, _| {
                window.remove_window();
                services::open_tool(clipboard::TOOL);
            }));
        let content = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(12.))
            .child(header)
            .child(chips(self.filter, cx, |p: &mut ClipPopup, f| {
                p.filter = f;
                p.reset_sel();
            }))
            .child(if items.is_empty() {
                div().flex_1().p(px(24.)).text_center().text_size(px(12.5)).text_color(rgb(MUTED)).child(rtl_text::para(empty)).into_any_element()
            } else {
                div().id("clip-list").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll).children(cards).into_any_element()
            });
        div()
            .id("clip-popup")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .p(px(SHADOW_M))
            // A click in the transparent margin around the panel closes the popup.
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, window, _| window.remove_window()))
            .child(
                popup_panel()
                    .size_full()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(content)
                    .child(hint_footer(vec![key_hint(&["Enter"], "Paste"), key_hint(&["Shift", "Enter"], "Plain text"), key_hint(&["Esc"], "Close")])),
            )
    }
}

// ---- tool view -----------------------------------------------------------------------------------

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| ClipboardTool::new(window, cx)).into()
}

pub struct ClipboardTool {
    focus: FocusHandle,
    query: Buffer,
    filter: Filter,
    copied: Option<u64>,
}

impl ClipboardTool {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        watch(cx);
        ClipboardTool { focus: cx.focus_handle(), query: Buffer::default(), filter: Filter::All, copied: None }
    }

    /// Show the history filtered by `query` (the hub's search).
    pub fn reveal(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter = Filter::All;
        self.query.set_text(query.trim());
        window.focus(&self.focus);
        cx.notify();
    }

    fn toggle(key: &'static str, text: &str, def: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = settings::get_bool(key, def);
        toggle_row(SharedString::from(format!("ct-{key}")), tr(text), on).on_click(cx.listener(move |_, _, _, cx| {
            settings::set_bool(key, !settings::get_bool(key, def));
            cx.notify();
        }))
    }

    fn section(title: &str) -> Div {
        align(div().pt(px(14.)).pb(px(4.))).child(label(t(title)))
    }

    fn note(text: &str) -> Div {
        align(div().text_size(px(11.)).text_color(rgb(FAINT))).child(tpara(text))
    }
}

impl Render for ClipboardTool {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let items = clipboard::visible(self.filter, self.query.text());
        let weak = cx.entity().downgrade();
        let pick: Pick = Rc::new(move |id: u64, plain: bool, _: &mut Window, cx: &mut App| {
            clipboard::copy(id, plain);
            let _ = weak.update(cx, |t, cx| {
                t.copied = Some(id);
                cx.notify();
            });
        });
        let copied = self.copied;
        let cards: Vec<_> = items
            .iter()
            .map(|it| {
                let c = card(it, false, false, pick.clone());
                if copied == Some(it.id) {
                    c.child(align(div().text_size(px(10.5)).text_color(rgb(OK))).child(t("Copied")))
                } else {
                    c
                }
            })
            .collect();
        let focused = self.focus.is_focused(window);
        let hotkey = settings::get_str("clipboard.hotkey", "Win+V");
        let max = settings::get_num("clipboard.max", 50.0).round() as i32;

        let list = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(20.))
            .child(
                hrow()
                    .gap(px(10.))
                    .child(align(div().flex_1().min_w_0().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD)).child(t("Clipboard history")))
                    .child(button("clip-open-popup", t("Open picker")).on_click(|_, _, cx| {
                        popup::capture(false);
                        open_popup(cx);
                    })),
            )
            .child(
                div()
                    .id("clip-search")
                    .w_full()
                    .track_focus(&self.focus)
                    .on_click(cx.listener(|t, _, window, _| window.focus(&t.focus)))
                    .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            t.query.set_text("");
                        } else if !edit_query(&mut t.query, &e.keystroke, cx).used() {
                            return;
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(query_field(&self.query, "Type to search", focused)),
            )
            .child(chips(self.filter, cx, |t: &mut ClipboardTool, f| t.filter = f))
            .child(if items.is_empty() {
                div().p(px(24.)).text_center().text_size(px(12.5)).text_color(rgb(MUTED)).child(rtl_text::para(empty_text(self.filter, self.query.text()))).into_any_element()
            } else {
                div().id("clip-tool-list").flex_1().overflow_y_scroll().children(cards).into_any_element()
            })
            .child(Self::note("Click an item to copy it. Right-click or Shift+click copies plain text."));

        let side = div()
            .id("clip-settings")
            .w(px(320.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(Self::section("Clipboard history"))
            .child(Self::toggle("clipboard.enabled", "Enable clipboard history", true, cx))
            .child(
                hrow()
                    .gap(px(8.))
                    .py(px(4.))
                    .child(align(div().flex_1().min_w_0().text_size(px(13.))).child(t("Shortcut")))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(if hotkey.is_empty() { t("Off") } else { hotkey.into() }))
                    .child(button("clip-hotkey", t("Change")).on_click(|_, _, _| services::open_settings("Clipboard"))),
            )
            .child(Self::toggle("clipboard.replaceWinV", "Use Kinora's clipboard on Win+V", true, cx))
            .child(Self::note("Turn off to keep the Windows clipboard on Win+V"))
            .child(align(div().pt(px(8.)).text_size(px(13.))).child(t("Items to keep")))
            .child(hrow().flex_wrap().gap(px(6.)).pt(px(4.)).children([25, 50, 100, 200].into_iter().map(|n| {
                chip(("clip-max", n as usize), n.to_string(), max == n).on_click(cx.listener(move |_, _, _, cx| {
                    settings::set_num("clipboard.max", n as f64);
                    cx.notify();
                }))
            })))
            .child(Self::toggle("clipboard.images", "Save images", true, cx))
            .child(Self::toggle("clipboard.files", "Save copied files", true, cx))
            .child(Self::toggle("clipboard.persist", "Keep history after restart", true, cx))
            .child(Self::note("Pinned items are always kept"))
            .child(Self::section("Pasting"))
            .child(Self::toggle("clipboard.autoPaste", "Paste into the active app after choosing an item", true, cx))
            .child(Self::toggle("clipboard.plain", "Always paste as plain text", false, cx))
            .child(Self::note("Right-click an item or press Shift+Enter to paste one item as plain text"))
            .child(Self::section("Privacy"))
            .child(Self::toggle("clipboard.ignorePasswords", "Ignore passwords from password managers", true, cx))
            .child(hrow().pt(px(8.)).child(button("clip-clear-all", t("Clear history")).child(icon("trash", 13., FG)).on_click(cx.listener(|_, _, _, cx| {
                clipboard::clear_unpinned();
                cx.notify();
            }))))
            .child(Self::note("Pinned items are kept"))
            .child(div().pt(px(16.)).child(Self::note(
                "Keys: type to search, Up/Down to choose, Enter to paste, Shift+Enter plain text, Ctrl+P pin, Delete remove, Tab switch filter.",
            )));

        hrow()
            .items_start()
            .size_full()
            .bg(rgb(BG))
            .font_family(ui_font())
            .text_color(rgb(FG))
            .child(list)
            .child(div().w(px(1.)).h_full().bg(rgb(LINE)))
            .child(side)
    }
}
