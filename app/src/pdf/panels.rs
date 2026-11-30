//! Right-hand panels: notes (all annotations by page, search / colour / tag filters, edit,
//! delete, pasted images, exports) and smart help (Claude: streaming answers, privacy preview,
//! save as note; the provider / model / key come from Settings › AI via `kinora-ai`).

use super::reader::*;
use super::view::{color_dot, hrow, rtl, small_btn, tool_icon};
use crate::rtl_text::{para_auto, t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_pdf::ai::Action;
use kinora_pdf::store::{Color, Filter, Kind};
use kinora_ai::Feature;
use kinora_pdf::text;
use kinora_shell_core::tr;

fn panel_shell(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(350.))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .bg(rgb(PANEL))
        .border_color(rgb(LINE))
        .when(rtl(), |d| d.border_r_1())
        .when(!rtl(), |d| d.border_l_1())
}

fn header(title: SharedString) -> Div {
    hrow().flex_none().gap(px(8.)).px(px(14.)).h(px(44.)).border_b_1().border_color(rgb(LINE)).child(div().flex_1().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(title))
}

fn muted(s: SharedString) -> Div {
    div().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(s)
}

impl PdfReader {
    pub(super) fn notes_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let _ = window;
        let query = text::fold(self.notes_query.read(cx).text());
        let filter = Filter { query, color: self.filter_color, tag: self.filter_tag.clone(), kind: None };
        let editing = self.editing.as_ref().map(|e| e.id);
        let flash = self.flash.map(|f| f.0);
        let (items, tags, total) = match &self.store {
            Some(s) => (s.list(&filter).into_iter().cloned().collect::<Vec<_>>(), s.tags(), s.data.items.len()),
            None => (vec![], vec![], 0),
        };
        let clips_dir = self.store.as_ref().map(|s| s.clips_dir());
        let mut cards: Vec<AnyElement> = Vec::new();
        let mut last_page = u32::MAX;
        for a in items.iter() {
            if a.page != last_page {
                last_page = a.page;
                cards.push(div().pt(px(10.)).pb(px(2.)).px(px(4.)).child(label(tf!("Page %d", a.page + 1))).into_any_element());
            }
            let id = a.id;
            let c = a.color.rgb();
            let is_edit = editing == Some(id);
            let kind_label = match (&a.ai, a.kind) {
                (Some(_), _) => t("Smart help"),
                (_, k) => t(k.label()),
            };
            let mut card = div()
                .id(("pdf-card", id as usize))
                .flex()
                .flex_col()
                .gap(px(6.))
                .p(px(10.))
                .rounded(px(9.))
                .bg(rgb(if flash == Some(id) { RAISE2 } else { RAISE }))
                .border_1()
                .border_color(rgb(if is_edit { ZOOM } else { LINE }))
                .cursor_pointer()
                .on_click(cx.listener(move |r, _, _, cx| r.jump_to_annot(id, cx)))
                .child(
                    hrow()
                        .gap(px(6.))
                        .child(div().flex_none().size(px(10.)).rounded_full().bg(rgb(c)))
                        .child(div().flex_1().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(kind_label))
                        .when(!is_edit, |d| {
                            d.child(tool_icon(("pdf-card-edit", id as usize), "style", false).on_press(cx.listener(move |r, _, window, cx| {
                                cx.stop_propagation();
                                r.begin_edit(id, window, cx);
                            })))
                        })
                        .child(tool_icon(("pdf-card-del", id as usize), "trash", false).on_press(cx.listener(move |r, _, _, cx| {
                            cx.stop_propagation();
                            r.delete_annot(id, cx);
                        }))),
                );
            if !a.text.trim().is_empty() {
                let quote: String = a.text.trim().chars().take(600).collect();
                card = card.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(FG))
                        .line_clamp(4)
                        .px(px(8.))
                        .py(px(2.))
                        .border_color(rgb(c))
                        .when(rtl() || text::dir_of(&quote) == text::Dir::Rtl, |d| d.border_r_2().text_right())
                        .when(!(rtl() || text::dir_of(&quote) == text::Dir::Rtl), |d| d.border_l_2())
                        .child(para_auto(quote)),
                );
            }
            if is_edit {
                card = card
                    .child(self.note_box.clone())
                    .child(self.tags_box.clone())
                    .child(
                        hrow()
                            .gap(px(6.))
                            .children(Color::ALL.iter().enumerate().map(|(k, col)| {
                                let col = *col;
                                color_dot(("pdf-edit-color", k), col, col == a.color).on_click(cx.listener(move |r, _, _, cx| {
                                    cx.stop_propagation();
                                    r.recolor(id, col, cx);
                                }))
                            }))
                            .child(div().flex_1())
                            .child(small_btn("pdf-paste-img", t("Paste image"), false).on_click(cx.listener(|r, _, _, cx| {
                                cx.stop_propagation();
                                r.paste_image(cx);
                            }))),
                    )
                    .child(
                        hrow()
                            .gap(px(6.))
                            .child(primary_button("pdf-edit-save", t("Save")).on_click(cx.listener(|r, _, _, cx| {
                                cx.stop_propagation();
                                r.commit_edit(cx);
                            })))
                            .child(button("pdf-edit-cancel", t("Cancel")).on_click(cx.listener(|r, _, _, cx| {
                                cx.stop_propagation();
                                r.editing = None;
                                cx.notify();
                            })))
                            .child(div().flex_1().text_size(px(10.5)).text_color(rgb(FAINT)).child(t("Ctrl+Enter saves"))),
                    );
            } else {
                if !a.note.trim().is_empty() {
                    let note: String = a.note.trim().to_owned();
                    let note_rtl = text::dir_of(&note) == text::Dir::Rtl;
                    card = card.child(div().text_size(px(12.5)).text_color(rgb(FG)).when(note_rtl, |d| d.text_right()).child(para_auto(note)));
                }
                if !a.tags.is_empty() {
                    card = card.child(hrow().flex_wrap().gap(px(4.)).children(a.tags.iter().map(|tg| div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(RAISE2)).text_size(px(11.)).text_color(rgb(MUTED)).child(v(format!("#{tg}"))))));
                }
            }
            if let Some(dir) = &clips_dir {
                for im in &a.images {
                    if kinora_pdf::store::is_safe_name(im) {
                        card = card.child(img(dir.join(im)).w_full().max_h(px(220.)).object_fit(ObjectFit::Contain).rounded(px(6.)));
                    }
                }
            }
            if a.kind == Kind::PageNote && a.note.trim().is_empty() && !is_edit {
                card = card.child(muted(t("Empty page note")));
            }
            cards.push(card.into_any_element());
        }
        let filters = hrow()
            .flex_wrap()
            .gap(px(5.))
            .child(small_btn("pdf-f-all", t("All"), self.filter_color.is_none() && self.filter_tag.is_none()).on_click(cx.listener(|r, _, _, cx| {
                r.filter_color = None;
                r.filter_tag = None;
                cx.notify();
            })))
            .children(Color::ALL.iter().enumerate().map(|(k, c)| {
                let c = *c;
                let on = self.filter_color == Some(c);
                color_dot(("pdf-f-color", k), c, on).on_click(cx.listener(move |r, _, _, cx| {
                    r.filter_color = if r.filter_color == Some(c) { None } else { Some(c) };
                    cx.notify();
                }))
            }))
            .children(tags.into_iter().take(24).enumerate().map(|(k, tg)| {
                let on = self.filter_tag.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&tg));
                let tg2 = tg.clone();
                small_btn(("pdf-f-tag", k), v(format!("#{tg}")), on).on_click(cx.listener(move |r, _, _, cx| {
                    r.filter_tag = if r.filter_tag.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(&tg2)) { None } else { Some(tg2.clone()) };
                    cx.notify();
                }))
            }));
        let export = hrow()
            .gap(px(4.))
            .flex_wrap()
            .child(muted(t("Export:")))
            .child(small_btn("pdf-ex-md", t("Markdown"), false).on_click(cx.listener(|r, _, _, cx| r.export("md", cx))))
            .child(small_btn("pdf-ex-html", t("HTML"), false).on_click(cx.listener(|r, _, _, cx| r.export("html", cx))))
            .child(small_btn("pdf-ex-pdf", t("Annotated PDF copy"), false).on_click(cx.listener(|r, _, _, cx| r.export("pdf", cx))));
        let empty_msg = if self.store.is_none() {
            Some(t("Reading the document…"))
        } else if total == 0 {
            Some(t("No notes yet. Select text, then press H to highlight or N to add a note. Alt+drag clips a region as an image."))
        } else if cards.is_empty() {
            Some(t("Nothing matches the filter."))
        } else {
            None
        };
        panel_shell("pdf-notes-panel")
            .child(
                header(tf!("Notes (%d)", total))
                    .child(small_btn("pdf-page-note", t("Page note"), false).on_click(cx.listener(|r, _, window, cx| r.add_page_note(window, cx))))
                    .child(tool_icon("pdf-notes-close", "x", false).on_press(cx.listener(|r, _, _, cx| {
                        r.right = None;
                        cx.notify();
                    }))),
            )
            .child(div().flex_none().flex().flex_col().gap(px(8.)).p(px(10.)).border_b_1().border_color(rgb(LINE)).child(self.notes_query.clone()).child(filters).child(export))
            .child(
                div()
                    .id("pdf-notes-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.notes_scroll)
                    .p(px(10.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .when_some(empty_msg, |d, m| d.child(div().pt(px(20.)).text_size(px(12.5)).text_color(rgb(MUTED)).text_center().child(crate::rtl_text::para(m.to_string()))))
                    .children(cards),
            )
            .into_any_element()
    }

    pub(super) fn ai_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let _ = window;
        let missing = kinora_ai::missing(Feature::Pdf);
        let cfg = kinora_ai::config(Feature::Pdf);
        let provider_name = tr(cfg.provider.name());
        let model_label = format!("{provider_name} · {}", cfg.model);
        let mut body = div().flex().flex_col().gap(px(10.)).p(px(12.));
        if let Some(why) = missing {
            body = body
                .child(div().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(Self::no_key_text().to_string())))
                .child(muted(v(format!("{model_label} — {}", tr(why)))))
                .child(
                    hrow()
                        .gap(px(6.))
                        .child(primary_button("pdf-ai-setup", t("Set up AI…")).on_click(|_, _, _| kinora_shell_core::services::open_tool("ai")))
                        .child(button("pdf-ai-settings", t("AI settings")).on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_ai::PAGE))),
                )
                .child(muted(t("Your key never leaves this PC except in requests to the provider you chose.")));
        } else {
            match &self.ai {
                None => {
                    body = body
                        .child(muted(t("Select text in the document to define, explain, translate or summarize it, or ask about the whole document.")))
                        .child(
                            hrow()
                                .flex_wrap()
                                .gap(px(6.))
                                .child(button("pdf-ai-doc", t("Ask about the document")).on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::AskDocument, window, cx))))
                                .child(button("pdf-ai-chapter", t("Summarize this chapter")).on_click(cx.listener(|r, _, window, cx| r.ai_action(Action::SummarizeChapter, window, cx)))),
                        );
                }
                Some(p) => {
                    let action = p.action;
                    body = body.child(hrow().gap(px(8.)).child(icon("sparkle", 14., ZOOM)).child(div().flex_1().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(t(action.label()))));
                    if !p.scope.is_empty() {
                        body = body.child(muted(v(p.scope.clone())));
                    }
                    if !p.selection.trim().is_empty() {
                        let s: String = p.selection.trim().chars().take(500).collect();
                        let srtl = text::dir_of(&s) == text::Dir::Rtl;
                        body = body.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(MUTED))
                                .line_clamp(4)
                                .px(px(8.))
                                .border_color(rgb(ZOOM))
                                .when(srtl, |d| d.border_r_2().text_right())
                                .when(!srtl, |d| d.border_l_2())
                                .child(para_auto(s)),
                        );
                    }
                    if matches!(action, Action::AskSelection | Action::AskDocument) {
                        body = body.child(hrow().gap(px(6.)).child(div().flex_1().child(self.question.clone())).child(primary_button("pdf-ask-go", t("Ask")).on_click(cx.listener(|r, _, _, cx| r.ask_submit(cx)))));
                    }
                    if let Some(req) = &p.consent {
                        let preview: String = req.preview().chars().take(3000).collect();
                        let chars = req.sent_chars();
                        body = body.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .p(px(10.))
                                .rounded(px(9.))
                                .bg(rgb(BG))
                                .border_1()
                                .border_color(rgb(ZOOM))
                                .child(div().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(kinora_shell_core::trf!("Before the first request for this document: this text will be sent to %s to answer. Later requests from this document are sent without asking.", provider_name))))
                                .child(muted(tf!("%d characters from the document · %s", chars, model_label)))
                                .child(div().id("pdf-consent-preview").max_h(px(220.)).overflow_y_scroll().text_size(px(11.5)).text_color(rgb(MUTED)).child(para_auto(preview)))
                                .child(
                                    hrow()
                                        .gap(px(6.))
                                        .child(primary_button("pdf-consent-yes", t("Send")).on_click(cx.listener(|r, _, _, cx| r.consent_yes(cx))))
                                        .child(button("pdf-consent-no", t("Cancel")).on_click(cx.listener(|r, _, _, cx| {
                                            if let Some(a) = &mut r.ai {
                                                a.consent = None;
                                            }
                                            cx.notify();
                                        }))),
                                ),
                        );
                    }
                    if let Some(job) = &p.job {
                        let st = job.snapshot();
                        let running = !st.done;
                        let answer = st.text.clone();
                        let artl = text::dir_of(&answer) == text::Dir::Rtl;
                        if answer.is_empty() && running {
                            body = body.child(muted(t("Thinking…")));
                        }
                        if !answer.is_empty() {
                            body = body.child(div().text_size(px(13.)).text_color(rgb(FG)).when(artl, |d| d.text_right()).child(para_auto(answer.clone())));
                        }
                        if let Some((msg, detail)) = &st.error {
                            body = body.child(
                                div()
                                    .p(px(8.))
                                    .rounded(px(8.))
                                    .bg(rgb(0x3a1d22))
                                    .text_size(px(12.))
                                    .text_color(rgb(0xffb4b4))
                                    .child(crate::rtl_text::para(if detail.is_empty() { tr(msg) } else { format!("{} ({detail})", tr(msg)) })),
                            );
                        }
                        let saved = p.saved;
                        body = body.child(
                            hrow()
                                .gap(px(6.))
                                .flex_wrap()
                                .when(running, |d| d.child(button("pdf-ai-stop", t("Stop")).on_click(cx.listener(|r, _, _, cx| r.ai_stop(cx)))))
                                .when(!running && !answer.is_empty(), |d| {
                                    d.child(primary_button("pdf-ai-save", if saved { t("Saved") } else { t("Save as note") }).when(saved, |d| d.opacity(0.6)).on_click(cx.listener(move |r, _, _, cx| {
                                        if !saved {
                                            r.ai_save_note(cx)
                                        }
                                    })))
                                    .child(button("pdf-ai-copy", t("Copy")).on_click(cx.listener(move |r, _, _, cx| {
                                        cx.write_to_clipboard(ClipboardItem::new_string(answer.clone()));
                                        r.show_toast(tr("Copied"), cx);
                                    })))
                                })
                                .when(!running, |d| d.child(button("pdf-ai-retry", t("Try again")).on_click(cx.listener(|r, _, _, cx| r.ai_go(cx))))),
                        );
                        body = body.child(muted(v(format!("{} · {}", model_label, tr("answers can be wrong; check important facts")))));
                    }
                }
            }
        }
        panel_shell("pdf-ai-panel")
            .child(
                header(t("Smart help")).child(tool_icon("pdf-ai-close", "x", false).on_press(cx.listener(|r, _, _, cx| {
                    if let Some(j) = r.ai.as_ref().and_then(|a| a.job.clone()) {
                        if !j.snapshot().done {
                            j.cancel();
                        }
                    }
                    r.right = None;
                    cx.notify();
                }))),
            )
            .child(div().id("pdf-ai-body").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.ai_scroll).child(body))
            .into_any_element()
    }
}
