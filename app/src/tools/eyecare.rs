//! "Eye care & breaks" view: what comes next (20-20-20, stand-up, water), why a due reminder
//! waits (game, full-screen app, recording, call), take a break now / snooze / skip, the
//! reminders' switches and intervals, today's and this week's breaks, a stretching tip and the
//! Night light reminder. Logic: `kinora_wellbeing` (shell-thread scheduler + `api`). The view
//! polls the live state only while it is drawn.

use super::game::{card, hrow, muted, rtl, switch_row};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, v};
use crate::theme::*;
use kinora_wellbeing::chrono::{Datelike, Duration as Days, Local, NaiveDate, TimeZone};
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{services, settings, tr, trf};
use kinora_wellbeing::api;
use kinora_wellbeing::breaks::{DayStats, Kind, TIPS};
use kinora_wellbeing::{keys, module};
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "eyecare", title: "Eye care & breaks", icon: "eye", group: Group::Wellbeing };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| EyeCareView { seen: 0, polling: false, rendered: false, stats: None, loading: false }).into()
}

pub struct EyeCareView {
    seen: u64,
    polling: bool,
    rendered: bool,
    stats: Option<Vec<(NaiveDate, DayStats)>>,
    loading: bool,
}

fn generation() -> u64 {
    api::live_generation().wrapping_mul(31).wrapping_add(api::generation())
}

fn mins_left(secs: Option<u32>) -> Option<u32> {
    secs.map(|s| s.div_ceil(60))
}

fn weekday_short(d: kinora_wellbeing::chrono::Weekday) -> &'static str {
    use kinora_wellbeing::chrono::Weekday::*;
    match d {
        Mon => "Mon",
        Tue => "Tue",
        Wed => "Wed",
        Thu => "Thu",
        Fri => "Fri",
        Sat => "Sat",
        Sun => "Sun",
    }
}

fn big(text: impl Into<SharedString>, color: u32) -> Div {
    div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(color)).child(v(text))
}

fn row(icon_name: &str, label: String, value: String, color: u32) -> Div {
    hrow()
        .w_full()
        .gap(px(10.))
        .py(px(3.))
        .child(icon(icon_name, 16., color))
        .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(v(label)))
        .child(div().flex_none().text_size(px(12.5)).text_color(rgb(MUTED)).child(v(value)))
}

/// Interval chips for a `wellbeing.*.every` key.
fn interval_chips(prefix: &'static str, key: &'static str, def: f64, choices: &'static [u32], cx: &mut Context<EyeCareView>) -> Div {
    let cur = settings::get_num(key, def).round() as u32;
    let mut r = hrow().flex_wrap().gap(px(6.));
    for m in choices {
        let m = *m;
        r = r.child(chip(SharedString::from(format!("{prefix}-{m}")), trf!("%d min", m), cur == m).on_click(cx.listener(move |_, _, _, cx| {
            settings::set_num(key, m as f64);
            cx.notify();
        })));
    }
    r
}

impl EyeCareView {
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        self.polling = true;
        cx.spawn(async move |this, cx| {
            let mut n = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_millis(1000)).await;
                n += 1;
                let g = generation();
                let keep = this.update(cx, |v, cx| {
                    if n.is_multiple_of(10) {
                        if !v.rendered {
                            v.polling = false;
                            return false;
                        }
                        v.rendered = false;
                        cx.notify();
                    }
                    if g != v.seen {
                        v.seen = g;
                        v.load_stats(cx);
                        cx.notify();
                    }
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    fn load_stats(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        cx.spawn(async move |this, cx| {
            let s = cx
                .background_executor()
                .spawn(async move {
                    let today = Local::now().date_naive();
                    (0..7).rev().map(|i| today - Days::days(i)).map(|d| (d, api::break_stats(d))).collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.loading = false;
                v.stats = Some(s);
                cx.notify();
            });
        })
        .detach();
    }

    fn status(&self, cx: &mut Context<Self>) -> Div {
        let l = api::live();
        let now = kinora_wellbeing::chrono::Utc::now().timestamp();
        let mut c = card("");
        if !l.running {
            return c.child(muted(tr("Break reminders start with Kinora's background service.")));
        }
        if let Some(left) = l.countdown {
            return c
                .child(label(tr("Eye break")))
                .child(big(trf!("Look about 6 m (20 ft) away · %d s", left), ZOOM))
                .child(muted(tr("Let your eyes relax on something far away; blink slowly.")))
                .child(hrow().child(button("ec-skip-now", tr("Skip")).on_click(cx.listener(|_, _, _, cx| {
                    api::skip();
                    cx.notify();
                }))));
        }
        let snoozed = l.snoozed_until > now;
        let (title, color) = if snoozed {
            let at = Local.timestamp_opt(l.snoozed_until, 0).single().map(|d| d.format("%H:%M").to_string()).unwrap_or_default();
            (trf!("Reminders snoozed until %ls", at), MUTED)
        } else if !l.present {
            (tr("You are away: time away counts as a break"), MUTED)
        } else if let Some(r) = l.waiting {
            (trf!("A break is due. It waits for %ls to end.", tr(r)), 0xf5a524)
        } else {
            match l.next.iter().enumerate().filter_map(|(i, n)| n.map(|n| (n, i))).min() {
                Some((secs, i)) => {
                    let what = [tr("Eye break"), tr("Stand-up break"), tr("Water")][i].clone();
                    (trf!("%ls in about %ls", what, api::fmt_dur(secs.max(60))), FG)
                }
                None => (tr("All reminders are off"), MUTED),
            }
        };
        c = c.child(label(tr("Next"))).child(big(title, color));
        let lines = [
            (Kind::Eye, "eye", tr("Rest your eyes (20-20-20)")),
            (Kind::Stand, "flag", tr("Stand up & stretch")),
            (Kind::Water, "sparkle", tr("Drink water")),
        ];
        for (k, ic, name) in lines {
            let value = match mins_left(l.next[k.index()]) {
                Some(0) => tr("Due"),
                Some(m) => trf!("in %d min of use", m),
                None => tr("Off"),
            };
            c = c.child(row(ic, name, value, if l.next[k.index()].is_some() { FG } else { FAINT }));
        }
        c = c.child(
            hrow()
                .flex_wrap()
                .gap(px(8.))
                .pt(px(6.))
                .child(primary_button("ec-eye-now", tr("Rest my eyes now")).on_click(cx.listener(|_, _, _, cx| {
                    api::take_break(Kind::Eye);
                    cx.notify();
                })))
                .child(button("ec-stand-now", tr("Stand-up break now")).on_click(cx.listener(|_, _, _, cx| {
                    api::take_break(Kind::Stand);
                    cx.notify();
                })))
                .when(!snoozed, |d| {
                    d.child(button("ec-snooze30", tr("Snooze 30 min")).on_click(cx.listener(|_, _, _, cx| {
                        api::snooze(30);
                        cx.notify();
                    })))
                    .child(button("ec-snooze60", tr("Snooze 1 hour")).on_click(cx.listener(|_, _, _, cx| {
                        api::snooze(60);
                        cx.notify();
                    })))
                })
                .when(snoozed, |d| {
                    d.child(button("ec-unsnooze", tr("Resume reminders")).on_click(cx.listener(|_, _, _, cx| {
                        api::snooze(0);
                        cx.notify();
                    })))
                })
                .child(button("ec-skip", tr("Skip next break")).on_click(cx.listener(|_, _, _, cx| {
                    api::skip();
                    cx.notify();
                }))),
        );
        c.child(muted(tr("Reminders never show during games, full-screen apps or recordings, and wait while you are away. Time away counts as a break.")))
    }

    fn reminders(&self, cx: &mut Context<Self>) -> Div {
        let eye = settings::get_bool(keys::EYE_ON, true);
        let stand = settings::get_bool(keys::STAND_ON, true);
        let water = settings::get_bool(keys::WATER_ON, false);
        let calls = settings::get_bool(keys::QUIET_CALLS, true);
        let flip = |key: &'static str, cur: bool| {
            move |_: &mut EyeCareView, _: &ClickEvent, _: &mut Window, cx: &mut Context<EyeCareView>| {
                settings::set_bool(key, !cur);
                cx.notify();
            }
        };
        card("Reminders")
            .child(switch_row("ec-eye-on", "Remind me to rest my eyes", "Look at something 6 m (20 ft) away for 20 seconds", eye).on_click(cx.listener(flip(keys::EYE_ON, eye))))
            .when(eye, |d| d.child(interval_chips("ec-eye", keys::EYE_EVERY, 20.0, &[15, 20, 30, 45], cx)))
            .child(switch_row("ec-stand-on", "Remind me to stand up", "With a short stretching tip", stand).on_click(cx.listener(flip(keys::STAND_ON, stand))))
            .when(stand, |d| d.child(interval_chips("ec-stand", keys::STAND_EVERY, 50.0, &[30, 45, 50, 60, 90], cx)))
            .child(switch_row("ec-water-on", "Remind me to drink water", "", water).on_click(cx.listener(flip(keys::WATER_ON, water))))
            .when(water, |d| d.child(interval_chips("ec-water", keys::WATER_EVERY, 60.0, &[30, 60, 90, 120], cx)))
            .child(switch_row("ec-calls", "Hold reminders during calls", "While another app uses the microphone", calls).on_click(cx.listener(flip(keys::QUIET_CALLS, calls))))
            .child(hrow().child(button("ec-more", tr("More settings")).child(icon("gear", 12., FG)).on_click(cx.listener(|_, _, _, _| services::open_settings(keys::PAGE_EYES)))))
    }

    fn stats_card(&self) -> Div {
        let mut c = card("Breaks");
        let Some(stats) = &self.stats else { return c.child(muted(tr("Loading…"))) };
        let today = stats.last().map(|(_, s)| *s).unwrap_or_default();
        let e = Kind::Eye.index();
        let s = Kind::Stand.index();
        let w = Kind::Water.index();
        c = c
            .child(label(tr("Today")))
            .child(row("eye", tr("Eye breaks taken"), trf!("%d of %d", today.taken[e], today.shown[e].max(today.taken[e])), FG))
            .child(row("flag", tr("Stand-up breaks taken"), trf!("%d of %d", today.taken[s], today.shown[s].max(today.taken[s])), FG))
            .child(row("sparkle", tr("Water reminders"), trf!("%d", today.shown[w]), FG));
        let max = stats.iter().map(|(_, d)| d.taken[e] + d.taken[s]).max().unwrap_or(0).max(4);
        let mut bars = div().w_full().h(px(70.)).flex().items_end().gap(px(10.));
        let mut labels = div().w_full().flex().gap(px(10.));
        for (day, d) in stats {
            let eye = d.taken[e] as f32 / max as f32;
            let st = d.taken[s] as f32 / max as f32;
            bars = bars.child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_end()
                    .child(div().w_full().h(relative(st)).bg(rgb(OK)).rounded(px(2.)))
                    .child(div().w_full().h(relative(eye)).bg(rgb(ZOOM)).rounded(px(2.))),
            );
            labels = labels.child(div().flex_1().flex().justify_center().text_size(px(10.5)).text_color(rgb(FAINT)).child(t(weekday_short(day.weekday()))));
        }
        c.child(div().pt(px(6.)).child(label(tr("Last 7 days"))))
            .child(bars)
            .child(labels)
            .child(
                hrow()
                    .gap(px(14.))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(hrow().gap(px(5.)).child(div().size(px(9.)).rounded_full().bg(rgb(ZOOM))).child(t("Eye breaks")))
                    .child(hrow().gap(px(5.)).child(div().size(px(9.)).rounded_full().bg(rgb(OK))).child(t("Stand-up breaks"))),
            )
    }

    fn extras(&self, cx: &mut Context<Self>) -> Div {
        let tip = TIPS[(Local::now().timestamp() / 3600) as usize % TIPS.len()];
        let night = settings::get_bool(keys::NIGHT_ON, false);
        let at = settings::get_str(keys::NIGHT_AT, "19:00");
        card("")
            .child(label(tr("Tip")))
            .child(div().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::tpara(tip)))
            .child(div().pt(px(8.)).child(label(tr("Night light"))))
            .child(
                switch_row("ec-night", "Evening reminder to turn on Night light", "Windows has no public switch for Night light, so Kinora reminds you and opens its settings", night).on_click(
                    cx.listener(move |_, _, _, cx| {
                        settings::set_bool(keys::NIGHT_ON, !night);
                        cx.notify();
                    }),
                ),
            )
            .when(night, |d| d.child(muted(trf!("Every evening at %ls (change it in Settings).", at))))
            .child(hrow().child(button("ec-nightlight", tr("Open Night light settings")).child(icon("monitor", 12., FG)).on_click(cx.listener(|_, _, _, _| module::open_night_light()))))
    }
}

impl Render for EyeCareView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered = true;
        if !self.polling {
            self.start_poll(cx);
        }
        if self.stats.is_none() {
            self.load_stats(cx);
        }
        let body = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(self.status(cx))
            .child(hrow().w_full().flex_wrap().items_start().gap(px(12.)).child(self.reminders(cx).flex_1().min_w(px(320.))).child(self.stats_card().flex_1().min_w(px(280.))))
            .child(self.extras(cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .font_family(ui_font())
            .child(
                hrow()
                    .w_full()
                    .child(div().flex_1().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(t("Eye care & breaks"))),
            )
            .child(div().id("ec-body").flex_1().min_h_0().overflow_y_scroll().child(body))
    }
}
