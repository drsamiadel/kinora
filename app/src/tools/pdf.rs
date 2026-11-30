//! Hub page of the smart PDF reader: one big "Open PDF…" button inside a drop zone (the whole
//! page also accepts dropped files), the recent documents with their last page, and a short
//! smart-help section pointing to the AI settings (provider / model / keys live in `kinora-ai`
//! and the AI hub page). Documents open in their own reader window (`crate::pdf`).

use super::{Group, ToolInfo};
use crate::rtl_text::{para, t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_ai::Feature;
use kinora_pdf::recent;
use kinora_shell_core::{i18n, tr};
use std::time::Instant;

pub const INFO: ToolInfo = ToolInfo { id: "pdf", title: "PDF reader", icon: "pdf", group: Group::Productivity };

pub fn view(_window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|_| PdfTool { recents: vec![], loaded: None, status: None, scroll: ScrollHandle::new() }).into()
}

pub struct PdfTool {
    recents: Vec<recent::Recent>,
    loaded: Option<Instant>,
    status: Option<String>,
    scroll: ScrollHandle,
}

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

fn section(title: SharedString) -> Div {
    panel_card().gap(px(10.)).child(crate::anchor::mark(div(), &title).w_full().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(title))
}

impl PdfTool {
    fn refresh(&mut self) {
        if self.loaded.is_none_or(|t| t.elapsed().as_secs_f32() > 1.5) {
            self.recents = recent::list();
            self.loaded = Some(Instant::now());
        }
    }

    fn dropped(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.status = if crate::pdf::open_dropped(paths, cx) { None } else { Some(tr("Only PDF files can be opened here.")) };
        self.loaded = None;
        cx.notify();
    }
}

impl Render for PdfTool {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh();
        let open_btn = div()
            .id("pdf-open")
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(28.))
            .h(px(48.))
            .rounded(px(12.))
            .bg(rgb(ZOOM))
            .text_color(rgb(0xffffff))
            .text_size(px(15.))
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
            .when(rtl(), |d| d.flex_row_reverse())
            .child(icon("folder", 18., 0xffffff))
            .child(t("Open PDF…"))
            .on_click(cx.listener(|v: &mut PdfTool, _, _, cx| {
                v.status = None;
                crate::pdf::pick_and_open(cx);
            }));
        let drop_zone = div()
            .id("pdf-drop")
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(14.))
            .min_h(px(220.))
            .p(px(24.))
            .rounded(px(14.))
            .border_2()
            .border_dashed()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(rgb(ZOOM)).bg(rgb(RAISE)))
            .on_drop(cx.listener(|v: &mut PdfTool, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                v.dropped(paths, cx)
            }))
            .child(icon("pdf", 44., MUTED))
            .child(open_btn)
            .child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(t("or drop PDF files here")))
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).child(t("Tip: in Explorer, right-click a PDF › Open with › Kinora")));

        let rows: Vec<AnyElement> = self
            .recents
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let path = r.path.clone();
                let path2 = r.path.clone();
                let exists = std::path::Path::new(&r.path).exists();
                hrow()
                    .id(("pdf-recent", i))
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(8.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISE)))
                    .when(!exists, |d| d.opacity(0.5))
                    .on_click(cx.listener(move |v: &mut PdfTool, _, _, cx| {
                        if std::path::Path::new(&path).exists() {
                            crate::pdf::open_reader(&path, cx);
                            v.status = None;
                        } else {
                            v.status = Some(kinora_shell_core::trf!("File not found: %s", path));
                        }
                        v.loaded = None;
                        cx.notify();
                    }))
                    .child(icon("pdf", 18., MUTED))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .when(rtl(), |d| d.items_end())
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().child(v(r.name.clone())))
                            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).whitespace_nowrap().overflow_hidden().child(v(r.path.clone()))),
                    )
                    .when(r.pages > 0, |d| d.child(div().flex_none().text_size(px(11.5)).text_color(rgb(MUTED)).child(tf!("Page %d of %d", r.page + 1, r.pages))))
                    .child(icon_button(("pdf-recent-x", i), "x", 12.).on_click(cx.listener(move |v: &mut PdfTool, _, _, cx| {
                        cx.stop_propagation();
                        recent::remove(&path2);
                        v.loaded = None;
                        cx.notify();
                    })))
                    .into_any_element()
            })
            .collect();
        let no_recents = rows.is_empty();

        let ready = kinora_ai::configured(Feature::Pdf);
        let ai_state = if ready { tf!("Using %s", kinora_ai::label(Feature::Pdf)) } else { t("Not set up yet: smart help is off, everything else works.") };
        let ai_section = section(t("Smart help"))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(tr("Define words, explain, translate (Arabic ⇄ English) and summarize selections, or ask questions about the whole document — with the AI provider you choose: Claude, ChatGPT, Gemini, OpenRouter, Groq, Mistral, DeepSeek, Grok, a local Ollama model or any OpenAI-compatible server."))))
            .child(div().text_size(px(12.5)).text_color(rgb(if ready { OK } else { FG })).when(rtl(), |d| d.text_right()).child(ai_state))
            .child(
                hrow()
                    .gap(px(6.))
                    .child(primary_button("pdf-ai-setup", if ready { t("Change provider or model…") } else { t("Set up AI…") }).on_click(|_, _, _| kinora_shell_core::services::open_tool("ai")))
                    .child(button("pdf-settings", t("Reader settings")).on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_pdf::PAGE))),
            )
            .child(div().text_size(px(11.5)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(para(tr("Before the first request for a document, Kinora shows exactly which text will be sent and asks once."))));

        let keys = [
            ("Drag", "Select text (double-click: word, triple-click: line, Shift+click: extend)"),
            ("Ctrl+C", "Copy the selection"),
            ("Ctrl+F / F3", "Search / next match"),
            ("Ctrl + / Ctrl - / Ctrl+0", "Zoom in / out / 100 %"),
            ("PgUp / PgDn, Home / End", "Move through the document"),
            ("H / U", "Highlight / underline the selection"),
            ("N", "Add a note"),
            ("Alt+drag", "Clip a region as an image"),
            ("Esc", "Close menus, clear the selection"),
        ];
        let shortcuts = section(t("Keyboard and mouse")).children(keys.iter().map(|(k, d)| {
            hrow().gap(px(12.)).child(div().w(px(190.)).flex_none().text_size(px(12.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(t(k))).child(div().flex_1().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(t(d)))
        }));

        div()
            .id("pdf-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(16.))
            // Files dropped anywhere on the page open too.
            .on_drop(cx.listener(|v: &mut PdfTool, paths: &ExternalPaths, _, cx| v.dropped(paths, cx)))
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(t("PDF reader")))
            .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(tr("Read Arabic and English PDFs, search, highlight, take notes and clip images. Notes are kept next to Kinora's data; your PDF files are never changed."))))
            .when_some(self.status.clone(), |d, s| d.child(div().px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).text_size(px(12.5)).text_color(rgb(FG)).child(v(s))))
            .child(drop_zone)
            .child(
                section(t("Recent documents"))
                    .when(no_recents, |d| d.child(div().text_size(px(12.)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(t("Documents you open appear here."))))
                    .children(rows),
            )
            .child(ai_section)
            .child(shortcuts)
    }
}
