//! Adhan playback: the user's own audio file (MP3 / WAV, decoded with `kinora_quran::audio`'s
//! symphonia decoder and resampler) on its own cpal output stream with its own volume, a short
//! system sound, or the tasbeeh tick. Nothing is downloaded.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
#[cfg(windows)]
use windows::core::PCWSTR;
#[cfg(windows)]
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_NODEFAULT};

static PLAYING: AtomicBool = AtomicBool::new(false);
static GEN: AtomicU64 = AtomicU64::new(0);

/// Longest an adhan file plays (minutes).
const MAX_SECS: u64 = 8 * 60;

/// Is an adhan file playing?
pub fn playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
}

/// Stop the adhan (no-op when nothing plays).
pub fn stop() {
    GEN.fetch_add(1, Ordering::SeqCst);
}

/// A short system notification sound.
#[cfg(not(windows))]
pub fn system_sound() {
    std::thread::spawn(|| {
        let _ = std::process::Command::new("/usr/bin/afplay").arg("/System/Library/Sounds/Glass.aiff").status();
    });
}

/// A short system notification sound.
#[cfg(windows)]
pub fn system_sound() {
    let w: Vec<u16> = "Notification.Reminder".encode_utf16().chain([0]).collect();
    unsafe {
        if !PlaySoundW(PCWSTR(w.as_ptr()), None, SND_ALIAS | SND_ASYNC | SND_NODEFAULT).as_bool() {
            let d: Vec<u16> = "SystemNotification".encode_utf16().chain([0]).collect();
            let _ = PlaySoundW(PCWSTR(d.as_ptr()), None, SND_ALIAS | SND_ASYNC);
        }
    }
}

struct Out {
    _stream: cpal::Stream,
    rate: u32,
    channels: usize,
    queue: Arc<Mutex<VecDeque<f32>>>,
}

fn open_output(volume: f32) -> Result<Out, String> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let dev = host.default_output_device().ok_or("no audio output device")?;
    let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
    let channels = cfg.channels() as usize;
    let rate = cfg.sample_rate();
    let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
    let q = queue.clone();
    let vol = volume.clamp(0.0, 1.0);
    let fill = move |out: &mut [f32]| {
        let mut q = q.lock();
        for o in out.iter_mut() {
            *o = q.pop_front().unwrap_or(0.0) * vol;
        }
    };
    let on_err = |e: cpal::Error| log::warn!("faith audio: {e}");
    let stream = match cfg.sample_format() {
        cpal::SampleFormat::I16 => {
            let mut tmp: Vec<f32> = Vec::new();
            dev.build_output_stream::<i16, _, _>(
                cfg.config(),
                move |out: &mut [i16], _| {
                    tmp.resize(out.len(), 0.0);
                    fill(&mut tmp);
                    for (o, s) in out.iter_mut().zip(&tmp) {
                        *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                    }
                },
                on_err,
                None,
            )
        }
        _ => {
            dev.build_output_stream::<f32, _, _>(cfg.config(), move |out: &mut [f32], _| fill(out), on_err, None)
        }
    }
    .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;
    Ok(Out { _stream: stream, rate, channels, queue })
}

/// Play an audio file (stops a previous one). Runs on its own thread; returns at once.
pub fn play_file(path: PathBuf, volume: f32) {
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new().name("kinora-adhan".into()).spawn(move || {
        PLAYING.store(true, Ordering::SeqCst);
        if let Err(e) = run_file(&path, volume, gen) {
            log::warn!("faith: adhan file {}: {e}", path.display());
            if GEN.load(Ordering::SeqCst) == gen {
                system_sound();
            }
        }
        if GEN.load(Ordering::SeqCst) == gen {
            PLAYING.store(false, Ordering::SeqCst);
        }
    });
}

fn run_file(path: &std::path::Path, volume: f32, gen: u64) -> Result<(), String> {
    use kinora_quran::audio::{Decoder, Resampler};
    let mut dec = Decoder::open(path)?;
    let out = open_output(volume)?;
    let mut rs: Option<Resampler> = None;
    let mut buf = Vec::new();
    let start = Instant::now();
    let ahead = out.rate as usize * out.channels; // one second queued
    let alive = || GEN.load(Ordering::SeqCst) == gen && start.elapsed().as_secs() < MAX_SECS;
    loop {
        if !alive() {
            return Ok(());
        }
        if out.queue.lock().len() > ahead {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        }
        let Some(chunk) = dec.next_chunk() else { break };
        let r = rs.get_or_insert_with(|| Resampler::new(dec.rate, dec.channels, out.rate, out.channels));
        buf.clear();
        r.process(&chunk, &mut buf);
        out.queue.lock().extend(buf.iter().copied());
    }
    // Let the tail play out.
    while alive() && !out.queue.lock().is_empty() {
        std::thread::sleep(Duration::from_millis(40));
    }
    std::thread::sleep(Duration::from_millis(150));
    Ok(())
}

/// A soft click for the tasbeeh counter (synthesised; short).
pub fn tick() {
    let _ = std::thread::Builder::new().name("kinora-tick".into()).spawn(|| {
        let Ok(out) = open_output(0.35) else { return };
        let n = (out.rate as f32 * 0.025) as usize;
        let mut q = out.queue.lock();
        for i in 0..n {
            let t = i as f32 / out.rate as f32;
            let s = (t * 2_200.0 * std::f32::consts::TAU).sin() * (-t * 260.0).exp();
            for _ in 0..out.channels {
                q.push_back(s);
            }
        }
        drop(q);
        std::thread::sleep(Duration::from_millis(120));
    });
}
