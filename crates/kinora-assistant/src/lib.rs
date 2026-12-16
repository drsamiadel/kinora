//! # kinora-assistant
//!
//! Kinora's assistant: it **listens** (Arabic + English) or reads typed text and **uses Kinora**
//! through the agent tools of `kinora-agent`, with the AI provider the user chose in
//! Settings → AI (`kinora-ai`, [`kinora_ai::Feature::Assistant`]).
//!
//! | Module | What |
//! |---|---|
//! | [`capture`] | default microphone (cpal), live level, 16 kHz mono for whisper |
//! | [`vad`] | when to stop: 1.2 s of quiet after speech, nothing said for 8 s, 30 s at most; when an early transcription may start |
//! | [`quick`] | quick commands ("scroll down", "تايمر ٥ دقايق") mapped straight to a tool, no AI |
//! | [`agent`] | the tool-calling loop (max steps, 60 s budget, cancel, confirmation gate), behind traits |
//! | [`prompt`] | system prompt, JSON-in-text protocol for models without tools, result fences |
//! | [`session`] | the live request: phases, steps, confirmation, answer (what the notch shows) |
//! | [`speak`] | optional "Read answers aloud" (Windows SAPI) |
//!
//! **Speech to text is offline**: whisper through `kinora-captions` with the model the user
//! downloaded in Settings → Captions (Small or Base preferred). Without a model the notch says so;
//! typed requests still work. Whisper starts during the pause after speech (an early
//! transcription, kept when the user does not speak again), and a request whose transcript is a
//! quick command ends after a short pause and runs without the AI.
//!
//! **Safety**: [`kinora_agent::Risk::Confirm`] tools run only after the user pressed Yes in the
//! notch card showing [`kinora_agent::describe_call`]; tool output is fenced and labelled as data
//! (never instructions), and with "Send results to the AI" off only ok / failed goes back to the
//! model. Nothing is sent anywhere unless a provider is configured.
//!
//! Triggers: the hotkey `assistant.hotkey` (Win+Alt+Space: hold to talk, or tap to start and tap
//! again to stop — `assistant.pushToTalk`), the notch's mic button / "Ask Kinora…" field / quick
//! action `"assistant"`, and `kinora.exe --ask "<text>"` ([`take_cli`], [`ask_external`]).
//!
//! Events emitted (any thread, for the notch): [`EVENT_OPEN`] (`"listen"` / `"ask"`: show the
//! card) and [`EVENT_CHANGED`] (a phase changed: an answer, an error or a confirmation is
//! waiting).
//!
//! Settings page "Assistant" (`assistant.*`): `enabled` (on), `hotkey`, `pushToTalk` (0 hold or
//! tap, 1 hold, 2 tap / tap), `language` (0 auto, 1 Arabic, 2 English), `sendResults` (on),
//! `speak` (off), `maxSteps` (6), `quick` (on).
// The assistant runs the agent tools (kinora-agent), which are Windows-only for now.
#![cfg(windows)]

pub mod agent;
pub mod capture;
pub mod prompt;
pub mod quick;
pub mod session;
pub mod speak;
pub mod vad;
pub mod wake;

pub use session::{ask, cancel, confirm, confirm_external, listen, reset, retry, set_holding, snapshot, stop_listening, Fix, Phase, Snapshot, Step};

use kinora_shell_core::settings::{self, button, choice, header, hotkey, live_note, note, slider, toggle};
use kinora_shell_core::{hotkeys, runtime, Module};
use std::cell::Cell;
use std::time::Instant;

/// Settings keys.
pub mod keys {
    pub const ENABLED: &str = "assistant.enabled";
    pub const HOTKEY: &str = "assistant.hotkey";
    /// 0 hold or tap, 1 hold only, 2 tap to start / tap to stop.
    pub const PUSH_TO_TALK: &str = "assistant.pushToTalk";
    /// 0 auto, 1 Arabic, 2 English.
    pub const LANGUAGE: &str = "assistant.language";
    pub const SEND_RESULTS: &str = "assistant.sendResults";
    pub const SPEAK: &str = "assistant.speak";
    pub const MAX_STEPS: &str = "assistant.maxSteps";
    /// Say "Kinora" to start talking (off).
    pub const WAKE: &str = "assistant.wake";
    /// Quick commands ("scroll down", "تايمر ٥ دقايق") run at once without the AI (default on).
    pub const QUICK: &str = "assistant.quick";
}

/// Settings page title.
pub const PAGE: &str = "Assistant";
/// Default hotkey.
pub const DEFAULT_HOTKEY: &str = "Win+Alt+Space";
/// Show the assistant card (payload `"listen"`, `"ask"` or `"show"`).
pub const EVENT_OPEN: &str = "assistant.open";
/// The session changed phase.
pub const EVENT_CHANGED: &str = "assistant.changed";
/// Command-line switch: `kinora.exe --ask "<text>"`.
pub const ASK_ARG: &str = "--ask";

/// Is the assistant on (Settings → Assistant)?
pub fn enabled() -> bool {
    settings::get_bool(keys::ENABLED, true)
}

/// Is a speech model downloaded (else only typed requests work)?
pub fn has_speech_model() -> bool {
    kinora_captions::speech_model().is_some()
}

/// Can requests be sent (provider configured)? `Some(English message)` when not.
pub fn provider_missing() -> Option<&'static str> {
    kinora_ai::missing(kinora_ai::Feature::Assistant).map(|_| "Set up an AI provider in Settings → AI.")
}

/// Take `--ask <text>` / `--ask=<text>` out of the command line.
pub fn take_cli(args: Vec<String>) -> (Vec<String>, Option<String>) {
    let mut rest = Vec::with_capacity(args.len());
    let mut text = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let v = if a == ASK_ARG {
            it.next()
        } else if let Some(v) = a.strip_prefix("--ask=") {
            Some(v.to_owned())
        } else {
            rest.push(a);
            continue;
        };
        if let Some(v) = v {
            let v: String = v.trim().trim_matches('"').chars().filter(|c| !c.is_control() || *c == '\n').take(2000).collect();
            if text.is_none() && !v.trim().is_empty() {
                text = Some(v.trim().to_owned());
            }
        }
    }
    (rest, text)
}

/// A request from outside the notch (`--ask`, another Kinora window). Any thread.
pub fn ask_external(text: String) {
    runtime::post(move || {
        if !enabled() {
            return;
        }
        runtime::emit(EVENT_OPEN, "ask");
        session::ask(&text);
    });
}

/// Register Settings → Assistant (any thread; called by the module).
pub fn register_settings() {
    let on = enabled;
    settings::page(
        PAGE,
        "\u{E720}",
        66,
        vec![
            toggle(keys::ENABLED, "Assistant", true).hint("Ask Kinora by voice or by typing in the notch: “Start a 25-minute timer”, “Mute my microphone”. It does nothing until you use it."),
            header("Talking"),
            hotkey(keys::HOTKEY, "Talk to Kinora", DEFAULT_HOTKEY).visible_if(on),
            choice(keys::PUSH_TO_TALK, "The shortcut", &["Hold to talk, or tap to start and stop", "Hold to talk", "Tap to start, tap again to stop"], 0).visible_if(on),
            toggle(keys::WAKE, "Say “Kinora” to talk", false)
                .hint("Kinora listens for its name with Windows' own speech recognition, on this PC only, then waits for your request. The microphone stays on while this is on.")
                .visible_if(on),
            live_note("Wake word status", || wake::status()).visible_if(|| enabled() && settings::get_bool(keys::WAKE, false) && !wake::status().is_empty()),
            choice(keys::LANGUAGE, "Speech language", &["Auto (Arabic or English)", "Arabic", "English"], 0).visible_if(on),
            live_note("Speech model", || match kinora_captions::speech_model() {
                Some(m) if m.id == "large-v3-turbo-q5" => kinora_shell_core::trf!(
                    "Speech model: %s, on this PC. It is accurate but heavy for short commands: download Base or Small in Settings → Captions for faster answers.",
                    kinora_shell_core::tr(m.name)
                ),
                Some(m) => kinora_shell_core::trf!("Speech model: %s, on this PC.", kinora_shell_core::tr(m.name)),
                None => kinora_shell_core::tr("No speech model yet. Download Base or Small in Settings → Captions (turn on Auto captions there first). Typed requests work without it."),
            })
            .visible_if(on),
            button("Download a speech model…", || kinora_shell_core::services::open_settings("Captions")).visible_if(|| enabled() && !has_speech_model()),
            toggle(keys::QUICK, "Do simple commands at once, without the AI", true)
                .hint("“Scroll down”, “Go back”, “New tab”, “Pause”, “Timer 5 minutes”, “مرر لتحت”, “تايمر ٥ دقايق”… run on this PC in a fraction of a second. Anything longer goes to the AI as usual. Scrolling and keys need Settings → Agent → Let AI tools see and use the screen")
                .visible_if(on),
            header("Answers"),
            toggle(keys::SPEAK, "Read answers aloud", false).hint("Uses the Windows voices; an Arabic voice for Arabic answers when one is installed.").visible_if(on),
            slider(keys::MAX_STEPS, "Most actions per request", 1.0, 10.0, 1.0, 6.0).visible_if(on),
            header("Privacy"),
            toggle(keys::SEND_RESULTS, "Send results to the AI", true)
                .hint("Off: the AI only learns whether an action worked, never what a tool read (clipboard, pages, files). You still see the results in the notch.")
                .visible_if(on),
            note("Your speech is turned into text on this PC. Only the text of your request and the tool results go to the AI provider you chose. Actions that delete, close or change things always wait for your Yes in the notch."),
            live_note("AI provider", || match provider_missing() {
                None => kinora_shell_core::trf!("AI provider: %s.", kinora_ai::label(kinora_ai::Feature::Assistant)),
                Some(m) => kinora_shell_core::tr(m),
            }),
            button("AI provider and model…", || kinora_shell_core::services::open_settings(kinora_ai::PAGE)),
        ],
    );
}

// ---- hotkey (shell thread) -------------------------------------------------------------------

thread_local! {
    /// The hotkey is held: (since, main key, poll timer).
    static HELD: Cell<Option<(Instant, u32, runtime::TimerId)>> = const { Cell::new(None) };
}

/// A tap shorter than this is a tap, longer a hold (push-to-talk).
const TAP_MS: u128 = 400;

fn on_hotkey() {
    if HELD.with(Cell::get).is_some() {
        return; // key auto-repeat while held
    }
    let mode = settings::get_int(keys::PUSH_TO_TALK, 0);
    let snap = session::snapshot();
    match snap.phase {
        // Second tap: done talking.
        Phase::Listening => {
            session::stop_listening();
            return;
        }
        // A question is waiting for Yes / No: just show it.
        Phase::Confirm => {
            runtime::emit(EVENT_OPEN, "show");
            return;
        }
        _ => {}
    }
    runtime::emit(EVENT_OPEN, "listen");
    session::listen();
    session::set_holding(mode != 2);
    let vk = hotkeys::Combo::parse(&settings::get_str(keys::HOTKEY, DEFAULT_HOTKEY)).vk;
    if vk == 0 || mode == 2 {
        return;
    }
    let t = runtime::every(40, move || {
        let Some((since, vk, id)) = HELD.with(Cell::get) else { return };
        if hotkeys::is_down(vk) {
            return;
        }
        runtime::cancel(id);
        HELD.with(|h| h.set(None));
        let held = since.elapsed().as_millis();
        if mode == 1 || held >= TAP_MS {
            session::stop_listening();
        } else {
            // A tap: keep listening until the silence rules (or a second tap) end it.
            session::set_holding(false);
        }
    });
    HELD.with(|h| h.set(Some((Instant::now(), vk, t))));
}

/// Shell-thread module: settings page and hotkey.
#[derive(Default)]
struct AssistantModule {
    hk: Option<hotkeys::HotkeyId>,
    wake: Option<wake::Wake>,
}

/// The wake word was heard (shell thread): start listening unless something is running.
fn on_wake() {
    if !enabled() {
        return;
    }
    if !matches!(session::snapshot().phase, Phase::Idle | Phase::Answer | Phase::Error) {
        return;
    }
    runtime::emit(EVENT_OPEN, "listen");
    session::listen();
    session::set_holding(false);
}

impl AssistantModule {
    fn apply(&mut self) {
        let want = enabled();
        if want && self.hk.is_none() {
            self.hk = Some(hotkeys::bind(keys::HOTKEY, DEFAULT_HOTKEY, on_hotkey));
        } else if !want {
            if let Some(id) = self.hk.take() {
                hotkeys::unbind(id);
            }
            session::reset();
        }
        let wake_on = want && settings::get_bool(keys::WAKE, false);
        if wake_on && self.wake.is_none() {
            self.wake = Some(wake::start(on_wake));
        } else if !wake_on {
            self.wake = None;
        }
        // Outside agents (Kinora's MCP server: Claude Code, Claude Desktop) ask for confirmations
        // in the notch card while there is one; otherwise kinora-agent's own dialog asks.
        if want && settings::get_bool("notch.enabled", true) {
            kinora_shell_core::services::set_confirm(session::confirm_external);
        } else {
            kinora_shell_core::services::clear_confirm();
        }
    }
}

impl Module for AssistantModule {
    fn id(&self) -> &'static str {
        "assistant"
    }
    fn order(&self) -> i32 {
        130
    }
    fn start(&mut self) {
        register_settings();
        self.apply();
    }
    fn stop(&mut self) {
        if let Some(id) = self.hk.take() {
            hotkeys::unbind(id);
        }
        kinora_shell_core::services::clear_confirm();
        if let Some((_, _, t)) = HELD.with(|h| h.take()) {
            runtime::cancel(t);
        }
        session::reset();
        speak::stop();
        self.wake = None;
    }
    fn on_setting(&mut self, key: &str) {
        if key == keys::ENABLED || key == keys::WAKE || key == "notch.enabled" || key == settings::ALL {
            self.apply();
        }
        if key == keys::SPEAK && !settings::get_bool(keys::SPEAK, false) {
            speak::stop();
        }
    }
}

/// Shell-thread modules of this crate (started by the app inside `runtime::spawn_with`).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(AssistantModule::default())]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_hand_over() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (rest, t) = take_cli(a(&["--startup", "--ask", "start a 25 minute timer"]));
        assert_eq!(rest, a(&["--startup"]));
        assert_eq!(t.as_deref(), Some("start a 25 minute timer"));
        let (rest, t) = take_cli(a(&["--ask=\"شغّل مؤقت\"", "C:\\proj"]));
        assert_eq!(rest, a(&["C:\\proj"]));
        assert_eq!(t.as_deref(), Some("شغّل مؤقت"));
        let (_, t) = take_cli(a(&["--ask"]));
        assert_eq!(t, None);
        let (_, t) = take_cli(a(&["--ask", "  "]));
        assert_eq!(t, None);
    }
}
