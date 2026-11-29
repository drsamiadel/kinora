//! Colors and small reusable widgets.

use gpui::prelude::*;
use gpui::*;

use crate::rtl_text::{para, v};

pub const BG: u32 = 0x0e0e12;
pub const PANEL: u32 = 0x16161c;
pub const RAISE: u32 = 0x1f1f27;
pub const RAISE2: u32 = 0x2a2a35;
pub const LINE: u32 = 0x2a2933;
pub const FG: u32 = 0xecebf1;
pub const MUTED: u32 = 0x8e8c9c;
pub const FAINT: u32 = 0x5d5b6b;
pub const REC: u32 = 0xff4d3d;
pub const ZOOM: u32 = 0x8b6cff;
pub const CLIP: u32 = 0x3d7bff;
pub const OK: u32 = 0x34c38f;

// ---- spacing ---------------------------------------------------------------------------------------
// One scale for every tool view, so pages line up at the hub's minimum and normal widths.

/// Outer padding of a tool page (and of a popup's content).
pub const SP_PAGE: f32 = 20.;
/// Inner padding of a card.
pub const SP_CARD: f32 = 16.;
/// Gap between cards, grid cells and stacked blocks.
pub const SP_GAP: f32 = 12.;
/// Space above a section title.
pub const SP_SECTION: f32 = 20.;
/// Gap between the pieces of a row (icon, text, control).
pub const SP_ROW: f32 = 8.;
/// Corner radius of cards.
pub const R_CARD: f32 = 12.;
/// Height of every single-line text / search field.
pub const FIELD_H: f32 = 34.;
/// Width of the hub's sidebar (tool views get the rest of the window).
pub const HUB_SIDEBAR_W: f32 = 232.;

/// The standard card: full width, column, [`SP_CARD`] padding, panel colour.
pub fn panel_card() -> Div {
    div().w_full().flex().flex_col().gap(px(SP_ROW)).p(px(SP_CARD)).rounded(px(R_CARD)).bg(rgb(PANEL)).border_1().border_color(rgb(LINE))
}

/// Tabular (fixed-width) digits for live numbers, so a changing value never changes its width.
pub fn tabular<E: Styled>(mut e: E) -> E {
    e.text_style().get_or_insert_with(Default::default).font_features = Some(FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)])));
    e
}

/// A live value: one line, tabular digits, clipped instead of wrapping. (No `text_ellipsis`:
/// in GPUI 0.2 the ellipsis truncation ignores the `tnum` font feature and cuts the whole
/// value down to "…".)
pub fn value_text(text: impl Into<SharedString>, size: f32, color: u32) -> Div {
    tabular(div().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(size)).text_color(rgb(color)).child(v(text)))
}

/// Width available to a tool view inside the hub (window minus sidebar minus page padding).
pub fn content_width(window: &Window) -> f32 {
    (f32::from(window.viewport_size().width) - HUB_SIDEBAR_W - 2. * SP_PAGE).max(200.)
}

/// The column of a tool page inside the hub: exactly [`content_width`] wide (a definite pixel
/// width, so `w_full` cards and grids inside never fall back to shrink-to-content widths),
/// stacking its children with [`SP_GAP`]; children stretch to the full width.
pub fn page_column(window: &Window) -> Div {
    div().w(px(content_width(window))).flex_none().flex().flex_col().gap(px(SP_GAP))
}

/// How many equal columns of at least `min_cell` px fit in `width` (1..=`max`; when 4 are
/// possible but only 3 fit, 2 are used so a 2 × 2 grid stays even).
pub fn grid_cols_for(width: f32, min_cell: f32, max: u16) -> u16 {
    let fit = ((width + SP_GAP) / (min_cell + SP_GAP)).floor().max(1.) as u16;
    let n = fit.min(max).max(1);
    if max == 4 && n == 3 {
        2
    } else {
        n
    }
}

/// Equal-width grid of `cols` columns with the standard gap (cells stretch to the row height).
pub fn even_grid(cols: u16) -> Div {
    div().w_full().grid().grid_cols(cols.max(1)).gap(px(SP_GAP))
}

/// A stat tile for a grid: caption, big value, secondary line, optional bar. Every line has a
/// fixed height and never wraps, so live values never move the layout.
pub fn stat_tile(caption: &str, value: impl Into<SharedString>, sub: impl Into<SharedString>, frac: Option<f64>, color: u32) -> Div {
    let rtl = kinora_shell_core::i18n::rtl();
    div()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(4.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(rgb(RAISE))
        .when(rtl, |d| d.items_end())
        .child(div().w_full().h(px(15.)).text_size(px(11.)).text_color(rgb(MUTED)).when(rtl, |d| d.text_right()).whitespace_nowrap().overflow_hidden().text_ellipsis().child(crate::rtl_text::t(caption)))
        .child(value_text(value, 18., FG).w_full().h(px(24.)).font_weight(FontWeight::SEMIBOLD).when(rtl, |d| d.text_right()))
        .child(value_text(sub, 11., FAINT).w_full().h(px(15.)).when(rtl, |d| d.text_right()))
        .child(
            div().mt(px(2.)).w_full().h(px(4.)).rounded_full().bg(rgb(if frac.is_some() { RAISE2 } else { RAISE })).flex().when(rtl, |d| d.justify_end()).child(
                div().h_full().rounded_full().bg(rgb(color)).w(relative(frac.unwrap_or(0.0).clamp(0.0, 1.0) as f32)),
            ),
        )
}

// ---- text fields -----------------------------------------------------------------------------------

/// The text caret of the single-line fields.
pub fn text_caret(h: f32) -> Div {
    div().flex_none().w(px(1.5)).h(px(h)).bg(rgb(FG))
}

/// The box of every single-line field: full width of its container, [`FIELD_H`] tall, same
/// padding, border highlighted while focused. Mirrored in RTL.
pub fn field_shell(focused: bool) -> Div {
    div()
        .w_full()
        .min_w_0()
        .h(px(FIELD_H))
        .min_h(px(FIELD_H))
        .flex()
        .when(kinora_shell_core::i18n::rtl(), |d| d.flex_row_reverse())
        .items_center()
        .gap(px(SP_ROW))
        .px(px(10.))
        .rounded(px(8.))
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(if focused { ZOOM } else { LINE }))
        .cursor_text()
        .overflow_hidden()
}

/// macOS draws its own window buttons (traffic lights): skip ours and leave room for them.
pub const NATIVE_WINDOW_BUTTONS: bool = cfg!(target_os = "macos");
/// Left padding of a custom title bar.
pub const TITLEBAR_PAD_LEFT: f32 = if NATIVE_WINDOW_BUTTONS { 80. } else { 14. };

pub fn ui_font() -> &'static str {
    if cfg!(windows) {
        "Segoe UI"
    } else {
        ".SystemUIFont"
    }
}

pub fn icon(name: &str, size: f32, color: u32) -> Svg {
    svg().path(format!("icons/{name}.svg")).size(px(size)).flex_none().text_color(rgb(color))
}

/// Small section label. Like every helper here, the text is put in visual order
/// ([`crate::rtl_text`]) so Arabic draws correctly.
pub fn label(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    let d = div().text_size(px(11.)).text_color(rgb(MUTED)).font_weight(FontWeight::MEDIUM);
    crate::anchor::mark(d, &text).child(v(text))
}

/// A pill-shaped choice chip.
pub fn chip(id: impl Into<ElementId>, text: impl Into<SharedString>, selected: bool) -> Stateful<Div> {
    let text: SharedString = text.into();
    crate::anchor::mark(div().id(id), &text)
        .px(px(10.))
        .py(px(5.))
        .rounded(px(7.))
        .text_size(px(12.))
        .cursor_pointer()
        .when(selected, |d| d.bg(rgb(FG)).text_color(rgb(BG)).font_weight(FontWeight::SEMIBOLD))
        .when(!selected, |d| d.bg(rgb(RAISE)).text_color(rgb(MUTED)).hover(|s| s.bg(rgb(RAISE2)).text_color(rgb(FG))))
        .child(v(text))
}

pub fn toggle(on: bool) -> Div {
    div()
        .w(px(32.))
        .h(px(18.))
        .flex_none()
        .rounded_full()
        .bg(rgb(if on { ZOOM } else { 0x3a3946 }))
        .relative()
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 16. } else { 2. }))
                .size(px(14.))
                .rounded_full()
                .bg(rgb(if on { 0xffffff } else { 0xc9c7d4 })),
        )
}

/// The shared "text + control" row used by Settings and every tool view: the text column takes
/// the remaining width and wraps (`flex_1` + `min_w_0`), the control keeps its size
/// (`flex_none`), with a gap between them; mirrored in RTL (control on the left).
///
/// `label` / `hint` are *logical* (already translated) strings: they may wrap, so RTL lines are
/// reordered after wrapping ([`crate::rtl_text::para`]). An empty hint is omitted.
pub fn label_row(id: impl Into<ElementId>, label: impl Into<SharedString>, hint: impl Into<SharedString>, control: impl IntoElement) -> Stateful<Div> {
    let rtl = kinora_shell_core::i18n::rtl();
    let label: SharedString = label.into();
    let hint: SharedString = hint.into();
    crate::anchor::mark(div().id(id), &label)
        .w_full()
        .flex()
        .when(rtl, |d| d.flex_row_reverse())
        .items_center()
        .gap(px(12.))
        .py(px(4.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .when(rtl, |d| d.text_right())
                .when(!label.is_empty(), |d| d.child(div().text_size(px(13.)).text_color(rgb(FG)).child(para(label))))
                .when(!hint.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(para(hint)))),
        )
        .child(div().flex_none().flex().items_center().child(control))
}

/// Row: label and a toggle (see [`label_row`]; `text` is the translated, logical label).
pub fn toggle_row(id: impl Into<ElementId>, text: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    label_row(id, text, "", toggle(on)).cursor_pointer()
}

pub fn button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text: SharedString = text.into();
    crate::anchor::mark(div().id(id), &text)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .px(px(12.))
        .py(px(7.))
        .rounded(px(8.))
        .bg(rgb(RAISE))
        .text_size(px(12.5))
        .text_color(rgb(FG))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(v(text))
}

pub fn primary_button(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text: SharedString = text.into();
    crate::anchor::mark(div().id(id), &text)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .px(px(14.))
        .py(px(7.))
        .rounded(px(8.))
        .bg(rgb(FG))
        .text_size(px(12.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(BG))
        .cursor_pointer()
        .hover(|s| s.opacity(0.9))
        .child(v(text))
}

/// Activation on the left-button **press** for small icon buttons (delete / edit / close
/// icons, often nested in a clickable card or panel).
///
/// `on_click` only fires when the element's hitbox is hovered both at the press and at the
/// release, judged on the frames rendered at those moments; a pointer that lands on a small
/// icon without a prior mouse move over it (it jumped there, or the content moved under it)
/// could lose the first click that way, while a press is judged once, on the hit test made for
/// that very event. The press also stops propagation, so the parent's click does not run.
pub trait OnPress: InteractiveElement + Sized {
    fn on_press(self, listener: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_mouse_down(MouseButton::Left, move |ev, window, cx| {
            cx.stop_propagation();
            listener(ev, window, cx);
        })
    }
}

impl<T: InteractiveElement> OnPress for T {}

pub fn icon_button(id: impl Into<ElementId>, name: &str, size: f32) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size + 14.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(icon(name, size, FG))
}

/// Visual slider (0..1). Interaction is wired by the owner (needs the track bounds).
pub fn slider_visual(value: f32) -> Div {
    let v = value.clamp(0.0, 1.0);
    div()
        .relative()
        .h(px(18.))
        .w_full()
        .flex()
        .items_center()
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(rgb(LINE))
                .child(div().absolute().left_0().top_0().h_full().w(relative(v)).rounded_full().bg(rgb(ZOOM))),
        )
        .child(
            div()
                .absolute()
                .left(relative(v))
                .ml(px(-7.))
                .size(px(14.))
                .rounded_full()
                .bg(rgb(0xffffff))
                .shadow_sm(),
        )
}

pub fn fmt_time(t: f64) -> String {
    let t = t.max(0.0);
    let m = (t / 60.0).floor() as u64;
    let s = t - m as f64 * 60.0;
    format!("{m:02}:{s:04.1}")
}

pub fn fmt_clock(t: f64) -> String {
    let t = t.max(0.0) as u64;
    format!("{:02}:{:02}", t / 60, t % 60)
}

pub fn logo() -> ImageSource {
    ImageSource::Resource(Resource::Embedded("logo-64.png".into()))
}

/// For see-through popups that draw their own panel and shadow: remove everything Windows 11's
/// DWM adds around a top-level window — the 1 px border, the rounded corners, the drop shadow and
/// any system backdrop — so only the panel is visible (otherwise a faint empty "window" frame
/// shows around the transparent margin).
pub fn bare_popup(hwnd: isize) {
    #[cfg(windows)]
    {
        use kinora_shell_core::windows::Win32::Foundation::HWND;
        use kinora_shell_core::windows::Win32::Graphics::Dwm::{
            DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_NCRENDERING_POLICY, DWMWA_SYSTEMBACKDROP_TYPE,
            DWMWA_WINDOW_CORNER_PREFERENCE,
        };
        if hwnd == 0 {
            return;
        }
        let h = HWND(hwnd as _);
        let set = |attr, v: u32| unsafe {
            let _ = DwmSetWindowAttribute(h, attr, &v as *const u32 as *const _, 4);
        };
        set(DWMWA_WINDOW_CORNER_PREFERENCE, 1); // DWMWCP_DONOTROUND
        set(DWMWA_BORDER_COLOR, 0xFFFF_FFFE); // DWMWA_COLOR_NONE
        set(DWMWA_SYSTEMBACKDROP_TYPE, 1); // DWMSBT_NONE
        set(DWMWA_NCRENDERING_POLICY, 1); // DWMNCRP_DISABLED → no DWM shadow
    }
    #[cfg(not(windows))]
    let _ = hwnd;
}

/// Turn off the DWM show / hide / close animations of a window. A popup destroyed (or hidden)
/// while its open animation still runs otherwise leaves a "ghost" frame with its shadow on screen
/// (same fix as `kinora_capture::set_window_shown` for the recorder).
pub fn no_dwm_transitions(hwnd: isize) {
    #[cfg(windows)]
    {
        use kinora_shell_core::windows::Win32::Foundation::HWND;
        use kinora_shell_core::windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_TRANSITIONS_FORCEDISABLED};
        if hwnd == 0 {
            return;
        }
        let off: kinora_shell_core::windows::core::BOOL = true.into();
        unsafe {
            let _ = DwmSetWindowAttribute(HWND(hwnd as _), DWMWA_TRANSITIONS_FORCEDISABLED, &off as *const _ as *const _, std::mem::size_of_val(&off) as u32);
        }
    }
    #[cfg(not(windows))]
    let _ = hwnd;
}

/// Native window handle (HWND on Windows, NSView on macOS) of a GPUI window, for OS tweaks.
pub fn native_handle(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        RawWindowHandle::AppKit(h) => Some(h.ns_view.as_ptr() as isize),
        _ => None,
    }
}
