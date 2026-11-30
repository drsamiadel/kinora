//! Speech to words: ffmpeg extracts 16 kHz mono float audio, whisper.cpp (through whisper-rs)
//! recognises it with token timestamps, tokens are joined into words.
//!
//! Runs on the caller's thread (call it from a background thread): the thread is lowered to
//! below-normal priority and whisper gets half of the CPU cores, so a game keeps its frames.

use kinora_project::captions::Word;
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Auto,
    Arabic,
    English,
}

impl Lang {
    pub const ALL: [Lang; 3] = [Lang::Auto, Lang::Arabic, Lang::English];
    pub fn label(self) -> &'static str {
        match self {
            Lang::Auto => "Auto",
            Lang::Arabic => "Arabic",
            Lang::English => "English",
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Lang::Auto => "auto",
            Lang::Arabic => "ar",
            Lang::English => "en",
        }
    }
    pub fn from_index(i: i32) -> Lang {
        Lang::ALL[(i.max(0) as usize).min(2)]
    }
}

/// Threads for whisper: half of the logical cores (at least 1, at most 8).
pub fn threads() -> i32 {
    if let Some(n) = std::env::var("KINORA_WHISPER_THREADS").ok().and_then(|v| v.parse::<i32>().ok()) {
        return n.clamp(1, 64);
    }
    std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(2).clamp(1, 8) as i32
}

/// Share of the CPU that is idle right now (0..1), sampled over ~120 ms. `None` off Windows.
pub fn idle_share() -> Option<f64> {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
        }
        let sample = || {
            let (mut i, mut k, mut u) = (0u64, 0u64, 0u64);
            // SAFETY: three valid out pointers (FILETIME is two u32 = one u64).
            (unsafe { GetSystemTimes(&mut i, &mut k, &mut u) } != 0).then_some((i, k + u))
        };
        let (i0, t0) = sample()?;
        std::thread::sleep(std::time::Duration::from_millis(120));
        let (i1, t1) = sample()?;
        let total = t1.saturating_sub(t0);
        (total > 0).then(|| (i1.saturating_sub(i0) as f64 / total as f64).clamp(0.0, 1.0))
    }
    #[cfg(not(windows))]
    None
}

/// Threads for a voice command: [`threads`] when the CPU is free, fewer when other programs
/// (a game, a render) keep it busy. whisper's worker threads wait for each other at every step,
/// so on a saturated CPU more threads made a 5 s command take minutes.
pub fn voice_threads() -> i32 {
    let max = threads();
    if std::env::var("KINORA_WHISPER_THREADS").is_ok() {
        return max;
    }
    let logical = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) as f64;
    match idle_share() {
        Some(idle) => ((idle * logical * 0.6).floor() as i32).clamp(2, max.max(2)),
        None => max,
    }
}

/// Lower the calling thread's priority (Windows; no-op elsewhere).
pub fn below_normal_thread() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(h: isize, p: i32) -> i32;
        }
        // SAFETY: pseudo handle of the current thread; THREAD_PRIORITY_BELOW_NORMAL = -1.
        unsafe {
            SetThreadPriority(GetCurrentThread(), -1);
        }
    }
}

/// Decode the audio of `src` (any file ffmpeg reads) from `start` seconds, as 16 kHz mono f32.
pub fn extract_audio(src: &Path, cancel: &AtomicBool) -> Result<Vec<f32>, String> {
    let mut cmd = kinora_project::tool_command("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(src)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000 | 0x0000_4000); // no window, below normal priority
    }
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let et = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let mut bytes = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cancelled".into());
        }
        let n = out.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
    }
    let st = child.wait().map_err(|e| e.to_string())?;
    let e = et.join().unwrap_or_default();
    if !st.success() {
        return Err(e.lines().last().unwrap_or("ffmpeg could not read the audio").trim().to_string());
    }
    let samples: Vec<f32> = bytes.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
    if samples.len() < 1600 {
        return Err("no audio in this file".into());
    }
    Ok(samples)
}

/// Join whisper tokens (text pieces with times in seconds) into words: a piece starting with a
/// space starts a new word. Bytes are joined before decoding, so Arabic letters split across
/// tokens come out whole.
pub fn tokens_to_words(tokens: &[(Vec<u8>, f64, f64)]) -> Vec<Word> {
    let mut words: Vec<(Vec<u8>, f64, f64)> = vec![];
    for (bytes, t0, t1) in tokens {
        if bytes.is_empty() {
            continue;
        }
        let starts = bytes[0] == b' ';
        match words.last_mut() {
            Some(w) if !starts => {
                w.0.extend_from_slice(bytes);
                w.2 = w.2.max(*t1);
            }
            _ => words.push((bytes.clone(), *t0, *t1)),
        }
    }
    words
        .into_iter()
        .map(|(b, s, e)| Word { text: String::from_utf8_lossy(&b).trim().to_string(), start: s, end: e.max(s) })
        .filter(|w| !w.text.is_empty())
        .collect()
}

/// Spread words evenly over `[a, b]` when whisper gave no usable token times.
fn spread(words: &mut [Word], a: f64, b: f64) {
    let total: usize = words.iter().map(|w| w.text.chars().count().max(1)).sum();
    let mut t = a;
    for w in words.iter_mut() {
        let d = (b - a) * w.text.chars().count().max(1) as f64 / total.max(1) as f64;
        w.start = t;
        w.end = t + d;
        t += d;
    }
}

/// Recognise speech in `samples` (16 kHz mono) with the ggml model at `model`. `progress` gets
/// 0..1. Times are seconds from the first sample.
#[cfg(feature = "whisper")]
pub fn transcribe(model: &Path, samples: &[f32], lang: Lang, cancel: Arc<AtomicBool>, progress: impl FnMut(f32) + 'static) -> Result<Vec<Word>, String> {
    use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};
    below_normal_thread();
    let ctx = WhisperContext::new_with_params(model, WhisperContextParameters::default()).map_err(|e| format!("model: {e}"))?;
    let mut state = ctx.create_state().map_err(|e| format!("whisper: {e}"))?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    params.set_n_threads(threads());
    params.set_language(Some(lang.code()));
    params.set_translate(false);
    params.set_token_timestamps(true);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_special(false);
    params.set_print_timestamps(false);
    params.set_suppress_blank(true);
    let mut progress = progress;
    params.set_progress_callback_safe(move |p: i32| progress((p as f32 / 100.0).clamp(0.0, 1.0)));
    // whisper-rs 0.16's `set_abort_callback_safe` casts its boxed closure to the wrong type, so
    // the flag is passed directly: `cancel` outlives `state.full` below.
    unsafe extern "C" fn abort_cb(data: *mut std::ffi::c_void) -> bool {
        // SAFETY: `data` is the `AtomicBool` inside `cancel`, alive for the whole call.
        unsafe { (*(data as *const AtomicBool)).load(Ordering::Relaxed) }
    }
    // SAFETY: see above.
    unsafe {
        params.set_abort_callback(Some(abort_cb));
        params.set_abort_callback_user_data(Arc::as_ptr(&cancel) as *mut std::ffi::c_void);
    }
    state.full(params, samples).map_err(|e| if cancel.load(Ordering::Relaxed) { "cancelled".to_string() } else { format!("whisper: {e}") })?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let eot = ctx.token_eot();
    let mut words = vec![];
    for i in 0..state.full_n_segments() {
        let Some(seg) = state.get_segment(i) else { continue };
        let (a, b) = (seg.start_timestamp() as f64 / 100.0, seg.end_timestamp() as f64 / 100.0);
        let mut toks = vec![];
        for j in 0..seg.n_tokens() {
            let Some(tok) = seg.get_token(j) else { continue };
            if tok.token_id() >= eot {
                continue; // special and timestamp tokens
            }
            let d = tok.token_data();
            let bytes = tok.to_bytes().map(|b| b.to_vec()).unwrap_or_default();
            toks.push((bytes, d.t0 as f64 / 100.0, d.t1 as f64 / 100.0));
        }
        let mut w = tokens_to_words(&toks);
        let bad = w.is_empty() || w.iter().any(|x| x.start < a - 0.5 || x.end > b + 0.5) || w.iter().all(|x| x.end - x.start < 1e-3);
        if bad && !w.is_empty() {
            spread(&mut w, a, b);
        }
        words.extend(w);
    }
    Ok(words)
}

/// Plain text of a short utterance (voice commands): no timestamps, one pass, the loaded model
/// kept for the next call (a second utterance starts without reloading it). Returns the text
/// and the language whisper used (`"ar"`, `"en"`, …).
#[cfg(feature = "whisper")]
pub fn transcribe_text(model: &Path, samples: &[f32], lang: Lang, cancel: Arc<AtomicBool>) -> Result<(String, String), String> {
    transcribe_text_ctx(model, samples, lang, cancel, Some(audio_ctx_for(samples.len())))
}

/// Encoder frames for a clip of `n` samples (16 kHz): whisper always encodes a 30 s window
/// (1500 frames, 50 per second) unless told otherwise, so a 3 s command cost as much as 30 s of
/// audio. The clip plus a little margin keeps the accuracy and cuts the work several times.
pub fn audio_ctx_for(n: usize) -> i32 {
    let frames = (n as f64 / 16000.0 * 50.0).ceil() as i32;
    (frames + 100).clamp(320, 1500)
}

#[cfg(feature = "whisper")]
static CACHE: parking_lot::Mutex<Option<(std::path::PathBuf, Arc<whisper_rs::WhisperContext>)>> = parking_lot::Mutex::new(None);

/// Is `model` loaded (a voice command would start without loading it)? Never waits.
#[cfg(feature = "whisper")]
pub fn is_warm(model: &Path) -> bool {
    CACHE.try_lock().is_some_and(|c| matches!(c.as_ref(), Some((p, _)) if p == model))
}

#[cfg(not(feature = "whisper"))]
pub fn is_warm(_model: &Path) -> bool {
    false
}

#[cfg(feature = "whisper")]
fn speech_ctx(model: &Path) -> Result<Arc<whisper_rs::WhisperContext>, String> {
    use whisper_rs::{WhisperContext, WhisperContextParameters};
    let mut c = CACHE.lock();
    match c.as_ref() {
        Some((p, ctx)) if p == model => {
            let ctx = ctx.clone();
            drop(c);
            touch_and_reap();
            Ok(ctx)
        }
        _ => {
            *c = None; // free the previous model before loading another
            let mut cp = WhisperContextParameters::default();
            cp.flash_attn(std::env::var("KINORA_WHISPER_FA").map(|v| v == "1").unwrap_or(false));
            let ctx = Arc::new(WhisperContext::new_with_params(model, cp).map_err(|e| format!("model: {e}"))?);
            *c = Some((model.to_path_buf(), ctx.clone()));
            drop(c);
            touch_and_reap();
            Ok(ctx)
        }
    }
}

/// When the voice model was last used.
#[cfg(feature = "whisper")]
static LAST_USE: parking_lot::Mutex<Option<std::time::Instant>> = parking_lot::Mutex::new(None);
#[cfg(feature = "whisper")]
static REAPER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The voice model is freed after this long unused (a Large model is ~600 MB of RAM; Kinora
/// should stay light between requests).
#[cfg(feature = "whisper")]
const UNLOAD_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Mark the model as used and make sure one background thread frees it once idle.
#[cfg(feature = "whisper")]
fn touch_and_reap() {
    *LAST_USE.lock() = Some(std::time::Instant::now());
    if REAPER.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("kinora-speech-unload".into()).spawn(|| loop {
        std::thread::sleep(std::time::Duration::from_secs(10));
        let idle = LAST_USE.lock().map_or(true, |t| t.elapsed() >= UNLOAD_AFTER);
        if idle {
            // Running recognitions hold their own Arc: the memory goes when the last one ends.
            if let Some(mut c) = CACHE.try_lock() {
                *c = None;
                REAPER.store(false, Ordering::SeqCst);
                log::info!("captions: voice model unloaded (idle)");
                return;
            }
        }
    });
    if spawned.is_err() {
        REAPER.store(false, Ordering::SeqCst);
    }
}

/// Load the voice-command model now (while the user is still talking) so recognition starts
/// at once when they stop.
#[cfg(feature = "whisper")]
pub fn warm(model: &Path) {
    let _ = speech_ctx(model);
}

#[cfg(not(feature = "whisper"))]
pub fn warm(_model: &Path) {}

#[cfg(feature = "whisper")]
extern "C" {
    /// Kinora patch in whisper.cpp: languages automatic detection may pick on this thread.
    fn kinora_whisper_set_lang_filter(csv: *const std::ffi::c_char);
}

/// Limits automatic language detection on this thread until dropped.
#[cfg(feature = "whisper")]
struct LangFilter;

#[cfg(feature = "whisper")]
impl LangFilter {
    fn set(csv: &str) -> LangFilter {
        let c = std::ffi::CString::new(csv).unwrap_or_default();
        // SAFETY: a valid NUL-terminated string, copied by the callee.
        unsafe { kinora_whisper_set_lang_filter(c.as_ptr()) };
        LangFilter
    }
}

#[cfg(feature = "whisper")]
impl Drop for LangFilter {
    fn drop(&mut self) {
        // SAFETY: null clears the filter.
        unsafe { kinora_whisper_set_lang_filter(std::ptr::null()) };
    }
}

#[cfg(feature = "whisper")]
pub fn transcribe_text_ctx(model: &Path, samples: &[f32], lang: Lang, cancel: Arc<AtomicBool>, audio_ctx: Option<i32>) -> Result<(String, String), String> {
    use whisper_rs::{FullParams, SamplingStrategy};
    if samples.len() < 1600 {
        return Ok((String::new(), lang.code().to_owned()));
    }
    let ctx = speech_ctx(model)?;
    // "Auto" for a voice command means Arabic or English: never another language.
    let _filter = (lang == Lang::Auto).then(|| LangFilter::set("ar,en"));
    let mut state = ctx.create_state().map_err(|e| format!("whisper: {e}"))?;
    let mut params = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
    if let Some(a) = audio_ctx {
        params.set_audio_ctx(a);
    }
    // A voice command is interactive: whisper's fallback re-decodes at higher temperatures
    // when it is unsure, which can multiply the time; one pass is enough for a short clip.
    params.set_temperature_inc(0.0);
    params.set_n_threads(voice_threads());
    params.set_language(Some(lang.code()));
    params.set_translate(false);
    params.set_no_context(true);
    params.set_single_segment(false);
    params.set_print_progress(false);
    params.set_print_realtime(false);
    params.set_print_special(false);
    params.set_print_timestamps(false);
    params.set_suppress_blank(true);
    unsafe extern "C" fn abort_cb(data: *mut std::ffi::c_void) -> bool {
        // SAFETY: `data` is the `AtomicBool` inside `cancel`, alive for the whole call.
        unsafe { (*(data as *const AtomicBool)).load(Ordering::Relaxed) }
    }
    // SAFETY: `cancel` outlives `state.full` below (see `transcribe`).
    unsafe {
        params.set_abort_callback(Some(abort_cb));
        params.set_abort_callback_user_data(Arc::as_ptr(&cancel) as *mut std::ffi::c_void);
    }
    state.full(params, samples).map_err(|e| if cancel.load(Ordering::Relaxed) { "cancelled".to_string() } else { format!("whisper: {e}") })?;
    if cancel.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    let mut text = String::new();
    for i in 0..state.full_n_segments() {
        if let Some(seg) = state.get_segment(i) {
            if let Ok(t) = seg.to_str_lossy() {
                text.push_str(&t);
            }
        }
    }
    let used = whisper_rs::get_lang_str(state.full_lang_id_from_state()).unwrap_or(lang.code()).to_owned();
    touch_and_reap(); // the idle minute starts when the request is done
    Ok((clean_utterance(&text), used))
}

#[cfg(not(feature = "whisper"))]
pub fn transcribe_text(_model: &Path, _samples: &[f32], _lang: Lang, _cancel: Arc<AtomicBool>) -> Result<(String, String), String> {
    Err("this build of Kinora has no captions engine".into())
}

/// Trim whisper's filler from a short utterance: bracketed noise tags (`[BLANK_AUDIO]`,
/// `(music)`), repeated spaces.
pub fn clean_utterance(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0i32;
    for c in s.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(not(feature = "whisper"))]
pub fn transcribe(_model: &Path, _samples: &[f32], _lang: Lang, _cancel: Arc<AtomicBool>, _progress: impl FnMut(f32) + 'static) -> Result<Vec<Word>, String> {
    Err("this build of Kinora has no captions engine".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_tokens_into_words() {
        let ar = "مرحبا".as_bytes();
        // an Arabic word split in the middle of a UTF-8 sequence
        let toks = vec![
            (b" Hello".to_vec(), 0.0, 0.4),
            (b" wor".to_vec(), 0.4, 0.6),
            (b"ld.".to_vec(), 0.6, 0.9),
            ([b" ".as_slice(), &ar[..3]].concat(), 1.0, 1.2),
            (ar[3..].to_vec(), 1.2, 1.5),
        ];
        let w = tokens_to_words(&toks);
        assert_eq!(w.iter().map(|x| x.text.as_str()).collect::<Vec<_>>(), vec!["Hello", "world.", "مرحبا"]);
        assert_eq!((w[1].start, w[1].end), (0.4, 0.9));
    }

    #[test]
    fn cleans_utterances() {
        assert_eq!(clean_utterance(" [BLANK_AUDIO]  Start a timer  (music) "), "Start a timer");
        assert_eq!(clean_utterance(" شغّل مؤقت ٢٥ دقيقة"), "شغّل مؤقت ٢٥ دقيقة");
    }

    #[test]
    fn spreads_words() {
        let mut w = vec![Word { text: "ab".into(), start: 0.0, end: 0.0 }, Word { text: "abcd".into(), start: 0.0, end: 0.0 }];
        spread(&mut w, 1.0, 4.0);
        assert!((w[0].end - 2.0).abs() < 1e-9 && (w[1].end - 4.0).abs() < 1e-9);
    }

    /// Generates speech-free audio with ffmpeg and runs whisper on it with the tiny model from
    /// KINORA_MODEL_DIR. `cargo test -p kinora-captions -- --ignored whisper`
    #[cfg(feature = "whisper")]
    #[test]
    #[ignore]
    fn whisper_runs_on_a_file() {
        let dir = std::path::PathBuf::from(std::env::var("KINORA_MODEL_DIR").expect("KINORA_MODEL_DIR"));
        let model = crate::models::path_in(&dir, &crate::models::TINY);
        let audio = std::env::var("KINORA_TEST_AUDIO").map(std::path::PathBuf::from).expect("KINORA_TEST_AUDIO");
        let c = Arc::new(AtomicBool::new(false));
        let s = extract_audio(&audio, &c).unwrap();
        let t0 = std::time::Instant::now();
        let words = transcribe(&model, &s, Lang::Auto, c, |_| {}).unwrap();
        let cues = kinora_project::captions::cues_from_words(&words);
        eprintln!("{} words in {:.1}s: {:?}", words.len(), t0.elapsed().as_secs_f64(), cues);
        print!("{}", kinora_project::captions::to_srt(&cues));
    }

    /// Voice-command speed: full 30 s window vs. one sized to the clip.
    /// `KINORA_MODEL=<ggml file> KINORA_TEST_AUDIO=<wav> cargo test --release -p kinora-captions -- --ignored voice_speed --nocapture`
    #[cfg(feature = "whisper")]
    #[test]
    #[ignore]
    fn voice_speed() {
        let model = std::path::PathBuf::from(std::env::var("KINORA_MODEL").expect("KINORA_MODEL"));
        let audio = std::path::PathBuf::from(std::env::var("KINORA_TEST_AUDIO").expect("KINORA_TEST_AUDIO"));
        let c = Arc::new(AtomicBool::new(false));
        let s = extract_audio(&audio, &c).unwrap();
        let t = std::time::Instant::now();
        warm(&model);
        eprintln!("load {:.2}s, clip {:.1}s, threads {} (voice {})", t.elapsed().as_secs_f64(), s.len() as f64 / 16000.0, threads(), voice_threads());
        eprintln!("system: {}", whisper_rs::print_system_info());
        let small = Some(audio_ctx_for(s.len()));
        for (ctx, l) in [(small, Lang::English), (small, Lang::Auto), (None, Lang::English)] {
            let t = std::time::Instant::now();
            let (text, lang) = transcribe_text_ctx(&model, &s, l, c.clone(), ctx).unwrap();
            eprintln!("ctx {ctx:?} {l:?}: {:.2}s [{lang}] {text}", t.elapsed().as_secs_f64());
        }
    }
}
