//! Pure request building and stream parsing for the four wire formats (no I/O, unit-tested
//! with recorded samples).

use crate::provider::{Format, Provider};
use serde_json::{json, Value};

/// How hard the model should think (Anthropic `output_config.effort`; ignored elsewhere).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
}

/// One request: a system prompt and one user message.
#[derive(Clone, Debug)]
pub struct Prompt {
    pub system: String,
    pub user: String,
    pub effort: Effort,
}

/// Resolved settings for one request.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub provider: Provider,
    pub model: String,
    /// API base URL without trailing slash.
    pub base_url: String,
    /// `None` = provider default (never sent to Anthropic: its current API rejects it).
    pub temperature: Option<f32>,
    pub max_tokens: u32,
}

/// An HTTP request ready to send. `Debug` never prints header values (keys).
#[derive(Clone, PartialEq)]
pub struct HttpRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Value>,
}

impl std::fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.headers.iter().map(|h| h.0.as_str()).collect();
        f.debug_struct("HttpRequest").field("method", &self.method).field("url", &self.url).field("headers", &names).finish()
    }
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
    }
}

/// Anthropic API version header.
pub const ANTHROPIC_VERSION: &str = "2026-10-21";
/// Beta header for server-side refusal fallbacks (Sonnet 5.5 / Opus 5.5 and up).
pub const ANTHROPIC_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

pub fn trim_base(url: &str) -> String {
    url.trim().trim_end_matches('/').to_owned()
}

/// Models taking `output_config.effort`.
pub fn anthropic_supports_effort(model: &str) -> bool {
    let m = model.trim();
    ["claude-opus-5", "claude-sonnet-5", "claude-haiku-5", "claude-fable-5", "claude-mythos-5", "claude-opus-4-6", "claude-opus-4-7", "claude-opus-4-8", "claude-sonnet-4-6"].iter().any(|p| m.starts_with(p))
}

/// Models with the server-side refusal fallback (`fallbacks: "default"`).
pub fn anthropic_supports_fallback(model: &str) -> bool {
    let m = model.trim();
    ["claude-sonnet-5-5", "claude-opus-5-5", "claude-opus-5", "claude-fable-5"].iter().any(|p| m.starts_with(p))
}

fn bearer(key: Option<&str>) -> Vec<(String, String)> {
    match key.filter(|k| !k.is_empty()) {
        Some(k) => vec![("Authorization".into(), format!("Bearer {k}"))],
        None => vec![],
    }
}

/// The streaming chat request for `cfg`.
pub fn chat_request(cfg: &Config, prompt: &Prompt, key: Option<&str>) -> HttpRequest {
    let base = trim_base(&cfg.base_url);
    let model = cfg.model.trim();
    let max = cfg.max_tokens.max(16);
    match cfg.provider.format() {
        Format::Anthropic => {
            let mut body = json!({
                "model": model,
                "max_tokens": max,
                "stream": true,
                "system": prompt.system,
                "messages": [{"role": "user", "content": prompt.user}],
            });
            if anthropic_supports_effort(model) {
                body["output_config"] = json!({"effort": match prompt.effort { Effort::Low => "low", Effort::Medium => "medium" }});
            }
            let mut headers = vec![
                ("x-api-key".to_owned(), key.unwrap_or("").to_owned()),
                ("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()),
                ("content-type".to_owned(), "application/json".to_owned()),
                ("accept".to_owned(), "text/event-stream".to_owned()),
            ];
            if anthropic_supports_fallback(model) {
                body["fallbacks"] = json!("default");
                headers.push(("anthropic-beta".to_owned(), ANTHROPIC_FALLBACK_BETA.to_owned()));
            }
            HttpRequest { method: "POST", url: format!("{base}/messages"), headers, body: Some(body) }
        }
        Format::OpenAiChat => {
            let mut body = json!({
                "model": model,
                "stream": true,
                "messages": [
                    {"role": "system", "content": prompt.system},
                    {"role": "user", "content": prompt.user},
                ],
            });
            // OpenAI's current models only accept `max_completion_tokens`; the other servers
            // speak the classic field.
            if cfg.provider == Provider::OpenAi {
                body["max_completion_tokens"] = json!(max);
            } else {
                body["max_tokens"] = json!(max);
            }
            if let Some(t) = cfg.temperature {
                body["temperature"] = json!(t);
            }
            let mut headers = bearer(key);
            headers.push(("content-type".into(), "application/json".into()));
            headers.push(("accept".into(), "text/event-stream".into()));
            if cfg.provider == Provider::OpenRouter {
                headers.push(("X-Title".into(), "Kinora".into()));
            }
            HttpRequest { method: "POST", url: format!("{base}/chat/completions"), headers, body: Some(body) }
        }
        Format::Gemini => {
            let mut gen = json!({"maxOutputTokens": max});
            if let Some(t) = cfg.temperature {
                gen["temperature"] = json!(t);
            }
            let body = json!({
                "systemInstruction": {"parts": [{"text": prompt.system}]},
                "contents": [{"role": "user", "parts": [{"text": prompt.user}]}],
                "generationConfig": gen,
            });
            let model = model.trim_start_matches("models/");
            let headers = vec![("x-goog-api-key".to_owned(), key.unwrap_or("").to_owned()), ("content-type".to_owned(), "application/json".to_owned())];
            HttpRequest { method: "POST", url: format!("{base}/models/{model}:streamGenerateContent?alt=sse"), headers, body: Some(body) }
        }
        Format::Ollama => {
            let mut options = json!({"num_predict": max});
            if let Some(t) = cfg.temperature {
                options["temperature"] = json!(t);
            }
            let body = json!({
                "model": model,
                "stream": true,
                "messages": [
                    {"role": "system", "content": prompt.system},
                    {"role": "user", "content": prompt.user},
                ],
                "options": options,
            });
            let mut headers = bearer(key);
            headers.push(("content-type".into(), "application/json".into()));
            HttpRequest { method: "POST", url: format!("{base}/api/chat"), headers, body: Some(body) }
        }
        // Command-line tools are run, never called over HTTP (see `crate::cli`).
        Format::Cli => HttpRequest { method: "POST", url: String::new(), headers: vec![], body: None },
    }
}

/// The model-list request (also the connection test).
pub fn models_request(provider: Provider, base_url: &str, key: Option<&str>) -> HttpRequest {
    let base = trim_base(base_url);
    match provider.format() {
        Format::Anthropic => HttpRequest {
            method: "GET",
            url: format!("{base}/models?limit=1000"),
            headers: vec![("x-api-key".into(), key.unwrap_or("").into()), ("anthropic-version".into(), ANTHROPIC_VERSION.into())],
            body: None,
        },
        Format::OpenAiChat => HttpRequest { method: "GET", url: format!("{base}/models"), headers: bearer(key), body: None },
        Format::Gemini => HttpRequest { method: "GET", url: format!("{base}/models?pageSize=1000"), headers: vec![("x-goog-api-key".into(), key.unwrap_or("").into())], body: None },
        Format::Ollama => HttpRequest { method: "GET", url: format!("{base}/api/tags"), headers: bearer(key), body: None },
        Format::Cli => HttpRequest { method: "GET", url: String::new(), headers: vec![], body: None },
    }
}

/// Model ids from a model-list response (chat models only where the API says so).
pub fn parse_models(provider: Provider, body: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(body) else { return vec![] };
    let mut out: Vec<String> = match provider.format() {
        Format::Gemini => v["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|m| m["supportedGenerationMethods"].as_array().is_none_or(|g| g.iter().any(|x| x == "generateContent")))
                    .filter_map(|m| m["name"].as_str())
                    .map(|n| n.trim_start_matches("models/").to_owned())
                    .collect()
            })
            .unwrap_or_default(),
        Format::Ollama => v["models"].as_array().map(|a| a.iter().filter_map(|m| m["name"].as_str().or(m["model"].as_str())).map(str::to_owned).collect()).unwrap_or_default(),
        _ => v["data"].as_array().map(|a| a.iter().filter_map(|m| m["id"].as_str()).map(str::to_owned).collect()).unwrap_or_default(),
    };
    if provider == Provider::OpenAi {
        // Drop embeddings, audio, image and moderation models.
        let skip = ["embedding", "whisper", "tts", "dall-e", "moderation", "transcribe", "realtime", "audio", "image", "search", "davinci", "babbage", "sora"];
        out.retain(|m| !skip.iter().any(|s| m.contains(s)));
    }
    out.sort();
    out.dedup();
    out
}

/// What one line of a response stream means.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Text(String),
    /// The model stopped; the reason when known (`"refusal"`, `"max_tokens"`, …, normalized).
    Stop(Option<String>),
    Error(String),
    Ignore,
}

/// Parses a response stream line by line.
#[derive(Debug)]
pub struct StreamParser {
    format: Format,
}

fn norm_stop(r: &str) -> String {
    match r {
        "length" | "MAX_TOKENS" | "max_tokens" => "max_tokens".into(),
        "refusal" | "content_filter" | "SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "RECITATION" => "refusal".into(),
        other => other.to_ascii_lowercase(),
    }
}

impl StreamParser {
    pub fn new(format: Format) -> StreamParser {
        StreamParser { format }
    }

    /// Events of one line (without its newline).
    pub fn line(&mut self, line: &str) -> Vec<Event> {
        let line = line.trim_end_matches('\r');
        let data = match self.format {
            Format::Ollama => line.trim(),
            _ => match line.strip_prefix("data:") {
                Some(d) => d.trim(),
                None => return vec![], // `event:` names, comments (`: keep-alive`), blank lines
            },
        };
        if data.is_empty() {
            return vec![];
        }
        if data == "[DONE]" {
            return vec![Event::Stop(None)];
        }
        let Ok(v) = serde_json::from_str::<Value>(data) else { return vec![Event::Ignore] };
        // Errors share a shape across most APIs: {"error": {"message": …}} or {"error": "…"}.
        if let Some(e) = v.get("error") {
            let msg = e["message"].as_str().or(e.as_str()).unwrap_or("error").to_owned();
            return vec![Event::Error(msg)];
        }
        let mut out = vec![];
        match self.format {
            Format::Anthropic => match v["type"].as_str().unwrap_or("") {
                "content_block_delta" if v["delta"]["type"] == "text_delta" => out.push(Event::Text(v["delta"]["text"].as_str().unwrap_or("").to_owned())),
                "message_delta" => {
                    if let Some(r) = v["delta"]["stop_reason"].as_str() {
                        out.push(Event::Stop(Some(norm_stop(r))));
                    }
                }
                _ => {}
            },
            Format::OpenAiChat => {
                for c in v["choices"].as_array().into_iter().flatten() {
                    if let Some(t) = c["delta"]["content"].as_str().filter(|t| !t.is_empty()) {
                        out.push(Event::Text(t.to_owned()));
                    }
                    if let Some(r) = c["finish_reason"].as_str() {
                        out.push(Event::Stop(Some(norm_stop(r))));
                    }
                }
            }
            Format::Gemini => {
                if let Some(r) = v["promptFeedback"]["blockReason"].as_str() {
                    out.push(Event::Stop(Some(norm_stop(r))));
                }
                for c in v["candidates"].as_array().into_iter().flatten() {
                    for p in c["content"]["parts"].as_array().into_iter().flatten() {
                        if p["thought"].as_bool() == Some(true) {
                            continue;
                        }
                        if let Some(t) = p["text"].as_str().filter(|t| !t.is_empty()) {
                            out.push(Event::Text(t.to_owned()));
                        }
                    }
                    if let Some(r) = c["finishReason"].as_str() {
                        out.push(Event::Stop(Some(norm_stop(r))));
                    }
                }
            }
            Format::Ollama => {
                if let Some(t) = v["message"]["content"].as_str().filter(|t| !t.is_empty()) {
                    out.push(Event::Text(t.to_owned()));
                }
                if v["done"].as_bool() == Some(true) {
                    out.push(Event::Stop(v["done_reason"].as_str().map(norm_stop)));
                }
            }
            Format::Cli => {}
        }
        out
    }
}

/// Detail text from an error response body (any provider).
pub fn error_detail(body: &str) -> String {
    let Ok(v) = serde_json::from_str::<Value>(body) else { return body.chars().take(200).collect() };
    let v = if v.is_array() { v[0].clone() } else { v };
    v["error"]["message"].as_str().or(v["error"].as_str()).or(v["message"].as_str()).or(v["detail"].as_str()).unwrap_or("").to_owned()
}

/// English message for an HTTP status (translated by the views).
pub fn status_message(status: u16) -> &'static str {
    match status {
        400 | 422 => "The request was rejected.",
        401 | 403 => "The API key was not accepted. Check it in Settings › AI.",
        402 => "The provider account has no credit left.",
        404 => "This model was not found. Pick another model in Settings › AI.",
        413 => "The text is too long for one request.",
        429 => "Rate limit reached. Wait a moment and try again.",
        500..=599 => "The provider is busy right now. Try again in a moment.",
        _ => "The AI provider returned an error.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(p: Provider) -> Config {
        Config { provider: p, model: p.default_model().into(), base_url: p.default_base().into(), temperature: Some(0.2), max_tokens: 1000 }
    }

    fn prompt() -> Prompt {
        Prompt { system: "sys".into(), user: "hello".into(), effort: Effort::Low }
    }

    #[test]
    fn anthropic_request() {
        let mut c = cfg(Provider::Anthropic);
        let r = chat_request(&c, &prompt(), Some("sk-ant-x"));
        assert_eq!(r.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(r.header("x-api-key"), Some("sk-ant-x"));
        assert_eq!(r.header("anthropic-version"), Some(ANTHROPIC_VERSION));
        assert!(r.header("anthropic-beta").is_none());
        let b = r.body.unwrap();
        assert_eq!(b["model"], "claude-haiku-5-5");
        assert_eq!(b["stream"], true);
        assert_eq!(b["system"], "sys");
        assert_eq!(b["messages"][0]["content"], "hello");
        assert_eq!(b["output_config"]["effort"], "low");
        assert!(b.get("temperature").is_none(), "the current API version rejects sampling parameters");
        assert!(b.get("fallbacks").is_none());
        c.model = "claude-sonnet-5-5".into();
        let r = chat_request(&c, &prompt(), Some("k"));
        assert_eq!(r.body.as_ref().unwrap()["fallbacks"], "default");
        assert_eq!(r.header("anthropic-beta"), Some(ANTHROPIC_FALLBACK_BETA));
        c.model = "claude-3-haiku-old".into();
        assert!(chat_request(&c, &prompt(), Some("k")).body.unwrap().get("output_config").is_none());
        // The key never shows in Debug output.
        assert!(!format!("{r:?}").contains("Bearer") && !format!("{r:?}").contains("\"k\""));
    }

    #[test]
    fn openai_compatible_requests() {
        let r = chat_request(&cfg(Provider::OpenAi), &prompt(), Some("sk-1"));
        assert_eq!(r.url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(r.header("authorization"), Some("Bearer sk-1"));
        let b = r.body.unwrap();
        assert_eq!(b["messages"][0]["role"], "system");
        assert_eq!(b["messages"][1]["content"], "hello");
        assert_eq!(b["max_completion_tokens"], 1000);
        assert!(b.get("max_tokens").is_none());
        assert!((b["temperature"].as_f64().unwrap() - 0.2).abs() < 1e-6);
        for p in [Provider::OpenRouter, Provider::Groq, Provider::Mistral, Provider::DeepSeek, Provider::Xai] {
            let r = chat_request(&cfg(p), &prompt(), Some("k"));
            assert!(r.url.starts_with(p.default_base()) && r.url.ends_with("/chat/completions"), "{p:?}");
            assert_eq!(r.body.unwrap()["max_tokens"], 1000);
        }
        assert_eq!(chat_request(&cfg(Provider::OpenRouter), &prompt(), Some("k")).header("X-Title"), Some("Kinora"));
        // Custom server without a key: no Authorization header; trailing slash trimmed.
        let mut c = cfg(Provider::Custom);
        c.base_url = "http://192.168.1.5:8080/v1/".into();
        c.model = "my-model".into();
        c.temperature = None;
        let r = chat_request(&c, &prompt(), None);
        assert_eq!(r.url, "http://192.168.1.5:8080/v1/chat/completions");
        assert!(r.header("authorization").is_none());
        assert!(r.body.unwrap().get("temperature").is_none());
    }

    #[test]
    fn gemini_and_ollama_requests() {
        let r = chat_request(&cfg(Provider::Gemini), &prompt(), Some("AIza"));
        assert_eq!(r.url, "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse");
        assert_eq!(r.header("x-goog-api-key"), Some("AIza"));
        assert!(!r.url.contains("AIza"), "the key stays out of the URL");
        let b = r.body.unwrap();
        assert_eq!(b["systemInstruction"]["parts"][0]["text"], "sys");
        assert_eq!(b["contents"][0]["parts"][0]["text"], "hello");
        assert_eq!(b["generationConfig"]["maxOutputTokens"], 1000);
        let r = chat_request(&cfg(Provider::Ollama), &prompt(), None);
        assert_eq!(r.url, "http://localhost:11434/api/chat");
        assert!(r.header("authorization").is_none());
        let b = r.body.unwrap();
        assert_eq!(b["options"]["num_predict"], 1000);
        assert_eq!(b["messages"][1]["content"], "hello");
    }

    fn run(format: Format, sample: &str) -> (String, Vec<Event>) {
        let mut p = StreamParser::new(format);
        let mut text = String::new();
        let mut other = vec![];
        for l in sample.lines() {
            for e in p.line(l) {
                match e {
                    Event::Text(t) => text.push_str(&t),
                    Event::Ignore => {}
                    e => other.push(e),
                }
            }
        }
        (text, other)
    }

    #[test]
    fn anthropic_stream() {
        let s = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-haiku-5-5\"}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"\"}}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"مرحبا\"}}\n\nevent: ping\ndata: {\"type\": \"ping\"}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n";
        let (t, o) = run(Format::Anthropic, s);
        assert_eq!(t, "مرحبا world");
        assert_eq!(o, vec![Event::Stop(Some("end_turn".into()))]);
        let (_, o) = run(Format::Anthropic, "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"refusal\"}}");
        assert_eq!(o, vec![Event::Stop(Some("refusal".into()))]);
        let (_, o) = run(Format::Anthropic, "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}");
        assert_eq!(o, vec![Event::Error("Overloaded".into())]);
    }

    #[test]
    fn openai_stream() {
        let s = ": OPENROUTER PROCESSING\n\ndata: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"hmm\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"lo\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"c1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\ndata: [DONE]\n";
        let (t, o) = run(Format::OpenAiChat, s);
        assert_eq!(t, "Hello");
        assert_eq!(o, vec![Event::Stop(Some("max_tokens".into())), Event::Stop(None)]);
        let (_, o) = run(Format::OpenAiChat, "data: {\"error\":{\"message\":\"Provider returned error\",\"code\":502}}");
        assert_eq!(o, vec![Event::Error("Provider returned error".into())]);
    }

    #[test]
    fn gemini_stream() {
        let s = "data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"thinking…\", \"thought\": true}],\"role\": \"model\"},\"index\": 0}]}\r\n\r\ndata: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"Bon\"}],\"role\": \"model\"},\"index\": 0}],\"usageMetadata\": {\"promptTokenCount\": 4}}\r\n\r\ndata: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"jour\"}],\"role\": \"model\"},\"finishReason\": \"STOP\",\"index\": 0}]}\r\n";
        let (t, o) = run(Format::Gemini, s);
        assert_eq!(t, "Bonjour");
        assert_eq!(o, vec![Event::Stop(Some("stop".into()))]);
        let (_, o) = run(Format::Gemini, "data: {\"promptFeedback\": {\"blockReason\": \"SAFETY\"}}");
        assert_eq!(o, vec![Event::Stop(Some("refusal".into()))]);
    }

    #[test]
    fn ollama_stream() {
        let s = "{\"model\":\"llama3.2\",\"created_at\":\"2026-11-27T10:00:00Z\",\"message\":{\"role\":\"assistant\",\"content\":\"Mer\"},\"done\":false}\n{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"haba\"},\"done\":false}\n{\"model\":\"llama3.2\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"eval_count\":3}\n";
        let (t, o) = run(Format::Ollama, s);
        assert_eq!(t, "Merhaba");
        assert_eq!(o, vec![Event::Stop(Some("stop".into()))]);
        let (_, o) = run(Format::Ollama, "{\"error\":\"model 'nope' not found\"}");
        assert_eq!(o, vec![Event::Error("model 'nope' not found".into())]);
    }

    #[test]
    fn model_lists() {
        let a = r#"{"data":[{"type":"model","id":"claude-sonnet-5-5","display_name":"Claude Sonnet 5.5"},{"type":"model","id":"claude-haiku-5-5"}],"has_more":false}"#;
        assert_eq!(parse_models(Provider::Anthropic, a), vec!["claude-haiku-5-5", "claude-sonnet-5-5"]);
        let o = r#"{"object":"list","data":[{"id":"gpt-5","object":"model"},{"id":"text-embedding-3-small"},{"id":"whisper-1"},{"id":"gpt-5-mini"}]}"#;
        assert_eq!(parse_models(Provider::OpenAi, o), vec!["gpt-5", "gpt-5-mini"]);
        assert_eq!(parse_models(Provider::Groq, r#"{"data":[{"id":"whisper-large-v3"}]}"#), vec!["whisper-large-v3"]);
        let g = r#"{"models":[{"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent","countTokens"]},{"name":"models/text-embedding-004","supportedGenerationMethods":["embedContent"]}]}"#;
        assert_eq!(parse_models(Provider::Gemini, g), vec!["gemini-2.5-flash"]);
        let l = r#"{"models":[{"name":"llama3.2:latest","model":"llama3.2:latest","size":2019393189}]}"#;
        assert_eq!(parse_models(Provider::Ollama, l), vec!["llama3.2:latest"]);
        assert!(parse_models(Provider::Ollama, "not json").is_empty());
        let r = models_request(Provider::Gemini, "https://generativelanguage.googleapis.com/v1beta/", Some("k"));
        assert_eq!(r.url, "https://generativelanguage.googleapis.com/v1beta/models?pageSize=1000");
        assert_eq!(models_request(Provider::Ollama, "http://localhost:11434", None).url, "http://localhost:11434/api/tags");
    }

    #[test]
    fn errors() {
        assert_eq!(error_detail(r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#), "invalid x-api-key");
        assert_eq!(error_detail(r#"[{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT"}}]"#), "API key not valid.");
        assert_eq!(error_detail(r#"{"error":"model not found"}"#), "model not found");
        assert!(status_message(401).contains("API key"));
    }
}
