//! Tool (function) calling: one non-streamed request per agent step with a conversation of
//! [`Turn`]s and a list of [`ToolDef`]s, in each provider's own format, and the parsed [`Reply`]
//! (text and / or [`ToolCall`]s). Pure (no I/O), unit-tested with hand-written samples.
//!
//! | Format | Tools sent as | Calls come back as | Results go back as |
//! |---|---|---|---|
//! | Anthropic | `tools[{name, description, input_schema}]` | `content[{type:"tool_use", id, name, input}]` | user `content[{type:"tool_result", tool_use_id, content, is_error}]` |
//! | OpenAI-compatible (OpenAI, OpenRouter, Groq, Mistral, DeepSeek, xAI, custom) | `tools[{type:"function", function:{name, description, parameters}}]` | `message.tool_calls[{id, function:{name, arguments:"<json>"}}]` | `{role:"tool", tool_call_id, content}` |
//! | Gemini | `tools[{functionDeclarations[{name, description, parameters}]}]` (schema reduced to Gemini's subset) | `parts[{functionCall:{name, args}}]` | user `parts[{functionResponse:{name, response}}]` |
//! | Ollama | as OpenAI | `message.tool_calls[{function:{name, arguments:{…}}}]` | `{role:"tool", tool_name, content}` |
//!
//! Models without tool support answer HTTP 400 mentioning tools ([`tools_unsupported`]); the
//! caller then falls back to a JSON-in-text protocol (see `kinora-assistant`), sending no tools.

use crate::provider::{Format, Provider};
use crate::wire::{anthropic_supports_effort, trim_base, Config, HttpRequest, ANTHROPIC_VERSION};
use serde_json::{json, Map, Value};

/// A tool offered to the model.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments (`{"type":"object", …}`).
    pub schema: Value,
}

/// A call the model asked for.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    /// Provider id (generated `call_<n>` where the API has none).
    pub id: String,
    pub name: String,
    /// Arguments (an object; `{}` when the model sent none or invalid JSON).
    pub args: Value,
}

/// The outcome of a call, sent back to the model.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    /// The [`ToolCall::id`] it answers.
    pub id: String,
    pub name: String,
    /// Text for the model (already fenced / redacted by the caller).
    pub content: String,
    pub is_error: bool,
}

/// One turn of the conversation.
#[derive(Clone, Debug, PartialEq)]
pub enum Turn {
    User(String),
    /// A model turn: its text, its calls, and the provider's own content (resent as is where the
    /// API needs it: Anthropic thinking blocks, Gemini thought signatures).
    Model { text: String, calls: Vec<ToolCall>, raw: Option<Value> },
    /// Results of the previous model turn's calls.
    Results(Vec<ToolResult>),
}

/// A parsed model answer.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<ToolCall>,
    /// Normalized stop reason (`"tool_use"`, `"stop"`, `"max_tokens"`, `"refusal"`, …).
    pub stop: Option<String>,
    /// Provider content to resend with the turn (Anthropic `content`, Gemini `parts`).
    pub raw: Option<Value>,
}

impl Reply {
    /// The reply as a conversation turn.
    pub fn turn(&self) -> Turn {
        Turn::Model { text: self.text.clone(), calls: self.calls.clone(), raw: self.raw.clone() }
    }
}

/// Does this provider / model take native tools? (Unknown models are tried; a 400 mentioning
/// tools switches the caller to the JSON protocol.)
pub fn supports_tools(provider: Provider, model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    let no = ["deepseek-reasoner", "deepseek-r1", "gemma", "phi3", "phi-3", "llava", "tinyllama"];
    let _ = provider;
    !no.iter().any(|x| m.contains(x))
}

/// Does an error response say the model cannot use tools?
pub fn tools_unsupported(status: u16, body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    matches!(status, 400 | 404 | 422 | 501) && (b.contains("tool") || b.contains("function"))
}

fn bearer(key: Option<&str>) -> Vec<(String, String)> {
    match key.filter(|k| !k.is_empty()) {
        Some(k) => vec![("Authorization".into(), format!("Bearer {k}"))],
        None => vec![],
    }
}

/// Merge consecutive messages of the same role (Anthropic / Gemini want alternating turns).
fn merge_same_role(msgs: Vec<Value>, role_key: &str, content_key: &str) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(msgs.len());
    for m in msgs {
        if let Some(last) = out.last_mut() {
            if last[role_key] == m[role_key] {
                let as_list = |v: &Value| -> Vec<Value> {
                    match v {
                        Value::Array(a) => a.clone(),
                        Value::String(s) => vec![json!({"type": "text", "text": s})],
                        _ => vec![],
                    }
                };
                let mut a = as_list(&last[content_key]);
                a.extend(as_list(&m[content_key]));
                last[content_key] = Value::Array(a);
                continue;
            }
        }
        out.push(m);
    }
    out
}

/// Gemini accepts an OpenAPI subset: keep only the keys it knows (recursively).
pub fn gemini_schema(v: &Value) -> Value {
    const KEEP: [&str; 15] = ["type", "format", "description", "nullable", "enum", "maxItems", "minItems", "properties", "required", "items", "minimum", "maximum", "minLength", "maxLength", "anyOf"];
    match v {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, x) in o {
                if !KEEP.contains(&k.as_str()) {
                    continue;
                }
                let x = match k.as_str() {
                    "properties" => match x {
                        Value::Object(p) => Value::Object(p.iter().map(|(n, s)| (n.clone(), gemini_schema(s))).collect()),
                        _ => continue,
                    },
                    "items" => gemini_schema(x),
                    "anyOf" => match x {
                        Value::Array(a) => Value::Array(a.iter().map(gemini_schema).collect()),
                        _ => continue,
                    },
                    // ["string","null"] → "string" + nullable
                    "type" => match x {
                        Value::Array(a) => {
                            if a.iter().any(|t| t == "null") {
                                out.insert("nullable".into(), json!(true));
                            }
                            a.iter().find(|t| *t != "null").cloned().unwrap_or(json!("string"))
                        }
                        _ => x.clone(),
                    },
                    _ => x.clone(),
                };
                out.insert(k.clone(), x);
            }
            // An object without properties is rejected: give it an empty map.
            if out.get("type") == Some(&json!("object")) && !out.contains_key("properties") {
                out.insert("properties".into(), json!({}));
            }
            Value::Object(out)
        }
        _ => v.clone(),
    }
}

/// The (non-streamed) request for one agent step. `force_answer` forbids further tool calls
/// (step limit reached) while keeping the tool list the history refers to.
pub fn tool_request(cfg: &Config, system: &str, turns: &[Turn], tools: &[ToolDef], force_answer: bool, key: Option<&str>) -> HttpRequest {
    let base = trim_base(&cfg.base_url);
    let model = cfg.model.trim();
    let max = cfg.max_tokens.max(16);
    match cfg.provider.format() {
        Format::Anthropic => {
            let mut msgs = vec![];
            for t in turns {
                match t {
                    Turn::User(s) => msgs.push(json!({"role": "user", "content": s})),
                    Turn::Model { text, calls, raw } => {
                        let content = match raw {
                            Some(r) if r.is_array() => r.clone(),
                            _ => {
                                let mut c = vec![];
                                if !text.is_empty() {
                                    c.push(json!({"type": "text", "text": text}));
                                }
                                for k in calls {
                                    c.push(json!({"type": "tool_use", "id": k.id, "name": k.name, "input": k.args}));
                                }
                                Value::Array(c)
                            }
                        };
                        msgs.push(json!({"role": "assistant", "content": content}));
                    }
                    Turn::Results(rs) => {
                        let c: Vec<Value> = rs.iter().map(|r| json!({"type": "tool_result", "tool_use_id": r.id, "content": r.content, "is_error": r.is_error})).collect();
                        msgs.push(json!({"role": "user", "content": c}));
                    }
                }
            }
            let mut body = json!({
                "model": model,
                "max_tokens": max,
                "system": system,
                "messages": merge_same_role(msgs, "role", "content"),
            });
            if !tools.is_empty() {
                body["tools"] = Value::Array(tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema})).collect());
                if force_answer {
                    body["tool_choice"] = json!({"type": "none"});
                }
            }
            if anthropic_supports_effort(model) {
                body["output_config"] = json!({"effort": "low"});
            }
            let headers = vec![
                ("x-api-key".to_owned(), key.unwrap_or("").to_owned()),
                ("anthropic-version".to_owned(), ANTHROPIC_VERSION.to_owned()),
                ("content-type".to_owned(), "application/json".to_owned()),
            ];
            HttpRequest { method: "POST", url: format!("{base}/messages"), headers, body: Some(body) }
        }
        Format::OpenAiChat => {
            let mut msgs = vec![json!({"role": "system", "content": system})];
            for t in turns {
                match t {
                    Turn::User(s) => msgs.push(json!({"role": "user", "content": s})),
                    Turn::Model { text, calls, .. } => {
                        let mut m = json!({"role": "assistant", "content": text});
                        if !calls.is_empty() {
                            m["tool_calls"] = Value::Array(
                                calls.iter().map(|k| json!({"id": k.id, "type": "function", "function": {"name": k.name, "arguments": k.args.to_string()}})).collect(),
                            );
                        }
                        msgs.push(m);
                    }
                    Turn::Results(rs) => {
                        for r in rs {
                            msgs.push(json!({"role": "tool", "tool_call_id": r.id, "content": r.content}));
                        }
                    }
                }
            }
            let mut body = json!({"model": model, "stream": false, "messages": msgs});
            if cfg.provider == Provider::OpenAi {
                body["max_completion_tokens"] = json!(max);
            } else {
                body["max_tokens"] = json!(max);
            }
            if let Some(t) = cfg.temperature {
                body["temperature"] = json!(t);
            }
            if !tools.is_empty() {
                body["tools"] = Value::Array(
                    tools.iter().map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})).collect(),
                );
                body["tool_choice"] = json!(if force_answer { "none" } else { "auto" });
            }
            let mut headers = bearer(key);
            headers.push(("content-type".into(), "application/json".into()));
            if cfg.provider == Provider::OpenRouter {
                headers.push(("X-Title".into(), "Kinora".into()));
            }
            HttpRequest { method: "POST", url: format!("{base}/chat/completions"), headers, body: Some(body) }
        }
        Format::Gemini => {
            let mut contents = vec![];
            for t in turns {
                match t {
                    Turn::User(s) => contents.push(json!({"role": "user", "parts": [{"text": s}]})),
                    Turn::Model { text, calls, raw } => {
                        let parts = match raw {
                            Some(r) if r.is_array() => r.clone(),
                            _ => {
                                let mut p = vec![];
                                if !text.is_empty() {
                                    p.push(json!({"text": text}));
                                }
                                for k in calls {
                                    p.push(json!({"functionCall": {"name": k.name, "args": k.args}}));
                                }
                                Value::Array(p)
                            }
                        };
                        contents.push(json!({"role": "model", "parts": parts}));
                    }
                    Turn::Results(rs) => {
                        let parts: Vec<Value> = rs
                            .iter()
                            .map(|r| {
                                let resp = if r.is_error { json!({"error": r.content}) } else { json!({"result": r.content}) };
                                json!({"functionResponse": {"name": r.name, "response": resp}})
                            })
                            .collect();
                        contents.push(json!({"role": "user", "parts": parts}));
                    }
                }
            }
            let mut gen = json!({"maxOutputTokens": max});
            if let Some(t) = cfg.temperature {
                gen["temperature"] = json!(t);
            }
            let mut body = json!({
                "systemInstruction": {"parts": [{"text": system}]},
                "contents": merge_same_role(contents, "role", "parts"),
                "generationConfig": gen,
            });
            if !tools.is_empty() {
                let decls: Vec<Value> = tools.iter().map(|t| json!({"name": t.name, "description": t.description, "parameters": gemini_schema(&t.schema)})).collect();
                body["tools"] = json!([{"functionDeclarations": decls}]);
                body["toolConfig"] = json!({"functionCallingConfig": {"mode": if force_answer { "NONE" } else { "AUTO" }}});
            }
            let model = model.trim_start_matches("models/");
            let headers = vec![("x-goog-api-key".to_owned(), key.unwrap_or("").to_owned()), ("content-type".to_owned(), "application/json".to_owned())];
            HttpRequest { method: "POST", url: format!("{base}/models/{model}:generateContent"), headers, body: Some(body) }
        }
        Format::Ollama => {
            let mut msgs = vec![json!({"role": "system", "content": system})];
            for t in turns {
                match t {
                    Turn::User(s) => msgs.push(json!({"role": "user", "content": s})),
                    Turn::Model { text, calls, .. } => {
                        let mut m = json!({"role": "assistant", "content": text});
                        if !calls.is_empty() {
                            m["tool_calls"] = Value::Array(calls.iter().map(|k| json!({"function": {"name": k.name, "arguments": k.args}})).collect());
                        }
                        msgs.push(m);
                    }
                    Turn::Results(rs) => {
                        for r in rs {
                            msgs.push(json!({"role": "tool", "tool_name": r.name, "content": r.content}));
                        }
                    }
                }
            }
            let mut options = json!({"num_predict": max});
            if let Some(t) = cfg.temperature {
                options["temperature"] = json!(t);
            }
            let mut body = json!({"model": model, "stream": false, "messages": msgs, "options": options});
            // Ollama has no tool_choice: a forced answer simply gets no tools.
            if !tools.is_empty() && !force_answer {
                body["tools"] = Value::Array(
                    tools.iter().map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}})).collect(),
                );
            }
            let mut headers = bearer(key);
            headers.push(("content-type".into(), "application/json".into()));
            HttpRequest { method: "POST", url: format!("{base}/api/chat"), headers, body: Some(body) }
        }
        // Command-line tools get a text transcript instead ([`transcript`], `crate::cli`).
        Format::Cli => HttpRequest { method: "POST", url: String::new(), headers: vec![], body: None },
    }
}

/// The conversation as one text prompt (command-line providers, which take a single prompt on
/// stdin): instructions, the turns so far, then the request to answer the last message.
pub fn transcript(system: &str, turns: &[Turn]) -> String {
    let only_user = turns.len() == 1 && matches!(turns[0], Turn::User(_));
    let mut s = String::from(system.trim());
    if only_user {
        if let Turn::User(u) = &turns[0] {
            s.push_str("\n\n---\n\n");
            s.push_str(u);
        }
        return s;
    }
    s.push_str("\n\n--- Conversation so far ---\n");
    for t in turns {
        match t {
            Turn::User(u) => s.push_str(&format!("\nUser:\n{u}\n")),
            Turn::Model { text, calls, .. } => {
                let mut m = text.clone();
                for c in calls {
                    m.push_str(&format!("\n{}", json!({"tool": c.name, "args": c.args})));
                }
                s.push_str(&format!("\nAssistant:\n{}\n", m.trim()));
            }
            Turn::Results(rs) => {
                for r in rs {
                    s.push_str(&format!("\nUser:\n{}\n", r.content));
                }
            }
        }
    }
    s.push_str("\n--- End of conversation ---\nReply as the assistant to the last User message. Write only that reply.");
    s
}

fn norm_stop(r: &str) -> String {
    match r {
        "tool_use" | "tool_calls" | "function_call" => "tool_use".into(),
        "length" | "MAX_TOKENS" | "max_tokens" => "max_tokens".into(),
        "end_turn" | "stop" | "STOP" => "stop".into(),
        "refusal" | "content_filter" | "SAFETY" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "RECITATION" => "refusal".into(),
        other => other.to_ascii_lowercase(),
    }
}

/// Arguments from a JSON string or object (anything else → `{}`).
fn args_of(v: &Value) -> Value {
    match v {
        Value::Object(_) => v.clone(),
        Value::String(s) if s.trim().is_empty() => json!({}),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(o @ Value::Object(_)) => o,
            _ => json!({}),
        },
        _ => json!({}),
    }
}

/// Parse a successful (HTTP 200) response body of [`tool_request`].
pub fn parse_reply(format: Format, body: &str) -> Result<Reply, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("invalid response: {e}"))?;
    if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
        return Err(e["message"].as_str().or(e.as_str()).unwrap_or("error").to_owned());
    }
    let mut r = Reply::default();
    let mut gen = 0usize;
    let mut next_id = || {
        gen += 1;
        format!("call_{gen}")
    };
    match format {
        Format::Anthropic => {
            for b in v["content"].as_array().into_iter().flatten() {
                match b["type"].as_str().unwrap_or("") {
                    "text" => r.text.push_str(b["text"].as_str().unwrap_or("")),
                    "tool_use" => r.calls.push(ToolCall {
                        id: b["id"].as_str().map(str::to_owned).unwrap_or_else(&mut next_id),
                        name: b["name"].as_str().unwrap_or("").to_owned(),
                        args: args_of(&b["input"]),
                    }),
                    _ => {}
                }
            }
            r.stop = v["stop_reason"].as_str().map(norm_stop);
            r.raw = v.get("content").filter(|c| c.is_array()).cloned();
        }
        Format::OpenAiChat => {
            let c = &v["choices"][0];
            let m = &c["message"];
            r.text = m["content"].as_str().unwrap_or("").to_owned();
            for k in m["tool_calls"].as_array().into_iter().flatten() {
                r.calls.push(ToolCall {
                    id: k["id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(&mut next_id),
                    name: k["function"]["name"].as_str().unwrap_or("").to_owned(),
                    args: args_of(&k["function"]["arguments"]),
                });
            }
            r.stop = c["finish_reason"].as_str().map(norm_stop);
        }
        Format::Gemini => {
            if let Some(b) = v["promptFeedback"]["blockReason"].as_str() {
                r.stop = Some(norm_stop(b));
            }
            let c = &v["candidates"][0];
            for p in c["content"]["parts"].as_array().into_iter().flatten() {
                if p["thought"].as_bool() == Some(true) {
                    continue;
                }
                if let Some(t) = p["text"].as_str() {
                    r.text.push_str(t);
                }
                if let Some(f) = p.get("functionCall") {
                    r.calls.push(ToolCall {
                        id: f["id"].as_str().map(str::to_owned).unwrap_or_else(&mut next_id),
                        name: f["name"].as_str().unwrap_or("").to_owned(),
                        args: args_of(&f["args"]),
                    });
                }
            }
            if let Some(s) = c["finishReason"].as_str() {
                r.stop = Some(norm_stop(s));
            }
            r.raw = c["content"].get("parts").filter(|p| p.is_array()).cloned();
        }
        Format::Ollama => {
            let m = &v["message"];
            r.text = m["content"].as_str().unwrap_or("").to_owned();
            for k in m["tool_calls"].as_array().into_iter().flatten() {
                r.calls.push(ToolCall {
                    id: k["id"].as_str().map(str::to_owned).unwrap_or_else(&mut next_id),
                    name: k["function"]["name"].as_str().unwrap_or("").to_owned(),
                    args: args_of(&k["function"]["arguments"]),
                });
            }
            r.stop = v["done_reason"].as_str().map(norm_stop);
        }
        Format::Cli => {}
    }
    r.calls.retain(|c| !c.name.is_empty());
    if !r.calls.is_empty() {
        r.stop = Some("tool_use".into());
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(p: Provider) -> Config {
        Config { provider: p, model: p.default_model().into(), base_url: p.default_base().into(), temperature: None, max_tokens: 800 }
    }

    fn tools() -> Vec<ToolDef> {
        vec![ToolDef {
            name: "start_timer".into(),
            description: "Start a timer".into(),
            schema: json!({"type": "object", "properties": {"minutes": {"type": "integer", "minimum": 1}}, "required": ["minutes"], "additionalProperties": false}),
        }]
    }

    /// A conversation that already used a tool: question, call, result, follow-up.
    fn history() -> Vec<Turn> {
        vec![
            Turn::User("Start a 25 minute timer".into()),
            Turn::Model { text: "Starting it.".into(), calls: vec![ToolCall { id: "toolu_1".into(), name: "start_timer".into(), args: json!({"minutes": 25}) }], raw: None },
            Turn::Results(vec![ToolResult { id: "toolu_1".into(), name: "start_timer".into(), content: "{\"ok\":true}".into(), is_error: false }]),
            Turn::User("thanks".into()),
        ]
    }

    #[test]
    fn anthropic_wire() {
        let r = tool_request(&cfg(Provider::Anthropic), "sys", &history(), &tools(), false, Some("k"));
        assert_eq!(r.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(r.header("x-api-key"), Some("k"));
        let b = r.body.unwrap();
        assert!(b.get("stream").is_none());
        assert_eq!(b["system"], "sys");
        assert_eq!(b["tools"][0]["name"], "start_timer");
        assert_eq!(b["tools"][0]["input_schema"]["required"][0], "minutes");
        assert!(b.get("tool_choice").is_none());
        let m = b["messages"].as_array().unwrap();
        // user, assistant(text + tool_use), user(tool_result + follow-up text merged)
        assert_eq!(m.len(), 3);
        assert_eq!(m[1]["content"][1]["type"], "tool_use");
        assert_eq!(m[1]["content"][1]["input"]["minutes"], 25);
        assert_eq!(m[2]["role"], "user");
        assert_eq!(m[2]["content"][0]["type"], "tool_result");
        assert_eq!(m[2]["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(m[2]["content"][1]["text"], "thanks");
        let forced = tool_request(&cfg(Provider::Anthropic), "sys", &history(), &tools(), true, Some("k")).body.unwrap();
        assert_eq!(forced["tool_choice"]["type"], "none");

        let resp = r#"{"id":"msg_01","type":"message","role":"assistant","model":"claude-haiku-5-5","content":[{"type":"thinking","thinking":"","signature":"sig"},{"type":"text","text":"Sure."},{"type":"tool_use","id":"toolu_9","name":"start_timer","input":{"minutes":25}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":20}}"#;
        let p = parse_reply(Format::Anthropic, resp).unwrap();
        assert_eq!(p.text, "Sure.");
        assert_eq!(p.calls, vec![ToolCall { id: "toolu_9".into(), name: "start_timer".into(), args: json!({"minutes": 25}) }]);
        assert_eq!(p.stop.as_deref(), Some("tool_use"));
        // The thinking block is resent untouched with the turn.
        let again = tool_request(&cfg(Provider::Anthropic), "sys", &[Turn::User("x".into()), p.turn()], &tools(), false, None).body.unwrap();
        assert_eq!(again["messages"][1]["content"][0]["type"], "thinking");
        let done = parse_reply(Format::Anthropic, r#"{"content":[{"type":"text","text":"Done — 25 minutes."}],"stop_reason":"end_turn"}"#).unwrap();
        assert!(done.calls.is_empty());
        assert_eq!(done.stop.as_deref(), Some("stop"));
        assert_eq!(parse_reply(Format::Anthropic, r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#), Err("bad".into()));
    }

    #[test]
    fn openai_wire() {
        let r = tool_request(&cfg(Provider::OpenAi), "sys", &history(), &tools(), false, Some("sk"));
        assert_eq!(r.url, "https://api.openai.com/v1/chat/completions");
        assert_eq!(r.header("authorization"), Some("Bearer sk"));
        let b = r.body.unwrap();
        assert_eq!(b["stream"], false);
        assert_eq!(b["tools"][0]["type"], "function");
        assert_eq!(b["tools"][0]["function"]["parameters"]["properties"]["minutes"]["type"], "integer");
        assert_eq!(b["tool_choice"], "auto");
        let m = b["messages"].as_array().unwrap();
        assert_eq!(m[0]["role"], "system");
        assert_eq!(m[2]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(m[2]["tool_calls"][0]["function"]["arguments"], "{\"minutes\":25}");
        assert_eq!(m[3]["role"], "tool");
        assert_eq!(m[3]["tool_call_id"], "toolu_1");
        assert_eq!(m[4]["content"], "thanks");
        for p in [Provider::Groq, Provider::OpenRouter, Provider::DeepSeek, Provider::Mistral, Provider::Xai] {
            let b = tool_request(&cfg(p), "s", &history(), &tools(), true, Some("k")).body.unwrap();
            assert_eq!(b["tool_choice"], "none", "{p:?}");
            assert_eq!(b["max_tokens"], 800);
        }

        let resp = r#"{"id":"chatcmpl-1","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_abc","type":"function","function":{"name":"start_timer","arguments":"{\"minutes\": 25}"}},{"id":"call_def","type":"function","function":{"name":"start_timer","arguments":"not json"}}]},"finish_reason":"tool_calls"}]}"#;
        let p = parse_reply(Format::OpenAiChat, resp).unwrap();
        assert_eq!(p.text, "");
        assert_eq!(p.calls.len(), 2);
        assert_eq!(p.calls[0].args, json!({"minutes": 25}));
        assert_eq!(p.calls[1].args, json!({}), "invalid arguments become an empty object");
        assert_eq!(p.stop.as_deref(), Some("tool_use"));
        let p = parse_reply(Format::OpenAiChat, r#"{"choices":[{"message":{"role":"assistant","content":"مرحبا"},"finish_reason":"stop"}]}"#).unwrap();
        assert_eq!((p.text.as_str(), p.calls.len()), ("مرحبا", 0));
        assert!(parse_reply(Format::OpenAiChat, r#"{"error":{"message":"No endpoints found that support tool use","code":404}}"#).is_err());
        assert!(tools_unsupported(404, r#"{"error":{"message":"No endpoints found that support tool use"}}"#));
        assert!(tools_unsupported(400, r#"{"error":"registry.ollama.ai/library/gemma3:latest does not support tools"}"#));
        assert!(!tools_unsupported(401, "tool"));
        assert!(!tools_unsupported(400, "context length exceeded"));
    }

    #[test]
    fn gemini_wire() {
        let r = tool_request(&cfg(Provider::Gemini), "sys", &history(), &tools(), false, Some("AIza"));
        assert_eq!(r.url, "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent");
        assert!(!r.url.contains("AIza"));
        let b = r.body.unwrap();
        let d = &b["tools"][0]["functionDeclarations"][0];
        assert_eq!(d["name"], "start_timer");
        assert!(d["parameters"].get("additionalProperties").is_none(), "Gemini rejects unknown schema keys");
        assert_eq!(d["parameters"]["properties"]["minutes"]["minimum"], 1);
        assert_eq!(b["toolConfig"]["functionCallingConfig"]["mode"], "AUTO");
        let c = b["contents"].as_array().unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!(c[1]["role"], "model");
        assert_eq!(c[1]["parts"][1]["functionCall"]["args"]["minutes"], 25);
        assert_eq!(c[2]["parts"][0]["functionResponse"]["name"], "start_timer");
        assert_eq!(c[2]["parts"][0]["functionResponse"]["response"]["result"], "{\"ok\":true}");
        assert_eq!(c[2]["parts"][1]["text"], "thanks");
        assert_eq!(tool_request(&cfg(Provider::Gemini), "s", &history(), &tools(), true, None).body.unwrap()["toolConfig"]["functionCallingConfig"]["mode"], "NONE");

        let resp = r#"{"candidates":[{"content":{"parts":[{"text":"plan","thought":true},{"functionCall":{"name":"start_timer","args":{"minutes":25}},"thoughtSignature":"abc"}],"role":"model"},"finishReason":"STOP","index":0}],"usageMetadata":{"promptTokenCount":5}}"#;
        let p = parse_reply(Format::Gemini, resp).unwrap();
        assert_eq!(p.text, "");
        assert_eq!(p.calls[0].name, "start_timer");
        assert_eq!(p.calls[0].id, "call_1");
        assert_eq!(p.stop.as_deref(), Some("tool_use"));
        // The thought signature goes back with the turn.
        let again = tool_request(&cfg(Provider::Gemini), "s", &[Turn::User("x".into()), p.turn()], &tools(), false, None).body.unwrap();
        assert_eq!(again["contents"][1]["parts"][1]["thoughtSignature"], "abc");
        let p = parse_reply(Format::Gemini, r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#).unwrap();
        assert_eq!(p.stop.as_deref(), Some("refusal"));
        let s = gemini_schema(&json!({"type": "object", "$schema": "x", "properties": {"q": {"type": ["string", "null"], "default": "a"}}}));
        assert_eq!(s, json!({"type": "object", "properties": {"q": {"type": "string", "nullable": true}}}));
        assert_eq!(gemini_schema(&json!({"type": "object"})), json!({"type": "object", "properties": {}}));
    }

    #[test]
    fn ollama_wire() {
        let r = tool_request(&cfg(Provider::Ollama), "sys", &history(), &tools(), false, None);
        assert_eq!(r.url, "http://localhost:11434/api/chat");
        let b = r.body.unwrap();
        assert_eq!(b["stream"], false);
        assert_eq!(b["tools"][0]["function"]["name"], "start_timer");
        assert_eq!(b["messages"][2]["tool_calls"][0]["function"]["arguments"]["minutes"], 25);
        assert_eq!(b["messages"][3]["role"], "tool");
        assert_eq!(b["messages"][3]["tool_name"], "start_timer");
        assert!(tool_request(&cfg(Provider::Ollama), "s", &history(), &tools(), true, None).body.unwrap().get("tools").is_none());
        let resp = r#"{"model":"qwen2.5","created_at":"2026-11-28T10:00:00Z","message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":"start_timer","arguments":{"minutes":5}}}]},"done":true,"done_reason":"stop"}"#;
        let p = parse_reply(Format::Ollama, resp).unwrap();
        assert_eq!(p.calls, vec![ToolCall { id: "call_1".into(), name: "start_timer".into(), args: json!({"minutes": 5}) }]);
        assert_eq!(p.stop.as_deref(), Some("tool_use"));
        assert!(parse_reply(Format::Ollama, r#"{"error":"model 'x' not found"}"#).is_err());
    }

    #[test]
    fn plain_chat_without_tools() {
        let turns = vec![Turn::User("hi".into())];
        for p in Provider::ALL.into_iter().filter(|p| !p.is_cli()) {
            let mut c = cfg(p);
            if p == Provider::Custom {
                c.base_url = "http://localhost:1234/v1".into();
            }
            let b = tool_request(&c, "s", &turns, &[], false, None).body.unwrap();
            assert!(b.get("tools").is_none() && b.get("tool_choice").is_none() && b.get("toolConfig").is_none(), "{p:?}");
        }
        assert!(supports_tools(Provider::Anthropic, "claude-haiku-5-5"));
        assert!(!supports_tools(Provider::DeepSeek, "deepseek-reasoner"));
        assert!(!supports_tools(Provider::Ollama, "gemma3:4b"));
    }

    #[test]
    fn text_transcript_for_command_line_tools() {
        assert_eq!(transcript("sys", &[Turn::User("hi".into())]), "sys\n\n---\n\nhi");
        let t = transcript("sys", &history());
        assert!(t.starts_with("sys\n\n--- Conversation so far ---\n\nUser:\nStart a 25 minute timer\n"));
        assert!(t.contains("Assistant:\nStarting it.\n{"));
        assert!(t.contains("User:\n{\"ok\":true}"));
        assert!(t.ends_with("Write only that reply."));
    }
}
