//! Hub page "AI": choose the provider (Claude, OpenAI, Gemini, OpenRouter, Groq, Mistral,
//! DeepSeek, xAI, local Ollama, any OpenAI-compatible server), save its API key in Windows
//! Credential Manager, test the connection, pick a model from the provider's list (or type any
//! id). Language, answer length, temperature and per-feature overrides are on the Settings › AI
//! page. Logic: `kinora-ai`.

use super::{Group, ToolInfo};
use crate::pdf::input::{BoxEvent, TextBox};
use crate::rtl_text::{para, t, tf, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_ai::{cred, Feature, Provider};
use kinora_shell_core::{i18n, settings, tr};

pub const INFO: ToolInfo = ToolInfo { id: "ai", title: "AI", icon: "sparkle", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| AiTool::new(window, cx)).into()
}

enum Test {
    Running,
    Ok(usize),
    Failed(String),
}

pub struct AiTool {
    provider: Provider,
    key_box: Entity<TextBox>,
    model_box: Entity<TextBox>,
    url_box: Entity<TextBox>,
    key_mask: Option<String>,
    status: Option<String>,
    test: Option<(Provider, Test)>,
    models: Vec<(Provider, Vec<String>)>,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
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

fn muted(s: SharedString) -> Div {
    div().text_size(px(12.)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(s)
}

impl AiTool {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        kinora_ai::migrate();
        let key_box = cx.new(|cx| TextBox::new("Paste the API key", false, true, window, cx));
        let model_box = cx.new(|cx| TextBox::new("Model id", false, false, window, cx));
        let url_box = cx.new(|cx| TextBox::new("Server address", false, false, window, cx));
        let subs = vec![
            cx.subscribe(&key_box, |v: &mut AiTool, _, ev: &BoxEvent, cx| {
                if *ev == BoxEvent::Submit {
                    v.save_key(cx);
                }
            }),
            cx.subscribe(&model_box, |v: &mut AiTool, _, ev: &BoxEvent, cx| {
                if matches!(ev, BoxEvent::Submit | BoxEvent::Blur) {
                    v.save_model(cx);
                }
            }),
            cx.subscribe(&url_box, |v: &mut AiTool, _, ev: &BoxEvent, cx| {
                if matches!(ev, BoxEvent::Submit | BoxEvent::Blur) {
                    v.save_url(cx);
                }
            }),
        ];
        let mut tool = AiTool { provider: kinora_ai::default_provider(), key_box, model_box, url_box, key_mask: None, status: None, test: None, models: vec![], scroll: ScrollHandle::new(), _subs: subs };
        tool.load(cx);
        tool
    }

    /// Fill the boxes for the current provider.
    fn load(&mut self, cx: &mut Context<Self>) {
        let p = self.provider;
        self.key_mask = cred::key(p).map(|k| cred::mask(&k));
        let model = kinora_ai::model_of(p);
        let url = kinora_ai::base_url_of(p);
        self.model_box.update(cx, |b, cx| b.set_text(model, cx));
        self.url_box.update(cx, |b, cx| b.set_text(url, cx));
        self.key_box.update(cx, |b, cx| b.set_text("", cx));
        cx.notify();
    }

    fn choose(&mut self, p: Provider, cx: &mut Context<Self>) {
        settings::set_int(kinora_ai::keys::PROVIDER, p.index() as i32);
        self.provider = p;
        self.status = None;
        self.load(cx);
    }

    fn save_key(&mut self, cx: &mut Context<Self>) {
        let k = self.key_box.read(cx).text().to_owned();
        self.status = Some(match cred::set_key(self.provider, &k) {
            Ok(()) => {
                self.key_box.update(cx, |b, cx| b.set_text("", cx));
                self.key_mask = cred::key(self.provider).map(|k| cred::mask(&k));
                self.test_connection(cx);
                tr("API key saved in Windows Credential Manager")
            }
            Err(e) => tr(&e),
        });
        cx.notify();
    }

    fn remove_key(&mut self, cx: &mut Context<Self>) {
        self.status = Some(match cred::forget_key(self.provider) {
            Ok(()) => tr("The API key was removed."),
            Err(e) => e,
        });
        self.key_mask = None;
        cx.notify();
    }

    fn save_model(&mut self, cx: &mut Context<Self>) {
        let m = self.model_box.read(cx).text().trim().to_owned();
        if !m.is_empty() && m != kinora_ai::model_of(self.provider) {
            kinora_ai::set_model(self.provider, &m);
            cx.notify();
        }
    }

    fn set_model(&mut self, m: &str, cx: &mut Context<Self>) {
        kinora_ai::set_model(self.provider, m);
        let m = m.to_owned();
        self.model_box.update(cx, |b, cx| b.set_text(m, cx));
        cx.notify();
    }

    fn save_url(&mut self, cx: &mut Context<Self>) {
        if !self.provider.custom_base() {
            return;
        }
        let u = self.url_box.read(cx).text().trim().to_owned();
        settings::set_str(&kinora_ai::keys::url(self.provider), &u);
        cx.notify();
    }

    /// List the provider's models (doubles as the connection test).
    fn test_connection(&mut self, cx: &mut Context<Self>) {
        self.save_url(cx);
        let p = self.provider;
        self.test = Some((p, Test::Running));
        let (tx, rx) = futures::channel::oneshot::channel();
        let _ = std::thread::Builder::new().name("kinora-ai-test".into()).spawn(move || {
            let _ = tx.send(kinora_ai::fetch_models(p));
        });
        cx.spawn(async move |this, cx| {
            let r = rx.await.unwrap_or_else(|_| Err(("Could not start the request.".into(), String::new())));
            let _ = this.update(cx, |v: &mut AiTool, cx| {
                match r {
                    Ok(list) => {
                        v.test = Some((p, Test::Ok(list.len())));
                        v.models.retain(|(q, _)| *q != p);
                        v.models.push((p, list));
                    }
                    Err((msg, detail)) => {
                        let text = if detail.is_empty() { tr(&msg) } else { format!("{} ({detail})", tr(&msg)) };
                        v.test = Some((p, Test::Failed(text)));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

impl Render for AiTool {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.provider;
        let current_model = kinora_ai::model_of(p);
        let providers = div().flex().flex_wrap().gap(px(6.)).when(rtl(), |d| d.flex_row_reverse()).children(Provider::ALL.iter().map(|q| {
            let q = *q;
            let ready = !q.needs_key() || cred::has_key(q);
            chip(SharedString::from(format!("ai-p-{}", q.id())), v(format!("{}{}", tr(q.name()), if ready && q.needs_key() { " ✓" } else { "" })), q == p).on_click(cx.listener(move |v: &mut AiTool, _, _, cx| v.choose(q, cx)))
        }));

        // Key.
        let mut conn = section(tf!("Connect %s", tr(p.name())));
        if p.custom_base() {
            let hint = if p == Provider::Ollama { t("Ollama runs models on this PC; no key needed. Install it from ollama.com, then e.g. `ollama pull llama3.2`.") } else { t("Any server that speaks the OpenAI Chat Completions API: LM Studio, llama.cpp, vLLM, LocalAI, Azure-style gateways…") };
            conn = conn.child(muted(hint)).child(label_row("ai-url", tr(if p == Provider::Ollama { "Ollama address" } else { "Server address" }), "", div().w(px(320.)).child(self.url_box.clone())));
        }
        if p.takes_key() {
            let state = match &self.key_mask {
                Some(m) => tf!("Key saved: %s", m),
                None if p.needs_key() => t("No key yet."),
                None => t("No key (only needed if your server asks for one)."),
            };
            conn = conn
                .child(div().text_size(px(12.5)).text_color(rgb(if self.key_mask.is_some() { OK } else { FG })).when(rtl(), |d| d.text_right()).child(state))
                .child(hrow().gap(px(8.)).child(div().flex_1().child(self.key_box.clone())).child(primary_button("ai-key-save", t("Save key")).on_click(cx.listener(|v, _, _, cx| v.save_key(cx)))))
                .child(
                    hrow()
                        .gap(px(6.))
                        .when(self.key_mask.is_some(), |d| d.child(button("ai-key-remove", t("Remove key")).on_click(cx.listener(|v, _, _, cx| v.remove_key(cx)))))
                        .when(!p.key_url().is_empty(), |d| {
                            let url = p.key_url();
                            d.child(button("ai-key-get", t("Get a key")).on_click(move |_, _, cx| cx.open_url(url)))
                        }),
                );
        } else if !p.key_url().is_empty() {
            let url = p.key_url();
            conn = conn.child(hrow().child(button("ai-get-ollama", t("Download Ollama")).on_click(move |_, _, cx| cx.open_url(url))));
        }
        let test_line: Option<(SharedString, u32)> = match &self.test {
            Some((q, Test::Running)) if *q == p => Some((t("Testing…"), MUTED)),
            Some((q, Test::Ok(n))) if *q == p => Some((tf!("Connected — %d models available", *n), OK)),
            Some((q, Test::Failed(e))) if *q == p => Some((v(e.clone()), 0xff8080)),
            _ => None,
        };
        conn = conn.child(
            hrow()
                .gap(px(10.))
                .child(button("ai-test", t("Test connection")).on_click(cx.listener(|v, _, _, cx| v.test_connection(cx))))
                .when_some(test_line, |d, (s, c)| d.child(div().flex_1().text_size(px(12.)).text_color(rgb(c)).when(rtl(), |d| d.text_right()).child(s))),
        );

        // Model.
        let fetched = self.models.iter().find(|(q, _)| *q == p).map(|(_, l)| l.clone());
        let list: Vec<String> = fetched.clone().unwrap_or_else(|| p.default_models().iter().map(|s| s.to_string()).collect());
        let many = list.len() > 60;
        let shown: Vec<String> = if many { list.iter().filter(|m| m.contains(current_model.as_str()) || p.default_models().contains(&m.as_str())).cloned().chain(list.iter().take(40).cloned()).collect() } else { list.clone() };
        let mut seen = std::collections::HashSet::new();
        let chips = div().flex().flex_wrap().gap(px(6.)).when(rtl(), |d| d.flex_row_reverse()).children(shown.into_iter().filter(|m| seen.insert(m.clone())).enumerate().map(|(i, m)| {
            let selected = m == current_model;
            let m2 = m.clone();
            chip(("ai-model", i), v(m), selected).on_click(cx.listener(move |v: &mut AiTool, _, _, cx| v.set_model(&m2, cx)))
        }));
        let model = section(t("Model"))
            .child(muted(if fetched.is_some() { if many { tf!("%d models; type any id below. A few are shown:", list.len()) } else { t("Models offered by this provider:") } } else { t("Suggested models (Test connection lists all of yours):") }))
            .child(chips)
            .child(label_row("ai-model-id", tr("Model id"), tr("Any model id of this provider. Enter saves."), div().w(px(320.)).child(self.model_box.clone())));

        // Where it is used.
        let uses = section(t("Used by")).children(Feature::ALL.iter().map(|f| {
            let ok = kinora_ai::configured(*f);
            hrow()
                .gap(px(10.))
                .child(div().w(px(200.)).flex_none().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(t(f.name())))
                .child(div().flex_1().text_size(px(12.)).text_color(rgb(if ok { MUTED } else { 0xff8080 })).when(rtl(), |d| d.text_right()).child(v(if ok { kinora_ai::label(*f) } else { kinora_ai::missing(*f).map(tr).unwrap_or_default() })))
        }))
        .child(hrow().child(button("ai-more", t("Language, answer length and per-feature choices…")).on_click(|_, _, _| kinora_shell_core::services::open_settings(kinora_ai::PAGE))));

        div()
            .id("ai-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(24.))
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).when(rtl(), |d| d.text_right()).child(t("AI")))
            .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).when(rtl(), |d| d.text_right()).child(para(tr("Choose which AI answers in Kinora (PDF reader smart help, screenshot translation). Keys stay in Windows Credential Manager; text is sent only when you ask."))))
            .when_some(self.status.clone(), |d, s| d.child(div().px(px(12.)).py(px(8.)).rounded(px(8.)).bg(rgb(RAISE)).text_size(px(12.5)).text_color(rgb(FG)).child(v(s))))
            .child(section(t("Provider")).child(providers))
            .child(conn)
            .child(model)
            .child(uses)
    }
}
