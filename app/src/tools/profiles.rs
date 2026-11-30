//! App profiles tool: rules `{ app, power plan, priority, Do Not Disturb, hide notch, apps to
//! close }` applied while an app runs and restored when it closes. Game Mode is shown as the
//! built-in "Games" profile. Logic: `kinora_game::{profiles, api}`.

use super::game::{applied_lines, card, hrow, muted, rtl, switch_row, Input, InputEvent};
use super::{Group, ToolInfo};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_game::api::{self, RunningApp};
use kinora_game::boost::Plan;
use kinora_game::lists;
use kinora_game::profiles::{self, PowerChoice, PriorityChoice, Profile};
use crate::rtl_text;
use kinora_shell_core::{services, settings, tr, trf};
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "profiles", title: "App profiles", icon: "sliders", group: Group::Performance };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| ProfilesView::new(window, cx)).into()
}

/// One-line summary of what a profile changes.
fn summary(p: &Profile) -> String {
    let mut v = Vec::new();
    if p.power != PowerChoice::Keep {
        v.push(tr(p.power.label()));
    }
    match p.priority {
        PriorityChoice::AboveNormal => v.push(tr("Above normal priority")),
        PriorityChoice::BelowNormal => v.push(tr("Below normal priority")),
        PriorityChoice::Keep => {}
    }
    if p.dnd {
        v.push(tr("Do Not Disturb"));
    }
    if p.hide_notch {
        v.push(tr("Notch hidden"));
    }
    if !p.close_apps.is_empty() {
        v.push(trf!("Closes %d apps", p.close_apps.len()));
    }
    if v.is_empty() {
        tr("Changes nothing yet")
    } else {
        v.join(" · ")
    }
}

pub struct ProfilesView {
    list: Vec<Profile>,
    status: api::Status,
    ver: u64,
    /// Profile being edited (new or a copy of an existing one).
    draft: Option<Profile>,
    name_in: Input,
    exe_in: Input,
    close_in: Input,
    running: Option<Vec<RunningApp>>,
    loading: bool,
    error: Option<String>,
}

impl ProfilesView {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let me = ProfilesView {
            list: profiles::load(),
            status: api::status(),
            ver: api::version(),
            draft: None,
            name_in: Input::new(cx),
            exe_in: Input::new(cx),
            close_in: Input::new(cx),
            running: None,
            loading: false,
            error: None,
        };
        let rx = settings::subscribe();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let mut changed = false;
            let mut reload = false;
            while let Ok(k) = rx.try_recv() {
                reload |= k == profiles::KEY || k == settings::ALL;
                changed |= k.starts_with("game.") || k == settings::ALL || k == "general.language";
            }
            let r = this.update(cx, |v, cx| {
                if reload {
                    v.list = profiles::load();
                }
                let ver = api::version();
                if ver != v.ver {
                    v.ver = ver;
                    v.status = api::status();
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
            if r.is_err() {
                break;
            }
        })
        .detach();
        me
    }

    fn save_list(&mut self) {
        profiles::save(&self.list);
    }

    fn start_edit(&mut self, p: Profile) {
        self.name_in.set_text(&p.name);
        self.exe_in.set_text(&p.exe);
        self.close_in.clear();
        self.error = None;
        self.running = None;
        self.draft = Some(p);
    }

    fn commit(&mut self) {
        let Some(mut d) = self.draft.take() else { return };
        d.name = self.name_in.text().trim().to_owned();
        d.exe = self.exe_in.text().trim().trim_matches('"').to_owned();
        if d.exe.is_empty() {
            self.error = Some(tr("Choose the app first"));
            self.draft = Some(d);
            return;
        }
        let n = lists::exe_name(&d.exe);
        if lists::never_touch(&n) {
            self.error = Some(tr("Windows, anti-cheat and game launchers can't have a profile"));
            self.draft = Some(d);
            return;
        }
        match self.list.iter_mut().find(|p| p.id == d.id) {
            Some(p) => *p = d,
            None => self.list.push(d),
        }
        self.save_list();
    }

    fn load_running(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        cx.spawn(async move |this, cx| {
            let apps = cx.background_executor().spawn(async move { api::running_apps() }).await;
            let _ = this.update(cx, |v, cx| {
                v.loading = false;
                v.running = Some(apps);
                cx.notify();
            });
        })
        .detach();
    }

    fn browse(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Choose an app").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |v, cx| {
                v.exe_in.set_text(&p.to_string_lossy());
                if v.name_in.text().trim().is_empty() {
                    let n = lists::exe_name(v.exe_in.text());
                    v.name_in.set_text(n.strip_suffix(".exe").unwrap_or(&n));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit<R>(&mut self, f: impl FnOnce(&mut Profile) -> R) -> Option<R> {
        self.draft.as_mut().map(f)
    }

    // ---- sections ----

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = settings::get_bool(profiles::ENABLED_KEY, true);
        hrow()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .when(rtl(), |d| d.items_end())
                    .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::t("App profiles")))
                    .child(muted(tr("Power plan, priority, Do Not Disturb and more while a chosen app runs; restored when it closes"))),
            )
            .child(div().id("pf-on").flex_none().cursor_pointer().child(toggle(on)).on_click(cx.listener(move |_, _, _, cx| {
                settings::set_bool(profiles::ENABLED_KEY, !on);
                cx.notify();
            })))
    }

    fn active(&self) -> Option<Div> {
        let p = self.status.profile.as_ref()?;
        let lines = applied_lines(&self.status.profile_applied);
        let how = if p.pid == 0 { tr("Applied by hand; stays until you stop it") } else if p.manual { tr("Applied by hand; restored when the app closes") } else { tr("Restored when the app closes") };
        Some(
            card("In effect")
                .child(
                    hrow()
                        .gap(px(10.))
                        .child(icon("sliders", 16., OK))
                        .child(div().flex_1().min_w_0().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::v(p.name.clone())))
                        .child(button("pf-stop", tr("Stop")).child(icon("stop", 12., FG)).on_click(|_, _, _| api::stop_profile())),
                )
                .children(lines.into_iter().map(|l| hrow().gap(px(6.)).child(icon("check", 12., OK)).child(div().text_size(px(12.5)).text_color(rgb(FG)).child(l))))
                .child(muted(how)),
        )
    }

    fn games_card(&self) -> impl IntoElement {
        let g = Plan::games_profile();
        card("")
            .child(
                hrow()
                    .gap(px(10.))
                    .child(div().size(px(34.)).rounded(px(9.)).bg(rgb(0x123b2f)).flex().items_center().justify_center().child(icon("sparkle", 16., OK)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .when(rtl(), |d| d.items_end())
                            .child(
                                hrow()
                                    .gap(px(6.))
                                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::t("Games")))
                                    .child(div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(RAISE)).text_size(px(10.5)).text_color(rgb(MUTED)).child(rtl_text::t("Built in"))),
                            )
                            .child(muted(if g.enabled { summary(&g) } else { tr("Game Mode is off") })),
                    )
                    .child(button("pf-games", tr("Open Game Mode")).on_click(|_, _, _| services::open_tool("game"))),
            )
            .child(muted(tr("Applied to every detected game by Game Mode")))
    }

    fn row(&self, p: &Profile, cx: &mut Context<Self>) -> impl IntoElement {
        let id = p.id;
        let active = self.status.profile.as_ref().map(|a| a.id == id).unwrap_or(false);
        card("").child(
            hrow()
                .gap(px(10.))
                .child(div().id(("pf-en", id)).flex_none().cursor_pointer().child(toggle(p.enabled)).on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(p) = v.list.iter_mut().find(|p| p.id == id) {
                        p.enabled = !p.enabled;
                    }
                    v.save_list();
                    cx.notify();
                })))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when(rtl(), |d| d.items_end())
                        .child(
                            hrow()
                                .gap(px(6.))
                                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::v(p.display_name())))
                                .when(active, |d| d.child(div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(0x123b2f)).text_size(px(10.5)).text_color(rgb(OK)).child(rtl_text::t("Active")))),
                        )
                        .child(muted(p.exe.clone()))
                        .child(muted(summary(p))),
                )
                .child(button(("pf-apply", id), tr("Apply now")).child(icon("play", 11., FG)).on_click(move |_, _, _| api::apply_profile_now(id)))
                .child(icon_button(("pf-edit", id), "sliders", 13.).on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(p) = v.list.iter().find(|p| p.id == id).cloned() {
                        v.start_edit(p);
                    }
                    cx.notify();
                })))
                .child(icon_button(("pf-del", id), "trash", 13.).on_click(cx.listener(move |v, _, _, cx| {
                    v.list.retain(|p| p.id != id);
                    v.save_list();
                    if v.draft.as_ref().map(|d| d.id == id).unwrap_or(false) {
                        v.draft = None;
                    }
                    cx.notify();
                }))),
        )
    }

    fn input_box(&self, which: u8, placeholder: &str, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let inp = match which {
            0 => &self.name_in,
            1 => &self.exe_in,
            _ => &self.close_in,
        };
        inp.render(("pf-in", which as usize), placeholder, window)
            .on_click(cx.listener(move |v, _, window, _| {
                let f = match which {
                    0 => v.name_in.focus.clone(),
                    1 => v.exe_in.focus.clone(),
                    _ => v.close_in.focus.clone(),
                };
                window.focus(&f);
            }))
            .on_key_down(cx.listener(move |v, ev: &KeyDownEvent, _, cx| {
                let r = match which {
                    0 => v.name_in.key(ev, cx),
                    1 => v.exe_in.key(ev, cx),
                    _ => v.close_in.key(ev, cx),
                };
                match (which, r) {
                    (2, InputEvent::Submit) => v.add_close(),
                    (2, InputEvent::Cancel) => v.close_in.clear(),
                    (_, InputEvent::Submit) => v.commit(),
                    (_, InputEvent::Cancel) => v.draft = None,
                    _ => {}
                }
                cx.stop_propagation();
                cx.notify();
            }))
    }

    fn add_close(&mut self) {
        let t = self.close_in.take();
        let Some(n) = lists::close_name(&t) else { return };
        if lists::never_touch(&n) {
            self.error = Some(tr("Windows, anti-cheat and game launchers are never closed"));
            return;
        }
        self.edit(|d| {
            if !d.close_apps.iter().any(|e| e.eq_ignore_ascii_case(&n)) {
                d.close_apps.push(n);
            }
        });
    }

    fn editor(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let d = self.draft.as_ref()?;
        let is_new = !self.list.iter().any(|p| p.id == d.id);
        let power = d.power;
        let prio = d.priority;
        let mut c = card(if is_new { "New profile" } else { "Edit profile" })
            .child(label(tr("App")).pt(px(2.)))
            .child(
                hrow()
                    .gap(px(6.))
                    .child(self.input_box(1, "Exe name, path or folder, for example obs64.exe", window, cx))
                    .child(button("pf-pick", tr(if self.loading { "Loading…" } else { "Running apps" })).on_click(cx.listener(|v, _, _, cx| {
                        if v.running.is_some() {
                            v.running = None;
                        } else {
                            v.load_running(cx);
                        }
                        cx.notify();
                    })))
                    .child(icon_button("pf-browse", "folder", 13.).on_click(cx.listener(|v, _, _, cx| v.browse(cx)))),
            );
        if let Some(apps) = &self.running {
            c = c.child(
                div()
                    .id("pf-running")
                    .max_h(px(200.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .rounded(px(8.))
                    .bg(rgb(RAISE))
                    .p(px(4.))
                    .when(apps.is_empty(), |d| d.child(muted(tr("No apps with a window are running"))))
                    .children(apps.iter().enumerate().map(|(i, a)| {
                        let (name, exe) = (a.name.clone(), a.exe.clone());
                        hrow()
                            .id(("pf-app", i))
                            .gap(px(8.))
                            .px(px(8.))
                            .py(px(5.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISE2)))
                            .child(div().text_size(px(12.5)).text_color(rgb(FG)).child(rtl_text::v(a.name.clone())))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(11.)).text_color(rgb(FAINT)).child(rtl_text::v(lists::exe_name(&a.exe))))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                // A name rule follows the app wherever it is installed / updated.
                                v.exe_in.set_text(&lists::exe_name(&exe));
                                if v.name_in.text().trim().is_empty() {
                                    v.name_in.set_text(&name);
                                }
                                v.running = None;
                                cx.notify();
                            }))
                    })),
            );
        }
        c = c
            .child(label(tr("Name")).pt(px(4.)))
            .child(hrow().child(self.input_box(0, "Optional", window, cx)))
            .child(label(tr("Power plan")).pt(px(4.)))
            .child(hrow().gap(px(6.)).flex_wrap().children(PowerChoice::ALL.iter().enumerate().map(|(i, pc)| {
                let pc = *pc;
                chip(("pf-pow", i), tr(pc.label()), power == pc).on_click(cx.listener(move |v, _, _, cx| {
                    v.edit(|d| d.power = pc);
                    cx.notify();
                }))
            })))
            .child(label(tr("Priority")).pt(px(4.)))
            .child(hrow().gap(px(6.)).children(PriorityChoice::ALL.iter().enumerate().map(|(i, pc)| {
                let pc = *pc;
                chip(("pf-prio", i), tr(pc.label()), prio == pc).on_click(cx.listener(move |v, _, _, cx| {
                    v.edit(|d| d.priority = pc);
                    cx.notify();
                }))
            })))
            .child(muted(tr("Never higher than above normal; Windows, anti-cheat and launchers are never changed")))
            .child(switch_row("pf-dnd", "Do Not Disturb while it runs", "", d.dnd).on_click(cx.listener(|v, _, _, cx| {
                v.edit(|d| d.dnd = !d.dnd);
                cx.notify();
            })))
            .child(switch_row("pf-notch", "Hide the notch while it runs", "", d.hide_notch).on_click(cx.listener(|v, _, _, cx| {
                v.edit(|d| d.hide_notch = !d.hide_notch);
                cx.notify();
            })))
            .child(label(tr("Apps to close")).pt(px(4.)))
            .child(div().flex().flex_wrap().gap(px(6.)).when(rtl(), |d| d.flex_row_reverse()).children(d.close_apps.iter().enumerate().map(|(j, e)| {
                hrow()
                    .gap(px(4.))
                    .pl(px(9.))
                    .pr(px(4.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .bg(rgb(RAISE))
                    .text_size(px(12.))
                    .text_color(rgb(FG))
                    .child(rtl_text::v(e.clone()))
                    .child(div().id(("pf-cx", j)).cursor_pointer().rounded(px(5.)).hover(|s| s.bg(rgb(RAISE2))).child(icon("x", 11., MUTED)).on_click(cx.listener(
                        move |v, _, _, cx| {
                            v.edit(|d| {
                                if j < d.close_apps.len() {
                                    d.close_apps.remove(j);
                                }
                            });
                            cx.notify();
                        },
                    )))
            })))
            .child(
                hrow().gap(px(6.)).child(self.input_box(2, "Exe name, for example OneDrive.exe", window, cx)).child(icon_button("pf-cadd", "plus", 13.).on_click(
                    cx.listener(|v, _, _, cx| {
                        v.add_close();
                        cx.notify();
                    }),
                )),
            )
            .when(!d.close_apps.is_empty(), |c| {
                c.child(switch_row("pf-reopen", "Reopen them afterwards", "", d.reopen_apps).on_click(cx.listener(|v, _, _, cx| {
                    v.edit(|d| d.reopen_apps = !d.reopen_apps);
                    cx.notify();
                })))
            });
        if let Some(e) = &self.error {
            c = c.child(div().text_size(px(12.)).text_color(rgb(REC)).when(rtl(), |d| d.text_right()).child(rtl_text::para(e.clone())));
        }
        Some(
            c.child(
                hrow()
                    .gap(px(8.))
                    .pt(px(6.))
                    .child(primary_button("pf-save", tr("Save")).on_click(cx.listener(|v, _, _, cx| {
                        v.commit();
                        cx.notify();
                    })))
                    .child(button("pf-cancel", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.draft = None;
                        v.error = None;
                        cx.notify();
                    }))),
            ),
        )
    }
}

impl Render for ProfilesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<AnyElement> = self.list.clone().iter().map(|p| self.row(p, cx).into_any_element()).collect();
        let editor = self.editor(window, cx);
        let editing = editor.is_some();
        div().size_full().bg(rgb(BG)).font_family(ui_font()).child(
            div()
                .id("profiles-scroll")
                .size_full()
                .overflow_y_scroll()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(self.header(cx))
                .children(self.active())
                .children(editor)
                .child(self.games_card())
                .children(rows)
                .when(self.list.is_empty() && !editing, |d| d.child(muted(tr("No app profiles yet. Add one for an app you use often, for example OBS, Blender or a video editor."))))
                .when(!editing, |d| {
                    d.child(hrow().child(primary_button("pf-add", tr("Add profile")).child(icon("plus", 12., BG)).on_click(cx.listener(|v, _, _, cx| {
                        let id = profiles::new_id(&v.list);
                        v.start_edit(Profile::new(id, "", ""));
                        cx.notify();
                    }))))
                }),
        )
    }
}
