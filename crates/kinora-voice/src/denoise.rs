//! # Microphone noise cancellation (Phase 3c)
//!
//! Like NVIDIA Broadcast, but CPU-only and light (~1 % of one core):
//!
//! ```text
//! physical mic ──WASAPI shared capture (10 ms)──► 48 kHz mono ──► RNNoise (nnnoiseless, pure Rust)
//!      ▲                                                      │  + high-pass 80 Hz, gate, AGC, limiter
//!      │ mute hotkey mutes it                                 ▼
//!      │ (and we output silence)          WASAPI shared render ──► "CABLE Input (VB-Audio Virtual Cable)"
//!                                                                          │ (driver loopback)
//!                                    Discord / Valorant / OBS record from ◄┘ "CABLE Output"
//! ```
//!
//! * **VB-CABLE** is a free third-party driver. Kinora never downloads or installs it: when it is
//!   missing the tool view explains that and links to [`CABLE_URL`] (opened only on a click).
//! * Never runs unless the user turns `voice.denoise` on. Audio callbacks run on cpal's WASAPI
//!   threads raised to *above normal* (never a HIGH process class); a supervisor thread
//!   (below normal) restarts the streams when a device disappears and comes back.
//! * The mute hotkey keeps working: the source mic joins the hotkey's targets (`mic.rs`) and the
//!   processor outputs silence while the mic is muted (hotkey state or endpoint mute).
//! * Optional: make "CABLE Output" the default **communications** microphone while it runs
//!   (`voice.denoiseCommDefault`, undoable; previous device kept in `voice.denoisePrevComm`,
//!   watchdog entry `voice.denoise` → `kinora.exe --voice-restore commdef=<id>` covers a crash).
//!
//! The GPUI view uses [`status`] (cheap, any thread), [`scan`] (blocking COM — background task),
//! [`set_enabled`], [`set_bypass`], [`make_cable_comm_default`], [`undo_comm_default`],
//! [`open_cable_site`].

#[path = "denoise_dsp.rs"]
mod dsp;
#[path = "denoise_engine.rs"]
mod engine;

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::LazyLock;

use kinora_shell_core::{runtime, services, settings, util, watchdog, Module};
use parking_lot::Mutex;

use crate::com::{self, Device, Flow};

/// Settings keys (`voice.denoise*`).
pub mod keys {
    /// Noise cancellation on (default off; never runs unless the user turns it on).
    pub const DENOISE: &str = "voice.denoise";
    /// Source microphone endpoint id (`""` = the default microphone, skipping virtual cables).
    pub const SOURCE: &str = "voice.denoiseSource";
    /// Output endpoint id (`""` = auto-detect "CABLE Input").
    pub const OUTPUT: &str = "voice.denoiseOutput";
    /// Strength 0..100 % (mix of denoised and original).
    pub const STRENGTH: &str = "voice.denoiseStrength";
    /// 80 Hz high-pass.
    pub const HIGHPASS: &str = "voice.denoiseHighPass";
    /// Noise gate.
    pub const GATE: &str = "voice.denoiseGate";
    /// Gate threshold, dBFS (-70..-20).
    pub const GATE_DB: &str = "voice.denoiseGateDb";
    /// Automatic gain.
    pub const AGC: &str = "voice.denoiseAgc";
    /// Extra gain, dB (-12..+24).
    pub const GAIN: &str = "voice.denoiseGain";
    /// Make "CABLE Output" the default communications mic while noise cancellation runs.
    pub const COMM_DEFAULT: &str = "voice.denoiseCommDefault";
    /// Internal: the communications mic to put back (set while ours is the default).
    pub const PREV_COMM: &str = "voice.denoisePrevComm";
}

/// Official VB-CABLE page (free, third-party driver). Opened only when the user clicks.
pub const CABLE_URL: &str = "https://vb-audio.com/Cable/";
/// Render endpoint we play into.
pub const CABLE_INPUT_NAME: &str = "CABLE Input (VB-Audio Virtual Cable)";
/// Capture endpoint other apps record from.
pub const CABLE_OUTPUT_NAME: &str = "CABLE Output (VB-Audio Virtual Cable)";

/// Watchdog restore-entry id.
const RESTORE_ID: &str = "voice.denoise";
/// `--voice-restore` token: put this endpoint back as the default communications mic.
const RESTORE_TOKEN: &str = "commdef=";

/// Is noise cancellation compiled in? (Always, on Windows.)
pub fn available() -> bool {
    true
}

// ---- status ------------------------------------------------------------------------------------

/// What the engine is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Turned off.
    #[default]
    Off,
    /// Opening the devices.
    Starting,
    /// Processing.
    Running,
    /// VB-CABLE (or the chosen output) is not installed / not active.
    NoCable,
    /// No usable microphone.
    NoMic,
    /// A device disappeared: waiting for it to come back (retries every 2 s).
    Waiting,
    /// The streams could not be opened (see `detail`); retrying.
    Failed,
}

/// Live numbers for the tool view (refreshed ~4×/s while running).
#[derive(Clone, Debug, Default)]
pub struct Status {
    /// State.
    pub state: State,
    /// English diagnostic for `Failed` / `Waiting` (logged too; shown small).
    pub detail: String,
    /// Source microphone name.
    pub mic: String,
    /// Output endpoint name.
    pub output: String,
    /// Native microphone rate (Hz).
    pub mic_rate: u32,
    /// Input peak, dBFS (-100..0).
    pub in_db: f32,
    /// Output peak, dBFS.
    pub out_db: f32,
    /// RNNoise voice probability 0..1.
    pub vad: f32,
    /// Voice detected (and passing the gate).
    pub voice: bool,
    /// Output is silent because the mic is muted.
    pub muted: bool,
    /// Processing CPU, % of the whole machine (what Task Manager shows).
    pub cpu: f32,
    /// Processing CPU, % of one core.
    pub cpu_core: f32,
    /// Added latency estimate, ms (capture buffer + framing + RNNoise + queue + render buffer).
    pub latency_ms: f32,
    /// Buffer underruns since start (glitches).
    pub underruns: u32,
}

static STATUS: LazyLock<Mutex<Status>> = LazyLock::new(|| Mutex::new(Status::default()));
static BYPASS: AtomicBool = AtomicBool::new(false);

/// Current status (cheap; any thread).
pub fn status() -> Status {
    STATUS.lock().clone()
}

fn set_status(f: impl FnOnce(&mut Status)) {
    f(&mut STATUS.lock());
}

/// Is the engine running (any state but `Off`)?
pub fn is_on() -> bool {
    engine::running()
}

/// Turn noise cancellation on / off (stored in `voice.denoise`; the module reacts).
pub fn set_enabled(on: bool) {
    settings::set_bool(keys::DENOISE, on);
}

/// A/B: output the original microphone (not stored — resets when Kinora restarts).
pub fn set_bypass(on: bool) {
    BYPASS.store(on, Ordering::Relaxed);
}

/// Is bypass (A/B) on?
pub fn bypass() -> bool {
    BYPASS.load(Ordering::Relaxed)
}

/// The physical microphone being processed (the mute hotkey also mutes it). Any thread.
pub(crate) fn source_id() -> Option<String> {
    engine::source_id()
}

// ---- parameters (shell thread writes, audio thread reads) ---------------------------------------

static P_STRENGTH: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static P_HIGHPASS: AtomicBool = AtomicBool::new(true);
static P_GATE: AtomicBool = AtomicBool::new(true);
static P_GATE_DB: AtomicU32 = AtomicU32::new((-50.0f32).to_bits());
static P_AGC: AtomicBool = AtomicBool::new(false);
static P_GAIN_DB: AtomicU32 = AtomicU32::new(0.0f32.to_bits());

fn load_params() {
    let r = Ordering::Relaxed;
    let num = |k: &str, def: f64, lo: f64, hi: f64| settings::get_num(k, def).clamp(lo, hi) as f32;
    P_STRENGTH.store((num(keys::STRENGTH, 100.0, 0.0, 100.0) / 100.0).to_bits(), r);
    P_HIGHPASS.store(settings::get_bool(keys::HIGHPASS, true), r);
    P_GATE.store(settings::get_bool(keys::GATE, true), r);
    P_GATE_DB.store(num(keys::GATE_DB, -50.0, -70.0, -20.0).to_bits(), r);
    P_AGC.store(settings::get_bool(keys::AGC, false), r);
    P_GAIN_DB.store(num(keys::GAIN, 0.0, -12.0, 24.0).to_bits(), r);
}

/// Snapshot for one audio callback (a few relaxed loads).
fn params() -> dsp::Params {
    let r = Ordering::Relaxed;
    dsp::Params {
        bypass: BYPASS.load(r),
        strength: f32::from_bits(P_STRENGTH.load(r)),
        highpass: P_HIGHPASS.load(r),
        gate: P_GATE.load(r),
        gate_db: f32::from_bits(P_GATE_DB.load(r)),
        agc: P_AGC.load(r),
        gain_db: f32::from_bits(P_GAIN_DB.load(r)),
    }
}

// ---- device names ------------------------------------------------------------------------------

/// A VB-Audio / VoiceMeeter virtual endpoint (never a noise-cancellation *source*: it would loop).
pub fn is_virtual(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("vb-audio") || n.contains("voicemeeter")
}

/// How well a render endpoint name matches VB-CABLE's input (lower = better).
fn cable_input_rank(name: &str) -> Option<u8> {
    let n = name.trim().to_lowercase();
    if n == CABLE_INPUT_NAME.to_lowercase() {
        return Some(0);
    }
    if !n.contains("vb-audio") {
        return None;
    }
    // "CABLE Input (2- VB-Audio Virtual Cable)" after a reinstall.
    if n.starts_with("cable input") && n.contains("virtual cable") {
        return Some(1);
    }
    // "CABLE-A Input (VB-Audio Cable A)", "CABLE In 16ch (VB-Audio Virtual Cable)".
    if n.starts_with("cable") && (n.contains(" input") || n.contains(" in ")) {
        return Some(2);
    }
    // "Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)".
    if n.contains("cable") && n.contains("input") {
        return Some(3);
    }
    None
}

/// Index of the best VB-CABLE input among render endpoint names.
pub fn find_cable_input<S: AsRef<str>>(render_names: &[S]) -> Option<usize> {
    render_names
        .iter()
        .enumerate()
        .filter_map(|(i, n)| cable_input_rank(n.as_ref()).map(|r| (r, i)))
        .min()
        .map(|(_, i)| i)
}

/// Index of the capture endpoint that receives what is played into `input_name`
/// ("CABLE Input (…)" → "CABLE Output (…)", "CABLE In 16ch" → "CABLE Output").
pub fn find_cable_output<S: AsRef<str>>(input_name: &str, capture_names: &[S]) -> Option<usize> {
    let lower = |s: &str| s.trim().to_lowercase();
    let want = lower(input_name).replacen("input", "output", 1);
    if let Some(i) = capture_names.iter().position(|n| lower(n.as_ref()) == want) {
        return Some(i);
    }
    // Same "(…)" device part and an "output" endpoint.
    let paren = |s: &str| s.find('(').map(|p| lower(&s[p..]));
    let dev = paren(input_name);
    capture_names.iter().position(|n| {
        let l = lower(n.as_ref());
        l.contains("output") && l.contains("vb-audio") && dev.is_some() && paren(n.as_ref()) == dev
    })
}

/// What the tool view needs about devices (one blocking COM call).
#[derive(Clone, Debug, Default)]
pub struct Scan {
    /// "CABLE Input" (render) if installed.
    pub cable_input: Option<Device>,
    /// "CABLE Output" (capture) if installed.
    pub cable_output: Option<Device>,
    /// Physical microphones (virtual cables left out).
    pub mics: Vec<Device>,
    /// Virtual render endpoints that could take the output (VB-CABLE, VoiceMeeter…).
    pub outputs: Vec<Device>,
    /// "CABLE Output" is the default communications microphone now.
    pub comm_is_cable: bool,
    /// Kinora made it so and can put the previous one back.
    pub can_undo: bool,
}

/// Scan endpoints (blocking COM, a few ms — background task).
pub fn scan() -> Scan {
    com::ensure_com();
    let outs = com::devices(Flow::Output);
    let ins = com::devices(Flow::Input);
    let out_names: Vec<&str> = outs.iter().map(|d| d.name.as_str()).collect();
    let in_names: Vec<&str> = ins.iter().map(|d| d.name.as_str()).collect();
    let cable_input = find_cable_input(&out_names).map(|i| outs[i].clone());
    let cable_output = cable_input.as_ref().and_then(|c| find_cable_output(&c.name, &in_names)).map(|i| ins[i].clone());
    let comm_is_cable = cable_output.as_ref().is_some_and(|c| c.comm_default);
    Scan {
        mics: ins.iter().filter(|d| !is_virtual(&d.name)).cloned().collect(),
        outputs: outs.iter().filter(|d| is_virtual(&d.name)).cloned().collect(),
        cable_input,
        cable_output,
        comm_is_cable,
        can_undo: comm_is_cable && !settings::get_str(keys::PREV_COMM, "").is_empty(),
    }
}

/// Open the official VB-CABLE page in the browser (call only from a user click).
pub fn open_cable_site() {
    runtime::post(|| {
        util::open(CABLE_URL, "", false);
    });
}

// ---- default communications mic ----------------------------------------------------------------

/// Make "CABLE Output" the default communications mic while noise cancellation runs.
pub fn make_cable_comm_default() {
    settings::set_bool(keys::COMM_DEFAULT, true);
}

/// Put the previous communications mic back and stop doing it.
pub fn undo_comm_default() {
    settings::set_bool(keys::COMM_DEFAULT, false);
}

/// `SetDefaultEndpoint(id, eCommunications)` only (console / multimedia defaults stay).
fn set_comm_default(id: &str) -> bool {
    crate::policy::set_default_communications(id)
}

fn comm_default_device() -> Option<Device> {
    com::devices(Flow::Input).into_iter().find(|d| d.comm_default)
}

/// Shell thread: apply `voice.denoiseCommDefault` while the engine runs.
fn apply_comm() {
    if !settings::get_bool(keys::COMM_DEFAULT, false) || !engine::running() {
        return;
    }
    let s = scan();
    let Some(cable) = s.cable_output else { return };
    let cur = comm_default_device();
    if cur.as_ref().is_some_and(|c| c.id == cable.id) {
        return;
    }
    let prev = cur.map(|c| c.id).unwrap_or_default();
    if !prev.is_empty() && settings::get_str(keys::PREV_COMM, "").is_empty() {
        settings::set_str(keys::PREV_COMM, &prev);
        if let Ok(exe) = std::env::current_exe() {
            watchdog::set_restore(
                RESTORE_ID,
                watchdog::Restore::Command { exe: exe.display().to_string(), args: format!("{} {RESTORE_TOKEN}{prev}", crate::RESTORE_ARG) },
            );
        }
    }
    if !set_comm_default(&cable.id) {
        util::log("voice: could not make CABLE Output the default communications mic");
    }
    crate::bump();
}

/// Shell thread: put the previous communications mic back (if ours is still the default).
fn restore_comm() {
    let prev = settings::get_str(keys::PREV_COMM, "");
    if prev.is_empty() {
        return;
    }
    if comm_default_device().is_some_and(|d| is_virtual(&d.name)) && !set_comm_default(&prev) {
        util::log(format!("voice: could not restore the communications mic {prev}"));
    }
    settings::remove(keys::PREV_COMM);
    watchdog::clear_restore(RESTORE_ID);
    crate::bump();
}

/// `--voice-restore` tokens of ours (`commdef=<id>`), parsed out of the shared argument string.
fn restore_tokens(args: &str) -> Vec<String> {
    args.split(';')
        .filter_map(|t| t.trim().strip_prefix(RESTORE_TOKEN))
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .collect()
}

/// Watchdog side (called by [`crate::restore_main`]): returns the number of failures.
pub(crate) fn restore_cli(args: &str) -> i32 {
    let mut failed = 0;
    for id in restore_tokens(args) {
        let ours = comm_default_device().is_some_and(|d| is_virtual(&d.name));
        if ours && !set_comm_default(&id) {
            failed += 1;
        }
    }
    failed
}

// ---- the shell module --------------------------------------------------------------------------

/// Shell-thread module: settings rows, start / stop, parameters, default-mic helper.
#[derive(Default)]
pub(crate) struct Denoise;

fn settings_items() {
    use kinora_shell_core::settings::*;
    let gate_on = || get_bool(keys::GATE, true);
    page(
        crate::SETTINGS_PAGE,
        "\u{E720}",
        160,
        vec![
            header("Noise cancellation"),
            toggle(keys::DENOISE, "Noise cancellation", false)
                .hint("Removes background noise from your mic. Needs the free VB-CABLE driver; apps then use \"CABLE Output\" as their microphone"),
            slider(keys::STRENGTH, "Strength", 0.0, 100.0, 5.0, 100.0).unit("%"),
            toggle(keys::HIGHPASS, "Cut low rumble (high-pass 80 Hz)", true),
            toggle(keys::GATE, "Noise gate", true),
            slider(keys::GATE_DB, "Gate threshold", -70.0, -20.0, 1.0, -50.0).unit("dB").visible_if(gate_on),
            toggle(keys::AGC, "Automatic gain", false),
            slider(keys::GAIN, "Extra gain", -12.0, 24.0, 1.0, 0.0).unit("dB"),
            toggle(keys::COMM_DEFAULT, "Make CABLE Output the default communications mic while it runs", false)
                .hint("Kinora puts your previous mic back when noise cancellation stops"),
        ],
    );
}

impl Module for Denoise {
    fn id(&self) -> &'static str {
        "voice.denoise"
    }
    fn order(&self) -> i32 {
        141
    }
    fn start(&mut self) {
        settings_items();
        load_params();
        // A previous run crashed and the watchdog already put the mic back: forget it.
        if !settings::get_str(keys::PREV_COMM, "").is_empty() && !comm_default_device().is_some_and(|d| is_virtual(&d.name)) {
            settings::remove(keys::PREV_COMM);
            watchdog::clear_restore(RESTORE_ID);
        }
        if settings::get_bool(keys::DENOISE, false) {
            engine::start();
        }
    }
    fn stop(&mut self) {
        engine::stop();
        restore_comm();
    }
    fn on_setting(&mut self, key: &str) {
        let all = key == settings::ALL;
        if !all && (!key.starts_with(keys::DENOISE) || key == keys::PREV_COMM) {
            return;
        }
        load_params();
        let want = settings::get_bool(keys::DENOISE, false);
        if want && !engine::running() {
            engine::start();
        } else if !want && engine::running() {
            engine::stop();
            restore_comm();
        } else if want && (key == keys::SOURCE || key == keys::OUTPUT) {
            engine::restart();
        }
        if all || key == keys::COMM_DEFAULT {
            if settings::get_bool(keys::COMM_DEFAULT, false) {
                apply_comm();
            } else {
                restore_comm();
            }
        }
        crate::bump();
    }
}

/// Engine reached `Running` (supervisor thread): follow-up work on the shell thread.
fn on_running() {
    runtime::post(|| {
        apply_comm();
        crate::mic::on_devices_changed(); // the source mic joins the mute hotkey's targets
    });
}

/// Engine stopped or changed its source (supervisor thread).
fn on_source_gone() {
    runtime::post(crate::mic::on_devices_changed);
}

/// Toast when a device vanished (supervisor thread).
fn toast(english: &'static str) {
    runtime::post(move || {
        services::notch_toast("\u{E720}", &kinora_shell_core::tr("Noise cancellation"), &kinora_shell_core::tr(english), 0)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cable_input_detection() {
        let names = ["Speakers (Realtek(R) Audio)", "CABLE Input (VB-Audio Virtual Cable)", "Headphones (HyperX)"];
        assert_eq!(find_cable_input(&names), Some(1));
        // Reinstalled driver numbering.
        let names = ["CABLE Input (2- VB-Audio Virtual Cable)", "Speakers"];
        assert_eq!(find_cable_input(&names), Some(0));
        // The plain cable wins over CABLE-A.
        let names = ["CABLE-A Input (VB-Audio Cable A)", "CABLE Input (VB-Audio Virtual Cable)"];
        assert_eq!(find_cable_input(&names), Some(1));
        let names = ["Hi-Fi Cable Input (VB-Audio Hi-Fi Cable)"];
        assert_eq!(find_cable_input(&names), Some(0));
        // Case-insensitive.
        assert_eq!(find_cable_input(&["cable input (vb-audio virtual cable)"]), Some(0));
        // Not a cable.
        let names = ["Speakers (Realtek(R) Audio)", "VoiceMeeter Input (VB-Audio VoiceMeeter VAIO)", "Cable modem speaker"];
        assert_eq!(find_cable_input(&names), None);
        assert_eq!(find_cable_input::<&str>(&[]), None);
    }

    #[test]
    fn cable_output_pairing() {
        let caps = ["Microphone (Realtek(R) Audio)", "CABLE Output (VB-Audio Virtual Cable)", "CABLE-A Output (VB-Audio Cable A)"];
        assert_eq!(find_cable_output(CABLE_INPUT_NAME, &caps), Some(1));
        assert_eq!(find_cable_output("CABLE-A Input (VB-Audio Cable A)", &caps), Some(2));
        // "CABLE In 16ch" pairs by its "(…)" device part.
        assert_eq!(find_cable_output("CABLE In 16ch (VB-Audio Virtual Cable)", &caps), Some(1));
        assert_eq!(find_cable_output(CABLE_INPUT_NAME, &["Microphone (USB)"]), None);
    }

    #[test]
    fn virtual_endpoints_are_never_sources() {
        assert!(is_virtual(CABLE_OUTPUT_NAME));
        assert!(is_virtual("VoiceMeeter Output (VB-Audio VoiceMeeter VAIO)"));
        assert!(!is_virtual("Microphone (Shure MV7)"));
        assert!(!is_virtual("Headset Microphone (CORSAIR VOID)"));
    }

    #[test]
    fn restore_tokens_ignore_mic_entries() {
        let id = "{0.0.1.00000000}.{aa-bb}";
        assert_eq!(restore_tokens(&format!("{RESTORE_TOKEN}{id}")), vec![id.to_owned()]);
        assert_eq!(restore_tokens(&format!("{id}=1;{RESTORE_TOKEN}{id}")), vec![id.to_owned()]);
        assert!(restore_tokens("{x}=1;{y}=0").is_empty());
        assert!(restore_tokens("commdef=").is_empty());
        // The mic parser ignores our token.
        assert!(crate::mic::parse_restore_args(&format!("{RESTORE_TOKEN}{id}")).is_empty());
    }

    #[test]
    fn keys_are_prefixed_and_unique() {
        let mut all = vec![
            keys::DENOISE,
            keys::SOURCE,
            keys::OUTPUT,
            keys::STRENGTH,
            keys::HIGHPASS,
            keys::GATE,
            keys::GATE_DB,
            keys::AGC,
            keys::GAIN,
            keys::COMM_DEFAULT,
            keys::PREV_COMM,
        ];
        assert!(all.iter().all(|k| k.starts_with("voice.denoise")));
        let n = all.len();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), n);
    }

    #[test]
    fn default_params() {
        let p = params();
        assert!(!p.bypass && p.highpass && p.gate && !p.agc);
        assert_eq!(p.strength, 1.0);
        assert_eq!(p.gate_db, -50.0);
        assert_eq!(p.gain_db, 0.0);
    }
}
