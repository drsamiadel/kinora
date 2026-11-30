//! Quick search: the centred search popup (`open_popup`, opened by the `search.hotkey` binding
//! through `services::open_tool("search-popup")`) and the tool view with its settings (sources,
//! search engine, favourite / hidden apps). Logic: `kinora_productivity::search`.
//!
//! Also holds small helpers shared with `clipboard.rs` (query editing, RTL rows, popup windows).

use super::{Group, ToolInfo};
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_productivity::popup;
use kinora_productivity::search::{self, files, fuzzy, icons, Hit, Kind, Section};
use crate::rtl_text::{self, t, tf, tpara, v};
use kinora_shell_core::{settings, tr};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "search", title: "Quick search", icon: "search", group: Group::Productivity };

// ---- shared helpers (also used by clipboard.rs) ----------------------------------------------------

/// Arabic UI → mirror horizontal layouts.
pub(super) fn rtl() -> bool {
    kinora_shell_core::i18n::rtl()
}

/// A horizontal flex row, mirrored in RTL.
pub(super) fn hrow() -> Div {
    let d = div().flex().items_center();
    if rtl() {
        d.flex_row_reverse()
    } else {
        d.flex_row()
    }
}

/// Right-align text in RTL.
pub(super) fn align<E: Styled>(e: E) -> E {
    if rtl() {
        e.text_right()
    } else {
        e
    }
}

/// Apply a key press to a one-line query on the app-wide editing model ([`text_edit`]): typing
/// (incl. Arabic, Space), selection (Shift+arrows, Ctrl+A), Backspace / Delete (Ctrl = word),
/// Ctrl+C / X / V. Navigation keys the owner uses (Up / Down, Enter, Esc…) must be matched
/// before calling this.
pub(super) fn edit_query(q: &mut Buffer, ks: &Keystroke, cx: &mut App) -> KeyResult {
    match text_edit::apply_key(q, ks, false, true, cx) {
        // Enter / Esc belong to the owner.
        KeyResult::Submit | KeyResult::Cancel => KeyResult::Ignored,
        r => r,
    }
}

/// Does the text start with right-to-left script?
pub(super) fn text_rtl(s: &str) -> bool {
    rtl_text::starts_rtl(s)
}

/// The look of a search field (the text is edited by the owner's key handler): the shared
/// search box — full width, placeholder hidden as soon as the field is focused.
pub(super) fn query_field(query: &Buffer, placeholder: &str, focused: bool) -> Div {
    text_edit::search_line(query, placeholder, focused)
}

/// Open a borderless popup window at a physical rectangle (`[x, y, w, h]`, from
/// `kinora_productivity::popup`), focused and top-most. `transparent`: the view draws its own
/// rounded panel ([`popup_panel`]) inside a see-through window.
pub(super) fn open_popup_window<V: 'static + Render>(
    cx: &mut App,
    rect: [i32; 4],
    scale: f32,
    transparent: bool,
    build: impl FnOnce(&mut Window, &mut Context<V>, isize) -> V,
) -> Option<WindowHandle<V>> {
    let s = scale.max(0.5);
    let origin = point(px(rect[0] as f32 / s), px(rect[1] as f32 / s));
    let sz = size(px(rect[2] as f32 / s), px(rect[3] as f32 / s));
    let center = point(origin.x + sz.width / 2., origin.y + sz.height / 2.);
    let display = cx.displays().into_iter().find(|d| d.bounds().contains(&center));
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, sz))),
                titlebar: None,
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                display_id: display.as_ref().map(|d| d.id()),
                window_background: if transparent { WindowBackgroundAppearance::Transparent } else { WindowBackgroundAppearance::Opaque },
                app_id: Some("kinora".into()),
                ..Default::default()
            },
            |window, cx| {
                let hwnd = native_handle(window).unwrap_or(0);
                // No DWM open/close animation: closing the popup mid-animation left a ghost shadow.
                no_dwm_transitions(hwnd);
                if transparent {
                    // Only our panel may show: no DWM border, corners, shadow or backdrop.
                    crate::theme::bare_popup(hwnd);
                }
                popup::register_popup(hwnd);
                cx.new(|cx| build(window, cx, hwnd))
            },
        )
        .ok()?;
    let h = handle.update(cx, |_, window, _| native_handle(window).unwrap_or(0)).unwrap_or(0);
    cx.defer(move |_| popup::show(h, rect));
    Some(handle)
}

/// A stable colour per app name for the letter badges.
pub(super) fn app_color(name: &str) -> u32 {
    const COLORS: [u32; 8] = [0x6c5ce7, 0x0984e3, 0x00a884, 0xe17055, 0xd63031, 0xe84393, 0x2d98da, 0x8854d0];
    let h = name.bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ b as u32);
    COLORS[(h as usize) % COLORS.len()]
}

fn first_letter(s: &str) -> String {
    s.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

// ---- popup chrome shared with clipboard.rs ---------------------------------------------------------

/// Transparent margin around a popup's panel inside its window (room for the drop shadow).
pub(super) const SHADOW_M: f32 = 28.;
/// Height of the key-hint footer.
pub(super) const FOOTER_H: f32 = 38.;

/// The rounded, bordered, shadowed card a popup draws inside its transparent window.
pub(super) fn popup_panel() -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .rounded(px(16.))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgba(0xffffff1c))
        .shadow(vec![
            BoxShadow { color: hsla(0., 0., 0., 0.5), offset: point(px(0.), px(10.)), blur_radius: px(26.), spread_radius: px(-4.) },
            BoxShadow { color: hsla(0., 0., 0., 0.3), offset: point(px(0.), px(2.)), blur_radius: px(6.), spread_radius: px(0.) },
        ])
        .overflow_hidden()
        .font_family(ui_font())
        .text_color(rgb(FG))
}

/// A keyboard key cap (`Enter`, `Esc`, `↑`…).
pub(super) fn keycap(k: &str) -> Div {
    div()
        .flex_none()
        .min_w(px(20.))
        .h(px(19.))
        .px(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .bg(rgb(RAISE2))
        .border_b_1()
        .border_color(rgb(0x3b3a48))
        .text_size(px(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(FG))
        .child(k.to_owned())
}

/// Key caps followed by what they do, e.g. `[Ctrl][Enter] Run as administrator`.
pub(super) fn key_hint(keys: &[&str], what: &str) -> Div {
    hrow()
        .flex_none()
        .gap(px(4.))
        .children(keys.iter().map(|k| keycap(k)))
        .child(div().px(px(2.)).whitespace_nowrap().text_size(px(11.)).text_color(rgb(MUTED)).child(t(what)))
}

/// The footer row of key hints at the bottom of a popup panel.
pub(super) fn hint_footer(hints: Vec<Div>) -> Div {
    hrow().flex_none().h(px(FOOTER_H)).px(px(14.)).gap(px(16.)).overflow_hidden().rounded_b(px(15.)).border_t_1().border_color(rgb(LINE)).bg(rgb(BG)).children(hints)
}

/// Open a popup window whose panel is `w_dip` × `h_dip`, placed by `place` (which gets the
/// size *including* the shadow margin), transparent around the panel.
pub(super) fn open_panel_popup<V: 'static + Render>(
    cx: &mut App,
    place: impl FnOnce(&popup::Anchor, f32, f32) -> [i32; 4],
    w_dip: f32,
    h_dip: f32,
    build: impl FnOnce(&mut Window, &mut Context<V>, isize) -> V,
) -> Option<WindowHandle<V>> {
    let a = popup::anchor();
    let rect = place(&a, w_dip + 2. * SHADOW_M, h_dip + 2. * SHADOW_M);
    open_popup_window(cx, rect, a.scale, true, build)
}

// ---- result icons ----------------------------------------------------------------------------------

thread_local! {
    /// Shell icons converted for GPUI, by icon key (`None` = the shell has none).
    static ICON_IMAGES: std::cell::RefCell<HashMap<String, Option<Arc<RenderImage>>>> = Default::default();
}

/// The real icon of an app / window / file / folder hit, once the background loader has it
/// (asks for it otherwise).
fn icon_image(key: &str) -> Option<Arc<RenderImage>> {
    if key.is_empty() {
        return None;
    }
    if let Some(v) = ICON_IMAGES.with(|m| m.borrow().get(key).cloned()) {
        return v;
    }
    let Some(loaded) = icons::get(key) else {
        icons::request(key);
        return None;
    };
    let img = loaded.and_then(|ic| {
        let buf = image::RgbaImage::from_raw(ic.width, ic.height, ic.bgra.clone())?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
    });
    ICON_IMAGES.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 2000 {
            m.clear();
        }
        m.insert(key.to_owned(), img.clone());
    });
    img
}

fn icon_key(h: &Hit) -> &str {
    match h.kind {
        Kind::App | Kind::Window => &h.icon_path,
        Kind::File | Kind::Folder if h.icon_path.is_empty() => &h.target,
        Kind::File | Kind::Folder => &h.icon_path,
        _ => "",
    }
}

// ---- the popup -------------------------------------------------------------------------------------

const PANEL_W: f32 = 720.;
const FIELD_H: f32 = 64.;
/// Result row incl. its 2 px gap.
const ROW_H: f32 = 50.;
const HEAD_H: f32 = 28.;
const LIST_PAD: f32 = 8.;
const LIST_MAX: f32 = 440.;
const EMPTY_H: f32 = 150.;
/// Height-animation time constant (s).
const ANIM_TAU: f32 = 0.05;

struct SearchPopupWindow(Option<WindowHandle<SearchPopup>>);
impl Global for SearchPopupWindow {}

/// Toggle the quick-search popup (main thread). The app calls this for
/// `services::open_tool("search-popup")`.
pub fn open_popup(cx: &mut App) {
    if let Some(h) = cx.try_global::<SearchPopupWindow>().and_then(|g| g.0) {
        cx.set_global(SearchPopupWindow(None));
        if h.update(cx, |_, window, _| window.remove_window()).is_ok() {
            return;
        }
    }
    search::refresh_apps();
    // Size the window for what the first frame shows, so it does not jump right after opening.
    let (results, heads) = SearchPopup::compute("");
    let h = SearchPopup::panel_height(&results, &heads);
    let handle = open_panel_popup(cx, popup::centered, PANEL_W, h, move |w, cx, hwnd| SearchPopup::new(w, cx, hwnd, results, heads, h));
    cx.set_global(SearchPopupWindow(handle));
}

pub struct SearchPopup {
    focus: FocusHandle,
    query: Buffer,
    results: Vec<Hit>,
    /// Section header shown above `results[i]` (first hit of each section).
    heads: Vec<Option<String>>,
    sel: usize,
    files_gen: u64,
    apps_seen: usize,
    icons_seen: u64,
    scroll: ScrollHandle,
    hwnd: isize,
    was_active: bool,
    /// Panel height drawn now (animated toward the target).
    anim_h: f32,
    /// Window content height (panel + shadow margins).
    win_h: f32,
    anim_at: Option<std::time::Instant>,
    _subs: Vec<Subscription>,
}

impl SearchPopup {
    fn new(window: &mut Window, cx: &mut Context<Self>, hwnd: isize, results: Vec<Hit>, heads: Vec<Option<String>>, h: f32) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let subs = vec![
            cx.observe_window_activation(window, |p: &mut SearchPopup, window, cx| {
                if window.is_window_active() {
                    p.was_active = true;
                    cx.notify(); // caret instead of the placeholder
                } else if p.was_active {
                    window.remove_window();
                }
            }),
            cx.on_release(|p: &mut SearchPopup, _| {
                popup::unregister_popup(p.hwnd);
                files::cancel();
            }),
        ];
        // Only runs while the popup exists: picks up file results, icons and the first app scan.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(50)).await;
            if this.update(cx, |p: &mut SearchPopup, cx| p.poll(cx)).is_err() {
                break;
            }
        })
        .detach();
        SearchPopup {
            focus,
            query: Buffer::default(),
            results,
            heads,
            sel: 0,
            files_gen: 0,
            apps_seen: search::apps().len(),
            icons_seen: icons::generation(),
            scroll: ScrollHandle::new(),
            hwnd,
            was_active: false,
            anim_h: h,
            win_h: h + 2. * SHADOW_M,
            anim_at: None,
            _subs: subs,
        }
    }

    /// Results for `query`, grouped into sections, with their headers.
    fn compute(query: &str) -> (Vec<Hit>, Vec<Option<String>>) {
        let mut r = search::search(query);
        search::group_by_section(&mut r, 0);
        let heads = Self::headers(&r, query.trim().is_empty());
        (r, heads)
    }

    fn headers(results: &[Hit], empty_query: bool) -> Vec<Option<String>> {
        let mut last = String::new();
        results
            .iter()
            .map(|h| {
                let t = if empty_query && h.kind == Kind::App {
                    if search::is_favorite(h) {
                        tr("Favourites")
                    } else {
                        tr("Recent")
                    }
                } else {
                    Section::of(h.kind).title()
                };
                (t != last).then(|| {
                    last = t.clone();
                    t
                })
            })
            .collect()
    }

    fn regroup(&mut self) {
        self.sel = search::group_by_section(&mut self.results, self.sel);
        self.heads = Self::headers(&self.results, self.query.text().trim().is_empty());
    }

    fn panel_height(results: &[Hit], heads: &[Option<String>]) -> f32 {
        let list = if results.is_empty() {
            EMPTY_H
        } else {
            let n_heads = heads.iter().filter(|h| h.is_some()).count();
            (results.len() as f32 * ROW_H + n_heads as f32 * HEAD_H + 2. * LIST_PAD).min(LIST_MAX)
        };
        FIELD_H + 1. + list + FOOTER_H + 2. // + panel border
    }

    fn requery(&mut self) {
        let (r, h) = Self::compute(self.query.text());
        self.results = r;
        self.heads = h;
        self.sel = 0;
        self.scroll.scroll_to_item(0);
        let q = fuzzy::normalise(self.query.text());
        self.files_gen = if settings::get_bool("search.files", true) && q.chars().count() >= 2 {
            files::request(&q)
        } else {
            files::cancel();
            0
        };
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        if self.files_gen != 0 {
            if let Some(found) = files::take(self.files_gen) {
                self.files_gen = 0;
                self.sel = search::merge_files(&mut self.results, found, self.sel);
                self.regroup();
                cx.notify();
            }
        }
        let n = search::apps().len();
        if n != self.apps_seen {
            self.apps_seen = n;
            let gen = self.files_gen;
            let (r, h) = Self::compute(self.query.text());
            self.results = r;
            self.heads = h;
            self.sel = 0;
            self.files_gen = gen;
            cx.notify();
        }
        let g = icons::generation();
        if g != self.icons_seen {
            self.icons_seen = g;
            cx.notify();
        }
    }

    /// Index of `results[i]`'s row among the list's children (headers are children too).
    fn child_index(&self, i: usize) -> usize {
        i + self.heads.iter().take(i + 1).filter(|h| h.is_some()).count()
    }

    fn select(&mut self, i: isize) {
        let n = self.results.len() as isize;
        if n == 0 {
            return;
        }
        self.sel = i.clamp(0, n - 1) as usize;
        // Reveal the section header too when landing on a section's first row.
        let c = self.child_index(self.sel);
        let first_in_section = self.heads.get(self.sel).is_some_and(Option::is_some);
        self.scroll.scroll_to_item(if first_in_section { c - 1 } else { c });
    }

    fn activate(&mut self, admin: bool, location: bool, window: &mut Window) {
        let Some(hit) = self.results.get(self.sel).cloned() else { return };
        window.remove_window();
        search::run(hit, admin, location);
    }

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let ks = &e.keystroke;
        let m = &ks.modifiers;
        let page = 8;
        match ks.key.as_str() {
            "escape" => {
                if self.query.text().is_empty() {
                    window.remove_window();
                } else {
                    self.query.set_text("");
                    self.requery();
                }
            }
            "up" => self.select(self.sel as isize - 1),
            "down" => self.select(self.sel as isize + 1),
            "pageup" => self.select(self.sel as isize - page),
            "pagedown" => self.select(self.sel as isize + page),
            "enter" => {
                cx.stop_propagation();
                self.activate(m.control, m.shift, window);
                return;
            }
            "c" if m.control && !m.alt => {
                if let Some(h) = self.results.get(self.sel).filter(|h| matches!(h.kind, Kind::Calc | Kind::Convert)) {
                    cx.write_to_clipboard(ClipboardItem::new_string(h.target.clone()));
                }
            }
            _ => match edit_query(&mut self.query, ks, cx) {
                KeyResult::Ignored => return,
                KeyResult::Changed => self.requery(),
                _ => {}
            },
        }
        cx.stop_propagation();
        cx.notify();
    }

    /// 34 px leading visual: the real icon, else a tinted glyph tile / letter badge.
    fn badge(h: &Hit) -> AnyElement {
        if let Some(im) = icon_image(icon_key(h)) {
            return div().size(px(34.)).flex_none().flex().items_center().justify_center().child(img(im).size(px(30.))).into_any_element();
        }
        let tile = |bg: u32, glyph: &str, fg: u32| {
            div().size(px(34.)).flex_none().rounded(px(9.)).bg(rgba(bg)).flex().items_center().justify_center().child(icon(glyph, 17., fg)).into_any_element()
        };
        match h.kind {
            Kind::App => div()
                .size(px(34.))
                .flex_none()
                .rounded(px(9.))
                .bg(rgb(app_color(&h.title)))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .child(v(first_letter(&h.title)))
                .into_any_element(),
            Kind::Window => tile(0x2d98da2e, "window", 0x6cb8f0),
            Kind::Setting => tile(0x8b6cff2e, "gear", 0xb4a2ff),
            Kind::File => tile(0xffffff14, "file", FG),
            Kind::Folder => tile(0xf5b9422e, "folder", 0xf5c76a),
            Kind::Calc | Kind::Convert => tile(0x34c38f2e, "calc", 0x5fd9a8),
            Kind::Web => tile(0x3d7bff2e, "globe", 0x7fa6ff),
        }
    }

    fn header(t: &str) -> Div {
        div()
            .h(px(HEAD_H))
            .flex_none()
            .flex()
            .items_end()
            .when(rtl(), |d| d.justify_end())
            .px(px(12.))
            .pb(px(6.))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(FAINT))
            .child(v(t.to_uppercase()))
    }

    fn row(&self, i: usize, h: &Hit, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = i == self.sel;
        let sub = search::subtitle(h);
        let title_rtl = rtl() || text_rtl(&h.title);
        let calc = matches!(h.kind, Kind::Calc | Kind::Convert);
        hrow()
            .id(("hit", i))
            .flex_none()
            .h(px(ROW_H - 2.))
            .mb(px(2.))
            .px(px(10.))
            .gap(px(12.))
            .rounded(px(10.))
            .border_1()
            .cursor_pointer()
            .when(selected, |d| d.bg(rgba(0x8b6cff26)).border_color(rgba(0x8b6cff59)))
            .when(!selected, |d| d.border_color(rgba(0x00000000)).hover(|s| s.bg(rgba(0xffffff0a))))
            .child(Self::badge(h))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(if calc { 16. } else { 14. }))
                            .font_weight(if calc { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                            .text_color(rgb(FG))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .when(title_rtl, |d| d.text_right())
                            .child(v(h.title.clone())),
                    )
                    .when(!sub.is_empty(), |d| {
                        d.child(align(div().text_size(px(11.5)).text_color(rgb(MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(sub))))
                    }),
            )
            .when(selected, |d| {
                d.child(
                    hrow()
                        .flex_none()
                        .gap(px(6.))
                        .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(search::action_hint(h))))
                        .child(keycap("Enter")),
                )
            })
            .on_click(cx.listener(move |p, e: &ClickEvent, window, _| {
                p.sel = i;
                let m = e.modifiers();
                p.activate(m.control, m.shift, window);
            }))
    }

    /// Nothing to list: tips with clickable examples, or "no results".
    fn empty_state(&self, cx: &mut Context<Self>) -> Div {
        let col = div().flex_1().min_h_0().flex().flex_col().items_center().justify_center().gap(px(10.)).px(px(24.));
        if !self.query.text().trim().is_empty() {
            return col
                .child(icon("search", 24., FAINT))
                .child(div().text_size(px(13.5)).text_color(rgb(MUTED)).text_center().child(tf!("No results for “%ls”", self.query.text().trim())));
        }
        col.child(icon("search", 24., FAINT))
            .child(div().text_size(px(13.5)).text_color(rgb(MUTED)).text_center().child(tpara("Type to search apps, windows, settings and files")))
            .child(hrow().gap(px(8.)).children(["12*7+3", "3 m = ft", "%temp%"].into_iter().enumerate().map(|(i, ex)| {
                chip(("search-ex", i), ex, false).on_click(cx.listener(move |p, _, _, cx| {
                    p.query.set_text(ex);
                    p.requery();
                    cx.notify();
                }))
            })))
    }

    /// Ease the panel height toward `target`; grow the window at once, shrink it when done.
    fn animate(&mut self, target: f32, window: &mut Window) {
        let now = std::time::Instant::now();
        if (self.anim_h - target).abs() > 0.5 {
            let dt = self.anim_at.map(|t| now.duration_since(t).as_secs_f32()).unwrap_or(1. / 60.).clamp(0.001, 0.05);
            self.anim_h += (target - self.anim_h) * (1. - (-dt / ANIM_TAU).exp());
            if (self.anim_h - target).abs() <= 0.5 {
                self.anim_h = target;
                self.anim_at = None;
            } else {
                self.anim_at = Some(now);
                window.request_animation_frame();
            }
        } else {
            self.anim_h = target;
            self.anim_at = None;
        }
        let want = if self.anim_at.is_some() { self.win_h.max(self.anim_h.max(target) + 2. * SHADOW_M) } else { target + 2. * SHADOW_M };
        if (want - self.win_h).abs() > 0.5 {
            self.win_h = want;
            window.resize(size(px(PANEL_W + 2. * SHADOW_M), px(want))); // async SetWindowPos, keeps the top edge
        }
    }
}

impl Render for SearchPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let target = Self::panel_height(&self.results, &self.heads);
        self.animate(target, window);
        let empty_q = self.query.text().is_empty();
        let field = hrow()
            .h(px(FIELD_H))
            .flex_none()
            .px(px(20.))
            .gap(px(14.))
            .child(icon("search", 20., if empty_q { MUTED } else { ZOOM }))
            // The popup always has the keyboard: caret shown, placeholder only while unfocused.
            .child(text_edit::line_field(&self.query, "Search apps, files, settings…", window.is_window_active(), 20.))
            .when(!empty_q, |d| d.child(key_hint(&["Esc"], "Clear")));
        let body = if self.results.is_empty() {
            self.empty_state(cx).into_any_element()
        } else {
            let mut children: Vec<AnyElement> = Vec::with_capacity(self.results.len() + 6);
            for (i, h) in self.results.iter().enumerate() {
                if let Some(t) = &self.heads[i] {
                    children.push(Self::header(t).into_any_element());
                }
                children.push(self.row(i, h, cx).into_any_element());
            }
            div()
                .id("search-results")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .px(px(8.))
                .py(px(LIST_PAD))
                .children(children)
                .into_any_element()
        };
        let footer = hint_footer(vec![
            key_hint(&["↑", "↓"], "Navigate"),
            key_hint(&["Enter"], "Open"),
            key_hint(&["Ctrl", "Enter"], "Run as administrator"),
            key_hint(&["Shift", "Enter"], "Open folder"),
            key_hint(&["Esc"], "Close"),
        ]);
        div()
            .id("search-popup")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .p(px(SHADOW_M))
            // A click in the transparent margin around the panel closes the popup.
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, window, _| window.remove_window()))
            .child(
                popup_panel()
                    .w(px(PANEL_W))
                    .h(px(self.anim_h))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(field)
                    .child(div().h(px(1.)).flex_none().bg(rgb(LINE)))
                    .child(body)
                    .child(footer),
            )
    }
}

// ---- tool view -----------------------------------------------------------------------------------

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| SearchTool::new(window, cx)).into()
}

pub struct SearchTool {
    filter: Buffer,
    filter_focus: FocusHandle,
}

const SOURCES: &[(&str, &str)] = &[
    ("search.apps", "Apps"),
    ("search.windows", "Open windows"),
    ("search.settings", "Windows settings"),
    ("search.files", "Files and folders (Windows Search index)"),
    ("search.calc", "Calculator"),
    ("search.convert", "Unit conversions (length, weight, temperature)"),
    ("search.web", "Web search"),
];

impl SearchTool {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        search::refresh_apps();
        // The first app scan runs in the background: re-render once it lands (bounded).
        cx.spawn(async move |this, cx| {
            for _ in 0..40 {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                if !search::apps().is_empty() {
                    let _ = this.update(cx, |_, cx: &mut Context<SearchTool>| cx.notify());
                    break;
                }
            }
        })
        .detach();
        SearchTool { filter: Buffer::default(), filter_focus: cx.focus_handle() }
    }

    fn toggle(key: &'static str, text: &str, def: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = settings::get_bool(key, def);
        toggle_row(SharedString::from(format!("st-{key}")), tr(text), on).on_click(cx.listener(move |_, _, _, cx| {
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

    fn apps_list(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let apps = search::apps();
        let favs = settings::get_list("search.favorites");
        let hidden = settings::get_list("search.hidden");
        let has = |v: &[String], id: &str| v.iter().any(|x| x.eq_ignore_ascii_case(id));
        let q = fuzzy::normalise(self.filter.text());
        let mut list: Vec<_> = apps.iter().filter(|a| q.is_empty() || fuzzy::score(&q, &a.name) >= 0.0).cloned().collect();
        list.sort_by_key(|a| favs.iter().position(|f| f.eq_ignore_ascii_case(&a.app_id)).unwrap_or(usize::MAX));
        list.into_iter()
            .take(400)
            .enumerate()
            .map(|(i, a)| {
                let (fav, hid) = (has(&favs, &a.app_id), has(&hidden, &a.app_id));
                let (id1, id2) = (a.app_id.clone(), a.app_id.clone());
                hrow()
                    .id(("app", i))
                    .gap(px(10.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(8.))
                    .hover(|s| s.bg(rgb(RAISE)))
                    .child(
                        div()
                            .size(px(24.))
                            .flex_none()
                            .rounded(px(6.))
                            .bg(rgb(app_color(&a.name)))
                            .when(hid, |d| d.opacity(0.4))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(12.))
                            .text_color(rgb(0xffffff))
                            .child(v(first_letter(&a.name))),
                    )
                    .child(
                        align(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().text_size(px(13.)))
                            .text_color(rgb(if hid { FAINT } else { FG }))
                            .child(v(a.name.clone())),
                    )
                    .child(
                        div()
                            .id(("fav", i))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(28.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISE2)))
                            .child(icon("star", 14., if fav { ZOOM } else { FAINT }))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                search::toggle_in_list("search.favorites", &id1);
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .id(("hide", i))
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(28.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISE2)))
                            .child(icon(if hid { "eye-off" } else { "eye" }, 14., if hid { FAINT } else { FG }))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                search::toggle_in_list("search.hidden", &id2);
                                cx.notify();
                            })),
                    )
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for SearchTool {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let hotkey = settings::get_str("search.hotkey", "Alt+Space");
        let engine = settings::get_int("search.engine", 0);
        let focused = self.filter_focus.is_focused(window);
        let apps = self.apps_list(cx);
        let n_apps = search::apps().len();

        let left = div()
            .id("search-settings")
            .w(px(340.))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(align(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD)).child(t("Quick search")))
            .child(align(div().text_size(px(12.)).text_color(rgb(MUTED)).pb(px(10.))).child(tpara("Search apps, windows, settings and files from one box.")))
            .child(
                hrow()
                    .gap(px(10.))
                    .pb(px(8.))
                    .child(primary_button("search-open", t("Open quick search")).on_click(|_, _, cx| {
                        popup::capture(false);
                        search::refresh_windows();
                        open_popup(cx);
                    }))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(if hotkey.is_empty() { t("Off") } else { hotkey.into() })),
            )
            .child(Self::toggle("search.enabled", "Enable quick search", true, cx))
            .child(Self::toggle("search.keepStart", "Keep the Win key for the Start menu", true, cx))
            .child(Self::note("Turn off to also open quick search with a tap of the Win key."))
            .child(hrow().pt(px(8.)).child(button("search-hotkey", t("Change shortcut")).on_click(|_, _, _| {
                kinora_shell_core::services::open_settings("Quick search");
            })))
            .child(Self::section("Results"))
            .children(SOURCES.iter().map(|&(k, l)| Self::toggle(k, l, true, cx)))
            .when(settings::get_bool("search.web", true), |d| {
                d.child(Self::section("Search engine")).child(hrow().flex_wrap().gap(px(6.)).children(search::ENGINES.iter().enumerate().map(|(i, name)| {
                    chip(("engine", i), *name, engine == i as i32).on_click(cx.listener(move |_, _, _, cx| {
                        settings::set_int("search.engine", i as i32);
                        cx.notify();
                    }))
                })))
            })
            .child(Self::section("Launch history"))
            .child(hrow().child(button("search-clear-hist", t("Clear launch history")).on_click(|_, _, _| search::clear_history())))
            .child(div().pt(px(4.)).child(Self::note("Resets the ranking of frequently used apps and files.")))
            .child(div().pt(px(16.)).child(Self::note(
                "Keys: Up/Down choose, Enter opens, Ctrl+Enter runs as administrator, Shift+Enter opens the file location, Esc closes.",
            )));

        let right = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .p(px(20.))
            .gap(px(8.))
            .child(align(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD)).child(t("Apps in quick search")))
            .child(align(div().text_size(px(12.)).text_color(rgb(MUTED))).child(tpara("Star: favourite, listed first. Eye: shown in the results.")))
            .child(
                div()
                    .id("app-filter")
                    .w_full()
                    .track_focus(&self.filter_focus)
                    .on_click(cx.listener(|t, _, window, _| window.focus(&t.filter_focus)))
                    .on_key_down(cx.listener(|t, e: &KeyDownEvent, _, cx| {
                        if e.keystroke.key == "escape" {
                            t.filter.set_text("");
                        } else if !edit_query(&mut t.filter, &e.keystroke, cx).used() {
                            return;
                        }
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(query_field(&self.filter, "Type to search", focused)),
            )
            .child(if n_apps == 0 {
                div().p(px(12.)).text_size(px(12.)).text_color(rgb(MUTED)).child(t("Loading apps…")).into_any_element()
            } else {
                div().id("apps-list").flex_1().overflow_y_scroll().children(apps).into_any_element()
            });

        hrow()
            .items_start()
            .size_full()
            .bg(rgb(BG))
            .font_family(ui_font())
            .text_color(rgb(FG))
            .child(left)
            .child(div().w(px(1.)).h_full().bg(rgb(LINE)))
            .child(right)
    }
}
