//! Bulk renamer view: add files / folders (drag & drop, pickers, Explorer's "Rename with
//! Kinora"), build a rule pipeline, watch the live preview (conflicts and invalid names in red,
//! they block renaming), rename, undo. Logic lives in `kinora_files::rename`.
//!
//! Also holds small widgets shared by the other file tools (`organizer`, `images`, `pdftools`).

use super::ui_rows::{hrow, note};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v, v_auto};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_files::fsx;
use kinora_files::rename::{self, CaseMode, DateSource, ExtMode, Item, Place, Preset, RemoveMode, Row, Rule, RuleError, SortBy, Status};
use kinora_shell_core::{i18n, tr, trf};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "rename", title: "Bulk renamer", icon: "rename", group: Group::Developer };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| RenameView::new(window, cx)).into()
}

/// `rename:<paths>` from the Explorer menu (GPUI thread).
pub fn open_request(cx: &mut App, id: &str) {
    if let Some(paths) = kinora_files::route_paths(id, "rename") {
        rename::request(paths);
    }
    crate::hub::open(cx, Some(INFO.id));
}

// ================================================================================================
// Shared widgets of the file tools
// ================================================================================================

pub(crate) fn rtl() -> bool {
    i18n::rtl()
}

pub(crate) fn checkbox(on: bool) -> Div {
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

/// Rounded panel with a title.
pub(crate) fn panel(title: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(SP_CARD))
        .rounded(px(12.))
        .bg(rgb(PANEL))
        .border_1()
        .border_color(rgb(LINE))
        .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(title.into()))
}

/// Page title + one-line description.
pub(crate) fn page_head(title: &str, desc: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(t(title)))
        .child(note(tr(desc)))
}

/// Message line (green for success, red for errors).
pub(crate) fn status_line(msg: &(String, bool)) -> Div {
    div()
        .px(px(12.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(rgb(RAISE))
        .text_size(px(12.5))
        .text_color(rgb(if msg.1 { REC } else { OK }))
        .when(rtl(), |d| d.text_right())
        .child(crate::rtl_text::para(msg.0.clone()))
}

/// Small caption before a control (English, translated here).
pub(crate) fn caption(text: &str) -> Div {
    small(t(text))
}

/// Small muted text (already translated / dynamic).
pub(crate) fn small(text: impl Into<SharedString>) -> Div {
    div().flex_none().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(text))
}

/// Up / down arrow button (the chevron icon points down).
pub(crate) fn arrow_button(id: impl Into<ElementId>, up: bool) -> Stateful<Div> {
    let svg = icon("chevron", 11., FG);
    let svg = if up { svg.with_transformation(Transformation::rotate(percentage(0.5))) } else { svg };
    div().id(id).flex_none().flex().items_center().justify_center().size(px(25.)).rounded(px(8.)).cursor_pointer().hover(|s| s.bg(rgb(RAISE2))).child(svg)
}

/// Dashed drop zone body.
pub(crate) fn drop_zone(id: &'static str, icon_name: &str, text: &str) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .py(px(18.))
        .rounded(px(12.))
        .border_2()
        .border_dashed()
        .border_color(rgb(LINE))
        .bg(rgb(PANEL))
        .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(rgb(ZOOM)).bg(rgb(RAISE)))
        .child(icon(icon_name, 26., MUTED))
        .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(t(text)))
}

/// Mini "− value +" control; `on` receives the new value.
pub(crate) fn stepper<V: 'static>(
    id: impl Into<SharedString>,
    value: i64,
    min: i64,
    max: i64,
    step: i64,
    cx: &mut Context<V>,
    on: impl Fn(&mut V, i64, &mut Context<V>) + 'static,
) -> Div {
    let id: SharedString = id.into();
    let on = Rc::new(on);
    let on2 = on.clone();
    hrow()
        .flex_none()
        .gap(px(2.))
        .rounded(px(8.))
        .bg(rgb(BG))
        .border_1()
        .border_color(rgb(LINE))
        .child(icon_button(SharedString::from(format!("{id}-dec")), "minus", 11.).on_click(cx.listener(move |this, _, _, cx| {
            on(this, (value - step).clamp(min, max), cx);
        })))
        .child(div().min_w(px(34.)).text_center().text_size(px(12.5)).text_color(rgb(FG)).child(value.to_string()))
        .child(icon_button(SharedString::from(format!("{id}-inc")), "plus", 11.).on_click(cx.listener(move |this, _, _, cx| {
            on2(this, (value + step).clamp(min, max), cx);
        })))
}

/// Paths of `paths` (files) plus the files of dropped folders when `expand`.
pub(crate) fn expand_dropped(paths: &[PathBuf], keep_folders: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        if p.is_dir() && !keep_folders {
            out.extend(rename::folder_files(p));
        } else {
            out.push(p.clone());
        }
    }
    out
}

/// Wake `this` whenever `kinora_files::SIGNAL` changes (no polling while idle).
pub(crate) fn watch_signal<V: 'static>(cx: &mut Context<V>, on: impl Fn(&mut V, &mut Context<V>) + 'static) {
    cx.spawn(async move |this, cx| {
        let mut seen = kinora_files::SIGNAL.generation();
        loop {
            kinora_files::SIGNAL.changed(seen).await;
            cx.background_executor().timer(Duration::from_millis(60)).await;
            seen = kinora_files::SIGNAL.generation();
            if this.update(cx, |v, cx| on(v, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

/// "3 minutes ago"-style short time of a journal entry.
pub(crate) fn when_text(unix: i64) -> String {
    let ago = (fsx::unix_now() - unix).max(0);
    if ago < 60 {
        tr("just now")
    } else if ago < 3600 {
        trf!("%d min ago", (ago / 60) as i32)
    } else if ago < 86_400 {
        trf!("%d h ago", (ago / 3600) as i32)
    } else {
        trf!("%d days ago", (ago / 86_400) as i32)
    }
}

// ================================================================================================
// Renamer
// ================================================================================================

struct Card {
    id: u64,
    rule: Rule,
    on: bool,
    /// Text of the "characters" / "new extension" fields while another mode is picked.
    chars: String,
    ext: String,
    fields: Vec<(&'static str, Entity<TextField>)>,
    _subs: Vec<Subscription>,
}

pub struct RenameView {
    items: Vec<Item>,
    loading: usize,
    cards: Vec<Card>,
    next_id: u64,
    sort: SortBy,
    desc: bool,
    rows: Rc<Vec<Row>>,
    rule_err: Option<RuleError>,
    msg: Option<(String, bool)>,
    busy: bool,
    presets: Vec<Preset>,
    preset_name: Entity<TextField>,
    last: Option<rename::Batch>,
    scroll: ScrollHandle,
}

fn rule_texts(r: &Rule) -> Vec<(&'static str, String, &'static str)> {
    match r {
        Rule::Replace { find, with, .. } => vec![("find", find.clone(), "Find"), ("with", with.clone(), "Replace with")],
        Rule::Insert { text, .. } => vec![("text", text.clone(), "Text to insert")],
        Rule::Number { sep, .. } => vec![("sep", sep.clone(), "Separator")],
        Rule::Remove { what, .. } => vec![("chars", if let RemoveMode::Chars(c) = what { c.clone() } else { String::new() }, "Characters to remove")],
        Rule::Date { format, sep, .. } => vec![("format", format.clone(), "YYYY-MM-DD"), ("sep", sep.clone(), "Separator")],
        Rule::Extension { mode, .. } => vec![("ext", if let ExtMode::Set(e) = mode { e.clone() } else { String::new() }, "New extension")],
        Rule::Case { .. } | Rule::Trim { .. } => vec![],
    }
}

impl RenameView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let preset_name = cx.new(|cx| TextField::new(String::new(), "Preset name", window, cx));
        let mut v = RenameView {
            items: Vec::new(),
            loading: 0,
            cards: Vec::new(),
            next_id: 1,
            sort: SortBy::Added,
            desc: false,
            rows: Rc::new(Vec::new()),
            rule_err: None,
            msg: None,
            busy: false,
            presets: rename::load_presets(&rename::presets_path()),
            preset_name,
            last: rename::last_batch(&rename::journal_path()),
            scroll: ScrollHandle::new(),
        };
        // a useful start: numbering after the name
        v.push_card(Rule::templates()[2].clone(), window, cx);
        watch_signal(cx, |v: &mut RenameView, cx| {
            let req = rename::take_requests();
            if !req.is_empty() {
                v.add_paths(req, cx);
            }
            v.last = rename::last_batch(&rename::journal_path());
            cx.notify();
        });
        let req = rename::take_requests();
        if !req.is_empty() {
            v.add_paths(req, cx);
        }
        v
    }

    fn push_card(&mut self, rule: Rule, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_id;
        self.next_id += 1;
        let mut fields = Vec::new();
        let mut subs = Vec::new();
        for (key, text, placeholder) in rule_texts(&rule) {
            let f = cx.new(|cx| TextField::new(text, placeholder, window, cx));
            subs.push(cx.subscribe(&f, move |v: &mut RenameView, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    let text = f.read(cx).text().to_owned();
                    v.field_changed(id, key, text);
                    cx.notify();
                }
            }));
            fields.push((key, f));
        }
        let chars = if let Rule::Remove { what: RemoveMode::Chars(c) } = &rule { c.clone() } else { String::new() };
        let ext = if let Rule::Extension { mode: ExtMode::Set(e) } = &rule { e.clone() } else { String::new() };
        self.cards.push(Card { id, rule, on: true, chars, ext, fields, _subs: subs });
        self.refresh();
    }

    fn field_changed(&mut self, id: u64, key: &str, text: String) {
        let Some(c) = self.cards.iter_mut().find(|c| c.id == id) else { return };
        match (&mut c.rule, key) {
            (Rule::Replace { find, .. }, "find") => *find = text,
            (Rule::Replace { with, .. }, "with") => *with = text,
            (Rule::Insert { text: t, .. }, "text") => *t = text,
            (Rule::Number { sep, .. }, "sep") => *sep = text,
            (Rule::Date { format, .. }, "format") => *format = text,
            (Rule::Date { sep, .. }, "sep") => *sep = text,
            (Rule::Remove { what }, "chars") => {
                c.chars = text.clone();
                if let RemoveMode::Chars(s) = what {
                    *s = text;
                }
            }
            (Rule::Extension { mode }, "ext") => {
                c.ext = text.clone();
                if let ExtMode::Set(s) = mode {
                    *s = text;
                }
            }
            _ => {}
        }
        self.refresh();
    }

    fn edit(&mut self, id: u64, f: impl FnOnce(&mut Card)) {
        if let Some(c) = self.cards.iter_mut().find(|c| c.id == id) {
            f(c);
        }
        self.refresh();
    }

    fn rules(&self) -> Vec<Rule> {
        self.cards.iter().filter(|c| c.on).map(|c| c.rule.clone()).collect()
    }

    fn refresh(&mut self) {
        let order = rename::order(&self.items, self.sort, self.desc);
        match rename::preview(&self.items, &order, &self.rules()) {
            Ok(rows) => {
                self.rows = Rc::new(rows);
                self.rule_err = None;
            }
            Err(e) => {
                self.rule_err = Some(e);
            }
        }
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let have: HashSet<String> = self.items.iter().map(|i| fsx::path_key(&i.path)).collect();
        let mut seen = HashSet::new();
        let paths: Vec<PathBuf> = paths.into_iter().filter(|p| !have.contains(&fsx::path_key(p)) && seen.insert(fsx::path_key(p))).collect();
        if paths.is_empty() {
            return;
        }
        self.loading += paths.len();
        let n = paths.len();
        self.msg = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let items = cx.background_executor().spawn(async move { paths.iter().filter_map(|p| rename::load_item(p)).collect::<Vec<Item>>() }).await;
            let _ = this.update(cx, |v, cx| {
                let have: HashSet<String> = v.items.iter().map(|i| fsx::path_key(&i.path)).collect();
                v.items.extend(items.into_iter().filter(|i| !have.contains(&fsx::path_key(&i.path))));
                v.loading = v.loading.saturating_sub(n);
                v.refresh();
                cx.notify();
            });
        })
        .detach();
    }

    fn pick(&mut self, files: bool, contents: bool, cx: &mut Context<Self>) {
        let prompt = if files { tr("Add files") } else { tr("Add folders") };
        let rx = cx.prompt_for_paths(PathPromptOptions { files, directories: !files, multiple: true, prompt: Some(prompt.into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    let p = if contents { expand_dropped(&paths, false) } else { paths };
                    v.add_paths(p, cx);
                });
            }
        })
        .detach();
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.loading > 0 || !rename::can_apply(&self.rows) {
            return;
        }
        self.busy = true;
        let rows: Vec<Row> = (*self.rows).clone();
        cx.spawn(async move |this, cx| {
            let r2 = rows.clone();
            let res = cx.background_executor().spawn(async move { rename::apply(&r2, &rename::journal_path()) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok(n) => {
                        // the items now live under their new names
                        let moved: HashMap<usize, PathBuf> = rows.iter().filter(|r| r.status == Status::Ready).map(|r| (r.item, r.to())).collect();
                        // a renamed folder moves the items inside it too
                        let folders: Vec<(PathBuf, PathBuf)> = rows.iter().filter(|r| r.status == Status::Ready && v.items[r.item].is_dir).map(|r| (r.from.clone(), r.to())).collect();
                        for (i, it) in v.items.iter_mut().enumerate() {
                            if let Some(p) = moved.get(&i) {
                                it.path = p.clone();
                            }
                            for (from, to) in &folders {
                                if let Ok(rest) = it.path.strip_prefix(from) {
                                    if !rest.as_os_str().is_empty() {
                                        it.path = to.join(rest);
                                    }
                                }
                            }
                        }
                        v.msg = Some((trf!("Renamed %d items.", n as i32), false));
                    }
                    Err(e) => v.msg = Some((trf!("Nothing was renamed: %ls", tr(&e)), true)),
                }
                v.last = rename::last_batch(&rename::journal_path());
                v.refresh();
                cx.notify();
            });
        })
        .detach();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        let Some(batch) = rename::last_batch(&rename::journal_path()) else { return };
        match rename::undo_last(&rename::journal_path()) {
            Ok(n) => {
                // map the list back to the old names (innermost renames are reversed last)
                for st in batch.stages.iter() {
                    for p in st {
                        for it in self.items.iter_mut() {
                            if fsx::same_path(&it.path, &p.to) {
                                it.path = p.from.clone();
                            } else if let Ok(rest) = it.path.strip_prefix(&p.to) {
                                it.path = p.from.join(rest);
                            }
                        }
                    }
                }
                self.msg = Some((trf!("%d items got their old names back.", n as i32), false));
            }
            Err(e) => self.msg = Some((trf!("Could not undo: %ls", tr(&e)), true)),
        }
        self.last = rename::last_batch(&rename::journal_path());
        self.refresh();
        cx.notify();
    }

    fn save_preset(&mut self, cx: &mut Context<Self>) {
        let name = self.preset_name.read(cx).text().trim().to_owned();
        if name.is_empty() {
            self.msg = Some((tr("Type a name for the preset first."), true));
            return;
        }
        match rename::save_preset(&rename::presets_path(), &name, &self.rules()) {
            Ok(()) => {
                self.msg = Some((trf!("Preset \"%ls\" saved.", name), false));
                self.preset_name.update(cx, |f, cx| f.set_text(String::new(), cx));
            }
            Err(e) => self.msg = Some((e.to_string(), true)),
        }
        self.presets = rename::load_presets(&rename::presets_path());
        cx.notify();
    }

    fn load_preset(&mut self, p: &Preset, window: &mut Window, cx: &mut Context<Self>) {
        self.cards.clear();
        for r in p.rules.clone() {
            self.push_card(r, window, cx);
        }
        self.msg = Some((trf!("Preset \"%ls\" loaded.", p.name.clone()), false));
        self.refresh();
        cx.notify();
    }

    // ---- rule cards ------------------------------------------------------------------------------

    fn field(&self, card: &Card, key: &str) -> Option<Entity<TextField>> {
        card.fields.iter().find(|(k, _)| *k == key).map(|(_, f)| f.clone())
    }

    fn place_chips(&self, id: u64, current: Place, cx: &mut Context<Self>) -> Div {
        let mut row = hrow().gap(px(4.)).flex_wrap();
        let at = matches!(current, Place::At(_));
        for (label, p) in [("Before the name", Place::Prefix), ("After the name", Place::Suffix), ("At position", Place::At(0))] {
            let selected = std::mem::discriminant(&current) == std::mem::discriminant(&p);
            row = row.child(chip(SharedString::from(format!("rn-{id}-place-{label}")), t(label), selected).on_click(cx.listener(move |v, _, _, cx| {
                v.edit(id, |c| set_place(&mut c.rule, p));
                cx.notify();
            })));
        }
        if let Place::At(n) = current {
            row = row.child(stepper(format!("rn-{id}-pos"), n as i64, -255, 255, 1, cx, move |v, n, cx| {
                v.edit(id, |c| set_place(&mut c.rule, Place::At(n as i32)));
                cx.notify();
            }));
            if at {
                row = row.child(caption("Negative: from the end"));
            }
        }
        row
    }

    fn card_body(&self, card: &Card, cx: &mut Context<Self>) -> Div {
        let id = card.id;
        let body = div().flex().flex_col().gap(px(8.));
        let fieldrow = |f: Option<Entity<TextField>>, label: &str| -> Div {
            hrow().gap(px(8.)).child(div().w(px(130.)).flex_none().when(rtl(), |d| d.text_right()).child(caption(label))).child(div().flex_1().min_w_0().children(f))
        };
        match &card.rule {
            Rule::Replace { regex, case_sensitive, .. } => {
                let (regex, cs) = (*regex, *case_sensitive);
                body.child(fieldrow(self.field(card, "find"), "Find"))
                    .child(fieldrow(self.field(card, "with"), "Replace with"))
                    .child(
                        hrow()
                            .gap(px(4.))
                            .child(chip(SharedString::from(format!("rn-{id}-rx")), t("Regular expression"), regex).on_click(cx.listener(move |v, _, _, cx| {
                                v.edit(id, |c| {
                                    if let Rule::Replace { regex, .. } = &mut c.rule {
                                        *regex = !*regex;
                                    }
                                });
                                cx.notify();
                            })))
                            .child(chip(SharedString::from(format!("rn-{id}-cs")), t("Match case"), cs).on_click(cx.listener(move |v, _, _, cx| {
                                v.edit(id, |c| {
                                    if let Rule::Replace { case_sensitive, .. } = &mut c.rule {
                                        *case_sensitive = !*case_sensitive;
                                    }
                                });
                                cx.notify();
                            }))),
                    )
            }
            Rule::Insert { at, .. } => body.child(fieldrow(self.field(card, "text"), "Text")).child(self.place_chips(id, *at, cx)),
            Rule::Number { start, step, pad, at, arabic_digits, .. } => {
                let (start, step, pad, ar) = (*start, *step, *pad, *arabic_digits);
                body.child(
                    hrow()
                        .gap(px(10.))
                        .flex_wrap()
                        .child(caption("Start at"))
                        .child(stepper(format!("rn-{id}-start"), start, -99999, 999999, 1, cx, move |v, n, cx| {
                            v.edit(id, |c| {
                                if let Rule::Number { start, .. } = &mut c.rule {
                                    *start = n;
                                }
                            });
                            cx.notify();
                        }))
                        .child(caption("Step"))
                        .child(stepper(format!("rn-{id}-step"), step, -1000, 1000, 1, cx, move |v, n, cx| {
                            v.edit(id, |c| {
                                if let Rule::Number { step, .. } = &mut c.rule {
                                    *step = n;
                                }
                            });
                            cx.notify();
                        }))
                        .child(caption("Digits"))
                        .child(stepper(format!("rn-{id}-pad"), pad as i64, 1, 10, 1, cx, move |v, n, cx| {
                            v.edit(id, |c| {
                                if let Rule::Number { pad, .. } = &mut c.rule {
                                    *pad = n as u32;
                                }
                            });
                            cx.notify();
                        })),
                )
                .child(self.place_chips(id, *at, cx))
                .child(
                    hrow().gap(px(8.)).child(div().flex_1().child(fieldrow(self.field(card, "sep"), "Separator"))).child(
                        chip(SharedString::from(format!("rn-{id}-ar")), t("Arabic-Indic digits (١٢٣)"), ar).on_click(cx.listener(move |v, _, _, cx| {
                            v.edit(id, |c| {
                                if let Rule::Number { arabic_digits, .. } = &mut c.rule {
                                    *arabic_digits = !*arabic_digits;
                                }
                            });
                            cx.notify();
                        })),
                    ),
                )
            }
            Rule::Case { mode } => {
                let mut row = hrow().gap(px(4.)).flex_wrap();
                for (label, m) in [("lower case", CaseMode::Lower), ("UPPER CASE", CaseMode::Upper), ("Title Case", CaseMode::Title), ("Sentence case", CaseMode::Sentence)] {
                    row = row.child(chip(SharedString::from(format!("rn-{id}-case-{label}")), t(label), *mode == m).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit(id, |c| c.rule = Rule::Case { mode: m });
                        cx.notify();
                    })));
                }
                body.child(row)
            }
            Rule::Remove { what } => {
                let mut row = hrow().gap(px(4.)).flex_wrap();
                let modes: [(&str, u8); 6] = [("First characters", 0), ("Last characters", 1), ("These characters", 2), ("Digits", 3), ("Text in brackets", 4), ("Accents and Arabic diacritics", 5)];
                let cur = match what {
                    RemoveMode::First(_) => 0,
                    RemoveMode::Last(_) => 1,
                    RemoveMode::Chars(_) => 2,
                    RemoveMode::Digits => 3,
                    RemoveMode::Brackets => 4,
                    RemoveMode::Marks => 5,
                };
                for (label, k) in modes {
                    row = row.child(chip(SharedString::from(format!("rn-{id}-rm-{k}")), t(label), cur == k).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit(id, |c| {
                            let what = match k {
                                0 => RemoveMode::First(1),
                                1 => RemoveMode::Last(1),
                                2 => RemoveMode::Chars(c.chars.clone()),
                                3 => RemoveMode::Digits,
                                4 => RemoveMode::Brackets,
                                _ => RemoveMode::Marks,
                            };
                            c.rule = Rule::Remove { what };
                        });
                        cx.notify();
                    })));
                }
                let body = body.child(row);
                match what {
                    RemoveMode::First(n) | RemoveMode::Last(n) => {
                        let first = matches!(what, RemoveMode::First(_));
                        body.child(hrow().gap(px(8.)).child(caption("How many")).child(stepper(format!("rn-{id}-n"), *n as i64, 1, 255, 1, cx, move |v, n, cx| {
                            v.edit(id, |c| c.rule = Rule::Remove { what: if first { RemoveMode::First(n as u32) } else { RemoveMode::Last(n as u32) } });
                            cx.notify();
                        })))
                    }
                    RemoveMode::Chars(_) => body.child(fieldrow(self.field(card, "chars"), "Characters")),
                    RemoveMode::Marks => body.child(caption("Hamza and madda stay: they are part of the spelling.")),
                    _ => body,
                }
            }
            Rule::Date { source, at, .. } => {
                let mut row = hrow().gap(px(4.)).flex_wrap();
                for (label, s) in [("Date taken (photos)", DateSource::Taken), ("Date modified", DateSource::Modified), ("Date created", DateSource::Created)] {
                    row = row.child(chip(SharedString::from(format!("rn-{id}-src-{label}")), t(label), *source == s).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit(id, |c| {
                            if let Rule::Date { source, .. } = &mut c.rule {
                                *source = s;
                            }
                        });
                        cx.notify();
                    })));
                }
                body.child(row)
                    .child(fieldrow(self.field(card, "format"), "Format"))
                    .child(caption("YYYY year · MM month · DD day · hh hour · mm minute · ss second"))
                    .child(self.place_chips(id, *at, cx))
                    .child(fieldrow(self.field(card, "sep"), "Separator"))
            }
            Rule::Trim { collapse } => {
                let on = *collapse;
                body.child(
                    hrow().gap(px(4.)).child(chip(SharedString::from(format!("rn-{id}-col")), t("Also turn double spaces into one"), on).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit(id, |c| c.rule = Rule::Trim { collapse: !on });
                        cx.notify();
                    }))),
                )
                .child(caption("Removes spaces at both ends and invisible direction marks."))
            }
            Rule::Extension { mode } => {
                let mut row = hrow().gap(px(4.)).flex_wrap();
                let cur = match mode {
                    ExtMode::Lower => 0,
                    ExtMode::Upper => 1,
                    ExtMode::Set(_) => 2,
                    ExtMode::Remove => 3,
                };
                for (label, k) in [("lower case", 0u8), ("UPPER CASE", 1), ("Change to", 2), ("Remove", 3)] {
                    row = row.child(chip(SharedString::from(format!("rn-{id}-ext-{k}")), t(label), cur == k).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit(id, |c| {
                            let mode = match k {
                                0 => ExtMode::Lower,
                                1 => ExtMode::Upper,
                                2 => ExtMode::Set(c.ext.clone()),
                                _ => ExtMode::Remove,
                            };
                            c.rule = Rule::Extension { mode };
                        });
                        cx.notify();
                    })));
                }
                let body = body.child(row);
                if cur == 2 {
                    body.child(fieldrow(self.field(card, "ext"), "New extension"))
                } else {
                    body
                }
            }
        }
    }

    fn card(&self, idx: usize, card: &Card, cx: &mut Context<Self>) -> Div {
        let id = card.id;
        let on = card.on;
        let n = self.cards.len();
        let bad = self.rule_err.as_ref().filter(|e| self.cards.iter().filter(|c| c.on).position(|c| c.id == id) == Some(e.index));
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(rgb(RAISE))
            .border_1()
            .border_color(rgb(if bad.is_some() { REC } else { LINE }))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(
                        div().id(SharedString::from(format!("rn-{id}-on"))).cursor_pointer().child(checkbox(on)).on_click(cx.listener(move |v, _, _, cx| {
                            v.edit(id, |c| c.on = !c.on);
                            cx.notify();
                        })),
                    )
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(format!("{}", idx + 1)))
                    .child(div().flex_1().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(rgb(if on { FG } else { MUTED })).when(rtl(), |d| d.text_right()).child(t(card.rule.label())))
                    .when(idx > 0, |d| {
                        d.child(arrow_button(SharedString::from(format!("rn-{id}-up")), true).on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(i) = v.cards.iter().position(|c| c.id == id) {
                                if i > 0 {
                                    v.cards.swap(i, i - 1);
                                    v.refresh();
                                    cx.notify();
                                }
                            }
                        })))
                    })
                    .when(idx + 1 < n, |d| {
                        d.child(arrow_button(SharedString::from(format!("rn-{id}-down")), false).on_click(cx.listener(move |v, _, _, cx| {
                            if let Some(i) = v.cards.iter().position(|c| c.id == id) {
                                if i + 1 < v.cards.len() {
                                    v.cards.swap(i, i + 1);
                                    v.refresh();
                                    cx.notify();
                                }
                            }
                        })))
                    })
                    .child(icon_button(SharedString::from(format!("rn-{id}-x")), "x", 11.).on_click(cx.listener(move |v, _, _, cx| {
                        v.cards.retain(|c| c.id != id);
                        v.refresh();
                        cx.notify();
                    }))),
            )
            .when(on, |d| d.child(self.card_body(card, cx)))
            .when_some(bad, |d, e| d.child(div().text_size(px(11.5)).text_color(rgb(REC)).child(v(trf!("This pattern has an error: %ls", e.message.lines().last().unwrap_or("").to_owned())))))
    }

    fn preview_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.rows.clone();
        let view = cx.entity().downgrade();
        let arrow = if rtl() { "←" } else { "→" };
        let count = rows.len();
        uniform_list("rn-preview", count, move |range, _, _| {
            range
                .map(|i| {
                    let r = &rows[i];
                    let (color, note_text) = match r.status {
                        Status::Ready => (FG, None),
                        Status::Unchanged => (FAINT, None),
                        Status::Invalid(p) | Status::Conflict(p) => (REC, Some(p.message())),
                    };
                    let view = view.clone();
                    let item = r.item;
                    let name_cell = |s: &str, c: u32| div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(12.5)).text_color(rgb(c)).when(rtl(), |d| d.text_right()).child(v_auto(s.to_owned()));
                    hrow()
                        .id(("rn-row", i))
                        .h(px(30.))
                        .gap(px(8.))
                        .px(px(8.))
                        .rounded(px(6.))
                        .hover(|s| s.bg(rgb(RAISE)))
                        .when(r.status.is_problem(), |d| d.bg(rgb(0x2a1a1c)))
                        .child(name_cell(&r.old, MUTED))
                        .child(div().flex_none().text_size(px(12.)).text_color(rgb(FAINT)).child(arrow))
                        .child(name_cell(&r.new, color))
                        .when_some(note_text, |d, n| d.child(div().flex_none().max_w(px(200.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.)).text_color(rgb(REC)).child(t(n))))
                        .child(icon_button(("rn-row-x", i), "x", 10.).on_click(move |_, _, cx| {
                            let _ = view.update(cx, |v, cx| {
                                if item < v.items.len() {
                                    v.items.remove(item);
                                    v.refresh();
                                    cx.notify();
                                }
                            });
                        }))
                })
                .collect::<Vec<_>>()
        })
        .h(px(340.))
        .into_any_element()
    }
}

fn set_place(r: &mut Rule, p: Place) {
    match r {
        Rule::Insert { at, .. } | Rule::Number { at, .. } | Rule::Date { at, .. } => *at = p,
        _ => {}
    }
}

impl Render for RenameView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (ready, unchanged, problems) = rename::counts(&self.rows);
        let can = ready > 0 && problems == 0 && self.loading == 0 && !self.busy && self.rule_err.is_none();

        // ---- files ----
        let files_bar = hrow()
            .gap(px(6.))
            .flex_wrap()
            .child(button("rn-add-files", t("Add files…")).child(icon("file-in", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(true, false, cx))))
            .child(button("rn-add-folders", t("Add folders…")).child(icon("folder", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(false, false, cx))))
            .child(button("rn-add-contents", t("Add files in a folder…")).on_click(cx.listener(|v, _, _, cx| v.pick(false, true, cx))))
            .when(!self.items.is_empty(), |d| {
                d.child(button("rn-clear", t("Clear list")).on_click(cx.listener(|v, _, _, cx| {
                    v.items.clear();
                    v.msg = None;
                    v.refresh();
                    cx.notify();
                })))
            });
        let mut sort = hrow().gap(px(4.)).flex_wrap().child(caption("Order"));
        for (label, s) in [("As added", SortBy::Added), ("Name", SortBy::Name), ("Date modified", SortBy::Modified), ("Date taken", SortBy::Taken), ("Size", SortBy::Size)] {
            let sel = self.sort == s;
            sort = sort.child(chip(SharedString::from(format!("rn-sort-{label}")), t(label), sel).on_click(cx.listener(move |v, _, _, cx| {
                if v.sort == s {
                    v.desc = !v.desc;
                } else {
                    v.sort = s;
                    v.desc = false;
                }
                v.refresh();
                cx.notify();
            })));
        }
        let sort = sort.when(self.sort != SortBy::Added, |d| d.child(caption(if self.desc { "Descending" } else { "Ascending" })));

        let drop = drop_zone("rn-drop", "file-in", "Drop files or folders here").on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
            v.add_paths(paths.paths().to_vec(), cx);
        }));

        // ---- rules ----
        let mut rules = div().flex().flex_col().gap(px(8.));
        for (i, c) in self.cards.iter().enumerate() {
            rules = rules.child(self.card(i, c, cx));
        }
        let mut add = hrow().gap(px(4.)).flex_wrap().child(caption("Add rule"));
        for (k, r) in Rule::templates().into_iter().enumerate() {
            let label = r.label();
            add = add.child(chip(("rn-add-rule", k), t(label), false).on_click(cx.listener(move |v, _, window, cx| {
                v.push_card(r.clone(), window, cx);
                cx.notify();
            })));
        }

        // ---- presets ----
        let mut presets = hrow().gap(px(6.)).flex_wrap();
        for (i, p) in self.presets.iter().enumerate() {
            let p2 = p.clone();
            let name = p.name.clone();
            presets = presets.child(
                hrow()
                    .gap(px(2.))
                    .rounded(px(7.))
                    .bg(rgb(RAISE))
                    .pl(px(4.))
                    .child(chip(("rn-preset", i), p.name.clone(), false).on_click(cx.listener(move |v, _, window, cx| v.load_preset(&p2, window, cx))))
                    .child(icon_button(("rn-preset-x", i), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                        let _ = rename::delete_preset(&rename::presets_path(), &name);
                        v.presets = rename::load_presets(&rename::presets_path());
                        cx.notify();
                    }))),
            );
        }
        let presets_panel = panel(t("Presets"))
            .when(self.presets.is_empty(), |d| d.child(caption("Save the rules above to use them again later.")))
            .child(presets)
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1().child(self.preset_name.clone()))
                    .child(button("rn-preset-save", t("Save rules as preset")).on_click(cx.listener(|v, _, _, cx| v.save_preset(cx)))),
            );

        // ---- preview ----
        let summary = if self.loading > 0 {
            tf!("Reading %d items…", self.loading as i32)
        } else if self.items.is_empty() {
            t("Add files or folders to see the new names.")
        } else {
            tf!("%d to rename · %d unchanged · %d problems", ready as i32, unchanged as i32, problems as i32)
        };
        let preview = panel(t("Preview"))
            .child(hrow().gap(px(8.)).child(div().flex_1().text_size(px(12.)).text_color(rgb(if problems > 0 { REC } else { MUTED })).when(rtl(), |d| d.text_right()).child(summary)))
            .when(!self.rows.is_empty(), |d| d.child(self.preview_list(cx)))
            .when(problems > 0, |d| d.child(caption("Names in red would fail or collide; fix the rules before renaming.")))
            .child(
                hrow()
                    .gap(px(8.))
                    .child(div().flex_1())
                    .when_some(self.last.as_ref(), |d, b| {
                        d.child(small(trf!("Last rename: %d items, %ls", b.len() as i32, when_text(b.time))))
                            .child(button("rn-undo", t("Undo last rename")).child(icon("undo", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.undo(cx))))
                    })
                    .child(
                        primary_button("rn-apply", if self.busy { t("Renaming…") } else { tf!("Rename %d items", ready as i32) })
                            .when(!can, |d| d.opacity(0.4).cursor_default())
                            .on_click(cx.listener(|v, _, _, cx| v.apply(cx))),
                    ),
            );

        div()
            .id("rename-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(SP_PAGE))
            .flex()
            .flex_col()
            .gap(px(14.))
            .font_family(ui_font())
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| v.add_paths(paths.paths().to_vec(), cx)))
            .child(page_head("Bulk renamer", "Rename many files and folders at once with rules. Arabic names are safe; every rename can be undone."))
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .child(panel(tf!("Files (%d)", self.items.len() as i32)).child(files_bar).child(sort).when(self.items.is_empty(), |d| d.child(drop)))
            .child(panel(t("Rules")).child(note(tr("Rules run from top to bottom on the name; the extension changes only with the Extension rule."))).child(rules).child(add))
            .child(preview)
            .child(presets_panel)
    }
}
