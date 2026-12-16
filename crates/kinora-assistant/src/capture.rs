//! The default microphone through cpal (same device handling and sample conversion as
//! `kinora-capture`'s recorder), kept in memory as mono at the device rate, a live level, the
//! silence detector fed from the audio callback, and 16 kHz mono output for whisper.

use crate::vad::{self, Detector, Stop};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use parking_lot::Mutex;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

/// Whisper's sample rate.
pub const RATE: u32 = 16_000;

#[derive(Debug)]
struct Inner {
    mono: Vec<f32>,
    rate: u32,
    level: f32,
    det: Detector,
    stop: Option<Stop>,
}

/// A running microphone capture. Drop (or [`Recorder::finish`]) to stop.
pub struct Recorder {
    inner: Arc<Mutex<Inner>>,
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn push(inner: &Mutex<Inner>, data: &[f32], channels: usize) {
    let ch = channels.max(1);
    let mut g = inner.lock();
    let start = g.mono.len();
    // Hard cap: 35 s at 48 kHz.
    if start > 48_000 * 35 {
        return;
    }
    g.mono.extend(data.chunks(ch).map(|f| f.iter().sum::<f32>() / f.len() as f32));
    let chunk = &g.mono[start..];
    let r = vad::rms(chunk);
    let ms = chunk.len() as f32 * 1000.0 / g.rate.max(1) as f32;
    g.level = g.level * 0.5 + r * 0.5;
    if g.stop.is_none() {
        g.stop = g.det.feed(r, ms);
    }
}

impl Recorder {
    /// Open the default microphone. `auto_stop`: silence rules on (off for push-to-talk).
    pub fn start(auto_stop: bool) -> Result<Recorder, String> {
        let inner = Arc::new(Mutex::new(Inner { mono: Vec::with_capacity(48_000 * 8), rate: 48_000, level: 0.0, det: Detector::new(auto_stop), stop: None }));
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let i2 = inner.clone();
        let thread = std::thread::Builder::new()
            .name("kinora-assistant-mic".into())
            .spawn(move || {
                let host = cpal::default_host();
                let Some(dev) = host.default_input_device() else {
                    let _ = ready_tx.send(Err("no microphone found".into()));
                    return;
                };
                let config = match dev.default_input_config() {
                    Ok(c) => c,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("microphone: {e}")));
                        return;
                    }
                };
                let channels = config.channels() as usize;
                i2.lock().rate = config.sample_rate();
                let scfg: cpal::StreamConfig = config.config();
                let err = |e| log::warn!("assistant mic: {e}");
                let (a, b, c, d) = (i2.clone(), i2.clone(), i2.clone(), i2.clone());
                let stream = match config.sample_format() {
                    cpal::SampleFormat::F32 => dev.build_input_stream::<f32, _, _>(scfg, move |x: &[f32], _| push(&a, x, channels), err, None),
                    cpal::SampleFormat::I16 => dev.build_input_stream::<i16, _, _>(
                        scfg,
                        move |x: &[i16], _| push(&b, &x.iter().map(|v| *v as f32 / 32768.0).collect::<Vec<_>>(), channels),
                        err,
                        None,
                    ),
                    cpal::SampleFormat::I32 => dev.build_input_stream::<i32, _, _>(
                        scfg,
                        move |x: &[i32], _| push(&c, &x.iter().map(|v| *v as f32 / 2147483648.0).collect::<Vec<_>>(), channels),
                        err,
                        None,
                    ),
                    cpal::SampleFormat::U16 => dev.build_input_stream::<u16, _, _>(
                        scfg,
                        move |x: &[u16], _| push(&d, &x.iter().map(|v| (*v as f32 - 32768.0) / 32768.0).collect::<Vec<_>>(), channels),
                        err,
                        None,
                    ),
                    other => {
                        let _ = ready_tx.send(Err(format!("unsupported sample format {other:?}")));
                        return;
                    }
                };
                let stream = match stream {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("microphone: {e}")));
                        return;
                    }
                };
                if let Err(e) = stream.play() {
                    let _ = ready_tx.send(Err(format!("microphone: {e}")));
                    return;
                }
                let _ = ready_tx.send(Ok(()));
                // Hold the stream until stopped (or 40 s, a safety net).
                let _ = stop_rx.recv_timeout(Duration::from_secs(40));
                drop(stream);
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Recorder { inner, stop_tx: Some(stop_tx), thread: Some(thread) }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("the microphone did not start".into()),
        }
    }

    /// Live level (RMS, smoothed).
    pub fn level(&self) -> f32 {
        self.inner.lock().level
    }

    /// The detector asked to stop.
    pub fn auto_stop(&self) -> Option<Stop> {
        self.inner.lock().stop
    }

    /// Something that sounds like speech was heard.
    pub fn heard_speech(&self) -> bool {
        self.inner.lock().det.heard_speech()
    }

    /// Quiet after speech long enough to start an early transcription ([`vad::EARLY_MS`]).
    pub fn early_ready(&self) -> bool {
        self.inner.lock().det.early_ready()
    }

    /// Quiet since the last loud chunk (ms).
    pub fn quiet_ms(&self) -> f32 {
        self.inner.lock().det.quiet_ms()
    }

    /// When the user last spoke (ms from the start): an early transcript is final while this
    /// has not moved.
    pub fn last_loud_ms(&self) -> f32 {
        self.inner.lock().det.last_loud_ms()
    }

    /// Recorded milliseconds.
    pub fn elapsed_ms(&self) -> f32 {
        self.inner.lock().det.elapsed_ms()
    }

    /// Silence rules on / off (push-to-talk held or released).
    pub fn set_auto(&self, on: bool) {
        self.inner.lock().det.auto = on;
    }

    /// The audio so far, 16 kHz mono.
    pub fn samples_16k(&self) -> Vec<f32> {
        let (mono, rate) = {
            let g = self.inner.lock();
            (g.mono.clone(), g.rate)
        };
        resample(&mono, rate, RATE)
    }

    /// Stop and return the audio, 16 kHz mono.
    pub fn finish(mut self) -> Vec<f32> {
        self.stop_now();
        let g = self.inner.lock();
        resample(&g.mono, g.rate, RATE)
    }

    fn stop_now(&mut self) {
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.stop_now();
    }
}

/// Resample mono audio from `from` Hz to `to` Hz: a box filter of the ratio's width (enough
/// anti-aliasing for speech recognition) then linear interpolation.
pub fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if x.is_empty() || from == 0 || to == 0 {
        return vec![];
    }
    if from == to {
        return x.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let src: Vec<f32> = if ratio > 1.0 {
        let w = ratio.round().max(1.0) as usize;
        let mut acc = 0.0f32;
        let mut out = Vec::with_capacity(x.len());
        for i in 0..x.len() {
            acc += x[i];
            if i >= w {
                acc -= x[i - w];
            }
            out.push(acc / (i + 1).min(w) as f32);
        }
        out
    } else {
        x.to_vec()
    };
    let n = ((x.len() as f64) / ratio).floor() as usize;
    (0..n)
        .map(|i| {
            // Centre of the box filter lags by (w - 1) / 2 samples.
            let p = i as f64 * ratio + if ratio > 1.0 { (ratio.round() - 1.0) / 2.0 } else { 0.0 };
            let k = p.floor() as usize;
            let f = (p - k as f64) as f32;
            let a = src[k.min(src.len() - 1)];
            let b = src[(k + 1).min(src.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_to_16k() {
        let tone: Vec<f32> = (0..48_000).map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / 48_000.0).sin() * 0.5).collect();
        let y = resample(&tone, 48_000, 16_000);
        assert_eq!(y.len(), 16_000);
        // Still a 440 Hz tone at about the same loudness.
        let r = vad::rms(&y[100..]);
        assert!((r - 0.5 / 2f32.sqrt()).abs() < 0.03, "rms {r}");
        let crossings = y.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
        assert!((430..=450).contains(&crossings), "{crossings}");
        assert_eq!(resample(&[0.1, 0.2], 16_000, 16_000), vec![0.1, 0.2]);
        assert_eq!(resample(&[0.0; 441], 44_100, 16_000).len(), 160);
        assert!(resample(&[], 48_000, 16_000).is_empty());
        assert_eq!(resample(&[0.0; 80], 8_000, 16_000).len(), 160);
    }

    #[test]
    fn mixes_channels_and_feeds_the_detector() {
        let inner = Mutex::new(Inner { mono: vec![], rate: 16_000, level: 0.0, det: Detector::new(true), stop: None });
        push(&inner, &[0.5, -0.5, 0.25, 0.25], 2);
        let g = inner.lock();
        assert_eq!(g.mono, vec![0.0, 0.25]);
        assert!(g.det.elapsed_ms() > 0.0);
    }
}
