//! Quran: surah list (search by name / number), reader with the playing ayah highlighted and
//! followed, reciter and translation pickers, offline download, and a player bar (play/pause,
//! previous/next ayah, repeat, speed, sleep timer, volume, progress through the surah).
//!
//! Logic: `kinora-quran` (API client, cache, audio engine). Arabic ayah text is drawn as images
//! made with DirectWrite (`kinora_quran::render`), because GPUI cannot shape Quran text; images are
//! cached per (surah, ayah, width, size) and re-made when the reader width settles after a resize.

use super::{Group, ToolInfo};
use crate::rtl_text::{para_auto, t, tf, v};
use crate::text_edit::Buffer;
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_quran::library::{self, ARABIC_EDITION};
use kinora_quran::models::{arabic_digits, strip_marks, Edition};
use kinora_quran::playlist::{has_basmala, REPEAT_CHOICES, SPEED_CHOICES};
use kinora_quran::render::{self, Align, Opts};
use kinora_quran::{keys, player, PlayState, Sleep, Snapshot};
use kinora_shell_core::{i18n, settings, tr, trf};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "quran", title: "Quran", icon: "quran", group: Group::Media };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| QuranView::new(window, cx)).into()
}

const GOLD: u32 = 0xd9b45a;
const RED: u32 = 0xe5484d;
/// Rendered ayah images kept (LRU); each is dropped from the GPU atlas when evicted.
const IMG_CAP: usize = 140;
/// Badge column + paddings around the Arabic text in a reader row.
const ROW_CHROME: f32 = 76.;
const SLEEP_STEPS: [u32; 5] = [0, 15, 30, 45, 60];
const HIDDEN_AFTER: Duration = Duration::from_millis(3500);

type BoundsCell = Rc<Cell<Option<Bounds<Pixels>>>>;

fn rtl() -> bool {
    i18n::rtl()
}

fn hrow() -> Div {
    let d = div().flex().items_center();
    if rtl() {
        d.flex_row_reverse()
    } else {
        d.flex_row()
    }
}

fn num(n: u32) -> String {
    if rtl() {
        arabic_digits(n)
    } else {
        n.to_string()
    }
}

/// Invisible canvas that records its bounds.
fn measure(cell: &BoundsCell) -> impl IntoElement {
    let c = cell.clone();
    canvas(move |b, _, _| c.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
}

/// 0..1 position of `x` inside `b` (mirrored in RTL).
fn frac_in(b: Option<Bounds<Pixels>>, x: Pixels) -> Option<f32> {
    let b = b?;
    let f = (f32::from(x - b.origin.x) / f32::from(b.size.width).max(1.0)).clamp(0.0, 1.0);
    Some(if rtl() { 1.0 - f } else { f })
}

fn bar(value: f32, color: u32, h: f32) -> Div {
    let v = value.clamp(0.0, 1.0);
    let fill = div().absolute().top_0().h_full().w(relative(v)).rounded_full().bg(rgb(color));
    div()
        .relative()
        .w_full()
        .h(px(h))
        .rounded_full()
        .bg(rgb(LINE))
        .child(if rtl() { fill.right_0() } else { fill.left_0() })
}

fn small_chip(id: impl Into<ElementId>, text: SharedString, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .h(px(28.))
        .rounded(px(7.))
        .text_size(px(12.))
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(RAISE2)).text_color(rgb(FG)))
        .when(!active, |d| d.bg(rgb(RAISE)).text_color(rgb(MUTED)).hover(|s| s.bg(rgb(RAISE2)).text_color(rgb(FG))))
        .child(text)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Picker {
    None,
    Reciter,
    Translation,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct ImgKey {
    surah: u16,
    /// 0 = basmala header, 1.. = ayah, 1000 = surah title.
    ayah: u16,
    width: u32,
    size: u32,
    scale: u32,
}

struct Img {
    image: Arc<RenderImage>,
    w: f32,
    h: f32,
}

pub struct QuranView {
    focus: FocusHandle,
    query: Buffer,
    picker: Picker,
    picker_query: Buffer,
    selected: u16,
    list: ListState,
    surah_scroll: ScrollHandle,
    picker_scroll: ScrollHandle,
    imgs: HashMap<ImgKey, Img>,
    lru: VecDeque<ImgKey>,
    pending: HashSet<ImgKey>,
    reader_bounds: BoundsCell,
    vol_bounds: BoundsCell,
    prog_bounds: BoundsCell,
    /// Applied wrap width (logical px) of the Arabic text; 0 = not measured yet.
    text_w: f32,
    /// Measured width waiting to settle (debounce) and since when.
    width_seen: (f32, Instant),
    scale: f32,
    snap: Snapshot,
    player_rev: u64,
    lib_rev: u64,
    followed: (u16, u16, bool),
    offline: Option<(String, u16, bool)>,
    vol_drag: bool,
    last_render: Rc<Cell<Instant>>,
}

impl QuranView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let (last_surah, _) = kinora_quran::player::parse_last(&settings::get_str(keys::LAST, "")).unwrap_or((1, 1));
        let snap = if kinora_quran::player::player_started() { player().snapshot() } else { Snapshot::default() };
        let selected = if snap.surah > 0 { snap.surah } else { last_surah };
        let me = QuranView {
            focus,
            query: Buffer::default(),
            picker: Picker::None,
            picker_query: Buffer::default(),
            selected,
            list: ListState::new(Self::item_count(selected), ListAlignment::Top, px(600.)),
            surah_scroll: ScrollHandle::new(),
            picker_scroll: ScrollHandle::new(),
            imgs: HashMap::new(),
            lru: VecDeque::new(),
            pending: HashSet::new(),
            reader_bounds: Rc::default(),
            vol_bounds: Rc::default(),
            prog_bounds: Rc::default(),
            text_w: 0.0,
            width_seen: (0.0, Instant::now()),
            scale: window.scale_factor(),
            snap,
            player_rev: 0,
            lib_rev: 0,
            followed: (0, 0, false),
            offline: None,
            vol_drag: false,
            last_render: Rc::new(Cell::new(Instant::now())),
        };
        // Start the loads the first screen needs.
        library::surahs();
        me.surah_scroll.scroll_to_item(selected.saturating_sub(1) as usize);
        me.poll(cx);
        me
    }

    fn item_count(surah: u16) -> usize {
        kinora_quran::cache::ayah_count(surah) as usize + usize::from(has_basmala(surah))
    }

    /// Cheap atomic checks while the view lives: player / library revisions, settled width.
    fn poll(&self, cx: &mut Context<Self>) {
        let seen = self.last_render.clone();
        cx.spawn(async move |this, cx| loop {
            let hidden = seen.get().elapsed() > HIDDEN_AFTER;
            let playing = kinora_quran::player::player_started() && player().snapshot().playing;
            let ms = if hidden { 1000 } else if playing { 150 } else { 300 };
            cx.background_executor().timer(Duration::from_millis(ms)).await;
            let r = this.update(cx, |v, cx| {
                if hidden && seen.get().elapsed() > HIDDEN_AFTER {
                    return;
                }
                if v.refresh() {
                    cx.notify();
                }
            });
            if r.is_err() {
                break;
            }
        })
        .detach();
    }

    /// Pull new state; true when a re-render is needed.
    fn refresh(&mut self) -> bool {
        let mut changed = false;
        if kinora_quran::player::player_started() {
            let r = player().revision();
            if r != self.player_rev {
                self.player_rev = r;
                self.snap = player().snapshot();
                changed = true;
                self.follow();
            }
        }
        let lr = library::revision();
        if lr != self.lib_rev {
            self.lib_rev = lr;
            if let Some((rec, s, false)) = self.offline.clone() {
                if library::download_progress(&rec, s).map(|p| p.finished).unwrap_or(false) {
                    self.offline = None; // re-check on render
                }
            }
            changed = true;
        }
        // First layout measured the reader: render the text now.
        if self.text_w == 0.0 && self.reader_bounds.get().is_some() {
            changed = true;
        }
        // Debounced re-wrap after a width change.
        let (w, since) = self.width_seen;
        if w > 0.0 && (w - self.text_w).abs() >= 2.0 && since.elapsed() >= Duration::from_millis(220) {
            self.text_w = w;
            changed = true;
        }
        changed
    }

    /// Scroll the reader to the audible ayah when it changes (only for the shown surah).
    fn follow(&mut self) {
        let (surah, ayah, basmala) = (self.snap.surah, self.snap.ayah, self.snap.basmala);
        let key = (surah, ayah, basmala);
        if key == self.followed || surah == 0 {
            return;
        }
        let switched_surah = surah != self.followed.0;
        self.followed = key;
        if self.snap.state == PlayState::Stopped {
            return;
        }
        if switched_surah && surah != self.selected && self.snap.playing {
            // Playback moved on to the next surah: follow it.
            self.select(surah);
        }
        if surah == self.selected {
            let ix = self.index_of(ayah, basmala);
            self.list.scroll_to_reveal_item(ix);
        }
    }

    fn index_of(&self, ayah: u16, basmala: bool) -> usize {
        let off = usize::from(has_basmala(self.selected));
        if basmala {
            0
        } else {
            ayah.saturating_sub(1) as usize + off
        }
    }

    fn select(&mut self, surah: u16) {
        if surah == self.selected {
            return;
        }
        self.selected = surah;
        self.list.reset(Self::item_count(surah));
        self.offline = None;
        // Prefetch texts.
        library::text(surah, ARABIC_EDITION);
        let tr = kinora_quran::translation();
        if !tr.is_empty() {
            library::text(surah, &tr);
        }
    }

    // ---- images ---------------------------------------------------------------------------------

    fn reader_size() -> f32 {
        settings::get_num(keys::READER_SIZE, 28.0).clamp(16.0, 60.0) as f32
    }

    /// The image for `key` if ready; otherwise starts rendering it in the background.
    fn image(&mut self, key: ImgKey, text: &str, size: f32, width: f32, align: Align, cx: &mut Context<Self>) -> Option<(Arc<RenderImage>, f32, f32)> {
        if let Some(i) = self.imgs.get(&key) {
            let out = (i.image.clone(), i.w, i.h);
            if self.lru.back() != Some(&key) {
                self.lru.retain(|k| k != &key);
                self.lru.push_back(key);
            }
            return Some(out);
        }
        if text.is_empty() || width < 40.0 || !self.pending.insert(key.clone()) {
            return None;
        }
        let opts = Opts {
            width_px: (width * self.scale).round() as u32,
            size,
            scale: self.scale,
            color: FG,
            line_height: 2.0,
            rtl: true,
            align,
            family: None,
        };
        let text = text.to_owned();
        let task = cx.background_executor().spawn(async move { render::render(&text, &opts) });
        cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |v, cx| {
                v.pending.remove(&key);
                let Some(ti) = res else { return };
                let Some(buf) = image::RgbaImage::from_raw(ti.width, ti.height, ti.bgra) else { return };
                let image = Arc::new(RenderImage::new(vec![image::Frame::new(buf)]));
                v.imgs.insert(key.clone(), Img { image, w: ti.width as f32 / ti.scale, h: ti.height as f32 / ti.scale });
                v.lru.push_back(key);
                while v.lru.len() > IMG_CAP {
                    if let Some(old) = v.lru.pop_front() {
                        if let Some(i) = v.imgs.remove(&old) {
                            cx.drop_image(i.image, None);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        None
    }

    fn drop_all_images(&mut self, cx: &mut Context<Self>) {
        for (_, i) in self.imgs.drain() {
            cx.drop_image(i.image, None);
        }
        self.lru.clear();
    }

    /// Arabic text as an image (or a placeholder of about the right height while it renders).
    fn arabic(&mut self, key: ImgKey, text: &str, size: f32, width: f32, align: Align, cx: &mut Context<Self>) -> AnyElement {
        match self.image(key, text, size, width, align, cx) {
            Some((im, w, h)) => {
                let row = div().w_full().flex();
                let row = match align {
                    Align::Center => row.justify_center(),
                    Align::Start => row.justify_end(),
                };
                row.child(img(ImageSource::Render(im)).w(px(w)).h(px(h)).flex_none()).into_any_element()
            }
            None => {
                let chars = text.chars().filter(|c| !('\u{064B}'..='\u{065F}').contains(c)).count() as f32;
                let lines = ((chars * size * 0.42) / width.max(100.0)).ceil().max(1.0);
                div().w_full().h(px(lines * size * 2.0 + 6.0)).into_any_element()
            }
        }
    }

    // ---- actions ----------------------------------------------------------------------------------

    fn play_from(&mut self, ayah: u16) {
        let s = &self.snap;
        if s.surah == self.selected && matches!(s.state, PlayState::Playing | PlayState::Paused) {
            player().seek_ayah(ayah);
            if s.state == PlayState::Paused {
                player().play();
            }
        } else {
            player().play_surah(self.selected, ayah);
        }
    }

    fn on_key(&mut self, e: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &e.keystroke;
        if ks.key == "enter" && self.picker == Picker::None {
            if let Some(first) = library::surahs().and_then(|l| l.iter().find(|s| s.matches(self.query.text())).map(|s| s.number)) {
                self.select(first);
                cx.notify();
            }
            return;
        }
        let q = if self.picker == Picker::None { &mut self.query } else { &mut self.picker_query };
        match ks.key.as_str() {
            "escape" => {
                if !q.text().is_empty() {
                    q.set_text("");
                } else if self.picker != Picker::None {
                    self.picker = Picker::None;
                }
            }
            "space" if q.text().is_empty() && !ks.modifiers.control => player().toggle(),
            _ => {
                if !super::ui_query::edit_query(q, ks, cx).used() {
                    return;
                }
                if self.picker == Picker::None {
                    self.surah_scroll.scroll_to_item(0);
                } else {
                    self.picker_scroll.scroll_to_item(0);
                }
            }
        }
        cx.notify();
    }

    fn cycle_sleep(&self) {
        let s = &self.snap;
        let next = match s.sleep.as_str() {
            "end" => Sleep::Off,
            "timer" => {
                let left_min = s.sleep_left.div_ceil(60);
                match SLEEP_STEPS.iter().find(|&&m| m > left_min) {
                    Some(&m) => Sleep::Minutes(m),
                    None => Sleep::EndOfSurah,
                }
            }
            _ => Sleep::Minutes(SLEEP_STEPS[1]),
        };
        player().set_sleep(next);
    }

    // ---- left column --------------------------------------------------------------------------------

    fn surah_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let focused = self.focus.is_focused(window) && self.picker == Picker::None;
        let field = div()
            .id("q-search")
            .w_full()
            .cursor_text()
            .child(super::ui_query::query_field(&self.query, "Search surahs", focused))
            .on_click(cx.listener(|v, _, window, cx| {
                window.focus(&v.focus);
                cx.notify();
            }));
        let body: AnyElement = match library::surahs() {
            None => div()
                .p(px(16.))
                .text_size(px(12.5))
                .text_color(rgb(if library::last_error().is_some() { RED } else { MUTED }))
                .child(if library::last_error().is_some() { t("Couldn't reach alquran.cloud. Check your connection.") } else { t("Loading…") })
                .into_any_element(),
            Some(list) => {
                let playing = (self.snap.surah, self.snap.state != PlayState::Stopped);
                let rows: Vec<AnyElement> = list
                    .iter()
                    .filter(|s| s.matches(self.query.text()))
                    .map(|s| {
                        let n = s.number;
                        let sel = n == self.selected;
                        let is_playing = playing.1 && playing.0 == n;
                        let meta = v(format!(
                            "{} · {}",
                            trf!("%s ayahs", num(s.number_of_ayahs as u32)),
                            tr(if s.meccan() { "Meccan" } else { "Medinan" })
                        ));
                        hrow()
                            .id(("surah", n as usize))
                            .gap(px(10.))
                            .px(px(10.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .cursor_pointer()
                            .when(sel, |d| d.bg(rgb(RAISE2)))
                            .when(!sel, |d| d.hover(|s| s.bg(rgb(RAISE))))
                            .child(
                                div()
                                    .size(px(28.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(7.))
                                    .bg(rgb(if is_playing { GOLD } else { RAISE }))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(if is_playing { BG } else { MUTED }))
                                    .child(num(n as u32)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(
                                        hrow()
                                            .justify_between()
                                            .gap(px(6.))
                                            .child(div().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(s.english_name.clone()))
                                            .child(div().flex_none().text_size(px(14.)).text_color(rgb(FG)).child(v(strip_marks(s.short_name_ar())))),
                                    )
                                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(meta)),
                            )
                            .on_click(cx.listener(move |v, _, window, cx| {
                                v.select(n);
                                window.focus(&v.focus);
                                cx.notify();
                            }))
                            .into_any_element()
                    })
                    .collect();
                let empty = rows.is_empty();
                div()
                    .id("surah-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.surah_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(rows)
                    .when(empty, |d| d.child(div().p(px(12.)).text_size(px(12.)).text_color(rgb(MUTED)).child(t("No matches"))))
                    .into_any_element()
            }
        };
        div()
            .w(px(270.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(12.))
            .bg(rgb(PANEL))
            .when(rtl(), |d| d.border_l_1())
            .when(!rtl(), |d| d.border_r_1())
            .border_color(rgb(LINE))
            .child(field)
            .child(body)
    }

    fn picker_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let kind = self.picker;
        let focused = self.focus.is_focused(window);
        let (title, placeholder) = match kind {
            Picker::Reciter => ("Reciter", "Search reciters"),
            _ => ("Translation", "Search translations"),
        };
        let current = if kind == Picker::Reciter { kinora_quran::reciter() } else { kinora_quran::translation() };
        // (id, primary, secondary)
        let mut items: Vec<(String, String, String)> = Vec::new();
        match kind {
            Picker::Reciter => match library::reciters() {
                Some(l) => items.extend(l.iter().map(|e| (e.identifier.clone(), e.english_name.clone(), e.name.clone()))),
                None => items.extend(kinora_quran::RECITERS.iter().map(|r| (r.0.to_owned(), r.1.to_owned(), r.2.to_owned()))),
            },
            _ => {
                items.push((String::new(), kinora_shell_core::tr("None"), String::new()));
                match library::translations() {
                    Some(l) => {
                        let mut l: Vec<&Edition> = l.iter().collect();
                        // Curated ones first, then by language.
                        let rank = |e: &Edition| kinora_quran::TRANSLATIONS.iter().position(|t| t.0 == e.identifier).unwrap_or(99);
                        l.sort_by(|a, b| rank(a).cmp(&rank(b)).then(a.language.cmp(&b.language)).then(a.english_name.cmp(&b.english_name)));
                        items.extend(l.into_iter().map(|e| (e.identifier.clone(), e.english_name.clone(), format!("{} · {}", e.language, e.name))));
                    }
                    None => items.extend(kinora_quran::TRANSLATIONS.iter().skip(1).map(|t| (t.0.to_owned(), t.1.to_owned(), String::new()))),
                }
            }
        }
        let q = self.picker_query.text().to_lowercase();
        let qa = kinora_quran::models::fold_arabic(self.picker_query.text());
        let rows: Vec<AnyElement> = items
            .into_iter()
            .filter(|(id, a, b)| {
                q.is_empty()
                    || id.to_lowercase().contains(&q)
                    || a.to_lowercase().contains(&q)
                    || b.to_lowercase().contains(&q)
                    || (!qa.is_empty() && kinora_quran::models::fold_arabic(b).contains(&qa))
            })
            .enumerate()
            .map(|(i, (id, a, b))| {
                let sel = id == current;
                let id2 = id.clone();
                hrow()
                    .id(("pick", i))
                    .gap(px(8.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(sel, |d| d.bg(rgb(RAISE2)))
                    .when(!sel, |d| d.hover(|s| s.bg(rgb(RAISE))))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(v(a)))
                            .when(!b.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(v(b)))),
                    )
                    .when(sel, |d| d.child(icon("check", 14., GOLD)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if kind == Picker::Reciter {
                            kinora_quran::set_reciter(&id2);
                            v.offline = None;
                        } else {
                            kinora_quran::set_translation(&id2);
                            if !id2.is_empty() {
                                settings::set_bool(keys::SHOW_TRANSLATION, true);
                                library::text(v.selected, &id2);
                            }
                        }
                        v.picker = Picker::None;
                        v.picker_query.set_text("");
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        div()
            .w(px(270.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(12.))
            .bg(rgb(PANEL))
            .when(rtl(), |d| d.border_l_1())
            .when(!rtl(), |d| d.border_r_1())
            .border_color(rgb(LINE))
            .child(
                hrow()
                    .justify_between()
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t(title)))
                    .child(icon_button("pick-close", "x", 12.).on_click(cx.listener(|v, _, _, cx| {
                        v.picker = Picker::None;
                        v.picker_query.set_text("");
                        cx.notify();
                    }))),
            )
            .child(
                div()
                    .id("pick-search")
                    .w_full()
                    .cursor_text()
                    .child(super::ui_query::query_field(&self.picker_query, placeholder, focused))
                    .on_click(cx.listener(|v, _, window, cx| {
                        window.focus(&v.focus);
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("pick-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.picker_scroll)
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(rows),
            )
    }

    // ---- reader -------------------------------------------------------------------------------------

    fn header(&mut self, cx: &mut Context<Self>) -> Div {
        let s = self.selected;
        let info = library::surah(s);
        let rec = kinora_quran::reciter();
        let (rec_en, rec_ar) = library::edition_names(&rec);
        let rec_label = if rtl() && !rec_ar.is_empty() { v(rec_ar) } else { SharedString::from(rec_en) };
        let tr_id = kinora_quran::translation();
        let show_tr = settings::get_bool(keys::SHOW_TRANSLATION, true) && !tr_id.is_empty();
        let tr_label: SharedString = if tr_id.is_empty() {
            t("No translation")
        } else {
            let (en, _) = library::edition_names(&tr_id);
            let short = kinora_quran::TRANSLATIONS.iter().find(|x| x.0 == tr_id).map(|x| x.1.to_owned()).unwrap_or(en);
            v(kinora_shell_core::tr(&short))
        };
        if self.offline.as_ref().map(|o| o.0 != rec || o.1 != s).unwrap_or(true) {
            self.offline = Some((rec.clone(), s, library::is_offline(&rec, s)));
        }
        let offline = self.offline.as_ref().map(|o| o.2).unwrap_or(false);
        let progress = library::download_progress(&rec, s).filter(|p| !p.finished);
        let download: AnyElement = match progress {
            Some(p) => hrow()
                .gap(px(6.))
                .child(div().w(px(70.)).child(bar(p.done as f32 / p.total.max(1) as f32, GOLD, 4.)))
                .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(tf!("%s of %s", num(p.done as u32), num(p.total as u32))))
                .child({
                    let r2 = rec.clone();
                    icon_button("dl-cancel", "x", 11.).on_click(move |_, _, _| library::cancel_download(&r2, s))
                })
                .into_any_element(),
            None if offline => small_chip("dl", t("Available offline"), false).child(icon("check", 12., OK)).into_any_element(),
            None => {
                let failed = library::download_progress(&rec, s).map(|p| p.failed).unwrap_or(false);
                let r2 = rec.clone();
                small_chip("dl", t(if failed { "Download failed — retry" } else { "Download for offline" }), false)
                    .child(icon("export", 12., if failed { RED } else { MUTED }))
                    .on_click(move |_, _, _| library::download_surah(&r2, s))
                    .into_any_element()
            }
        };
        let title_ar = info.as_ref().map(|i| i.name.clone()).unwrap_or_default();
        let title_img = self.arabic(
            ImgKey { surah: s, ayah: 1000, width: 400, size: 30, scale: (self.scale * 100.0) as u32 },
            &title_ar,
            30.0,
            400.0,
            Align::Start,
            cx,
        );
        let meta = info
            .as_ref()
            .map(|i| {
                v(format!(
                    "{} · {} · {}",
                    i.english_name_translation,
                    trf!("%s ayahs", num(i.number_of_ayahs as u32)),
                    tr(if i.meccan() { "Meccan" } else { "Medinan" })
                ))
            })
            .unwrap_or_default();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(20.))
            .pt(px(16.))
            .pb(px(12.))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                hrow()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_size(px(20.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(FG))
                                    .when(rtl(), |d| d.text_right())
                                    .child(v(format!("{}. {}", num(s as u32), info.as_ref().map(|i| i.english_name.clone()).unwrap_or_default()))),
                            )
                            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(meta)),
                    )
                    .child(div().w(px(260.)).flex_none().child(title_img)),
            )
            .child(
                hrow()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(primary_button("play-surah", t("Play surah")).on_click(cx.listener(move |_, _, _, cx| {
                        player().play_surah(s, 1);
                        cx.notify();
                    })))
                    .child(
                        small_chip("pick-reciter", rec_label, self.picker == Picker::Reciter)
                            .child(icon("mic", 12., MUTED))
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.picker = if v.picker == Picker::Reciter { Picker::None } else { Picker::Reciter };
                                v.picker_query.set_text("");
                                library::reciters();
                                window.focus(&v.focus);
                                cx.notify();
                            })),
                    )
                    .child(
                        small_chip("pick-tr", tr_label, self.picker == Picker::Translation)
                            .child(icon("globe", 12., MUTED))
                            .on_click(cx.listener(|v, _, window, cx| {
                                v.picker = if v.picker == Picker::Translation { Picker::None } else { Picker::Translation };
                                v.picker_query.set_text("");
                                library::translations();
                                window.focus(&v.focus);
                                cx.notify();
                            })),
                    )
                    .when(!tr_id.is_empty(), |d| {
                        d.child(small_chip("show-tr", t("Show translation"), show_tr).child(icon(if show_tr { "eye" } else { "eye-off" }, 12., MUTED)).on_click(
                            cx.listener(move |_, _, _, cx| {
                                settings::set_bool(keys::SHOW_TRANSLATION, !show_tr);
                                cx.notify();
                            }),
                        ))
                    })
                    .child(download),
            )
    }

    fn render_item(&mut self, ix: usize, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let surah = self.selected;
        let off = usize::from(has_basmala(surah));
        let size = Self::reader_size();
        let width = self.text_w;
        let scale = (self.scale * 100.0) as u32;
        let s = &self.snap;
        let active_surah = s.surah == surah && s.state != PlayState::Stopped;
        if off == 1 && ix == 0 {
            let key = ImgKey { surah: 0, ayah: 0, width: width as u32, size: size as u32, scale };
            let current = active_surah && s.basmala;
            let el = self.arabic(key, kinora_quran::player::BASMALA_TEXT, size, (width + ROW_CHROME - 40.0).max(60.0), Align::Center, cx);
            return div()
                .px(px(20.))
                .pt(px(14.))
                .pb(px(6.))
                .child(div().rounded(px(10.)).py(px(4.)).when(current, |d| d.bg(rgb(RAISE))).child(el))
                .into_any_element();
        }
        let ayah = (ix - off + 1) as u16;
        let arabic = library::text(surah, ARABIC_EDITION);
        let tr_id = kinora_quran::translation();
        let show_tr = settings::get_bool(keys::SHOW_TRANSLATION, true) && !tr_id.is_empty();
        let translation = if show_tr { library::text(surah, &tr_id).and_then(|t| t.text(ayah).map(str::to_owned)) } else { None };
        let text = arabic.as_ref().and_then(|t| t.text(ayah).map(str::to_owned)).unwrap_or_default();
        let current = active_surah && !s.basmala && s.ayah == ayah;
        let playing_now = current && s.state == PlayState::Playing;
        let el = if text.is_empty() {
            div().h(px(size * 2.0)).w_full().into_any_element()
        } else {
            let key = ImgKey { surah, ayah, width: width as u32, size: size as u32, scale };
            self.arabic(key, &text, size, width, Align::Start, cx)
        };
        let badge = div()
            .size(px(30.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(rgb(if current { GOLD } else { LINE }))
            .bg(rgb(if current { GOLD } else { PANEL }))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgb(if current { BG } else { MUTED }))
            .child(if playing_now { icon("speaker", 13., BG).into_any_element() } else { num(ayah as u32).into_any_element() });
        let content = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(el)
            .when_some(translation, |d, tr| {
                d.child(div().text_size(px(13.5)).line_height(px(21.)).text_color(rgb(if current { FG } else { MUTED })).child(para_auto(tr)))
            });
        div()
            .px(px(12.))
            .py(px(2.))
            .child(
                hrow()
                    .id(("ayah", ix))
                    .items_start()
                    .gap(px(12.))
                    .px(px(10.))
                    .py(px(10.))
                    .rounded(px(10.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(rgb(if current { 0x4a4030 } else { BG }))
                    .when(current, |d| d.bg(rgb(0x1d1a16)))
                    .when(!current, |d| d.hover(|st| st.bg(rgb(PANEL))))
                    .child(badge)
                    .child(content)
                    .on_click(cx.listener(move |v, _, _, cx| {
                        v.play_from(ayah);
                        cx.notify();
                    })),
            )
            .into_any_element()
    }

    // ---- player bar -------------------------------------------------------------------------------

    fn player_bar(&mut self, cx: &mut Context<Self>) -> Div {
        let s = self.snap.clone();
        let active = s.surah > 0 && s.state != PlayState::Stopped;
        let title: SharedString = if s.surah == 0 {
            t("Nothing playing")
        } else if s.basmala {
            v(format!("{} · {}", s.surah_name_en, tr("Basmala")))
        } else {
            v(format!("{} · {}", s.surah_name_en, trf!("Ayah %s of %s", num(s.ayah as u32), num(s.ayah_count as u32))))
        };
        let sub: SharedString = if s.buffering {
            t("Buffering…")
        } else if s.state == PlayState::Loading {
            t("Loading…")
        } else if !s.error.is_empty() {
            t("Couldn't load the recitation. Check your connection.")
        } else if rtl() && !s.reciter_name_ar.is_empty() {
            v(s.reciter_name_ar.clone())
        } else {
            s.reciter_name.clone().into()
        };
        let repeat_i = REPEAT_CHOICES.iter().position(|&r| r == s.repeat_ayah).unwrap_or(0);
        let repeat_label: SharedString = match s.repeat_ayah {
            1 => t("Repeat"),
            0 => v(format!("{} ∞", tr("Repeat"))),
            n => v(format!("{} ×{}", tr("Repeat"), num(n))),
        };
        let speed_i = SPEED_CHOICES.iter().position(|&x| (x - s.speed).abs() < 0.01).unwrap_or(2);
        let sleep_label: SharedString = match s.sleep.as_str() {
            "end" => t("Sleep: end of surah"),
            "timer" => v(format!("{} {}:{:02}", tr("Sleep"), s.sleep_left / 60, s.sleep_left % 60)),
            _ => t("Sleep"),
        };
        let play_icon = if s.playing || s.state == PlayState::Loading { "pause" } else { "play" };
        let vol = s.volume;
        let prog = if s.surah == 0 { 0.0 } else { s.progress };
        let prog_b = self.prog_bounds.clone();
        let vol_b = self.vol_bounds.clone();
        let count = s.ayah_count;
        let progress = div()
            .id("progress")
            .relative()
            .w_full()
            .py(px(4.))
            .cursor_pointer()
            .child(bar(prog, GOLD, 4.))
            .child(measure(&self.prog_bounds))
            .on_mouse_down(MouseButton::Left, move |e: &MouseDownEvent, _, _| {
                if count == 0 {
                    return;
                }
                if let Some(f) = frac_in(prog_b.get(), e.position.x) {
                    player().seek_ayah(((f * count as f32).floor() as u16 + 1).min(count));
                }
            });
        let volume = hrow()
            .gap(px(6.))
            .child(icon("speaker", 13., MUTED))
            .child(
                div()
                    .id("volume")
                    .relative()
                    .w(px(90.))
                    .py(px(6.))
                    .cursor_pointer()
                    .child(bar(vol, ZOOM, 4.))
                    .child(measure(&self.vol_bounds))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                            v.vol_drag = true;
                            if let Some(f) = frac_in(vol_b.get(), e.position.x) {
                                player().set_volume(f);
                            }
                            cx.notify();
                        }),
                    ),
            );
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(16.))
            .py(px(10.))
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(progress)
            .child(
                hrow()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().when(rtl(), |d| d.text_right()).child(title))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(rgb(if s.error.is_empty() { MUTED } else { RED }))
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .when(rtl(), |d| d.text_right())
                                    .child(sub),
                            ),
                    )
                    .child(
                        hrow()
                            .gap(px(2.))
                            .child(step_button("q-prev", false).on_click(|_, _, _| player().prev()))
                            .child(
                                div()
                                    .id("q-play")
                                    .size(px(38.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .bg(rgb(FG))
                                    .cursor_pointer()
                                    .hover(|st| st.opacity(0.9))
                                    .child(icon(play_icon, 16., BG))
                                    .on_click(cx.listener(|v, _, _, cx| {
                                        if v.snap.surah == 0 && !kinora_quran::player::player_started() {
                                            player().play_surah(v.selected, 1);
                                        } else {
                                            player().toggle();
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(step_button("q-next", true).on_click(|_, _, _| player().next()))
                            .when(active, |d| d.child(icon_button("q-stop", "stop", 12.).on_click(|_, _, _| player().stop()))),
                    )
                    .child(
                        hrow()
                            .flex_1()
                            .justify_end()
                            .gap(px(6.))
                            .child(small_chip("q-repeat", repeat_label, s.repeat_ayah != 1).on_click(move |_, _, _| {
                                player().set_repeat_index((repeat_i + 1) % REPEAT_CHOICES.len())
                            }))
                            .child(
                                small_chip("q-range", t("Loop"), s.repeat_range)
                                    .child(icon("restart", 12., if s.repeat_range { GOLD } else { MUTED }))
                                    .on_click(move |_, _, _| player().set_repeat_range(!s.repeat_range)),
                            )
                            .child(small_chip("q-speed", format!("{}×", SPEED_CHOICES[speed_i]).into(), speed_i != 2).on_click(move |_, _, _| {
                                player().set_speed_index((speed_i + 1) % SPEED_CHOICES.len())
                            }))
                            .child(small_chip("q-sleep", sleep_label, s.sleep != "off").on_click(cx.listener(|v, _, _, cx| {
                                v.cycle_sleep();
                                cx.notify();
                            })))
                            .child(volume),
                    ),
            )
    }
}

/// Previous / next ayah button: the (downward) chevron turned towards the reading direction.
fn step_button(id: &'static str, next: bool) -> Stateful<Div> {
    let forward_right = next != rtl();
    let angle = if forward_right { -std::f32::consts::FRAC_PI_2 } else { std::f32::consts::FRAC_PI_2 };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(30.))
        .rounded(px(8.))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(RAISE2)))
        .child(icon("chevron", 16., FG).with_transformation(Transformation::rotate(radians(angle))))
}

impl Render for QuranView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.last_render.set(Instant::now());
        let scale = window.scale_factor();
        if (scale - self.scale).abs() > 0.01 {
            self.scale = scale;
            self.drop_all_images(cx);
        }
        // Reader width → wrap width (debounced, see `refresh`).
        if let Some(b) = self.reader_bounds.get() {
            let w = (f32::from(b.size.width) - ROW_CHROME).max(120.0).floor();
            if self.text_w == 0.0 {
                self.text_w = w;
            } else if (w - self.width_seen.0).abs() >= 1.0 {
                self.width_seen = (w, Instant::now());
            }
            if (w - self.text_w).abs() < 2.0 {
                self.width_seen = (self.text_w, self.width_seen.1);
            }
        }
        // Old-width images are useless once the width changed.
        let w = self.text_w as u32;
        if self.imgs.keys().any(|k| k.ayah != 1000 && k.width != w) {
            let stale: Vec<ImgKey> = self.imgs.keys().filter(|k| k.ayah != 1000 && k.width != w).cloned().collect();
            for k in stale {
                if let Some(i) = self.imgs.remove(&k) {
                    cx.drop_image(i.image, None);
                }
                self.lru.retain(|x| x != &k);
            }
        }

        let left = if self.picker == Picker::None { self.surah_list(window, cx) } else { self.picker_panel(window, cx) };
        let header = self.header(cx);
        let texts_ready = library::text(self.selected, ARABIC_EDITION).is_some();
        let reader: AnyElement = if self.text_w == 0.0 || !texts_ready {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.5))
                .text_color(rgb(if library::last_error().is_some() { RED } else { MUTED }))
                .child(if library::last_error().is_some() && !texts_ready {
                    t("Couldn't reach alquran.cloud. Check your connection.")
                } else {
                    t("Loading…")
                })
                .into_any_element()
        } else {
            list(self.list.clone(), cx.processor(|this, ix: usize, window, cx| this.render_item(ix, window, cx)))
                .size_full()
                .into_any_element()
        };
        let player_bar = self.player_bar(cx);
        let vol_b = self.vol_bounds.clone();
        let main = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(header)
            .child(div().relative().flex().flex_col().flex_1().min_h_0().child(measure(&self.reader_bounds)).child(reader))
            .child(player_bar);
        hrow()
            .items_start()
            .size_full()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .on_mouse_move(cx.listener(move |v, e: &MouseMoveEvent, _, cx| {
                if !v.vol_drag {
                    return;
                }
                if e.pressed_button != Some(MouseButton::Left) {
                    v.vol_drag = false;
                    return;
                }
                if let Some(f) = frac_in(vol_b.get(), e.position.x) {
                    player().set_volume(f);
                    cx.notify();
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|v, _, _, _| v.vol_drag = false))
            .child(left)
            .child(main)
    }
}
