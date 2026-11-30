//! Audio output: a shared-mode cpal (WASAPI) stream on the default output device, fed from a
//! sample queue — the same approach as the Quran player (`kinora_quran::audio::Output`), with
//! its own volume so the two players don't share one.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

/// Linear volume 0..=1 as `f32` bits (applied in the callback: changes are immediate).
static VOLUME: AtomicU32 = AtomicU32::new(0x3F4C_CCCD); // 0.8

/// Set the playback volume (0..=1).
pub fn set_volume(v: f32) {
    VOLUME.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

/// Current volume.
pub fn volume() -> f32 {
    f32::from_bits(VOLUME.load(Ordering::Relaxed))
}

/// State shared with the audio callback.
struct Shared {
    queue: Mutex<VecDeque<f32>>,
    played: AtomicU64,
    broken: AtomicBool,
    /// Last callback's peak level (0..=1, `f32` bits) for the notch's wave.
    level: AtomicU32,
}

/// A running output stream. Create, use and drop it on one thread.
pub struct Output {
    stream: cpal::Stream,
    /// Device sample rate.
    pub rate: u32,
    /// Device channels.
    pub channels: usize,
    shared: Arc<Shared>,
}

fn fill(sh: &Shared, out: &mut [f32], ch: usize) {
    let vol = volume();
    let mut q = sh.queue.lock();
    let n = q.len().min(out.len()) / ch * ch;
    let mut peak = 0.0f32;
    for (o, s) in out.iter_mut().zip(q.drain(..n)) {
        *o = s * vol;
        peak = peak.max(s.abs());
    }
    drop(q);
    out[n..].iter_mut().for_each(|v| *v = 0.0);
    sh.played.fetch_add((n / ch) as u64, Ordering::Relaxed);
    sh.level.store(peak.min(1.0).to_bits(), Ordering::Relaxed);
}

impl Output {
    /// Open the default output device.
    pub fn open() -> Result<Output, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or("no audio output device")?;
        let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
        let channels = cfg.channels() as usize;
        let rate = cfg.sample_rate();
        let shared = Arc::new(Shared { queue: Mutex::new(VecDeque::new()), played: AtomicU64::new(0), broken: AtomicBool::new(false), level: AtomicU32::new(0) });
        let err_sh = shared.clone();
        let on_err = move |e: cpal::Error| {
            log::warn!("listen audio: {e}");
            err_sh.broken.store(true, Ordering::Relaxed);
        };
        let sh = shared.clone();
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::I16 => {
                let mut tmp: Vec<f32> = Vec::new();
                dev.build_output_stream::<i16, _, _>(
                    cfg.config(),
                    move |out: &mut [i16], _| {
                        tmp.resize(out.len(), 0.0);
                        fill(&sh, &mut tmp, channels);
                        for (o, s) in out.iter_mut().zip(&tmp) {
                            *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                        }
                    },
                    on_err,
                    None,
                )
            }
            _ => dev.build_output_stream::<f32, _, _>(cfg.config(), move |out: &mut [f32], _| fill(&sh, out, channels), on_err, None),
        }
        .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(Output { stream, rate, channels: channels.max(1), shared })
    }

    /// Pause / resume the device stream (queued samples stay).
    pub fn set_paused(&self, paused: bool) {
        use cpal::traits::StreamTrait;
        let _ = if paused { self.stream.pause() } else { self.stream.play() };
        if paused {
            self.shared.level.store(0, Ordering::Relaxed);
        }
    }

    /// Frames queued and not yet played.
    pub fn queued_frames(&self) -> usize {
        self.shared.queue.lock().len() / self.channels
    }

    /// Append interleaved samples (device layout).
    pub fn push(&self, samples: &[f32]) {
        self.shared.queue.lock().extend(samples.iter().copied());
    }

    /// Drop everything queued.
    pub fn clear(&self) {
        self.shared.queue.lock().clear();
    }

    /// Frames played so far.
    pub fn played(&self) -> u64 {
        self.shared.played.load(Ordering::Relaxed)
    }

    /// The device failed (unplugged / format change): rebuild.
    pub fn broken(&self) -> bool {
        self.shared.broken.load(Ordering::Relaxed)
    }

    /// Peak level of the last callback (0..=1).
    pub fn level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_is_clamped() {
        set_volume(1.7);
        assert_eq!(volume(), 1.0);
        set_volume(0.3);
        assert!((volume() - 0.3).abs() < 1e-6);
        set_volume(0.8);
    }
}
