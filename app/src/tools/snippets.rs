//! Text expander: the snippet list and editor (trigger, multi-line text with `{date}`, `{time}`,
//! `{clipboard}`, `{cursor}`), on / pause, import / export, excluded apps. Logic:
//! `kinora_snippets` (the expansion itself runs on the shell thread).

use super::clean::{hrow, row_shell};
use super::{Group, ToolInfo};
use crate::rtl_text::{self, para, t, tf, v, v_auto};
use crate::settings_ui::{TextEvent, TextField};
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{i18n, services, settings, tr, trf};
use kinora_snippets::engine::{self, KEY_ENABLED, KEY_EXCLUDE};
use kinora_snippets::store::{self, Snippet};
use std::time::{Duration, Instant};

pub const INFO: ToolInfo = ToolInfo { id: "snippets", title: "Text expander", icon: "keyboard", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| SnippetsView::new(window, cx)).into()
}

fn rtl() -> bool {
    i18n::rtl()
}

fn col() -> Div {
    let d = div().flex().flex_col();
    if rtl() {
        d.items_end()
    } else {
        d
    }
}

fn muted(text: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(text))
}

// ---- multi-line text box -------------------------------------------------------------------------

/// A small multi-line text box on the shared editing model ([`crate::text_edit`]): selection,
/// Ctrl+A / C / X / V, word moves, typing through the platform input handler (Arabic layouts,
/// IMEs); Enter = new line.
pub struct TextArea {
    focus: FocusHandle,
    buf: Buffer,
    placeholder: String,
    hits: text_edit::Hits,
    mouse: text_edit::MouseSel,
}

impl EventEmitter<TextEvent> for TextArea {}

impl text_edit::MouseText for TextArea {
    fn mouse_parts(&mut self) -> (&mut Buffer, &text_edit::Hits, &mut text_edit::MouseSel) {
        (&mut self.buf, &self.hits, &mut self.mouse)
    }
    fn mouse_focus(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        window.focus(&self.focus);
    }
}

impl TextArea {
    pub(crate) fn new(placeholder: &str, cx: &mut Context<Self>) -> Self {
        TextArea {
            focus: cx.focus_handle(),
            buf: Buffer::new(true),
            placeholder: placeholder.to_owned(),
            hits: text_edit::Hits::new(),
            mouse: text_edit::MouseSel::default(),
        }
    }

    pub(crate) fn text(&self) -> &str {
        self.buf.text()
    }

    pub(crate) fn set_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.buf.set_text(&store::normalize(&text));
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(TextEvent::Changed);
    }

    /// Insert at the caret (replacing the selection): the placeholder chips.
    fn push(&mut self, s: &str, cx: &mut Context<Self>) {
        if self.buf.insert(s) {
            self.changed(cx);
        }
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match text_edit::apply_key(&mut self.buf, &ev.keystroke, false, false, cx) {
            KeyResult::Ignored => return,
            KeyResult::Handled => {}
            KeyResult::Changed => self.changed(cx),
            KeyResult::Submit => cx.emit(TextEvent::Submit),
            KeyResult::Cancel => cx.emit(TextEvent::Cancel),
        }
        cx.notify();
        cx.stop_propagation();
    }
}

text_edit::impl_buffer_input_handler!(TextArea, buf, changed);

impl Render for TextArea {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let shell = div()
            .id("text-area")
            .key_context("TextArea")
            .track_focus(&self.focus)
            .relative()
            .w_full()
            .min_h(px(110.))
            .p(px(10.))
            .rounded(px(8.))
            .bg(rgb(BG))
            .border_1()
            .border_color(rgb(if focused { ZOOM } else { LINE }))
            .cursor(CursorStyle::IBeam)
            .text_size(px(12.5))
            .text_color(rgb(FG))
            .overflow_hidden()
            .on_key_down(cx.listener(Self::on_key));
        // Mouse: click places the caret, Shift+click extends, double click = word, triple click =
        // line, dragging selects.
        let (shell, watch) = text_edit::mouse_text(shell, false, cx);
        shell
            .child(div().w_full().when(rtl() && self.buf.text().is_empty(), |d| d.flex().flex_col().items_end()).child(text_edit::body_with(&self.buf, &self.placeholder, focused, false, Some(&self.hits))))
            .child(text_edit::input_canvas(&self.focus, cx.entity()))
            .child(watch)
    }
}

// ---- view ----------------------------------------------------------------------------------------------

pub struct SnippetsView {
    /// Index being edited (None = a new snippet).
    sel: Option<usize>,
    trigger: Entity<TextField>,
    text: Entity<TextArea>,
    exclude: Entity<TextField>,
    error: Option<String>,
    note: Option<(String, Instant)>,
    seen_rev: u64,
    last_render: Option<Instant>,
    polling: bool,
    _subs: Vec<Subscription>,
}

impl SnippetsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let trigger = cx.new(|cx| TextField::new(String::new(), "Trigger, e.g. ;sig", window, cx));
        let text = cx.new(|cx| TextArea::new("Text it becomes. Line breaks and Arabic are fine.", cx));
        let exclude = cx.new(|cx| TextField::new(String::new(), "Program file name, e.g. keepass.exe", window, cx));
        let subs = vec![
            cx.subscribe(&trigger, |this: &mut Self, _, ev: &TextEvent, cx| {
                this.error = None;
                if *ev == TextEvent::Submit {
                    this.save(cx);
                }
                cx.notify();
            }),
            cx.subscribe(&text, |this: &mut Self, _, _: &TextEvent, cx| {
                this.error = None;
                cx.notify();
            }),
            cx.subscribe(&exclude, |this: &mut Self, f, ev: &TextEvent, cx| {
                if *ev == TextEvent::Submit {
                    this.add_exclude(cx);
                } else if *ev == TextEvent::Cancel {
                    f.update(cx, |f, cx| f.set_text(String::new(), cx));
                }
                cx.notify();
            }),
        ];
        SnippetsView { sel: None, trigger, text, exclude, error: None, note: None, seen_rev: store::revision(), last_render: None, polling: false, _subs: subs }
    }

    fn flash(&mut self, text: String, cx: &mut Context<Self>) {
        self.note = Some((text, Instant::now()));
        cx.notify();
    }

    /// Redraw when the list or the expansion count changes elsewhere (import, typing), only
    /// while the view is drawn.
    fn poll(&mut self, cx: &mut Context<Self>) {
        if self.polling {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(700)).await;
            let r = this.update(cx, |v: &mut SnippetsView, cx| {
                if !v.last_render.is_some_and(|t| t.elapsed() < Duration::from_secs(3)) {
                    v.polling = false;
                    return false;
                }
                let rev = store::revision() ^ (engine::expansions() << 32);
                if rev != v.seen_rev {
                    v.seen_rev = rev;
                    cx.notify();
                }
                true
            });
            if !matches!(r, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    /// Edit the snippet with this abbreviation (the hub's search).
    pub fn reveal(&mut self, trigger: &str, window: &mut Window, cx: &mut Context<Self>) {
        let i = store::list().iter().position(|s| s.trigger == trigger);
        if i.is_some() {
            self.select(i, window, cx);
        }
    }

    fn select(&mut self, i: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let list = store::list();
        let s = i.and_then(|i| list.get(i).cloned());
        self.sel = s.as_ref().and(i);
        self.error = None;
        let (tr_, tx) = s.map(|s| (s.trigger, s.text)).unwrap_or_default();
        self.trigger.update(cx, |f, cx| f.set_text(tr_, cx));
        self.text.update(cx, |f, cx| f.set_text(tx, cx));
        self.trigger.read(cx).focus(window);
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let trig = self.trigger.read(cx).text().trim().to_owned();
        let text = self.text.read(cx).text().to_owned();
        let list = store::list();
        if let Some(e) = store::check_trigger(&trig, &list, self.sel) {
            self.error = Some(tr(e));
            cx.notify();
            return;
        }
        if text.is_empty() {
            self.error = Some(tr("Type the text it becomes"));
            cx.notify();
            return;
        }
        let enabled = self.sel.and_then(|i| list.get(i)).map(|s| s.enabled).unwrap_or(true);
        let is_new = self.sel.is_none();
        store::upsert(self.sel, Snippet { enabled, ..Snippet::new(&trig, &text) });
        if is_new {
            self.sel = Some(store::list().len().saturating_sub(1));
        }
        self.flash(trf!("Saved %ls", trig), cx);
    }

    fn add_exclude(&mut self, cx: &mut Context<Self>) {
        let mut name = self.exclude.read(cx).text().trim().trim_matches('"').to_lowercase();
        if name.is_empty() {
            return;
        }
        if let Some(n) = name.rsplit(['\\', '/']).next() {
            name = n.to_owned();
        }
        if !name.ends_with(".exe") {
            name.push_str(".exe");
        }
        let mut l = settings::get_list(KEY_EXCLUDE);
        if !l.iter().any(|x| x.eq_ignore_ascii_case(&name)) {
            l.push(name);
            settings::set_list(KEY_EXCLUDE, &l);
        }
        self.exclude.update(cx, |f, cx| f.set_text(String::new(), cx));
        cx.notify();
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Import snippets").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let r = cx.background_executor().spawn(async move { store::import(&p) }).await;
            let _ = this.update(cx, |v, cx| match r {
                Ok((a, rep)) => v.flash(trf!("Imported: %d new, %d replaced", a, rep), cx),
                Err(e) => v.flash(trf!("Could not import: %ls", e), cx),
            });
        })
        .detach();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let dir = std::env::var("USERPROFILE").map(|h| std::path::PathBuf::from(h).join("Documents")).unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some("Kinora snippets.json"));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(p))) = rx.await else { return };
            let r = store::export(&p);
            let _ = this.update(cx, |v, cx| match r {
                Ok(()) => v.flash(tr("Snippets exported"), cx),
                Err(e) => v.flash(trf!("Could not export: %ls", e), cx),
            });
        })
        .detach();
    }

    fn list_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let list = store::list();
        let mut rows = col().w_full().gap(px(2.));
        if list.is_empty() {
            rows = rows.child(muted(tr("No snippets yet. Create one on the right.")));
        }
        for (i, s) in list.iter().enumerate() {
            let sel = self.sel == Some(i);
            let first = s.text.lines().next().unwrap_or("").to_owned();
            let more = s.text.contains('\n');
            let on = s.enabled;
            rows = rows.child(
                row_shell(("sn", i))
                    .py(px(5.))
                    .cursor_pointer()
                    .when(sel, |d| d.bg(rgb(RAISE2)))
                    .child(div().id(("sn-on", i)).child(toggle(on)).on_click(cx.listener(move |_, _, _, cx| {
                        cx.stop_propagation();
                        store::set_enabled(i, !on);
                        cx.notify();
                    })))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_size(px(12.5)).font_family("Consolas").font_weight(FontWeight::SEMIBOLD).text_color(rgb(if on { FG } else { FAINT })).child(v_auto(s.trigger.clone())))
                            .child(
                                div()
                                    .w_full()
                                    .text_size(px(11.5))
                                    .text_color(rgb(MUTED))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .when(rtl_text::starts_rtl(&first) || rtl(), |d| d.text_right())
                                    .child(v_auto(if more { format!("{first} …") } else { first })),
                            ),
                    )
                    .on_click(cx.listener(move |v, _, window, cx| v.select(Some(i), window, cx))),
            );
        }
        col()
            .w(px(300.))
            .flex_none()
            .h_full()
            .gap(px(8.))
            .child(
                hrow()
                    .gap(px(6.))
                    .child(primary_button("sn-new", t("New snippet")).on_click(cx.listener(|v, _, window, cx| v.select(None, window, cx))))
                    .child(button("sn-import", t("Import")).on_click(cx.listener(|v, _, _, cx| v.import(cx))))
                    .child(button("sn-export", t("Export")).on_click(cx.listener(|v, _, _, cx| v.export(cx)))),
            )
            .child(div().id("sn-list").w_full().flex_1().min_h_0().overflow_y_scroll().child(rows))
    }

    fn editor(&mut self, cx: &mut Context<Self>) -> Div {
        let mut ph = hrow().gap(px(6.)).flex_wrap();
        for (k, (tag, what)) in [("{date}", "Date"), ("{time}", "Time"), ("{clipboard}", "Clipboard"), ("{cursor}", "Cursor position")].into_iter().enumerate() {
            ph = ph.child(chip(("ph", k), v(format!("{} {tag}", tr(what))), false).on_click(cx.listener(move |v, _, _, cx| {
                v.text.update(cx, |f, cx| f.push(tag, cx));
            })));
        }
        let editing = self.sel.is_some();
        let mut actions = hrow().gap(px(8.)).child(primary_button("sn-save", t("Save")).on_click(cx.listener(|v, _, _, cx| v.save(cx))));
        if let Some(i) = self.sel {
            actions = actions.child(button("sn-del", t("Delete")).on_click(cx.listener(move |v, _, window, cx| {
                store::remove(i);
                v.select(None, window, cx);
                v.flash(tr("Snippet deleted"), cx);
            })));
        }
        col()
            .flex_1()
            .min_w_0()
            .gap(px(8.))
            .p(px(SP_CARD))
            .rounded(px(12.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t(if editing { "Edit snippet" } else { "New snippet" })))
            .child(label(t("Trigger")))
            .child(self.trigger.clone())
            .child(label(t("Snippet text")))
            .child(self.text.clone())
            .child(muted(tr("Insert:")))
            .child(ph)
            .when_some(self.error.clone(), |d, e| d.child(div().text_size(px(12.)).text_color(rgb(REC)).child(v(e))))
            .child(actions)
            .child(muted(tr("Tip: start triggers with a symbol such as ; so they never fire in normal words. {cursor} puts the caret there after inserting.")))
    }

    fn settings_card(&mut self, cx: &mut Context<Self>) -> Div {
        let on = settings::get_bool(KEY_ENABLED, true);
        let paused = engine::paused();
        let mut ex_rows = hrow().gap(px(6.)).flex_wrap();
        for (k, name) in settings::get_list(KEY_EXCLUDE).into_iter().enumerate() {
            let n = name.clone();
            ex_rows = ex_rows.child(
                hrow()
                    .gap(px(4.))
                    .px(px(8.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .bg(rgb(RAISE))
                    .child(div().text_size(px(12.)).text_color(rgb(FG)).child(v(name)))
                    .child(icon_button(("ex-del", k), "x", 9.).on_click(cx.listener(move |_, _, _, cx| {
                        let l: Vec<String> = settings::get_list(KEY_EXCLUDE).into_iter().filter(|x| *x != n).collect();
                        settings::set_list(KEY_EXCLUDE, &l);
                        cx.notify();
                    }))),
            );
        }
        col()
            .w_full()
            .gap(px(6.))
            .p(px(SP_CARD))
            .rounded(px(12.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .child(toggle_row("sn-enabled", tr("Expand snippets as I type"), on).on_click(cx.listener(|_, _, _, cx| {
                settings::set_bool(KEY_ENABLED, !settings::get_bool(KEY_ENABLED, true));
                cx.notify();
            })))
            .when(on, |d| d.child(toggle_row("sn-paused", tr("Paused"), paused).on_click(cx.listener(|_, _, _, cx| {
                engine::set_paused(!engine::paused());
                cx.notify();
            }))))
            .child(label(t("Excluded apps")))
            .child(ex_rows)
            .child(hrow().w_full().gap(px(8.)).child(div().flex_1().child(self.exclude.clone())).child(button("ex-add", t("Add")).on_click(cx.listener(|v, _, _, cx| v.add_exclude(cx)))))
            .child(muted(tr("Never in games, in password boxes (when the app marks them) or in the excluded apps.")))
            .child(hrow().child(button("sn-settings", t("More settings")).on_click(|_, _, _| services::open_settings(kinora_snippets::module::PAGE))))
    }
}

impl Render for SnippetsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.note.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(5)) {
            self.note = None;
        }
        self.last_render = Some(Instant::now());
        self.poll(cx);
        let status = self.note.as_ref().map(|(n, _)| n.clone()).unwrap_or_default();
        let n = store::list().len();
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(20.))
            .font_family(ui_font())
            .child(
                hrow()
                    .justify_between()
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Text expander")))
                    .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(tf!("%d snippets · %d expanded", n, engine::expansions()))),
            )
            .child(hrow().flex_1().min_h_0().items_start().gap(px(14.)).child(self.list_panel(cx)).child(
                div().id("sn-right").flex_1().min_w_0().h_full().overflow_y_scroll().child(col().gap(px(12.)).child(self.editor(cx)).child(self.settings_card(cx))),
            ))
            .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(status)))
    }
}
