//! The live request the notch shows: one at a time, thread-safe, every call from any thread.
//!
//! ```text
//! Idle ─listen()─► Listening ─(silence / release / stop)─► Transcribing ─► Thinking ⇄ Confirm ─► Answer
//!   └──────ask(text)────────────────────────────────────────────────────────┘          └─► Error
//! ```
//!
//! Workers (microphone, whisper, the agent loop) run on their own threads and write here; a
//! newer request, [`cancel`] or [`reset`] bumps the generation so stale workers stop writing.
//! The conversation is kept for follow-ups until [`reset`] (the notch card closes).

use crate::agent::{self, Brain, Conversation, Hands, Limits, Outcome, StepState, Watch};
use crate::capture::Recorder;
use crate::{keys, prompt, quick, speak, vad, EVENT_CHANGED};
use kinora_ai::tools::{Reply, ToolDef, Turn};
use kinora_ai::{Feature, StepError};
use kinora_captions::Lang;
use kinora_shell_core::{runtime, settings};
use parking_lot::{Condvar, Mutex};
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, LazyLock};
use std::time::{Duration, Instant};

/// Where the request is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    Transcribing,
    Thinking,
    /// A risky action waits for the user's Yes / No.
    Confirm,
    Answer,
    Error,
}

/// What the error card offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    /// Settings → Captions.
    DownloadModel,
    /// Settings → AI.
    SetupAi,
}

/// One tool call in the steps list.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    /// [`kinora_agent::describe_call`] (UI language).
    pub title: String,
    pub state: StepState,
    /// The output, for the user, when it was not shared with the AI.
    pub preview: Option<String>,
}

/// What the notch draws.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub phase: Phase,
    /// Microphone level now (RMS, 0..1).
    pub level: f32,
    /// Recent levels, oldest first (the meter).
    pub levels: Vec<f32>,
    /// Listening: milliseconds recorded.
    pub listen_ms: u32,
    /// Push-to-talk key held (silence does not stop).
    pub holding: bool,
    /// Live / final transcript.
    pub heard: String,
    /// The request being answered.
    pub question: String,
    pub steps: Vec<Step>,
    /// Confirm: the action, as a sentence.
    pub confirm: String,
    pub answer: String,
    /// English message (translated by the notch) and detail.
    pub error: String,
    pub detail: String,
    pub fix: Option<Fix>,
    /// A conversation exists (the answer card offers "Ask more").
    pub follow_up: bool,
}

struct State {
    snap: Snapshot,
    gen: u64,
    cancel: Arc<AtomicBool>,
    stop_listen: bool,
    conv: Conversation,
    confirm_answer: Option<bool>,
}

static ST: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State { snap: Snapshot::default(), gen: 0, cancel: Arc::new(AtomicBool::new(false)), stop_listen: false, conv: Conversation::default(), confirm_answer: None }));
static CV: Condvar = Condvar::new();

/// Longest wait for Yes / No.
const CONFIRM_WAIT: Duration = Duration::from_secs(120);
/// Meter history length.
const LEVELS: usize = 28;
/// Whole-request time budget.
const BUDGET: Duration = Duration::from_secs(60);
/// The same for command-line (subscription) providers, which start a process per step.
const CLI_BUDGET: Duration = Duration::from_secs(150);
/// Turns kept for follow-ups.
const KEEP_TURNS: usize = 24;

fn changed() {
    runtime::emit(EVENT_CHANGED, "");
}

/// Current state (for the notch).
pub fn snapshot() -> Snapshot {
    ST.lock().snap.clone()
}

/// A new generation: stops the previous workers. Returns (gen, cancel flag).
fn begin(s: &mut State) -> (u64, Arc<AtomicBool>) {
    s.cancel.store(true, Ordering::SeqCst);
    s.gen += 1;
    s.cancel = Arc::new(AtomicBool::new(false));
    s.stop_listen = false;
    s.confirm_answer = None;
    CV.notify_all();
    (s.gen, s.cancel.clone())
}

fn fail(s: &mut State, msg: &str, detail: &str, fix: Option<Fix>) {
    s.snap.phase = Phase::Error;
    s.snap.error = msg.to_owned();
    s.snap.detail = detail.to_owned();
    s.snap.fix = fix;
}

/// Show an error now (no worker).
fn fail_now(msg: &str, detail: &str, fix: Option<Fix>) {
    let mut s = ST.lock();
    begin(&mut s);
    fail(&mut s, msg, detail, fix);
    drop(s);
    changed();
}

/// Fix to offer for a provider error message.
fn fix_for(msg: &str) -> Option<Fix> {
    (msg.contains("Settings › AI") || msg.contains("Settings → AI")).then_some(Fix::SetupAi)
}

fn speech_lang() -> Lang {
    Lang::from_index(settings::get_int(keys::LANGUAGE, 0))
}

/// Start listening to the default microphone (hotkey, mic button).
pub fn listen() {
    if let Some(m) = crate::provider_missing() {
        fail_now(m, "", Some(Fix::SetupAi));
        return;
    }
    if !crate::has_speech_model() {
        fail_now("No speech model on this PC yet. Download one, or type your request.", "", Some(Fix::DownloadModel));
        return;
    }
    let mut s = ST.lock();
    if s.snap.phase == Phase::Listening {
        return;
    }
    let (gen, cancel) = begin(&mut s);
    speak::stop();
    let keep_conv = s.snap.phase == Phase::Answer || (s.snap.phase == Phase::Idle && s.snap.follow_up);
    if !keep_conv {
        s.conv = Conversation::default();
    }
    s.snap = Snapshot { phase: Phase::Listening, holding: false, follow_up: keep_conv && !s.conv.turns.is_empty(), ..Default::default() };
    drop(s);
    changed();
    if std::thread::Builder::new().name("kinora-assistant-listen".into()).spawn(move || listen_worker(gen, cancel)).is_err() {
        fail_now("Could not open the microphone.", "", None);
    }
}

/// The user is done talking (second tap, key released, Stop button).
pub fn stop_listening() {
    let mut s = ST.lock();
    if s.snap.phase == Phase::Listening {
        s.stop_listen = true;
    }
}

/// Push-to-talk key held (silence does not end the request) or not.
pub fn set_holding(h: bool) {
    ST.lock().snap.holding = h;
}

/// A transcription started during the pause after speech, before the silence rule ends the
/// request. It is the request's transcript while the user has not spoken since
/// (`mark` = the detector's `last_loud_ms` when it started).
struct Early {
    mark: f32,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<Result<(String, String), String>>>>,
}

/// Early transcriptions per request (the user may pause more than once).
const MAX_EARLY: usize = 3;

impl Early {
    fn start(samples: Vec<f32>, lang: Lang, mark: f32, gen: u64) -> Early {
        let cancel = Arc::new(AtomicBool::new(false));
        let result = Arc::new(Mutex::new(None));
        let (c, r) = (cancel.clone(), result.clone());
        let _ = std::thread::Builder::new().name("kinora-assistant-early".into()).spawn(move || {
            let out = kinora_captions::transcribe_samples(&samples, lang, c.clone());
            if !c.load(Ordering::SeqCst) {
                if let Ok((t, _)) = &out {
                    let mut s = ST.lock();
                    if s.gen == gen && s.snap.phase == Phase::Listening && !t.trim().is_empty() {
                        s.snap.heard = t.clone();
                    }
                }
            }
            *r.lock() = Some(out);
        });
        Early { mark, cancel, result }
    }

    /// The transcript, when it is done.
    fn peek(&self) -> Option<String> {
        match &*self.result.lock() {
            Some(Ok((t, _))) => Some(t.clone()),
            _ => None,
        }
    }

    /// Wait for it (or `cancel`); `None` = failed or cancelled.
    fn wait(&self, cancel: &AtomicBool) -> Option<(String, String)> {
        loop {
            if let Some(r) = self.result.lock().as_ref() {
                return r.as_ref().ok().cloned();
            }
            if cancel.load(Ordering::SeqCst) {
                self.cancel.store(true, Ordering::SeqCst);
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn drop_it(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

fn listen_worker(gen: u64, cancel: Arc<AtomicBool>) {
    let hold = ST.lock().snap.holding;
    let rec = match Recorder::start(!hold) {
        Ok(r) => r,
        Err(e) => {
            let mut s = ST.lock();
            if s.gen == gen {
                fail(&mut s, "Could not open the microphone. Check that one is connected and that Windows lets apps use it.", &e, None);
                drop(s);
                changed();
            }
            return;
        }
    };
    // Load the model while the user talks: recognition starts the moment they stop.
    kinora_captions::warm_speech_model();
    let partial_busy = Arc::new(AtomicBool::new(false));
    let mut partial_cancel: Option<Arc<AtomicBool>> = None;
    // How long the last live transcript took (ms). When the model is too slow for live text on
    // this PC, stop running them: they only compete with the final recognition for the CPU.
    let partial_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mut last_partial = Instant::now();
    let lang = speech_lang();
    let quick_on = settings::get_bool(keys::QUICK, true);
    let mut early: Option<Early> = None;
    let mut early_tries = 0usize;
    let stop_partial = |pc: &mut Option<Arc<AtomicBool>>| {
        if let Some(c) = pc.take() {
            c.store(true, Ordering::SeqCst);
        }
    };
    let mut last_meter = Instant::now();
    loop {
        // 20 ms ticks: a quick command can end the request within a tick of being heard.
        std::thread::sleep(Duration::from_millis(20));
        let holding;
        {
            let mut s = ST.lock();
            if s.gen != gen || cancel.load(Ordering::SeqCst) {
                stop_partial(&mut partial_cancel);
                if let Some(e) = &early {
                    e.drop_it();
                }
                return;
            }
            holding = s.snap.holding;
            let lv = rec.level();
            s.snap.level = lv;
            // The meter keeps its 50 ms pace.
            if last_meter.elapsed() >= Duration::from_millis(50) {
                last_meter = Instant::now();
                s.snap.levels.push(lv);
                let n = s.snap.levels.len();
                if n > LEVELS {
                    s.snap.levels.drain(..n - LEVELS);
                }
            }
            s.snap.listen_ms = rec.elapsed_ms() as u32;
            rec.set_auto(!s.snap.holding);
            if s.stop_listen {
                break;
            }
        }
        if rec.auto_stop().is_some() {
            break;
        }
        // Early transcription: whisper starts during the pause, so the words are usually ready
        // when the silence rule ends the request. Speaking again throws that attempt away.
        let mark = rec.last_loud_ms();
        if early.as_ref().is_some_and(|e| e.mark != mark) {
            early.take().unwrap().drop_it();
        }
        if early.is_none() && early_tries < MAX_EARLY && rec.early_ready() {
            early_tries += 1;
            stop_partial(&mut partial_cancel); // give it the CPU
            early = Some(Early::start(rec.samples_16k(), lang, mark, gen));
        }
        // A quick command ("scroll down") needs no long pause: stop as soon as it is heard.
        if quick_on && !holding && rec.quiet_ms() >= vad::QUICK_STOP_MS && early.as_ref().and_then(Early::peek).is_some_and(|t| quick::parse(&t).is_some()) {
            break;
        }
        // A live transcript every ~2 s while the user speaks (one at a time, not during an early
        // one, and only with a model that is loaded, light and fast enough on this PC).
        if early.is_none()
            && rec.heard_speech()
            && last_partial.elapsed() > Duration::from_millis(2000)
            && !partial_busy.load(Ordering::SeqCst)
            && partial_ms.load(Ordering::SeqCst) < 1500
            && kinora_captions::speech_model_warm()
            && kinora_captions::speech_model_light()
        {
            last_partial = Instant::now();
            partial_busy.store(true, Ordering::SeqCst);
            let samples = rec.samples_16k();
            let pc = Arc::new(AtomicBool::new(false));
            partial_cancel = Some(pc.clone());
            let (busy, took) = (partial_busy.clone(), partial_ms.clone());
            let _ = std::thread::Builder::new().name("kinora-assistant-partial".into()).spawn(move || {
                let t0 = Instant::now();
                let r = kinora_captions::transcribe_samples(&samples, lang, pc);
                took.store(t0.elapsed().as_millis() as u64, Ordering::SeqCst);
                if let Ok((t, _)) = r {
                    let mut s = ST.lock();
                    if s.gen == gen && s.snap.phase == Phase::Listening && !t.is_empty() {
                        s.snap.heard = t;
                    }
                }
                busy.store(false, Ordering::SeqCst);
            });
        }
    }
    stop_partial(&mut partial_cancel);
    let heard = rec.heard_speech();
    let ms = rec.elapsed_ms();
    let mark = rec.last_loud_ms();
    let samples = rec.finish();
    // The early transcript is the request's when nothing was said after it started.
    let early = early.filter(|e| {
        let same = e.mark == mark;
        if !same {
            e.drop_it();
        }
        same
    });
    {
        let mut s = ST.lock();
        if s.gen != gen {
            return;
        }
        s.snap.level = 0.0;
        if !heard {
            let msg = if ms < 600.0 { "Hold the shortcut while you speak, or tap it once and talk." } else { "I didn't hear anything. Speak a little closer to the microphone, or type your request." };
            fail(&mut s, msg, "", None);
            drop(s);
            changed();
            return;
        }
        s.snap.phase = Phase::Transcribing;
    }
    changed();
    let ready = early.as_ref().and_then(|e| e.wait(&cancel));
    let result = match ready {
        Some(r) => Ok(r),
        None if cancel.load(Ordering::SeqCst) => return,
        None => kinora_captions::transcribe_samples(&samples, lang, cancel.clone()),
    };
    match result {
        Ok((text, used)) if !text.trim().is_empty() => {
            {
                let mut s = ST.lock();
                if s.gen != gen {
                    return;
                }
                s.snap.heard = text.clone();
            }
            run_request(gen, cancel, text, used);
        }
        Ok(_) => {
            let mut s = ST.lock();
            if s.gen == gen {
                fail(&mut s, "I didn't catch that. Try again, or type your request.", "", None);
                drop(s);
                changed();
            }
        }
        Err(e) => {
            let mut s = ST.lock();
            if s.gen == gen && !cancel.load(Ordering::SeqCst) {
                fail(&mut s, "Speech recognition failed.", &e, None);
                drop(s);
                changed();
            }
        }
    }
}

/// Answer a typed request (notch field, `--ask`, follow-up).
pub fn ask(text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    if let Some(m) = crate::provider_missing() {
        fail_now(m, "", Some(Fix::SetupAi));
        return;
    }
    let (gen, cancel) = {
        let mut s = ST.lock();
        let follow = matches!(s.snap.phase, Phase::Answer | Phase::Error | Phase::Idle) && !s.conv.turns.is_empty();
        if !follow {
            s.conv = Conversation::default();
        }
        begin(&mut s)
    };
    speak::stop();
    let t = text.to_owned();
    let lang = if prompt::is_arabic(&t) { "ar" } else { "" }.to_owned();
    if std::thread::Builder::new().name("kinora-assistant-ask".into()).spawn(move || run_request(gen, cancel, t, lang)).is_err() {
        fail_now("Could not start the request.", "", None);
    }
}

/// Ask the last question again (error card).
pub fn retry() {
    let q = ST.lock().snap.question.clone();
    if !q.is_empty() {
        // Drop the failed turn so the question is not sent twice.
        {
            let mut s = ST.lock();
            if matches!(s.conv.turns.last(), Some(Turn::User(u)) if *u == q) {
                s.conv.turns.pop();
            }
        }
        ask(&q);
    }
}

/// The user's answer to the confirmation card.
pub fn confirm(yes: bool) {
    let mut s = ST.lock();
    if s.snap.phase == Phase::Confirm {
        s.confirm_answer = Some(yes);
        CV.notify_all();
    }
}

/// Stop whatever runs (recording, recognition, the request). The card shows the last state
/// reachable without it (Idle).
pub fn cancel() {
    let mut s = ST.lock();
    begin(&mut s);
    s.snap.phase = Phase::Idle;
    s.snap.level = 0.0;
    s.snap.follow_up = !s.conv.turns.is_empty();
    drop(s);
    speak::stop();
    changed();
}

/// Forget everything (the card closed).
pub fn reset() {
    let mut s = ST.lock();
    begin(&mut s);
    s.conv = Conversation::default();
    s.snap = Snapshot::default();
    drop(s);
    speak::stop();
}

// ---- the request worker ----------------------------------------------------------------------

/// The user's provider, one step per call on a helper thread (so cancel answers at once).
struct RealBrain {
    cfg: kinora_ai::Config,
    cancel: Arc<AtomicBool>,
}

impl Brain for RealBrain {
    fn step(&mut self, system: &str, turns: &[Turn], tools: &[ToolDef], force: bool, timeout: Duration) -> Result<Reply, StepError> {
        let (tx, rx) = mpsc::channel();
        let (cfg, sys, turns, tools, cancel) = (self.cfg.clone(), system.to_owned(), turns.to_vec(), tools.to_vec(), self.cancel.clone());
        std::thread::Builder::new()
            .name("kinora-assistant-llm".into())
            .spawn(move || {
                let _ = tx.send(kinora_ai::chat_tools(&cfg, &sys, &turns, &tools, force, timeout, &cancel));
            })
            .map_err(|e| StepError { msg: "Could not start the request.".into(), detail: e.to_string(), tools_unsupported: false })?;
        let until = Instant::now() + timeout + Duration::from_secs(2);
        loop {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(r) => return r,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(StepError { msg: "The answer was interrupted.".into(), detail: String::new(), tools_unsupported: false }),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.cancel.load(Ordering::SeqCst) || Instant::now() > until {
                        return Err(StepError { msg: "The request was stopped.".into(), detail: String::new(), tools_unsupported: false });
                    }
                }
            }
        }
    }
}

/// Kinora's tool registry.
struct RealHands;

impl Hands for RealHands {
    fn risk(&self, name: &str) -> Option<kinora_agent::Risk> {
        kinora_agent::tool(name).map(|t| t.risk)
    }
    fn describe(&self, name: &str, args: &Value) -> String {
        kinora_agent::describe_call(name, args)
    }
    fn execute(&self, name: &str, args: &Value) -> Result<Value, String> {
        kinora_agent::execute(name, args)
    }
    fn execute_confirmed(&self, name: &str, args: &Value) -> Result<Value, String> {
        kinora_agent::execute_confirmed(name, args)
    }
}

/// Progress and confirmation through the shared state.
struct RealWatch {
    gen: u64,
    cancel: Arc<AtomicBool>,
}

impl Watch for RealWatch {
    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst) || ST.lock().gen != self.gen
    }
    fn step_started(&self, title: &str) -> usize {
        let mut s = ST.lock();
        if s.gen != self.gen {
            return 0;
        }
        s.snap.steps.push(Step { title: title.to_owned(), state: StepState::Running, preview: None });
        s.snap.steps.len() - 1
    }
    fn step_finished(&self, i: usize, state: StepState, preview: Option<String>) {
        let mut s = ST.lock();
        if s.gen != self.gen {
            return;
        }
        if let Some(st) = s.snap.steps.get_mut(i) {
            st.state = state;
            st.preview = preview;
        }
    }
    fn confirm(&self, text: &str) -> Option<bool> {
        // No notch to ask in: never run it.
        if !settings::get_bool("notch.enabled", true) {
            return Some(false);
        }
        let mut s = ST.lock();
        if s.gen != self.gen {
            return None;
        }
        s.snap.phase = Phase::Confirm;
        s.snap.confirm = text.to_owned();
        s.confirm_answer = None;
        runtime::emit(EVENT_CHANGED, "");
        let until = Instant::now() + CONFIRM_WAIT;
        let r = loop {
            if s.gen != self.gen || self.cancel.load(Ordering::SeqCst) {
                break None;
            }
            if let Some(a) = s.confirm_answer.take() {
                break Some(a);
            }
            if Instant::now() >= until {
                break Some(false);
            }
            CV.wait_for(&mut s, Duration::from_millis(200));
        };
        if s.gen == self.gen {
            s.snap.phase = Phase::Thinking;
            s.snap.confirm.clear();
        }
        drop(s);
        changed();
        r
    }
}

/// Local date and time for the prompt ("Saturday 28 November 2026, 14:05").
fn now_text() -> String {
    #[cfg(windows)]
    {
        // SAFETY: plain Win32 call filling a struct.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        format!(
            "{} {} {} {}, {:02}:{:02}",
            DAYS[(t.wDayOfWeek as usize).min(6)],
            t.wDay,
            MONTHS[(t.wMonth.clamp(1, 12) - 1) as usize],
            t.wYear,
            t.wHour,
            t.wMinute
        )
    }
    #[cfg(not(windows))]
    {
        String::new()
    }
}

/// Claude Code (subscription) as the agent: it runs headless with Kinora's MCP server as its
/// only tools (`--allowedTools mcp__kinora`, built-in file / shell / web tools denied). Confirm
/// tools are still confirmed in Kinora: the MCP pipe asks [`confirm_external`].
fn run_claude_mcp(model: &str, conv: &mut Conversation, text: &str, system: &str, watch: &RealWatch, limits: &Limits, cancel: &AtomicBool) -> Outcome {
    use kinora_ai::cli::{self, Cli, CliEvent, Mode};
    let fail = |m: &str, d: &str| Outcome::Failed(StepError { msg: m.to_owned(), detail: d.to_owned(), tools_unsupported: false });
    if let Some(m) = cli::missing(Cli::Claude) {
        return fail(m, Cli::Claude.docs());
    }
    let (Some(program), Ok(exe)) = (cli::locate(Cli::Claude), std::env::current_exe()) else {
        return fail(Cli::Claude.install_msg(), Cli::Claude.docs());
    };
    let work = cli::work_dir().join("assistant");
    let _ = std::fs::create_dir_all(&work);
    let mcp = work.join("kinora-mcp.json");
    if std::fs::write(&mcp, cli::mcp_config(&exe).to_string()).is_err() {
        return fail("Could not start the request.", "mcp config");
    }
    let inv = cli::build(Cli::Claude, &program, model, &Mode::Agent { mcp_config: mcp, max_turns: limits.max_steps as u32 + 1 }, &work);
    conv.turns.push(Turn::User(text.to_owned()));
    let sys = format!("{system}\nKinora's tools are available to you as the MCP tools named mcp__kinora__<tool>. Use only those tools.");
    let prompt = kinora_ai::tools::transcript(&sys, &conv.turns);
    let mut ids: Vec<(String, usize)> = vec![];
    let mut on_line = |l: &str| {
        for e in cli::parse_line(Cli::Claude, l) {
            match e {
                CliEvent::ToolUse { id, name, input } => {
                    let i = watch.step_started(&kinora_agent::describe_call(&name, &input));
                    ids.push((id, i));
                }
                CliEvent::ToolResult { id, is_error } => {
                    if let Some((_, i)) = ids.iter().find(|(x, _)| *x == id) {
                        watch.step_finished(*i, if is_error { StepState::Failed } else { StepState::Done }, None);
                    }
                }
                CliEvent::Text(_) => {}
            }
        }
    };
    let out = cli::run(&inv, &prompt, limits.budget, cancel, &mut on_line);
    if cancel.load(Ordering::SeqCst) || watch.cancelled() {
        return Outcome::Cancelled;
    }
    let out = match out {
        Ok(o) => o,
        Err((m, _)) if m.contains("took too long") => return Outcome::TimedOut,
        Err((m, d)) => return fail(&m, &d),
    };
    let r = cli::parse_output(Cli::Claude, &out, None);
    if r.is_error {
        if r.text == "error_max_turns" {
            return Outcome::Answer(kinora_shell_core::tr("I stopped after the most actions allowed for one request."));
        }
        let m = if cli::looks_signed_out(&r.text) { Cli::Claude.sign_in_msg() } else { "The command-line tool returned an error." };
        return fail(m, &r.text.chars().take(300).collect::<String>());
    }
    conv.turns.push(Turn::Model { text: r.text.clone(), calls: vec![], raw: None });
    Outcome::Answer(r.text.trim().to_owned())
}

/// Ask the user in the notch to allow an action an outside agent (Kinora's MCP server: Claude
/// Code, Claude Desktop…) wants to run. Blocks the calling thread (never the shell thread) for
/// at most a minute; no answer = no. The `services::confirm` provider while the assistant is on.
pub fn confirm_external(title: &str, text: &str) -> bool {
    if runtime::is_shell_thread() || !settings::get_bool("notch.enabled", true) {
        return false;
    }
    let mut s = ST.lock();
    if s.snap.phase == Phase::Confirm {
        return false; // one question at a time
    }
    let gen = s.gen;
    let before = s.snap.phase;
    let had_question = !s.snap.question.is_empty();
    if !had_question {
        s.snap.question = title.to_owned();
    }
    s.snap.phase = Phase::Confirm;
    s.snap.confirm = text.to_owned();
    s.confirm_answer = None;
    drop(s);
    changed();
    let mut s = ST.lock();
    let until = Instant::now() + Duration::from_secs(60);
    let yes = loop {
        if s.gen != gen {
            break false;
        }
        if let Some(a) = s.confirm_answer.take() {
            break a;
        }
        if Instant::now() >= until {
            break false;
        }
        CV.wait_for(&mut s, Duration::from_millis(200));
    };
    if s.gen == gen {
        s.snap.phase = before;
        s.snap.confirm.clear();
        if !had_question {
            s.snap.question.clear();
        }
    }
    drop(s);
    changed();
    yes
}

fn tool_defs() -> Vec<ToolDef> {
    kinora_agent::tools().into_iter().map(|t| ToolDef { name: t.name.to_owned(), description: t.description.to_owned(), schema: t.input_schema }).collect()
}

/// A quick command: its tool runs at once, no AI. False = it needs more than that (a
/// confirmation): the request goes to the AI as usual.
fn run_quick(gen: u64, text: &str, q: &quick::Quick, conv: &mut Conversation) -> bool {
    let title = kinora_agent::describe_call(q.tool, &q.args);
    {
        let mut s = ST.lock();
        if s.gen != gen {
            return true;
        }
        s.snap.steps.push(Step { title: title.clone(), state: StepState::Running, preview: None });
    }
    changed();
    let r = kinora_agent::execute(q.tool, &q.args);
    if matches!(&r, Err(e) if e == kinora_agent::NEEDS_CONFIRMATION) {
        ST.lock().snap.steps.clear();
        return false;
    }
    let mut s = ST.lock();
    if s.gen != gen {
        return true;
    }
    match r {
        Ok(_) => {
            if let Some(st) = s.snap.steps.last_mut() {
                st.state = StepState::Done;
            }
            let done = kinora_shell_core::tr("Done.");
            conv.turns.push(Turn::User(text.to_owned()));
            conv.turns.push(Turn::Model { text: format!("{done} ({title})"), calls: vec![], raw: None });
            conv.trim(KEEP_TURNS);
            s.snap.phase = Phase::Answer;
            s.snap.answer = done;
        }
        Err(e) => {
            if let Some(st) = s.snap.steps.last_mut() {
                st.state = StepState::Failed;
            }
            fail(&mut s, "Kinora could not do that.", &e, None);
        }
    }
    s.conv = std::mem::take(conv);
    s.snap.follow_up = !s.conv.turns.is_empty();
    drop(s);
    changed();
    true
}

fn run_request(gen: u64, cancel: Arc<AtomicBool>, text: String, lang: String) {
    let mut conv = {
        let mut s = ST.lock();
        if s.gen != gen {
            return;
        }
        s.snap.phase = Phase::Thinking;
        s.snap.question = text.clone();
        s.snap.steps.clear();
        s.snap.answer.clear();
        s.snap.error.clear();
        s.snap.detail.clear();
        s.snap.fix = None;
        s.snap.confirm.clear();
        std::mem::take(&mut s.conv)
    };
    changed();
    if settings::get_bool(keys::QUICK, true) {
        if let Some(q) = quick::parse(&text) {
            if run_quick(gen, &text, &q, &mut conv) {
                return;
            }
        }
    }
    let mut cfg = kinora_ai::config(Feature::Assistant);
    cfg.max_tokens = cfg.max_tokens.min(2000);
    let mut brain = RealBrain { cfg, cancel: cancel.clone() };
    let watch = RealWatch { gen, cancel: cancel.clone() };
    let is_cli = brain.cfg.provider.is_cli();
    let claude_mcp = brain.cfg.provider == kinora_ai::Provider::ClaudeCode;
    let limits = Limits {
        max_steps: settings::get_num(keys::MAX_STEPS, 6.0).round().clamp(1.0, 10.0) as usize,
        // A command-line tool starts a new process per step: give it more time.
        budget: if is_cli { CLI_BUDGET } else { BUDGET },
        share_results: settings::get_bool(keys::SEND_RESULTS, true),
    };
    let system = prompt::system(&now_text(), &lang);
    // Claude Code calls Kinora's tools itself through `kinora.exe --mcp` (its output then goes
    // to Claude, so only while results may be shared); everything else uses Kinora's loop.
    let out = if claude_mcp && limits.share_results {
        run_claude_mcp(&brain.cfg.model, &mut conv, &text, &system, &watch, &limits, &cancel)
    } else {
        agent::run(&mut conv, &text, &system, &tool_defs(), &mut brain, &RealHands, &watch, &limits)
    };
    conv.trim(KEEP_TURNS);
    let mut s = ST.lock();
    if s.gen != gen {
        return;
    }
    s.conv = conv;
    s.snap.follow_up = !s.conv.turns.is_empty();
    let mut say = None;
    match out {
        Outcome::Answer(a) => {
            s.snap.phase = Phase::Answer;
            s.snap.answer = a.clone();
            if settings::get_bool(keys::SPEAK, false) && !a.is_empty() {
                say = Some(a);
            }
        }
        Outcome::Cancelled => s.snap.phase = Phase::Idle,
        Outcome::TimedOut => fail(&mut s, "This took longer than a minute, so Kinora stopped it.", "", None),
        Outcome::Failed(e) => {
            let fix = fix_for(&e.msg);
            fail(&mut s, &e.msg, &e.detail, fix);
        }
    }
    let notch_off = !settings::get_bool("notch.enabled", true);
    let shown = (s.snap.answer.clone(), s.snap.error.clone(), s.snap.phase);
    drop(s);
    if let Some(a) = say {
        speak::say(&a, prompt::is_arabic(&a));
    }
    // Without the notch, the answer comes as a Windows notification.
    if notch_off {
        match shown {
            (a, _, Phase::Answer) => kinora_shell_core::services::notify("Kinora", &a),
            (_, e, Phase::Error) => kinora_shell_core::services::notify("Kinora", &kinora_shell_core::tr(&e)),
            _ => {}
        }
    }
    changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_error_offers_settings() {
        assert_eq!(fix_for("Add an API key for the chosen AI provider in Settings › AI."), Some(Fix::SetupAi));
        assert_eq!(fix_for("Rate limit reached."), None);
        assert!(now_text().contains(", "));
    }
}
