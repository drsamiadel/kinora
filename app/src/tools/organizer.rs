//! Downloads organizer view: folder rules (by type and / or month, a chosen target per type,
//! types left alone, "clean files older than N days"), a preview of what would move, run now,
//! undo, and the "organize new downloads automatically" switch (watcher threads live in
//! `kinora_files::organizer`).

use super::ui_rows::{hrow, note, row_shell, text_col};
use super::rename::{caption, checkbox, page_head, panel, rtl, small, status_line, stepper, watch_signal, when_text};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_files::fsx::{self, file_name, fmt_size};
use kinora_files::organizer::{self, Category, FolderRule, Plan, Run, CATEGORIES};
use kinora_shell_core::{settings, tr, trf};
use std::path::Path;
use std::time::SystemTime;

pub const INFO: ToolInfo = ToolInfo { id: "organizer", title: "Downloads organizer", icon: "organize", group: Group::Developer };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(OrganizerView::new).into()
}

pub struct OrganizerView {
    rules: Vec<FolderRule>,
    sel: usize,
    plan: Option<Plan>,
    planning: bool,
    busy: bool,
    msg: Option<(String, bool)>,
    last: Option<Run>,
    scroll: ScrollHandle,
}

fn rel(p: &Path, base: &Path) -> String {
    match p.strip_prefix(base) {
        Ok(r) => r.display().to_string(),
        Err(_) => p.display().to_string(),
    }
}

/// Up to this many rows per list in the preview (the counts are always complete).
const SHOW: usize = 200;

impl OrganizerView {
    fn new(cx: &mut Context<Self>) -> Self {
        watch_signal(cx, |v: &mut OrganizerView, cx| {
            v.last = organizer::last_run(&organizer::journal_path());
            cx.notify();
        });
        let rules = organizer::load_config();
        OrganizerView { rules, sel: 0, plan: None, planning: false, busy: false, msg: None, last: organizer::last_run(&organizer::journal_path()), scroll: ScrollHandle::new() }
    }

    fn change(&mut self, f: impl FnOnce(&mut FolderRule), cx: &mut Context<Self>) {
        if let Some(r) = self.rules.get_mut(self.sel) {
            f(r);
        }
        organizer::save_config(&self.rules);
        self.plan = None;
        cx.notify();
    }

    fn add_folder(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Add folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    for p in paths {
                        if let Some(i) = v.rules.iter().position(|r| fsx::same_path(&r.folder, &p)) {
                            v.sel = i;
                        } else {
                            v.rules.push(FolderRule::for_folder(p));
                            v.sel = v.rules.len() - 1;
                        }
                    }
                    organizer::save_config(&v.rules);
                    v.plan = None;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn pick_target(&mut self, cat: Category, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    let _ = this.update(cx, |v, cx| {
                        v.change(
                            |r| {
                                r.targets.insert(cat, p);
                            },
                            cx,
                        )
                    });
                }
            }
        })
        .detach();
    }

    fn preview(&mut self, cx: &mut Context<Self>) {
        let Some(rule) = self.rules.get(self.sel).cloned() else { return };
        self.planning = true;
        self.msg = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let plan = cx.background_executor().spawn(async move { organizer::plan(&rule, SystemTime::now(), None, true) }).await;
            let _ = this.update(cx, |v, cx| {
                v.planning = false;
                v.plan = Some(plan);
                cx.notify();
            });
        })
        .detach();
    }

    /// Ask first when old files would go to the Recycle Bin.
    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = &self.plan else { return };
        if plan.is_empty() || self.busy {
            return;
        }
        if plan.recycle.is_empty() {
            self.start(cx);
            return;
        }
        let n = plan.recycle.len() as i32;
        let rx = window.prompt(
            PromptLevel::Warning,
            &trf!("Move %d old files to the Recycle Bin?", n),
            Some(&tr("You can restore them from the Recycle Bin. Moves into folders can be undone here.")),
            &[PromptButton::ok(tr("Organize")), PromptButton::cancel(tr("Cancel"))],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Ok(0) = rx.await {
                let _ = this.update(cx, |v, cx| v.start(cx));
            }
        })
        .detach();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let Some(plan) = self.plan.clone() else { return };
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let rep = cx.background_executor().spawn(async move { organizer::apply(&plan, &organizer::journal_path(), false) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.plan = None;
                let mut text = trf!("Moved %d files.", rep.moved as i32);
                if rep.recycled > 0 {
                    text.push(' ');
                    text.push_str(&trf!("%d old files are in the Recycle Bin.", rep.recycled as i32));
                }
                if !rep.busy.is_empty() {
                    text.push(' ');
                    text.push_str(&trf!("%d files were busy and stayed.", rep.busy.len() as i32));
                }
                let err = !rep.errors.is_empty();
                if err {
                    text.push('\n');
                    text.push_str(&rep.errors.join("\n"));
                }
                v.msg = Some((text, err));
                v.last = organizer::last_run(&organizer::journal_path());
                cx.notify();
            });
        })
        .detach();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.msg = Some(match organizer::undo_last(&organizer::journal_path()) {
            Ok(n) => (trf!("Moved %d files back.", n as i32), false),
            Err(e) => (trf!("Could not undo everything: %ls", tr(&e)), true),
        });
        self.last = organizer::last_run(&organizer::journal_path());
        self.plan = None;
        cx.notify();
    }

    fn rule_panel(&self, r: &FolderRule, cx: &mut Context<Self>) -> Div {
        let (by_type, by_date, watch) = (r.by_type, r.by_date, r.watch);
        let folder = r.folder.clone();
        let mut types = div().flex().flex_col();
        for cat in CATEGORIES {
            let on = !r.skip.contains(&cat);
            let custom = r.targets.contains_key(&cat);
            let dest = if by_type { r.type_dir(cat) } else { r.folder.clone() };
            let dest = if custom { dest.display().to_string() } else { rel(&dest, &r.folder) };
            let detail = if !on {
                tr("Left where it is")
            } else if by_type {
                trf!("Goes to %ls", if dest.is_empty() { file_name(&r.folder) } else { dest })
            } else {
                tr("Stays in the folder")
            };
            types = types.child(
                row_shell(SharedString::from(format!("org-cat-{}", cat.name())))
                    .child(
                        div().id(SharedString::from(format!("org-cat-on-{}", cat.name()))).cursor_pointer().child(checkbox(on)).on_click(cx.listener(move |v, _, _, cx| {
                            v.change(
                                |r| {
                                    if r.skip.contains(&cat) {
                                        r.skip.retain(|c| *c != cat);
                                    } else {
                                        r.skip.push(cat);
                                    }
                                },
                                cx,
                            )
                        })),
                    )
                    .child(text_col(tr(cat.name()), detail))
                    .when(on && by_type, |d| {
                        d.child(button(SharedString::from(format!("org-cat-pick-{}", cat.name())), t("Choose…")).on_click(cx.listener(move |v, _, _, cx| v.pick_target(cat, cx))))
                            .when(custom, |d| {
                                d.child(button(SharedString::from(format!("org-cat-reset-{}", cat.name())), t("Default")).on_click(cx.listener(move |v, _, _, cx| {
                                    v.change(
                                        |r| {
                                            r.targets.remove(&cat);
                                        },
                                        cx,
                                    )
                                })))
                            })
                    }),
            );
        }
        let days = r.clean_days as i64;
        panel(v(r.folder.display().to_string()))
            .child(
                hrow()
                    .gap(px(6.))
                    .child(button("org-open", t("Open folder")).child(icon("folder", 12., FG)).on_click(move |_, _, _| fsx::open(&folder)))
                    .when(self.rules.len() > 1, |d| {
                        d.child(button("org-remove", t("Remove this folder")).on_click(cx.listener(|v, _, _, cx| {
                            if v.sel < v.rules.len() {
                                v.rules.remove(v.sel);
                                v.sel = 0;
                                organizer::save_config(&v.rules);
                                v.plan = None;
                                cx.notify();
                            }
                        })))
                    }),
            )
            .child(toggle_row("org-type", tr("Sort into folders by type"), by_type).on_click(cx.listener(|v, _, _, cx| v.change(|r| r.by_type = !r.by_type, cx))))
            .child(toggle_row("org-date", tr("Sort into folders by month (YYYY-MM)"), by_date).on_click(cx.listener(|v, _, _, cx| v.change(|r| r.by_date = !r.by_date, cx))))
            .child(toggle_row("org-watch", tr("Organize this folder automatically"), watch).on_click(cx.listener(|v, _, _, cx| v.change(|r| r.watch = !r.watch, cx))))
            .child(div().pt(px(6.)).child(caption("Types")))
            .child(types)
            .child(div().pt(px(6.)).child(caption("Clean up")))
            .child(
                label_row(
                    "org-clean",
                    tr("Move files older than this to the Recycle Bin"),
                    if days == 0 { tr("Off") } else { trf!("%d days (by the date the file arrived)", days as i32) },
                    stepper("org-days", days, 0, 3650, if days >= 30 { 30 } else { 1 }, cx, |v: &mut OrganizerView, n, cx| v.change(|r| r.clean_days = n as u32, cx)),
                ),
            )
    }

    fn plan_panel(&self, cx: &mut Context<Self>) -> Div {
        let Some(p) = &self.plan else {
            return panel(t("Preview"))
                .child(note(tr("See what would move before anything changes. Downloads in progress, files changed in the last 10 seconds and files open in other programs are left alone.")))
                .child(hrow().child(primary_button("org-preview", if self.planning { t("Looking…") } else { t("Preview") }).child(icon("search", 12., BG)).on_click(cx.listener(|v, _, _, cx| v.preview(cx)))));
        };
        let folder = p.folder.clone();
        let mut list = div().flex().flex_col();
        for (i, m) in p.moves.iter().take(SHOW).enumerate() {
            list = list.child(row_shell(("org-mv", i)).child(icon("file", 13., MUTED)).child(text_col(file_name(&m.from), trf!("→ %ls", rel(&m.to, &folder)))).child(small(tr(m.category.name()))));
        }
        if p.moves.len() > SHOW {
            list = list.child(small(trf!("and %d more", (p.moves.len() - SHOW) as i32)));
        }
        let bin_total: u64 = p.recycle.iter().map(|(_, s)| s).sum();
        let mut bin = div().flex().flex_col();
        for (i, (path, size)) in p.recycle.iter().take(SHOW).enumerate() {
            bin = bin.child(row_shell(("org-bin", i)).child(icon("trash", 13., REC)).child(text_col(file_name(path), rel(path, &folder))).child(small(fmt_size(*size))));
        }
        let mut skipped = div().flex().flex_col();
        for (i, (path, why)) in p.skipped.iter().take(SHOW).enumerate() {
            skipped = skipped.child(row_shell(("org-skip", i)).child(icon("pause", 13., FAINT)).child(text_col(file_name(path), tr(why.label()))));
        }
        let empty = p.is_empty();
        panel(t("Preview"))
            .child(small(trf!("%d files to move · %d to the Recycle Bin (%ls) · %d left alone", p.moves.len() as i32, p.recycle.len() as i32, fmt_size(bin_total), p.skipped.len() as i32)))
            .when(empty, |d| d.child(note(tr("Nothing to organize right now."))))
            .when(!p.moves.is_empty(), |d| d.child(caption("Moves")).child(list))
            .when(!p.recycle.is_empty(), |d| d.child(caption("To the Recycle Bin")).child(bin))
            .when(!p.skipped.is_empty(), |d| d.child(caption("Left alone")).child(skipped))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1())
                    .child(button("org-refresh", t("Refresh")).child(icon("refresh", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.preview(cx))))
                    .child(
                        primary_button("org-run", if self.busy { t("Organizing…") } else { t("Organize now") })
                            .when(empty || self.busy, |d| d.opacity(0.4).cursor_default())
                            .on_click(cx.listener(|v, _, window, cx| v.run(window, cx))),
                    ),
            )
    }
}

impl Render for OrganizerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let watching = settings::get_bool(organizer::KEY_WATCH, false);
        let st = organizer::status();
        let watch_hint = if !watching {
            tr("Off: organize with the button below.")
        } else if st.folders.is_empty() {
            tr("On, but no folder is set to be organized automatically.")
        } else {
            let names: Vec<String> = st.folders.iter().map(|f| file_name(f)).collect();
            let mut s = trf!("Watching %ls", names.join(", "));
            if let Some((when, _, n)) = &st.last {
                s.push_str(" · ");
                s.push_str(&trf!("last: %d files, %ls", *n as i32, when_text(*when)));
            }
            s
        };
        let watch = label_row("org-watch-all", tr("Organize new downloads automatically"), watch_hint, toggle(watching)).cursor_pointer().on_click(cx.listener(move |_, _, _, cx| {
            settings::set_bool(organizer::KEY_WATCH, !watching);
            cx.notify();
        }));

        let mut chips = hrow().gap(px(6.)).flex_wrap();
        for (i, r) in self.rules.iter().enumerate() {
            chips = chips.child(chip(("org-folder", i), file_name(&r.folder), i == self.sel).on_click(cx.listener(move |v, _, _, cx| {
                v.sel = i;
                v.plan = None;
                cx.notify();
            })));
        }
        chips = chips.child(button("org-add", t("Add folder…")).child(icon("plus", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.add_folder(cx))));

        let rule = self.rules.get(self.sel).cloned();
        let last = self.last.clone();
        div()
            .id("organizer-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(SP_PAGE))
            .flex()
            .flex_col()
            .gap(px(14.))
            .font_family(ui_font())
            .child(page_head("Downloads organizer", "Sort the files in Downloads (or any folder) into folders by type or month, and clear out old ones. Every run can be undone."))
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .child(div().p(px(SP_CARD)).rounded(px(R_CARD)).bg(rgb(PANEL)).border_1().border_color(rgb(LINE)).child(watch))
            .child(panel(t("Folders")).child(chips))
            .when_some(rule, |d, r| d.child(self.rule_panel(&r, cx)))
            .child(self.plan_panel(cx))
            .when_some(last, |d, run| {
                let text = trf!("Last run: %d files moved, %ls", run.moves.len() as i32, when_text(run.time));
                d.child(
                    panel(t("Undo"))
                        .child(hrow().gap(px(8.)).child(div().flex_1().when(rtl(), |d| d.text_right()).child(small(text))).child(button("org-undo", t("Move them back")).child(icon("undo", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.undo(cx)))))
                        .when(!run.recycled.is_empty(), |d| d.child(note(tr("Files sent to the Recycle Bin are restored from the Recycle Bin itself.")))),
                )
            })
            .child(div().child(tf!("Settings: %ls", tr(kinora_files::PAGE))).text_size(px(11.5)).text_color(rgb(FAINT)).id("org-settings").cursor_pointer().on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_files::PAGE)))
    }
}
