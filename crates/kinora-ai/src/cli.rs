//! Subscription providers: the official command-line tools that sign in with the user's own
//! subscription — **Claude Code** (Claude Pro / Max), **Codex CLI** (ChatGPT) and **Gemini CLI**
//! (Google account). Kinora never reads their sessions or cookies and never installs them: it
//! finds the installed tool, runs it headless (no window, below-normal priority, time limit),
//! writes the prompt to its stdin and parses its JSON output.
//!
//! | CLI | Command line | Output |
//! |---|---|---|
//! | `claude` | `-p --output-format json` (plain) / `stream-json --verbose` + `--mcp-config` (assistant) | `{"type":"result","result":…,"is_error":…}`, stream lines `assistant` / `user` / `result` |
//! | `codex` | `exec --json --skip-git-repo-check --sandbox read-only --output-last-message <file> -` | JSON lines (`item.completed` `agent_message`, `error`), the last-message file |
//! | `gemini` | `--output-format json` (prompt on stdin) | `{"response":…,"error":…}` (plain text from older versions) |
//!
//! The assistant with Claude Code lets Claude call Kinora's tools itself through `kinora.exe
//! --mcp` (only `mcp__kinora` tools allowed; Kinora's MCP server still asks the user before any
//! Confirm tool). Codex and Gemini use Kinora's own tool loop with the JSON-in-text protocol.
//! Pure parts (search dirs, command lines, parsing) are unit-tested; nothing here runs in tests.

use crate::provider::Provider;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// One of the supported CLIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cli {
    Claude,
    Codex,
    Gemini,
}

impl Cli {
    pub fn of(p: Provider) -> Option<Cli> {
        match p {
            Provider::ClaudeCode => Some(Cli::Claude),
            Provider::Codex => Some(Cli::Codex),
            Provider::GeminiCli => Some(Cli::Gemini),
            _ => None,
        }
    }
    /// Command name.
    pub fn command(self) -> &'static str {
        match self {
            Cli::Claude => "claude",
            Cli::Codex => "codex",
            Cli::Gemini => "gemini",
        }
    }
    /// English product name.
    pub fn product(self) -> &'static str {
        match self {
            Cli::Claude => "Claude Code",
            Cli::Codex => "Codex CLI",
            Cli::Gemini => "Gemini CLI",
        }
    }
    /// Where to read how to install it.
    pub fn docs(self) -> &'static str {
        match self {
            Cli::Claude => "https://docs.claude.com/en/docs/claude-code",
            Cli::Codex => "https://github.com/openai/codex",
            Cli::Gemini => "https://github.com/google-gemini/gemini-cli",
        }
    }
    /// English message when it is missing.
    pub fn install_msg(self) -> &'static str {
        match self {
            Cli::Claude => "Install Claude Code and sign in once with `claude`.",
            Cli::Codex => "Install Codex CLI and sign in once with `codex login`.",
            Cli::Gemini => "Install Gemini CLI and sign in once with `gemini`.",
        }
    }
    /// English message when it is installed but not signed in.
    pub fn sign_in_msg(self) -> &'static str {
        match self {
            Cli::Claude => "Sign in to Claude Code first: open a terminal, run `claude` and log in.",
            Cli::Codex => "Sign in to Codex CLI first: open a terminal and run `codex login`.",
            Cli::Gemini => "Sign in to Gemini CLI first: open a terminal, run `gemini` and sign in with Google.",
        }
    }
    /// Files the CLI keeps its sign-in in (relative to the user profile), any of them = signed in.
    fn auth_files(self) -> &'static [&'static str] {
        match self {
            Cli::Claude => &[r".claude\.credentials.json"],
            Cli::Codex => &[r".codex\auth.json"],
            Cli::Gemini => &[r".gemini\oauth_creds.json", r".gemini\google_accounts.json"],
        }
    }
    /// Environment variables that also sign the CLI in.
    fn auth_env(self) -> &'static [&'static str] {
        match self {
            Cli::Claude => &["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"],
            Cli::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY"],
            Cli::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        }
    }
}

/// Is the CLI usable?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    SignedOut,
    Ready,
}

/// Executable names to look for (native exe first, then npm's `.cmd` shim).
pub fn exe_names(cli: Cli) -> Vec<String> {
    let c = cli.command();
    if cfg!(windows) {
        vec![format!("{c}.exe"), format!("{c}.cmd"), c.to_owned()]
    } else {
        vec![c.to_owned()]
    }
}

/// The user's home folder.
fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Folders to search: the ffmpeg search of `kinora-project` (exe folder, PATH, registry PATH,
/// WinGet links / packages, scoop, chocolatey) plus where these CLIs install themselves.
pub fn search_dirs(cli: Cli) -> Vec<PathBuf> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut dirs = vec![];
    // macOS / Linux: the native installers, npm / bun / Volta / nvm global bins, Homebrew.
    #[cfg(not(windows))]
    if let Some(h) = home() {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".claude/local"));
        dirs.push(h.join(".bun/bin"));
        dirs.push(h.join(".npm-global/bin"));
        dirs.push(h.join(".volta/bin"));
        let mut nvm: Vec<PathBuf> = std::fs::read_dir(h.join(".nvm/versions/node")).into_iter().flatten().flatten().map(|e| e.path().join("bin")).collect();
        nvm.sort();
        nvm.reverse();
        dirs.extend(nvm);
        dirs.push(PathBuf::from("/opt/homebrew/bin"));
        dirs.push(PathBuf::from("/usr/local/bin"));
    }
    if let Some(u) = env("USERPROFILE") {
        dirs.push(u.join(r".local\bin")); // Claude Code's native installer
        dirs.push(u.join(r".claude\local")); // its older local install
        dirs.push(u.join(r".bun\bin"));
    }
    if let Some(a) = env("APPDATA") {
        dirs.push(a.join("npm")); // npm -g
    }
    if let Some(l) = env("LOCALAPPDATA") {
        dirs.push(l.join(r"Programs\claude"));
        dirs.push(l.join(r"pnpm"));
        dirs.push(l.join(r"Volta\bin"));
    }
    if let Some(p) = env("ProgramFiles") {
        dirs.push(p.join("nodejs"));
    }
    dirs.extend(kinora_project::tools::candidate_dirs(cli.command()));
    dirs
}

static FOUND: Mutex<Vec<(Cli, PathBuf)>> = Mutex::new(Vec::new());
static STATUS: Mutex<Vec<(Cli, Status, Instant)>> = Mutex::new(Vec::new());

/// The installed CLI, if any (hits cached; a miss searches again next time).
pub fn locate(cli: Cli) -> Option<PathBuf> {
    if let Some(p) = FOUND.lock().iter().find(|(c, p)| *c == cli && p.is_file()).map(|(_, p)| p.clone()) {
        return Some(p);
    }
    let dirs = search_dirs(cli);
    let found = exe_names(cli).iter().find_map(|n| kinora_project::tools::search(n, &dirs)).filter(|p| !cfg!(windows) || p.extension().is_some());
    if let Some(p) = &found {
        FOUND.lock().push((cli, p.clone()));
    }
    found
}

/// Signed in, by the CLI's own sign-in file or environment (no process started).
fn signed_in(cli: Cli) -> bool {
    if cli.auth_env().iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty())) {
        return true;
    }
    let Some(home) = home() else { return false };
    if cli.auth_files().iter().any(|f| home.join(f).is_file()) {
        return true;
    }
    // Claude Code may keep the account in ~/.claude.json only.
    cli == Cli::Claude && std::fs::read_to_string(home.join(".claude.json")).is_ok_and(|s| s.contains("\"oauthAccount\""))
}

/// Status, cached for 10 s (cheap enough to call while painting).
pub fn status(cli: Cli) -> Status {
    if let Some(s) = STATUS.lock().iter().find(|(c, _, t)| *c == cli && t.elapsed() < Duration::from_secs(10)).map(|x| x.1) {
        return s;
    }
    let s = match locate(cli) {
        None => Status::NotInstalled,
        Some(_) if signed_in(cli) => Status::Ready,
        Some(_) => Status::SignedOut,
    };
    let mut st = STATUS.lock();
    st.retain(|(c, _, _)| *c != cli);
    st.push((cli, s, Instant::now()));
    s
}

/// English status line for Settings ("Claude Code: signed in").
pub fn status_line(cli: Cli) -> String {
    match status(cli) {
        Status::Ready => format!("{}: signed in", cli.product()),
        Status::SignedOut => format!("{}: installed, sign in first", cli.product()),
        Status::NotInstalled => format!("{}: not installed", cli.product()),
    }
}

/// What is missing before the CLI can be used (English), `None` = ready.
pub fn missing(cli: Cli) -> Option<&'static str> {
    match status(cli) {
        Status::Ready => None,
        Status::SignedOut => Some(cli.sign_in_msg()),
        Status::NotInstalled => Some(cli.install_msg()),
    }
}

/// How the CLI runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// A plain answer, no tools.
    Plain,
    /// Claude Code with Kinora's tools through `kinora.exe --mcp` (config file written by the caller).
    Agent { mcp_config: PathBuf, max_turns: u32 },
}

/// A ready command line (the prompt goes to stdin).
#[derive(Clone, Debug, PartialEq)]
pub struct Invocation {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Codex writes its final message here.
    pub last_message: Option<PathBuf>,
}

/// `model` "default" / empty = the CLI's own choice.
fn model_arg(model: &str) -> Option<&str> {
    let m = model.trim();
    (!m.is_empty() && !m.eq_ignore_ascii_case("default")).then_some(m)
}

/// Built-in tools Claude Code must not use from Kinora (files, shell, web).
pub const CLAUDE_DENIED: &str = "Bash,Edit,Write,MultiEdit,NotebookEdit,Read,Glob,Grep,LS,WebFetch,WebSearch,Task,TodoWrite";

/// The command line for one run. `work` is an empty folder (no project files, no CLAUDE.md).
pub fn build(cli: Cli, program: &Path, model: &str, mode: &Mode, work: &Path) -> Invocation {
    let mut a: Vec<String> = vec![];
    let mut last_message = None;
    let s = |x: &str| x.to_owned();
    match cli {
        Cli::Claude => {
            a.push(s("-p"));
            match mode {
                Mode::Plain => {
                    a.extend([s("--output-format"), s("json"), s("--max-turns"), s("1"), s("--strict-mcp-config")]);
                }
                Mode::Agent { mcp_config, max_turns } => {
                    a.extend([s("--output-format"), s("stream-json"), s("--verbose")]);
                    a.extend([s("--mcp-config"), mcp_config.to_string_lossy().into_owned(), s("--strict-mcp-config")]);
                    // Only Kinora's tools run without a prompt; headless mode denies the rest.
                    a.extend([s("--allowedTools"), s("mcp__kinora")]);
                    a.extend([s("--max-turns"), max_turns.to_string()]);
                }
            }
            a.extend([s("--disallowedTools"), s(CLAUDE_DENIED)]);
            if let Some(m) = model_arg(model) {
                a.extend([s("--model"), m.to_owned()]);
            }
        }
        Cli::Codex => {
            let lm = work.join("last-message.txt");
            a.extend([s("exec"), s("--json"), s("--skip-git-repo-check"), s("--sandbox"), s("read-only"), s("--color"), s("never")]);
            a.extend([s("-C"), work.to_string_lossy().into_owned()]);
            a.extend([s("--output-last-message"), lm.to_string_lossy().into_owned()]);
            if let Some(m) = model_arg(model) {
                a.extend([s("-m"), m.to_owned()]);
            }
            a.push(s("-")); // prompt from stdin
            last_message = Some(lm);
        }
        Cli::Gemini => {
            a.extend([s("--output-format"), s("json")]);
            if let Some(m) = model_arg(model) {
                a.extend([s("-m"), m.to_owned()]);
            }
        }
    }
    Invocation { program: program.to_path_buf(), args: a, cwd: work.to_path_buf(), last_message }
}

/// The MCP config handed to Claude Code: Kinora's own MCP server.
pub fn mcp_config(kinora_exe: &Path) -> Value {
    json!({"mcpServers": {"kinora": {"command": kinora_exe.to_string_lossy(), "args": ["--mcp"]}}})
}

/// Progress seen in a streamed run.
#[derive(Clone, Debug, PartialEq)]
pub enum CliEvent {
    /// Text the model wrote.
    Text(String),
    /// A tool call started (`name` without the `mcp__kinora__` prefix).
    ToolUse { id: String, name: String, input: Value },
    /// A tool call ended.
    ToolResult { id: String, is_error: bool },
}

/// The outcome of a run.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CliReply {
    pub text: String,
    pub is_error: bool,
}

fn strip_mcp(name: &str) -> String {
    name.strip_prefix("mcp__kinora__").unwrap_or(name).to_owned()
}

/// Events of one stdout line (Claude `stream-json`, Codex `--json`).
pub fn parse_line(cli: Cli, line: &str) -> Vec<CliEvent> {
    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { return vec![] };
    let mut out = vec![];
    match cli {
        Cli::Claude => match v["type"].as_str().unwrap_or("") {
            "assistant" => {
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    match b["type"].as_str().unwrap_or("") {
                        "text" => out.push(CliEvent::Text(b["text"].as_str().unwrap_or("").to_owned())),
                        "tool_use" => out.push(CliEvent::ToolUse { id: b["id"].as_str().unwrap_or("").to_owned(), name: strip_mcp(b["name"].as_str().unwrap_or("")), input: b["input"].clone() }),
                        _ => {}
                    }
                }
            }
            "user" => {
                for b in v["message"]["content"].as_array().into_iter().flatten() {
                    if b["type"] == "tool_result" {
                        out.push(CliEvent::ToolResult { id: b["tool_use_id"].as_str().unwrap_or("").to_owned(), is_error: b["is_error"].as_bool().unwrap_or(false) });
                    }
                }
            }
            _ => {}
        },
        Cli::Codex => {
            let item = &v["item"];
            match (v["type"].as_str().unwrap_or(""), item["type"].as_str().unwrap_or("")) {
                ("item.completed", "agent_message") => out.push(CliEvent::Text(item["text"].as_str().unwrap_or("").to_owned())),
                ("item.started", "mcp_tool_call") => out.push(CliEvent::ToolUse { id: item["id"].as_str().unwrap_or("").to_owned(), name: item["tool"].as_str().unwrap_or("").to_owned(), input: item["arguments"].clone() }),
                ("item.completed", "mcp_tool_call") => out.push(CliEvent::ToolResult { id: item["id"].as_str().unwrap_or("").to_owned(), is_error: item["status"] == "failed" }),
                _ => {
                    // Older Codex: {"msg": {"type": "agent_message", "message": "…"}}
                    if v["msg"]["type"] == "agent_message" {
                        out.push(CliEvent::Text(v["msg"]["message"].as_str().unwrap_or("").to_owned()));
                    }
                }
            }
        }
        Cli::Gemini => {}
    }
    out
}

/// The final answer from the whole stdout (and Codex's last-message file).
pub fn parse_output(cli: Cli, stdout: &str, last_message: Option<&str>) -> CliReply {
    let lines: Vec<&str> = stdout.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    match cli {
        Cli::Claude => {
            // json: one object; stream-json: the last line is the result.
            for l in lines.iter().rev() {
                if let Ok(v) = serde_json::from_str::<Value>(l) {
                    if v["type"] == "result" {
                        let is_error = v["is_error"].as_bool().unwrap_or(false) || v["subtype"].as_str().is_some_and(|s| s.starts_with("error"));
                        let text = v["result"].as_str().unwrap_or("").to_owned();
                        let text = if text.is_empty() && is_error { v["subtype"].as_str().unwrap_or("error").to_owned() } else { text };
                        return CliReply { text, is_error };
                    }
                }
            }
            CliReply { text: stdout.trim().to_owned(), is_error: true }
        }
        Cli::Codex => {
            let mut text = String::new();
            let mut err = None;
            for l in &lines {
                for e in parse_line(cli, l) {
                    if let CliEvent::Text(t) = e {
                        text = t;
                    }
                }
                if let Ok(v) = serde_json::from_str::<Value>(l) {
                    let t = v["type"].as_str().unwrap_or("");
                    if t == "error" || t == "turn.failed" || v["msg"]["type"] == "error" {
                        err = Some(v["message"].as_str().or(v["error"]["message"].as_str()).or(v["msg"]["message"].as_str()).unwrap_or("error").to_owned());
                    }
                }
            }
            if let Some(m) = last_message.map(str::trim).filter(|m| !m.is_empty()) {
                text = m.to_owned();
            }
            match err {
                Some(e) if text.is_empty() => CliReply { text: e, is_error: true },
                _ => CliReply { is_error: text.is_empty(), text },
            }
        }
        Cli::Gemini => {
            // The JSON object may follow log lines.
            let start = stdout.find('{');
            if let Some(v) = start.and_then(|i| serde_json::from_str::<Value>(stdout[i..].trim()).ok()) {
                if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
                    return CliReply { text: e["message"].as_str().or(e.as_str()).unwrap_or("error").to_owned(), is_error: true };
                }
                if let Some(r) = v["response"].as_str() {
                    return CliReply { text: r.trim().to_owned(), is_error: false };
                }
            }
            CliReply { text: stdout.trim().to_owned(), is_error: stdout.trim().is_empty() }
        }
    }
}

/// A sign-in problem in an error text?
pub fn looks_signed_out(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    ["/login", "not logged in", "log in", "login required", "invalid api key", "please run", "auth method", "unauthorized", "401", "sign in"].iter().any(|k| t.contains(k))
}

/// Why a run failed (English message + detail).
pub type RunError = (String, String);

/// Run the CLI with `stdin` as the prompt; `on_line` sees each stdout line (progress). Stops at
/// `timeout` or when `cancel` is set (the whole process tree is ended).
pub fn run(inv: &Invocation, stdin: &str, timeout: Duration, cancel: &AtomicBool, on_line: &mut dyn FnMut(&str)) -> Result<String, RunError> {
    let _ = std::fs::create_dir_all(&inv.cwd);
    if let Some(lm) = &inv.last_message {
        let _ = std::fs::remove_file(lm);
    }
    let mut cmd = Command::new(&inv.program);
    cmd.args(&inv.args).current_dir(&inv.cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_4000); // no window, below-normal priority
    }
    let mut child = cmd.spawn().map_err(|e| ("Could not start the command-line tool.".to_owned(), e.to_string()))?;
    if let Some(mut si) = child.stdin.take() {
        let text = stdin.to_owned();
        std::thread::spawn(move || {
            let _ = si.write_all(text.as_bytes());
        });
    }
    let mut err_pipe = child.stderr.take();
    let et = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err_pipe.as_mut() {
            let _ = e.by_ref().take(256 * 1024).read_to_string(&mut s);
        }
        s
    });
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let out = child.stdout.take();
    std::thread::spawn(move || {
        if let Some(o) = out {
            for l in BufReader::new(o).lines().map_while(Result::ok) {
                if tx.send(l).is_err() {
                    break;
                }
            }
        }
    });
    let until = Instant::now() + timeout;
    let mut all = String::new();
    let kill = |child: &mut std::process::Child| {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = Command::new("taskkill").args(["/T", "/F", "/PID", &child.id().to_string()]).creation_flags(0x0800_0000).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(l) => {
                on_line(&l);
                if all.len() < 16 * 1024 * 1024 {
                    all.push_str(&l);
                    all.push('\n');
                }
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
        if cancel.load(Ordering::SeqCst) {
            kill(&mut child);
            return Err(("The request was stopped.".into(), String::new()));
        }
        if Instant::now() > until {
            kill(&mut child);
            return Err(("The command-line tool took too long and was stopped.".into(), String::new()));
        }
    }
    // stdout closed: wait for the exit (briefly).
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                kill(&mut child);
                break None;
            }
        }
    };
    let err = et.join().unwrap_or_default();
    if all.trim().is_empty() && !status.is_some_and(|s| s.success()) {
        let detail: String = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(300).collect();
        return Err(("The command-line tool failed.".into(), detail));
    }
    Ok(all)
}

/// An empty work folder for runs (`%TEMP%\kinora-ai-cli`).
pub fn work_dir() -> PathBuf {
    std::env::temp_dir().join("kinora-ai-cli")
}

/// One plain completion: `prompt` in, the answer out (blocking; call from a worker thread).
/// `on_text` gets text as the CLI streams it (Claude: per message).
pub fn complete(cli: Cli, model: &str, prompt: &str, timeout: Duration, cancel: &AtomicBool) -> Result<String, RunError> {
    if let Some(m) = missing(cli) {
        return Err((m.to_owned(), String::new()));
    }
    let program = locate(cli).ok_or_else(|| (cli.install_msg().to_owned(), String::new()))?;
    let inv = build(cli, &program, model, &Mode::Plain, &work_dir());
    let out = run(&inv, prompt, timeout, cancel, &mut |_| {})?;
    let lm = inv.last_message.as_ref().and_then(|p| std::fs::read_to_string(p).ok());
    let r = parse_output(cli, &out, lm.as_deref());
    if r.is_error {
        let msg = if looks_signed_out(&r.text) { cli.sign_in_msg() } else { "The command-line tool returned an error." };
        return Err((msg.to_owned(), r.text.chars().take(300).collect()));
    }
    Ok(r.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_map_to_clis() {
        assert_eq!(Cli::of(Provider::ClaudeCode), Some(Cli::Claude));
        assert_eq!(Cli::of(Provider::Codex), Some(Cli::Codex));
        assert_eq!(Cli::of(Provider::GeminiCli), Some(Cli::Gemini));
        assert_eq!(Cli::of(Provider::Anthropic), None);
        if cfg!(windows) {
            assert_eq!(exe_names(Cli::Claude), vec!["claude.exe", "claude.cmd", "claude"]);
            let d = search_dirs(Cli::Codex);
            assert!(d.iter().any(|p| p.ends_with("npm")));
        } else {
            assert_eq!(exe_names(Cli::Claude), vec!["claude"]);
            let d = search_dirs(Cli::Codex);
            assert!(d.iter().any(|p| p.ends_with(".local/bin")) && d.iter().any(|p| p.ends_with("/opt/homebrew/bin")));
        }
    }

    // Windows paths in the expected command lines.
    #[cfg(windows)]
    #[test]
    fn claude_command_lines() {
        let w = Path::new(r"C:\Temp\kinora-ai-cli");
        let p = Path::new(r"C:\Users\u\.local\bin\claude.exe");
        let i = build(Cli::Claude, p, "default", &Mode::Plain, w);
        assert_eq!(i.args[..3], ["-p", "--output-format", "json"]);
        assert!(!i.args.contains(&"--model".to_string()));
        assert!(i.args.contains(&"--disallowedTools".to_string()) && i.args.contains(&CLAUDE_DENIED.to_string()));
        assert!(!i.args.iter().any(|a| a.contains("bypass") || a.contains("dangerously")), "never skip permissions");
        let i = build(Cli::Claude, p, "sonnet", &Mode::Agent { mcp_config: w.join("mcp.json"), max_turns: 7 }, w);
        let s = i.args.join(" ");
        assert!(s.contains("--output-format stream-json --verbose"));
        assert!(s.contains(r"--mcp-config C:\Temp\kinora-ai-cli\mcp.json --strict-mcp-config"));
        assert!(s.contains("--allowedTools mcp__kinora"));
        assert!(s.contains("--max-turns 7") && s.ends_with("--model sonnet"));
        assert_eq!(i.cwd, w);
        let c = mcp_config(Path::new(r"C:\Kinora\kinora.exe"));
        assert_eq!(c["mcpServers"]["kinora"]["command"], r"C:\Kinora\kinora.exe");
        assert_eq!(c["mcpServers"]["kinora"]["args"][0], "--mcp");
    }

    #[cfg(windows)]
    #[test]
    fn codex_and_gemini_command_lines() {
        let w = Path::new(r"C:\Temp\w");
        let i = build(Cli::Codex, Path::new(r"C:\npm\codex.cmd"), "gpt-5", &Mode::Plain, w);
        let s = i.args.join(" ");
        assert!(s.starts_with("exec --json --skip-git-repo-check --sandbox read-only"));
        assert!(s.contains(r"--output-last-message C:\Temp\w\last-message.txt") && s.contains("-m gpt-5"));
        assert_eq!(i.args.last().map(String::as_str), Some("-"));
        assert_eq!(i.last_message.as_deref(), Some(w.join("last-message.txt").as_path()));
        let i = build(Cli::Gemini, Path::new("gemini.cmd"), "", &Mode::Plain, w);
        assert_eq!(i.args, vec!["--output-format", "json"]);
        assert!(!i.args.iter().any(|a| a == "--yolo"));
    }

    #[test]
    fn parses_claude_output() {
        let j = r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":2100,"num_turns":1,"result":"Hello from Claude","session_id":"s1","total_cost_usd":0}"#;
        assert_eq!(parse_output(Cli::Claude, j, None), CliReply { text: "Hello from Claude".into(), is_error: false });
        let stream = [
            r#"{"type":"system","subtype":"init","session_id":"s1","tools":["mcp__kinora__start_timer"],"mcp_servers":[{"name":"kinora","status":"connected"}]}"#,
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"text","text":"Starting it."},{"type":"tool_use","id":"toolu_1","name":"mcp__kinora__start_timer","input":{"minutes":25}}]},"session_id":"s1"}"#,
            r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":[{"type":"text","text":"{\"ok\":true}"}],"is_error":false}]},"session_id":"s1"}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Your 25-minute timer is running."}]}}"#,
            r#"{"type":"result","subtype":"success","is_error":false,"result":"Your 25-minute timer is running.","num_turns":2}"#,
        ];
        assert_eq!(parse_line(Cli::Claude, stream[1]), vec![CliEvent::Text("Starting it.".into()), CliEvent::ToolUse { id: "toolu_1".into(), name: "start_timer".into(), input: json!({"minutes": 25}) }]);
        assert_eq!(parse_line(Cli::Claude, stream[2]), vec![CliEvent::ToolResult { id: "toolu_1".into(), is_error: false }]);
        assert!(parse_line(Cli::Claude, stream[0]).is_empty());
        assert_eq!(parse_output(Cli::Claude, &stream.join("\n"), None).text, "Your 25-minute timer is running.");
        let bad = r#"{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key · Please run /login"}"#;
        let r = parse_output(Cli::Claude, bad, None);
        assert!(r.is_error && looks_signed_out(&r.text));
        let maxed = r#"{"type":"result","subtype":"error_max_turns","is_error":false,"num_turns":7}"#;
        assert_eq!(parse_output(Cli::Claude, maxed, None), CliReply { text: "error_max_turns".into(), is_error: true });
        assert!(parse_output(Cli::Claude, "not json", None).is_error);
    }

    #[test]
    fn parses_codex_and_gemini_output() {
        let c = [
            r#"{"type":"thread.started","thread_id":"t1"}"#,
            r#"{"type":"turn.started"}"#,
            r#"{"type":"item.completed","item":{"id":"item_0","type":"reasoning","text":"thinking"}}"#,
            r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"{\"answer\": \"Hi\"}"}}"#,
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}"#,
        ]
        .join("\n");
        assert_eq!(parse_output(Cli::Codex, &c, None), CliReply { text: "{\"answer\": \"Hi\"}".into(), is_error: false });
        assert_eq!(parse_output(Cli::Codex, &c, Some("from file\n")).text, "from file");
        let old = r#"{"id":"0","msg":{"type":"agent_message","message":"old style"}}"#;
        assert_eq!(parse_output(Cli::Codex, old, None).text, "old style");
        let e = r#"{"type":"error","message":"stream error: 401 Unauthorized"}"#;
        let r = parse_output(Cli::Codex, e, None);
        assert!(r.is_error && looks_signed_out(&r.text));
        let g = "Loaded cached credentials.\n{\n  \"response\": \"مرحبا\",\n  \"stats\": {\"models\": {}}\n}";
        assert_eq!(parse_output(Cli::Gemini, g, None), CliReply { text: "مرحبا".into(), is_error: false });
        let ge = r#"{"error": {"type": "Error", "message": "Please set an Auth method", "code": 41}}"#;
        assert!(parse_output(Cli::Gemini, ge, None).is_error);
        assert_eq!(parse_output(Cli::Gemini, "plain answer\n", None).text, "plain answer");
    }
}
