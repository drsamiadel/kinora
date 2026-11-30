//! # kinora-ai
//!
//! Kinora's AI layer: the user picks the provider and model; features (PDF reader smart help,
//! screenshot translation) call [`start`] with a [`Feature`] and a [`Prompt`].
//!
//! | Module | What |
//! |---|---|
//! | [`provider`] | Anthropic, OpenAI, Gemini, OpenRouter, Groq, Mistral, DeepSeek, xAI, Ollama, custom OpenAI-compatible: formats, endpoints, default models |
//! | [`wire`] | request building and stream parsing for the four wire formats (Anthropic Messages, OpenAI Chat Completions, Gemini `streamGenerateContent`, Ollama `/api/chat`), model-list parsing |
//! | [`cred`] | keys per provider in Windows Credential Manager (`Kinora/AI/<provider>`) |
//!
//! Settings (`shell.json`, never keys) — page "AI", registered by [`register_settings`]:
//! `ai.provider` (index into [`Provider::ALL`]), `ai.model.<id>`, `ai.url.<id>` (Ollama / custom),
//! `ai.temperatureOn` + `ai.temperature`, `ai.language` (0 auto, 1 Arabic, 2 English),
//! `ai.maxTokens`, per feature `ai.<feature>.provider` (0 = default, else index + 1) and
//! `ai.<feature>.model` (empty = that provider's model).

pub mod cli;
pub mod cred;
pub mod provider;
pub mod tools;
pub mod wire;

pub use provider::{Format, Provider};
pub use wire::{Config, Effort, Event, Prompt};

use kinora_shell_core::settings::{self, button, choice, header, live_note, note, slider, text, toggle};
use parking_lot::Mutex;
use std::io::{BufRead, BufReader};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Settings keys.
pub mod keys {
    pub const PROVIDER: &str = "ai.provider";
    pub const TEMPERATURE_ON: &str = "ai.temperatureOn";
    pub const TEMPERATURE: &str = "ai.temperature";
    pub const LANGUAGE: &str = "ai.language";
    pub const MAX_TOKENS: &str = "ai.maxTokens";
    pub fn model(p: crate::Provider) -> String {
        format!("ai.model.{}", p.id())
    }
    pub fn url(p: crate::Provider) -> String {
        format!("ai.url.{}", p.id())
    }
}

/// Settings page title (also its id for `services::open_settings`).
pub const PAGE: &str = "AI";

/// A feature that uses AI (may override the provider / model).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feature {
    Pdf,
    Screenshot,
    /// The voice / text assistant (`kinora-assistant`, tool calling).
    Assistant,
}

impl Feature {
    pub const ALL: [Feature; 3] = [Feature::Pdf, Feature::Screenshot, Feature::Assistant];
    pub fn id(self) -> &'static str {
        match self {
            Feature::Pdf => "pdf",
            Feature::Screenshot => "shot",
            Feature::Assistant => "assistant",
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Feature::Pdf => "PDF reader",
            Feature::Screenshot => "Screenshot translation",
            Feature::Assistant => "Assistant",
        }
    }
    pub fn provider_key(self) -> String {
        format!("ai.{}.provider", self.id())
    }
    pub fn model_key(self) -> String {
        format!("ai.{}.model", self.id())
    }
}

/// The default provider.
pub fn default_provider() -> Provider {
    Provider::from_index(settings::get_int(keys::PROVIDER, 0))
}

/// Provider used by `feature` (its override, else the default).
pub fn provider_for(feature: Feature) -> Provider {
    match settings::get_int(&feature.provider_key(), 0) {
        n if n >= 1 => Provider::from_index(n - 1),
        _ => default_provider(),
    }
}

/// The model chosen for a provider.
pub fn model_of(p: Provider) -> String {
    let m = settings::get_str(&keys::model(p), p.default_model());
    if m.trim().is_empty() {
        p.default_model().to_owned()
    } else {
        m.trim().to_owned()
    }
}

pub fn set_model(p: Provider, model: &str) {
    settings::set_str(&keys::model(p), model.trim());
}

/// Base URL of a provider (user value for Ollama / custom servers).
pub fn base_url_of(p: Provider) -> String {
    if p.custom_base() {
        let u = settings::get_str(&keys::url(p), p.default_base());
        let u = u.trim();
        if !u.is_empty() {
            return wire::trim_base(u);
        }
    }
    p.default_base().to_owned()
}

/// Resolved configuration for `feature`.
pub fn config(feature: Feature) -> Config {
    let provider = provider_for(feature);
    let over = settings::get_str(&feature.model_key(), "");
    let has_override = settings::get_int(&feature.provider_key(), 0) >= 1;
    let model = if has_override && !over.trim().is_empty() { over.trim().to_owned() } else { model_of(provider) };
    let temperature = settings::get_bool(keys::TEMPERATURE_ON, false).then(|| settings::get_num(keys::TEMPERATURE, 0.3).clamp(0.0, 2.0) as f32);
    let max_tokens = settings::get_num(keys::MAX_TOKENS, 4000.0).clamp(256.0, 64000.0) as u32;
    Config { provider, model, base_url: base_url_of(provider), temperature, max_tokens }
}

/// What is missing before `feature` can be used (English, translated by the caller).
pub fn missing(feature: Feature) -> Option<&'static str> {
    let c = config(feature);
    if let Some(t) = cli::Cli::of(c.provider) {
        return cli::missing(t);
    }
    if c.provider == Provider::Custom && c.base_url.is_empty() {
        return Some("Enter the server address of your OpenAI-compatible provider in Settings › AI.");
    }
    if c.model.is_empty() {
        return Some("Choose a model in Settings › AI.");
    }
    if c.provider.needs_key() && !cred::has_key(c.provider) {
        return Some("Add an API key for the chosen AI provider in Settings › AI.");
    }
    None
}

/// `feature` can send requests (key present or not needed).
pub fn configured(feature: Feature) -> bool {
    missing(feature).is_none()
}

/// English name of the answer language for "Reply in …".
pub fn answer_language() -> &'static str {
    match settings::get_int(keys::LANGUAGE, 0) {
        1 => "Arabic",
        2 => "English",
        _ => match kinora_shell_core::i18n::code() {
            "ar" => "Arabic",
            "tr" => "Turkish",
            _ => "English",
        },
    }
}

/// "Provider · model" label for `feature`.
pub fn label(feature: Feature) -> String {
    let c = config(feature);
    format!("{} · {}", kinora_shell_core::tr(c.provider.name()), c.model)
}

// ================================================================================================
// Running requests
// ================================================================================================

/// Live state of one streamed answer.
#[derive(Clone, Debug, Default)]
pub struct JobState {
    pub text: String,
    pub done: bool,
    /// English error text (translated by the view) plus an optional detail.
    pub error: Option<(String, String)>,
    pub model: String,
    pub provider: String,
}

/// A running (or finished) request.
#[derive(Clone)]
pub struct Job {
    pub state: Arc<Mutex<JobState>>,
    cancel: Arc<AtomicBool>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
    pub fn snapshot(&self) -> JobState {
        self.state.lock().clone()
    }
    fn failed(provider: &str, model: &str, msg: &str) -> Job {
        let st = JobState { done: true, error: Some((msg.to_owned(), String::new())), model: model.to_owned(), provider: provider.to_owned(), ..Default::default() };
        Job { state: Arc::new(Mutex::new(st)), cancel: Arc::new(AtomicBool::new(false)) }
    }
}

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(600)))
        .http_status_as_error(false)
        .user_agent(concat!("Kinora/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
});

type Resp = ureq::http::Response<ureq::Body>;

fn send(req: &wire::HttpRequest) -> Result<Resp, ureq::Error> {
    if req.method == "GET" {
        let mut r = AGENT.get(&req.url);
        for (k, v) in &req.headers {
            r = r.header(k.as_str(), v.as_str());
        }
        r.call()
    } else {
        let mut r = AGENT.post(&req.url);
        for (k, v) in &req.headers {
            r = r.header(k.as_str(), v.as_str());
        }
        r.send(req.body.as_ref().map(|b| b.to_string()).unwrap_or_default())
    }
}

fn unreachable_msg(p: Provider) -> &'static str {
    match p {
        Provider::Ollama => "Could not reach Ollama. Is it installed and running?",
        Provider::Custom => "Could not reach the server. Check its address in Settings › AI.",
        _ => "Could not reach the AI provider. Check your internet connection.",
    }
}

fn error_of(resp: Resp) -> (String, String) {
    let status = resp.status().as_u16();
    let mut b = resp.into_body();
    let detail = b.with_config().limit(64 * 1024).read_to_string().map(|t| wire::error_detail(&t)).unwrap_or_default();
    (wire::status_message(status).to_owned(), detail)
}

/// Start a streamed request for `feature` on a worker thread. `notify` is called (from that
/// thread) whenever new text arrives or the job ends.
pub fn start(feature: Feature, prompt: Prompt, notify: Arc<dyn Fn() + Send + Sync>) -> Job {
    let c = config(feature);
    if let Some(m) = missing(feature) {
        return Job::failed(c.provider.name(), &c.model, m);
    }
    start_with(c, prompt, notify)
}

/// [`start`] with an explicit configuration.
pub fn start_with(cfg: Config, prompt: Prompt, notify: Arc<dyn Fn() + Send + Sync>) -> Job {
    let job = Job {
        state: Arc::new(Mutex::new(JobState { model: cfg.model.clone(), provider: cfg.provider.name().to_owned(), ..Default::default() })),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let j = job.clone();
    let spawned = std::thread::Builder::new().name("kinora-ai".into()).spawn(move || {
        let key = cred::key(cfg.provider);
        let r = run(&cfg, &prompt, key.as_deref(), &j, &*notify);
        drop(key);
        let mut s = j.state.lock();
        if let Err(e) = r {
            if s.error.is_none() && !j.cancel.load(Ordering::SeqCst) {
                s.error = Some(e);
            }
        }
        s.done = true;
        drop(s);
        notify();
    });
    if spawned.is_err() {
        let mut s = job.state.lock();
        s.done = true;
        s.error = Some(("Could not start the request.".into(), String::new()));
    }
    job
}

fn run(cfg: &Config, prompt: &Prompt, key: Option<&str>, job: &Job, notify: &(dyn Fn() + Send + Sync)) -> Result<(), (String, String)> {
    if let Some(t) = cli::Cli::of(cfg.provider) {
        // One answer at the end (the CLIs are run, not streamed token by token).
        let text = cli::complete(t, &cfg.model, &tools::transcript(&prompt.system, &[tools::Turn::User(prompt.user.clone())]), Duration::from_secs(300), &job.cancel)?;
        job.state.lock().text.push_str(&text);
        notify();
        return Ok(());
    }
    let req = wire::chat_request(cfg, prompt, key);
    let resp = send(&req).map_err(|e| (unreachable_msg(cfg.provider).to_owned(), e.to_string()))?;
    if resp.status().as_u16() != 200 {
        return Err(error_of(resp));
    }
    let reader = BufReader::new(resp.into_body().into_reader());
    let mut parser = wire::StreamParser::new(cfg.provider.format());
    let mut last_notify = Instant::now();
    for line in reader.lines() {
        if job.cancel.load(Ordering::SeqCst) {
            return Ok(());
        }
        let line = line.map_err(|e| ("The answer was interrupted.".to_owned(), e.to_string()))?;
        for ev in parser.line(&line) {
            match ev {
                Event::Text(t) => {
                    job.state.lock().text.push_str(&t);
                    if last_notify.elapsed() > Duration::from_millis(60) {
                        last_notify = Instant::now();
                        notify();
                    }
                }
                Event::Stop(Some(r)) if r == "refusal" => return Err(("The model declined to answer this request.".into(), String::new())),
                Event::Stop(Some(r)) if r == "max_tokens" => job.state.lock().text.push_str("\n…"),
                Event::Error(m) => return Err(("The AI provider returned an error.".into(), m)),
                _ => {}
            }
        }
    }
    Ok(())
}

/// Why a tool-calling step failed.
#[derive(Clone, Debug, PartialEq)]
pub struct StepError {
    /// English message (translated by the view).
    pub msg: String,
    pub detail: String,
    /// The model / server cannot take tools: retry with the JSON protocol and no tools.
    pub tools_unsupported: bool,
}

impl StepError {
    fn new(msg: &str, detail: impl Into<String>) -> StepError {
        StepError { msg: msg.to_owned(), detail: detail.into(), tools_unsupported: false }
    }
}

/// One blocking tool-calling step (no streaming) for `cfg`, giving up after `timeout`. Call it
/// from a worker thread. Nothing is sent when the provider is not configured.
pub fn chat_tools(cfg: &Config, system: &str, turns: &[tools::Turn], defs: &[tools::ToolDef], force_answer: bool, timeout: Duration, cancel: &AtomicBool) -> Result<tools::Reply, StepError> {
    if let Some(t) = cli::Cli::of(cfg.provider) {
        // No native tool calls through a CLI: the caller switches to its JSON protocol.
        if !defs.is_empty() && !force_answer {
            return Err(StepError { msg: "This provider has no native tool calling.".into(), detail: String::new(), tools_unsupported: true });
        }
        
        return cli::complete(t, &cfg.model, &tools::transcript(system, turns), timeout, cancel)
            .map(|text| tools::Reply { text, stop: Some("stop".into()), ..Default::default() })
            .map_err(|(m, d)| StepError { msg: m, detail: d, tools_unsupported: false });
    }
    if cfg.provider == Provider::Custom && cfg.base_url.trim().is_empty() {
        return Err(StepError::new("Enter the server address of your OpenAI-compatible provider in Settings › AI.", ""));
    }
    let key = cred::key(cfg.provider);
    if cfg.provider.needs_key() && key.is_none() {
        return Err(StepError::new("Add an API key for the chosen AI provider in Settings › AI.", ""));
    }
    let req = tools::tool_request(cfg, system, turns, defs, force_answer, key.as_deref());
    drop(key);
    let mut r = AGENT.post(&req.url).config().timeout_global(Some(timeout.max(Duration::from_secs(1)))).build();
    for (k, v) in &req.headers {
        r = r.header(k.as_str(), v.as_str());
    }
    let resp = r.send(req.body.as_ref().map(|b| b.to_string()).unwrap_or_default()).map_err(|e| StepError::new(unreachable_msg(cfg.provider), e.to_string()))?;
    let status = resp.status().as_u16();
    let body = resp.into_body().with_config().limit(8 * 1024 * 1024).read_to_string().map_err(|e| StepError::new("The answer was interrupted.", e.to_string()))?;
    if status != 200 {
        let mut e = StepError::new(wire::status_message(status), wire::error_detail(&body));
        e.tools_unsupported = !defs.is_empty() && tools::tools_unsupported(status, &body);
        return Err(e);
    }
    tools::parse_reply(cfg.provider.format(), &body).map_err(|d| StepError::new("The AI provider returned an error.", d))
}

/// Models offered by a provider (needs its key unless it has none). Blocking: call from a
/// worker thread. Doubles as the connection test.
pub fn fetch_models(p: Provider) -> Result<Vec<String>, (String, String)> {
    if let Some(t) = cli::Cli::of(p) {
        // The "connection test" of a CLI: installed and signed in.
        return match cli::missing(t) {
            None => Ok(p.default_models().iter().map(|m| m.to_string()).collect()),
            Some(m) => Err((m.to_owned(), t.docs().to_owned())),
        };
    }
    let base = base_url_of(p);
    if base.is_empty() {
        return Err(("Enter the server address first.".into(), String::new()));
    }
    let key = cred::key(p);
    if p.needs_key() && key.is_none() {
        return Err(("Add an API key first.".into(), String::new()));
    }
    let req = wire::models_request(p, &base, key.as_deref());
    let resp = send(&req).map_err(|e| (unreachable_msg(p).to_owned(), e.to_string()))?;
    if resp.status().as_u16() != 200 {
        return Err(error_of(resp));
    }
    let body = resp.into_body().with_config().limit(16 * 1024 * 1024).read_to_string().map_err(|e| ("The answer was interrupted.".to_owned(), e.to_string()))?;
    Ok(wire::parse_models(p, &body))
}

// ================================================================================================
// Settings
// ================================================================================================

/// Bring old PDF-reader settings and the old Claude key over (idempotent).
pub fn migrate() {
    cred::migrate();
    if !settings::has(&keys::model(Provider::Anthropic)) {
        let old = settings::get_str("pdf.aiModel", "");
        if !old.is_empty() {
            settings::set_str(&keys::model(Provider::Anthropic), &old);
        }
    }
    if !settings::has(keys::LANGUAGE) && settings::has("pdf.aiLanguage") {
        let l = match settings::get_int("pdf.aiLanguage", 0) {
            1 => 1,
            2 => 2,
            _ => 0,
        };
        settings::set_int(keys::LANGUAGE, l);
    }
}

fn uses(p: Provider) -> bool {
    default_provider() == p || Feature::ALL.iter().any(|f| provider_for(*f) == p)
}

/// Register the "AI" settings page. `open_keys` opens the page with key entry, connection test
/// and model lists (the app's AI tool).
pub fn register_settings(open_keys: impl Fn() + Send + Sync + 'static) {
    migrate();
    let names: Vec<&str> = Provider::ALL.iter().map(|p| p.name()).collect();
    let mut items = vec![header("Provider"), choice(keys::PROVIDER, "AI provider", &names, 0)];
    for p in Provider::ALL {
        items.push(text(&keys::model(p), "Model", p.default_model()).hint("Any model id of this provider; the AI page lists the available ones.").visible_if(move || default_provider() == p));
    }
    for p in [Provider::Ollama, Provider::Custom] {
        let hint = if p == Provider::Ollama { "Default http://localhost:11434" } else { "For example http://localhost:1234/v1 (LM Studio) or https://my-server/v1" };
        items.push(text(&keys::url(p), if p == Provider::Ollama { "Ollama address" } else { "Server address (OpenAI-compatible)" }, p.default_base()).hint(hint).visible_if(move || uses(p)));
    }
    for t in [cli::Cli::Claude, cli::Cli::Codex, cli::Cli::Gemini] {
        let p = match t {
            cli::Cli::Claude => Provider::ClaudeCode,
            cli::Cli::Codex => Provider::Codex,
            cli::Cli::Gemini => Provider::GeminiCli,
        };
        items.push(
            live_note(t.product(), move || match cli::status(t) {
                cli::Status::Ready => kinora_shell_core::trf!("%s: signed in. Kinora uses your subscription through it.", t.product()),
                cli::Status::SignedOut => kinora_shell_core::tr(t.sign_in_msg()),
                cli::Status::NotInstalled => kinora_shell_core::trf!("%s is not installed. %s See %s", t.product(), kinora_shell_core::tr(t.install_msg()), t.docs()),
            })
            .visible_if(move || uses(p)),
        );
    }
    items.push(note("Subscription providers run the official command-line tool you installed and signed in to yourself; Kinora never reads its sign-in or your browser.").visible_if(|| Provider::ALL.iter().any(|p| p.is_cli() && uses(*p))));
    items.push(button("API keys, models and connection test…", open_keys));
    items.push(note("Keys are kept in Windows Credential Manager, never in Kinora's settings file. Text is sent to the provider only when you ask, after you confirm once per document."));
    items.push(header("Answers"));
    items.push(choice(keys::LANGUAGE, "Answer language", &["Auto (interface language)", "Arabic", "English"], 0));
    items.push(slider(keys::MAX_TOKENS, "Longest answer", 256.0, 16000.0, 256.0, 4000.0).unit("tokens"));
    items.push(toggle(keys::TEMPERATURE_ON, "Set the temperature myself", false));
    items.push(slider(keys::TEMPERATURE, "Temperature", 0.0, 1.5, 0.05, 0.3).hint("Lower is more focused, higher more creative. Claude ignores it.").visible_if(|| settings::get_bool(keys::TEMPERATURE_ON, false)));
    let mut feature_names: Vec<&str> = vec!["Same as above"];
    feature_names.extend(names.iter());
    for f in Feature::ALL {
        items.push(header(f.name()));
        items.push(choice(&f.provider_key(), "Provider", &feature_names, 0));
        let k = f.provider_key();
        items.push(text(&f.model_key(), "Model", "").hint("Leave empty to use the model chosen for that provider.").visible_if(move || settings::get_int(&k, 0) >= 1));
    }
    settings::page(PAGE, "\u{E82F}", 65, items);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_have_distinct_keys() {
        assert_ne!(Feature::Pdf.provider_key(), Feature::Screenshot.provider_key());
        assert_eq!(keys::model(Provider::Xai), "ai.model.xai");
        assert_eq!(keys::url(Provider::Ollama), "ai.url.ollama");
    }

    #[test]
    fn failed_job_reports() {
        let j = Job::failed("OpenAI", "gpt-5", "Add an API key first.");
        let s = j.snapshot();
        assert!(s.done && s.error.is_some() && s.text.is_empty());
    }
}
