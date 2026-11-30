//! Preview audio: decode a processed mix once (in the background), then play it through cpal.
//!
//! Used by the video editor (source-time buffer played along the clip timeline) and by the
//! audio studio (an already-edited output buffer, played 1:1 when `clips` is empty).

use crate::mix::{mix_filter, video_mix_inputs, MixInput};
use crate::project::LoadedProject;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use kinora_project::{out_to_src, Clip, ProjectConfig, VoiceFx};
use parking_lot::Mutex;
use std::io::Read;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

pub const RATE: u32 = 48_000;

pub struct AudioShared {
    /// Interleaved stereo f32 at 48 kHz.
    pub samples: Mutex<Option<Arc<Vec<f32>>>>,
    /// Clip timeline used to map output time to buffer time; empty = 1:1.
    pub clips: Mutex<Vec<Clip>>,
    pub playing: AtomicBool,
    /// Output-time position (seconds) the callback is currently at.
    pub pos: Mutex<f64>,
    pub mute: AtomicBool,
    /// True while a new buffer is being prepared.
    pub busy: AtomicBool,
    /// Live peak level (0..1) of what is being played.
    pub level: Mutex<f32>,
    generation: AtomicU64,
}

pub struct AudioPreview {
    pub shared: Arc<AudioShared>,
    stop: crossbeam_channel::Sender<()>,
}

/// Run an ffmpeg graph and read its output as interleaved stereo f32 at [`RATE`].
pub fn run_graph(inputs: &[std::path::PathBuf], graph: &str, out_label: &str) -> Option<Vec<f32>> {
    let mut cmd = kinora_project::tool_command("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    for p in inputs {
        cmd.arg("-i").arg(p);
    }
    let mut child = cmd
        .args(["-filter_complex", graph, "-map", out_label, "-f", "f32le", "-ac", "2", "-ar", &RATE.to_string(), "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    let mut bytes = vec![];
    child.stdout.take()?.read_to_end(&mut bytes).ok()?;
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let _ = child.wait();
    if bytes.is_empty() {
        log::warn!("audio graph produced nothing: {err}");
        return None;
    }
    Some(bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// Mix + process the inputs of a screen recording in source time.
fn decode_video_mix(inputs: &[MixInput], duration: f64, voice: &VoiceFx) -> Option<Vec<f32>> {
    if inputs.is_empty() {
        return None;
    }
    let mut g = mix_filter(inputs, 0, duration + 0.5, "[mix]");
    // gain / loudness (fades are skipped in the source-time preview)
    let post = VoiceFx { fade_in: 0.0, fade_out: 0.0, ..*voice }.output_chain(duration);
    if post.is_empty() {
        g.push_str(";[mix]anull[out]");
    } else {
        g.push_str(&format!(";[mix]{post}[out]"));
    }
    let paths: Vec<_> = inputs.iter().map(|i| i.path.clone()).collect();
    run_graph(&paths, &g, "[out]")
}

impl AudioPreview {
    /// Start the output stream with no buffer.
    pub fn new(clips: Vec<Clip>) -> Option<Self> {
        let shared = Arc::new(AudioShared {
            samples: Mutex::new(None),
            clips: Mutex::new(clips),
            playing: AtomicBool::new(false),
            pos: Mutex::new(0.0),
            mute: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            level: Mutex::new(0.0),
            generation: AtomicU64::new(0),
        });
        let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(1);
        let sh = shared.clone();
        std::thread::Builder::new()
            .name("kinora-audio-preview".into())
            .spawn(move || {
                let host = cpal::default_host();
                let Some(dev) = host.default_output_device() else { return };
                let Ok(cfg) = dev.default_output_config() else { return };
                let ch = cfg.channels() as usize;
                let out_rate = cfg.sample_rate() as f64;
                let s3 = sh.clone();
                let stream = dev.build_output_stream::<f32, _, _>(
                    cfg.config(),
                    move |out: &mut [f32], _| {
                        out.iter_mut().for_each(|v| *v = 0.0);
                        if !s3.playing.load(Ordering::Relaxed) {
                            *s3.level.lock() = 0.0;
                            return;
                        }
                        let samples = s3.samples.lock().clone();
                        let clips = s3.clips.lock().clone();
                        let mut pos = s3.pos.lock();
                        let mute = s3.mute.load(Ordering::Relaxed);
                        let frames = out.len() / ch;
                        let mut peak = 0.0f32;
                        for f in 0..frames {
                            let to = *pos + f as f64 / out_rate;
                            if let (Some(s), false) = (&samples, mute) {
                                let ts = if clips.is_empty() { to } else { out_to_src(&clips, to).1 };
                                let i = (ts * RATE as f64) as usize * 2;
                                if i + 1 < s.len() {
                                    let (l, r) = (s[i], s[i + 1]);
                                    peak = peak.max(l.abs()).max(r.abs());
                                    for c in 0..ch {
                                        out[f * ch + c] = if c % 2 == 0 { l } else { r };
                                    }
                                }
                            }
                        }
                        *s3.level.lock() = peak;
                        *pos += frames as f64 / out_rate;
                    },
                    |e| log::warn!("preview audio: {e}"),
                    None,
                );
                let Ok(stream) = stream else { return };
                let _ = stream.play();
                let _ = stop_rx.recv();
                drop(stream);
            })
            .ok()?;
        Some(Self { shared, stop: stop_tx })
    }

    /// Video editor preview for a screen recording.
    pub fn start(lp: Arc<LoadedProject>, project: &ProjectConfig) -> Option<Self> {
        let me = Self::new(project.clips.clone())?;
        me.reload(lp, project);
        Some(me)
    }

    /// Re-decode the mix in the background (after audio settings changed).
    pub fn reload(&self, lp: Arc<LoadedProject>, project: &ProjectConfig) {
        let inputs = video_mix_inputs(&lp, project);
        let voice = project.audio.voice;
        let dur = lp.meta.duration;
        self.load_with(move || decode_video_mix(&inputs, dur, &voice));
    }

    /// Replace the buffer with the result of `f`, computed on a background thread.
    /// Older pending loads are discarded.
    pub fn load_with(&self, f: impl FnOnce() -> Option<Vec<f32>> + Send + 'static) {
        let gen = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.shared.busy.store(true, Ordering::Relaxed);
        let sh = self.shared.clone();
        std::thread::spawn(move || {
            let v = f();
            if sh.generation.load(Ordering::SeqCst) == gen {
                if let Some(v) = v {
                    *sh.samples.lock() = Some(Arc::new(v));
                }
                sh.busy.store(false, Ordering::Relaxed);
            }
        });
    }
}

impl Drop for AudioPreview {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}
