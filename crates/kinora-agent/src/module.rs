//! Shell-thread module: serves [`crate::pipe::PIPE_NAME`] while Kinora runs (Settings → Agent →
//! "Let Claude Desktop / Claude Code use Kinora"), the Settings → Agent page (connect Claude,
//! the Confirm-tools switch, the tool list) and the screen-recording state the
//! `record_screen` tool needs (`"kinora.recording"` events).

use std::sync::atomic::{AtomicU8, Ordering};

use kinora_shell_core::runtime::{self, ListenerId, Module};
use kinora_shell_core::settings::{self, button, header, live_note, note, toggle};
use kinora_shell_core::{services, tr, util};

use crate::{keys, pipe, Risk, PAGE};

/// What the screen recorder is doing (from `"kinora.recording"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rec {
    /// Not recording.
    Idle,
    /// Counting down or recording.
    Recording,
    /// Paused.
    Paused,
}

static REC: AtomicU8 = AtomicU8::new(0);

/// The recorder state as last announced.
pub fn recording() -> Rec {
    match REC.load(Ordering::SeqCst) {
        1 => Rec::Recording,
        2 => Rec::Paused,
        _ => Rec::Idle,
    }
}

/// Map a `"kinora.recording"` payload (`"countdown 3"`, `"start 12"`, `"pause"`, `"stop"`,
/// `"cancel"`, `"failed …"`) to the state.
pub fn rec_from_event(p: &str) -> Option<Rec> {
    match p.split_whitespace().next()? {
        "countdown" | "start" | "resume" => Some(Rec::Recording),
        "pause" => Some(Rec::Paused),
        "stop" | "cancel" | "failed" => Some(Rec::Idle),
        _ => None,
    }
}

/// `kinora.exe` path for the snippets.
fn exe() -> String {
    let p = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "kinora.exe".into());
    p.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(p)
}

/// The `claude_desktop_config.json` snippet.
pub fn desktop_config() -> String {
    let v = serde_json::json!({"mcpServers": {"kinora": {"command": exe(), "args": [crate::MCP_ARG]}}});
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

/// The Claude Code command.
pub fn claude_code_command() -> String {
    format!("claude mcp add kinora -- \"{}\" {}", exe(), crate::MCP_ARG)
}

fn copy(text: String) {
    if kinora_bridge::clipboard::set_text(&text) {
        services::notify(&tr("Agent"), &tr("Copied to the clipboard"));
    } else {
        services::notify_important(&tr("Agent"), &tr("Could not use the clipboard"));
    }
}

fn tool_list(risk: Risk) -> String {
    let names: Vec<String> = crate::tools().into_iter().filter(|t| t.risk == risk).map(|t| tr(t.title)).collect();
    names.join(" · ")
}

fn register_page() {
    let mcp_on = || settings::get_bool(keys::MCP, true);
    settings::page(
        PAGE,
        "\u{E99A}",
        64,
        vec![
            header("Use Kinora from Claude Desktop / Claude Code"),
            toggle(keys::MCP, "Let Claude Desktop / Claude Code use Kinora", true)
                .hint("They start kinora.exe --mcp, which talks to this Kinora. Only programs of your Windows account with Kinora's access token can connect"),
            note("Claude Desktop: Settings → Developer → Edit Config, add this to claude_desktop_config.json, then restart Claude Desktop.").visible_if(mcp_on),
            live_note("Claude Desktop config", desktop_config).visible_if(mcp_on),
            button("Copy the Claude Desktop config", || copy(desktop_config())).visible_if(mcp_on),
            note("Claude Code: run this command once in a terminal.").visible_if(mcp_on),
            live_note("Claude Code command", claude_code_command).visible_if(mcp_on),
            button("Copy the Claude Code command", || copy(claude_code_command())).visible_if(mcp_on),
            button("New access token", || match pipe::regenerate_token() {
                Ok(_) => {
                    restart_server();
                    services::notify(&tr("Agent"), &tr("New access token made. Restart Claude Desktop / Claude Code to reconnect."));
                }
                Err(e) => services::notify_important(&tr("Agent"), &e),
            })
            .hint("Disconnects every AI app until it restarts")
            .visible_if(mcp_on),
            header("Permissions"),
            toggle(keys::ALLOW_CONFIRM, "Allow AI tools to change things (Confirm tools)", true)
                .hint("Cleaning up, moving files to the Recycle Bin, ending programs, uninstalling and changing settings. Kinora always asks you on screen first; off = always refused"),
            toggle(keys::COMPUTER_USE, "Let AI tools see and use the screen", false)
                .hint("Reads the controls of the window in front and clicks or types in it for the assistant or Claude. Move the mouse or press any key to take over at once. Clicks on Delete, Send, Pay and similar buttons ask you first; password boxes are never read or typed into"),
            header("Tools"),
            live_note("Reads only", || format!("{}: {}", tr("Reads only"), tool_list(Risk::Read))),
            live_note("Does it at once (easy to undo)", || format!("{}: {}", tr("Does it at once (easy to undo)"), tool_list(Risk::Safe))),
            live_note("Asks you first", || format!("{}: {}", tr("Asks you first"), tool_list(Risk::Confirm))),
        ],
    );
}

thread_local! {
    static SERVER: std::cell::RefCell<Option<pipe::Server>> = const { std::cell::RefCell::new(None) };
}

fn start_server() {
    if !settings::get_bool(keys::MCP, true) || SERVER.with(|s| s.borrow().is_some()) {
        return;
    }
    let tok = match pipe::token() {
        Ok(t) => t,
        Err(e) => {
            util::log(format!("agent: no access token ({e}); the MCP pipe is off"));
            return;
        }
    };
    let s = pipe::Server::start(pipe::PIPE_NAME, tok, pipe::run_call);
    if s.is_none() {
        util::log("agent: could not create the agent pipe");
    }
    SERVER.with(|c| *c.borrow_mut() = s);
}

fn stop_server() {
    if let Some(s) = SERVER.with(|c| c.borrow_mut().take()) {
        s.stop();
    }
}

fn restart_server() {
    // Button actions run on the shell thread (settings::button posts them there).
    runtime::post(|| {
        stop_server();
        start_server();
    });
}

/// The agent module (`"agent"`).
#[derive(Default)]
pub struct AgentModule {
    listener: Option<ListenerId>,
}

impl Module for AgentModule {
    fn id(&self) -> &'static str {
        "agent"
    }
    fn order(&self) -> i32 {
        178
    }
    fn start(&mut self) {
        register_page();
        self.listener = Some(runtime::on("kinora.recording", |p| {
            if let Some(r) = rec_from_event(p) {
                REC.store(r as u8, Ordering::SeqCst);
            }
        }));
        start_server();
    }
    fn stop(&mut self) {
        if let Some(id) = self.listener.take() {
            runtime::off(id);
        }
        stop_server();
    }
    fn on_setting(&mut self, key: &str) {
        if key == keys::MCP || key == settings::ALL {
            if settings::get_bool(keys::MCP, true) {
                start_server();
            } else {
                stop_server();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_events() {
        assert_eq!(rec_from_event("countdown 3"), Some(Rec::Recording));
        assert_eq!(rec_from_event("start 12"), Some(Rec::Recording));
        assert_eq!(rec_from_event("pause"), Some(Rec::Paused));
        assert_eq!(rec_from_event("failed no encoder"), Some(Rec::Idle));
        assert_eq!(rec_from_event(""), None);
    }

    #[test]
    fn snippets() {
        let c: serde_json::Value = serde_json::from_str(&desktop_config()).unwrap();
        assert_eq!(c["mcpServers"]["kinora"]["args"][0], "--mcp");
        assert!(c["mcpServers"]["kinora"]["command"].as_str().unwrap().ends_with(".exe"));
        assert!(claude_code_command().starts_with("claude mcp add kinora -- \""));
        assert!(claude_code_command().ends_with("\" --mcp"));
    }
}
