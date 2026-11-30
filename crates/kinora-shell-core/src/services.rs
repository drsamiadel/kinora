//! Cross-module hooks. A provider sets a hook when it starts and clears it when it stops;
//! callers just call the function, which does nothing (or returns a neutral value) when no
//! provider is set:
//!
//! ```ignore
//! // GPUI app, at startup:
//! services::set_open_tool(|name| ui_tx.send(UiCmd::OpenTool(name.into())).ok());
//! // any module, any thread:
//! services::open_tool("cleaner");
//! ```
//!
//! Hooks: [`notify`], [`notch_toast`], [`dnd_active`] / [`set_dnd`], [`game_active`],
//! [`run_cleaner`], [`open_hub`], [`open_settings`], [`open_tool`], [`confirm`] /
//! [`notch_command`] (the AI agent tools of `kinora-agent`), [`suggest`] /
//! [`show_hint`] ("Kinora can help": a [`Hint`] passes the hint engine of `kinora-hints` —
//! settings, "Don't show again", cooldowns, rate limit, never during games — then the notch
//! shows it as a card with buttons and a soft edge wave). All hooks are `Send + Sync` and may be called from any thread; they run on the **caller's**
//! thread, so a provider that must touch thread-bound state forwards the call (GPUI: a
//! channel; shell thread: [`runtime::post`](crate::runtime::post)).
//!
//! App-wide events used between modules (`runtime::emit` / `runtime::on`):
//! `"game.start"` (payload: game exe path), `"game.stop"`, `"cleaner.done"` (payload: human
//! text, e.g. "Freed 3.2 GB"), plus the core events listed in [`runtime`](crate::runtime).

use std::sync::Arc;

use parking_lot::RwLock;

type Hook<F> = RwLock<Option<Arc<F>>>;

fn get<F: ?Sized>(h: &Hook<F>) -> Option<Arc<F>> {
    h.read().clone()
}

macro_rules! hook {
    ($slot:ident, $set:ident, $clear:ident, $is:ident, $doc:literal, dyn Fn($($a:ty),*) $(-> $r:ty)?) => {
        static $slot: Hook<dyn Fn($($a),*) $(-> $r)? + Send + Sync> = RwLock::new(None);
        #[doc = concat!("Set the provider that will ", $doc)]
        pub fn $set(f: impl Fn($($a),*) $(-> $r)? + Send + Sync + 'static) {
            *$slot.write() = Some(Arc::new(f));
        }
        #[doc = "Remove the provider (call in the provider's `stop()`)."]
        pub fn $clear() {
            *$slot.write() = None;
        }
        #[doc = "Is a provider set?"]
        pub fn $is() -> bool {
            $slot.read().is_some()
        }
    };
}

hook!(NOTIFY, set_notify, clear_notify, has_notify, "show a short notification `(title, text, important)`.", dyn Fn(&str, &str, bool));
hook!(NOTCH_TOAST, set_notch_toast, clear_notch_toast, has_notch_toast, "show a notch toast `(glyph, title, text, ms)`; see [`notch_toast`].", dyn Fn(&str, &str, &str, u32));
hook!(DND_ACTIVE, set_dnd_active, clear_dnd_active, has_dnd_active, "answer \"is Do-not-disturb on?\".", dyn Fn() -> bool);
hook!(SET_DND, set_set_dnd, clear_set_dnd, has_set_dnd, "turn Do-not-disturb on/off.", dyn Fn(bool));
hook!(GAME_ACTIVE, set_game_active, clear_game_active, has_game_active, "answer \"is a Game Mode session running?\".", dyn Fn() -> bool);
hook!(RUN_CLEANER, set_run_cleaner, clear_run_cleaner, has_run_cleaner, "run a cleanup now (async).", dyn Fn());
hook!(OPEN_HUB, set_open_hub, clear_open_hub, has_open_hub, "show the Kinora hub window.", dyn Fn());
hook!(OPEN_SETTINGS, set_open_settings, clear_open_settings, has_open_settings, "open Settings on a page title (`\"\"` = first page).", dyn Fn(&str));
hook!(OPEN_TOOL, set_open_tool, clear_open_tool, has_open_tool, "open a tool by name (`\"cleaner\"`, `\"game\"`, …).", dyn Fn(&str));
hook!(SUGGEST, set_suggest, clear_suggest, has_suggest, "receive suggestions (the hint engine of `kinora-hints`); see [`suggest`].", dyn Fn(Hint));
hook!(SHOW_HINT, set_show_hint, clear_show_hint, has_show_hint, "show an accepted suggestion as a card (the notch); returns false when it cannot.", dyn Fn(Hint) -> bool);
hook!(CONFIRM, set_confirm, clear_confirm, has_confirm, "ask the user to allow an action `(title, text)`, blocking up to a minute; see [`confirm`].", dyn Fn(&str, &str) -> bool);
hook!(NOTCH_COMMAND, set_notch_command, clear_notch_command, has_notch_command, "run a notch command `(command, JSON args)` for the agent tools; see [`notch_command`].", dyn Fn(&str, &str) -> Result<String, String>);

/// What a suggestion button does.
#[derive(Clone)]
pub enum HintAction {
    /// Open a tool / hub route through [`open_tool`] (`"clean"`, `"download:<url>"`,
    /// `"archive-here:<path>"`, `"compress:<path>"`, `"listen:<url>"`, …).
    Tool(String),
    /// Run code (on the shell thread, outside the notch's state).
    Run(Arc<dyn Fn() + Send + Sync>),
}

impl HintAction {
    /// Do it.
    pub fn run(&self) {
        match self {
            HintAction::Tool(route) => open_tool(route),
            HintAction::Run(f) => f(),
        }
    }
}

impl std::fmt::Debug for HintAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HintAction::Tool(r) => write!(f, "Tool({r:?})"),
            HintAction::Run(_) => f.write_str("Run(..)"),
        }
    }
}

/// A "Kinora can help" suggestion: shown as a notch card with up to two action buttons plus
/// "Not now" and "Don't show again" (see [`suggest`]). Texts are already translated.
#[derive(Clone, Debug)]
pub struct Hint {
    /// Stable kind id (`"link.file"`, `"disk.low"`, …): its settings toggle, "Don't show
    /// again" and the per-kind cooldown.
    pub kind: String,
    /// What it is about (URL, file path, drive): the same kind + item shows at most once per
    /// [`Hint::cooldown_secs`].
    pub item: String,
    /// Icon-font glyph (Segoe Fluent Icons).
    pub glyph: String,
    /// Title (translated).
    pub title: String,
    /// Second line (translated).
    pub text: String,
    /// Up to two buttons `(label, action)`; the first is the accent "Do it" button.
    pub actions: Vec<(String, HintAction)>,
    /// Higher first when several wait (0 = normal).
    pub priority: i32,
    /// Same kind + item at most once per this many seconds (0 = one hour).
    pub cooldown_secs: u32,
}

impl Hint {
    /// A suggestion without buttons yet.
    pub fn new(kind: &str, item: &str, glyph: &str, title: impl Into<String>, text: impl Into<String>) -> Hint {
        Hint {
            kind: kind.to_owned(),
            item: item.to_owned(),
            glyph: glyph.to_owned(),
            title: title.into(),
            text: text.into(),
            actions: Vec::new(),
            priority: 0,
            cooldown_secs: 0,
        }
    }
    /// Add a button (at most two are shown).
    pub fn action(mut self, label: impl Into<String>, a: HintAction) -> Hint {
        self.actions.push((label.into(), a));
        self
    }
    /// Add a button that opens a tool route.
    pub fn tool(self, label: impl Into<String>, route: impl Into<String>) -> Hint {
        self.action(label, HintAction::Tool(route.into()))
    }
    /// Set the priority.
    pub fn priority(mut self, p: i32) -> Hint {
        self.priority = p;
        self
    }
    /// Set the per-item cooldown (seconds).
    pub fn cooldown(mut self, secs: u32) -> Hint {
        self.cooldown_secs = secs;
        self
    }
}

/// Offer a "Kinora can help" suggestion (any thread). It goes through the hint engine
/// (`kinora-hints`: master switch, per-kind toggle, "Don't show again", cooldowns, at most ~6
/// an hour, held back during games / full-screen apps / recording / Do Not Disturb), which then
/// calls [`show_hint`]. No-op without the engine.
pub fn suggest(h: Hint) {
    if let Some(f) = get(&SUGGEST) {
        f(h)
    }
}

/// Show an accepted suggestion card now (the engine calls this; others use [`suggest`]).
/// False when nothing can show it (notch off).
pub fn show_hint(h: Hint) -> bool {
    get(&SHOW_HINT).map(|f| f(h)).unwrap_or(false)
}

/// Show a short notification (title, text) through the app's notification provider (GPUI /
/// Windows toast). For the notch pill use [`notch_toast`]. Normal notifications respect the
/// user's "notifications" / Do-not-disturb choices in the provider.
pub fn notify(title: &str, text: &str) {
    if let Some(f) = get(&NOTIFY) {
        f(title, text, false)
    }
}

/// Like [`notify`] but **important**: shown even when notifications are muted (the C++
/// `"!"`-glyph convention). Still never drawn over a full-screen game unless the user allowed
/// overlays there.
pub fn notify_important(title: &str, text: &str) {
    if let Some(f) = get(&NOTIFY) {
        f(title, text, true)
    }
}

/// Show a transient activity in the notch: icon-font `glyph`, `title`, `text`, for `ms`
/// milliseconds (0 = default 3 s). A glyph starting with `'!'` marks the toast **important**:
/// it is shown even when the user turned notch toasts off (the rest of the glyph is the icon,
/// e.g. `"!\u{E7BA}"`). Use [`is_important`] / [`strip_important`] when providing it.
pub fn notch_toast(glyph: &str, title: &str, text: &str, ms: u32) {
    if let Some(f) = get(&NOTCH_TOAST) {
        f(glyph, title, text, ms)
    }
}

/// Does a toast glyph carry the `'!'` important prefix?
pub fn is_important(glyph: &str) -> bool {
    glyph.starts_with('!')
}

/// The glyph without the `'!'` important prefix.
pub fn strip_important(glyph: &str) -> &str {
    glyph.strip_prefix('!').unwrap_or(glyph)
}

/// Is Do-not-disturb on? (false without a provider)
pub fn dnd_active() -> bool {
    get(&DND_ACTIVE).map(|f| f()).unwrap_or(false)
}

/// Turn Do-not-disturb on/off (no-op without a provider).
pub fn set_dnd(on: bool) {
    if let Some(f) = get(&SET_DND) {
        f(on)
    }
}

/// Is a Game Mode session running? (false without a provider)
pub fn game_active() -> bool {
    get(&GAME_ACTIVE).map(|f| f()).unwrap_or(false)
}

/// Run a cleanup now (async; no-op without the cleaner).
pub fn run_cleaner() {
    if let Some(f) = get(&RUN_CLEANER) {
        f()
    }
}

/// Show the Kinora hub window (tray left-click).
pub fn open_hub() {
    if let Some(f) = get(&OPEN_HUB) {
        f()
    }
}

/// Open (or focus) Settings, optionally on the page with this English title.
pub fn open_settings(page: &str) {
    if let Some(f) = get(&OPEN_SETTINGS) {
        f(page)
    }
}

/// Open a tool window by name.
pub fn open_tool(name: &str) {
    if let Some(f) = get(&OPEN_TOOL) {
        f(name)
    }
}

/// Ask the user to allow an action (the AI agent's "Confirm" tools): `title` + `text` (already
/// translated), **blocking** until they answer or about a minute passes. False without a
/// provider, on timeout or when they decline. Never call it on the shell or GPUI thread (the
/// provider shows its card there): call it from a worker / pipe thread.
pub fn confirm(title: &str, text: &str) -> bool {
    get(&CONFIRM).map(|f| f(title, text)).unwrap_or(false)
}

/// Run a notch command for the agent tools (`kinora-agent`): `cmd` (`"timer"`, `"stopwatch"`,
/// `"focus"`, `"alarm"`, `"state"`) with JSON `args`; the provider (the notch) answers with a
/// JSON string or an English error. Blocking (briefly); any thread except the shell thread's
/// own notch callbacks.
pub fn notch_command(cmd: &str, args: &str) -> Result<String, String> {
    match get(&NOTCH_COMMAND) {
        Some(f) => f(cmd, args),
        None => Err("the notch is not running (Settings → Notch → Show the notch)".into()),
    }
}
