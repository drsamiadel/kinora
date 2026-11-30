//! A Model Context Protocol server (JSON-RPC 2.0) over any line-based byte stream: the MCP
//! stdio transport (one JSON message per line, UTF-8, no embedded newlines). Capabilities:
//! `tools` only.
//!
//! | Method | Answer |
//! |---|---|
//! | `initialize` | `protocolVersion` (the client's if supported, else [`LATEST`]), `capabilities.tools`, `serverInfo`, `instructions` |
//! | `notifications/initialized`, any notification | nothing |
//! | `ping` | `{}` |
//! | `tools/list` | every [`ToolSpec`](crate::ToolSpec) as an MCP tool (name, title, description, inputSchema, annotations) |
//! | `tools/call` | `{content: [{type: "text", text}], isError}`; the call goes to the [`Backend`] |
//! | anything else | `-32601 Method not found` |
//!
//! Batches (JSON arrays, protocol 2025-03-26) are answered with an array.

use std::io::{BufRead, Write};

use serde_json::{json, Map, Value};

use crate::{Risk, ToolSpec};

/// Newest protocol version spoken.
pub const LATEST: &str = "2025-06-18";
/// Every protocol version this server can speak, newest first.
pub const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];
/// Largest accepted message line (bytes).
pub const MAX_LINE: usize = 4 * 1024 * 1024;

/// Where `tools/call` goes.
pub trait Backend {
    /// Run one tool call (confirmation included) and return its result or a plain error.
    fn call(&self, name: &str, args: &Value) -> Result<Value, String>;
}

impl<F: Fn(&str, &Value) -> Result<Value, String>> Backend for F {
    fn call(&self, name: &str, args: &Value) -> Result<Value, String> {
        self(name, args)
    }
}

/// The MCP description of a tool.
pub fn tool_json(t: &ToolSpec) -> Value {
    let mut desc = t.description.to_owned();
    if t.risk == Risk::Confirm {
        desc.push_str(" Kinora shows the user a confirmation on screen and runs it only after they allow it; the answer may be 'declined by the user'.");
    }
    json!({
        "name": t.name,
        "title": t.title,
        "description": desc,
        "inputSchema": t.input_schema,
        "annotations": {
            "title": t.title,
            "readOnlyHint": t.risk == Risk::Read,
            "destructiveHint": t.risk == Risk::Confirm,
            "idempotentHint": t.risk == Risk::Read,
            "openWorldHint": matches!(t.name, "open_url" | "download" | "download_video" | "listen"),
        }
    })
}

const INSTRUCTIONS: &str = "Kinora is the user's Windows PC toolkit (notch, timers, alarms, tasks, cleaner, downloads, screenshots, screen recording, Quran player, Game Mode, browser focus features). \
Use these tools to act in the user's running Kinora. Read tools are safe. Tools marked destructive ask the user on screen first; never retry a call the user declined. \
Prefer scan_cleaner before run_cleaner and search_files / disk_usage before delete_file.";

fn error(id: Value, code: i64, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}

fn result(id: Value, r: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": r})
}

/// One server session.
pub struct Server<B: Backend> {
    backend: B,
    tools: Vec<ToolSpec>,
    /// The negotiated protocol version (after `initialize`).
    pub version: Option<String>,
}

impl<B: Backend> Server<B> {
    /// A session over `backend` offering every tool.
    pub fn new(backend: B) -> Server<B> {
        Server { backend, tools: crate::tools(), version: None }
    }

    /// Answer one decoded message (`None` for notifications / client responses).
    pub fn handle(&mut self, msg: Value) -> Option<Value> {
        if let Value::Array(batch) = msg {
            if batch.is_empty() {
                return Some(error(Value::Null, -32600, "Invalid Request: empty batch"));
            }
            let out: Vec<Value> = batch.into_iter().filter_map(|m| self.handle_one(m)).collect();
            return (!out.is_empty()).then_some(Value::Array(out));
        }
        self.handle_one(msg)
    }

    fn handle_one(&mut self, msg: Value) -> Option<Value> {
        let Value::Object(m) = msg else {
            return Some(error(Value::Null, -32600, "Invalid Request"));
        };
        let id = m.get("id").cloned();
        // Only string / number ids are valid (null is not allowed in MCP).
        if let Some(i) = &id {
            if !(i.is_string() || i.is_number()) {
                return Some(error(Value::Null, -32600, "Invalid Request: bad id"));
            }
        }
        let Some(method) = m.get("method").and_then(Value::as_str) else {
            // A response to a request of ours (we send none) or garbage.
            return if m.contains_key("result") || m.contains_key("error") { None } else { Some(error(id.unwrap_or(Value::Null), -32600, "Invalid Request")) };
        };
        if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return id.map(|i| error(i, -32600, "Invalid Request: jsonrpc must be \"2.0\""));
        }
        let params = m.get("params").cloned().unwrap_or(Value::Object(Map::new()));
        let Some(id) = id else {
            // Notifications (`notifications/initialized`, `notifications/cancelled`, …): no answer.
            return None;
        };
        Some(match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or(LATEST);
                let v = VERSIONS.iter().copied().find(|v| *v == asked).unwrap_or(LATEST);
                self.version = Some(v.to_owned());
                result(
                    id,
                    json!({
                        "protocolVersion": v,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "kinora", "title": "Kinora", "version": env!("CARGO_PKG_VERSION")},
                        "instructions": INSTRUCTIONS,
                    }),
                )
            }
            "ping" => result(id, json!({})),
            "tools/list" => result(id, json!({"tools": self.tools.iter().map(tool_json).collect::<Vec<_>>()})),
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(error(id, -32602, "Invalid params: name is required"));
                };
                if !self.tools.iter().any(|t| t.name == name) {
                    return Some(error(id, -32602, &format!("Unknown tool: {name}")));
                }
                let args = params.get("arguments").cloned().unwrap_or(Value::Object(Map::new()));
                match self.backend.call(name, &args) {
                    Ok(v) => {
                        let text = serde_json::to_string(&v).unwrap_or_else(|_| "{}".into());
                        result(id, json!({"content": [{"type": "text", "text": text}], "isError": false}))
                    }
                    Err(e) => result(id, json!({"content": [{"type": "text", "text": e}], "isError": true})),
                }
            }
            "resources/list" => result(id, json!({"resources": []})),
            "prompts/list" => result(id, json!({"prompts": []})),
            other => error(id, -32601, &format!("Method not found: {other}")),
        })
    }

    /// Answer one raw line (`None` = nothing to send).
    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        let out = match serde_json::from_str::<Value>(line) {
            Ok(v) => self.handle(v)?,
            Err(e) => error(Value::Null, -32700, &format!("Parse error: {e}")),
        };
        // serde_json never emits raw newlines inside strings: one message per line.
        Some(serde_json::to_string(&out).unwrap_or_default())
    }
}

/// Serve until `input` ends: read a line, write the answer line, flush.
pub fn serve(mut input: impl BufRead, mut output: impl Write, backend: impl Backend) -> std::io::Result<()> {
    let mut server = Server::new(backend);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        // Bounded line read (a huge line is answered with an error and skipped).
        let mut too_long = false;
        loop {
            let chunk = input.fill_buf()?;
            if chunk.is_empty() {
                break;
            }
            match chunk.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    if !too_long {
                        buf.extend_from_slice(&chunk[..i]);
                    }
                    input.consume(i + 1);
                    break;
                }
                None => {
                    let n = chunk.len();
                    if !too_long {
                        buf.extend_from_slice(chunk);
                    }
                    input.consume(n);
                }
            }
            if buf.len() > MAX_LINE {
                too_long = true;
                buf.clear();
            }
        }
        if buf.is_empty() && !too_long && input.fill_buf()?.is_empty() {
            return Ok(());
        }
        let answer = if too_long {
            Some(serde_json::to_string(&error(Value::Null, -32700, "Parse error: message too large")).unwrap_or_default())
        } else {
            server.handle_line(&String::from_utf8_lossy(&buf))
        };
        if let Some(a) = answer {
            output.write_all(a.as_bytes())?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn backend(name: &str, args: &Value) -> Result<Value, String> {
        match name {
            "start_timer" => Ok(json!({"minutes": args["minutes"]})),
            "delete_file" => Err(crate::DECLINED.into()),
            _ => Err("nope".into()),
        }
    }

    fn lines(out: &[u8]) -> Vec<Value> {
        String::from_utf8(out.to_vec()).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn roundtrip_over_streams() {
        let input = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": "c", "method": "tools/call", "params": {"name": "start_timer", "arguments": {"minutes": 25}}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "delete_file", "arguments": {"path": "C:\\x"}}}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "no_such_tool"}}),
            json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}),
            json!({"jsonrpc": "2.0", "id": 7, "method": "sampling/createMessage"}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n")
            + "\n\nnot json\n";
        let mut out = Vec::new();
        serve(Cursor::new(input.into_bytes()), &mut out, backend).unwrap();
        let r = lines(&out);
        assert_eq!(r.len(), 8, "{r:?}"); // the notification and the blank line get no answer
        assert_eq!(r[0]["id"], 1);
        assert_eq!(r[0]["result"]["protocolVersion"], "2025-06-18");
        assert!(r[0]["result"]["capabilities"]["tools"].is_object());
        assert_eq!(r[0]["result"]["serverInfo"]["name"], "kinora");
        let tools = r[1]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), crate::tools().len());
        let del = tools.iter().find(|t| t["name"] == "delete_file").unwrap();
        assert_eq!(del["annotations"]["destructiveHint"], true);
        assert_eq!(del["inputSchema"]["required"][0], "path");
        let st = tools.iter().find(|t| t["name"] == "system_status").unwrap();
        assert_eq!(st["annotations"]["readOnlyHint"], true);
        assert_eq!(r[2]["id"], "c");
        assert_eq!(r[2]["result"]["isError"], false);
        let text: Value = serde_json::from_str(r[2]["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text["minutes"], 25);
        assert_eq!(r[3]["result"]["isError"], true);
        assert_eq!(r[3]["result"]["content"][0]["text"], crate::DECLINED);
        assert_eq!(r[4]["error"]["code"], -32602);
        assert_eq!(r[5]["result"], json!({}));
        assert_eq!(r[6]["error"]["code"], -32601);
        assert_eq!(r[7]["error"]["code"], -32700);
        assert_eq!(r[7]["id"], Value::Null);
    }

    #[test]
    fn version_fallback_and_batches() {
        let mut s = Server::new(backend);
        let r = s.handle(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2024-11-05"}})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2024-11-05");
        let r = s.handle(json!({"jsonrpc": "2.0", "id": 2, "method": "initialize", "params": {"protocolVersion": "1999-01-01"}})).unwrap();
        assert_eq!(r["result"]["protocolVersion"], LATEST);
        let r = s.handle(json!([{"jsonrpc": "2.0", "id": 3, "method": "ping"}, {"jsonrpc": "2.0", "method": "notifications/cancelled"}])).unwrap();
        assert_eq!(r.as_array().unwrap().len(), 1);
        assert!(s.handle(json!({"jsonrpc": "2.0", "id": 9, "result": {}})).is_none());
        assert_eq!(s.handle(json!({"jsonrpc": "2.0", "id": null, "method": "ping"})).unwrap()["error"]["code"], -32600);
        assert_eq!(s.handle(json!({"jsonrpc": "1.0", "id": 1, "method": "ping"})).unwrap()["error"]["code"], -32600);
        assert_eq!(s.handle(json!(5)).unwrap()["error"]["code"], -32600);
    }

    #[test]
    fn huge_line_is_refused() {
        let big = format!("{}\n{}\n", "x".repeat(MAX_LINE + 10), json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}));
        let mut out = Vec::new();
        serve(Cursor::new(big.into_bytes()), &mut out, backend).unwrap();
        let r = lines(&out);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["error"]["code"], -32700);
        assert_eq!(r[1]["id"], 1);
    }
}
