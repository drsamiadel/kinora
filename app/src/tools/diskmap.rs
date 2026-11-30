//! Disk space map: pick a drive or folder, scan it on a background worker (streamed progress),
//! then explore a squarified treemap (hover = size, click = zoom in, breadcrumbs to go back,
//! right-click = Open in Explorer / Move to Recycle Bin after a confirmation). Below: the
//! largest files and duplicate files (≥ 50 MB, size then SHA-256).
//!
//! Select and delete: every list row has a checkbox (Windows files, protected folders and the
//! last copy of a duplicate group are shown disabled with the reason), "Select all" / "Select
//! all but the newest" / "Clear", and a bar with "N selected · size" and "Delete selected"
//! (one confirmation, Recycle Bin only, see `diskmap::recycle_paths`). The treemap's
//! right-click menu can add a folder or file to the selection. `hiberfil.sys` gets the
//! Hibernation options instead of a checkbox.
use super::clean::{confirm, detail_text, hrow, note, row_shell, text_col};
use super::{Group, ToolInfo};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_clean::bigitems::{DupGroup, HiberAction, HiberState};
use kinora_clean::diskmap::{self, NodeKind, Selection, Tile, Tree, HEADER};
use kinora_clean::fsutil::{self, fmt_size};
use kinora_clean::layout::Rect;
use crate::rtl_text::{self, tf};
use kinora_shell_core::{tr, trf};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "diskmap", title: "Disk space", icon: "folder", group: Group::Cleaning };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(DiskMapView::new).into()
}

const PALETTE: [u32; 10] = [0x4f7cff, 0x8b6cff, 0x34c38f, 0xf2a541, 0xff6b6b, 0x2ec4e6, 0xd96bff, 0x9ccc65, 0xffd166, 0x5c7cfa];
const MAX_TILES: usize = 4000;
const MAX_LABELS: usize = 160;
/// Rows shown in "Largest files" (also what "Select all" picks from).
const LARGEST_SHOWN: usize = 100;

/// Can a list row be ticked?
enum Pick {
    /// Yes (ticked or not).
    Free(bool),
    /// Inside a selected folder (shown ticked, disabled).
    Covered,
    /// No, with the translated reason.
    Blocked(String),
}

fn pick_state(sel: &Selection, dups: &[DupGroup], path: &Path) -> Pick {
    if let Some(why) = diskmap::block_reason(path) {
        return Pick::Blocked(tr(why));
    }
    if sel.covered(path) {
        return Pick::Covered;
    }
    if sel.contains(path) {
        return Pick::Free(true);
    }
    if diskmap::last_copy(dups, sel, path) {
        return Pick::Blocked(tr("Keep at least one copy"));
    }
    Pick::Free(false)
}

/// Row checkbox: `on` = ticked, `enabled` = clickable.
fn check_box(on: bool, enabled: bool) -> Div {
    let accent = if enabled { ZOOM } else { FAINT };
    div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(if on { accent } else { FAINT }))
        .when(on, |d| d.bg(rgb(accent)).child(icon("check", 11., 0xffffff)))
        .when(!enabled, |d| d.opacity(0.45))
}

/// "folder  ·  reason" detail line of a row that can't be ticked freely.
fn with_reason(folder: String, pick: &Pick) -> String {
    match pick {
        Pick::Blocked(why) => format!("{folder}  ·  {why}"),
        Pick::Covered => format!("{folder}  ·  {}", tr("Included in a selected folder")),
        Pick::Free(_) => folder,
    }
}

fn info_prompt<V: 'static>(window: &mut Window, cx: &mut Context<V>, msg: String, detail: String) {
    let rx = window.prompt(PromptLevel::Info, &msg, Some(&detail), &[PromptButton::ok(tr("OK"))], cx);
    cx.spawn(async move |_, _| {
        let _ = rx.await;
    })
    .detach();
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let c = |s: u32| ((a >> s) & 0xff) as f32 * (1.0 - t) + ((b >> s) & 0xff) as f32 * t;
    ((c(16) as u32) << 16) | ((c(8) as u32) << 8) | c(0) as u32
}

fn tile_color(t: &Tile) -> u32 {
    match t.kind {
        NodeKind::Rest => mix(0x3a3946, BG, 0.15 * t.depth as f32),
        _ => {
            let base = PALETTE[t.top as usize % PALETTE.len()];
            let c = mix(base, BG, 0.30 + 0.17 * t.depth as f32);
            if t.kind == NodeKind::File {
                mix(c, 0xffffff, 0.12)
            } else {
                c
            }
        }
    }
}

struct Menu {
    id: u32,
    at: Point<Pixels>,
}

pub struct DiskMapView {
    zoom: u32,
    gen: u64,
    hover: Option<u32>,
    menu: Option<Menu>,
    bottom: usize,
    /// Size of the map area at the last paint.
    size: Rc<Cell<Option<Size<Pixels>>>>,
    /// Origin (window coordinates) of the map area at the last paint.
    origin: Rc<Cell<Point<Pixels>>>,
    /// Layout used for the last render (map-local coordinates).
    tiles: Rc<RefCell<Vec<Tile>>>,
    drives: Vec<(std::path::PathBuf, u64, u64)>,
    /// Picked for "Delete selected" (paths of the current tree).
    sel: Selection,
    /// `MapState::batch_gen` already applied to `sel`.
    seen_batch: u64,
    /// `batch_gen` whose "not moved" line was dismissed.
    failures_hidden: u64,
    /// Hibernation options shown under the hiberfil.sys row.
    hiber_open: bool,
}

impl DiskMapView {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let mut seen = diskmap::SIGNAL.generation();
            loop {
                diskmap::SIGNAL.changed(seen).await;
                cx.background_executor().timer(Duration::from_millis(100)).await;
                seen = diskmap::SIGNAL.generation();
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        let drives = fsutil::fixed_drives()
            .into_iter()
            .map(|d| {
                let (free, total) = fsutil::disk_space(&d);
                (d, free, total)
            })
            .collect();
        DiskMapView {
            zoom: 0,
            gen: 0,
            hover: None,
            menu: None,
            bottom: 0,
            size: Rc::new(Cell::new(None)),
            origin: Rc::new(Cell::new(Point::default())),
            tiles: Rc::new(RefCell::new(Vec::new())),
            drives,
            sel: Selection::default(),
            seen_batch: diskmap::with_state(|s| s.batch_gen),
            failures_hidden: 0,
            hiber_open: false,
        }
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Scan").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    diskmap::scan(p);
                    let _ = this.update(cx, |v, cx| {
                        v.zoom = 0;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn local(&self, p: Point<Pixels>) -> (f32, f32) {
        let o = self.origin.get();
        (f32::from(p.x - o.x), f32::from(p.y - o.y))
    }

    /// Deepest tile under a map-local point.
    fn hit(&self, x: f32, y: f32) -> Option<Tile> {
        self.tiles.borrow().iter().rev().find(|t| t.rect.contains(x, y)).copied()
    }

    /// Depth-0 tile under a map-local point.
    fn hit_top(&self, x: f32, y: f32) -> Option<Tile> {
        self.tiles.borrow().iter().find(|t| t.depth == 0 && t.rect.contains(x, y)).copied()
    }

    fn node_label(tree: &Tree, id: u32) -> String {
        let n = tree.node(id);
        match n.kind {
            NodeKind::Rest => trf!("%d smaller files", n.files),
            _ => n.name.to_string(),
        }
    }

    fn ask_recycle(window: &mut Window, cx: &mut Context<Self>, id: u32) {
        let Some(path) = diskmap::node_path(id) else { return };
        let size = diskmap::with_state(|s| s.tree.as_ref().map(|t| t.node(id).size).unwrap_or(0));
        if let Some(why) = diskmap::block_reason(&path) {
            info_prompt(window, cx, tr(why), path.display().to_string());
            return;
        }
        confirm(
            window,
            cx,
            trf!("Move %ls to the Recycle Bin?", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())),
            format!("{}\n{}", path.display(), fmt_size(size)),
            tr("Move to Recycle Bin"),
            move || diskmap::recycle_node(id),
        );
    }

    /// "Delete selected": one confirmation (count + total size), then the Recycle Bin.
    fn ask_delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if diskmap::with_state(|s| s.recycling || s.scanning) {
            return;
        }
        self.sel.retain(|p| diskmap::block_reason(p).is_none());
        if self.sel.is_empty() {
            cx.notify();
            return;
        }
        let sel = &self.sel;
        if let Some(title) = diskmap::with_state(|s| diskmap::takes_every_copy(&s.dups, sel, None).map(|g| g.title())) {
            info_prompt(window, cx, tr("Keep at least one copy"), trf!("Every copy of %ls is selected.", title));
            return;
        }
        let items = self.sel.items();
        let n = items.len();
        let msg = if n == 1 {
            trf!("Move %ls to the Recycle Bin?", items[0].0.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_else(|| items[0].0.display().to_string()))
        } else {
            trf!("Move %d items to the Recycle Bin?", n)
        };
        let mut detail = trf!("Total: %ls", fmt_size(self.sel.total()));
        for (p, _) in items.iter().take(6) {
            detail.push('\n');
            detail.push_str(&p.display().to_string());
        }
        if n > 6 {
            detail.push('\n');
            detail.push_str(&trf!("…and %d more", n - 6));
        }
        confirm(window, cx, msg, detail, tr("Move to Recycle Bin"), move || diskmap::recycle_paths(items));
    }

    /// Checkbox cell of a list row.
    fn pick_cell(id: SharedString, path: PathBuf, size: u64, pick: &Pick, cx: &mut Context<Self>) -> Stateful<Div> {
        let (on, enabled) = match pick {
            Pick::Free(on) => (*on, true),
            Pick::Covered => (true, false),
            Pick::Blocked(_) => (false, false),
        };
        let cell = div().id(id).flex_none().p(px(3.)).rounded(px(4.)).child(check_box(on, enabled));
        if !enabled {
            return cell;
        }
        cell.cursor_pointer().hover(|s| s.bg(rgb(RAISE2))).on_click(cx.listener(move |v, _, _, cx| {
            v.sel.toggle(path.clone(), size);
            cx.notify();
        }))
    }

    /// The hiberfil.sys row: no checkbox or trash, a "Hibernation…" button instead.
    fn hiber_row(&self, size: Option<u64>, folder: String, cx: &mut Context<Self>) -> Stateful<Div> {
        let detail = if size.is_some() { format!("{folder}  ·  {}", tr("Windows hibernation file")) } else { format!("{folder}  ·  {}", tr("Hibernation is off")) };
        row_shell("big-hiber")
            .child(div().size(px(22.)).flex_none())
            .child(text_col("hiberfil.sys", detail))
            .child(div().flex_none().text_size(px(12.5)).text_color(rgb(FG)).child(size.map(fmt_size).unwrap_or_default()))
            .when(size.is_some(), |r| r.child(icon_button("big-hiber-open", "folder", 13.).on_click(|_, _, _| fsutil::reveal(&kinora_clean::bigitems::hiber_path()))))
            .child(button("big-hiber-menu", tr("Hibernation…")).on_click(cx.listener(|v, _, _, cx| {
                v.hiber_open = !v.hiber_open;
                cx.notify();
            })))
    }

    /// Hibernation options (elevated powercfg; the status line reports the outcome).
    fn hiber_panel(&self, state: HiberState, busy: bool, cx: &mut Context<Self>) -> Div {
        let opt = |id: &'static str, text: &str, hint: &str, action: HiberAction, cx: &mut Context<Self>| {
            hrow()
                .gap(px(10.))
                .child(button(id, tr(text)).when(busy, |d| d.opacity(0.4)).on_click(cx.listener(move |_, _, window, cx| {
                    if diskmap::with_state(|s| s.hiber_busy) {
                        return;
                    }
                    if action == HiberAction::Off {
                        confirm(
                            window,
                            cx,
                            tr("Turn hibernation off?"),
                            tr("Frees all of the hibernation file. Fast Startup and Hibernate stop working until you turn it back on."),
                            tr("Turn off"),
                            || diskmap::hibernation(HiberAction::Off),
                        );
                    } else {
                        diskmap::hibernation(action);
                    }
                })))
                .child(div().flex_1().min_w_0().child(note(tr(hint))))
        };
        let mut col = div().flex().flex_col().gap(px(4.)).mx(px(10.)).mb(px(6.)).px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(RAISE));
        match state {
            HiberState::Full => {
                col = col
                    .child(opt("hiber-off", "Turn off", "Frees all of it; Fast Startup stops working.", HiberAction::Off, cx))
                    .child(opt("hiber-reduced", "Make smaller", "About half the size; keeps Fast Startup.", HiberAction::Reduced, cx));
            }
            HiberState::Reduced => {
                col = col
                    .child(opt("hiber-off", "Turn off", "Frees all of it; Fast Startup stops working.", HiberAction::Off, cx))
                    .child(opt("hiber-full", "Full size", "Back to the full hibernation file.", HiberAction::Full, cx));
            }
            HiberState::Off => {
                col = col.child(opt("hiber-full", "Turn back on", "Turns hibernation and Fast Startup back on (full size).", HiberAction::Full, cx));
            }
        }
        if busy {
            col = col.child(note(tr("Changing hibernation…")));
        }
        col
    }

    fn header(&self, scanning: bool, cx: &mut Context<Self>) -> Div {
        let mut chips = hrow().gap(px(6.)).flex_wrap();
        for (i, (d, free, total)) in self.drives.iter().enumerate() {
            let d2 = d.clone();
            let used = total.saturating_sub(*free);
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("drive-{i}")))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .px(px(10.))
                    .py(px(6.))
                    .min_w(px(110.))
                    .rounded(px(8.))
                    .bg(rgb(RAISE))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISE2)))
                    .when(scanning, |d| d.opacity(0.5))
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(d.display().to_string()))
                    .child(div().text_size(px(10.5)).text_color(rgb(MUTED)).child(tf!("%ls free of %ls", fmt_size(*free), fmt_size(*total))))
                    .child(
                        div().h(px(3.)).w_full().rounded_full().bg(rgb(LINE)).child(
                            div().h_full().rounded_full().bg(rgb(ZOOM)).w(relative(if *total > 0 { used as f32 / *total as f32 } else { 0.0 })),
                        ),
                    )
                    .on_click(cx.listener(move |v, _, _, cx| {
                        diskmap::scan(d2.clone());
                        v.zoom = 0;
                        cx.notify();
                    })),
            );
        }
        chips = chips.child(button("choose", tr("Choose folder…")).child(icon("folder", 12., FG)).when(scanning, |d| d.opacity(0.5)).on_click(cx.listener(|v, _, _, cx| {
            if !diskmap::with_state(|s| s.scanning) {
                v.choose_folder(cx)
            }
        })));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::t("Disk space")))
            .child(chips)
    }

    fn breadcrumbs(&self, tree: &Tree, cx: &mut Context<Self>) -> Div {
        let mut row = hrow().gap(px(4.)).flex_wrap().text_size(px(12.));
        let chain = tree.chain(self.zoom);
        let last = chain.len().saturating_sub(1);
        let sep = if kinora_shell_core::i18n::rtl() { "‹" } else { "›" };
        for (k, id) in chain.into_iter().enumerate() {
            if k > 0 {
                row = row.child(div().text_color(rgb(FAINT)).child(sep));
            }
            let n = tree.node(id);
            let text = format!("{}  {}", Self::node_label(tree, id), fmt_size(n.size));
            row = row.child(
                div()
                    .id(SharedString::from(format!("crumb-{k}")))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(rgb(if k == last { FG } else { MUTED }))
                    .hover(|s| s.bg(rgb(RAISE)))
                    .child(rtl_text::v(text))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.zoom = id;
                        v.hover = None;
                        cx.notify();
                    })),
            );
        }
        row
    }

    fn map(&self, dups: &[DupGroup], tree: &Tree, cx: &mut Context<Self>) -> Stateful<Div> {
        // Layout for the size measured at the last paint (refreshed when it changes).
        let tiles = match self.size.get() {
            Some(sz) => diskmap::tiles(tree, self.zoom, Rect::new(0.0, 0.0, f32::from(sz.width), f32::from(sz.height)), 3, 2.0, MAX_TILES),
            None => Vec::new(),
        };
        *self.tiles.borrow_mut() = tiles.clone();
        let hover = self.hover;
        let (size_cell, origin_cell) = (self.size.clone(), self.origin.clone());
        let painted = tiles.clone();
        let paint = canvas(
            move |b, window, _| {
                origin_cell.set(b.origin);
                if size_cell.get() != Some(b.size) {
                    size_cell.set(Some(b.size));
                    window.refresh();
                }
                b
            },
            move |_, b, window, _| {
                let o = b.origin;
                let r = |rc: Rect| Bounds::new(point(o.x + px(rc.x), o.y + px(rc.y)), size(px(rc.w), px(rc.h)));
                for t in &painted {
                    window.paint_quad(fill(r(t.rect.inset(0.5)), rgb(tile_color(t))));
                }
                if let Some(h) = hover.and_then(|h| painted.iter().find(|t| t.id == h)) {
                    window.paint_quad(outline(r(h.rect), rgb(0xffffff), BorderStyle::Solid));
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        // Labels: folder headers and big files.
        let mut labels = Vec::new();
        for t in tiles.iter() {
            if labels.len() >= MAX_LABELS {
                break;
            }
            let show = (t.kind == NodeKind::Dir && t.header) || (t.kind != NodeKind::Dir && t.rect.w > 70.0 && t.rect.h > 30.0);
            if !show {
                continue;
            }
            let n = tree.node(t.id);
            let text = format!("{}  {}", Self::node_label(tree, t.id), fmt_size(n.size));
            labels.push(
                div()
                    .absolute()
                    .left(px(t.rect.x + 4.))
                    .top(px(t.rect.y + 1.))
                    .w(px((t.rect.w - 8.).max(0.)))
                    .h(px(HEADER - 1.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(10.5))
                    .text_color(rgba(0xffffffdd))
                    .child(rtl_text::v(text)),
            );
        }

        let menu = self.menu.as_ref().map(|m| {
            let id = m.id;
            let rest = tree.node(id).kind == NodeKind::Rest;
            let (x, y) = self.local(m.at);
            // Add to / remove from the selection (folders and files).
            let pick_item = (!rest).then(|| {
                let path = tree.path(id);
                let size = tree.node(id).size;
                let item = div().id("menu-pick").px(px(10.)).py(px(6.)).rounded(px(6.)).text_size(px(12.5));
                match pick_state(&self.sel, dups, &path) {
                    Pick::Free(on) => item
                        .cursor_pointer()
                        .text_color(rgb(FG))
                        .hover(|s| s.bg(rgb(RAISE2)))
                        .child(rtl_text::t(if on { "Remove from selection" } else { "Add to selection" }))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.menu = None;
                            v.sel.toggle(path.clone(), size);
                            cx.notify();
                        })),
                    Pick::Covered => item.text_color(rgb(FAINT)).child(rtl_text::t("Included in a selected folder")),
                    Pick::Blocked(why) => item.text_color(rgb(FAINT)).max_w(px(280.)).child(rtl_text::v(why)),
                }
            });
            div()
                .id("map-menu")
                .absolute()
                .left(px(x))
                .top(px(y))
                .min_w(px(190.))
                .p(px(4.))
                .rounded(px(8.))
                .bg(rgb(RAISE))
                .border_1()
                .border_color(rgb(LINE))
                .shadow_md()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("menu-open")
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgb(FG))
                        .hover(|s| s.bg(rgb(RAISE2)))
                        .child(rtl_text::t("Open in Explorer"))
                        .on_click(cx.listener(move |v, _, _, cx| {
                            v.menu = None;
                            diskmap::reveal(id);
                            cx.notify();
                        })),
                )
                .children(pick_item)
                .when(!rest, |d| {
                    d.child(
                        div()
                            .id("menu-recycle")
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(rgb(REC))
                            .hover(|s| s.bg(rgb(RAISE2)))
                            .child(rtl_text::t("Move to Recycle Bin"))
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.menu = None;
                                Self::ask_recycle(window, cx, id);
                                cx.notify();
                            })),
                    )
                })
                .on_mouse_down_out(cx.listener(|v, _, _, cx| {
                    v.menu = None;
                    cx.notify();
                }))
        });

        div()
            .id("treemap")
            .relative()
            .flex_1()
            .min_h(px(220.))
            .rounded(px(10.))
            .bg(rgb(PANEL))
            .overflow_hidden()
            .cursor_pointer()
            .child(paint)
            .children(labels)
            .on_mouse_move(cx.listener(|v, ev: &MouseMoveEvent, _, cx| {
                let (x, y) = v.local(ev.position);
                let h = v.hit(x, y).map(|t| t.id);
                if h != v.hover {
                    v.hover = h;
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|v, over: &bool, _, cx| {
                if !*over && v.hover.is_some() {
                    v.hover = None;
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    if v.menu.is_some() {
                        return;
                    }
                    let (x, y) = v.local(ev.position);
                    if let Some(t) = v.hit_top(x, y) {
                        if t.kind == NodeKind::Dir {
                            v.zoom = t.id;
                            v.hover = None;
                            cx.notify();
                        }
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|v, ev: &MouseDownEvent, _, cx| {
                    let (x, y) = v.local(ev.position);
                    if let Some(t) = v.hit(x, y) {
                        v.menu = Some(Menu { id: t.id, at: ev.position });
                        cx.notify();
                    }
                }),
            )
            .children(menu)
    }

    fn hover_line(&self, tree: &Tree) -> Div {
        let text = match self.hover {
            Some(id) if (id as usize) < tree.nodes.len() => {
                let n = tree.node(id);
                let path = tree.path(id);
                match n.kind {
                    NodeKind::Rest => format!("{}  ·  {}  ·  {}", path.display(), Self::node_label(tree, id), fmt_size(n.size)),
                    NodeKind::File => format!("{}  ·  {}", path.display(), fmt_size(n.size)),
                    NodeKind::Dir => format!("{}  ·  {}  ·  {}", path.display(), fmt_size(n.size), trf!("%d files", n.files)),
                }
            }
            _ => tr("Click a folder to zoom in, right-click for actions."),
        };
        detail_text(text)
    }

    /// Called with the state lock held: everything comes from `s`. Listeners run later, outside
    /// the lock, so they may call `diskmap` functions.
    fn bottom_panel(&self, s: &diskmap::MapState, tree: &Tree, cx: &mut Context<Self>) -> Div {
        let tabs = ["Largest files", "Duplicates"];
        let mut tab_row = hrow().gap(px(6.));
        for (i, t) in tabs.iter().enumerate() {
            tab_row = tab_row.child(chip(SharedString::from(format!("btab-{i}")), tr(t), self.bottom == i).on_click(cx.listener(move |v, _, _, cx| {
                v.bottom = i;
                cx.notify();
            })));
        }
        let (dups, dup_running, dup_done, recycling) = (&s.dups, s.dup_running, s.dup_done, s.recycling);
        let busy = recycling || s.scanning;

        // Select all / Clear
        tab_row = tab_row.child(div().flex_1());
        if self.bottom == 0 && !tree.largest.is_empty() {
            tab_row = tab_row.child(button("sel-all", tr("Select all")).on_click(cx.listener(|v, _, _, cx| {
                let (cands, dups) = diskmap::with_state(|s| {
                    let cands: Vec<(PathBuf, u64)> = s.tree.as_ref().map(|t| t.largest.iter().take(LARGEST_SHOWN).map(|(sz, id)| (t.path(*id), *sz)).collect()).unwrap_or_default();
                    (cands, s.dups.clone())
                });
                for (p, sz) in cands {
                    if diskmap::block_reason(&p).is_none() && !diskmap::last_copy(&dups, &v.sel, &p) {
                        v.sel.add(p, sz);
                    }
                }
                cx.notify();
            })));
        } else if self.bottom == 1 && !dups.is_empty() {
            tab_row = tab_row.child(button("sel-but-newest", tr("Select all but the newest")).on_click(cx.listener(|v, _, _, cx| {
                let dups = diskmap::with_state(|s| s.dups.clone());
                diskmap::select_all_but_newest(&dups, &mut v.sel, |p| fsutil::file_info(p).map(|i| i.2), |p| diskmap::block_reason(p).is_some());
                cx.notify();
            })));
        }
        if !self.sel.is_empty() {
            tab_row = tab_row.child(button("sel-clear", tr("Clear")).on_click(cx.listener(|v, _, _, cx| {
                v.sel.clear();
                cx.notify();
            })));
        }

        // "N selected · size" + Delete selected
        let bar = (!self.sel.is_empty()).then(|| {
            hrow()
                .gap(px(10.))
                .px(px(10.))
                .py(px(5.))
                .rounded(px(8.))
                .bg(rgb(RAISE))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).child(tf!("%d selected · %ls", self.sel.len(), fmt_size(self.sel.total()))))
                .child(
                    div()
                        .id("sel-delete")
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(12.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(rgb(REC))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0xffffff))
                        .child(icon("trash", 12., 0xffffff))
                        .child(rtl_text::t("Delete selected"))
                        .when(busy, |d| d.opacity(0.4))
                        .when(!busy, |d| d.cursor_pointer().hover(|s| s.opacity(0.9)))
                        .on_click(cx.listener(|v, _, window, cx| v.ask_delete_selected(window, cx))),
                )
        });

        // What the last recycle could not move (until dismissed).
        let failures = s.last_batch.as_ref().filter(|b| !b.failed.is_empty() && self.failures_hidden != s.batch_gen).map(|b| {
            let mut text = trf!("Not moved (%d):", b.failed.len());
            text.push(' ');
            let parts: Vec<String> = b.failed.iter().take(3).map(|(p, why)| format!("{} ({why})", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string()))).collect();
            text.push_str(&parts.join(", "));
            if b.failed.len() > 3 {
                text.push_str(", …");
            }
            let gen = s.batch_gen;
            hrow()
                .gap(px(6.))
                .px(px(10.))
                .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(REC)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(rtl_text::v(text)))
                .child(icon_button("fail-hide", "x", 11.).on_click(cx.listener(move |v, _, _, cx| {
                    v.failures_hidden = gen;
                    cx.notify();
                })))
        });

        let mut list = div().flex().flex_col();
        if self.bottom == 0 {
            // hibernation off: the file isn't in the tree, still offer to turn it back on
            let sys_root = fsutil::lower(&fsutil::trim_sep(&tree.root)) == fsutil::lower(&fsutil::trim_sep(&fsutil::system_drive()));
            let hiber_listed = tree.largest.iter().take(LARGEST_SHOWN).any(|(_, id)| diskmap::is_hiber_file(&tree.path(*id)));
            if sys_root && !hiber_listed && s.hiber == Some(HiberState::Off) {
                list = list.child(self.hiber_row(None, fsutil::system_drive().display().to_string(), cx));
                if self.hiber_open {
                    list = list.child(self.hiber_panel(HiberState::Off, s.hiber_busy, cx));
                }
            }
            if tree.largest.is_empty() {
                list = list.child(note(tr("No files of 1 MB or larger")));
            }
            for (k, (size, id)) in tree.largest.iter().take(LARGEST_SHOWN).enumerate() {
                let (id, size) = (*id, *size);
                let path = tree.path(id);
                let folder = path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                if diskmap::is_hiber_file(&path) {
                    list = list.child(self.hiber_row(Some(size), folder, cx));
                    if self.hiber_open {
                        let state = match s.hiber {
                            Some(HiberState::Reduced) => HiberState::Reduced,
                            _ => HiberState::Full,
                        };
                        list = list.child(self.hiber_panel(state, s.hiber_busy, cx));
                    }
                    continue;
                }
                let pick = pick_state(&self.sel, dups, &path);
                let deletable = diskmap::block_reason(&path).is_none();
                list = list.child(
                    row_shell(SharedString::from(format!("big-{k}")))
                        .child(Self::pick_cell(SharedString::from(format!("big-pick-{k}")), path.clone(), size, &pick, cx))
                        .child(text_col(tree.node(id).name.to_string(), with_reason(folder, &pick)))
                        .child(div().flex_none().text_size(px(12.5)).text_color(rgb(FG)).child(fmt_size(size)))
                        .child(icon_button(SharedString::from(format!("big-open-{k}")), "folder", 13.).on_click(move |_, _, _| diskmap::reveal(id)))
                        .when(!recycling && deletable, |r| {
                            r.child(icon_button(SharedString::from(format!("big-del-{k}")), "trash", 13.).on_click(cx.listener(move |_, _, window, cx| {
                                Self::ask_recycle(window, cx, id);
                            })))
                        }),
                );
            }
        } else {
            list = list.child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().child(note(if dup_done && dups.is_empty() {
                        tr("No duplicates found")
                    } else {
                        tr("Files of 50 MB or larger with the same size and SHA-256. Nothing is deleted unless you choose a copy.")
                    })))
                    .child(button("find-dups", tr("Find duplicates")).when(dup_running, |d| d.opacity(0.4)).on_click(|_, _, _| diskmap::find_dups())),
            );
            for (gi, g) in dups.iter().enumerate() {
                list = list.child(
                    hrow()
                        .justify_between()
                        .pt(px(10.))
                        .px(px(10.))
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::MEDIUM).text_color(rgb(FG)).child(rtl_text::v(g.title())))
                        .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(tf!("%ls wasted", fmt_size(g.wasted())))),
                );
                for (fi, f) in g.files.iter().enumerate() {
                    let (f1, f2) = (f.clone(), f.clone());
                    let pick = pick_state(&self.sel, dups, f);
                    let deletable = diskmap::block_reason(f).is_none();
                    let folder = f.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    list = list.child(
                        row_shell(SharedString::from(format!("dup-{gi}-{fi}")))
                            .child(Self::pick_cell(SharedString::from(format!("dup-pick-{gi}-{fi}")), f.clone(), g.size, &pick, cx))
                            .child(text_col(f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), with_reason(folder, &pick)))
                            .child(icon_button(SharedString::from(format!("dup-open-{gi}-{fi}")), "folder", 13.).on_click(move |_, _, _| fsutil::reveal(&f1)))
                            .when(!recycling && deletable, |r| {
                                r.child(icon_button(SharedString::from(format!("dup-del-{gi}-{fi}")), "trash", 13.).on_click(cx.listener(move |_, _, window, cx| {
                                    let p = f2.clone();
                                    if let Some(why) = diskmap::block_reason(&p) {
                                        info_prompt(window, cx, tr(why), p.display().to_string());
                                        return;
                                    }
                                    confirm(
                                        window,
                                        cx,
                                        trf!("Move %ls to the Recycle Bin?", p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
                                        p.display().to_string(),
                                        tr("Move to Recycle Bin"),
                                        move || diskmap::recycle_dup_file(p),
                                    );
                                })))
                            }),
                    );
                }
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .h(px(270.))
            .flex_none()
            .child(tab_row)
            .children(bar)
            .children(failures)
            .child(div().id("map-bottom").flex_1().min_h_0().overflow_y_scroll().child(list))
    }
}

impl Render for DiskMapView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (scanning, progress, current, status, gen, has_tree, root, batch_gen) = diskmap::with_state(|s| {
            (s.scanning, s.progress, s.current.clone(), s.status.clone(), s.tree_gen, s.tree.is_some(), s.root.clone(), s.batch_gen)
        });
        if gen != self.gen {
            self.gen = gen;
            self.zoom = 0;
            self.hover = None;
            self.menu = None;
            self.sel.clear(); // paths belong to the old tree
            self.hiber_open = false;
        }
        if batch_gen != self.seen_batch {
            // Drop what was really moved; what failed stays selected (and is listed).
            self.seen_batch = batch_gen;
            let moved = diskmap::with_state(|s| s.last_batch.as_ref().map(|b| b.moved.clone()).unwrap_or_default());
            self.sel.retain(|p| !moved.iter().any(|m| p.starts_with(m)));
        }
        let mut root_el = div().size_full().flex().flex_col().gap(px(10.)).p(px(20.)).font_family(ui_font()).child(self.header(scanning, cx));

        // progress / status
        let mut st = hrow().gap(px(8.));
        if scanning {
            let what = root.map(|r| r.display().to_string()).unwrap_or_default();
            st = st
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(div().text_size(px(12.5)).text_color(rgb(FG)).child(tf!(
                            "Scanning %ls: %d files, %ls",
                            what,
                            progress.files,
                            fmt_size(progress.bytes)
                        )))
                        .child(detail_text(current)),
                )
                .child(button("map-cancel", tr("Cancel")).on_click(|_, _, _| diskmap::cancel()));
        } else {
            st = st.child(div().flex_1().min_w_0().child(detail_text(status)));
            if has_tree && diskmap::with_state(|s| s.dup_running) {
                st = st.child(button("dup-cancel", tr("Cancel")).on_click(|_, _, _| diskmap::cancel()));
            }
        }
        root_el = root_el.child(st);

        if !has_tree {
            return root_el.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .text_color(rgb(MUTED))
                    .child(rtl_text::para(if scanning { tr("Reading folders…") } else { tr("Choose a drive or folder to see what takes up space.") })),
            );
        }
        // Render from the tree under the lock (layout + labels only touch a few thousand nodes).
        // Never call diskmap functions that lock inside this closure (the lock is held).
        let parts = diskmap::with_state(|s| {
            let tree = s.tree.as_ref()?;
            if self.zoom as usize >= tree.nodes.len() || (self.zoom != 0 && tree.node(self.zoom).parent == diskmap::NONE) {
                self.zoom = 0;
            }
            Some((self.breadcrumbs(tree, cx), self.map(&s.dups, tree, cx), self.hover_line(tree), self.bottom_panel(s, tree, cx)))
        });
        if let Some((crumbs, map, hover, bottom)) = parts {
            root_el = root_el.child(crumbs).child(map).child(hover).child(bottom);
        }
        root_el
    }
}
