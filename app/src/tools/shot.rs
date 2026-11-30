//! Screenshots: the hub page, the frozen-screen selection overlay (one window per monitor, with
//! magnifier and pixel colour), the annotation editor, pinned images, the colour picker and OCR.
//! Logic (capture, annotation model + rasterizer, DirectWrite text, Windows OCR, clipboard,
//! files) lives in `kinora_shot`; this file only draws and routes.
//!
//! Tool ids: `shot-capture` (the hotkey's frozen screen is ready), `ocr:<path>` (Explorer menu).

use super::{Group, ToolInfo};
use crate::pdf::input::{BoxEvent, TextBox};
use crate::rtl_text::{para, para_auto, t, tf, v, v_auto};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, services, settings, tr, trf};
use kinora_shot::annotate::{arrow_geometry, Doc, Image as ShotImage, Rect as PxRect, Shape, Tool, P};
use kinora_shot::capture::{matches_logical, Frozen, Mode};
use kinora_shot::select::{SelMode, Selection};
use kinora_shot::color::{self, Format as ColorFormat, Rgb};
use kinora_shot::ocr::{self, LangPref, OcrOutcome};
use kinora_shot::{keys, output, place};
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "shot", title: "Screenshot", icon: "camera", group: Group::Media };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| ShotTool { status: None, ar_ocr: None }).into()
}

fn rtl() -> bool {
    i18n::rtl()
}

fn hrow() -> Div {
    let d = div().flex().items_center();
    if rtl() {
        d.flex_row_reverse()
    } else {
        d.flex_row()
    }
}

fn to_render(img: &ShotImage) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(img.w, img.h, img.px.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

fn notify(text: String) {
    services::notify(&tr("Screenshot"), &text);
}

fn copy_text(cx: &mut App, s: &str) {
    cx.write_to_clipboard(ClipboardItem::new_string(s.to_owned()));
}

// ================================================================================================
// Hub page
// ================================================================================================

pub struct ShotTool {
    status: Option<String>,
    ar_ocr: Option<bool>,
}

fn section(title: SharedString) -> Div {
    panel_card()
        .gap(px(10.))
        .child(crate::anchor::mark(div(), &title).w_full().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(title))
}

fn muted(text: String) -> Div {
    div().w_full().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(text))
}

fn swatch(id: impl Into<ElementId>, c: Rgb, size: f32) -> Stateful<Div> {
    div().id(id).size(px(size)).flex_none().rounded(px(6.)).bg(rgb(c.to_u32())).border_1().border_color(rgb(LINE)).cursor_pointer()
}

/// Ask for an image file, then open it in the editor with OCR running.
fn pick_image_for_ocr(cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(t("Open")) });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await {
            if let Some(p) = paths.into_iter().next() {
                let _ = cx.update(|cx| open_image_file(cx, p, true));
            }
        }
    })
    .detach();
}

impl Render for ShotTool {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.ar_ocr.is_none() {
            // Asked once per view (WinRT query).
            self.ar_ocr = Some(ocr::arabic_installed());
        }
        let hk = settings::get_str(keys::HOTKEY, kinora_shot::DEFAULT_HOTKEY);
        let pk = settings::get_str(keys::PICKER_HOTKEY, "");
        let fmt = ColorFormat::current();
        let history = color::history();

        let actions = hrow()
            .flex_wrap()
            .gap(px(8.))
            .child(primary_button("shot-new", t("New screenshot")).child(icon("camera", 13., BG)).on_click(|_, window, _| {
                // Get the hub out of the picture first.
                window.minimize_window();
                kinora_shot::request(Mode::Shot, 350);
            }))
            .child(button("shot-delay", t("In 3 seconds")).on_click(|_, window, _| {
                window.minimize_window();
                kinora_shot::request(Mode::Shot, 3000);
            }))
            .child(button("shot-picker", t("Pick a colour")).child(icon("shot-pipette", 13., FG)).on_click(|_, window, _| {
                window.minimize_window();
                kinora_shot::request(Mode::Picker, 350);
            }))
            .child(button("shot-ocr-file", t("Read text from an image…")).child(icon("shot-ocr", 13., FG)).on_click(|_, _, cx| pick_image_for_ocr(cx)))
            .child(button("shot-folder", t("Open screenshots folder")).child(icon("folder", 13., FG)).on_click(|_, _, _cx| {
                let dir = output::folder();
                let _ = std::fs::create_dir_all(&dir);
                { let _ = kinora_shell_core::util::reveal(&dir); };
            }));

        let keys_box = section(t("Shortcuts"))
            .child(label_row("shot-hk", tr("Take a screenshot"), if hk.is_empty() { tr("Off") } else { hk.clone() }, button("shot-hk-change", t("Change")).on_click(|_, _, _| services::open_settings(kinora_shot::PAGE))))
            .child(label_row("shot-pk", tr("Pick a colour from the screen"), if pk.is_empty() { tr("Off") } else { pk.clone() }, button("shot-pk-change", t("Change")).on_click(|_, _, _| services::open_settings(kinora_shot::PAGE))))
            .child(muted(tr("While selecting: drag for an area, click a window, F for the whole screen, right-click or Esc to cancel. Win+Shift+S stays with the Windows Snipping Tool.")));

        let ar = self.ar_ocr.unwrap_or(true);
        let ocr_box = section(t("Text recognition (OCR)"))
            .child(muted(tr("Copy text from screenshots and images, in Arabic and English, with the recognizers built into Windows (offline).")))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(rgb(if ar { OK } else { REC }))
                    .when(rtl(), |d| d.text_right())
                    .child(if ar { t("Arabic recognition is installed.") } else { t("Arabic recognition is not installed.") }),
            )
            .when(!ar, |d| {
                d.child(muted(tr(ocr::ARABIC_HELP))).child(
                    hrow()
                        .gap(px(8.))
                        .child(button("shot-ar-cmd", t("Copy the PowerShell command")).on_click(cx.listener(|v, _, _, cx| {
                            copy_text(cx, ocr::ARABIC_INSTALL_CMD);
                            v.status = Some(tr("Copied"));
                            cx.notify();
                        })))
                        .child(button("shot-ar-settings", t("Open language settings")).on_click(|_, _, cx| cx.open_url("ms-settings:regionlanguage")))
                        .child(button("shot-ar-recheck", t("Check again")).on_click(cx.listener(|v, _, _, cx| {
                            v.ar_ocr = None;
                            cx.notify();
                        }))),
                )
            });

        let fmt_chips = hrow().gap(px(6.)).children(ColorFormat::ALL.iter().map(|f| {
            let f = *f;
            chip(SharedString::from(format!("shot-fmt-{}", f.label())), f.label(), fmt == f).on_click(cx.listener(move |_, _, _, cx| {
                settings::set_int(keys::PICKER_FORMAT, f.index());
                cx.notify();
            }))
        }));
        let swatches = hrow().flex_wrap().gap(px(8.)).children(history.iter().enumerate().map(|(i, c)| {
            let c = *c;
            hrow()
                .id(("shot-hist", i))
                .gap(px(6.))
                .px(px(6.))
                .py(px(4.))
                .rounded(px(8.))
                .bg(rgb(RAISE))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISE2)))
                .child(swatch(("shot-sw", i), c, 18.))
                .child(div().text_size(px(12.)).text_color(rgb(FG)).child(c.format(fmt)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    let s = c.format(ColorFormat::current());
                    copy_text(cx, &s);
                    v.status = Some(trf!("Copied %ls", s));
                    cx.notify();
                }))
        }));
        let picker_box = section(t("Colour picker"))
            .child(muted(tr("Pick any pixel on the screen with a magnifier; the colour is copied. Click a colour below to copy it again.")))
            .child(label_row("shot-fmt-row", tr("Copy colours as"), "", fmt_chips))
            .child(if history.is_empty() { muted(tr("Colours you pick appear here.")).into_any_element() } else { swatches.into_any_element() })
            .when(!history.is_empty(), |d| {
                d.child(hrow().child(button("shot-hist-clear", t("Clear colour history")).on_click(cx.listener(|_, _, _, cx| {
                    color::clear_history();
                    cx.notify();
                }))))
            });

        div()
            .id("shot-tool")
            .size_full()
            .overflow_y_scroll()
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .font_family(ui_font())
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(t("Screenshot")))
            .child(muted(tr("Freeze the screen, select an area, a window or a whole screen, then annotate, copy, save, pin it on top or read its text.")))
            .when_some(self.status.clone(), |d, s| d.child(div().px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).text_size(px(12.5)).text_color(rgb(FG)).child(v(s))))
            .child(actions)
            .child(keys_box)
            .child(picker_box)
            .child(ocr_box)
            .child(
                section(t("Saving"))
                    .child(label_row("shot-folder-row", tr("Save folder"), output::folder().display().to_string(), button("shot-settings", t("Settings")).on_click(|_, _, _| services::open_settings(kinora_shot::PAGE)))),
            )
    }
}

// ================================================================================================
// Selection overlay
// ================================================================================================
//
// One borderless top-most window per monitor, each painting that monitor's frozen pixels with a
// dim layer; the selection (area / window / screen) is shared in virtual-screen physical pixels so
// it can span monitors with different scaling.
//
// Placement: GPUI 0.2.2 creates a window on the primary monitor, converts the requested bounds
// with the *primary's* DPI and lets `WM_DPICHANGED` rescale it afterwards, and a non-fullscreen
// popup keeps invisible frame insets. So on a second monitor with another scale the overlay
// landed shifted / resized (part of the live desktop visible, part of the window off-screen).
// Now every overlay is a GPUI fullscreen window (no frame) and is then forced onto its monitor's
// exact physical rectangle, top-most, repeatedly until it sticks (`kinora_shot::place`).

/// One overlay window.
struct OverlayWin {
    handle: AnyWindowHandle,
    view: WeakEntity<Overlay>,
    hwnd: isize,
    rect: PxRect,
}

/// The open overlay session.
struct Session {
    id: u64,
    frozen: Arc<Frozen>,
    sel: Selection,
    wins: Vec<OverlayWin>,
}

#[derive(Default)]
struct Overlays {
    session: Option<Session>,
    next_id: u64,
}
impl Global for Overlays {}

fn session(cx: &App) -> Option<&Session> {
    cx.try_global::<Overlays>().and_then(|o| o.session.as_ref())
}

fn session_is(cx: &App, id: u64) -> bool {
    session(cx).is_some_and(|s| s.id == id)
}

fn overlay_open(cx: &App) -> bool {
    session(cx).is_some_and(|s| s.wins.iter().any(|w| w.view.upgrade().is_some()))
}

/// Change the shared selection, then redraw the overlays. `me`: the view whose listener is
/// running (it is leased; the caller notifies it through its own context).
fn change_sel<R>(cx: &mut App, me: Option<EntityId>, f: impl FnOnce(&mut Selection, &Frozen) -> R) -> Option<R> {
    if !cx.has_global::<Overlays>() {
        return None;
    }
    let s = cx.global_mut::<Overlays>().session.as_mut()?;
    let frozen = s.frozen.clone();
    let r = f(&mut s.sel, &frozen);
    let views: Vec<WeakEntity<Overlay>> = s.wins.iter().map(|w| w.view.clone()).collect();
    for v in views {
        if Some(v.entity_id()) != me {
            let _ = v.update(cx, |_, cx| cx.notify());
        }
    }
    Some(r)
}

/// Close every overlay window: hidden at once (DWM transitions are off, so no ghost frame and
/// nothing left over the editor), destroyed right after.
fn close_overlays(cx: &mut App) {
    let s = if cx.has_global::<Overlays>() { cx.global_mut::<Overlays>().session.take() } else { None };
    kinora_shot::overlay_closed();
    let Some(s) = s else { return };
    for w in &s.wins {
        place::hide(w.hwnd);
    }
    let handles: Vec<AnyWindowHandle> = s.wins.iter().map(|w| w.handle).collect();
    cx.defer(move |cx| {
        for h in handles {
            let _ = h.update(cx, |_, w, _| w.remove_window());
        }
    });
}

/// GPUI display showing a physical monitor rectangle (GPUI reports each display in logical
/// units at its own scale).
fn display_for(rect: PxRect, scale: f32, cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
    cx.displays().into_iter().find(|g| {
        let b = g.bounds();
        matches_logical(rect, scale, (f32::from(b.origin.x), f32::from(b.origin.y)), (f32::from(b.size.width), f32::from(b.size.height)))
    })
}

/// The hotkey's frozen screen is ready: show the overlay on every monitor.
pub fn open_overlay(cx: &mut App) {
    if overlay_open(cx) {
        return;
    }
    // A session whose windows were closed from outside must not block the next capture.
    if cx.has_global::<Overlays>() {
        cx.global_mut::<Overlays>().session = None;
    }
    let Some(frozen) = kinora_shot::take_pending() else {
        kinora_shot::overlay_closed();
        return;
    };
    let frozen = Arc::new(frozen);
    let mut wins = Vec::new();
    for (i, m) in frozen.monitors.iter().enumerate() {
        let Some(image) = to_render(&m.img) else { continue };
        let g = display_for(m.rect, m.scale, cx);
        // In the display's own logical units; the exact physical rectangle is enforced below.
        let bounds = g.as_ref().map(|g| g.bounds()).unwrap_or_else(|| {
            let ((x, y), (w, h)) = (m.logical_origin(), m.logical_size());
            Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
        });
        let f2 = frozen.clone();
        let r = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Fullscreen(bounds)),
                titlebar: None,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id: g.as_ref().map(|g| g.id()),
                window_background: WindowBackgroundAppearance::Opaque,
                app_id: Some("kinora".into()),
                ..Default::default()
            },
            move |window, cx| {
                let hwnd = native_handle(window).unwrap_or(0);
                no_dwm_transitions(hwnd);
                bare_popup(hwnd);
                kinora_capture::set_window_topmost(hwnd);
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus);
                    Overlay { frozen: f2, mon: i, image, focus, hwnd }
                })
            },
        );
        match r {
            Ok(h) => {
                if let Ok((view, hwnd)) = h.update(cx, |o, _, cx| (cx.weak_entity(), o.hwnd)) {
                    wins.push(OverlayWin { handle: h.into(), view, hwnd, rect: m.rect });
                }
            }
            Err(e) => log::error!("screenshot overlay: {e:#}"),
        }
    }
    if wins.is_empty() {
        kinora_shot::overlay_closed();
        notify(tr("Could not show the screenshot overlay."));
        return;
    }
    let focus_mon = frozen.cursor_monitor();
    let focus_win = wins.iter().position(|w| w.rect == frozen.monitors[focus_mon].rect).unwrap_or(0);
    let focus = (wins[focus_win].handle, wins[focus_win].view.clone(), wins[focus_win].hwnd);
    let places: Vec<(isize, PxRect)> = wins.iter().map(|w| (w.hwnd, w.rect)).collect();
    let sel = Selection { cursor: Some(frozen.cursor), ..Default::default() };
    if !cx.has_global::<Overlays>() {
        cx.set_global(Overlays::default());
    }
    let o = cx.global_mut::<Overlays>();
    o.next_id += 1;
    let id = o.next_id;
    o.session = Some(Session { id, frozen, sel, wins });

    cx.spawn(async move |cx| {
        // Exact monitor rectangles. Moving onto a monitor with another DPI makes GPUI rescale
        // the window once, so repeat until every window is where it belongs.
        for pass in 0..8 {
            let mut ok = true;
            for (h, r) in &places {
                ok &= place::place(*h, *r);
            }
            if ok && pass > 0 {
                break;
            }
            cx.background_executor().timer(Duration::from_millis(20)).await;
        }
        place::activate(focus.2);
        let _ = focus.0.update(cx, |_, window, cx| {
            if let Some(v) = focus.1.upgrade() {
                window.focus(&v.read(cx).focus);
            }
        });
        // Esc cancels even when Windows refused us the keyboard focus (only while open).
        let hwnds: Vec<isize> = places.iter().map(|p| p.0).collect();
        loop {
            cx.background_executor().timer(Duration::from_millis(40)).await;
            if !cx.update(|cx| session_is(cx, id)).unwrap_or(false) {
                break;
            }
            if place::esc_down() && !place::is_foreground(&hwnds) {
                let _ = cx.update(|cx| {
                    if session_is(cx, id) {
                        close_overlays(cx);
                    }
                });
                break;
            }
        }
    })
    .detach();
}

struct Overlay {
    frozen: Arc<Frozen>,
    mon: usize,
    image: Arc<RenderImage>,
    focus: FocusHandle,
    hwnd: isize,
}

fn win_size(window: &Window) -> (f32, f32) {
    let s = window.bounds().size;
    (f32::from(s.width), f32::from(s.height))
}

impl Overlay {
    fn monitor(&self) -> &kinora_shot::capture::Monitor {
        &self.frozen.monitors[self.mon]
    }

    /// Window position → virtual-screen physical pixel (also outside the window while dragging).
    fn to_global(&self, p: Point<Pixels>, window: &Window) -> (i32, i32) {
        self.monitor().logical_to_global(win_size(window), (f32::from(p.x), f32::from(p.y)))
    }

    fn picker(&self) -> bool {
        self.frozen.mode == Mode::Picker
    }

    fn finish(&mut self, r: PxRect, cx: &mut Context<Self>) {
        let img = self.frozen.crop(r);
        // The editor opens on the monitor holding the selection's centre.
        let (mx, my) = (r.x + r.w as i32 / 2, r.y + r.h as i32 / 2);
        let at = self.frozen.monitor_at(mx, my).map(|i| (self.frozen.monitors[i].rect, self.frozen.monitors[i].scale));
        close_overlays(cx);
        if img.is_empty() {
            return;
        }
        cx.defer(move |cx| after_capture(cx, img, at));
    }

    fn pick(&mut self, g: (i32, i32), cx: &mut Context<Self>) {
        let c = Rgb::from_u32(self.frozen.rgb_at(g.0, g.1));
        let text = c.format(ColorFormat::current());
        copy_text(cx, &text);
        color::remember(c);
        close_overlays(cx);
        services::notify(&tr("Colour picker"), &trf!("Copied %ls", text));
    }

    fn pressed(&mut self, p: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let g = self.to_global(p, window);
        let me = cx.entity_id();
        change_sel(cx, Some(me), |sel, _| sel.press(g));
        cx.notify();
    }

    fn moved(&mut self, p: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let g = self.to_global(p, window);
        let me = cx.entity_id();
        let changed = change_sel(cx, Some(me), |sel, _| {
            let changed = sel.cursor != Some(g);
            sel.move_to(g);
            changed
        });
        if changed == Some(true) {
            cx.notify();
        }
    }

    fn released(&mut self, p: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !session(cx).is_some_and(|s| s.sel.pressed()) {
            return;
        }
        let g = self.to_global(p, window);
        let me = cx.entity_id();
        if self.picker() {
            change_sel(cx, Some(me), |sel, f| sel.release(g, f));
            self.pick(g, cx);
            return;
        }
        match change_sel(cx, Some(me), |sel, f| sel.release(g, f)).flatten() {
            Some(r) => self.finish(r, cx),
            None => cx.notify(),
        }
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let me = cx.entity_id();
        match ev.keystroke.key.as_str() {
            "escape" => close_overlays(cx),
            // The whole monitor under the mouse (whichever overlay has the keyboard).
            "f" if !self.picker() => {
                let g = place::cursor();
                if let Some(Some(r)) = change_sel(cx, Some(me), |sel, f| {
                    sel.move_to(g);
                    sel.screen_rect(f)
                }) {
                    self.finish(r, cx);
                }
            }
            "enter" => {
                let g = place::cursor();
                if self.picker() {
                    self.pick(g, cx);
                } else if let Some(Some(r)) = change_sel(cx, Some(me), |sel, f| {
                    sel.move_to(g);
                    sel.target(f)
                }) {
                    self.finish(r, cx);
                }
            }
            k @ ("w" | "r" | "s") => {
                let m = match k {
                    "w" => SelMode::Window,
                    "s" => SelMode::Screen,
                    _ => SelMode::Region,
                };
                set_mode(m, Some(me), cx);
                cx.notify();
            }
            _ => {}
        }
    }
}

/// Switch area / window / screen (`me`: the overlay whose listener is running, if any).
fn set_mode(m: SelMode, me: Option<EntityId>, cx: &mut App) {
    change_sel(cx, me, |sel, _| sel.mode = m);
}

/// After a selection: editor (on the capture's monitor), copy, or save + copy (`shot.after`).
fn after_capture(cx: &mut App, img: ShotImage, at: Option<(PxRect, f32)>) {
    match settings::get_int(keys::AFTER, 0) {
        1 | 2 => {
            let save = settings::get_int(keys::AFTER, 0) == 2;
            cx.background_executor()
                .spawn(async move {
                    let copied = output::copy_image(&img);
                    let saved = if save { Some(output::save(&img)) } else { None };
                    match (copied, saved) {
                        (_, Some(Ok(p))) => notify(trf!("Saved and copied: %ls", p.display())),
                        (Ok(()), None) => notify(tr("Screenshot copied")),
                        (Err(e), None) | (_, Some(Err(e))) => notify(tr(&e)),
                    }
                })
                .detach();
        }
        _ => open_editor_at(cx, img, None, false, at),
    }
}

/// Magnifier: `n × n` frozen pixels around the virtual-screen point (x, y) (across monitors),
/// each drawn as a `cell`-sized square.
fn magnifier(f: &Frozen, x: i32, y: i32) -> impl IntoElement {
    const N: i32 = 11;
    const CELL: f32 = 10.0;
    let mut cells: Vec<(f32, f32, u32)> = Vec::with_capacity((N * N) as usize);
    for j in 0..N {
        for i in 0..N {
            cells.push((i as f32 * CELL, j as f32 * CELL, f.rgb_at(x + i - N / 2, y + j - N / 2)));
        }
    }
    let side = N as f32 * CELL;
    canvas(
        |_, _, _| {},
        move |b, _, window, _| {
            for (cx_, cy_, c) in &cells {
                window.paint_quad(fill(Bounds::new(point(b.origin.x + px(*cx_), b.origin.y + px(*cy_)), size(px(CELL), px(CELL))), rgb(*c)));
            }
            let mid = (N / 2) as f32 * CELL;
            window.paint_quad(quad(
                Bounds::new(point(b.origin.x + px(mid - 1.), b.origin.y + px(mid - 1.)), size(px(CELL + 2.), px(CELL + 2.))),
                px(0.),
                transparent_black(),
                px(1.5),
                rgb(0xffffff),
                BorderStyle::Solid,
            ));
        },
    )
    .size(px(side))
}

/// Dim over the frozen picture (~45 %).
const DIM: u32 = 0x0a0a0e73;

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let win = win_size(window);
        let picker = self.picker();
        let sel = session(cx).map(|s| s.sel.clone()).unwrap_or_default();
        let mode = sel.mode;
        let m = self.monitor();
        let target = if picker { None } else { sel.target(&self.frozen) };
        // This monitor's part of the selection, in window units.
        let local = target.and_then(|r| m.global_to_logical(win, r));
        let cursor_here = sel.cursor.filter(|&(x, y)| m.rect.contains(x, y));

        // The frozen picture + dim, painted directly; window-wide mouse listeners so a drag keeps
        // following the mouse onto the next monitor (the window holds the mouse capture).
        let image = self.image.clone();
        let weak = cx.weak_entity();
        let scene = canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let _ = window.paint_image(b, Corners::default(), image, 0, false);
                if !picker {
                    let dim = rgba(DIM);
                    let (bx, by) = (f32::from(b.origin.x), f32::from(b.origin.y));
                    let (bw, bh) = (f32::from(b.size.width), f32::from(b.size.height));
                    let mut q = |x: f32, y: f32, w: f32, h: f32| {
                        if w > 0.0 && h > 0.0 {
                            window.paint_quad(fill(Bounds::new(point(px(bx + x), px(by + y)), size(px(w), px(h))), dim));
                        }
                    };
                    match local {
                        Some((x, y, w, h)) => {
                            q(0.0, 0.0, bw, y);
                            q(0.0, y + h, bw, bh - y - h);
                            q(0.0, y, x, h);
                            q(x + w, y, bw - x - w, h);
                            window.paint_quad(quad(
                                Bounds::new(point(px(bx + x - 1.0), px(by + y - 1.0)), size(px(w + 2.0), px(h + 2.0))),
                                px(0.),
                                transparent_black(),
                                px(2.),
                                rgb(ZOOM),
                                BorderStyle::Solid,
                            ));
                        }
                        None => q(0.0, 0.0, bw, bh),
                    }
                }
                window.on_mouse_event({
                    let v = weak.clone();
                    move |e: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            let _ = v.update(cx, |s, cx| s.moved(e.position, window, cx));
                        }
                    }
                });
                window.on_mouse_event({
                    let v = weak.clone();
                    move |e: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                            let _ = v.update(cx, |s, cx| s.released(e.position, window, cx));
                        }
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let mut root = div()
            .id("shot-overlay")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .bg(rgb(0x000000))
            .font_family(ui_font())
            .cursor(CursorStyle::Crosshair)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_down(MouseButton::Left, cx.listener(|s, e: &MouseDownEvent, window, cx| s.pressed(e.position, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|_, _, _, cx| close_overlays(cx)))
            .child(scene);

        // Size label, on the monitor holding the selection's top-left corner.
        if let (Some(r), Some((x, y, _, _))) = (target, local) {
            let here = match self.frozen.monitor_at(r.x, r.y) {
                Some(i) => i == self.mon,
                None => true,
            };
            if here {
                root = root.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(if y > 34.0 { y - 28.0 } else { y + 6.0 }))
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(rgba(0x141419ee))
                        .text_size(px(12.))
                        .text_color(rgb(FG))
                        .child(format!("{} × {}", r.w, r.h)),
                );
            }
        }

        // Toolbar
        let mode_chip = |id: &'static str, md: SelMode, text: &str| {
            chip(id, t(text), mode == md).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(move |_, _, cx| set_mode(md, None, cx))
        };
        let hint = if picker { t("Click a pixel to copy its colour · Esc to cancel") } else { t("Drag an area or click a window · F: whole screen · Esc: cancel") };
        let bar = hrow()
            .id("shot-bar")
            .gap(px(6.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(12.))
            .bg(rgba(0x141419f0))
            .border_1()
            .border_color(rgb(LINE))
            .cursor(CursorStyle::Arrow)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(!picker, |d| d.child(mode_chip("shot-m-region", SelMode::Region, "Area")).child(mode_chip("shot-m-window", SelMode::Window, "Window")).child(mode_chip("shot-m-screen", SelMode::Screen, "Full screen")))
            .child(div().px(px(6.)).text_size(px(12.)).text_color(rgb(MUTED)).child(hint))
            .child(icon_button("shot-cancel", "x", 13.).on_click(|_, _, cx| close_overlays(cx)));
        root = root.child(div().absolute().top(px(18.)).left_0().w_full().flex().justify_center().child(bar));

        // Magnifier + pixel readout, only on the monitor under the mouse.
        let magnify = picker || settings::get_bool(keys::MAGNIFIER, true);
        if let (true, Some((gx, gy))) = (magnify, cursor_here) {
            let col = Rgb::from_u32(self.frozen.rgb_at(gx, gy));
            let (kx, ky) = (win.0 / m.rect.w.max(1) as f32, win.1 / m.rect.h.max(1) as f32);
            let (cxl, cyl) = ((gx - m.rect.x) as f32 * kx, (gy - m.rect.y) as f32 * ky);
            let side = 110.0;
            let left = if cxl + 24.0 + side + 10.0 > win.0 { cxl - 24.0 - side } else { cxl + 24.0 };
            let top = if cyl + 24.0 + side + 40.0 > win.1 { cyl - 24.0 - side - 34.0 } else { cyl + 24.0 };
            root = root.child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .flex()
                    .flex_col()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_2()
                    .border_color(rgb(0xffffff))
                    .bg(rgb(BG))
                    .child(magnifier(&self.frozen, gx, gy))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(6.))
                            .py(px(4.))
                            .child(div().size(px(12.)).rounded(px(3.)).bg(rgb(col.to_u32())).border_1().border_color(rgb(LINE)))
                            .child(div().text_size(px(11.)).text_color(rgb(FG)).child(col.hex()))
                            .child(div().text_size(px(10.)).text_color(rgb(MUTED)).child(format!("{gx}, {gy}"))),
                    ),
            );
        }
        root
    }
}

// ================================================================================================
// Editor
// ================================================================================================

const COLORS: [u32; 8] = [0xff3b30, 0xff9500, 0xffcc00, 0x34c759, 0x0a84ff, 0x8b6cff, 0xffffff, 0x111111];
const STROKES: [f32; 3] = [3.0, 5.0, 9.0];
const TEXT_SIZES: [f32; 3] = [20.0, 30.0, 46.0];

fn tool_icon(tool: Tool) -> &'static str {
    match tool {
        Tool::Select => "cursor",
        Tool::Arrow => "shot-arrow",
        Tool::Rect => "shot-rect",
        Tool::Highlight => "shot-highlight",
        Tool::Pen => "shot-pen",
        Tool::Text => "shot-text",
        Tool::Blur => "shot-blur",
        Tool::Pixelate => "shot-pixelate",
        Tool::Crop => "shot-crop",
    }
}

struct Drag {
    tool: Tool,
    a: P,
    b: P,
    pts: Vec<P>,
}

struct OcrState {
    running: bool,
    result: Option<OcrOutcome>,
    ai: Option<kinora_pdf::ai::AiJob>,
}

pub struct ShotEditor {
    doc: Doc,
    composite: Option<Arc<RenderImage>>,
    stale: Vec<Arc<RenderImage>>,
    tool: Tool,
    color: u32,
    hl_color: u32,
    size: usize,
    drag: Option<Drag>,
    text_at: Option<P>,
    text_box: Entity<TextBox>,
    canvas: Rc<Cell<Option<Bounds<Pixels>>>>,
    ocr: Option<OcrState>,
    status: Option<(String, Option<PathBuf>)>,
    title: String,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

/// Open `img` in a new editor window (`ocr_now`: run text recognition right away).
pub fn open_editor(cx: &mut App, img: ShotImage, title: Option<String>, ocr_now: bool) {
    open_editor_at(cx, img, title, ocr_now, None);
}

/// [`open_editor`] centred on a monitor (`at`: its physical rectangle and scale; None = primary).
fn open_editor_at(cx: &mut App, img: ShotImage, title: Option<String>, ocr_now: bool, at: Option<(PxRect, f32)>) {
    let display = at.and_then(|(r, s)| display_for(r, s, cx)).or_else(|| cx.primary_display());
    let (dw, dh) = display.as_ref().map(|d| (f32::from(d.bounds().size.width), f32::from(d.bounds().size.height))).unwrap_or((1600., 900.));
    // The image at about its real size, inside 90 % of the screen.
    let want_w = (img.w as f32 / 1.25 + 40.0).max(780.0) + if ocr_now { 340.0 } else { 0.0 };
    let want_h = (img.h as f32 / 1.25 + 130.0).max(540.0);
    let sz = size(px(want_w.min(dw * 0.9)), px(want_h.min(dh * 0.9)));
    let display_id = display.as_ref().map(|d| d.id());
    let bounds = Bounds::centered(display_id, sz, cx);
    let title = title.unwrap_or_else(|| tr("Screenshot"));
    let t2 = title.clone();
    let r = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: true, traffic_light_position: None }),
            window_min_size: Some(size(px(640.), px(420.))),
            display_id,
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        move |window, cx| cx.new(|cx| ShotEditor::new(img, t2, window, cx)),
    );
    match r {
        Ok(h) => {
            let hwnd = h
                .update(cx, |e, window, cx| {
                    window.activate_window();
                    if ocr_now {
                        e.run_ocr(cx);
                    }
                    native_handle(window).unwrap_or(0)
                })
                .unwrap_or(0);
            // GPUI sizes a new window with the primary monitor's DPI; on a monitor with another
            // scale it lands off-centre (or half off-screen). Centre it on the capture's monitor.
            if let Some((r, _)) = at {
                let work = place::work_area(r);
                cx.spawn(async move |cx| {
                    for _ in 0..4 {
                        cx.background_executor().timer(Duration::from_millis(30)).await;
                        if place::center_in(hwnd, work) {
                            break;
                        }
                    }
                })
                .detach();
            }
        }
        Err(e) => log::error!("screenshot editor: {e:#}"),
    }
}

/// Fit an image of `iw × ih` physical pixels in `b` (never enlarged past its real size).
fn fit(b: Bounds<Pixels>, iw: u32, ih: u32, sf: f32) -> Bounds<Pixels> {
    let pad = 16.0;
    let bw = (f32::from(b.size.width) - 2.0 * pad).max(10.0);
    let bh = (f32::from(b.size.height) - 2.0 * pad).max(10.0);
    let (nw, nh) = (iw.max(1) as f32 / sf.max(0.5), ih.max(1) as f32 / sf.max(0.5));
    let k = (bw / nw).min(bh / nh).min(1.0);
    let (w, h) = (nw * k, nh * k);
    let x = f32::from(b.origin.x) + (f32::from(b.size.width) - w) / 2.0;
    let y = f32::from(b.origin.y) + (f32::from(b.size.height) - h) / 2.0;
    Bounds::new(point(px(x), px(y)), size(px(w), px(h)))
}

impl ShotEditor {
    fn new(img: ShotImage, title: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let text_box = cx.new(|cx| TextBox::new("Type, then Enter", false, false, window, cx));
        let subs = vec![cx.subscribe_in(&text_box, window, |e: &mut ShotEditor, _, ev: &BoxEvent, window, cx| match ev {
            BoxEvent::Submit => e.commit_text(window, cx),
            BoxEvent::Blur => {
                if !e.text_box.read(cx).text().trim().is_empty() {
                    e.commit_text(window, cx);
                }
            }
            BoxEvent::Cancel => {
                e.text_at = None;
                window.focus(&e.focus);
                cx.notify();
            }
            BoxEvent::Changed => {}
        })];
        let color = settings::get_int(keys::PEN_COLOR, COLORS[0] as i32) as u32 & 0xffffff;
        let mut e = ShotEditor {
            doc: Doc::new(img),
            composite: None,
            stale: vec![],
            tool: Tool::Arrow,
            color,
            hl_color: 0xffcc00,
            size: settings::get_int(keys::PEN_SIZE, 1).clamp(0, 2) as usize,
            drag: None,
            text_at: None,
            text_box,
            canvas: Rc::new(Cell::new(None)),
            ocr: None,
            status: None,
            title,
            focus,
            _subs: subs,
        };
        e.refresh();
        e
    }

    /// Re-render the composite after a change.
    fn refresh(&mut self) {
        let img = self.doc.render();
        if let Some(old) = self.composite.take() {
            self.stale.push(old);
        }
        self.composite = to_render(&img);
    }

    fn stroke(&self) -> f32 {
        STROKES[self.size]
    }

    fn current_color(&self) -> u32 {
        if self.tool == Tool::Highlight {
            self.hl_color
        } else {
            self.color
        }
    }

    /// Window position → base-image pixels.
    fn to_img(&self, p: Point<Pixels>, window: &Window) -> Option<P> {
        let b = self.canvas.get()?;
        let view = self.doc.view();
        let d = fit(b, view.w, view.h, window.scale_factor());
        let k = view.w as f32 / f32::from(d.size.width).max(1.0);
        Some((view.x as f32 + (f32::from(p.x) - f32::from(d.origin.x)) * k, view.y as f32 + (f32::from(p.y) - f32::from(d.origin.y)) * k))
    }

    fn set_status(&mut self, s: String, path: Option<PathBuf>) {
        self.status = Some((s, path));
    }

    fn edit_done(&mut self, cx: &mut Context<Self>) {
        self.refresh();
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        if self.doc.undo() {
            self.edit_done(cx);
        }
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        if self.doc.redo() {
            self.edit_done(cx);
        }
    }

    fn mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_at.is_some() {
            self.commit_text(window, cx);
        }
        let Some(p) = self.to_img(e.position, window) else { return };
        match self.tool {
            Tool::Select => {}
            Tool::Text => {
                self.text_at = Some(p);
                self.text_box.update(cx, |b, cx| b.set_text("", cx));
                let tb = self.text_box.clone();
                tb.read(cx).focus(window);
                cx.notify();
            }
            tool => {
                window.focus(&self.focus);
                self.drag = Some(Drag { tool, a: p, b: p, pts: vec![p] });
                cx.notify();
            }
        }
    }

    fn mouse_move(&mut self, e: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_none() {
            return;
        }
        let Some(p) = self.to_img(e.position, window) else { return };
        if let Some(d) = &mut self.drag {
            d.b = p;
            if d.tool == Tool::Pen {
                let last = *d.pts.last().unwrap_or(&p);
                if (last.0 - p.0).abs() + (last.1 - p.1).abs() >= 1.5 {
                    d.pts.push(p);
                }
            }
        }
        cx.notify();
    }

    fn mouse_up(&mut self, _e: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.drag.take() else { return };
        let color = self.current_color();
        let width = self.stroke();
        let changed = match d.tool {
            Tool::Arrow => self.doc.add(Shape::Arrow { a: d.a, b: d.b, color, width }),
            Tool::Rect => self.doc.add(Shape::Rect { a: d.a, b: d.b, color, width }),
            Tool::Highlight => self.doc.add(Shape::Highlight { a: d.a, b: d.b, color }),
            Tool::Pen => self.doc.add(Shape::Pen { pts: d.pts, color, width }),
            Tool::Blur => self.doc.add(Shape::Blur { r: PxRect::from_points(d.a, d.b) }),
            Tool::Pixelate => self.doc.add(Shape::Pixelate { r: PxRect::from_points(d.a, d.b) }),
            Tool::Crop => self.doc.crop_to(PxRect::from_points(d.a, d.b)),
            Tool::Select | Tool::Text => false,
        };
        if changed {
            self.edit_done(cx);
        } else {
            cx.notify();
        }
    }

    fn commit_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.text_at.take() else { return };
        let text = self.text_box.read(cx).text().to_owned();
        self.text_box.update(cx, |b, cx| b.set_text("", cx));
        window.focus(&self.focus);
        if text.trim().is_empty() {
            cx.notify();
            return;
        }
        let size = TEXT_SIZES[self.size];
        if let Some(stamp) = kinora_shot::text::render(&text, size, self.color) {
            let x = if kinora_shot::text::is_rtl(&text) { at.0 - stamp.w as f32 } else { at.0 };
            let y = at.1 - stamp.h as f32 / 2.0;
            if self.doc.add(Shape::Text { at: (x, y), stamp: Arc::new(stamp), text }) {
                self.edit_done(cx);
                return;
            }
        }
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.text_at.is_some() {
            return;
        }
        let k = &ev.keystroke;
        let ctrl = k.modifiers.control || k.modifiers.platform;
        match (ctrl, k.modifiers.shift, k.key.as_str()) {
            (true, false, "z") => self.undo(cx),
            (true, true, "z") | (true, _, "y") => self.redo(cx),
            (true, _, "c") => self.copy(cx),
            (true, false, "s") => self.save(cx),
            (true, true, "s") => self.save_as(cx),
            (_, _, "escape") => {
                self.drag = None;
                cx.notify();
            }
            (false, false, key) => {
                if let Some(t) = Tool::ALL.iter().find(|t| t.key() == key) {
                    self.tool = *t;
                    cx.notify();
                }
            }
            _ => {}
        }
        let _ = window;
    }

    // ---- actions ------------------------------------------------------------------------------

    fn copy(&mut self, cx: &mut Context<Self>) {
        let img = self.doc.render();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { output::copy_image(&img) }).await;
            let _ = this.update(cx, |e, cx| {
                match r {
                    Ok(()) => e.set_status(tr("Copied to the clipboard"), None),
                    Err(err) => e.set_status(tr(&err), None),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let img = self.doc.render();
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { output::save(&img) }).await;
            let _ = this.update(cx, |e, cx| {
                match r {
                    Ok(p) => e.set_status(trf!("Saved: %ls", p.display()), Some(p)),
                    Err(err) => e.set_status(trf!("Could not save: %ls", err), None),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_as(&mut self, cx: &mut Context<Self>) {
        let dir = output::folder();
        let _ = std::fs::create_dir_all(&dir);
        let rx = cx.prompt_for_new_path(&dir, Some(&output::suggested_name()));
        let img = self.doc.render();
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let p2 = path.clone();
            let r = cx.background_executor().spawn(async move { output::save_to(&img, &p2, output::Format::of_path(&p2)) }).await;
            let _ = this.update(cx, |e, cx| {
                match r {
                    Ok(()) => e.set_status(trf!("Saved: %ls", path.display()), Some(path)),
                    Err(err) => e.set_status(trf!("Could not save: %ls", err), None),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn pin(&mut self, cx: &mut Context<Self>) {
        let img = self.doc.render();
        open_pin(cx, img);
    }

    fn run_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.as_ref().is_some_and(|o| o.running) {
            return;
        }
        self.ocr = Some(OcrState { running: true, result: None, ai: None });
        cx.notify();
        let img = self.doc.render();
        let pref = LangPref::from_index(settings::get_int(keys::OCR_LANG, 0));
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { ocr::recognize(&img, pref) }).await;
            let _ = this.update(cx, |e, cx| {
                e.ocr = Some(OcrState { running: false, result: Some(r), ai: None });
                cx.notify();
            });
        })
        .detach();
    }

    fn translate(&mut self, cx: &mut Context<Self>) {
        let Some(text) = self.ocr.as_ref().and_then(|o| o.result.as_ref()).map(|r| r.text.clone()).filter(|t| !t.trim().is_empty()) else { return };
        let req = kinora_pdf::ai::Request {
            action: kinora_pdf::ai::Action::Translate,
            selection: text,
            question: String::new(),
            context: vec![],
            doc_title: tr("Screenshot"),
            answer_lang: kinora_pdf::answer_language().to_owned(),
        };
        // Provider / model chosen in Settings › AI (screenshot translation may override it).
        let job = kinora_ai::start(kinora_ai::Feature::Screenshot, req.prompt(), Arc::new(|| {}));
        if let Some(o) = &mut self.ocr {
            o.ai = Some(job.clone());
        }
        cx.notify();
        // Poll while the answer streams in (only while this window lives).
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let done = job.snapshot().done;
            if this.update(cx, |_, cx| cx.notify()).is_err() || done {
                break;
            }
        })
        .detach();
    }

    // ---- rendering ----------------------------------------------------------------------------

    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::titlebar::{self, TitleDrag};
        let view = self.doc.view();
        let title = hrow()
            .gap(px(10.))
            .flex_1()
            .min_w_0()
            .h_full()
            .px(px(14.))
            .title_drag()
            .child(img(logo()).size(px(20.)))
            .child(div().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(self.title.clone())))
            .child(div().flex_none().text_size(px(12.)).text_color(rgb(MUTED)).child(format!("{} × {}", view.w, view.h)));
        let win = hrow()
            .flex_none()
            .child(icon_button("se-wmin", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, w, _| w.minimize_window())))
            .child(icon_button("se-wmax", "area", 13.).window_control_area(WindowControlArea::Max).on_click(cx.listener(|_, _, w, _| titlebar::toggle_maximize(w))))
            .child(icon_button("se-wclose", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|_, _, w, _| w.remove_window())));
        hrow().h(px(42.)).flex_none().px(px(4.)).bg(rgb(PANEL)).child(title).child(win)
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let sep = || div().w(px(1.)).h(px(22.)).mx(px(4.)).bg(rgb(LINE));
        let tools = hrow().gap(px(2.)).children(Tool::ALL.iter().map(|tool| {
            let tool = *tool;
            let on = self.tool == tool;
            div()
                .id(SharedString::from(format!("se-tool-{}", tool.key())))
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .when(on, |d| d.bg(rgb(ZOOM)))
                .when(!on, |d| d.hover(|s| s.bg(rgb(RAISE2))))
                .child(icon(tool_icon(tool), 15., if on { 0xffffff } else { FG }))
                .tooltip(move |_, cx| {
                    let tip = format!("{} ({})", tr(tool.label()), tool.key().to_uppercase());
                    cx.new(|_| Tip(v(tip))).into()
                })
                .on_click(cx.listener(move |e, _, window, cx| {
                    e.commit_text(window, cx);
                    e.tool = tool;
                    cx.notify();
                }))
        }));
        let cur = self.current_color();
        let colors = hrow().gap(px(4.)).children(COLORS.iter().enumerate().map(|(i, c)| {
            let c = *c;
            div()
                .id(("se-color", i))
                .size(px(20.))
                .rounded_full()
                .bg(rgb(c))
                .border_2()
                .border_color(rgb(if c == cur { FG } else { LINE }))
                .cursor_pointer()
                .on_click(cx.listener(move |e, _, _, cx| {
                    if e.tool == Tool::Highlight {
                        e.hl_color = c;
                    } else {
                        e.color = c;
                        settings::set_int(keys::PEN_COLOR, c as i32);
                    }
                    cx.notify();
                }))
        }));
        let sizes = hrow().gap(px(2.)).children((0..3).map(|i| {
            let on = self.size == i;
            div()
                .id(("se-size", i))
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.))
                .cursor_pointer()
                .when(on, |d| d.bg(rgb(RAISE2)))
                .child(div().size(px(4. + i as f32 * 4.)).rounded_full().bg(rgb(FG)))
                .on_click(cx.listener(move |e, _, _, cx| {
                    e.size = i;
                    settings::set_int(keys::PEN_SIZE, i as i32);
                    cx.notify();
                }))
        }));
        let can_undo = self.doc.can_undo();
        let can_redo = self.doc.can_redo();
        let edits = hrow()
            .gap(px(2.))
            .child(icon_button("se-undo", "undo", 14.).when(!can_undo, |d| d.opacity(0.4)).on_click(cx.listener(|e, _, _, cx| e.undo(cx))))
            .child(icon_button("se-redo", "redo", 14.).when(!can_redo, |d| d.opacity(0.4)).on_click(cx.listener(|e, _, _, cx| e.redo(cx))))
            .when(self.doc.crop().is_some(), |d| d.child(button("se-uncrop", t("Show all")).on_click(cx.listener(|e, _, _, cx| {
                if e.doc.reset_crop() {
                    e.edit_done(cx);
                }
            }))))
            .when(self.doc.is_edited(), |d| d.child(button("se-clear", t("Clear")).on_click(cx.listener(|e, _, _, cx| {
                if e.doc.clear() {
                    e.edit_done(cx);
                }
            }))));
        let actions = hrow()
            .gap(px(6.))
            .child(button("se-ocr", t("Copy text (OCR)")).child(icon("shot-ocr", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.run_ocr(cx))))
            .child(button("se-pin", t("Pin")).child(icon("pin", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.pin(cx))))
            .child(button("se-saveas", t("Save as…")).on_click(cx.listener(|e, _, _, cx| e.save_as(cx))))
            .child(button("se-save", t("Save")).child(icon("export", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.save(cx))))
            .child(primary_button("se-copy", t("Copy")).child(icon("copy", 13., BG)).on_click(cx.listener(|e, _, _, cx| e.copy(cx))));
        hrow()
            .flex_wrap()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(tools)
            .child(sep())
            .child(colors)
            .child(sep())
            .child(sizes)
            .child(sep())
            .child(edits)
            .child(div().flex_1())
            .child(actions)
    }

    fn ocr_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let o = self.ocr.as_ref()?;
        let mut col = div()
            .id("se-ocr-panel")
            .w(px(330.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .border_l_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(t("Text in the image")))
                    .child(icon_button("se-ocr-close", "x", 12.).on_click(cx.listener(|e, _, _, cx| {
                        e.ocr = None;
                        cx.notify();
                    }))),
            );
        if o.running {
            return Some(col.child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(t("Reading the text…"))).into_any_element());
        }
        let Some(r) = &o.result else { return Some(col.into_any_element()) };
        if let Some(err) = &r.error {
            col = col.child(muted(tr(err)));
        }
        if r.arabic_missing {
            col = col.child(div().p(px(10.)).rounded(px(8.)).bg(rgb(RAISE)).flex().flex_col().gap(px(8.)).child(muted(tr(ocr::ARABIC_HELP))).child(hrow().gap(px(6.)).child(button("se-ar-cmd", t("Copy the PowerShell command")).on_click(|_, _, cx| copy_text(cx, ocr::ARABIC_INSTALL_CMD))).child(button("se-ar-settings", t("Open language settings")).on_click(|_, _, cx| cx.open_url("ms-settings:regionlanguage")))));
        }
        if r.error.is_none() {
            if r.text.trim().is_empty() {
                col = col.child(muted(tr("No text was found.")));
            } else {
                let text = r.text.clone();
                let has_key = kinora_pdf::cred::has_api_key();
                col = col
                    .child(div().p(px(10.)).rounded(px(8.)).bg(rgb(BG)).text_size(px(13.)).text_color(rgb(FG)).when(kinora_shot::text::is_rtl(&text), |d| d.text_right()).child(para_auto(text.clone())))
                    .child(
                        hrow()
                            .gap(px(6.))
                            .child(primary_button("se-ocr-copy", t("Copy text")).child(icon("copy", 13., BG)).on_click(cx.listener(move |e, _, _, cx| {
                                copy_text(cx, &text);
                                e.set_status(tr("Text copied"), None);
                                cx.notify();
                            })))
                            .when(has_key, |d| d.child(button("se-ocr-tr", t("Translate")).child(icon("sparkle", 13., FG)).on_click(cx.listener(|e, _, _, cx| e.translate(cx))))),
                    )
                    .when(!r.langs.is_empty(), |d| d.child(div().text_size(px(11.)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(tf!("Recognizers: %ls", r.langs.join(", ")))));
                if let Some(job) = &o.ai {
                    let s = job.snapshot();
                    let mut b = div().flex().flex_col().gap(px(6.)).p(px(10.)).rounded(px(8.)).bg(rgb(RAISE)).child(div().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(t("Translation (AI)")));
                    if let Some((e, detail)) = &s.error {
                        b = b.child(muted(format!("{} {}", tr(e), detail)));
                    } else if s.text.is_empty() {
                        b = b.child(muted(tr("Translating…")));
                    } else {
                        let tx = s.text.clone();
                        b = b.child(div().text_size(px(13.)).text_color(rgb(FG)).when(kinora_shot::text::is_rtl(&tx), |d| d.text_right()).child(para_auto(tx.clone()))).when(s.done, |d| {
                            d.child(hrow().child(button("se-tr-copy", t("Copy")).on_click(move |_, _, cx| copy_text(cx, &tx))))
                        });
                    }
                    col = col.child(b);
                }
            }
        }
        Some(col.into_any_element())
    }
}

impl Render for ShotEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        for old in self.stale.drain(..) {
            let _ = window.drop_image(old);
        }
        let view = self.doc.view();
        let composite = self.composite.clone();
        let cell = self.canvas.clone();
        // In-progress shape, in base-image pixels.
        let preview = self.drag.as_ref().map(|d| (d.tool, d.a, d.b, d.pts.clone()));
        let (color, width) = (self.current_color(), self.stroke());
        let image_area = canvas(
            move |b, _, _| cell.set(Some(b)),
            move |b, _, window, _| {
                let d = fit(b, view.w, view.h, window.scale_factor());
                window.paint_quad(fill(d, rgb(0x2a2a35)));
                if let Some(img) = composite {
                    let _ = window.paint_image(d, Corners::default(), img, 0, false);
                }
                window.paint_quad(quad(d, px(0.), transparent_black(), px(1.), rgb(LINE), BorderStyle::Solid));
                let Some((tool, a, bb, pts)) = preview else { return };
                let k = f32::from(d.size.width) / view.w.max(1) as f32;
                let sp = |p: P| point(d.origin.x + px((p.0 - view.x as f32) * k), d.origin.y + px((p.1 - view.y as f32) * k));
                let lw = (width * k).max(1.5);
                let hsla: Hsla = rgb(color).into();
                match tool {
                    Tool::Arrow => {
                        let (end, head) = arrow_geometry(a, bb, width);
                        let mut pb = PathBuilder::stroke(px(lw));
                        pb.move_to(sp(a));
                        pb.line_to(sp(end));
                        if let Ok(p) = pb.build() {
                            window.paint_path(p, hsla);
                        }
                        let mut pf = PathBuilder::fill();
                        pf.move_to(sp(head[0]));
                        pf.line_to(sp(head[1]));
                        pf.line_to(sp(head[2]));
                        pf.close();
                        if let Ok(p) = pf.build() {
                            window.paint_path(p, hsla);
                        }
                    }
                    Tool::Pen => {
                        if pts.len() >= 2 {
                            let mut pb = PathBuilder::stroke(px(lw));
                            pb.move_to(sp(pts[0]));
                            for q in &pts[1..] {
                                pb.line_to(sp(*q));
                            }
                            if let Ok(p) = pb.build() {
                                window.paint_path(p, hsla);
                            }
                        }
                    }
                    Tool::Rect => {
                        let r = Bounds::from_corners(sp((a.0.min(bb.0), a.1.min(bb.1))), sp((a.0.max(bb.0), a.1.max(bb.1))));
                        window.paint_quad(quad(r, px(0.), transparent_black(), px(lw), hsla, BorderStyle::Solid));
                    }
                    Tool::Highlight => {
                        let r = Bounds::from_corners(sp((a.0.min(bb.0), a.1.min(bb.1))), sp((a.0.max(bb.0), a.1.max(bb.1))));
                        window.paint_quad(fill(r, hsla.opacity(0.4)));
                    }
                    Tool::Blur | Tool::Pixelate | Tool::Crop => {
                        let r = Bounds::from_corners(sp((a.0.min(bb.0), a.1.min(bb.1))), sp((a.0.max(bb.0), a.1.max(bb.1))));
                        window.paint_quad(quad(r, px(0.), rgba(0xffffff22), px(1.5), rgb(0xffffff), BorderStyle::Dashed));
                    }
                    Tool::Select | Tool::Text => {}
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        // Floating text box for the Text tool.
        let text_box = self.text_at.and_then(|at| {
            let b = self.canvas.get()?;
            let d = fit(b, view.w, view.h, window.scale_factor());
            let k = f32::from(d.size.width) / view.w.max(1) as f32;
            let x = f32::from(d.origin.x) + (at.0 - view.x as f32) * k - f32::from(b.origin.x);
            let y = f32::from(d.origin.y) + (at.1 - view.y as f32) * k - f32::from(b.origin.y);
            Some(
                div()
                    .absolute()
                    .left(px(x.max(0.)))
                    .top(px((y - 18.).max(0.)))
                    .w(px(280.))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(6.))
                    .rounded(px(8.))
                    .bg(rgba(0x16161cee))
                    .border_1()
                    .border_color(rgb(ZOOM))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(self.text_box.clone())
                    .child(div().text_size(px(10.5)).text_color(rgb(MUTED)).child(t("Enter adds the text · Esc cancels"))),
            )
        });

        let cursor = match self.tool {
            Tool::Select => CursorStyle::Arrow,
            Tool::Text => CursorStyle::IBeam,
            _ => CursorStyle::Crosshair,
        };
        let area = div()
            .id("se-area")
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .bg(rgb(BG))
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::mouse_up))
            .child(image_area)
            .children(text_box);

        let status = self.status.clone().map(|(s, path)| {
            hrow()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .border_t_1()
                .border_color(rgb(LINE))
                .bg(rgb(PANEL))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(12.)).text_color(rgb(FG)).child(v_auto(s)))
                .when_some(path, |d, p| d.child(button("se-reveal", t("Show in folder")).on_click(move |_, _, _cx| { let _ = kinora_shell_core::util::reveal(&p); })))
        });

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .font_family(ui_font())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(self.titlebar(cx))
            .child(self.toolbar(cx))
            .child(hrow().flex_1().min_h_0().items_start().child(area).children(self.ocr_panel(cx)))
            .children(status)
    }
}

/// Hover tooltip.
struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().px(px(8.)).py(px(4.)).rounded(px(6.)).bg(rgb(RAISE2)).border_1().border_color(rgb(LINE)).text_size(px(11.5)).text_color(rgb(FG)).font_family(ui_font()).child(self.0.clone())
    }
}

// ================================================================================================
// Pinned image
// ================================================================================================

struct Pin {
    image: Arc<RenderImage>,
    source: ShotImage,
    focus: FocusHandle,
    hover: bool,
}

/// A small always-on-top window showing `img` (drag to move, double-click or Esc to close).
pub fn open_pin(cx: &mut App, img: ShotImage) {
    let Some(image) = to_render(&img) else { return };
    let (dw, dh) = cx.primary_display().map(|d| (f32::from(d.bounds().size.width), f32::from(d.bounds().size.height))).unwrap_or((1600., 900.));
    let (mut w, mut h) = (img.w as f32 / 1.25, img.h as f32 / 1.25);
    let k = (dw * 0.5 / w).min(dh * 0.5 / h).min(1.0);
    w = (w * k).max(80.);
    h = (h * k).max(60.);
    let bounds = Bounds::centered(None, size(px(w + 4.), px(h + 4.)), cx);
    let r = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: None,
            kind: WindowKind::PopUp,
            is_resizable: false,
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        move |window, cx| {
            if let Some(h) = native_handle(window) {
                no_dwm_transitions(h);
                kinora_capture::set_window_topmost(h);
            }
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus);
                Pin { image, source: img, focus, hover: false }
            })
        },
    );
    if let Err(e) = r {
        log::error!("pin: {e:#}");
    }
}

impl Render for Pin {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("pin")
            .size_full()
            .relative()
            .border_2()
            .border_color(rgb(ZOOM))
            .bg(rgb(BG))
            .track_focus(&self.focus)
            .on_hover(cx.listener(|p, h: &bool, _, cx| {
                p.hover = *h;
                cx.notify();
            }))
            .on_key_down(cx.listener(|p, ev: &KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                if k.key == "escape" {
                    window.remove_window();
                } else if (k.modifiers.control || k.modifiers.platform) && k.key == "c" {
                    let img = p.source.clone();
                    cx.background_executor().spawn(async move { output::copy_image(&img) }).detach();
                }
            }))
            .on_mouse_down(MouseButton::Left, |e, window, _| {
                if e.click_count >= 2 {
                    window.remove_window();
                } else {
                    crate::titlebar::begin_move(window);
                }
            })
            .child(img(ImageSource::Render(self.image.clone())).size_full())
            .when(self.hover, |d| {
                d.child(
                    hrow()
                        .absolute()
                        .top(px(6.))
                        .right(px(6.))
                        .gap(px(4.))
                        .p(px(3.))
                        .rounded(px(8.))
                        .bg(rgba(0x16161cdd))
                        .child(icon_button("pin-copy", "copy", 12.).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(cx.listener(|p, _, _, cx| {
                            let img = p.source.clone();
                            cx.background_executor().spawn(async move { output::copy_image(&img) }).detach();
                        })))
                        .child(icon_button("pin-close", "x", 12.).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).on_click(|_, window, _| window.remove_window())),
                )
            })
    }
}

// ================================================================================================
// Routing
// ================================================================================================

/// Load an image file and open it in the editor (`ocr`: read its text right away).
pub fn open_image_file(cx: &mut App, path: PathBuf, ocr: bool) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    cx.spawn(async move |cx| {
        let p2 = path.clone();
        let r = cx.background_executor().spawn(async move { output::load(&p2) }).await;
        let _ = cx.update(|cx| match r {
            Ok(img) => open_editor(cx, img, name, ocr),
            Err(e) => notify(trf!("Could not open %ls: %ls", path.display(), e)),
        });
    })
    .detach();
}

/// `ocr:<path|path…>` from the Explorer menu.
pub fn open_request(cx: &mut App, id: &str) {
    let Some((_, paths)) = kinora_explorer::actions::split_tool_id(id) else { return };
    for p in paths {
        let p = PathBuf::from(p);
        if output::is_image(&p) {
            open_image_file(cx, p, true);
        } else {
            notify(trf!("%ls is not an image Kinora can read.", p.display()));
        }
    }
}
