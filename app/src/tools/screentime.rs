//! "Screen time" view: today's timeline (stacked categories per hour), category donut, top apps
//! and sites (click a category to change it, hide an app from tracking), the week, focus vs
//! gaming, goals ("Games ≤ 2 h on workdays"), CSV export and the privacy controls (pause,
//! delete history, excluded apps). Logic and data: `kinora_wellbeing::api`. Data is loaded on a
//! background executor; the view polls the data generation only while it is on screen.

use super::game::{card, hrow, muted, rtl};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, v};
use crate::theme::*;
use kinora_wellbeing::chrono::{Datelike, Duration as Days, Local, NaiveDate, Weekday};
use gpui::prelude::*;
use gpui::*;
use kinora_productivity::search::icons;
use kinora_shell_core::{services, settings, tr, trf};
use kinora_wellbeing::api::{self, fmt_dur, fmt_short};
use kinora_wellbeing::category::{Category, COUNT};
use kinora_wellbeing::goals::{Days as GoalDays, Goal, Target};
use kinora_wellbeing::keys;
use kinora_wellbeing::report::{focus_vs_gaming, sum, Cats, DayReport};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "screentime", title: "Screen time", icon: "chart", group: Group::Wellbeing };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| ScreenTimeView::new()).into()
}

/// Category colors (index = `Category::index`).
pub(super) const CAT_COLORS: [u32; COUNT] = [ZOOM, CLIP, 0xff6b5a, 0xf5a524, OK, 0x6a6878];

fn cat_color(c: Category) -> u32 {
    CAT_COLORS[c.index()]
}

struct Data {
    date: NaiveDate,
    day: DayReport,
    week: Vec<(NaiveDate, Cats)>,
    names: HashMap<String, String>,
    icon_keys: HashMap<String, String>,
}

#[derive(Clone)]
struct Draft {
    /// 0 = total, 1.. = Category::ALL[i - 1].
    target: usize,
    minutes: u32,
    days: GoalDays,
}

pub struct ScreenTimeView {
    date: NaiveDate,
    data: Option<Data>,
    loading: bool,
    again: bool,
    seen: u64,
    seen_icons: u64,
    polling: bool,
    rendered: bool,
    all_apps: bool,
    confirm_delete: bool,
    draft: Option<Draft>,
    message: Option<(String, bool)>,
    icons: HashMap<String, Option<Arc<RenderImage>>>,
}

fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn data_generation() -> u64 {
    api::generation()
}

fn weekday_short(d: Weekday) -> &'static str {
    match d {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

fn weekday_long(d: Weekday) -> &'static str {
    match d {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

fn day_title(d: NaiveDate) -> String {
    let t = today();
    if d == t {
        tr("Today")
    } else if d == t - Days::days(1) {
        tr("Yesterday")
    } else {
        format!("{} {}/{}", tr(weekday_long(d.weekday())), d.day(), d.month())
    }
}

fn documents_dir() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE").map(|p| std::path::PathBuf::from(p).join("Documents")).unwrap_or_else(kinora_shell_core::util::data_dir)
}

fn load(date: NaiveDate) -> Data {
    let day = api::report(date);
    let week = api::week(date);
    let mut names = HashMap::new();
    let mut icon_keys = HashMap::new();
    let mut ids: Vec<String> = day.apps.iter().map(|a| a.app.clone()).collect();
    ids.extend(settings::get_list(keys::EXCLUDE));
    for g in api::goals() {
        if let Target::App(a) = g.target {
            ids.push(a);
        }
    }
    for a in ids {
        names.insert(a.clone(), api::app_name(&a));
        icon_keys.insert(a.clone(), api::icon_key(&a));
    }
    Data { date, day, week, names, icon_keys }
}

/// A vertical bar of stacked categories; `frac` of the full height.
fn stacked(cats: &Cats, max: u32, highlight: bool) -> Div {
    let total: u32 = cats.iter().sum();
    let frac = if max == 0 { 0.0 } else { total as f32 / max as f32 };
    let mut col = div().w_full().h(relative(frac.clamp(0.0, 1.0))).flex().flex_col_reverse().rounded(px(3.)).overflow_hidden();
    if total > 0 {
        for c in Category::ALL {
            let v = cats[c.index()];
            if v > 0 {
                col = col.child(div().w_full().h(relative(v as f32 / total as f32)).bg(rgb(cat_color(c))));
            }
        }
    }
    div()
        .flex_1()
        .min_w(px(4.))
        .h_full()
        .flex()
        .flex_col()
        .justify_end()
        .rounded(px(3.))
        .when(highlight, |d| d.bg(rgba(0xffffff0d)))
        .child(col)
}

/// Category donut (canvas) with the total in the middle.
fn donut(cats: Cats, total: u32, size: f32) -> Div {
    let paint = canvas(
        |_, _, _| {},
        move |b: Bounds<Pixels>, _, window: &mut Window, _| {
            let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
            let (cx0, cy0) = (f32::from(b.origin.x) + w / 2.0, f32::from(b.origin.y) + h / 2.0);
            let thick = 16.0;
            let r = w.min(h) / 2.0 - thick / 2.0 - 1.0;
            let ring = |from: f32, to: f32, color: u32, window: &mut Window| {
                let steps = (((to - from) / std::f32::consts::TAU) * 96.0).ceil().max(2.0) as usize;
                let mut pb = PathBuilder::stroke(px(thick));
                for i in 0..=steps {
                    let a = from + (to - from) * i as f32 / steps as f32 - std::f32::consts::FRAC_PI_2;
                    let p = point(px(cx0 + r * a.cos()), px(cy0 + r * a.sin()));
                    if i == 0 {
                        pb.move_to(p)
                    } else {
                        pb.line_to(p)
                    }
                }
                if let Ok(path) = pb.build() {
                    window.paint_path(path, rgb(color));
                }
            };
            if total == 0 {
                ring(0.0, std::f32::consts::TAU, LINE, window);
                return;
            }
            let gap = if cats.iter().filter(|v| **v > 0).count() > 1 { 0.03 } else { 0.0 };
            let mut a = 0.0f32;
            for c in Category::ALL {
                let v = cats[c.index()];
                if v == 0 {
                    continue;
                }
                let sweep = v as f32 / total as f32 * std::f32::consts::TAU;
                if sweep > gap * 2.0 {
                    ring(a + gap, a + sweep - gap, cat_color(c), window);
                }
                a += sweep;
            }
        },
    )
    .size_full();
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(paint)
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(fmt_dur(total))))
                .child(div().text_size(px(10.5)).text_color(rgb(MUTED)).child(t("total"))),
        )
}

/// Chevron button pointing left or right (the icon points down).
fn arrow_button(id: &'static str, left: bool) -> Stateful<Div> {
    let angle = if left { std::f32::consts::FRAC_PI_2 } else { -std::f32::consts::FRAC_PI_2 };
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(icon("chevron", 12., FG).with_transformation(Transformation::rotate(radians(angle))))
}

fn dot(color: u32) -> Div {
    div().flex_none().size(px(9.)).rounded_full().bg(rgb(color))
}

fn hbar(frac: f32, color: u32) -> Div {
    let fill = div().absolute().top_0().h_full().rounded_full().bg(rgb(color)).w(relative(frac.clamp(0.0, 1.0)));
    let fill = if rtl() { fill.right_0() } else { fill.left_0() };
    div().relative().h(px(4.)).w_full().rounded_full().bg(rgb(LINE)).child(fill)
}

fn tile(title: &str, value: String, sub: String, color: u32) -> Div {
    div()
        .flex_1()
        .min_w(px(150.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .p(px(SP_CARD))
        .rounded(px(12.))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
        .when(rtl(), |d| d.items_end())
        .child(label(tr(title)))
        .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(color)).child(v(value)))
        .when(!sub.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(sub))))
}

fn cat_chip(id: impl Into<ElementId>, c: Category) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .when(rtl(), |d| d.flex_row_reverse())
        .px(px(8.))
        .py(px(3.))
        .rounded(px(6.))
        .bg(rgb(RAISE))
        .text_size(px(11.))
        .text_color(rgb(MUTED))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)).text_color(rgb(FG)))
        .child(dot(cat_color(c)))
        .child(t(c.label()))
}

impl ScreenTimeView {
    fn new() -> Self {
        ScreenTimeView {
            date: today(),
            data: None,
            loading: false,
            again: false,
            seen: 0,
            seen_icons: 0,
            polling: false,
            rendered: false,
            all_apps: false,
            confirm_delete: false,
            draft: None,
            message: None,
            icons: HashMap::new(),
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.again = true;
            return;
        }
        self.loading = true;
        let date = self.date;
        cx.spawn(async move |this, cx| {
            let data = cx.background_executor().spawn(async move { load(date) }).await;
            let _ = this.update(cx, |v, cx| {
                v.loading = false;
                if data.date == v.date {
                    v.data = Some(data);
                }
                if std::mem::take(&mut v.again) || v.date != date {
                    v.reload(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Poll the data generation every 2 s while the view is drawn; stop once it is not (a
    /// redraw request that never renders means the view is hidden).
    fn start_poll(&mut self, cx: &mut Context<Self>) {
        self.polling = true;
        cx.spawn(async move |this, cx| {
            let mut n = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                n += 1;
                let g = data_generation();
                let ig = icons::generation();
                let keep = this.update(cx, |v, cx| {
                    if n.is_multiple_of(5) {
                        if !v.rendered {
                            v.polling = false;
                            return false;
                        }
                        v.rendered = false;
                        cx.notify();
                    }
                    if g != v.seen {
                        v.seen = g;
                        if v.date == today() || v.data.is_none() {
                            v.reload(cx);
                        }
                        cx.notify();
                    }
                    if ig != v.seen_icons {
                        // App icons arrived: redraw (icons not loaded yet are not cached).
                        v.seen_icons = ig;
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

    fn set_date(&mut self, d: NaiveDate, cx: &mut Context<Self>) {
        let d = d.min(today());
        if d != self.date {
            self.date = d;
            self.reload(cx);
            cx.notify();
        }
    }

    fn icon_for(&mut self, key: &str) -> Option<Arc<RenderImage>> {
        if key.is_empty() {
            return None;
        }
        if let Some(i) = self.icons.get(key) {
            return i.clone();
        }
        let Some(loaded) = icons::get(key) else {
            icons::request(key);
            return None;
        };
        let img = loaded.and_then(|ic| {
            let buf = image::RgbaImage::from_raw(ic.width, ic.height, ic.bgra.clone())?;
            Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
        });
        if self.icons.len() > 500 {
            self.icons.clear();
        }
        self.icons.insert(key.to_owned(), img.clone());
        img
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let name = format!("kinora-screen-time-{}.csv", today().format("%Y-%m-%d"));
        let rx = cx.prompt_for_new_path(&documents_dir(), Some(name.as_str()));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let p2 = path.clone();
            let r = cx
                .background_executor()
                .spawn(async move {
                    let from = api::first_day().unwrap_or_else(today).min(today());
                    api::export_csv(&p2, from, today())
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.message = Some(match r {
                    Ok(n) => (trf!("Exported %d rows to %ls", n, path.display().to_string()), false),
                    Err(e) => (format!("{} {e}", tr("Export failed:")), true),
                });
                cx.notify();
            });
        })
        .detach();
    }

    // ---- sections --------------------------------------------------------------------------------

    fn header(&self, cx: &mut Context<Self>) -> Div {
        let paused = api::paused();
        let is_today = self.date == today();
        // Previous day points "back" in the reading direction.
        let nav = hrow()
            .gap(px(4.))
            .child(arrow_button("st-prev", !rtl()).on_click(cx.listener(|v, _, _, cx| {
                let d = v.date - Days::days(1);
                v.set_date(d, cx)
            })))
            .child(div().min_w(px(120.)).flex().justify_center().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(rgb(FG)).child(v(day_title(self.date))))
            .child(arrow_button("st-next", rtl()).when(is_today, |d| d.opacity(0.3)).on_click(cx.listener(|v, _, _, cx| {
                let d = v.date + Days::days(1);
                v.set_date(d, cx)
            })))
            .when(!is_today, |d| d.child(button("st-today", tr("Today")).on_click(cx.listener(|v, _, _, cx| v.set_date(today(), cx)))));
        hrow()
            .w_full()
            .gap(px(10.))
            .flex_wrap()
            .child(div().flex_1().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(t("Screen time")))
            .child(nav)
            .child(
                button("st-pause", if paused { tr("Resume tracking") } else { tr("Pause tracking") })
                    .child(icon(if paused { "play" } else { "pause" }, 12., FG))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if !settings::get_bool(keys::ENABLED, true) {
                            settings::set_bool(keys::ENABLED, true);
                            api::set_paused(false);
                        } else {
                            api::set_paused(!paused);
                        }
                        cx.notify();
                    })),
            )
            .child(button("st-export", tr("Export CSV")).child(icon("export", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.export(cx))))
    }

    fn summary(&self, d: &Data) -> Div {
        let (focus, games) = focus_vs_gaming(&d.day.cats);
        let top = Category::ALL.into_iter().filter(|c| d.day.cat(*c) > 0).max_by_key(|c| d.day.cat(*c));
        let live = api::live();
        let now = if d.date == today() {
            match (&live.current, live.recording) {
                (Some(a), true) => trf!("Now: %ls", api::app_name(a)),
                _ if api::paused() => tr("Tracking is paused"),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        hrow()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap(px(10.))
            .child(tile("Screen time", fmt_dur(d.day.total), now, FG))
            .child(tile("Focus (Work & Dev)", fmt_dur(focus), pct_of(focus, d.day.total), cat_color(Category::Work)))
            .child(tile("Gaming", fmt_dur(games), pct_of(games, d.day.total), cat_color(Category::Games)))
            .child(tile("Most used", top.map(|c| tr(c.label())).unwrap_or_else(|| "–".into()), top.map(|c| fmt_dur(d.day.cat(c))).unwrap_or_default(), top.map(cat_color).unwrap_or(MUTED)))
    }

    fn timeline(&self, d: &Data) -> Div {
        let max = d.day.hours.iter().map(|h| h.iter().sum::<u32>()).max().unwrap_or(0).max(15 * 60);
        let now_h = if d.date == today() { Some(kinora_wellbeing::chrono::Timelike::hour(&Local::now()) as usize) } else { None };
        let mut bars = div().w_full().h(px(120.)).flex().items_end().gap(px(3.));
        for (i, h) in d.day.hours.iter().enumerate() {
            bars = bars.child(stacked(h, max, now_h == Some(i)));
        }
        let mut axis = div().w_full().flex().justify_between().text_size(px(10.5)).text_color(rgb(FAINT));
        for h in [0, 6, 12, 18, 24] {
            axis = axis.child(div().child(format!("{h:02}:00")));
        }
        card("")
            .child(hrow().w_full().child(div().flex_1().child(label(tr("Timeline")))).child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child(v(trf!("Peak hour: %ls", fmt_short(max))))))
            .child(bars)
            .child(axis)
            .child(legend())
    }

    fn categories(&self, d: &Data) -> Div {
        let mut list = div().flex_1().min_w(px(160.)).flex().flex_col().gap(px(6.));
        for c in Category::ALL {
            let secs = d.day.cat(c);
            if secs == 0 {
                continue;
            }
            list = list.child(
                hrow()
                    .w_full()
                    .gap(px(8.))
                    .text_size(px(12.5))
                    .child(dot(cat_color(c)))
                    .child(div().flex_1().min_w_0().text_color(rgb(FG)).when(rtl(), |x| x.text_right()).child(t(c.label())))
                    .child(div().flex_none().text_color(rgb(MUTED)).child(v(fmt_dur(secs))))
                    .child(div().flex_none().w(px(38.)).text_color(rgb(FAINT)).text_right().child(v(pct_of(secs, d.day.total)))),
            );
        }
        if d.day.total == 0 {
            list = list.child(muted(tr("Nothing recorded on this day.")));
        }
        card("Categories").flex_1().min_w(px(300.)).child(hrow().w_full().gap(px(16.)).items_center().child(donut(d.day.cats, d.day.total, 140.)).child(list))
    }

    fn apps(&mut self, d: &Data, cx: &mut Context<Self>) -> Div {
        let mut c = card("Top apps").flex_1().min_w(px(320.));
        let top = d.day.apps.first().map(|a| a.secs).unwrap_or(1).max(1);
        let n = if self.all_apps { d.day.apps.len() } else { d.day.apps.len().min(8) };
        for (i, a) in d.day.apps.iter().take(n).enumerate() {
            let name = d.names.get(&a.app).cloned().unwrap_or_else(|| api::app_name(&a.app));
            let ik = d.icon_keys.get(&a.app).cloned().unwrap_or_default();
            let img = self.icon_for(&ik);
            let app = a.app.clone();
            let app2 = a.app.clone();
            let cat = a.cat;
            c = c.child(
                hrow()
                    .id(SharedString::from(format!("st-app-{i}")))
                    .w_full()
                    .gap(px(10.))
                    .py(px(3.))
                    .child(super::startup::icon_or(img, "window", 22.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                hrow()
                                    .w_full()
                                    .gap(px(8.))
                                    .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().when(rtl(), |x| x.text_right()).child(v(name)))
                                    .child(div().flex_none().text_size(px(12.)).text_color(rgb(MUTED)).child(v(fmt_dur(a.secs)))),
                            )
                            .child(hbar(a.secs as f32 / top as f32, cat_color(cat))),
                    )
                    .child(cat_chip(SharedString::from(format!("st-cat-{i}")), cat).on_click(cx.listener(move |_, _, _, cx| {
                        api::set_category(&app, Some(cat.next()));
                        cx.notify();
                    })))
                    .child(icon_button(SharedString::from(format!("st-ex-{i}")), "eye-off", 13.).on_click(cx.listener(move |_, _, _, cx| {
                        api::set_excluded(&app2, true);
                        cx.notify();
                    }))),
            );
        }
        if d.day.apps.is_empty() {
            c = c.child(muted(tr("Nothing recorded on this day.")));
        } else {
            c = c.child(muted(tr("Click a category to change it. The eye button stops tracking an app.")));
        }
        if d.day.apps.len() > 8 {
            let all = self.all_apps;
            c = c.child(
                hrow().child(button("st-all", if all { tr("Show fewer") } else { trf!("Show all %d apps", d.day.apps.len()) }).on_click(cx.listener(|v, _, _, cx| {
                    v.all_apps = !v.all_apps;
                    cx.notify();
                }))),
            );
        }
        c
    }

    fn sites(&self, d: &Data, cx: &mut Context<Self>) -> Option<Div> {
        if d.day.sites.is_empty() {
            return None;
        }
        let top = d.day.sites[0].secs.max(1);
        let mut c = card("Websites");
        for (i, s) in d.day.sites.iter().take(10).enumerate() {
            let key = format!("site:{}", s.site);
            let cat = s.cat;
            c = c.child(
                hrow()
                    .id(SharedString::from(format!("st-site-{i}")))
                    .w_full()
                    .gap(px(10.))
                    .py(px(2.))
                    .child(icon("globe", 16., MUTED))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                hrow()
                                    .w_full()
                                    .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |x| x.text_right()).child(v(s.site.clone())))
                                    .child(div().flex_none().text_size(px(12.)).text_color(rgb(MUTED)).child(v(fmt_dur(s.secs)))),
                            )
                            .child(hbar(s.secs as f32 / top as f32, cat_color(cat))),
                    )
                    .child(cat_chip(SharedString::from(format!("st-scat-{i}")), cat).on_click(cx.listener(move |_, _, _, cx| {
                        api::set_category(&key, Some(cat.next()));
                        cx.notify();
                    }))),
            );
        }
        Some(c.child(muted(tr("Sites are guessed from browser window titles; only the site name is kept."))))
    }

    fn week(&self, d: &Data, cx: &mut Context<Self>) -> Div {
        let max = d.week.iter().map(|(_, c)| c.iter().sum::<u32>()).max().unwrap_or(0).max(3600);
        let mut bars = div().w_full().h(px(110.)).flex().items_end().gap(px(10.));
        let mut labels = div().w_full().flex().gap(px(10.));
        for (i, (day, cats)) in d.week.iter().enumerate() {
            let day = *day;
            let sel = day == self.date;
            bars = bars.child(
                div()
                    .id(SharedString::from(format!("st-wk-{i}")))
                    .flex_1()
                    .h_full()
                    .flex()
                    .cursor_pointer()
                    .child(stacked(cats, max, sel))
                    .on_click(cx.listener(move |v, _, _, cx| v.set_date(day, cx))),
            );
            let total: u32 = cats.iter().sum();
            labels = labels.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_size(px(10.5))
                    .text_color(rgb(if sel { FG } else { FAINT }))
                    .child(t(weekday_short(day.weekday())))
                    .child(div().text_color(rgb(MUTED)).child(v(if total > 0 { fmt_short(total) } else { "–".into() }))),
            );
        }
        let wk = sum(&d.week.iter().map(|(_, c)| *c).collect::<Vec<_>>());
        let total: u32 = wk.iter().sum();
        let (focus, games) = focus_vs_gaming(&wk);
        let fg_total = (focus + games).max(1);
        let ff = focus as f32 / fg_total as f32;
        let split = div()
            .w_full()
            .h(px(8.))
            .rounded_full()
            .overflow_hidden()
            .flex()
            .when(rtl(), |d| d.flex_row_reverse())
            .bg(rgb(LINE))
            .when(focus + games > 0, |d| {
                d.child(div().h_full().w(relative(ff)).bg(rgb(cat_color(Category::Work)))).child(div().h_full().w(relative(1.0 - ff)).bg(rgb(cat_color(Category::Games))))
            });
        card("")
            .child(hrow().w_full().child(div().flex_1().child(label(tr("Last 7 days")))).child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(trf!("%ls in total, %ls a day on average", fmt_dur(total), fmt_dur(total / 7))))))
            .child(bars)
            .child(labels)
            .child(div().pt(px(8.)).child(label(tr("Focus vs gaming"))))
            .child(split)
            .child(
                hrow()
                    .w_full()
                    .text_size(px(11.5))
                    .child(hrow().gap(px(6.)).child(dot(cat_color(Category::Work))).child(div().text_color(rgb(FG)).child(v(trf!("Focus %ls", fmt_dur(focus))))))
                    .child(div().flex_1())
                    .child(hrow().gap(px(6.)).child(dot(cat_color(Category::Games))).child(div().text_color(rgb(FG)).child(v(trf!("Gaming %ls", fmt_dur(games)))))),
            )
    }

    fn goals(&mut self, d: &Data, cx: &mut Context<Self>) -> Div {
        let goals = api::goals();
        let mut c = card("Goals");
        for (i, g) in goals.iter().enumerate() {
            let st = api::goal_status(g, &d.day);
            let name = match &g.target {
                Target::App(a) => d.names.get(a).cloned().unwrap_or_else(|| api::app_name(a)),
                t => api::target_label(t),
            };
            let color = if st.exceeded() {
                REC
            } else if st.used * 10 >= st.limit * 8 {
                0xf5a524
            } else {
                OK
            };
            let status = if st.applies { trf!("%ls of %ls", fmt_dur(st.used), fmt_dur(st.limit)) } else { tr("Not on this day") };
            c = c.child(
                hrow()
                    .id(SharedString::from(format!("st-goal-{i}")))
                    .w_full()
                    .gap(px(10.))
                    .py(px(3.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                hrow()
                                    .w_full()
                                    .gap(px(8.))
                                    .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |x| x.text_right()).child(v(trf!("%ls ≤ %ls · %ls", name, fmt_dur(g.minutes * 60), tr(g.days.label())))))
                                    .child(div().flex_none().text_size(px(12.)).text_color(rgb(if st.exceeded() { REC } else { MUTED })).child(v(status))),
                            )
                            .when(st.applies, |x| x.child(hbar(st.used as f32 / st.limit.max(1) as f32, color))),
                    )
                    .child(icon_button(SharedString::from(format!("st-goal-x-{i}")), "x", 12.).on_click(cx.listener(move |_, _, _, cx| {
                        let mut gs = api::goals();
                        if i < gs.len() {
                            gs.remove(i);
                            api::set_goals(&gs);
                        }
                        cx.notify();
                    }))),
            );
        }
        if goals.is_empty() && self.draft.is_none() {
            c = c.child(muted(tr("Set a daily limit, for example games at most 2 hours on workdays.")));
        }
        match self.draft.clone() {
            None => {
                c = c.child(hrow().child(button("st-goal-add", tr("Add goal")).child(icon("plus", 12., FG)).on_click(cx.listener(|v, _, _, cx| {
                    v.draft = Some(Draft { target: 1 + Category::Games.index(), minutes: 120, days: GoalDays::Workdays });
                    cx.notify();
                }))));
            }
            Some(dr) => {
                let mut targets = hrow().flex_wrap().gap(px(6.)).child(chip("st-gt-0", tr("Total screen time"), dr.target == 0).on_click(cx.listener(|v, _, _, cx| {
                    if let Some(d) = v.draft.as_mut() {
                        d.target = 0;
                    }
                    cx.notify();
                })));
                for (j, cat) in Category::ALL.into_iter().enumerate() {
                    targets = targets.child(chip(SharedString::from(format!("st-gt-{}", j + 1)), tr(cat.label()), dr.target == j + 1).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(d) = v.draft.as_mut() {
                            d.target = j + 1;
                        }
                        cx.notify();
                    })));
                }
                let mut days = hrow().flex_wrap().gap(px(6.));
                for (j, dd) in GoalDays::ALL.into_iter().enumerate() {
                    days = days.child(chip(SharedString::from(format!("st-gd-{j}")), tr(dd.label()), dr.days == dd).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(d) = v.draft.as_mut() {
                            d.days = dd;
                        }
                        cx.notify();
                    })));
                }
                let step = |delta: i32| {
                    move |v: &mut ScreenTimeView, _: &ClickEvent, _: &mut Window, cx: &mut Context<ScreenTimeView>| {
                        if let Some(d) = v.draft.as_mut() {
                            d.minutes = (d.minutes as i32 + delta).clamp(15, 16 * 60) as u32;
                        }
                        cx.notify();
                    }
                };
                let limit = hrow()
                    .gap(px(6.))
                    .child(icon_button("st-gm-minus", "minus", 12.).on_click(cx.listener(step(-15))))
                    .child(div().min_w(px(90.)).flex().justify_center().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(fmt_dur(dr.minutes * 60))))
                    .child(icon_button("st-gm-plus", "plus", 12.).on_click(cx.listener(step(15))));
                c = c
                    .child(div().pt(px(6.)).child(label(tr("Limit"))))
                    .child(targets)
                    .child(hrow().gap(px(16.)).flex_wrap().child(limit).child(days))
                    .child(
                        hrow()
                            .gap(px(8.))
                            .child(primary_button("st-goal-save", tr("Save goal")).on_click(cx.listener(|v, _, _, cx| {
                                if let Some(d) = v.draft.take() {
                                    let target = if d.target == 0 { Target::Total } else { Target::Cat(Category::ALL[d.target - 1]) };
                                    let mut gs = api::goals();
                                    let g = Goal { target, minutes: d.minutes, days: d.days };
                                    gs.retain(|x| !(x.target == g.target && x.days == g.days));
                                    gs.push(g);
                                    api::set_goals(&gs);
                                }
                                cx.notify();
                            })))
                            .child(button("st-goal-cancel", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                                v.draft = None;
                                cx.notify();
                            }))),
                    );
            }
        }
        let notify = settings::get_bool(keys::GOAL_TOASTS, true);
        c.child(
            label_row("st-goal-toasts", tr("Tell me when I go over a goal"), tr("Never during a game: it waits until the game ends."), toggle(notify))
                .cursor_pointer()
                .on_click(cx.listener(move |_, _, _, cx| {
                    settings::set_bool(keys::GOAL_TOASTS, !notify);
                    cx.notify();
                })),
        )
    }

    fn privacy(&mut self, d: &Data, cx: &mut Context<Self>) -> Div {
        let sites = settings::get_bool(keys::SITES, true);
        let mut c = card("Privacy")
            .child(muted(tr("Everything stays on this PC. Only time per app and site name is stored: no window contents, no page addresses, no keystrokes.")))
            .child(
                label_row("st-sites", tr("Track websites in browsers"), tr("Only the site name is kept (from the window title), never the page or the address"), toggle(sites))
                    .cursor_pointer()
                    .on_click(cx.listener(move |_, _, _, cx| {
                        settings::set_bool(keys::SITES, !sites);
                        cx.notify();
                    })),
            );
        let ex = settings::get_list(keys::EXCLUDE);
        if !ex.is_empty() {
            c = c.child(div().pt(px(4.)).child(label(tr("Apps not tracked"))));
            for (i, a) in ex.iter().enumerate() {
                let name = d.names.get(a).cloned().unwrap_or_else(|| api::app_name(a));
                let app = a.clone();
                c = c.child(
                    hrow()
                        .id(SharedString::from(format!("st-exl-{i}")))
                        .w_full()
                        .gap(px(8.))
                        .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |x| x.text_right()).child(v(name)))
                        .child(button(SharedString::from(format!("st-exl-b-{i}")), tr("Track again")).on_click(cx.listener(move |_, _, _, cx| {
                            api::set_excluded(&app, false);
                            cx.notify();
                        }))),
                );
            }
        }
        if self.confirm_delete {
            c = c.child(
                div()
                    .mt(px(6.))
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(rgba(0xff4d3d1a))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(muted(tr("Delete all screen-time and break history? This cannot be undone.")).text_color(rgb(FG)))
                    .child(
                        hrow()
                            .gap(px(8.))
                            .child(
                                div()
                                    .id("st-del-yes")
                                    .px(px(14.))
                                    .py(px(7.))
                                    .rounded(px(8.))
                                    .bg(rgb(REC))
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xffffff))
                                    .cursor_pointer()
                                    .child(t("Delete history"))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        api::delete_history();
                                        v.confirm_delete = false;
                                        v.message = Some((tr("History deleted."), false));
                                        v.reload(cx);
                                        cx.notify();
                                    })),
                            )
                            .child(button("st-del-no", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                                v.confirm_delete = false;
                                cx.notify();
                            }))),
                    ),
            );
        } else {
            c = c.child(
                hrow()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(button("st-del", tr("Delete history…")).child(icon("trash", 12., FG)).on_click(cx.listener(|v, _, _, cx| {
                        v.confirm_delete = true;
                        cx.notify();
                    })))
                    .child(button("st-settings", tr("More settings")).child(icon("gear", 12., FG)).on_click(cx.listener(|_, _, _, _| services::open_settings(keys::PAGE_SCREEN)))),
            );
        }
        c
    }
}

fn pct_of(part: u32, total: u32) -> String {
    if total == 0 || part == 0 {
        String::new()
    } else {
        format!("{}%", (part as f64 * 100.0 / total as f64).round() as u32)
    }
}

fn legend() -> Div {
    let mut l = hrow().w_full().flex_wrap().gap(px(12.)).pt(px(2.));
    for c in Category::ALL {
        l = l.child(hrow().gap(px(5.)).text_size(px(11.)).text_color(rgb(MUTED)).child(dot(cat_color(c))).child(t(c.label())));
    }
    l
}

impl Render for ScreenTimeView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rendered = true;
        if !self.polling {
            self.start_poll(cx);
        }
        let g = data_generation();
        if self.data.is_none() || (g != self.seen && self.date == today()) {
            self.seen = g;
            if !self.loading {
                self.reload(cx);
            }
        }
        let mut body = div().w_full().flex().flex_col().gap(px(12.));
        if let Some((m, err)) = &self.message {
            body = body.child(div().text_size(px(12.)).text_color(rgb(if *err { REC } else { OK })).when(rtl(), |d| d.text_right()).child(v(m.clone())));
        }
        if !settings::get_bool(keys::ENABLED, true) {
            body = body.child(muted(tr("Screen time tracking is off. Turn it on with \"Resume tracking\".")));
        }
        match self.data.take() {
            None => body = body.child(muted(tr("Loading…"))),
            Some(d) => {
                body = body
                    .child(self.summary(&d))
                    .child(self.timeline(&d))
                    .child(hrow().w_full().flex_wrap().items_start().gap(px(12.)).child(self.categories(&d)).child(self.apps(&d, cx)))
                    .when_some(self.sites(&d, cx), |b, s| b.child(s))
                    .child(self.week(&d, cx))
                    .child(self.goals(&d, cx))
                    .child(self.privacy(&d, cx));
                self.data = Some(d);
            }
        }

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .font_family(ui_font())
            .child(self.header(cx))
            .child(div().id("st-body").flex_1().min_h_0().overflow_y_scroll().child(body))
    }
}
