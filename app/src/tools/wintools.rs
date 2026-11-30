//! Window tools: the snap-layouts picker popup (`open_picker`, opened by the
//! `wintools.layoutsHotkey` binding through `services::open_tool("snap-layouts")`) and the tool
//! view (picker settings, shortcuts, windows Kinora keeps on top, compact system monitor).
//! Logic: `kinora_wintools`.

use super::search::{open_popup_window, popup_panel, SHADOW_M};
use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_productivity::popup;
use kinora_shell_core::{i18n, runtime, services, settings, tr};
use kinora_wintools::layout::{picker as pm, Frac, LAYOUTS};
use kinora_wintools::module::{self as wm, KEY_LAYOUTS, KEY_LAYOUTS_ON, KEY_MIN_ALL, KEY_MOVE, KEY_PIN};
use kinora_wintools::{picker, sysmon, win};
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "wintools", title: "Window tools", icon: "layout", group: Group::Productivity };

fn rtl() -> bool {
    i18n::rtl()
}

fn hrow() -> Div {
    let d = div().flex().items_center();
    if rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

fn col() -> Div {
    let d = div().flex().flex_col();
    if rtl() {
        d.items_end()
    } else {
        d
    }
}

fn card() -> Div {
    let c = panel_card();
    if rtl() {
        c.items_end()
    } else {
        c
    }
}

fn card_title(text: &str) -> Div {
    crate::anchor::mark(div(), text).text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t(text))
}

// ---- layout thumbnails ---------------------------------------------------------------------------

/// Height of a layout thumbnail in the tool view (its width is the picker's cell width).
const THUMB_H: f32 = 62.;

/// A clickable layout thumbnail for the tool view: fixed size, every zone its own clickable
/// element placed in **pixels** (the same geometry as the picker popup) — a click puts the
/// last active window there.
///
/// (It used to stretch to its grid cell and place the zones with percentage insets / sizes in
/// a `size_full` box: that only works when every ancestor has a definite width, and in the hub
/// four of the six layouts drew no zones.)
fn thumb(id: usize, zones: &[Frac], cx: &mut Context<WinToolsView>) -> Stateful<Div> {
    let (w, h, inset) = (pm::CELL_W, THUMB_H, pm::INSET);
    let (iw, ih) = (w - inset * 2., h - inset * 2.);
    let mut cell = div().id(("cell", id)).relative().flex_none().w(px(w)).h(px(h)).rounded(px(8.)).bg(rgb(RAISE));
    for (zi, z) in zones.iter().enumerate() {
        cell = cell.child(
            div()
                .id(("zone", id * 16 + zi))
                .absolute()
                .left(px(inset + z.l * iw + 2.))
                .top(px(inset + z.t * ih + 2.))
                .w(px(((z.r - z.l) * iw - 4.).max(2.)))
                .h(px(((z.b - z.t) * ih - 4.).max(2.)))
                .rounded(px(4.))
                .bg(rgba(0x8e8c9c48))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(ZOOM)))
                .on_click(cx.listener(move |v, _, _, cx| v.snap_last(id, zi, cx))),
        );
    }
    cell
}

/// The window the user was in before Kinora: the topmost visible, un-cloaked, titled app window
/// of another process (Z order), skipping minimized and tool windows.
fn last_app_window() -> Option<isize> {
    use kinora_shell_core::windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::{
        GetTopWindow, GetWindow, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
        GWL_EXSTYLE, GW_HWNDNEXT, GW_OWNER, WS_EX_TOOLWINDOW,
    };
    let me = std::process::id();
    unsafe {
        let mut h = GetTopWindow(None).ok()?;
        for _ in 0..4096 {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut _, 4);
            let candidate = pid != me
                && IsWindowVisible(h).as_bool()
                && !IsIconic(h).as_bool()
                && cloaked == 0
                && ex & WS_EX_TOOLWINDOW.0 == 0
                && GetWindow(h, GW_OWNER).is_err()
                && GetWindowTextLengthW(h) > 0
                && !matches!(kinora_shell_core::util::class_name(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd");
            if candidate {
                return Some(h.0 as isize);
            }
            h = GetWindow(h, GW_HWNDNEXT).ok()?;
        }
    }
    None
}

// ---- picker popup ------------------------------------------------------------------------------------

struct PickerWindow(Option<WindowHandle<SnapPicker>>);
impl Global for PickerWindow {}

/// Toggle the snap-layouts picker next to the window recorded by the hotkey (main thread). The
/// app calls this for `services::open_tool("snap-layouts")`.
pub fn open_picker(cx: &mut App) {
    if let Some(h) = cx.try_global::<PickerWindow>().and_then(|g| g.0) {
        cx.set_global(PickerWindow(None));
        if h.update(cx, |_, window, _| window.remove_window()).is_ok() {
            picker::cancel();
            return;
        }
    }
    if picker::target().is_none() {
        return;
    }
    let (pw, ph) = picker::panel_size();
    let (rect, scale) = picker::window_rect(pw + 2. * SHADOW_M, ph + 2. * SHADOW_M);
    let handle = open_popup_window(cx, rect, scale, true, SnapPicker::new);
    cx.set_global(PickerWindow(handle));
}

pub struct SnapPicker {
    focus: FocusHandle,
    hwnd: isize,
    was_active: bool,
    chosen: bool,
    _subs: Vec<Subscription>,
}

impl SnapPicker {
    fn new(window: &mut Window, cx: &mut Context<Self>, hwnd: isize) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let subs = vec![
            cx.observe_window_activation(window, |p: &mut SnapPicker, window, _| {
                if window.is_window_active() {
                    p.was_active = true;
                } else if p.was_active {
                    window.remove_window();
                }
            }),
            cx.on_release(|p: &mut SnapPicker, cx| {
                popup::unregister_popup(p.hwnd);
                if !p.chosen {
                    picker::cancel();
                }
                cx.set_global(PickerWindow(None));
            }),
        ];
        SnapPicker { focus, hwnd, was_active: false, chosen: false, _subs: subs }
    }

    fn pick(&mut self, l: usize, z: usize, window: &mut Window) {
        self.chosen = true;
        picker::choose(l, z);
        window.remove_window();
    }
}

impl Render for SnapPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (pw, ph) = picker::panel_size();
        let rows = pm::rows(LAYOUTS.len());
        // Every zone is its own clickable element.
        let mut grid = col().gap(px(pm::GAP));
        for r in 0..rows {
            let mut row = hrow().gap(px(pm::GAP));
            for c in 0..pm::COLS {
                let li = r * pm::COLS + c;
                let Some(l) = LAYOUTS.get(li) else { break };
                let inset = pm::INSET;
                let (iw, ih) = (pm::CELL_W - inset * 2., pm::CELL_H - inset * 2.);
                let mut cell = div().id(("pcell", li)).relative().w(px(pm::CELL_W)).h(px(pm::CELL_H)).flex_none().rounded(px(8.)).bg(rgb(RAISE));
                for (zi, z) in l.zones.iter().enumerate() {
                    cell = cell.child(
                        div()
                            .id(("pzone", li * 16 + zi))
                            .absolute()
                            .left(px(inset + z.l * iw + 2.))
                            .top(px(inset + z.t * ih + 2.))
                            .w(px(((z.r - z.l) * iw - 4.).max(2.)))
                            .h(px(((z.b - z.t) * ih - 4.).max(2.)))
                            .rounded(px(4.))
                            .bg(rgba(0x8e8c9c48))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(ZOOM)))
                            .on_click(cx.listener(move |p, _, window, _| p.pick(li, zi, window))),
                    );
                }
                row = row.child(cell);
            }
            grid = grid.child(row);
        }
        div()
            .id("snap-picker")
            .key_context("SnapPicker")
            .track_focus(&self.focus)
            .size_full()
            .p(px(SHADOW_M))
            .on_key_down(cx.listener(|_, e: &KeyDownEvent, window, _| {
                if e.keystroke.key == "escape" {
                    window.remove_window();
                }
            }))
            .child(
                popup_panel()
                    .w(px(pw))
                    .h(px(ph))
                    .p(px(pm::PAD))
                    .child(
                        div()
                            .h(px(pm::TITLE))
                            .w_full()
                            .when(rtl(), |d| d.text_right())
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .child(t("Snap layouts")),
                    )
                    .child(grid),
            )
    }
}

// ---- tool view -----------------------------------------------------------------------------------------

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| WinToolsView { last_render: None, polling: false, has_windows_layouts: wm::windows_has_snap_layouts(), note: None }).into()
}

pub struct WinToolsView {
    last_render: Option<Instant>,
    polling: bool,
    has_windows_layouts: bool,
    /// Feedback of the last click on a layout (logical text, ok?, when).
    note: Option<(String, bool, Instant)>,
}

impl WinToolsView {
    /// Re-render once a second while the view is shown (the sampler stops on its own when not).
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| {
            let mut seen = sysmon::generation();
            loop {
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let Ok(go) = this.update(cx, |v: &mut WinToolsView, cx| {
                    let visible = v.last_render.is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                    if !visible {
                        v.polling = false;
                        return false;
                    }
                    let g = sysmon::generation();
                    if g != seen || v.note.as_ref().is_some_and(|n| n.2.elapsed() > Duration::from_secs(5)) {
                        seen = g;
                        cx.notify();
                    }
                    true
                }) else {
                    break;
                };
                if !go {
                    break;
                }
            }
        })
        .detach();
    }

    /// A zone of a layout thumbnail was clicked: put the last active window there.
    fn snap_last(&mut self, layout: usize, zone: usize, cx: &mut Context<Self>) {
        let Some(z) = LAYOUTS.get(layout).and_then(|l| l.zones.get(zone)).copied() else { return };
        self.note = Some(match last_app_window() {
            None => (tr("Open the window you want to arrange first, then click a zone here."), false, Instant::now()),
            Some(h) => match win::refuse_reason(win::hwnd(h)) {
                Some(why) => (tr(why), false, Instant::now()),
                None => {
                    runtime::post(move || {
                        let hw = win::hwnd(h);
                        if win::snap(hw, z).is_ok() {
                            runtime::after(40, move || kinora_shell_core::shell::activate(win::hwnd(h)));
                        }
                    });
                    (kinora_shell_core::trf!("Moved “%ls”", window_text(h)), true, Instant::now())
                }
            },
        });
        cx.notify();
    }

    /// "Try it": bring the last window back and open the picker next to it, as the shortcut does.
    fn try_picker(&mut self, cx: &mut Context<Self>) {
        match last_app_window() {
            None => self.note = Some((tr("Open the window you want to arrange first, then click a zone here."), false, Instant::now())),
            Some(h) => {
                self.note = None;
                runtime::post(move || {
                    kinora_shell_core::shell::activate(win::hwnd(h));
                    runtime::after(180, picker::open_for_foreground);
                });
            }
        }
        cx.notify();
    }

    fn shortcut_row(&self, id: &'static str, label: &str, key: &str, def: &str) -> Stateful<Div> {
        let combo = settings::get_str(key, def);
        let text = if combo.trim().is_empty() { tr("Not set") } else { combo };
        label_row(id, tr(label), "", div().px(px(8.)).py(px(3.)).rounded(px(6.)).bg(rgb(RAISE)).text_size(px(12.)).text_color(rgb(MUTED)).whitespace_nowrap().child(v(text)))
    }

    /// Four equal tiles (2 × 2 at narrow widths), fixed heights, tabular digits: live values
    /// never move the layout.
    fn monitor_card(&self, window: &Window) -> Div {
        let s = sysmon::sample();
        let pct = |v: Option<f64>| v.map(|x| format!("{:.0}%", x)).unwrap_or_else(|| "–".into());
        let ram_frac = if s.ram_total > 0 { Some(s.ram_used as f64 / s.ram_total as f64) } else { None };
        let (ram, ram_sub) =
            if s.ram_total > 0 { (sysmon::fmt_gb(s.ram_used), format!("/ {}", sysmon::fmt_gb(s.ram_total))) } else { ("–".into(), String::new()) };
        let (down, up) = match (s.down, s.up) {
            (Some(d), Some(u)) => (format!("↓ {}", sysmon::fmt_rate(d)), format!("↑ {}", sysmon::fmt_rate(u))),
            _ => ("–".into(), String::new()),
        };
        let cols = grid_cols_for(content_width(window) - 2. * SP_CARD, 150., 4);
        card()
            .child(card_title("System monitor"))
            .child(
                even_grid(cols)
                    .child(stat_tile("Processor", pct(s.cpu), "", s.cpu.map(|x| x / 100.), ZOOM))
                    .child(stat_tile("Memory", ram, ram_sub, ram_frac, CLIP))
                    .child(stat_tile("Graphics", pct(s.gpu), "", s.gpu.map(|x| x / 100.), OK))
                    .child(stat_tile("Network", down, up, None, 0xf5a524)),
            )
            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(t("Measured only while this page is open")))
    }

    fn layouts_card(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let on = wm::layouts_on();
        let combo = settings::get_str(KEY_LAYOUTS, "Win+Z");
        let combo = if combo.trim().is_empty() { "Win+Z".to_owned() } else { combo };
        let how = if on {
            kinora_shell_core::trf!("Press %ls over any window, then click where it should go.", combo)
        } else {
            kinora_shell_core::trf!("Turn this on, then press %ls over any window.", combo)
        };
        let n = LAYOUTS.len() as u16;
        let fit = grid_cols_for(content_width(window) - 2. * SP_CARD, pm::CELL_W, n);
        // Even rows: every layout in one row, or half of them per row.
        let cols = if fit >= n { n } else { n.div_ceil(2).min(fit.max(2)) };
        let mut thumbs = even_grid(cols);
        for (i, l) in LAYOUTS.iter().enumerate() {
            thumbs = thumbs.child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(thumb(i, l.zones, cx))
                    .child(
                        div()
                            .w(px(pm::CELL_W))
                            .text_center()
                            .text_size(px(10.5))
                            .text_color(rgb(FAINT))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(t(l.name)),
                    ),
            );
        }
        let mut c = card()
            .child(card_title("Snap layouts"))
            .child(div().w_full().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(para(how)))
            .child(
                div()
                    .w_full()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .when(rtl(), |d| d.text_right())
                    .child(para(tr("Or click a zone below: the window you used last moves there."))),
            )
            .child(thumbs);
        if let Some((text, ok, at)) = &self.note {
            if at.elapsed() < Duration::from_secs(5) {
                c = c.child(div().w_full().text_size(px(12.)).text_color(rgb(if *ok { OK } else { REC })).when(rtl(), |d| d.text_right()).child(para(text.clone())));
            }
        }
        c.child(
            label_row(
                "wt-layouts-on",
                tr("Use Kinora's snap layouts picker"),
                if self.has_windows_layouts {
                    tr("Windows 11 has its own snap layouts on Win+Z. While this is on, Kinora's picker takes over that shortcut; turn it off to give Win+Z back to Windows.")
                } else {
                    String::new()
                },
                toggle(on),
            )
            .cursor_pointer()
            .on_click(cx.listener(|_, _, _, cx| {
                settings::set_bool(KEY_LAYOUTS_ON, !wm::layouts_on());
                cx.notify();
            })),
        )
        .child(
            hrow()
                .w_full()
                .gap(px(SP_GAP))
                .child(primary_button("wt-try", tr("Try it")).on_click(cx.listener(|v, _, _, cx| v.try_picker(cx))))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(rgb(FAINT))
                        .when(rtl(), |d| d.text_right())
                        .child(para(tr("Opens the picker next to the window you used last."))),
                ),
        )
    }
}

impl Render for WinToolsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = Some(Instant::now());
        sysmon::keep();
        self.poll(cx);

        let layouts = self.layouts_card(window, cx);

        let shortcuts = card()
            .child(card_title("Shortcuts"))
            .child(self.shortcut_row("wt-k-layouts", "Snap layouts picker", KEY_LAYOUTS, "Win+Z"))
            .child(self.shortcut_row("wt-k-min", "Minimize all / bring back", KEY_MIN_ALL, ""))
            .child(self.shortcut_row("wt-k-move", "Move the active window to the other monitor", KEY_MOVE, ""))
            .child(self.shortcut_row("wt-k-pin", "Always on top for the active window", KEY_PIN, ""))
            .child(hrow().pt(px(4.)).child(button("wt-settings", tr("Change shortcuts")).on_click(|_, _, _| services::open_settings(wm::PAGE))))
            .child(div().w_full().text_size(px(11.5)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(para(tr(
                "Windows of apps running as administrator, full-screen windows and games are left alone.",
            ))));

        let pinned = win::pinned();
        let mut pins = card().child(card_title("Always on top"));
        if pinned.is_empty() {
            pins = pins.child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(t("No window is kept on top by Kinora")));
        }
        for h in pinned {
            let title = window_text(h);
            pins = pins.child(label_row(
                ("wt-pin", h as usize),
                v(if title.is_empty() { tr("Untitled window") } else { title }),
                "",
                button(("wt-unpin", h as usize), tr("Take off top")).on_click(move |_, _, _| {
                    runtime::post(move || {
                        let hw = win::hwnd(h);
                        if win::is_topmost(hw) {
                            let _ = win::toggle_pin(hw);
                        }
                    })
                }),
            ));
        }

        div()
            .id("wintools-root")
            .size_full()
            .overflow_y_scroll()
            .p(px(SP_PAGE))
            .font_family(ui_font())
            .child(
                page_column(window)
                    .when(rtl(), |d| d.items_end())
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Window tools")))
                    .child(self.monitor_card(window))
                    .child(layouts)
                    .child(shortcuts)
                    .child(pins),
            )
    }
}

fn window_text(h: isize) -> String {
    use kinora_shell_core::windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    let mut b = [0u16; 256];
    let n = unsafe { GetWindowTextW(win::hwnd(h), &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
