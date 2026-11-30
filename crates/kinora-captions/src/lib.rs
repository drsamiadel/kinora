//! Auto captions, fully offline: whisper.cpp through `whisper-rs` (CPU), ggml models from the
//! official `ggerganov/whisper.cpp` repo downloaded only when the user presses Download.
//!
//! Opt-in: everything is off until `captions.enabled` is turned on in Settings → Captions
//! ([`register_settings`]). The editor and tools check [`enabled`] before showing captions UI.

pub mod models;
pub mod transcribe;

pub use kinora_project::captions::{cues_from_words, to_srt, to_vtt, Cue, Word};
pub use models::{Model, MODELS};
pub use transcribe::Lang;

use kinora_shell_core::settings;
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const PAGE: &str = "Captions";
pub const KEY_ENABLED: &str = "captions.enabled";
pub const KEY_LANG: &str = "captions.language";
pub const KEY_MODEL: &str = "captions.model";

/// Did the user turn auto captions on?
pub fn enabled() -> bool {
    settings::get_bool(KEY_ENABLED, false)
}

/// Default language (Settings).
pub fn language() -> Lang {
    Lang::from_index(settings::get_int(KEY_LANG, 0))
}

/// Model chosen in Settings.
pub fn model() -> Model {
    models::by_index(settings::get_int(KEY_MODEL, 1))
}

/// Downloaded models.
pub fn ready_models() -> Vec<Model> {
    MODELS.iter().copied().filter(models::is_ready).collect()
}

/// The downloaded model for short voice commands: the one chosen in Settings when it is Base or
/// Small, else Small, Base, Large (speed first). `None` = no model on this PC.
pub fn speech_model() -> Option<Model> {
    let chosen = model();
    if chosen.id != "large-v3-turbo-q5" && models::is_ready(&chosen) {
        return Some(chosen);
    }
    [1usize, 0, 2].iter().map(|&i| MODELS[i]).find(models::is_ready)
}

/// Recognise a short utterance (16 kHz mono samples) with [`speech_model`], fully offline. Call
/// from a background thread. Returns the text and the language used (`"ar"`, `"en"`, …).
pub fn transcribe_samples(samples: &[f32], lang: Lang, cancel: Arc<AtomicBool>) -> Result<(String, String), String> {
    let m = speech_model().ok_or_else(|| "the model is not downloaded".to_string())?;
    transcribe::transcribe_text(&models::path(&m), samples, lang, cancel)
}

/// Load the voice-command model in the background (call when listening starts).
pub fn warm_speech_model() {
    if let Some(m) = speech_model() {
        let _ = std::thread::Builder::new().name("kinora-speech-warm".into()).spawn(move || transcribe::warm(&models::path(&m)));
    }
}

/// Is the voice model light enough for live text while the user talks (Base / Small)? With
/// Large every live pass would hold another few hundred MB of RAM and compete with the final
/// recognition for the CPU.
pub fn speech_model_light() -> bool {
    speech_model().is_some_and(|m| m.id != "large-v3-turbo-q5")
}

/// Is the voice-command model loaded already?
pub fn speech_model_warm() -> bool {
    speech_model().is_some_and(|m| transcribe::is_warm(&models::path(&m)))
}

fn refresh_settings() {
    // Re-registering an existing page with no new items just notifies the Settings window.
    settings::page(PAGE, "", 0, vec![]);
}

/// Start downloading the chosen model (user action only).
pub fn download_chosen() {
    models::start_download(model(), refresh_settings);
    refresh_settings();
}

/// Register Settings → Captions. Call once at startup (any thread).
pub fn register_settings() {
    let on = enabled;
    let running = || models::state().running;
    let mut items = vec![
        settings::toggle(KEY_ENABLED, "Auto captions", false)
            .hint("Turn speech into captions on this PC, without internet. Nothing is downloaded until you press Download."),
        settings::choice(KEY_LANG, "Language", &["Auto", "Arabic", "English"], 0).visible_if(on),
        settings::choice(KEY_MODEL, "Model", &["Base · 150 MB", "Small · 490 MB", "Large v3 turbo · 575 MB"], 1)
            .hint("Base is fast with OK accuracy. Small is good for Arabic. Large v3 turbo is the most accurate and the slowest.")
            .visible_if(on),
    ];
    let labels = ["Download Base (148 MB)", "Download Small (488 MB)", "Download Large v3 turbo (574 MB)"];
    let deletes = ["Delete Base (148 MB)", "Delete Small (488 MB)", "Delete Large v3 turbo (574 MB)"];
    for (i, m) in MODELS.iter().copied().enumerate() {
        items.push(
            settings::button(labels[i], download_chosen)
                .visible_if(move || enabled() && settings::get_int(KEY_MODEL, 1) == i as i32 && !models::is_ready(&m) && !models::state().running),
        );
    }
    items.push(
        settings::live_note("Downloading the model… You can keep using Kinora.", || {
            let s = models::state();
            let mb = |b: u64| b as f64 / 1_048_576.0;
            let pct = if s.total > 0 { s.done as f64 * 100.0 / s.total as f64 } else { 0.0 };
            kinora_shell_core::trf!("Downloading the model… %d%% (%s of %s MB). You can keep using Kinora.", pct as i32, format!("{:.0}", mb(s.done)), format!("{:.0}", mb(s.total)))
        })
        .visible_if(running),
    );
    items.push(settings::note("Checking the downloaded file…").visible_if(|| models::state().verifying));
    items.push(settings::button("Cancel download", || {
        models::cancel();
        refresh_settings();
    })
    .visible_if(running));
    items.push(
        settings::note("The download did not finish. Press Download to continue where it stopped.")
            .visible_if(|| enabled() && !models::state().running && matches!(models::state().result, Some(Err(_)))),
    );
    items.push(settings::note("The chosen model is on this PC. Captions are ready in the video editor's Text panel.").visible_if(|| enabled() && models::is_ready(&model())));
    for (i, m) in MODELS.iter().copied().enumerate() {
        items.push(
            settings::button(deletes[i], move || {
                let _ = models::delete(&m);
                refresh_settings();
            })
            .visible_if(move || models::is_ready(&m) && !models::state().running),
        );
    }
    items.push(
        settings::note("Runs on the processor (CPU) with half of its cores at low priority, so games stay smooth. A 10-minute video takes about 1–3 minutes with Base and longer with bigger models. GPU acceleration is not included.")
            .visible_if(on),
    );
    settings::page(PAGE, "\u{E7F0}", 45, items);
}

/// A running transcription.
#[derive(Clone)]
pub struct Job {
    /// (0..1, English stage).
    pub progress: Arc<Mutex<(f32, &'static str)>>,
    pub cancel: Arc<AtomicBool>,
    pub result: Arc<Mutex<Option<Result<Vec<Word>, String>>>>,
}

impl Job {
    pub fn done(&self) -> bool {
        self.result.lock().is_some()
    }
}

/// Transcribe the audio of `media` with `model` on a background thread.
pub fn start(media: PathBuf, model: Model, lang: Lang) -> Job {
    let job = Job { progress: Arc::new(Mutex::new((0.0, "Reading audio"))), cancel: Arc::new(AtomicBool::new(false)), result: Arc::new(Mutex::new(None)) };
    let j = job.clone();
    std::thread::Builder::new()
        .name("kinora-captions".into())
        .spawn(move || {
            transcribe::below_normal_thread();
            let r = (|| {
                if !models::is_ready(&model) {
                    return Err("the model is not downloaded".to_string());
                }
                let samples = transcribe::extract_audio(&media, &j.cancel)?;
                *j.progress.lock() = (0.02, "Recognising speech");
                let p = j.progress.clone();
                transcribe::transcribe(&models::path(&model), &samples, lang, j.cancel.clone(), move |f| {
                    *p.lock() = (0.02 + 0.98 * f, "Recognising speech");
                })
            })();
            if j.cancel.load(Ordering::Relaxed) {
                *j.result.lock() = Some(Err("cancelled".into()));
            } else {
                *j.result.lock() = Some(r);
            }
        })
        .ok();
    job
}
