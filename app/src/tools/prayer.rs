//! "Prayer times" tool: today's times and the next-prayer countdown, location (city search or
//! coordinates) and method, adhan file, the adhkar reader with per-item counters, tasbeeh
//! statistics and the ayah-of-the-day history. Logic lives in `kinora-faith`; Arabic texts are
//! drawn as DirectWrite images (`kinora_quran::render`), like the Quran tool.

use super::ui_input::{card, hrow, muted, rtl, Input, InputEvent};
use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_faith::{self as faith, adhkar, ayah, cities, keys, prayer::METHODS, store, NAMES};
use kinora_quran::render::{self, Align, Opts};
use kinora_shell_core::{i18n, runtime, services, settings, tr};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "prayer", title: "Prayer times", icon: "mosque", group: Group::Wellbeing };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(PrayerView::new).into()
}

/// Wrap width of Arabic images (logical px).
const TEXT_W: f32 = 600.0;
const GOLD: u32 = 0xd9b45a;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Today,
    Adhkar,
    Tasbeeh,
    Ayah,
}

struct Img {
    image: Arc<RenderImage>,
    w: f32,
    h: f32,
}

pub struct PrayerView {
    tab: Tab,
    picking: bool,
    search: Input,
    lat: Input,
    lon: Input,
    coord_error: bool,
    set: usize,
    done: Vec<u32>,
    ayah_loading: bool,
    ayah_error: Option<String>,
    imgs: HashMap<String, Img>,
    pending: HashSet<String>,
    scale: f32,
    last_render: Instant,
    ticking: bool,
}

impl PrayerView {
    fn new(cx: &mut Context<Self>) -> Self {
        let mut v = PrayerView {
            tab: Tab::Today,
            picking: false,
            search: Input::new(cx),
            lat: Input::new(cx),
            lon: Input::new(cx),
            coord_error: false,
            set: 0,
            done: Vec::new(),
            ayah_loading: false,
            ayah_error: None,
            imgs: HashMap::new(),
            pending: HashSet::new(),
            scale: 1.0,
            last_render: Instant::now(),
            ticking: false,
        };
        v.select_set(0);
        v
    }

    /// Refresh the countdown every 15 s while the view is on screen.
    fn tick(&mut self, cx: &mut Context<Self>) {
        self.ticking = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(15)).await;
            let keep = this.update(cx, |v, cx| {
                if v.last_render.elapsed() > Duration::from_secs(40) {
                    v.ticking = false;
                    return false;
                }
                cx.notify();
                true
            });
            if !matches!(keep, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    fn select_set(&mut self, i: usize) {
        self.set = i.min(adhkar::IDS.len() - 1);
        self.done = vec![0; adhkar::set(adhkar::IDS[self.set]).map(|s| s.items.len()).unwrap_or(0)];
    }

    // ---- Arabic images ------------------------------------------------------------------------------

    fn arabic(&mut self, key: &str, text: &str, size: f32, color: u32, cx: &mut Context<Self>) -> AnyElement {
        let key = format!("{key}|{size}|{}", (self.scale * 100.0) as u32);
        if let Some(i) = self.imgs.get(&key) {
            return div().w_full().flex().justify_center().child(img(ImageSource::Render(i.image.clone())).w(px(i.w)).h(px(i.h)).flex_none()).into_any_element();
        }
        if !text.is_empty() && self.pending.insert(key.clone()) {
            let opts = Opts {
                width_px: (TEXT_W * self.scale).round() as u32,
                size,
                scale: self.scale,
                color,
                line_height: 1.9,
                rtl: true,
                align: Align::Center,
                family: None,
            };
            let text = text.to_owned();
            let task = cx.background_executor().spawn(async move { render::render(&text, &opts) });
            cx.spawn(async move |this, cx| {
                let res = task.await;
                let _ = this.update(cx, |v, cx| {
                    v.pending.remove(&key);
                    let Some(ti) = res else { return };
                    let Some(buf) = ::image::RgbaImage::from_raw(ti.width, ti.height, ti.bgra) else { return };
                    let image = Arc::new(RenderImage::new(vec![::image::Frame::new(buf)]));
                    if v.imgs.len() > 120 {
                        for (_, i) in v.imgs.drain() {
                            cx.drop_image(i.image, None);
                        }
                    }
                    v.imgs.insert(key, Img { image, w: ti.width as f32 / ti.scale, h: ti.height as f32 / ti.scale });
                    cx.notify();
                });
            })
            .detach();
        }
        let lines = ((text.chars().count() as f32 * size * 0.38) / TEXT_W).ceil().max(1.0);
        div().w_full().h(px(lines * size * 1.9)).into_any_element()
    }

    fn drop_images(&mut self, cx: &mut Context<Self>) {
        for (_, i) in self.imgs.drain() {
            cx.drop_image(i.image, None);
        }
    }

    // ---- actions ------------------------------------------------------------------------------------

    fn browse_adhan(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Choose an adhan file").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            settings::set_str(keys::ADHAN_FILE, &p.display().to_string());
            settings::set_int(keys::ADHAN_SOUND, 1);
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn use_coords(&mut self) {
        let lat = self.lat.text().trim().replace(',', ".").parse::<f64>();
        let lon = self.lon.text().trim().replace(',', ".").parse::<f64>();
        match (lat, lon) {
            (Ok(a), Ok(o)) if a.abs() <= 90.0 && o.abs() <= 180.0 => {
                faith::set_manual(a, o, "");
                self.coord_error = false;
                self.picking = false;
            }
            _ => self.coord_error = true,
        }
    }

    fn load_ayah(&mut self, cx: &mut Context<Self>) {
        if self.ayah_loading {
            return;
        }
        let loc = faith::location();
        let d = faith::today_date(&loc);
        let key = faith::date_key(d);
        if store::ayah_on(&key).is_some() {
            return;
        }
        self.ayah_loading = true;
        let task = cx.background_executor().spawn(async move { ayah::load(&key, d.0, d.1, d.2) });
        cx.spawn(async move |this, cx| {
            let r = task.await;
            let _ = this.update(cx, |v, cx| {
                v.ayah_loading = false;
                v.ayah_error = r.err();
                cx.notify();
            });
        })
        .detach();
    }

    // ---- sections -----------------------------------------------------------------------------------

    fn today_section(&mut self, window: &Window, cx: &mut Context<Self>) -> Div {
        let loc = faith::location();
        let day = faith::day_at(&loc, faith::today_date(&loc));
        let next = faith::next_prayer();
        let now = faith::tz::now();
        let mut list = card("");
        if let Some((i, t)) = next {
            list = list.child(
                hrow()
                    .gap(px(10.))
                    .child(icon("mosque", 18., GOLD))
                    .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(tf!("%s in %s", tr(NAMES[i]), faith::fmt_countdown(t - now)))),
            );
        }
        for (i, name) in NAMES.iter().enumerate() {
            let is_next = next.is_some_and(|n| n.0 == i && n.1 == day.times[i]);
            let past = day.times[i] != 0 && day.times[i] <= now;
            list = list.child(
                hrow()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .when(is_next, |d| d.bg(rgb(RAISE2)))
                    .child(div().flex_1().text_size(px(14.)).text_color(rgb(if i == 1 || (past && !is_next) { MUTED } else { FG })).child(t(name)))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(if is_next { GOLD } else { FG })).child(v(faith::fmt_hm(day.local[i])))),
            );
        }
        let method = faith::method_for(&loc);
        list = list.child(muted(format!("{} · {}", tr(method.name()), if settings::get_int(keys::ASR, 0) == 1 { tr("Hanafi") } else { tr("Standard Asr") })));

        let mut col = div().flex().flex_col().gap(px(12.)).child(list);
        col = col.child(self.location_card(&loc, window, cx));
        col = col.child(self.method_card(cx));
        col.child(self.adhan_card(cx))
    }

    fn location_card(&mut self, loc: &faith::Location, window: &Window, cx: &mut Context<Self>) -> Div {
        let mut c = card("Location").child(
            hrow()
                .gap(px(10.))
                .child(div().flex_1().min_w_0().text_size(px(14.)).text_color(rgb(FG)).child(v(loc.name.clone())))
                .child(button("loc-change", if self.picking { tr("Close") } else { tr("Change") }).on_click(cx.listener(|v, _, window, cx| {
                    v.picking = !v.picking;
                    if v.picking {
                        window.focus(&v.search.focus);
                    }
                    cx.notify();
                }))),
        );
        if loc.guessed {
            c = c.child(muted(tr("Guessed from this PC's time zone; choose your city for exact times.")));
        }
        if !self.picking {
            return c;
        }
        c = c.child(
            self.search
                .render_search("loc-search", "Search a city (English, Arabic or Turkish)…", window)
                .on_click(cx.listener(|v, _, window, _| window.focus(&v.search.focus)))
                .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                    if let InputEvent::Cancel = v.search.key(ev, cx) {
                        v.search.clear();
                    }
                    cx.stop_propagation();
                    cx.notify();
                })),
        );
        let hits = cities::search(self.search.text());
        let mut rows = div().flex().flex_col().gap(px(2.));
        for city in hits.into_iter().take(12) {
            let id = city.id;
            rows = rows.child(
                hrow()
                    .id(SharedString::from(format!("city-{id}")))
                    .gap(px(10.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISE2)))
                    .when(loc.id == id, |d| d.bg(rgb(RAISE2)))
                    .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).child(v(faith::city_name(city))))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(format!("{} · {:.2}, {:.2}", city.cc, city.lat, city.lon)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        faith::set_city(id);
                        v.picking = false;
                        v.search.clear();
                        cx.notify();
                    })),
            );
        }
        c = c.child(rows);
        c = c.child(div().pt(px(6.)).child(label(t("Or enter coordinates (this PC's time zone is used)"))));
        let lat = self
            .lat
            .render("loc-lat", "Latitude, e.g. 30.0444", window)
            .on_click(cx.listener(|v, _, window, _| window.focus(&v.lat.focus)))
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                if let InputEvent::Submit = v.lat.key(ev, cx) {
                    v.use_coords();
                }
                cx.stop_propagation();
                cx.notify();
            }));
        let lon = self
            .lon
            .render("loc-lon", "Longitude, e.g. 31.2357", window)
            .on_click(cx.listener(|v, _, window, _| window.focus(&v.lon.focus)))
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                if let InputEvent::Submit = v.lon.key(ev, cx) {
                    v.use_coords();
                }
                cx.stop_propagation();
                cx.notify();
            }));
        c = c.child(
            hrow().gap(px(8.)).child(lat).child(lon).child(primary_button("loc-use", tr("Use")).on_click(cx.listener(|v, _, _, cx| {
                v.use_coords();
                cx.notify();
            }))),
        );
        if self.coord_error {
            c = c.child(div().text_size(px(12.)).text_color(rgb(REC)).child(t("Enter a latitude between -90 and 90 and a longitude between -180 and 180.")));
        }
        c
    }

    fn method_card(&mut self, cx: &mut Context<Self>) -> Div {
        let cur = settings::get_int(keys::METHOD, 0);
        let mut chips = hrow().flex_wrap().gap(px(6.));
        let names: Vec<&str> = std::iter::once("Automatic (by location)").chain(METHODS.iter().map(|m| m.name())).collect();
        for (i, n) in names.into_iter().enumerate() {
            chips = chips.child(chip(SharedString::from(format!("m-{i}")), tr(n), cur == i as i32).on_click(move |_, _, _| settings::set_int(keys::METHOD, i as i32)));
        }
        let asr = settings::get_int(keys::ASR, 0);
        let asr_row = hrow()
            .gap(px(6.))
            .child(chip("asr-0", tr("Standard (Shafi'i, Maliki, Hanbali)"), asr == 0).on_click(|_, _, _| settings::set_int(keys::ASR, 0)))
            .child(chip("asr-1", tr("Hanafi"), asr == 1).on_click(|_, _, _| settings::set_int(keys::ASR, 1)));
        let _ = cx;
        card("Calculation method")
            .child(chips)
            .child(div().pt(px(4.)).child(label(t("Asr time"))))
            .child(asr_row)
            .child(hrow().child(button("all-settings", tr("All prayer settings…")).on_click(|_, _, _| services::open_settings(faith::PAGE))))
    }

    fn adhan_card(&mut self, cx: &mut Context<Self>) -> Div {
        let file = settings::get_str(keys::ADHAN_FILE, "");
        let use_file = settings::get_int(keys::ADHAN_SOUND, 0) == 1 && !file.trim().is_empty();
        let mut c = card("Adhan");
        c = c.child(muted(tr("Each prayer can play the adhan, show a silent notice (default) or nothing; set it in the prayer settings. Kinora does not download adhan recordings: pick your own MP3 or WAV file.")));
        c = c.child(
            hrow()
                .gap(px(8.))
                .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(if use_file { FG } else { MUTED })).overflow_hidden().whitespace_nowrap().text_ellipsis().child(if use_file {
                    v(file.clone())
                } else {
                    t("Short system sound")
                }))
                .child(button("adhan-browse", tr("Browse…")).on_click(cx.listener(|v, _, _, cx| v.browse_adhan(cx))))
                .when(use_file, |d| {
                    d.child(button("adhan-system", tr("Use the system sound")).on_click(|_, _, _| settings::set_int(keys::ADHAN_SOUND, 0)))
                })
                .child(if faith::audio::playing() {
                    button("adhan-stop", tr("Stop")).on_click(cx.listener(|_, _, _, cx| {
                        faith::audio::stop();
                        cx.notify();
                    }))
                } else {
                    button("adhan-test", tr("Test")).on_click(cx.listener(move |_, _, _, cx| {
                        let file = settings::get_str(keys::ADHAN_FILE, "");
                        if settings::get_int(keys::ADHAN_SOUND, 0) == 1 && std::path::Path::new(file.trim()).is_file() {
                            let vol = (settings::get_num(keys::ADHAN_VOLUME, 80.0) / 100.0) as f32;
                            faith::audio::play_file(file.trim().into(), vol);
                        } else {
                            faith::audio::system_sound();
                        }
                        cx.notify();
                    }))
                }),
        );
        c
    }

    fn adhkar_section(&mut self, cx: &mut Context<Self>) -> Div {
        let lang = i18n::code();
        let mut tabs = hrow().gap(px(6.));
        for (k, id) in adhkar::IDS.iter().enumerate() {
            let Some(s) = adhkar::set(id) else { continue };
            tabs = tabs.child(chip(SharedString::from(format!("set-{k}")), s.title(lang).to_owned(), self.set == k).on_click(cx.listener(move |v, _, _, cx| {
                v.select_set(k);
                cx.notify();
            })));
        }
        tabs = tabs.child(div().flex_1()).child(button("adhkar-reset", tr("Reset counters")).on_click(cx.listener(|v, _, _, cx| {
            let s = v.set;
            v.select_set(s);
            cx.notify();
        })));
        let mut col = div().flex().flex_col().gap(px(10.)).child(tabs);
        let Some(set) = adhkar::set(adhkar::IDS[self.set]) else { return col };
        let done_all = self.done.iter().zip(&set.items).all(|(d, i)| *d >= i.count);
        if done_all {
            col = col.child(div().p(px(10.)).rounded(px(10.)).bg(rgb(0x173d2c)).text_color(rgb(OK)).text_size(px(13.)).child(t("Done — may Allah accept")));
        }
        for (i, it) in set.items.iter().enumerate() {
            let have = self.done.get(i).copied().unwrap_or(0);
            let complete = have >= it.count;
            let text = self.arabic(&format!("dhikr-{}-{i}", set.id), &it.text, 22.0, if complete { MUTED } else { FG }, cx);
            let counter = div()
                .id(SharedString::from(format!("cnt-{i}")))
                .flex_none()
                .px(px(14.))
                .py(px(6.))
                .rounded_full()
                .cursor_pointer()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .when(complete, |d| d.bg(rgb(0x173d2c)).text_color(rgb(OK)))
                .when(!complete, |d| d.bg(rgb(FG)).text_color(rgb(BG)).hover(|s| s.opacity(0.9)))
                .child(format!("{} / {}", have.min(it.count), it.count))
                .on_click(cx.listener(move |v, _, _, cx| {
                    if let Some(d) = v.done.get_mut(i) {
                        *d += 1;
                    }
                    cx.notify();
                }));
            col = col.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .p(px(SP_CARD))
                    .rounded(px(12.))
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(if complete { 0x1f5a40 } else { LINE }))
                    .child(text)
                    .child(hrow().gap(px(10.)).child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(FAINT)).child(v(it.source.clone()))).child(counter)),
            );
        }
        col.child(muted(format!("{} {}", tr("Source:"), adhkar::source())))
    }

    fn tasbeeh_section(&mut self, cx: &mut Context<Self>) -> Div {
        let today_key = faith::today_key();
        let days = store::tasbeeh_days();
        let today = store::tasbeeh_on(&today_key);
        let total: u64 = days.iter().map(|d| d.1 as u64).sum();
        let last: Vec<(String, u32)> = days.iter().rev().take(14).cloned().collect::<Vec<_>>().into_iter().rev().collect();
        let max = last.iter().map(|d| d.1).max().unwrap_or(1).max(1);
        let mut bars = hrow().items_end().gap(px(6.)).h(px(120.));
        for (d, n) in &last {
            let h = (n * 100 / max).max(2) as f32;
            bars = bars.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(4.))
                    .child(div().text_size(px(10.)).text_color(rgb(MUTED)).child(n.to_string()))
                    .child(div().w(px(22.)).h(px(h)).rounded(px(4.)).bg(rgb(if *d == today_key { GOLD } else { ZOOM })))
                    .child(div().text_size(px(9.5)).text_color(rgb(FAINT)).child(d.get(8..).unwrap_or("").to_owned())),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                card("Tasbeeh")
                    .child(div().text_size(px(30.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(tf!("Today: %d", today)))
                    .child(muted(tf!("All time: %d", total).to_string()))
                    .child(hrow().gap(px(8.)).child(primary_button("tb-plus", tr("Count +1")).on_click(cx.listener(|_, _, _, cx| {
                        faith::tasbeeh_add(1);
                        cx.notify();
                    }))).child(button("tb-notch", tr("Open the counter in the notch")).on_click(|_, _, _| runtime::emit("faith.tasbeeh", ""))))
                    .child(muted(tr("Tip: set a tasbeeh hotkey in the prayer settings; press it to open the counter, press again to count."))),
            )
            .child(card("Last 14 days").child(if last.is_empty() { muted(tr("No counts yet")) } else { div().child(bars) }))
    }

    fn ayah_card(&mut self, e: &store::AyahEntry, big: bool, cx: &mut Context<Self>) -> Div {
        let name = if i18n::code() == "ar" && !e.surah_ar.is_empty() { e.surah_ar.clone() } else { format!("{} ({})", e.surah_en, e.surah_ar) };
        let (s, a) = (e.surah, e.ayah);
        let mut c = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(SP_CARD))
            .rounded(px(12.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(icon("quran", 15., GOLD))
                    .child(div().flex_1().min_w_0().text_size(px(13.)).text_color(rgb(FG)).child(v(format!("{name} · {}", e.ayah))))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(e.date.clone()))
                    .child(button(SharedString::from(format!("listen-{}", e.date)), tr("Listen")).on_click(move |_, _, _| runtime::emit("quran.cmd", &format!("play-one:{s}:{a}"))))
                    .when(big, |d| d.child(button("open-quran", tr("Open in Quran")).on_click(|_, _, _| services::open_tool("quran")))),
            )
            .child(self.arabic(&format!("ayah-{}-{}", e.surah, e.ayah), &e.text, if big { 26.0 } else { 21.0 }, FG, cx));
        if !e.tafsir.is_empty() {
            c = c
                .child(div().text_size(px(11.)).text_color(rgb(GOLD)).when(rtl(), |d| d.text_right()).child(t("Tafsir al-Muyassar")))
                .child(div().w_full().text_size(px(13.)).text_color(rgb(MUTED)).text_right().child(crate::rtl_text::para_auto(e.tafsir.clone())));
        }
        if !e.translation.is_empty() && i18n::code() != "ar" {
            c = c.child(div().w_full().text_size(px(12.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(e.translation.clone())));
        }
        c
    }

    fn ayah_section(&mut self, cx: &mut Context<Self>) -> Div {
        let key = faith::today_key();
        let today = store::ayah_on(&key);
        if today.is_none() {
            self.load_ayah(cx);
        }
        let mut col = div().flex().flex_col().gap(px(12.));
        match today {
            Some(e) => col = col.child(self.ayah_card(&e, true, cx)),
            None if self.ayah_loading => col = col.child(muted(tr("Loading today's ayah…"))),
            None => {
                col = col.child(muted(match &self.ayah_error {
                    Some(e) => format!("{} ({e})", tr("Could not load today's ayah; check the internet connection.")),
                    None => tr("Loading today's ayah…"),
                }));
                col = col.child(hrow().child(button("ayah-retry", tr("Try again")).on_click(cx.listener(|v, _, _, cx| {
                    v.ayah_error = None;
                    v.load_ayah(cx);
                    cx.notify();
                }))));
            }
        }
        let hist: Vec<store::AyahEntry> = store::ayahs().into_iter().filter(|e| e.date != key).take(30).collect();
        if !hist.is_empty() {
            col = col.child(div().pt(px(6.)).child(label(t("Earlier days"))));
            for e in hist {
                col = col.child(self.ayah_card(&e, false, cx));
            }
        }
        col
    }
}

impl Render for PrayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render = Instant::now();
        if !self.ticking {
            self.tick(cx);
        }
        let scale = window.scale_factor();
        if (scale - self.scale).abs() > 0.01 {
            self.scale = scale;
            self.drop_images(cx);
        }
        let loc = faith::location();
        let hijri = faith::hijri_today().format(i18n::code());
        let mut tabs = hrow().gap(px(6.));
        for (tab, name, id) in [(Tab::Today, "Today", "t-today"), (Tab::Adhkar, "Adhkar", "t-adhkar"), (Tab::Tasbeeh, "Tasbeeh", "t-tasbeeh"), (Tab::Ayah, "Ayah of the day", "t-ayah")] {
            tabs = tabs.child(chip(id, tr(name), self.tab == tab).on_click(cx.listener(move |v, _, _, cx| {
                v.tab = tab;
                cx.notify();
            })));
        }
        let body = match self.tab {
            Tab::Today => self.today_section(window, cx),
            Tab::Adhkar => self.adhkar_section(cx),
            Tab::Tasbeeh => self.tasbeeh_section(cx),
            Tab::Ayah => self.ayah_section(cx),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .font_family(ui_font())
            .child(
                hrow()
                    .gap(px(12.))
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Prayer times")))
                    .child(div().flex_1())
                    .child(div().text_size(px(12.)).text_color(rgb(GOLD)).child(v(hijri)))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(v(loc.name))),
            )
            .child(tabs)
            .child(div().id("prayer-body").flex_1().min_h_0().overflow_y_scroll().child(body.pb(px(20.))))
    }
}
