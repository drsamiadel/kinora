//! Cleaner tool view: Cleanup (safe categories with sizes, scan / clean, schedule), Big items
//! (each action confirmed) and Developer (roots picker, build folders with checkboxes, git
//! worktrees). Logic and state live in `kinora_clean::engine`; this view renders a snapshot
//! and re-renders when `engine::SIGNAL` changes (no polling while idle).
use super::{Group, ToolInfo};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_clean::categories::categories;
use kinora_clean::engine::{self, CleanState};
use kinora_clean::fsutil::{fmt_date, fmt_size};
use kinora_clean::module as cmod;
use crate::rtl_text::{self, t, tf, v};
use kinora_shell_core::{i18n, settings, tr, trf};
use std::path::PathBuf;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "clean", title: "Cleaner", icon: "trash", group: Group::Cleaning };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(CleanView::new).into()
}

pub struct CleanView {
    tab: usize,
}

/// Horizontal row that mirrors in RTL.
pub(crate) fn hrow() -> Div {
    let d = div().flex().items_center();
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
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

pub(crate) fn title_text(t: impl Into<SharedString>) -> Div {
    div().text_size(px(13.)).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(t))
}

pub(crate) fn detail_text(t: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(t))
}

fn section(t: impl Into<SharedString>) -> Div {
    div().pt(px(14.)).pb(px(6.)).child(label(t))
}

/// A muted paragraph (may wrap). Pass the logical text (`tr`, not `t`): RTL lines are reordered
/// after wrapping.
pub(crate) fn note(t: impl Into<SharedString>) -> Div {
    div().py(px(6.)).text_size(px(12.)).text_color(rgb(MUTED)).when(i18n::rtl(), |d| d.text_right()).child(rtl_text::para(t))
}

pub(crate) fn row_shell(id: impl Into<ElementId>) -> Stateful<Div> {
    let d = div().id(id).flex().items_center().gap(px(10.)).px(px(10.)).py(px(7.)).rounded(px(8.)).hover(|s| s.bg(rgb(RAISE)));
    if i18n::rtl() {
        d.flex_row_reverse()
    } else {
        d
    }
}

pub(crate) fn text_col(title: impl Into<SharedString>, detail: impl Into<SharedString>) -> Div {
    let d = div().flex_1().min_w_0().flex().flex_col().gap(px(1.)).child(title_text(title)).child(detail_text(detail));
    if i18n::rtl() {
        d.items_end()
    } else {
        d
    }
}

/// Ask before something destructive; run `then` on "yes".
pub(crate) fn confirm<V: 'static>(window: &mut Window, cx: &mut Context<V>, msg: String, detail: String, yes: String, then: impl FnOnce() + 'static) {
    let rx = window.prompt(PromptLevel::Warning, &msg, Some(&detail), &[PromptButton::ok(yes), PromptButton::cancel(tr("Cancel"))], cx);
    cx.spawn(async move |_, _| {
        if let Ok(0) = rx.await {
            then();
        }
    })
    .detach();
}

fn last_run_text() -> String {
    let secs: i64 = settings::get_str("cleaner.lastRun", "0").trim().parse().unwrap_or(0);
    if secs <= 0 {
        return String::new();
    }
    let ft = 116_444_736_000_000_000u64 + secs as u64 * 10_000_000;
    trf!("Last cleanup: %ls", fmt_date(ft))
}

impl CleanView {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            let mut seen = engine::SIGNAL.generation();
            loop {
                engine::SIGNAL.changed(seen).await;
                // coalesce bursts (streamed scan results) into one render
                cx.background_executor().timer(Duration::from_millis(80)).await;
                seen = engine::SIGNAL.generation();
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        let s = engine::snapshot();
        if !s.scanned && !s.working() && s.stats.is_empty() {
            engine::scan_categories();
        }
        CleanView { tab: 0 }
    }

    // ---- Cleanup ---------------------------------------------------------------------------------

    fn size_text(s: &CleanState, id: &str) -> (String, bool) {
        let Some(st) = s.stats.get(id) else { return (if s.working() { "…".into() } else { String::new() }, false) };
        if s.cleaned.contains(id) {
            return (trf!("Freed %ls", fmt_size(st.bytes)), true);
        }
        if st.unknown && st.bytes == 0 {
            return (tr("Size unknown"), false);
        }
        if st.denied && st.bytes == 0 {
            return (tr("Needs admin"), false);
        }
        (fmt_size(st.bytes), false)
    }

    fn cleanup(&self, s: &CleanState, cx: &mut Context<Self>) -> Div {
        let mut list = div().flex().flex_col();
        for c in categories() {
            let on = c.enabled();
            let key = c.key();
            let mut title = tr(c.label);
            if c.admin {
                title.push_str("  🛡");
            }
            let hint = if c.id == "downloads" {
                trf!("Moves files older than %d days from Downloads to the Recycle Bin", engine::download_days())
            } else {
                tr(c.hint)
            };
            let (size, accent) = Self::size_text(s, c.id);
            list = list.child(
                row_shell(SharedString::from(format!("cat-{}", c.id)))
                    .cursor_pointer()
                    .when(!on, |d| d.opacity(0.55))
                    .child(checkbox(on))
                    .child(text_col(title, hint))
                    .child(div().flex_none().text_size(px(12.5)).text_color(rgb(if accent { OK } else { FG })).child(v(size)))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        settings::set_bool(&key, !on);
                        cx.notify();
                    })),
            );
        }
        list = list.child(note(tr("🛡 Needs administrator rights (one UAC prompt). Big items and developer folders are never cleaned automatically.")));
        list.child(self.schedule(cx))
    }

    fn schedule(&self, cx: &mut Context<Self>) -> Div {
        let mode = settings::get_int("cleaner.schedule", 0);
        let modes = ["Off", "At startup", "Daily", "Weekly", "Every N days"];
        let mut chips = hrow().gap(px(6.)).flex_wrap();
        for (i, m) in modes.iter().enumerate() {
            chips = chips.child(chip(SharedString::from(format!("sched-{i}")), tr(m), mode == i as i32).on_click(cx.listener(move |_, _, _, cx| {
                settings::set_int("cleaner.schedule", i as i32);
                cx.notify();
            })));
        }
        let mut d = div().flex().flex_col().gap(px(6.)).child(section(tr("Schedule"))).child(chips);
        if mode == 4 {
            let n = settings::get_int("cleaner.everyDays", 3).clamp(2, 60);
            d = d.child(
                hrow()
                    .gap(px(8.))
                    .text_size(px(12.5))
                    .text_color(rgb(FG))
                    .child(t("Every"))
                    .child(icon_button("every-minus", "minus", 12.).on_click(cx.listener(move |_, _, _, cx| {
                        settings::set_int("cleaner.everyDays", (n - 1).max(2));
                        cx.notify();
                    })))
                    .child(div().min_w(px(22.)).flex().justify_center().child(n.to_string()))
                    .child(icon_button("every-plus", "plus", 12.).on_click(cx.listener(move |_, _, _, cx| {
                        settings::set_int("cleaner.everyDays", (n + 1).min(60));
                        cx.notify();
                    })))
                    .child(t("days")),
            );
        }
        d = d.child(note(tr("Automatic runs use only the safe categories, run in the background and wait while a game is running.")));
        let task = settings::get_int("cleaner.adminTask", 0);
        let mut buttons = hrow().gap(px(8.));
        if mode != 0 && task == 0 && cmod::any_scheduled_admin() {
            buttons = buttons.child(button("task-allow", tr("Allow automatic admin cleaning")).on_click(|_, _, _| cmod::register_task()));
        }
        if cmod::task_outdated() {
            buttons = buttons.child(button("task-update", tr("Update automatic admin cleaning")).on_click(|_, _, _| cmod::register_task()));
        }
        if task != 0 {
            buttons = buttons.child(button("task-remove", tr("Remove automatic admin cleaning")).on_click(|_, _, _| cmod::remove_task()));
        }
        d.child(buttons)
    }

    fn cleanup_footer(&self, s: &CleanState, cx: &mut Context<Self>) -> Div {
        let working = s.working();
        let mut info = div().flex_1().min_w_0().flex().flex_col().gap(px(1.));
        if s.scanned {
            info = info.child(div().text_size(px(12.5)).text_color(rgb(FG)).child(tf!("Selected: %ls", fmt_size(s.selected_bytes()))));
        }
        info = info.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(last_run_text())));
        hrow()
            .gap(px(8.))
            .child(info)
            .child(button("scan", tr("Scan")).when(working, |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
                engine::scan_categories();
                cx.notify();
            })))
            .child(primary_button("clean", tr("Clean now")).when(working, |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
                engine::clean_now();
                cx.notify();
            })))
    }

    // ---- Big items -------------------------------------------------------------------------------

    fn big(&self, s: &CleanState, cx: &mut Context<Self>) -> Div {
        let working = s.working();
        let mut list = div().flex().flex_col().child(section(tr("Big items")));
        if s.big.is_empty() {
            list = list.child(note(if s.big_scanned {
                tr("Nothing big found")
            } else {
                tr("Scan to find WSL disks, AI-tool worktrees, the hibernation file, Docker data and empty files in drive roots.")
            }));
        }
        for (i, it) in s.big.iter().enumerate() {
            let mut detail = if it.status.is_empty() { it.detail.clone() } else { it.status.clone() };
            let date = fmt_date(it.modified);
            if it.status.is_empty() && !date.is_empty() {
                detail = format!("{}  ·  {detail}", trf!("Modified %ls", date));
            }
            let right = if it.kind == kinora_clean::bigitems::BigKind::Empty {
                trf!("%d files", it.files.len())
            } else if it.bytes > 0 {
                fmt_size(it.bytes)
            } else {
                String::new()
            };
            let mut row = row_shell(SharedString::from(format!("big-{i}")))
                .when(it.done, |d| d.opacity(0.55))
                .child(text_col(it.title.clone(), detail))
                .child(div().flex_none().text_size(px(12.5)).text_color(rgb(FG)).child(right));
            if !it.done && !working {
                let (title, action, size, path) = (it.title.clone(), tr(it.action()), it.bytes, it.path.display().to_string());
                row = row.child(button(SharedString::from(format!("big-act-{i}")), action.clone()).on_click(cx.listener(move |_, _, window, cx| {
                    let detail = if size == 0 { path.clone() } else { format!("{path}\n{}", fmt_size(size)) };
                    confirm(window, cx, format!("{action}: {title}?"), detail, action.clone(), move || {
                        engine::act_big(i);
                    });
                })));
            }
            list = list.child(row);
        }
        list = list.child(
            hrow()
                .justify_between()
                .child(section(tr("Duplicate files (50 MB or larger)")))
                .child(button("dups", tr("Find duplicates")).when(working, |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
                    engine::scan_dups();
                    cx.notify();
                }))),
        );
        if s.dups.is_empty() {
            list = list.child(note(if s.dup_scanned {
                tr("No duplicates found")
            } else {
                tr("Report only: nothing is deleted. Searches the developer folders, or your user folder.")
            }));
        }
        for (i, g) in s.dups.iter().enumerate() {
            let detail = g.files.iter().take(4).map(|f| f.display().to_string()).collect::<Vec<_>>().join("  ·  ");
            let first = g.files[0].clone();
            list = list.child(
                row_shell(SharedString::from(format!("dup-{i}")))
                    .cursor_pointer()
                    .child(icon("copy", 14., MUTED))
                    .child(text_col(g.title(), detail))
                    .child(div().flex_none().text_size(px(12.5)).text_color(rgb(FG)).child(tf!("%ls wasted", fmt_size(g.wasted()))))
                    .on_click(move |_, _, _| kinora_clean::fsutil::reveal(&first)),
            );
        }
        list
    }

    // ---- Developer -------------------------------------------------------------------------------

    fn add_roots(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: true, prompt: Some(tr("Add folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let mut roots = engine::dev_roots();
                for p in paths {
                    if !roots.iter().any(|r| r.as_os_str().eq_ignore_ascii_case(p.as_os_str())) {
                        roots.push(p);
                    }
                }
                engine::set_dev_roots(&roots);
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    fn dev(&self, s: &CleanState, cx: &mut Context<Self>) -> Div {
        let working = s.working();
        let roots = engine::dev_roots();
        let mut chips = hrow().gap(px(6.)).flex_wrap();
        for (i, r) in roots.iter().enumerate() {
            let rr: Vec<PathBuf> = roots.clone();
            chips = chips.child(
                hrow()
                    .gap(px(4.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .bg(rgb(RAISE))
                    .text_size(px(12.))
                    .text_color(rgb(FG))
                    .child(v(r.display().to_string()))
                    .child(icon_button(SharedString::from(format!("root-x-{i}")), "x", 10.).on_click(cx.listener(move |_, _, _, cx| {
                        let mut v = rr.clone();
                        v.remove(i);
                        engine::set_dev_roots(&v);
                        cx.notify();
                    }))),
            );
        }
        chips = chips.child(button("root-add", tr("Add folder…")).child(icon("plus", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.add_roots(cx))));
        let mut list = div().flex().flex_col().child(section(tr("Folders to scan"))).child(chips).when(roots.is_empty(), |d| {
            d.child(note(tr(
                "Add folders to scan (for example I:\\). Build folders inside Visual Studio, toolchain, virtualenv, vendor or git-tracked folders are never touched.",
            )))
        });

        let mut last_project = PathBuf::new();
        for (i, d) in s.dev.iter().enumerate() {
            if d.project != last_project {
                last_project = d.project.clone();
                let proj = d.project.clone();
                let all = s.dev.iter().filter(|x| x.project == d.project && !x.done).all(|x| x.checked);
                list = list.child(
                    hrow()
                        .id(SharedString::from(format!("proj-{i}")))
                        .gap(px(8.))
                        .pt(px(12.))
                        .pb(px(4.))
                        .px(px(10.))
                        .cursor_pointer()
                        .child(checkbox(all))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(MUTED))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(v(proj.display().to_string())),
                        )
                        .on_click(cx.listener(move |_, _, _, cx| {
                            engine::set_project_checked(&proj, !all);
                            cx.notify();
                        })),
                );
            }
            let mut det = d.status.clone();
            if det.is_empty() {
                det = trf!("%d files", d.files);
                let date = fmt_date(d.newest);
                if !date.is_empty() {
                    det = format!("{det}  ·  {}", trf!("Modified %ls", date));
                }
                if d.cmake {
                    det = format!("{det}  ·  {}", tr("CMake build folder, tick to include"));
                }
            }
            let (checked, done) = (d.checked, d.done);
            list = list.child(
                row_shell(SharedString::from(format!("dev-{i}")))
                    .cursor_pointer()
                    .when(done || !checked, |r| r.opacity(0.55))
                    .when(!done, |r| r.child(checkbox(checked)))
                    .when(done, |r| r.child(icon("check", 14., OK)))
                    .child(text_col(d.name.clone(), det))
                    .child(div().flex_none().text_size(px(12.5)).text_color(rgb(FG)).child(fmt_size(d.bytes)))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if !done {
                            engine::set_dev_checked(i, !checked);
                            cx.notify();
                        }
                    })),
            );
        }
        if s.dev_scanned && s.dev.is_empty() && !working {
            list = list.child(note(tr("No build folders found")));
        }
        if !s.worktrees.is_empty() {
            list = list.child(section(tr("Git worktrees")));
            for (i, w) in s.worktrees.iter().enumerate() {
                let detail = if !w.status.is_empty() {
                    w.status.clone()
                } else {
                    let mut t = format!("{}  ·  {}", w.branch, w.repo.display());
                    if w.prunable {
                        t = format!("{t}  ·  {}", tr("folder is missing"));
                    }
                    if w.locked {
                        t = format!("{t}  ·  {}", tr("Locked worktree, skipped"));
                    }
                    t
                };
                let mut row = row_shell(SharedString::from(format!("wt-{i}")))
                    .when(w.done || w.locked, |r| r.opacity(0.55))
                    .child(text_col(w.path.display().to_string(), detail))
                    .child(div().flex_none().text_size(px(12.5)).text_color(rgb(FG)).child(if w.bytes > 0 { fmt_size(w.bytes) } else { String::new() }));
                if !w.done && !w.locked && !working {
                    let action = if w.prunable { tr("Prune") } else { tr("Remove") };
                    let path = w.path.display().to_string();
                    let branch = w.branch.clone();
                    row = row.child(button(SharedString::from(format!("wt-act-{i}")), action.clone()).on_click(cx.listener(move |_, _, window, cx| {
                        confirm(window, cx, format!("{action}: {path}?"), branch.clone(), action.clone(), move || {
                            engine::remove_worktree(i);
                        });
                    })));
                }
                list = list.child(row);
            }
        }
        list
    }

    fn dev_footer(&self, s: &CleanState, cx: &mut Context<Self>) -> Div {
        let working = s.working();
        let (n, bytes) = s.dev_selected();
        hrow()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).when(!s.dev.is_empty(), |d| d.child(tf!("%d selected, %ls", n, fmt_size(bytes)))))
            .child(button("dev-scan", tr("Scan")).when(working, |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
                engine::scan_dev();
                cx.notify();
            })))
            .child(primary_button("dev-delete", tr("Delete selected")).when(working || n == 0, |d| d.opacity(0.4)).on_click(cx.listener(move |_, _, window, cx| {
                let snap = engine::snapshot();
                let (n, bytes) = snap.dev_selected();
                if n == 0 || snap.working() {
                    return;
                }
                let detail = if settings::get_bool("cleaner.devRecycle", true) {
                    tr("Small build folders go to the Recycle Bin; node_modules and caches are deleted permanently.")
                } else {
                    tr("They are deleted permanently.")
                };
                confirm(window, cx, trf!("Delete %d folders (%ls)?", n, fmt_size(bytes)), detail, tr("Delete"), || {
                    engine::delete_dev_selected();
                });
            })))
    }

    fn big_footer(&self, s: &CleanState, cx: &mut Context<Self>) -> Div {
        hrow().gap(px(8.)).child(div().flex_1()).child(primary_button("big-scan", tr("Scan")).when(s.working(), |d| d.opacity(0.4)).on_click(cx.listener(|_, _, _, cx| {
            engine::scan_big();
            cx.notify();
        })))
    }
}

impl Render for CleanView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = engine::snapshot();
        let tabs = ["Cleanup", "Big items", "Developer"];
        let mut tab_row = hrow().gap(px(6.));
        for (i, t) in tabs.iter().enumerate() {
            tab_row = tab_row.child(chip(SharedString::from(format!("tab-{i}")), tr(t), self.tab == i).on_click(cx.listener(move |v, _, _, cx| {
                v.tab = i;
                cx.notify();
            })));
        }
        let body = match self.tab {
            0 => self.cleanup(&s, cx),
            1 => self.big(&s, cx),
            _ => self.dev(&s, cx),
        };
        let footer = match self.tab {
            0 => self.cleanup_footer(&s, cx),
            1 => self.big_footer(&s, cx),
            _ => self.dev_footer(&s, cx),
        };
        let progress = s.progress;
        let status_bar = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .when(s.working(), |d| {
                d.child(
                    div().relative().h(px(3.)).w_full().rounded_full().bg(rgb(LINE)).child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .h_full()
                            .rounded_full()
                            .bg(rgb(ZOOM))
                            .w(if progress >= 0.0 { relative(progress.clamp(0.0, 1.0)) } else { relative(0.25) }),
                    ),
                )
            })
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(s.status.clone())))
                    .when(s.working(), |d| d.child(button("cancel", tr("Cancel")).on_click(|_, _, _| engine::cancel()))),
            );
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
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Cleaner")))
                    .child(tab_row),
            )
            .child(status_bar)
            .child(div().id("clean-body").flex_1().min_h_0().overflow_y_scroll().child(body))
            .child(div().pt(px(8.)).border_t_1().border_color(rgb(LINE)).child(footer))
    }
}
