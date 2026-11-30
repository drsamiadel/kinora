//! Startup apps: everything that starts with Windows (registry, Startup folders, logon / boot
//! tasks, automatic non-Microsoft services, Store apps) with publisher, command, location,
//! enabled state and impact; last boot time and duration. Enable / disable works like Task
//! Manager; delete is confirmed; every change is journalled and can be undone from the History
//! section. Logic and state live in `kinora_startup::engine`; this view renders a snapshot and
//! re-renders when `engine::SIGNAL` changes (no polling).
use super::clean::{confirm, hrow, note, row_shell, text_col};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, settings, tr, trf};
use kinora_startup::engine::{self, StartupState, KEY_WINDOWS_TASKS};
use kinora_startup::entries::{Entry, Impact, Kind, Source};
use kinora_startup::util::{fmt_local, reveal, search_web};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "startup", title: "Startup apps", icon: "flag", group: Group::Performance };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(StartupView::new).into()
}

// ---- program icons (shared with the processes view) ---------------------------------------------------

/// Icons of programs by path, loaded in the background once.
#[derive(Default)]
pub(crate) struct Icons {
    map: HashMap<String, Option<Arc<RenderImage>>>,
    pending: HashSet<String>,
}

impl Icons {
    /// The icon if loaded; starts loading it otherwise.
    pub(crate) fn get<V: 'static>(&mut self, path: &str, cx: &mut Context<V>, store: fn(&mut V) -> &mut Icons) -> Option<Arc<RenderImage>> {
        if path.is_empty() {
            return None;
        }
        if let Some(v) = self.map.get(path) {
            return v.clone();
        }
        if self.pending.insert(path.to_string()) {
            let p = path.to_string();
            cx.spawn(async move |this, cx| {
                let p2 = p.clone();
                let icon = cx.background_executor().spawn(async move { kinora_startup::fileinfo::icon(Path::new(&p2), 32) }).await;
                let img = icon
                    .and_then(|i| image::RgbaImage::from_raw(i.width, i.height, i.bgra))
                    .map(|b| Arc::new(RenderImage::new(vec![image::Frame::new(b)])));
                let _ = this.update(cx, |v, cx| {
                    let ic = store(v);
                    ic.pending.remove(&p);
                    if ic.map.len() > 1500 {
                        ic.map.clear();
                    }
                    ic.map.insert(p, img);
                    cx.notify();
                });
            })
            .detach();
        }
        None
    }
}

/// A program icon, or a fallback glyph.
pub(crate) fn icon_or(img_src: Option<Arc<RenderImage>>, fallback: &str, size: f32) -> AnyElement {
    match img_src {
        Some(i) => img(ImageSource::Render(i)).size(px(size)).flex_none().into_any_element(),
        None => div().size(px(size)).flex_none().flex().items_center().justify_center().child(icon(fallback, size * 0.7, MUTED)).into_any_element(),
    }
}

// ---- view -----------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Apps,
    Tasks,
    Services,
    Store,
}

pub struct StartupView {
    filter: Filter,
    open: Option<String>,
    icons: Icons,
}

fn kind_icon(k: Kind) -> &'static str {
    match k {
        Kind::Registry => "window",
        Kind::Folder => "folder",
        Kind::Task => "restart",
        Kind::Service => "gear",
        Kind::Store => "star",
    }
}

fn impact_color(i: Impact) -> u32 {
    match i {
        Impact::High => REC,
        Impact::Medium => 0xf0a23b,
        Impact::Low => OK,
        _ => FAINT,
    }
}

impl StartupView {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let mut seen = engine::SIGNAL.generation();
            loop {
                engine::SIGNAL.changed(seen).await;
                cx.background_executor().timer(Duration::from_millis(60)).await;
                seen = engine::SIGNAL.generation();
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        let s = engine::snapshot();
        if !s.scanned && !s.working() {
            engine::scan();
        }
        StartupView { filter: Filter::All, open: None, icons: Icons::default() }
    }

    fn shown(&self, e: &Entry) -> bool {
        match self.filter {
            Filter::All => true,
            Filter::Apps => matches!(e.source.kind(), Kind::Registry | Kind::Folder),
            Filter::Tasks => e.source.kind() == Kind::Task,
            Filter::Services => e.source.kind() == Kind::Service,
            Filter::Store => e.source.kind() == Kind::Store,
        }
    }

    fn boot_line(s: &StartupState) -> String {
        let mut parts = Vec::new();
        if s.boot.boot_time > 0 {
            parts.push(trf!("Last boot: %ls", fmt_local(s.boot.boot_time)));
        }
        if let Some(ms) = s.boot.boot_ms {
            let secs = (ms as f64 / 1000.0).round() as u64;
            if s.boot.measured_at > 0 && s.boot.measured_at.abs_diff(s.boot.boot_time) > 15 * 60 {
                parts.push(trf!("Boot took %d s (measured %ls)", secs, fmt_local(s.boot.measured_at)));
            } else {
                parts.push(trf!("Boot took %d s", secs));
            }
        } else if s.scanned && !s.boot.log_readable {
            parts.push(tr("Boot duration needs administrator rights to read"));
        }
        parts.join("  ·  ")
    }

    fn filters(&self, cx: &mut Context<Self>) -> Div {
        let mut row = hrow().gap(px(6.)).flex_wrap();
        for (f, label) in [(Filter::All, "All"), (Filter::Apps, "Apps"), (Filter::Tasks, "Scheduled tasks"), (Filter::Services, "Services"), (Filter::Store, "Store apps")] {
            row = row.child(chip(SharedString::from(format!("f-{label}")), t(label), self.filter == f).on_click(cx.listener(move |v, _, _, cx| {
                v.filter = f;
                cx.notify();
            })));
        }
        let win = settings::get_bool(KEY_WINDOWS_TASKS, false);
        row.child(div().flex_1()).child(
            hrow()
                .id("win-tasks")
                .gap(px(8.))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(rgb(MUTED))
                .child(t("Show Windows tasks"))
                .child(toggle(win))
                .on_click(move |_, _, _| {
                    settings::set_bool(KEY_WINDOWS_TASKS, !win);
                    engine::scan();
                }),
        )
    }

    fn impact_cell(e: &Entry) -> Div {
        let sub = if e.measured {
            trf!("measured %ls s", format!("{:.1}", e.impact_ms as f64 / 1000.0))
        } else if matches!(e.impact, Impact::Low | Impact::Medium | Impact::High) {
            tr("estimated")
        } else {
            String::new()
        };
        let d = div()
            .w(px(96.))
            .flex_none()
            .flex()
            .flex_col()
            .child(div().text_size(px(12.5)).text_color(rgb(impact_color(e.impact))).child(t(e.impact.label())))
            .when(!sub.is_empty(), |d| d.child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child(v(sub))));
        if i18n::rtl() {
            d.items_end()
        } else {
            d
        }
    }

    fn row(&mut self, i: usize, e: &Entry, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = e.id();
        let open = self.open.as_deref() == Some(id.as_str());
        let ic = self.icons.get(&e.program, cx, |v: &mut StartupView| &mut v.icons);
        let mut detail: Vec<String> = Vec::new();
        if !e.publisher.is_empty() {
            detail.push(e.publisher.clone());
        }
        if !e.note.is_empty() {
            detail.push(tr(e.note));
        }
        if e.missing {
            detail.push(tr("File not found"));
        }
        let id_click = id.clone();
        let mut row = row_shell(SharedString::from(format!("e-{i}")))
            .cursor_pointer()
            .when(!e.enabled, |d| d.opacity(0.6))
            .when(open, |d| d.bg(rgb(RAISE)))
            .child(icon_or(ic, kind_icon(e.source.kind()), 24.))
            .child(text_col(e.name.clone(), detail.join("  ·  ")))
            .child(Self::impact_cell(e))
            .on_click(cx.listener(move |v, _, _, cx| {
                v.open = if v.open.as_deref() == Some(id_click.as_str()) { None } else { Some(id_click.clone()) };
                cx.notify();
            }));
        if e.can_toggle {
            let (idt, on) = (id.clone(), e.enabled);
            row = row.child(
                div()
                    .id(SharedString::from(format!("tg-{i}")))
                    .flex_none()
                    .p(px(4.))
                    .when(busy, |d| d.opacity(0.4))
                    .child(toggle(on))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        if !busy {
                            engine::set_enabled(&idt, !on);
                        }
                    })),
            );
        } else if e.source.kind() == Kind::Service {
            let (ids, name) = (id.clone(), e.name.clone());
            row = row.child(button(SharedString::from(format!("man-{i}")), t("Set to Manual")).when(busy, |d| d.opacity(0.4)).on_click(cx.listener(
                move |_, _, window, cx| {
                    cx.stop_propagation();
                    if busy {
                        return;
                    }
                    let ids = ids.clone();
                    confirm(
                        window,
                        cx,
                        trf!("Set %ls to Manual?", name),
                        tr("It will start only when Windows or an app needs it. Needs administrator rights; you can undo it from History."),
                        tr("Set to Manual"),
                        move || engine::service_manual(&ids),
                    );
                },
            )));
        } else {
            row = row.child(div().w(px(40.)).flex_none());
        }
        let mut col = div().flex().flex_col().child(row);
        if open {
            col = col.child(self.details(i, e, busy, cx));
        }
        col.into_any_element()
    }

    fn details(&self, i: usize, e: &Entry, busy: bool, cx: &mut Context<Self>) -> Div {
        let rtl = i18n::rtl();
        let line = |label: &str, value: String| {
            hrow()
                .gap(px(8.))
                .items_start()
                .child(div().w(px(80.)).flex_none().text_size(px(11.5)).text_color(rgb(FAINT)).when(rtl, |d| d.text_right()).child(t(label)))
                .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(FG)).when(rtl, |d| d.text_right()).child(crate::rtl_text::para_auto(value)))
        };
        let mut d = div().flex().flex_col().gap(px(4.)).px(px(44.)).pb(px(10.)).pt(px(2.));
        if !e.command.is_empty() {
            d = d.child(line("Command", e.command.clone()));
        }
        d = d.child(line("Location", e.source.location()));
        if !e.publisher.is_empty() {
            d = d.child(line("Publisher", e.publisher.clone()));
        }
        let mut buttons = hrow().gap(px(8.)).pt(px(6.));
        if !e.program.is_empty() {
            let p = PathBuf::from(&e.program);
            buttons = buttons.child(button(SharedString::from(format!("loc-{i}")), t("Open file location")).on_click(move |_, _, _| reveal(&p)));
            let file = Path::new(&e.program).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
            if !file.is_empty() {
                buttons = buttons.child(button(SharedString::from(format!("web-{i}")), t("Search the web")).on_click(move |_, _, _| search_web(&file)));
            }
        }
        if e.can_delete {
            let (id, name, loc) = (e.id(), e.name.clone(), e.source.location());
            let what = match &e.source {
                Source::Run { .. } => tr("The registry value is removed. A copy is kept in History so you can undo it."),
                Source::Folder { .. } => tr("The file is moved out of the Startup folder. A copy is kept in History so you can undo it."),
                _ => tr("The scheduled task is deleted. Its definition is kept in History so you can undo it."),
            };
            buttons = buttons.child(div().flex_1()).child(
                button(SharedString::from(format!("del-{i}")), t("Delete…")).when(busy, |d| d.opacity(0.4)).on_click(cx.listener(move |_, _, window, cx| {
                    if busy {
                        return;
                    }
                    let id = id.clone();
                    confirm(window, cx, trf!("Delete %ls from startup?", name), format!("{loc}\n\n{what}"), tr("Delete"), move || engine::delete(&id));
                })),
            );
        }
        d.child(buttons)
    }

    fn history(&self, s: &StartupState) -> Div {
        let items: Vec<_> = s.journal.iter().filter(|j| !j.undone).take(15).collect();
        let mut d = div().flex().flex_col();
        if items.is_empty() {
            return d;
        }
        d = d.child(div().pt(px(16.)).pb(px(6.)).child(label(t("History"))));
        for (i, j) in items.into_iter().enumerate() {
            let id = j.id;
            let busy = s.working();
            d = d.child(
                row_shell(SharedString::from(format!("j-{i}")))
                    .child(icon("undo", 14., MUTED))
                    .child(text_col(format!("{}: {}", tr(&j.action), j.name), format!("{}  ·  {}", fmt_local(j.time), j.location)))
                    .child(button(SharedString::from(format!("undo-{i}")), t("Undo")).when(busy, |d| d.opacity(0.4)).on_click(move |_, _, _| {
                        if !busy {
                            engine::undo(id);
                        }
                    })),
            );
        }
        d
    }
}

impl Render for StartupView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = engine::snapshot();
        let win = settings::get_bool(KEY_WINDOWS_TASKS, false);
        let entries: Vec<Entry> = s.entries.iter().filter(|e| self.shown(e) && (win || !e.windows)).cloned().collect();
        let enabled = s.entries.iter().filter(|e| e.enabled).count();
        let high = s.entries.iter().filter(|e| e.enabled && e.impact == Impact::High).count();
        let mut list = div().flex().flex_col();
        for (i, e) in entries.iter().enumerate() {
            let busy = s.working();
            list = list.child(self.row(i, e, busy, cx));
        }
        if s.scanned && entries.is_empty() {
            list = list.child(note(tr("Nothing here starts with Windows")));
        }
        if !s.scanned {
            list = list.child(note(tr("Looking for startup apps…")));
        }
        let summary = if s.scanned { tf!("%d start with Windows, %d with high impact", enabled, high) } else { SharedString::default() };
        let rtl = i18n::rtl();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(20.))
            .font_family(ui_font())
            .child(
                hrow()
                    .justify_between()
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Startup apps")))
                    .child(button("refresh", t("Refresh")).child(icon("refresh", 12., FG)).when(s.working(), |d| d.opacity(0.4)).on_click(|_, _, _| engine::scan())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(rtl, |d| d.items_end())
                    .child(div().text_size(px(12.5)).text_color(rgb(FG)).child(summary))
                    .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(Self::boot_line(&s)))),
            )
            .child(self.filters(cx))
            .child(div().id("startup-body").flex_1().min_h_0().overflow_y_scroll().child(list).child(self.history(&s)))
            .child(
                hrow()
                    .gap(px(8.))
                    .pt(px(8.))
                    .border_t_1()
                    .border_color(rgb(LINE))
                    .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(s.status.clone())))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(t("Switching off works like Task Manager"))),
            )
    }
}
