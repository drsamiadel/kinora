//! Automations: "when <trigger> [and <conditions>] do <actions>". List (on/off, next run, last
//! result, Run now, duplicate, delete, run log), templates and the editor (trigger, conditions,
//! actions with fields generated from each tool's input schema, per-action Confirm choice).
//! Logic: `kinora-automations`; actions are `kinora-agent` tool calls.

use super::game::{card, hrow, muted, rtl, switch_row, Input, InputEvent};
use super::{Group, ToolInfo};
use crate::rtl_text;
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_agent::Risk;
use kinora_automations::forms::{self, Kind};
use kinora_automations::model::{CONDITION_KINDS, PRAYERS, TRIGGER_KINDS};
use kinora_automations::runner::{self, ToolInfo as Tool};
use kinora_automations::text::{self, DAY_NAMES};
use kinora_automations::{approval, keys, templates, time as atime, Action, Automation, Condition, CreatedBy, Trigger};
use kinora_shell_core::{services, settings, tr, trf};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "automations", title: "Automations", icon: "bolt", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| AutomationsView::new(window, cx)).into()
}

const WARN: u32 = 0xf5a524;

struct Draft {
    a: Automation,
    conds: Vec<(usize, Condition)>,
    acts: Vec<(usize, Action)>,
    uid: usize,
    every_hours: bool,
}

pub struct AutomationsView {
    list: Vec<Automation>,
    ver: u64,
    catalog: Vec<Tool>,
    draft: Option<Draft>,
    inputs: HashMap<String, Input>,
    picker: bool,
    open_log: Option<u64>,
    confirm_delete: Option<u64>,
    error: Option<String>,
}

fn id_of(s: String) -> ElementId {
    ElementId::Name(s.into())
}

fn risk_badge(r: Risk) -> Div {
    let (text, fg, bg) = match r {
        Risk::Read => ("Reads only", MUTED, RAISE),
        Risk::Safe => ("Safe", OK, 0x123b2f),
        Risk::Confirm => ("Asks you", WARN, 0x3a2c10),
    };
    div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(bg)).text_size(px(10.5)).text_color(rgb(fg)).child(rtl_text::t(text))
}

fn trigger_inputs(t: &Trigger) -> Vec<(&'static str, String)> {
    match t {
        Trigger::At { time, .. } => vec![("t.time", time.clone())],
        Trigger::Every { minutes } => {
            let n = if *minutes >= 60 && minutes % 60 == 0 { minutes / 60 } else { *minutes };
            vec![("t.num", n.to_string())]
        }
        Trigger::Cron { expr } => vec![("t.expr", expr.clone())],
        Trigger::Startup { delay_secs } => vec![("t.num", delay_secs.to_string())],
        Trigger::AppStart { name } | Trigger::AppExit { name } | Trigger::GameStart { name } | Trigger::GameExit { name } => vec![("t.name", name.clone())],
        Trigger::Idle { minutes } | Trigger::BackFromIdle { minutes } => vec![("t.num", minutes.to_string())],
        Trigger::NetworkConnected { wifi } => vec![("t.name", wifi.clone())],
        Trigger::DownloadFinished { ext } => vec![("t.name", ext.clone())],
        Trigger::Prayer { offset_min, .. } => vec![("t.num", offset_min.to_string())],
        Trigger::FileAdded { folder, pattern } => vec![("t.folder", folder.clone()), ("t.pattern", pattern.clone())],
        _ => vec![],
    }
}

fn condition_inputs(uid: usize, c: &Condition) -> Vec<(String, String)> {
    match c {
        Condition::TimeWindow { from, to } => vec![(format!("c{uid}.from"), from.clone()), (format!("c{uid}.to"), to.clone())],
        Condition::GameRunning { name } | Condition::AppRunning { name } | Condition::AppNotRunning { name } => vec![(format!("c{uid}.name"), name.clone())],
        _ => vec![],
    }
}

impl AutomationsView {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let me = AutomationsView {
            list: kinora_automations::list(),
            ver: kinora_automations::version(),
            catalog: runner::catalog(),
            draft: None,
            inputs: HashMap::new(),
            picker: false,
            open_log: None,
            confirm_delete: None,
            error: None,
        };
        let rx = settings::subscribe();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(1000)).await;
            let mut changed = false;
            while let Ok(k) = rx.try_recv() {
                changed |= k.starts_with("automations.") || k == settings::ALL || k == "general.language";
            }
            let r = this.update(cx, |v, cx| {
                let ver = kinora_automations::version();
                if ver != v.ver {
                    v.ver = ver;
                    v.list = kinora_automations::list();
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

    fn tool(&self, name: &str) -> Option<&Tool> {
        self.catalog.iter().find(|t| t.name == name)
    }

    fn text(&self, key: &str) -> String {
        self.inputs.get(key).map(|i| i.text().to_owned()).unwrap_or_default()
    }

    fn set_input(&mut self, key: &str, text: &str, cx: &mut App) {
        match self.inputs.get_mut(key) {
            Some(i) => i.set_text(text),
            None => {
                self.inputs.insert(key.to_owned(), Input::with_text(text, cx));
            }
        }
    }

    fn action_inputs(&mut self, uid: usize, a: &Action, cx: &mut App) {
        let schema = self.tool(&a.tool).map(|t| t.schema.clone()).unwrap_or(Value::Null);
        for f in forms::fields(&schema).into_iter().filter(forms::is_text) {
            let t = forms::to_text(&f, a.args.get(&f.name));
            self.set_input(&format!("a{uid}.{}", f.name), &t, cx);
        }
    }

    fn start_edit(&mut self, a: Automation, cx: &mut App) {
        self.inputs.clear();
        self.error = None;
        self.picker = false;
        self.set_input("name", &a.name.clone(), cx);
        for (k, t) in trigger_inputs(&a.trigger) {
            self.set_input(k, &t, cx);
        }
        let mut uid = 0;
        let mut conds = Vec::new();
        for c in &a.conditions {
            uid += 1;
            for (k, t) in condition_inputs(uid, c) {
                self.set_input(&k, &t, cx);
            }
            conds.push((uid, c.clone()));
        }
        let mut acts = Vec::new();
        for x in &a.actions {
            uid += 1;
            self.action_inputs(uid, x, cx);
            acts.push((uid, x.clone()));
        }
        let every_hours = matches!(a.trigger, Trigger::Every { minutes } if minutes >= 60 && minutes % 60 == 0);
        self.draft = Some(Draft { a, conds, acts, uid, every_hours });
    }

    fn set_trigger_kind(&mut self, kind: &str, cx: &mut App) {
        let t = Trigger::default_of(kind);
        self.inputs.retain(|k, _| !k.starts_with("t."));
        for (k, txt) in trigger_inputs(&t) {
            self.set_input(k, &txt, cx);
        }
        if let Some(d) = self.draft.as_mut() {
            d.every_hours = matches!(t, Trigger::Every { minutes } if minutes >= 60 && minutes % 60 == 0);
            d.a.trigger = t;
        }
    }

    fn num(&self, key: &str, what: &str) -> Result<i64, String> {
        self.text(key).trim().parse::<i64>().map_err(|_| trf!("%ls: enter a whole number", tr(what)))
    }

    /// The trigger with the typed values.
    fn build_trigger(&self) -> Result<Trigger, String> {
        let d = self.draft.as_ref().ok_or("")?;
        let txt = |k: &str| self.text(k).trim().to_owned();
        Ok(match &d.a.trigger {
            Trigger::At { days, .. } => Trigger::At { time: txt("t.time"), days: days.clone() },
            Trigger::Every { .. } => {
                let n = self.num("t.num", "Interval")?.clamp(1, 10_080) as u32;
                Trigger::Every { minutes: if d.every_hours { n.saturating_mul(60).min(10_080) } else { n } }
            }
            Trigger::Cron { .. } => Trigger::Cron { expr: txt("t.expr") },
            Trigger::Startup { .. } => Trigger::Startup { delay_secs: self.num("t.num", "Delay")?.clamp(0, 3600) as u32 },
            Trigger::AppStart { .. } => Trigger::AppStart { name: txt("t.name") },
            Trigger::AppExit { .. } => Trigger::AppExit { name: txt("t.name") },
            Trigger::GameStart { .. } => Trigger::GameStart { name: txt("t.name") },
            Trigger::GameExit { .. } => Trigger::GameExit { name: txt("t.name") },
            Trigger::Idle { .. } => Trigger::Idle { minutes: self.num("t.num", "Minutes")?.clamp(1, 1440) as u32 },
            Trigger::BackFromIdle { .. } => Trigger::BackFromIdle { minutes: self.num("t.num", "Minutes")?.clamp(1, 1440) as u32 },
            Trigger::NetworkConnected { .. } => Trigger::NetworkConnected { wifi: txt("t.name") },
            Trigger::DownloadFinished { .. } => Trigger::DownloadFinished { ext: txt("t.name") },
            Trigger::Prayer { prayer, .. } => Trigger::Prayer { prayer: prayer.clone(), offset_min: if txt("t.num").is_empty() { 0 } else { self.num("t.num", "Minutes")?.clamp(-120, 120) as i32 } },
            Trigger::FileAdded { .. } => Trigger::FileAdded { folder: txt("t.folder"), pattern: txt("t.pattern") },
            other => other.clone(),
        })
    }

    fn build_condition(&self, uid: usize, c: &Condition) -> Condition {
        let txt = |k: String| self.text(&k).trim().to_owned();
        match c {
            Condition::TimeWindow { .. } => Condition::TimeWindow { from: txt(format!("c{uid}.from")), to: txt(format!("c{uid}.to")) },
            Condition::GameRunning { .. } => Condition::GameRunning { name: txt(format!("c{uid}.name")) },
            Condition::AppRunning { .. } => Condition::AppRunning { name: txt(format!("c{uid}.name")) },
            Condition::AppNotRunning { .. } => Condition::AppNotRunning { name: txt(format!("c{uid}.name")) },
            other => other.clone(),
        }
    }

    /// An action's arguments with the typed values.
    fn build_args(&self, uid: usize, a: &Action) -> Result<Value, String> {
        let mut args = if a.args.is_object() { a.args.clone() } else { json!({}) };
        let Some(t) = self.tool(&a.tool) else { return Ok(args) };
        for f in forms::fields(&t.schema).into_iter().filter(forms::is_text) {
            match forms::parse(&f, &self.text(&format!("a{uid}.{}", f.name)))? {
                Some(v) => {
                    args[f.name.as_str()] = v;
                }
                None => {
                    if let Value::Object(m) = &mut args {
                        m.remove(&f.name);
                    }
                }
            }
        }
        Ok(args)
    }

    fn build(&self) -> Result<Automation, String> {
        let d = self.draft.as_ref().ok_or("")?;
        let mut a = d.a.clone();
        a.name = self.text("name").trim().to_owned();
        a.trigger = self.build_trigger()?;
        a.conditions = d.conds.iter().map(|(u, c)| self.build_condition(*u, c)).collect();
        a.actions = Vec::new();
        for (u, x) in &d.acts {
            let args = self.build_args(*u, x)?;
            a.actions.push(Action { tool: x.tool.clone(), args, approval: x.approval.clone() });
        }
        Ok(a)
    }

    fn save(&mut self) {
        let r = self.build().and_then(|a| kinora_automations::upsert(&a));
        match r {
            Ok(_) => {
                self.draft = None;
                self.inputs.clear();
                self.error = None;
                self.list = kinora_automations::list();
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn edit_draft(&mut self, f: impl FnOnce(&mut Draft)) {
        if let Some(d) = self.draft.as_mut() {
            f(d);
        }
    }

    // ---- small widgets ----

    fn input(&self, key: &str, placeholder: &str, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(inp) = self.inputs.get(key) else { return div().into_any_element() };
        let (k1, k2) = (key.to_owned(), key.to_owned());
        inp.render(id_of(format!("au-in-{key}")), placeholder, window)
            .on_click(cx.listener(move |v, _, window, _| {
                if let Some(i) = v.inputs.get(&k1) {
                    window.focus(&i.focus);
                }
            }))
            .on_key_down(cx.listener(move |v, ev: &KeyDownEvent, _, cx| {
                let r = v.inputs.get_mut(&k2).map(|i| i.key(ev, cx));
                match r {
                    Some(InputEvent::Submit) => v.save(),
                    Some(InputEvent::Cancel) => {
                        v.draft = None;
                        v.inputs.clear();
                    }
                    _ => {}
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .into_any_element()
    }

    fn field_row(&self, label_text: &str, key: &str, placeholder: &str, window: &Window, cx: &mut Context<Self>) -> Div {
        div().w_full().flex().flex_col().gap(px(4.)).child(label(tr(label_text))).child(hrow().child(self.input(key, placeholder, window, cx)))
    }

    fn day_chips(&self, days: &[u8], idp: &'static str, on_toggle: fn(&mut Draft, usize, u8)) -> impl Fn(&mut Context<Self>, usize) -> Div + '_ {
        let days = days.to_vec();
        move |cx: &mut Context<Self>, row: usize| {
            hrow().gap(px(6.)).flex_wrap().children((0u8..7).map(|i| {
                let on = days.contains(&i);
                chip((idp, row * 10 + i as usize), tr(DAY_NAMES[i as usize]), on).on_click(cx.listener(move |v, _, _, cx| {
                    v.edit_draft(|d| on_toggle(d, row, i));
                    cx.notify();
                }))
            }))
        }
    }

    // ---- sections ----

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = settings::get_bool(keys::ENABLED, true);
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
                    .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::t("Automations")))
                    .child(muted(tr("When something happens, Kinora does the steps you choose. Steps that change things ask you first unless you approved them."))),
            )
            .child(icon_button("au-settings", "gear", 14.).on_click(|_, _, _| services::open_settings(kinora_automations::PAGE)))
            .child(div().id("au-master").flex_none().cursor_pointer().child(toggle(on)).on_click(cx.listener(move |_, _, _, cx| {
                settings::set_bool(keys::ENABLED, !on);
                cx.notify();
            })))
    }

    fn templates_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        card("Templates").child(muted(tr("One click adds it; then change anything."))).child(div().flex().flex_col().gap(px(4.)).children(templates::TEMPLATES.iter().enumerate().map(|(i, (id, title))| {
            let id = *id;
            hrow()
                .id(("au-tpl", i))
                .gap(px(8.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(7.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISE2)))
                .child(icon("plus", 12., MUTED))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::para(tr(title))))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(new) = kinora_automations::add_template(id) {
                        v.list = kinora_automations::list();
                        if let Some(a) = v.list.iter().find(|a| a.id == new).cloned() {
                            v.start_edit(a, cx);
                        }
                    }
                    cx.notify();
                }))
        })))
    }

    fn row(&self, a: &Automation, cx: &mut Context<Self>) -> impl IntoElement {
        let id = a.id;
        let idx = id as usize;
        let now = atime::now();
        let tz = atime::System;
        let running = kinora_automations::is_running(id);
        let mut info: Vec<String> = vec![text::trigger_text(&a.trigger)];
        if !a.conditions.is_empty() {
            info.push(a.conditions.iter().map(text::condition_text).collect::<Vec<_>>().join(" · "));
        }
        let next = if a.enabled && a.trigger.is_timed() { a.next_due.or_else(|| kinora_automations::preview(&a.trigger, 1).first().copied()) } else { None };
        let last = a.last_run.map(|t| {
            let res = a.last_result.as_ref().map(|r| r.text.clone()).unwrap_or_default();
            (a.last_result.as_ref().map(|r| r.ok).unwrap_or(true), format!("{}: {} — {}", tr("Last run"), text::when_text(t, now, &tz), res))
        });
        let confirming = self.confirm_delete == Some(id);
        let mut c = card("").child(
            hrow()
                .gap(px(10.))
                .child(div().id(("au-en", idx)).flex_none().cursor_pointer().child(toggle(a.enabled)).on_click(cx.listener({
                    let on = a.enabled;
                    move |v, _, _, cx| {
                        kinora_automations::set_enabled(id, !on);
                        v.list = kinora_automations::list();
                        cx.notify();
                    }
                })))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .when(rtl(), |d| d.items_end())
                        .child(
                            hrow()
                                .gap(px(6.))
                                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::v(a.name.clone())))
                                .when(a.created_by == CreatedBy::Assistant, |d| d.child(div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(RAISE)).text_size(px(10.5)).text_color(rgb(MUTED)).child(rtl_text::t("Made by the assistant"))))
                                .when(running, |d| d.child(div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(0x123b2f)).text_size(px(10.5)).text_color(rgb(OK)).child(rtl_text::t("Running")))),
                        )
                        .child(muted(info.join(" · ")))
                        .children(next.map(|n| muted(format!("{}: {}", tr("Next run"), text::when_text(n, now, &tz)))))
                        .children(last.map(|(ok, t)| div().w_full().text_size(px(11.5)).text_color(rgb(if ok { MUTED } else { REC })).when(rtl(), |d| d.text_right()).child(rtl_text::para(t)))),
                )
                .child(button(("au-run", idx), tr("Run now")).child(icon("play", 11., FG)).on_click(move |_, _, _| kinora_automations::run_now(id)))
                .child(icon_button(("au-log", idx), "chart", 13.).on_click(cx.listener(move |v, _, _, cx| {
                    v.open_log = if v.open_log == Some(id) { None } else { Some(id) };
                    cx.notify();
                })))
                .child(icon_button(("au-edit", idx), "sliders", 13.).on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(a) = kinora_automations::get(id) {
                        v.start_edit(a, cx);
                    }
                    cx.notify();
                })))
                .child(icon_button(("au-dup", idx), "copy", 13.).on_click(cx.listener(move |v, _, _, cx| {
                    kinora_automations::duplicate(id);
                    v.list = kinora_automations::list();
                    cx.notify();
                })))
                .child(icon_button(("au-del", idx), "trash", 13.).on_click(cx.listener(move |v, _, _, cx| {
                    v.confirm_delete = Some(id);
                    cx.notify();
                }))),
        );
        if confirming {
            c = c.child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().text_size(px(12.)).text_color(rgb(FG)).child(rtl_text::t("Delete this automation and its run log?")))
                    .child(button(("au-del-yes", idx), tr("Delete")).on_click(cx.listener(move |v, _, _, cx| {
                        kinora_automations::delete(id);
                        v.confirm_delete = None;
                        if v.open_log == Some(id) {
                            v.open_log = None;
                        }
                        v.list = kinora_automations::list();
                        cx.notify();
                    })))
                    .child(button(("au-del-no", idx), tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.confirm_delete = None;
                        cx.notify();
                    }))),
            );
        }
        if self.open_log == Some(id) {
            c = c.child(self.log_panel(id));
        }
        c
    }

    fn log_panel(&self, id: u64) -> Div {
        let runs = kinora_automations::runs(id);
        let now = atime::now();
        let tz = atime::System;
        let mut d = div().w_full().flex().flex_col().gap(px(6.)).mt(px(4.)).p(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).child(label(tr("Run log (last 50)")));
        if runs.is_empty() {
            return d.child(muted(tr("It has not run yet.")));
        }
        for r in runs.iter() {
            let mut head = format!("{} · {}", text::when_text(r.at, now, &tz), text::cause_text(&r.cause));
            if !r.detail.is_empty() {
                head.push_str(&format!(" · {}", r.detail));
            }
            let color = if !r.skipped.is_empty() { MUTED } else if r.ok { OK } else { REC };
            let mut entry = div().w_full().flex().flex_col().gap(px(1.)).child(
                hrow()
                    .gap(px(6.))
                    .child(icon(if !r.skipped.is_empty() { "status-info" } else if r.ok { "status-ok" } else { "status-fail" }, 12., color))
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::v(head))),
            );
            if !r.skipped.is_empty() {
                entry = entry.child(muted(format!("{}: {}", tr("Skipped"), tr(&r.skipped))));
            }
            for s in &r.steps {
                let title = self.tool(&s.tool).map(|t| tr(&t.title)).unwrap_or_else(|| s.tool.clone());
                let mut line = format!("{title} — {}", text::how_text(&s.how));
                if !s.text.is_empty() {
                    line.push_str(&format!(": {}", s.text));
                }
                entry = entry.child(muted(line));
            }
            d = d.child(entry);
        }
        d
    }

    fn trigger_editor(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some(d) = self.draft.as_ref() else { return div() };
        let kind = d.a.trigger.kind();
        let mut c = div().w_full().flex().flex_col().gap(px(6.)).child(label(tr("When"))).child(hrow().gap(px(6.)).flex_wrap().children(TRIGGER_KINDS.iter().enumerate().map(|(i, (k, title))| {
            let k = *k;
            chip(("au-tk", i), tr(title), k == kind).on_click(cx.listener(move |v, _, _, cx| {
                v.set_trigger_kind(k, cx);
                cx.notify();
            }))
        })));
        match &d.a.trigger {
            Trigger::At { days, .. } => {
                c = c.child(self.field_row("Time (24-hour)", "t.time", "22:00", window, cx)).child(label(tr("Days (none chosen: every day)")));
                let chips = self.day_chips(days, "au-tday", |d, _, i| {
                    if let Trigger::At { days, .. } = &mut d.a.trigger {
                        if let Some(p) = days.iter().position(|x| *x == i) {
                            days.remove(p);
                        } else {
                            days.push(i);
                            days.sort();
                        }
                    }
                });
                c = c.child(chips(cx, 0));
            }
            Trigger::Every { .. } => {
                let hours = d.every_hours;
                c = c.child(
                    hrow()
                        .gap(px(6.))
                        .child(div().w(px(110.)).child(self.input("t.num", "60", window, cx)))
                        .child(chip("au-ev-m", tr("minutes"), !hours).on_click(cx.listener(|v, _, _, cx| {
                            v.edit_draft(|d| d.every_hours = false);
                            cx.notify();
                        })))
                        .child(chip("au-ev-h", tr("hours"), hours).on_click(cx.listener(|v, _, _, cx| {
                            v.edit_draft(|d| d.every_hours = true);
                            cx.notify();
                        }))),
                );
            }
            Trigger::Cron { .. } => {
                c = c.child(self.field_row("Cron: minute hour day month weekday", "t.expr", "0 9 * * 1-5", window, cx));
                if let Err(e) = kinora_automations::cron::Cron::parse(&self.text("t.expr")) {
                    c = c.child(div().text_size(px(11.5)).text_color(rgb(REC)).child(rtl_text::v(e)));
                }
                c = c.child(muted(tr("Examples: */30 * * * * (every 30 min) · 0 22 * * 5 (Fridays 22:00) · 0 9 1 * * (the 1st of each month)")));
            }
            Trigger::Startup { .. } => c = c.child(self.field_row("Wait (seconds)", "t.num", "30", window, cx)),
            Trigger::AppStart { .. } | Trigger::AppExit { .. } => c = c.child(self.field_row("App", "t.name", "Exe name or part of it, for example chrome.exe or VALORANT", window, cx)),
            Trigger::GameStart { .. } | Trigger::GameExit { .. } => c = c.child(self.field_row("Game", "t.name", "Empty: any game", window, cx)),
            Trigger::Idle { .. } | Trigger::BackFromIdle { .. } => c = c.child(self.field_row("Minutes away", "t.num", "10", window, cx)),
            Trigger::NetworkConnected { .. } => c = c.child(self.field_row("Wi-Fi name", "t.name", "Empty: any network", window, cx)),
            Trigger::DownloadFinished { .. } => c = c.child(self.field_row("File types", "t.name", "Empty: any type, for example zip, rar", window, cx)),
            Trigger::Prayer { prayer, .. } => {
                let cur = prayer.clone();
                let mut names: Vec<(&str, String)> = vec![("any", tr("Any prayer"))];
                names.extend(PRAYERS.iter().map(|p| (p.0, tr(kinora_faith::NAMES[p.1]))));
                c = c
                    .child(hrow().gap(px(6.)).flex_wrap().children(names.into_iter().enumerate().map(|(i, (k, title))| {
                        chip(("au-pr", i), title, cur == k).on_click(cx.listener(move |v, _, _, cx| {
                            v.edit_draft(|d| {
                                if let Trigger::Prayer { prayer, .. } = &mut d.a.trigger {
                                    *prayer = k.to_owned();
                                }
                            });
                            cx.notify();
                        }))
                    })))
                    .child(self.field_row("Minutes after (negative: before)", "t.num", "0", window, cx));
            }
            Trigger::FileAdded { .. } => {
                c = c
                    .child(
                        div().w_full().flex().flex_col().gap(px(4.)).child(label(tr("Folder (not its sub-folders)"))).child(
                            hrow().gap(px(6.)).child(self.input("t.folder", "Empty: the Downloads folder", window, cx)).child(icon_button("au-browse", "folder", 13.).on_click(cx.listener(|_, _, _, cx| {
                                let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose a folder").into()) });
                                cx.spawn(async move |this, cx| {
                                    let Ok(Ok(Some(paths))) = rx.await else { return };
                                    let Some(p) = paths.into_iter().next() else { return };
                                    let _ = this.update(cx, |v, cx| {
                                        v.set_input("t.folder", &p.to_string_lossy(), cx);
                                        cx.notify();
                                    });
                                })
                                .detach();
                            }))),
                        ),
                    )
                    .child(self.field_row("File name pattern", "t.pattern", "Empty: any file, for example *.zip", window, cx));
            }
            _ => {}
        }
        if let Ok(t) = self.build_trigger() {
            if t.is_timed() {
                let now = atime::now();
                let next = kinora_automations::preview(&t, 3);
                let txt = if next.is_empty() { tr("It never runs with this schedule") } else { next.iter().map(|n| text::when_text(*n, now, &atime::System)).collect::<Vec<_>>().join(" · ") };
                c = c.child(muted(format!("{}: {}", tr("Next runs"), txt)));
            }
        }
        c
    }

    fn conditions_editor(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let Some(d) = self.draft.as_ref() else { return div() };
        let mut c = div().w_full().flex().flex_col().gap(px(6.)).child(label(tr("Only if (optional)")));
        for (row, (uid, cond)) in d.conds.iter().enumerate() {
            let uid = *uid;
            let mut r = div().w_full().flex().flex_col().gap(px(4.)).p(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).child(
                hrow()
                    .gap(px(6.))
                    .child(div().flex_1().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::t(CONDITION_KINDS.iter().find(|k| k.0 == cond.kind()).map(|k| k.1).unwrap_or(""))))
                    .child(icon_button(("au-cx", uid), "x", 11.).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit_draft(|d| d.conds.retain(|c| c.0 != uid));
                        cx.notify();
                    }))),
            );
            match cond {
                Condition::TimeWindow { .. } => {
                    r = r.child(hrow().gap(px(6.)).child(self.input(&format!("c{uid}.from"), "09:00", window, cx)).child(div().text_color(rgb(MUTED)).child("–")).child(self.input(&format!("c{uid}.to"), "17:00", window, cx)));
                }
                Condition::Days { days } => {
                    let chips = self.day_chips(days, "au-cday", |d, row, i| {
                        if let Some((_, Condition::Days { days })) = d.conds.get_mut(row) {
                            if let Some(p) = days.iter().position(|x| *x == i) {
                                days.remove(p);
                            } else {
                                days.push(i);
                                days.sort();
                            }
                        }
                    });
                    r = r.child(chips(cx, row));
                }
                Condition::GameRunning { .. } => r = r.child(hrow().child(self.input(&format!("c{uid}.name"), "Empty: any game", window, cx))),
                Condition::AppRunning { .. } | Condition::AppNotRunning { .. } => r = r.child(hrow().child(self.input(&format!("c{uid}.name"), "Exe name, for example obs64.exe", window, cx))),
                _ => {}
            }
            c = c.child(r);
        }
        c.child(hrow().gap(px(6.)).flex_wrap().children(CONDITION_KINDS.iter().enumerate().map(|(i, (k, title))| {
            let k = *k;
            chip(("au-cadd", i), format!("+ {}", tr(title)), false).on_click(cx.listener(move |v, _, _, cx| {
                let cond = Condition::default_of(k);
                let uid = v.draft.as_ref().map(|d| d.uid + 1).unwrap_or(1);
                for (key, t) in condition_inputs(uid, &cond) {
                    v.set_input(&key, &t, cx);
                }
                v.edit_draft(|d| {
                    d.uid = uid;
                    d.conds.push((uid, cond));
                });
                cx.notify();
            }))
        })))
    }

    fn action_editor(&self, row: usize, uid: usize, a: &Action, count: usize, window: &Window, cx: &mut Context<Self>) -> Div {
        let tool = self.tool(&a.tool).cloned();
        let title = tool.as_ref().map(|t| tr(&t.title)).unwrap_or_else(|| a.tool.clone());
        let risk = tool.as_ref().map(|t| t.risk).unwrap_or(Risk::Confirm);
        let mut c = div().w_full().flex().flex_col().gap(px(6.)).p(px(10.)).rounded(px(8.)).bg(rgb(RAISE)).child(
            hrow()
                .gap(px(6.))
                .child(div().text_size(px(12.)).text_color(rgb(FAINT)).child(format!("{}.", row + 1)))
                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(rtl_text::v(title)))
                .child(risk_badge(risk))
                .child(div().flex_1())
                .when(row > 0, |d| {
                    d.child(icon_button(("au-up", uid), "chevron-left", 11.).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit_draft(|d| {
                            if let Some(i) = d.acts.iter().position(|x| x.0 == uid) {
                                if i > 0 {
                                    d.acts.swap(i, i - 1);
                                }
                            }
                        });
                        cx.notify();
                    })))
                })
                .when(row + 1 < count, |d| {
                    d.child(icon_button(("au-down", uid), "chevron-right", 11.).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit_draft(|d| {
                            if let Some(i) = d.acts.iter().position(|x| x.0 == uid) {
                                if i + 1 < d.acts.len() {
                                    d.acts.swap(i, i + 1);
                                }
                            }
                        });
                        cx.notify();
                    })))
                })
                .child(icon_button(("au-ax", uid), "x", 11.).on_click(cx.listener(move |v, _, _, cx| {
                    v.edit_draft(|d| d.acts.retain(|x| x.0 != uid));
                    cx.notify();
                }))),
        );
        let Some(tool) = tool else {
            return c.child(muted(trf!("Unknown action: %ls", a.tool))).child(muted(a.args.to_string()));
        };
        for f in forms::fields(&tool.schema) {
            let name = f.name.clone();
            let caption = if f.required { format!("{} *", f.name.replace('_', " ")) } else { f.name.replace('_', " ") };
            let mut field = div().w_full().flex().flex_col().gap(px(3.)).child(label(caption));
            match &f.kind {
                Kind::Bool => {
                    let cur = a.args.get(&name).and_then(Value::as_bool);
                    let mut opts: Vec<(Option<bool>, String)> = vec![(Some(true), tr("On")), (Some(false), tr("Off"))];
                    if !f.required {
                        opts.push((None, tr("Default")));
                    }
                    field = field.child(hrow().gap(px(6.)).children(opts.into_iter().enumerate().map(|(i, (val, t))| {
                        let n = name.clone();
                        chip(id_of(format!("au-b-{uid}-{n}-{i}")), t, cur == val).on_click(cx.listener(move |v, _, _, cx| {
                            set_arg(v, uid, &n, val.map(Value::Bool));
                            cx.notify();
                        }))
                    })));
                }
                Kind::Enum(list) => {
                    let cur = a.args.get(&name).and_then(Value::as_str).map(str::to_owned);
                    let mut opts: Vec<Option<String>> = list.iter().cloned().map(Some).collect();
                    if !f.required {
                        opts.insert(0, None);
                    }
                    field = field.child(hrow().gap(px(6.)).flex_wrap().children(opts.into_iter().enumerate().map(|(i, val)| {
                        let n = name.clone();
                        let t = val.clone().unwrap_or_else(|| tr("Default"));
                        chip(id_of(format!("au-e-{uid}-{n}-{i}")), t, cur == val).on_click(cx.listener(move |v, _, _, cx| {
                            set_arg(v, uid, &n, val.clone().map(Value::String));
                            cx.notify();
                        }))
                    })));
                }
                Kind::Multi(list) => {
                    let cur: Vec<String> = a.args.get(&name).and_then(Value::as_array).map(|x| x.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default();
                    field = field.child(muted(tr("None chosen: the default"))).child(hrow().gap(px(6.)).flex_wrap().children(list.iter().enumerate().map(|(i, val)| {
                        let n = name.clone();
                        let val = val.clone();
                        let on = cur.contains(&val);
                        chip(id_of(format!("au-m-{uid}-{n}-{i}")), val.clone(), on).on_click(cx.listener(move |v, _, _, cx| {
                            let mut cur: Vec<Value> = v.draft.as_ref().and_then(|d| d.acts.iter().find(|x| x.0 == uid)).and_then(|x| x.1.args.get(&n).and_then(Value::as_array).cloned()).unwrap_or_default();
                            if let Some(p) = cur.iter().position(|x| x.as_str() == Some(&val)) {
                                cur.remove(p);
                            } else {
                                cur.push(Value::String(val.clone()));
                            }
                            set_arg(v, uid, &n, (!cur.is_empty()).then_some(Value::Array(cur)));
                            cx.notify();
                        }))
                    })));
                }
                _ => {
                    let ph = match &f.kind {
                        Kind::Int { min, max } => format!("{} … {}", min.map(|m| m.to_string()).unwrap_or_default(), max.map(|m| m.to_string()).unwrap_or_default()),
                        Kind::Json => tr("true, false, a number or text"),
                        _ => String::new(),
                    };
                    field = field.child(hrow().child(self.input(&format!("a{uid}.{name}"), &ph, window, cx)));
                }
            }
            if !f.description.is_empty() {
                field = field.child(muted(f.description.clone()));
            }
            c = c.child(field);
        }
        if tool.risk == Risk::Confirm {
            c = c.child(self.confirm_choice(uid, a, cx));
        }
        c
    }

    fn confirm_choice(&self, uid: usize, a: &Action, cx: &mut Context<Self>) -> Div {
        let current = self.build_args(uid, a);
        let probe = current.as_ref().ok().map(|args| Action { tool: a.tool.clone(), args: args.clone(), approval: a.approval.clone() });
        let approvable = probe.as_ref().map(approval::approvable).unwrap_or(false);
        let valid = probe.as_ref().map(approval::is_valid).unwrap_or(false);
        let stale = a.approval.is_some() && !valid;
        let mut c = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(label(tr("Before it runs")))
            .child(
                hrow()
                    .gap(px(6.))
                    .flex_wrap()
                    .child(chip(("au-ask", uid), tr("Ask me each time"), !valid).on_click(cx.listener(move |v, _, _, cx| {
                        set_approval(v, uid, false);
                        cx.notify();
                    })))
                    .when(approvable, |d| {
                        d.child(chip(("au-appr", uid), tr("Allowed without asking (I approve now)"), valid).on_click(cx.listener(move |v, _, _, cx| {
                            set_approval(v, uid, true);
                            cx.notify();
                        })))
                    }),
            );
        if !approvable {
            c = c.child(muted(tr("It uses {{file}}, {{app}} or {{previous}}, so Kinora asks you each time with the real values.")));
        } else if valid {
            let h = a.approval.as_ref().map(|x| approval::short(&x.hash).to_owned()).unwrap_or_default();
            c = c.child(div().w_full().text_size(px(11.5)).text_color(rgb(WARN)).when(rtl(), |d| d.text_right()).child(rtl_text::para(trf!(
                "Runs without asking, exactly as shown (approval %ls). Changing any value resets it.",
                h
            ))));
        } else if stale {
            c = c.child(div().w_full().text_size(px(11.5)).text_color(rgb(WARN)).when(rtl(), |d| d.text_right()).child(rtl_text::para(tr("The values changed, so the approval was reset: Kinora asks each time until you approve again."))));
        }
        c
    }

    fn picker_card(&self, cx: &mut Context<Self>) -> Div {
        let mut c = div().w_full().flex().flex_col().gap(px(6.)).p(px(10.)).rounded(px(8.)).bg(rgb(RAISE)).border_1().border_color(rgb(LINE));
        let groups: [(&str, Box<dyn Fn(&Tool) -> bool>); 4] = [
            ("Kinora steps", Box::new(|t: &Tool| t.builtin)),
            ("Reads only", Box::new(|t: &Tool| !t.builtin && t.risk == Risk::Read)),
            ("Does it at once", Box::new(|t: &Tool| !t.builtin && t.risk == Risk::Safe)),
            ("Asks you first", Box::new(|t: &Tool| !t.builtin && t.risk == Risk::Confirm)),
        ];
        for (gi, (title, f)) in groups.iter().enumerate() {
            c = c.child(label(tr(title))).child(hrow().gap(px(6.)).flex_wrap().children(self.catalog.iter().enumerate().filter(|(_, t)| f(t)).map(|(i, t)| {
                let name = t.name.clone();
                chip(("au-pick", gi * 1000 + i), tr(&t.title), false).on_click(cx.listener(move |v, _, _, cx| {
                    let uid = v.draft.as_ref().map(|d| d.uid + 1).unwrap_or(1);
                    let a = Action::new(&name, json!({}));
                    v.action_inputs(uid, &a, cx);
                    v.edit_draft(|d| {
                        d.uid = uid;
                        d.acts.push((uid, a));
                    });
                    v.picker = false;
                    cx.notify();
                }))
            })));
        }
        c
    }

    fn editor(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let d = self.draft.as_ref()?;
        let is_new = d.a.id == 0 || !self.list.iter().any(|x| x.id == d.a.id);
        let timed = d.a.trigger.is_timed();
        let game_trigger = d.a.trigger.is_game_trigger();
        let (missed, games) = (d.a.run_if_missed, d.a.during_games);
        let count = d.acts.len();
        let acts: Vec<(usize, Action)> = d.acts.clone();
        let mut c = card(if is_new { "New automation" } else { "Edit automation" })
            .child(self.field_row("Name", "name", "For example: Friday cleanup", window, cx))
            .child(self.trigger_editor(window, cx))
            .child(self.conditions_editor(window, cx))
            .child(label(tr("Do")));
        for (row, (uid, a)) in acts.iter().enumerate() {
            c = c.child(self.action_editor(row, *uid, a, count, window, cx));
        }
        c = c.child(hrow().child(button("au-add-action", tr(if self.picker { "Close the list" } else { "Add an action" })).child(icon("plus", 12., FG)).on_click(cx.listener(|v, _, _, cx| {
            v.picker = !v.picker;
            cx.notify();
        }))));
        if self.picker {
            c = c.child(self.picker_card(cx));
        }
        c = c.child(label(tr("Options")));
        if timed {
            c = c.child(switch_row("au-missed", "Run once after a missed time", "When the PC slept or Kinora was closed at that time (within 6 hours)", missed).on_click(cx.listener(|v, _, _, cx| {
                v.edit_draft(|d| d.a.run_if_missed = !d.a.run_if_missed);
                cx.notify();
            })));
        }
        if !game_trigger {
            c = c.child(switch_row("au-games", "Also run while a game is running", "Off: it waits for the game to end (times) or is skipped (events)", games).on_click(cx.listener(|v, _, _, cx| {
                v.edit_draft(|d| d.a.during_games = !d.a.during_games);
                cx.notify();
            })));
        }
        if let Some(e) = &self.error {
            c = c.child(div().text_size(px(12.)).text_color(rgb(REC)).when(rtl(), |d| d.text_right()).child(rtl_text::para(e.clone())));
        }
        Some(
            c.child(
                hrow()
                    .gap(px(8.))
                    .pt(px(6.))
                    .child(primary_button("au-save", tr("Save")).on_click(cx.listener(|v, _, _, cx| {
                        v.save();
                        cx.notify();
                    })))
                    .child(button("au-cancel", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.draft = None;
                        v.inputs.clear();
                        v.error = None;
                        cx.notify();
                    }))),
            ),
        )
    }
}

fn set_arg(v: &mut AutomationsView, uid: usize, name: &str, val: Option<Value>) {
    v.edit_draft(|d| {
        if let Some((_, a)) = d.acts.iter_mut().find(|x| x.0 == uid) {
            if !a.args.is_object() {
                a.args = json!({});
            }
            match val {
                Some(x) => a.args[name] = x,
                None => {
                    if let Value::Object(m) = &mut a.args {
                        m.remove(name);
                    }
                }
            }
        }
    });
}

fn set_approval(v: &mut AutomationsView, uid: usize, allow: bool) {
    let Some(a) = v.draft.as_ref().and_then(|d| d.acts.iter().find(|x| x.0 == uid)).map(|x| x.1.clone()) else { return };
    if !allow {
        v.edit_draft(|d| {
            if let Some((_, a)) = d.acts.iter_mut().find(|x| x.0 == uid) {
                a.approval = None;
            }
        });
        return;
    }
    match v.build_args(uid, &a) {
        Ok(args) => {
            // the approval covers exactly these values
            let probe = Action { tool: a.tool.clone(), args: args.clone(), approval: None };
            let ap = approval::approve(&probe, atime::now());
            v.edit_draft(|d| {
                if let Some((_, a)) = d.acts.iter_mut().find(|x| x.0 == uid) {
                    a.approval = ap;
                }
            });
            v.error = None;
        }
        Err(e) => v.error = Some(e),
    }
}

impl Render for AutomationsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<AnyElement> = self.list.clone().iter().map(|a| self.row(a, cx).into_any_element()).collect();
        let editor = self.editor(window, cx);
        let editing = editor.is_some();
        let master = settings::get_bool(keys::ENABLED, true);
        div().size_full().bg(rgb(BG)).font_family(ui_font()).child(
            div()
                .id("automations-scroll")
                .size_full()
                .overflow_y_scroll()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(self.header(cx))
                .children(kinora_automations::load_error().map(|e| card("").child(div().text_size(px(12.)).text_color(rgb(REC)).child(rtl_text::v(e)))))
                .when(!master, |d| d.child(card("").child(muted(tr("Automations are turned off: nothing runs until you switch them on.")))))
                .children(editor)
                .children(rows)
                .when(self.list.is_empty() && !editing, |d| d.child(muted(tr("No automations yet. Start from a template or make your own."))))
                .when(!editing, |d| {
                    d.child(hrow().child(primary_button("au-new", tr("New automation")).child(icon("plus", 12., BG)).on_click(cx.listener(|v, _, _, cx| {
                        let mut a = Automation::new(&tr("New automation"), Trigger::default_of("at"), vec![]);
                        a.id = 0;
                        v.start_edit(a, cx);
                        cx.notify();
                    }))))
                    .child(self.templates_card(cx))
                }),
        )
    }
}
