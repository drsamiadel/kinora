//! Windows tweaks view: the catalogue by category with each tweak's live state, a preview of the
//! exact registry changes for every ticked tweak, "Recommended" preset, apply / undo selected
//! (confirmed), undo all, optional restore point and the File Explorer restart prompt. Logic and
//! state live in `kinora_tweaks::tweaks`; this view re-renders on its `SIGNAL`.
use super::clean::{confirm, hrow, note, row_shell};
use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, settings, tr, trf};
use kinora_tweaks::catalog::{Category, Risk, Tweak, TWEAKS};
use kinora_tweaks::tweaks::{self as engine, Action, TState};
use std::collections::BTreeSet;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "tweaks", title: "Windows tweaks", icon: "sliders", group: Group::Performance };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(TweaksView::new).into()
}

pub struct TweaksView {
    /// `None` = all categories.
    cat: Option<Category>,
    selected: BTreeSet<&'static str>,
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

fn badge(text: impl Into<SharedString>, color: u32) -> Div {
    div().flex_none().px(px(7.)).py(px(2.)).rounded(px(6.)).bg(rgb(RAISE2)).text_size(px(10.5)).text_color(rgb(color)).child(v(text))
}

fn state_badge(s: TState, journaled: bool) -> Div {
    match s {
        TState::Applied if journaled => badge(tr("Applied by Kinora"), OK),
        TState::Applied => badge(tr("Already on"), OK),
        TState::Partial => badge(tr("Partly applied"), 0xe0a040),
        TState::Off => badge(tr("Windows default"), MUTED),
        TState::Info(Some(true)) => badge(tr("On"), OK),
        TState::Info(Some(false)) => badge(tr("Off"), MUTED),
        TState::Info(None) => badge(tr("Not set (driver default)"), MUTED),
    }
}

/// Ask before a change; on "yes" run `then` on the view.
fn ask(window: &mut Window, cx: &mut Context<TweaksView>, msg: String, detail: String, yes: String, then: impl FnOnce(&mut TweaksView) + 'static) {
    let rx = window.prompt(PromptLevel::Warning, &msg, Some(&detail), &[PromptButton::ok(yes), PromptButton::cancel(tr("Cancel"))], cx);
    cx.spawn(async move |this, cx| {
        if let Ok(0) = rx.await {
            let _ = this.update(cx, |v, cx| {
                then(v);
                cx.notify();
            });
        }
    })
    .detach();
}

/// Wrapping paragraph aligned to the reading side.
fn wrap(text: String, size: f32, color: u32) -> Div {
    div().w_full().text_size(px(size)).text_color(rgb(color)).when(i18n::rtl(), |d| d.text_right()).child(para(text))
}

impl TweaksView {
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
        engine::refresh();
        TweaksView { cat: None, selected: BTreeSet::new() }
    }

    fn can_undo(s: &engine::View, t: &Tweak) -> bool {
        !t.info_only && (s.journaled.contains(t.id) || matches!(s.states.get(t.id), Some(TState::Applied | TState::Partial)))
    }

    fn can_apply(s: &engine::View, t: &Tweak) -> bool {
        !t.info_only && !matches!(s.states.get(t.id), Some(TState::Applied))
    }

    fn row(&self, s: &engine::View, tw: &'static Tweak, cx: &mut Context<Self>) -> AnyElement {
        let state = s.states.get(tw.id).copied().unwrap_or(TState::Off);
        let journaled = s.journaled.contains(tw.id);
        let sel = self.selected.contains(tw.id);
        let rtl = i18n::rtl();
        let mut badges = hrow().gap(px(6.)).flex_wrap().child(state_badge(state, journaled));
        if !tw.info_only {
            badges = badges.child(badge(tr(tw.risk.label()), if tw.risk == Risk::Low { MUTED } else { 0xe0a040 }));
        }
        if tw.admin() {
            badges = badges.child(badge(tr("Administrator"), MUTED));
        }
        if tw.recommended {
            badges = badges.child(badge(tr("Recommended"), ZOOM));
        }
        if tw.restart_explorer {
            badges = badges.child(badge(tr("Restarts File Explorer"), MUTED));
        }
        let text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .when(rtl, |d| d.items_end())
            .child(wrap(tr(tw.title), 13., FG))
            .child(wrap(tr(tw.desc), 11.5, MUTED))
            .child(badges);
        let mut r = row_shell(SharedString::from(format!("tw-{}", tw.id))).items_start();
        if tw.info_only {
            r = r.child(div().size(px(16.)).flex_none().child(icon("monitor", 14., MUTED))).child(text).child(
                button(SharedString::from(format!("tw-open-{}", tw.id)), tr("Open graphics settings"))
                    .on_click(|_, _, _| kinora_tweaks::sys::open("ms-settings:display-advancedgraphics")),
            );
            return r.into_any_element();
        }
        let id = tw.id;
        r = r.cursor_pointer().child(div().pt(px(2.)).child(checkbox(sel))).child(text).on_click(cx.listener(move |this, _, _, cx| {
            if !this.selected.remove(id) {
                this.selected.insert(id);
            }
            cx.notify();
        }));
        let mut col = div().flex().flex_col().child(r);
        if sel {
            // preview: the exact values this click would change
            let action = if Self::can_apply(s, tw) { Action::Apply } else { Action::Revert };
            let mut p = div().flex().flex_col().gap(px(2.)).px(px(36.)).pb(px(8.)).child(
                div().text_size(px(11.)).text_color(rgb(FAINT)).when(rtl, |d| d.text_right()).child(t(if action == Action::Apply { "Will change:" } else { "Undo will restore:" })),
            );
            for line in engine::preview(tw, action) {
                p = p.child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(MUTED))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(format!("{}   {} → {}", line.location, line.current, line.new)),
                );
            }
            col = col.child(p);
        }
        col.into_any_element()
    }

    fn summary(ids: &[&'static str], action: Action, restore: bool) -> String {
        let mut lines: Vec<String> = ids.iter().filter_map(|id| kinora_tweaks::catalog::tweak(id)).map(|t| format!("• {}", tr(t.title))).collect();
        lines.push(String::new());
        let admin = ids.iter().filter_map(|id| kinora_tweaks::catalog::tweak(id)).any(|t| t.admin());
        if admin || restore {
            lines.push(tr("Windows will ask for administrator rights once."));
        }
        if restore {
            lines.push(tr("A restore point is created first."));
        }
        lines.push(if action == Action::Apply {
            tr("The current values are saved first, so you can undo this here at any time.")
        } else {
            tr("The values from before Kinora changed them are restored.")
        });
        lines.join("\n")
    }

    fn apply_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = engine::snapshot();
        let ids: Vec<&'static str> = TWEAKS.iter().filter(|t| self.selected.contains(t.id) && Self::can_apply(&s, t)).map(|t| t.id).collect();
        if ids.is_empty() || s.busy {
            return;
        }
        let restore = settings::get_bool("tweaks.restorePoint", false);
        let detail = Self::summary(&ids, Action::Apply, restore);
        ask(window, cx, trf!("Apply %d tweaks?", ids.len()), detail, tr("Apply"), move |v| {
            engine::apply(ids, restore);
            v.selected.clear();
        });
    }

    fn undo_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = engine::snapshot();
        let ids: Vec<&'static str> = TWEAKS.iter().filter(|t| self.selected.contains(t.id) && Self::can_undo(&s, t)).map(|t| t.id).collect();
        if ids.is_empty() || s.busy {
            return;
        }
        let detail = Self::summary(&ids, Action::Revert, false);
        ask(window, cx, trf!("Undo %d tweaks?", ids.len()), detail, tr("Undo"), move |v| {
            engine::revert(ids);
            v.selected.clear();
        });
    }
}

impl Render for TweaksView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let s = engine::snapshot();
        // category chips
        let mut chips = hrow().gap(px(6.)).flex_wrap().child(chip("cat-all", tr("All"), self.cat.is_none()).on_click(cx.listener(|v, _, _, cx| {
            v.cat = None;
            cx.notify();
        })));
        for (i, c) in Category::ALL.iter().enumerate() {
            let c = *c;
            chips = chips.child(chip(SharedString::from(format!("cat-{i}")), tr(c.title()), self.cat == Some(c)).on_click(cx.listener(move |v, _, _, cx| {
                v.cat = Some(c);
                cx.notify();
            })));
        }

        // the list
        let mut list = div().flex().flex_col();
        for c in Category::ALL {
            if self.cat.is_some_and(|x| x != c) {
                continue;
            }
            if self.cat.is_none() {
                list = list.child(div().pt(px(14.)).pb(px(4.)).px(px(10.)).child(label(tr(c.title()))));
            }
            for tw in TWEAKS.iter().filter(|t| t.category == c) {
                list = list.child(self.row(&s, tw, cx));
            }
        }
        if s.journaled.is_empty() {
            list = list.child(note(tr("Nothing here changes until you tick a tweak, check the preview and confirm. Every change can be undone.")));
        }

        // toolbar: preset, restore point, undo all
        let restore = settings::get_bool("tweaks.restorePoint", false);
        let n_rec = TWEAKS.iter().filter(|t| t.recommended && Self::can_apply(&s, t)).count();
        let toolbar = hrow()
            .gap(px(8.))
            .flex_wrap()
            .child(button("preset", tf!("Recommended (%d)", n_rec)).child(icon("star", 12., FG)).when(n_rec == 0, |d| d.opacity(0.4)).on_click(cx.listener(|v, _, _, cx| {
                let s = engine::snapshot();
                for t in TWEAKS.iter().filter(|t| t.recommended && TweaksView::can_apply(&s, t)) {
                    v.selected.insert(t.id);
                }
                cx.notify();
            })))
            .when(!self.selected.is_empty(), |d| {
                d.child(button("clear", tr("Clear selection")).on_click(cx.listener(|v, _, _, cx| {
                    v.selected.clear();
                    cx.notify();
                })))
            })
            .child(
                hrow()
                    .id("restore-point")
                    .gap(px(8.))
                    .px(px(8.))
                    .cursor_pointer()
                    .child(toggle(restore))
                    .child(div().text_size(px(12.)).text_color(rgb(FG)).child(t("Create a restore point first")))
                    .on_click(cx.listener(|_, _, _, cx| {
                        settings::set_bool("tweaks.restorePoint", !settings::get_bool("tweaks.restorePoint", false));
                        cx.notify();
                    })),
            )
            .child(div().flex_1())
            .when(!s.journaled.is_empty(), |d| {
                let n = s.journaled.len();
                d.child(button("undo-all", tf!("Undo all (%d)", n)).child(icon("undo", 12., FG)).on_click(cx.listener(move |_, _, window, cx| {
                    if engine::snapshot().busy {
                        return;
                    }
                    confirm(
                        window,
                        cx,
                        trf!("Undo all %d tweaks Kinora applied?", n),
                        tr("The values from before Kinora changed them are restored. Settings that need administrator rights ask once."),
                        tr("Undo all"),
                        engine::undo_all,
                    );
                })))
            });

        // status + Explorer restart prompt
        let status = hrow()
            .gap(px(8.))
            .min_h(px(28.))
            .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(MUTED)).child(para(s.status.clone())))
            .when(s.explorer_restart && !s.busy, |d| {
                d.child(button("restart-explorer", tr("Restart File Explorer")).child(icon("restart", 12., FG)).on_click(cx.listener(|_, _, window, cx| {
                    confirm(
                        window,
                        cx,
                        tr("Restart File Explorer now?"),
                        tr("The taskbar and open File Explorer windows close for a moment and come back. Save anything you are renaming or moving first."),
                        tr("Restart"),
                        engine::restart_explorer,
                    );
                })))
            });

        // footer
        let n_apply = TWEAKS.iter().filter(|t| self.selected.contains(t.id) && Self::can_apply(&s, t)).count();
        let n_undo = TWEAKS.iter().filter(|t| self.selected.contains(t.id) && Self::can_undo(&s, t)).count();
        let footer = hrow()
            .gap(px(8.))
            .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).when(!self.selected.is_empty(), |d| d.child(tf!("%d selected", self.selected.len()))))
            .child(button("undo-sel", tf!("Undo selected (%d)", n_undo)).when(n_undo == 0 || s.busy, |d| d.opacity(0.4)).on_click(cx.listener(|v, _, window, cx| v.undo_clicked(window, cx))))
            .child(primary_button("apply-sel", tf!("Apply selected (%d)", n_apply)).when(n_apply == 0 || s.busy, |d| d.opacity(0.4)).on_click(cx.listener(|v, _, window, cx| v.apply_clicked(window, cx))));

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(20.))
            .font_family(ui_font())
            .child(hrow().justify_between().child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Windows tweaks"))))
            .child(chips)
            .child(toolbar)
            .child(status)
            .child(div().id("tweaks-body").flex_1().min_h_0().overflow_y_scroll().child(list))
            .child(div().pt(px(8.)).border_t_1().border_color(rgb(LINE)).child(footer))
    }
}
