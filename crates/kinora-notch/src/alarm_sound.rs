//! Alarm sounds: generated tones (no files shipped), Windows' looping alarm sound, or the user's
//! own audio file (MP3 / WAV, decoded with `kinora_quran::audio`'s symphonia decoder and
//! resampler, like the adhan player), looped on its own cpal output stream with its own volume.
//!
//! A ring rises from a softer start to the chosen volume over the first half minute and keeps
//! the PC and the display awake while it lasts (`SetThreadExecutionState` on the player thread,
//! dropped when the thread ends). Everything runs on a player thread; [`stop`] ends it at once
//! (the output stream is dropped, nothing queued keeps playing).

use std::collections::VecDeque;
use std::f32::consts::TAU;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ALIAS, SND_ASYNC, SND_FLAGS, SND_LOOP, SND_NODEFAULT};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED};

use crate::alarms::Tone;

static GEN: AtomicU64 = AtomicU64::new(0);
static PLAYING: AtomicBool = AtomicBool::new(false);

/// Windows' looping alarm sound (Settings → Sound → Alarm 1).
const WIN_ALARM: &str = "Notification.Looping.Alarm";

/// Is an alarm sound (or a preview) playing?
pub fn playing() -> bool {
    PLAYING.load(Ordering::Relaxed)
}

/// Stop the alarm sound or preview (no-op when nothing plays).
pub fn stop() {
    GEN.fetch_add(1, Ordering::SeqCst);
}

/// Ring: loop `tone` (or `file`) at `volume` (0..1) until [`stop`] or `max_secs`.
pub fn ring(tone: Tone, file: &str, volume: f32, max_secs: u64) {
    start(tone, file.to_owned(), volume, Duration::from_secs(max_secs), true);
}

/// A few seconds of the sound at full chosen volume (the alarm editor's "test" button).
pub fn preview(tone: Tone, file: &str, volume: f32) {
    start(tone, file.to_owned(), volume, Duration::from_millis(3500), false);
}

fn start(tone: Tone, file: String, volume: f32, limit: Duration, ring: bool) {
    let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new().name("kinora-alarm-sound".into()).spawn(move || {
        PLAYING.store(true, Ordering::SeqCst);
        if ring {
            // Keep the PC (it may just have woken for this alarm) and the display on while it rings.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
        }
        let p = Player { gen, start: Instant::now(), limit, volume: volume.clamp(0.0, 1.0), ramp: ring, gentle: tone == Tone::Gentle };
        let played = match tone {
            Tone::Windows => p.windows_sound(),
            Tone::Custom if !file.trim().is_empty() => match p.file(Path::new(file.trim())) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("notch: alarm file {file}: {e}");
                    false
                }
            },
            _ => p.synth(tone).is_ok(),
        };
        if !played && p.alive() {
            // The chosen sound failed: a generated tone still wakes the user.
            if p.synth(Tone::Beacon).is_err() {
                p.windows_sound();
            }
        }
        if ring {
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
        if GEN.load(Ordering::SeqCst) == gen {
            PLAYING.store(false, Ordering::SeqCst);
        }
    });
}

struct Player {
    gen: u64,
    start: Instant,
    limit: Duration,
    volume: f32,
    /// Rise from a softer start (rings, not previews).
    ramp: bool,
    /// Slow rise (the "Gentle rise" tone).
    gentle: bool,
}

impl Player {
    fn alive(&self) -> bool {
        GEN.load(Ordering::SeqCst) == self.gen && self.start.elapsed() < self.limit
    }

    /// Gain now: the volume, rising over the first 30 s (60 s for "Gentle rise").
    fn gain(&self) -> f32 {
        self.volume * ramp_gain(self.start.elapsed().as_secs_f32(), self.ramp, self.gentle)
    }

    fn windows_sound(&self) -> bool {
        let w = kinora_shell_core::util::wide(WIN_ALARM);
        let ok = unsafe { PlaySoundW(PCWSTR(w.as_ptr()), None, SND_ALIAS | SND_ASYNC | SND_LOOP | SND_NODEFAULT) }.as_bool();
        if !ok {
            return false;
        }
        while self.alive() {
            std::thread::sleep(Duration::from_millis(50));
        }
        unsafe {
            let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
        }
        true
    }

    fn synth(&self, tone: Tone) -> Result<(), String> {
        let out = Out::open()?;
        let pat = pattern(tone, out.rate);
        if pat.is_empty() {
            return Err("empty pattern".into());
        }
        let ahead = out.rate as usize * out.channels / 4; // a quarter second queued
        let mut i = 0usize;
        let mut chunk: Vec<f32> = Vec::new();
        while self.alive() {
            if out.queue.lock().len() > ahead {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            let g = self.gain();
            chunk.clear();
            for _ in 0..out.rate as usize / 20 {
                let s = pat[i] * g;
                i = (i + 1) % pat.len();
                for _ in 0..out.channels {
                    chunk.push(s);
                }
            }
            out.queue.lock().extend(chunk.iter().copied());
        }
        Ok(())
    }

    fn file(&self, path: &Path) -> Result<(), String> {
        use kinora_quran::audio::{Decoder, Resampler};
        let out = Out::open()?;
        let ahead = out.rate as usize * out.channels / 2;
        let mut buf = Vec::new();
        let mut first = true;
        while self.alive() {
            let mut dec = Decoder::open(path)?;
            let mut rs = Resampler::new(dec.rate, dec.channels, out.rate, out.channels);
            let mut any = false;
            while self.alive() {
                if out.queue.lock().len() > ahead {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                let Some(chunk) = dec.next_chunk() else { break };
                any = true;
                buf.clear();
                rs.process(&chunk, &mut buf);
                let g = self.gain();
                out.queue.lock().extend(buf.iter().map(|s| s * g));
            }
            if !any {
                // Nothing decodable: no busy loop; let the caller fall back to a tone.
                return if first { Err("no audio in the file".into()) } else { Ok(()) };
            }
            first = false;
            // A short breath between repeats.
            let gap = out.rate as usize * out.channels * 4 / 10;
            out.queue.lock().extend(std::iter::repeat_n(0.0, gap));
        }
        Ok(())
    }
}

/// Volume envelope of a ring: from 35 % up to 100 % over 30 s (from 5 % over 60 s when
/// `gentle`); flat when not ramping (previews).
pub fn ramp_gain(t: f32, ramp: bool, gentle: bool) -> f32 {
    if !ramp {
        return 1.0;
    }
    let (from, secs) = if gentle { (0.05, 60.0) } else { (0.35, 30.0) };
    from + (1.0 - from) * (t / secs).clamp(0.0, 1.0)
}

struct Out {
    _stream: cpal::Stream,
    rate: u32,
    channels: usize,
    queue: Arc<Mutex<VecDeque<f32>>>,
}

impl Out {
    fn open() -> Result<Out, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or("no audio output device")?;
        let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
        let channels = cfg.channels() as usize;
        let rate = cfg.sample_rate();
        let queue: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let q = queue.clone();
        let fill = move |out: &mut [f32]| {
            let mut q = q.lock();
            for o in out.iter_mut() {
                *o = q.pop_front().unwrap_or(0.0);
            }
        };
        let on_err = |e: cpal::Error| log::warn!("notch: alarm audio: {e}");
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
}

// ---- tones ---------------------------------------------------------------------------------------

/// Short attack / release so tones never click.
fn env(t: f32, len: f32) -> f32 {
    let a = 0.006;
    if t < a {
        t / a
    } else if t > len - a {
        ((len - t) / a).max(0.0)
    } else {
        1.0
    }
}

/// Add a beep of `len` s at `freq` starting at `at` s.
fn beep(buf: &mut [f32], rate: u32, at: f32, len: f32, freq: f32, amp: f32, square: bool) {
    let r = rate as f32;
    let i0 = (at * r) as usize;
    let n = (len * r) as usize;
    for k in 0..n {
        let Some(s) = buf.get_mut(i0 + k) else { break };
        let t = k as f32 / r;
        let ph = t * freq * TAU;
        let w = if square {
            // A softened square (odd harmonics): bright like a clock radio, not harsh.
            ph.sin() + (ph * 3.0).sin() / 3.0 + (ph * 5.0).sin() / 5.0
        } else {
            ph.sin() + 0.25 * (ph * 2.0).sin()
        };
        *s += w * amp * env(t, len);
    }
}

/// Add a bell strike (inharmonic partials, exponential decay).
fn bell(buf: &mut [f32], rate: u32, at: f32, len: f32, freq: f32, amp: f32) {
    let r = rate as f32;
    let i0 = (at * r) as usize;
    let n = (len * r) as usize;
    for k in 0..n {
        let Some(s) = buf.get_mut(i0 + k) else { break };
        let t = k as f32 / r;
        let ph = t * freq * TAU;
        let w = ph.sin() * (-t * 2.2).exp() + 0.5 * (ph * 2.76).sin() * (-t * 4.0).exp() + 0.25 * (ph * 5.4).sin() * (-t * 7.0).exp();
        *s += w * amp * env(t, len);
    }
}

/// One period of a generated tone (mono, peak ≤ 0.9), looped by the player.
pub fn pattern(tone: Tone, rate: u32) -> Vec<f32> {
    let rate = rate.clamp(8_000, 192_000);
    let secs = |s: f32| vec![0.0f32; (s * rate as f32) as usize];
    let mut b;
    match tone {
        Tone::Chime => {
            b = secs(2.6);
            bell(&mut b, rate, 0.0, 1.3, 659.3, 0.5);
            bell(&mut b, rate, 1.3, 1.3, 523.3, 0.5);
        }
        Tone::Digital => {
            b = secs(1.2);
            for i in 0..4 {
                beep(&mut b, rate, i as f32 * 0.13, 0.07, 1975.5, 0.32, true);
            }
        }
        Tone::Gentle => {
            b = secs(2.0);
            let r = rate as f32;
            let n = (1.4 * r) as usize;
            for (k, s) in b.iter_mut().take(n).enumerate() {
                let t = k as f32 / r;
                let sw = (t / 1.4 * std::f32::consts::PI).sin();
                let ph = t * TAU;
                *s = (0.6 * (ph * 523.3).sin() + 0.4 * (ph * 784.0).sin()) * sw * sw * 0.7;
            }
        }
        // Beacon (also the fallback for Windows / a broken file).
        _ => {
            b = secs(1.0);
            beep(&mut b, rate, 0.0, 0.13, 880.0, 0.55, false);
            beep(&mut b, rate, 0.19, 0.13, 1174.7, 0.55, false);
        }
    }
    // Normalize the peak so every tone sits at the same loudness.
    let peak = b.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    if peak > 0.0 {
        let k = 0.9 / peak;
        for s in &mut b {
            *s *= k;
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tones_are_audible_and_bounded() {
        for t in [Tone::Beacon, Tone::Chime, Tone::Digital, Tone::Gentle, Tone::Windows, Tone::Custom] {
            let p = pattern(t, 48_000);
            assert!(p.len() >= 48_000, "{t:?} period too short");
            let peak = p.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.85..=0.9001).contains(&peak), "{t:?} peak {peak}");
            assert!(p.iter().all(|s| s.is_finite()));
            // Starts and ends quietly (no click at the loop point).
            assert!(p[0].abs() < 0.05 && p[p.len() - 1].abs() < 0.05, "{t:?} clicks");
        }
    }

    #[test]
    fn ramp() {
        assert_eq!(ramp_gain(0.0, false, false), 1.0);
        assert!((ramp_gain(0.0, true, false) - 0.35).abs() < 1e-6);
        assert!((ramp_gain(30.0, true, false) - 1.0).abs() < 1e-6);
        assert!((ramp_gain(999.0, true, true) - 1.0).abs() < 1e-6);
        assert!(ramp_gain(10.0, true, true) < ramp_gain(10.0, true, false));
    }
}
