//! "Notes" tool: the quick notes in `Documents\Kinora Notes` (Markdown files): list with search
//! and pins, a multi-line editor (Arabic / English, caret movement, autosave, Ctrl+S), new note,
//! delete to the Recycle Bin (asks first), open the folder. Logic: `kinora-notes`.
//!
//! The editor uses the app-wide editing model and drawing of [`crate::text_edit`] (selection,
//! Ctrl+A / C / X / V, word moves; Arabic lines drawn in visual order).

use super::ui_input::{hrow, muted, rtl, Input, InputEvent};
use super::{Group, ToolInfo};
use crate::rtl_text::{self, t, v};
use crate::text_edit::{self, Buffer, KeyResult};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_notes::{self as notes, Note};
use kinora_shell_core::tr;
use std::path::PathBuf;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "notes", title: "Notes", icon: "note", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| NotesView::new(window, cx)).into()
}

pub struct NotesView {
    list: Vec<Note>,
    search: Input,
    editor: FocusHandle,
    /// Open note (None = a new, unsaved one).
    path: Option<PathBuf>,
    /// The note being edited (logical text, caret, selection).
    buf: Buffer,
    dirty: bool,
    gen: u64,
    confirm_delete: bool,
    error: Option<String>,
    folder: String,
    /// Where the note's text is drawn, and the mouse selection in progress.
    hits: text_edit::Hits,
    mouse: text_edit::MouseSel,
}

impl text_edit::MouseText for NotesView {
    fn mouse_parts(&mut self) -> (&mut Buffer, &text_edit::Hits, &mut text_edit::MouseSel) {
        (&mut self.buf, &self.hits, &mut self.mouse)
    }
    fn mouse_focus(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        window.focus(&self.editor);
    }
}

impl NotesView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut v = NotesView {
            list: notes::list(),
            search: Input::new(cx),
            editor: cx.focus_handle(),
            path: None,
            buf: Buffer::new(true),
            dirty: false,
            gen: 0,
            confirm_delete: false,
            error: None,
            folder: notes::dir().display().to_string(),
            hits: text_edit::Hits::new(),
            mouse: text_edit::MouseSel::default(),
        };
        if let Some(n) = v.list.first().cloned() {
            v.open(&n);
        }
        let _ = window;
        v
    }

    fn reload(&mut self) {
        self.list = notes::list();
    }

    /// Open the note at `path` with the first match of `query` selected (the hub's search).
    pub fn reveal(&mut self, path: &std::path::Path, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.save();
        self.reload();
        let Some(n) = self.list.iter().find(|n| n.path == path).cloned() else { return };
        self.open(&n);
        if let Some(r) = crate::hub_search::first_match(self.buf.text(), query) {
            self.buf.select_range(r.start, r.end);
        }
        window.focus(&self.editor);
        cx.notify();
    }

    fn open(&mut self, n: &Note) {
        self.path = Some(n.path.clone());
        self.buf.set_text(notes::read(&n.path).trim_end_matches('\n'));
        self.dirty = false;
        self.confirm_delete = false;
        self.error = None;
    }

    /// Write the open note (new → creates the file). No-op when unchanged.
    fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let r = match &self.path {
            Some(p) => notes::save(p, self.buf.text()),
            None if self.buf.text().trim().is_empty() => return,
            None => notes::save_new(self.buf.text()),
        };
        match r {
            Ok(p) => {
                self.path = Some(p);
                self.dirty = false;
                self.error = None;
                self.reload();
            }
            Err(e) => self.error = Some(format!("{} ({e})", tr("Could not save the note"))),
        }
    }

    fn new_note(&mut self, window: &mut Window) {
        self.save();
        self.path = None;
        self.buf.set_text("");
        self.dirty = false;
        self.confirm_delete = false;
        window.focus(&self.editor);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        self.gen += 1;
        let gen = self.gen;
        // Autosave 1.5 s after the last keystroke.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |v, cx| {
                if v.gen == gen {
                    v.save();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = &k.modifiers;
        let edited = match k.key.as_str() {
            "s" if m.control && !m.alt => {
                self.save();
                false
            }
            "tab" if !m.control && !m.alt => self.buf.insert("    "),
            _ => match text_edit::apply_key(&mut self.buf, k, false, true, cx) {
                KeyResult::Changed => true,
                // Ctrl+Enter saves now.
                KeyResult::Submit => {
                    self.save();
                    false
                }
                KeyResult::Ignored | KeyResult::Handled | KeyResult::Cancel => false,
            },
        };
        if edited {
            self.changed(cx);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn row(&self, n: &Note, cx: &mut Context<Self>) -> Stateful<Div> {
        let selected = self.path.as_ref() == Some(&n.path);
        let note = n.clone();
        let date = n.name.get(..10).unwrap_or("").to_owned();
        let preview = n.preview(80);
        div()
            .id(SharedString::from(format!("note-{}", n.name)))
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(10.))
            .py(px(8.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |d| d.bg(rgb(RAISE2)))
            .when(!selected, |d| d.hover(|s| s.bg(rgb(RAISE))))
            .when(rtl(), |d| d.items_end())
            .child(
                hrow()
                    .w_full()
                    .gap(px(6.))
                    .when(n.pinned, |d| d.child(icon("pin", 11., ZOOM)))
                    .child(div().flex_1().min_w_0().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(rgb(FG)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(v(n.title.clone())))
                    .child(div().flex_none().text_size(px(10.5)).text_color(rgb(FAINT)).child(date)),
            )
            .when(!preview.is_empty(), |d| d.child(div().w_full().text_size(px(11.5)).text_color(rgb(MUTED)).overflow_hidden().whitespace_nowrap().text_ellipsis().child(rtl_text::v_auto(preview))))
            .on_click(cx.listener(move |v, _, window, cx| {
                v.save();
                v.open(&note);
                window.focus(&v.editor);
                cx.notify();
            }))
    }

    fn editor_view(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let focused = self.editor.is_focused(window);
        let shell = div()
            .id("note-editor")
            .track_focus(&self.editor)
            .flex_1()
            .min_h_0()
            .p(px(14.))
            .rounded(px(10.))
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(if focused { ZOOM } else { LINE }))
            .cursor_text()
            .overflow_y_scroll()
            .on_key_down(cx.listener(Self::on_key));
        // Mouse: click places the caret, Shift+click extends, double click selects a word, triple
        // click the line (paragraph), dragging selects (by words / lines after a double / triple click).
        let (shell, watch) = text_edit::mouse_text(shell, false, cx);
        shell
            .child(watch)
            .child(if self.buf.text().is_empty() && !focused {
                div().text_size(px(14.)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(t("Write anything… The first line becomes the title."))
            } else {
                div().w_full().text_size(px(14.)).line_height(px(20.)).child(text_edit::body_with(&self.buf, "", focused, false, Some(&self.hits)))
            })
    }
}

impl Render for NotesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let q = self.search.text().to_owned();
        let rows: Vec<Note> = self.list.iter().filter(|n| n.matches(&q)).cloned().collect();
        let mut list = div().id("notes-list").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(2.));
        if rows.is_empty() {
            list = list.child(div().p(px(10.)).child(muted(if self.list.is_empty() { tr("No notes yet. Press the quick note hotkey or click New note.") } else { tr("No matching notes") })));
        }
        for n in &rows {
            list = list.child(self.row(n, cx));
        }
        let search = self
            .search
            .render_search("notes-search", "Search notes…", window)
            .on_click(cx.listener(|v, _, window, _| window.focus(&v.search.focus)))
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, _, cx| {
                if let InputEvent::Cancel = v.search.key(ev, cx) {
                    v.search.clear();
                }
                cx.stop_propagation();
                cx.notify();
            }));
        let left = div()
            .w(px(280.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(hrow().gap(px(6.)).child(search))
            .child(
                hrow()
                    .gap(px(6.))
                    .child(primary_button("note-new", tr("New note")).on_click(cx.listener(|v, _, window, cx| {
                        v.new_note(window);
                        cx.notify();
                    })))
                    .child(button("note-folder", tr("Open folder")).on_click(|_, _, _| notes::open_folder()))
                    .child(icon_button("note-refresh", "refresh", 13.).on_click(cx.listener(|v, _, _, cx| {
                        v.save();
                        v.reload();
                        cx.notify();
                    }))),
            )
            .child(list);

        let pinned = self.path.as_ref().is_some_and(|p| self.list.iter().any(|n| &n.path == p && n.pinned));
        let has_file = self.path.is_some();
        let status = if self.dirty {
            tr("Unsaved changes")
        } else if has_file {
            tr("Saved")
        } else {
            tr("New note")
        };
        let mut tools = hrow()
            .gap(px(6.))
            .child(div().flex_1().min_w_0().text_size(px(11.5)).text_color(rgb(if self.dirty { MUTED } else { FAINT })).child(v(status)))
            .child(button("note-save", tr("Save")).on_click(cx.listener(|v, _, _, cx| {
                v.dirty = true;
                v.save();
                cx.notify();
            })));
        if has_file {
            tools = tools.child(button("note-pin", if pinned { tr("Unpin") } else { tr("Pin") }).on_click(cx.listener(move |v, _, _, cx| {
                v.save();
                if let Some(p) = &v.path {
                    notes::set_pinned(p, !pinned);
                }
                v.reload();
                cx.notify();
            })));
            tools = if self.confirm_delete {
                tools
                    .child(
                        div()
                            .id("note-del-yes")
                            .px(px(12.))
                            .py(px(7.))
                            .rounded(px(8.))
                            .bg(rgb(REC))
                            .text_size(px(12.5))
                            .text_color(rgb(0xffffff))
                            .cursor_pointer()
                            .child(t("Move to the Recycle Bin"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(p) = v.path.take() {
                                    if notes::delete(&p) {
                                        v.buf.set_text("");
                                        v.dirty = false;
                                        v.reload();
                                        if let Some(n) = v.list.first().cloned() {
                                            v.open(&n);
                                        }
                                    } else {
                                        v.path = Some(p);
                                        v.error = Some(tr("Could not delete the note"));
                                    }
                                }
                                v.confirm_delete = false;
                                cx.notify();
                            })),
                    )
                    .child(button("note-del-no", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.confirm_delete = false;
                        cx.notify();
                    })))
            } else {
                tools.child(button("note-del", tr("Delete")).on_click(cx.listener(|v, _, _, cx| {
                    v.confirm_delete = true;
                    cx.notify();
                })))
            };
        }
        let right = div()
            .flex_1()
            .h_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(tools)
            .when_some(self.error.clone(), |d, e| d.child(div().text_size(px(12.)).text_color(rgb(REC)).child(v(e))))
            .child(self.editor_view(window, cx))
            .child(muted(tr("Ctrl+S saves (changes are also saved automatically). The first line is the title and the file name.")))
            .child(muted({
                let combo = kinora_shell_core::settings::get_str(notes::HOTKEY, notes::DEFAULT_HOTKEY);
                let combo = if combo.trim().is_empty() { tr("not set") } else { combo };
                kinora_shell_core::trf!("Quick note from anywhere: %ls (change it in Settings → Notes).", combo)
            }));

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
                    .child(div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Notes")))
                    .child(div().flex_1())
                    .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(v(self.folder.clone()))),
            )
            .child(hrow().flex_1().min_h_0().gap(px(16.)).child(left).child(right))
    }
}
