//! Uninstaller view: installed desktop programs and Store apps (search, filter, sort), the
//! official uninstaller (confirmed; the silent command only when picked explicitly), then the
//! leftover checklist (nothing shared is pre-ticked; Recycle Bin + `.reg` backups) and the history
//! of removals. Logic lives in `kinora_tweaks::uninstall`; re-renders on its `SIGNAL`.
use super::clean::{hrow, note, row_shell, text_col};
use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, tf};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_clean::fsutil::fmt_size;
use kinora_productivity::search::icons;
use kinora_shell_core::{i18n, tr, trf};
use kinora_tweaks::leftovers::LKind;
use kinora_tweaks::programs::{Kind, Program};
use kinora_tweaks::uninstall::{self as engine, Phase, UView};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "uninstall", title: "Uninstaller", icon: "package", group: Group::Cleaning };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| UninstallView::new(window, cx)).into()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sort {
    Name,
    Size,
    Date,
    Publisher,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Desktop,
    Store,
}

pub struct UninstallView {
    search: Entity<TextField>,
    query: String,
    sort: Sort,
    filter: Filter,
    icons_polling: bool,
    _subs: Vec<Subscription>,
}

thread_local! {
    static ICONS: std::cell::RefCell<HashMap<String, Option<Arc<RenderImage>>>> = Default::default();
}

/// The program's icon once the shell icon loader has it (requests it otherwise).
fn icon_image(key: &str) -> Option<Option<Arc<RenderImage>>> {
    if key.is_empty() {
        return Some(None);
    }
    if let Some(v) = ICONS.with(|m| m.borrow().get(key).cloned()) {
        return Some(v);
    }
    let Some(loaded) = icons::get(key) else {
        icons::request(key);
        return None;
    };
    let img = loaded.and_then(|ic| {
        let buf = image::RgbaImage::from_raw(ic.width, ic.height, ic.bgra.clone())?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
    });
    ICONS.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 1500 {
            m.clear();
        }
        m.insert(key.to_owned(), img.clone());
    });
    Some(img)
}

fn checkbox(on: bool) -> Div {
    div()
        .size(px(16.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .border_color(rgb(if on { ZOOM } else { FAINT }))
        .when(on, |d| d.bg(rgb(ZOOM)).child(icon("check", 11., 0xffffff)))
}

fn wrap(text: String, size: f32, color: u32) -> Div {
    div().w_full().text_size(px(size)).text_color(rgb(color)).when(i18n::rtl(), |d| d.text_right()).child(para(text))
}

impl UninstallView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let mut seen = engine::SIGNAL.generation();
            loop {
                engine::SIGNAL.changed(seen).await;
                cx.background_executor().timer(Duration::from_millis(80)).await;
                seen = engine::SIGNAL.generation();
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        let search = cx.new(|cx| TextField::new_search("Search programs", window, cx));
        let sub = cx.subscribe(&search, |this: &mut Self, f, ev: &TextEvent, cx| {
            match ev {
                TextEvent::Cancel => f.update(cx, |f, cx| f.set_text(String::new(), cx)),
                TextEvent::Changed | TextEvent::Submit | TextEvent::Blur => {}
            }
            this.query = f.read(cx).text().to_owned();
            cx.notify();
        });
        let s = engine::snapshot();
        if !s.listed && !s.listing && s.phase == Phase::List {
            engine::list();
        }
        UninstallView { search, query: String::new(), sort: Sort::Name, filter: Filter::All, icons_polling: false, _subs: vec![sub] }
    }

    /// Redraw while icons arrive (only while some are missing, stops when they stop coming).
    fn poll_icons(&mut self, cx: &mut Context<Self>) {
        if self.icons_polling {
            return;
        }
        self.icons_polling = true;
        cx.spawn(async move |this, cx| {
            let mut seen = icons::generation();
            let mut idle = 0;
            while idle < 15 {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let g = icons::generation();
                if g != seen {
                    seen = g;
                    idle = 0;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        return;
                    }
                } else {
                    idle += 1;
                }
            }
            let _ = this.update(cx, |v, _| v.icons_polling = false);
        })
        .detach();
    }

    fn visible<'a>(&self, s: &'a UView) -> Vec<&'a Program> {
        let q = self.query.trim().to_lowercase();
        let mut v: Vec<&Program> = s
            .programs
            .iter()
            .filter(|p| match self.filter {
                Filter::All => true,
                Filter::Desktop => p.kind == Kind::Desktop,
                Filter::Store => p.kind == Kind::Store,
            })
            .filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q) || p.publisher.to_lowercase().contains(&q))
            .collect();
        match self.sort {
            Sort::Name => {}
            Sort::Size => v.sort_by_key(|p| std::cmp::Reverse(p.size)),
            Sort::Date => v.sort_by(|a, b| b.date.cmp(&a.date)),
            Sort::Publisher => v.sort_by_key(|p| (p.publisher.to_lowercase(), p.name.to_lowercase())),
        }
        v
    }

    fn uninstall_clicked(p: &Program, window: &mut Window, cx: &mut Context<Self>) {
        let mut detail = vec![format!("{}  {}", p.publisher, p.version).trim().to_string()];
        detail.push(match p.kind {
            Kind::Store => tr("The app is removed for your account by Windows."),
            Kind::Desktop => tr("Runs the program's own uninstaller. Afterwards Kinora shows leftovers to review; nothing else is deleted without your confirmation."),
        });
        if p.driver {
            detail.push(tr("This looks like a hardware driver. Remove it only if you know the device no longer needs it; Kinora does not look for driver leftovers."));
        }
        let quiet = p.kind == Kind::Desktop && !p.quiet.is_empty();
        let mut buttons = vec![PromptButton::ok(tr("Uninstall"))];
        if quiet {
            buttons.push(PromptButton::new(tr("Uninstall silently")));
        }
        buttons.push(PromptButton::cancel(tr("Cancel")));
        let rx = window.prompt(PromptLevel::Warning, &trf!("Uninstall %ls?", p.name), Some(&detail.join("\n\n")), &buttons, cx);
        let id = p.id.clone();
        cx.spawn(async move |_, _| match rx.await {
            Ok(0) => engine::uninstall(&id, false),
            Ok(1) if quiet => engine::uninstall(&id, true),
            _ => {}
        })
        .detach();
    }

    fn program_row(&mut self, i: usize, p: &Program, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        let ic = match icon_image(&p.icon) {
            Some(Some(im)) => img(ImageSource::Render(im)).size(px(28.)).flex_none().into_any_element(),
            Some(None) => div().size(px(28.)).flex_none().flex().items_center().justify_center().child(icon("package", 18., MUTED)).into_any_element(),
            None => {
                self.poll_icons(cx);
                div().size(px(28.)).flex_none().into_any_element()
            }
        };
        let mut detail: Vec<String> = Vec::new();
        if !p.publisher.is_empty() {
            detail.push(p.publisher.clone());
        }
        if !p.version.is_empty() {
            detail.push(p.version.clone());
        }
        if !p.date.is_empty() {
            detail.push(p.date.clone());
        }
        if p.kind == Kind::Store {
            detail.push(tr("Store app"));
        }
        let pp = p.clone();
        row_shell(SharedString::from(format!("prog-{i}")))
            .child(ic)
            .child(text_col(p.name.clone(), detail.join("  ·  ")))
            .child(div().flex_none().text_size(px(12.)).text_color(rgb(MUTED)).child(if p.size > 0 { fmt_size(p.size) } else { String::new() }))
            .child(button(SharedString::from(format!("prog-un-{i}")), tr("Uninstall")).when(busy, |d| d.opacity(0.4)).on_click(cx.listener(move |_, _, window, cx| {
                if engine::snapshot().phase == Phase::List {
                    Self::uninstall_clicked(&pp, window, cx);
                }
            })))
            .into_any_element()
    }

    fn list_body(&mut self, s: &UView, cx: &mut Context<Self>) -> Div {
        let busy = s.phase != Phase::List;
        let progs = self.visible(s);
        let mut list = div().flex().flex_col();
        if s.listing && s.programs.is_empty() {
            list = list.child(note(tr("Reading installed programs…")));
        } else if progs.is_empty() {
            list = list.child(note(tr("No programs match")));
        }
        let rows: Vec<Program> = progs.into_iter().cloned().collect();
        for (i, p) in rows.iter().enumerate() {
            let row = self.program_row(i, p, busy, cx);
            list = list.child(row);
        }
        if !s.history.is_empty() {
            list = list.child(div().pt(px(16.)).pb(px(4.)).px(px(10.)).child(label(tr("Recent leftover cleanups"))));
            for (i, h) in s.history.iter().take(10).enumerate() {
                let date = kinora_tweaks::programs::date_from_ticks((h.at + 11_644_473_600) * 10_000_000);
                let mut row = row_shell(SharedString::from(format!("hist-{i}")))
                    .child(icon("undo", 14., MUTED))
                    .child(text_col(h.program.clone(), format!("{date}  ·  {}", trf!("%d items removed", h.removed.len()))));
                if !h.backup_dir.is_empty() {
                    row = row.child(button(SharedString::from(format!("hist-reg-{i}")), tr("Restore registry keys")).on_click(cx.listener(move |_, _, window, cx| {
                        super::clean::confirm(
                            window,
                            cx,
                            tr("Restore the registry keys from the backup?"),
                            tr("The keys removed as leftovers are imported again from their .reg backup."),
                            tr("Restore"),
                            move || engine::restore_registry(i),
                        );
                    })));
                }
                row = row.child(button(SharedString::from(format!("hist-bin-{i}")), tr("Recycle Bin")).on_click(|_, _, _| engine::open_recycle_bin()));
                list = list.child(row);
            }
        }
        list
    }

    fn leftovers_body(&self, s: &UView, cx: &mut Context<Self>) -> Div {
        let name = s.current.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let mut d = div().flex().flex_col().gap(px(4.));
        if s.still_installed {
            return d.child(wrap(s.status.clone(), 13., FG)).child(
                hrow()
                    .gap(px(8.))
                    .pt(px(8.))
                    .child(primary_button("recheck", tr("Check again")).on_click(|_, _, _| engine::recheck()))
                    .child(button("scan-anyway", tr("Look for leftovers anyway")).on_click(|_, _, _| engine::scan_anyway()))
                    .child(button("back", tr("Back to the list")).on_click(|_, _, _| engine::close())),
            );
        }
        d = d.child(div().pb(px(6.)).child(wrap(trf!("Leftovers of %ls", name), 14., FG)));
        if s.leftovers.is_empty() {
            d = d.child(note(tr("Nothing left behind.")));
        } else {
            d = d.child(note(tr("Ticked items are safe to remove. Unticked ones may belong to other programs: check before ticking them. Files go to the Recycle Bin; registry keys are backed up first.")));
        }
        for (i, l) in s.leftovers.iter().enumerate() {
            let kind_icon = match l.kind {
                LKind::Folder => "folder",
                LKind::File => "link",
                LKind::Key => "sliders",
            };
            let mut detail = tr(&l.note);
            if l.admin {
                detail = format!("{detail}  ·  {}", tr("Administrator"));
            }
            let checked = l.checked;
            d = d.child(
                row_shell(SharedString::from(format!("left-{i}")))
                    .cursor_pointer()
                    .when(!checked, |r| r.opacity(0.7))
                    .child(checkbox(checked))
                    .child(icon(kind_icon, 14., MUTED))
                    .child(text_col(l.display(), detail))
                    .child(div().flex_none().text_size(px(12.)).text_color(rgb(FG)).child(if l.bytes > 0 { fmt_size(l.bytes) } else if l.kind == LKind::Key { tr("Registry") } else { String::new() }))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        engine::toggle(i);
                        cx.notify();
                    })),
            );
        }
        d
    }

    fn leftovers_footer(&self, s: &UView, cx: &mut Context<Self>) -> Div {
        let (n, bytes) = s.selected();
        let working = s.phase == Phase::Deleting;
        hrow()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).when(!s.leftovers.is_empty(), |d| d.child(tf!("%d selected, %ls", n, fmt_size(bytes)))))
            .child(button("done", tr("Done")).when(working, |d| d.opacity(0.4)).on_click(|_, _, _| {
                if engine::snapshot().phase != Phase::Deleting {
                    engine::close();
                }
            }))
            .when(!s.leftovers.is_empty(), |d| {
                d.child(primary_button("remove-left", tr("Remove selected")).when(n == 0 || working, |d| d.opacity(0.4)).on_click(cx.listener(move |_, _, window, cx| {
                    let s = engine::snapshot();
                    let (n, bytes) = s.selected();
                    if n == 0 || s.phase != Phase::Leftovers {
                        return;
                    }
                    let mut lines: Vec<String> = s.leftovers.iter().filter(|l| l.checked).take(12).map(|l| format!("• {}", l.display())).collect();
                    if n > 12 {
                        lines.push(trf!("…and %d more", n - 12));
                    }
                    lines.push(String::new());
                    lines.push(tr("Files and folders go to the Recycle Bin. Registry keys are saved as .reg files before they are deleted."));
                    if s.leftovers.iter().any(|l| l.checked && l.admin) {
                        lines.push(tr("Windows will ask for administrator rights once."));
                    }
                    super::clean::confirm(window, cx, trf!("Remove %d leftovers (%ls)?", n, fmt_size(bytes)), lines.join("\n"), tr("Remove"), engine::delete_selected);
                })))
            })
    }
}

impl Render for UninstallView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = engine::snapshot();
        let in_list = s.phase == Phase::List;
        let mut header = hrow().justify_between().gap(px(10.)).child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Uninstaller")));
        if in_list {
            let mut chips = hrow().gap(px(6.));
            for (i, (f, label_text)) in [(Filter::All, "All"), (Filter::Desktop, "Desktop programs"), (Filter::Store, "Store apps")].into_iter().enumerate() {
                chips = chips.child(chip(SharedString::from(format!("flt-{i}")), tr(label_text), self.filter == f).on_click(cx.listener(move |v, _, _, cx| {
                    v.filter = f;
                    cx.notify();
                })));
            }
            header = header.child(chips);
        }

        let mut tools = hrow().gap(px(8.));
        if in_list {
            let mut sorts = hrow().gap(px(6.)).child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(t("Sort:")));
            for (i, (so, l)) in [(Sort::Name, "Name"), (Sort::Size, "Size"), (Sort::Date, "Date"), (Sort::Publisher, "Publisher")].into_iter().enumerate() {
                sorts = sorts.child(chip(SharedString::from(format!("sort-{i}")), tr(l), self.sort == so).on_click(cx.listener(move |v, _, _, cx| {
                    v.sort = so;
                    cx.notify();
                })));
            }
            tools = tools
                .child(div().flex_1().min_w(px(160.)).child(self.search.clone()))
                .child(sorts)
                .child(icon_button("refresh", "refresh", 13.).when(s.listing, |d| d.opacity(0.4)).on_click(|_, _, _| engine::list()));
        }

        let count = self.visible(&s).len();
        let status_text = if in_list && s.status.is_empty() { trf!("%d programs", count) } else { s.status.clone() };
        let status = hrow().gap(px(8.)).child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).child(para(status_text)));

        let body: Div = match s.phase {
            Phase::List => self.list_body(&s, cx),
            Phase::Running => div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(10.))
                .child(wrap(s.status.clone(), 14., FG))
                .child(note(tr("Finish the steps in the uninstaller's own window. Kinora waits for it and then looks for leftovers.")))
                .child(hrow().child(button("finished", tr("The uninstaller has finished")).on_click(|_, _, _| engine::finished_waiting()))),
            Phase::Scanning | Phase::Deleting => div().p(px(10.)).child(wrap(s.status.clone(), 13., FG)),
            Phase::Leftovers => self.leftovers_body(&s, cx),
        };
        let footer = if s.phase == Phase::Leftovers || s.phase == Phase::Deleting {
            Some(self.leftovers_footer(&s, cx))
        } else {
            None
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(20.))
            .font_family(ui_font())
            .child(header)
            .when(in_list, |d| d.child(tools))
            .child(status)
            .child(div().id("uninstall-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .when_some(footer, |d, f| d.child(div().pt(px(8.)).border_t_1().border_color(rgb(LINE)).child(f)))
    }
}
