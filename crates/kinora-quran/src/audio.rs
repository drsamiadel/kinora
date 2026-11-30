//! Audio building blocks: streaming MP3 decoder (symphonia), WSOLA time-stretch (speed without
//! changing pitch), linear resampler + channel mapping to the output device, and the cpal output
//! stream fed from a shared sample queue.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::{FormatOptions, FormatReader};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

// ---- decoder ----------------------------------------------------------------------------------

/// Streaming MP3 decoder: interleaved `f32` chunks at the file's rate / channel count.
pub struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    track: u32,
    /// Sample rate of the file.
    pub rate: u32,
    /// Channels of the file.
    pub channels: usize,
    /// Length in frames when the container tells (else 0).
    pub frames: u64,
    buf: Option<SampleBuffer<f32>>,
}

impl Decoder {
    /// Open an MP3 file.
    pub fn open(path: &Path) -> Result<Decoder, String> {
        let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("mp3");
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| format!("{}: no audio track", path.display()))?;
        let params = track.codec_params.clone();
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Decoder {
            track: track.id,
            rate: params.sample_rate.unwrap_or(44_100),
            channels: params.channels.map(|c| c.count()).unwrap_or(2).max(1),
            frames: params.n_frames.unwrap_or(0),
            format,
            decoder,
            buf: None,
        })
    }

    /// Length in seconds (0 when unknown).
    pub fn duration(&self) -> f64 {
        if self.rate == 0 {
            0.0
        } else {
            self.frames as f64 / self.rate as f64
        }
    }

    /// Next chunk of interleaved samples; `None` at the end (or on a fatal error).
    pub fn next_chunk(&mut self) -> Option<Vec<f32>> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    continue;
                }
                Err(_) => return None, // end of stream (IoError UnexpectedEof) or broken file
            };
            if packet.track_id() != self.track {
                continue;
            }
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = *decoded.spec();
                    let cap = decoded.capacity() as u64;
                    if self.buf.as_ref().map(|b| b.capacity() < cap as usize).unwrap_or(true) {
                        self.buf = Some(SampleBuffer::new(cap, spec));
                    }
                    let buf = self.buf.as_mut()?;
                    buf.copy_interleaved_ref(decoded);
                    let ch = spec.channels.count().max(1);
                    if ch != self.channels {
                        self.channels = ch;
                    }
                    if spec.rate != 0 {
                        self.rate = spec.rate;
                    }
                    if buf.samples().is_empty() {
                        continue;
                    }
                    return Some(buf.samples().to_vec());
                }
                Err(SymError::DecodeError(_)) => continue, // skip a corrupt frame
                Err(_) => return None,
            }
        }
    }
}

// ---- time stretch -----------------------------------------------------------------------------

/// WSOLA time-stretch: changes tempo by `speed` without changing pitch. Interleaved input and
/// output at the same rate / channel count. Speed 1.0 with nothing buffered is a pass-through.
pub struct Stretch {
    ch: usize,
    speed: f64,
    win: usize,
    hop: usize,
    tol: usize,
    window: Vec<f32>,
    input: Vec<f32>,
    /// Ideal analysis position of the next frame (frames into `input`).
    pos: f64,
    /// Actual position of the previous frame (frames into `input`).
    prev: Option<usize>,
    acc: Vec<f32>,
    active: bool,
    /// Output frames still to drop (the silent lead-in of the padding).
    skip: usize,
    in_total: u64,
    out_total: u64,
}

impl Stretch {
    /// New stretcher for `rate` Hz, `ch` channels.
    pub fn new(rate: u32, ch: usize, speed: f32) -> Stretch {
        let win = ((rate as f64 * 0.030) as usize).max(64) & !1;
        let hop = win / 2;
        let tol = ((rate as f64 * 0.008) as usize).max(8);
        let window = (0..win).map(|n| (0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / win as f64).cos()) as f32).collect();
        Stretch {
            ch: ch.max(1),
            speed: speed as f64,
            win,
            hop,
            tol,
            window,
            input: Vec::new(),
            pos: 0.0,
            prev: None,
            acc: vec![0.0; win * ch.max(1)],
            active: false,
            skip: 0,
            in_total: 0,
            out_total: 0,
        }
    }

    /// Change the speed (takes effect for the next frames).
    pub fn set_speed(&mut self, speed: f32) {
        self.speed = speed.clamp(0.5, 2.0) as f64;
    }

    fn bypass(&self) -> bool {
        !self.active && (self.speed - 1.0).abs() < 1e-3
    }

    fn mono(&self, frame: usize) -> f32 {
        let i = frame * self.ch;
        if self.ch == 1 {
            self.input[i]
        } else {
            (self.input[i] + self.input[i + 1]) * 0.5
        }
    }

    fn frames(&self) -> usize {
        self.input.len() / self.ch
    }

    /// Best start in `[lo, hi]` for a frame that continues the frame at `target` smoothly.
    fn best_offset(&self, lo: usize, hi: usize, target: usize) -> usize {
        let len = self.win - self.hop;
        let mut best = lo;
        let mut best_score = f32::MIN;
        let mut k = lo;
        while k <= hi {
            let (mut c, mut e) = (0.0f32, 1e-9f32);
            let mut n = 0;
            while n < len {
                let a = self.mono(k + n);
                c += a * self.mono(target + n);
                e += a * a;
                n += 4;
            }
            let score = c / e.sqrt();
            if score > best_score {
                best_score = score;
                best = k;
            }
            k += 2;
        }
        best
    }

    fn run(&mut self, out: &mut Vec<f32>) {
        let ch = self.ch;
        loop {
            let ideal = self.pos.round() as usize;
            let (lo, hi) = (ideal.saturating_sub(self.tol), ideal + self.tol);
            let target = self.prev.map(|p| p + self.hop);
            let need = (hi + self.win).max(target.map(|t| t + self.win).unwrap_or(0));
            if need > self.frames() {
                break;
            }
            let chosen = match target {
                None => ideal,
                Some(t) => self.best_offset(lo, hi, t),
            };
            for n in 0..self.win {
                let w = self.window[n];
                for c in 0..ch {
                    self.acc[n * ch + c] += w * self.input[(chosen + n) * ch + c];
                }
            }
            if self.skip >= self.hop {
                self.skip -= self.hop;
            } else {
                out.extend_from_slice(&self.acc[..self.hop * ch]);
                self.out_total += self.hop as u64;
            }
            self.acc.copy_within(self.hop * ch.., 0);
            let tail = self.acc.len() - self.hop * ch;
            self.acc[tail..].iter_mut().for_each(|v| *v = 0.0);
            self.prev = Some(chosen);
            self.pos += self.hop as f64 * self.speed;
            // Drop input nobody will look at again.
            let keep_from = chosen.min(self.pos.floor() as usize).saturating_sub(self.tol + 2);
            if keep_from > 4096 {
                self.input.drain(..keep_from * ch);
                self.pos -= keep_from as f64;
                self.prev = Some(chosen - keep_from);
            }
        }
    }

    /// Feed interleaved input, append produced output.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.in_total += (input.len() / self.ch) as u64;
        if self.bypass() {
            out.extend_from_slice(input);
            self.out_total += (input.len() / self.ch) as u64;
            return;
        }
        if !self.active {
            self.active = true;
            // Start half a window early so the first real samples get full weight.
            self.input.extend(std::iter::repeat_n(0.0, self.hop * self.ch));
            self.skip = self.hop;
        }
        self.input.extend_from_slice(input);
        self.run(out);
    }

    /// End of stream: emit what is left (output length ≈ input length / speed).
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        if !self.active {
            return;
        }
        let expected = (self.in_total as f64 / self.speed.max(0.1)) as u64;
        let pad = (self.win * 2 + self.tol * 2) * self.ch;
        self.input.extend(std::iter::repeat_n(0.0, pad));
        let start = out.len();
        let before = self.out_total;
        self.run(out);
        let produced = self.out_total - before;
        let want = expected.saturating_sub(before).min(produced);
        out.truncate(start + want as usize * self.ch);
        self.input.clear();
        self.active = false;
    }
}

// ---- resampler + channel map ------------------------------------------------------------------

/// Linear-interpolation resampler + channel mapping (mono → all, stereo → front L/R, other
/// layouts → first two channels).
pub struct Resampler {
    in_ch: usize,
    out_ch: usize,
    step: f64,
    pos: f64,
    last: Vec<f32>,
    started: bool,
}

impl Resampler {
    /// `in_rate`/`in_ch` → `out_rate`/`out_ch`.
    pub fn new(in_rate: u32, in_ch: usize, out_rate: u32, out_ch: usize) -> Resampler {
        Resampler {
            in_ch: in_ch.max(1),
            out_ch: out_ch.max(1),
            step: in_rate as f64 / out_rate.max(1) as f64,
            pos: 0.0,
            last: vec![0.0; in_ch.max(1)],
            started: false,
        }
    }

    fn put(&self, frame: &[f32], out: &mut Vec<f32>) {
        let (ic, oc) = (self.in_ch, self.out_ch);
        if oc == 1 {
            let s: f32 = frame.iter().take(2).sum::<f32>() / ic.min(2) as f32;
            out.push(s);
            return;
        }
        for c in 0..oc {
            out.push(match (ic, c) {
                (1, 0) | (1, 1) => frame[0],
                (_, 0) => frame[0],
                (_, 1) => frame[1],
                (1, _) if oc <= 2 => frame[0],
                _ => 0.0,
            });
        }
    }

    /// Convert interleaved input, appending to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ic = self.in_ch;
        let frames = input.len() / ic;
        if frames == 0 {
            return;
        }
        if (self.step - 1.0).abs() < 1e-9 {
            for f in 0..frames {
                self.put(&input[f * ic..f * ic + ic], out);
            }
            self.last.copy_from_slice(&input[(frames - 1) * ic..frames * ic]);
            self.started = true;
            return;
        }
        let mut src = input;
        if !self.started {
            self.last.copy_from_slice(&input[..ic]);
            self.started = true;
            src = &input[ic..];
        }
        let n = src.len() / ic;
        // Virtual frames: 0 = last, k = src[k - 1].
        let frame = |k: usize| -> &[f32] {
            if k == 0 {
                &self.last
            } else {
                &src[(k - 1) * ic..k * ic]
            }
        };
        let mut tmp = vec![0.0f32; ic];
        let mut produced = Vec::new();
        while (self.pos.floor() as usize) < n {
            let i = self.pos.floor() as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (frame(i), frame(i + 1));
            for c in 0..ic {
                tmp[c] = a[c] + (b[c] - a[c]) * t;
            }
            produced.extend_from_slice(&tmp);
            self.pos += self.step;
        }
        for f in produced.chunks_exact(ic) {
            self.put(f, out);
        }
        self.pos -= n as f64;
        if n > 0 {
            self.last.copy_from_slice(&src[(n - 1) * ic..n * ic]);
        }
    }
}

/// Decoder → stretch → resample chain for one ayah.
pub struct Chain {
    /// The decoder.
    pub dec: Decoder,
    stretch: Stretch,
    resample: Resampler,
    tmp: Vec<f32>,
    done: bool,
}

impl Chain {
    /// Open `path` for an output of `out_rate` Hz / `out_ch` channels at `speed`.
    pub fn open(path: &Path, out_rate: u32, out_ch: usize, speed: f32) -> Result<Chain, String> {
        let dec = Decoder::open(path)?;
        let stretch = Stretch::new(dec.rate, dec.channels, speed);
        let resample = Resampler::new(dec.rate, dec.channels, out_rate, out_ch);
        Ok(Chain { dec, stretch, resample, tmp: Vec::new(), done: false })
    }

    /// Change the speed for the rest of the ayah.
    pub fn set_speed(&mut self, speed: f32) {
        self.stretch.set_speed(speed);
    }

    /// Append the next piece of output; returns false once the ayah is fully produced.
    pub fn pump(&mut self, out: &mut Vec<f32>) -> bool {
        if self.done {
            return false;
        }
        self.tmp.clear();
        match self.dec.next_chunk() {
            Some(chunk) => {
                if self.dec.channels != self.stretch.ch {
                    // Channel count changed mid-file (rare): rebuild the chain parts.
                    self.stretch = Stretch::new(self.dec.rate, self.dec.channels, self.stretch.speed as f32);
                    self.resample = Resampler::new(self.dec.rate, self.dec.channels, (self.dec.rate as f64 / self.resample.step) as u32, self.resample.out_ch);
                }
                self.stretch.process(&chunk, &mut self.tmp);
            }
            None => {
                self.stretch.flush(&mut self.tmp);
                self.done = true;
            }
        }
        self.resample.process(&self.tmp, out);
        !self.done
    }
}

// ---- output -----------------------------------------------------------------------------------

/// State shared with the audio callback.
pub struct Shared {
    /// Interleaved samples waiting to be played.
    pub queue: Mutex<VecDeque<f32>>,
    /// Frames handed to the device so far (only real samples, not underrun silence).
    pub played: AtomicU64,
    /// The device failed (unplugged / format change): rebuild the output.
    pub broken: AtomicBool,
    /// The callback ran out of samples at least once since last reset.
    pub starved: AtomicBool,
}

/// Linear volume 0..=1 as `f32` bits (applied in the callback, so changes are immediate).
pub static VOLUME: AtomicU32 = AtomicU32::new(0x3F4C_CCCD); // 0.8

/// Set the playback volume (0..=1).
pub fn set_volume(v: f32) {
    VOLUME.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
}

/// Current volume.
pub fn volume() -> f32 {
    f32::from_bits(VOLUME.load(Ordering::Relaxed))
}

/// A running cpal output stream. Create, use and drop it on one thread.
pub struct Output {
    stream: cpal::Stream,
    /// Device sample rate.
    pub rate: u32,
    /// Device channel count.
    pub channels: usize,
    /// Queue shared with the callback.
    pub shared: Arc<Shared>,
}

fn fill(sh: &Shared, out: &mut [f32], ch: usize) {
    let vol = volume();
    let mut q = sh.queue.lock();
    let n = q.len().min(out.len()) / ch * ch;
    for (o, s) in out.iter_mut().zip(q.drain(..n)) {
        *o = s * vol;
    }
    drop(q);
    out[n..].iter_mut().for_each(|v| *v = 0.0);
    if n < out.len() {
        sh.starved.store(true, Ordering::Relaxed);
    }
    sh.played.fetch_add((n / ch) as u64, Ordering::Relaxed);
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
        let shared = Arc::new(Shared {
            queue: Mutex::new(VecDeque::new()),
            played: AtomicU64::new(0),
            broken: AtomicBool::new(false),
            starved: AtomicBool::new(false),
        });
        let err_sh = shared.clone();
        let on_err = move |e: cpal::Error| {
            log::warn!("quran audio: {e}");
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
        Ok(Output { stream, rate, channels, shared })
    }

    /// Pause / resume the device stream (keeps queued samples).
    pub fn set_paused(&self, paused: bool) {
        use cpal::traits::StreamTrait;
        let _ = if paused { self.stream.pause() } else { self.stream.play() };
    }

    /// Frames queued and not yet played.
    pub fn queued_frames(&self) -> usize {
        self.shared.queue.lock().len() / self.channels.max(1)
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, ch: usize, secs: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n).flat_map(|i| std::iter::repeat_n((i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5, ch)).collect()
    }

    #[test]
    fn resampler_ratio_and_channel_map() {
        let input = sine(44_100, 1, 1.0);
        let mut r = Resampler::new(44_100, 1, 48_000, 2);
        let mut out = Vec::new();
        for c in input.chunks(1000) {
            r.process(c, &mut out);
        }
        let frames = out.len() / 2;
        assert!((frames as i64 - 48_000).abs() < 10, "{frames}");
        assert!(out.as_chunks::<2>().0.iter().all(|f| f[0] == f[1]), "mono duplicated to L/R");
        let mut same = Resampler::new(48_000, 2, 48_000, 2);
        let st = sine(48_000, 2, 0.1);
        let mut o2 = Vec::new();
        same.process(&st, &mut o2);
        assert_eq!(o2, st);
    }

    #[test]
    fn stretch_bypass_at_normal_speed() {
        let input = sine(44_100, 2, 0.2);
        let mut s = Stretch::new(44_100, 2, 1.0);
        let mut out = Vec::new();
        s.process(&input, &mut out);
        s.flush(&mut out);
        assert_eq!(out, input);
    }

    #[test]
    fn stretch_changes_length_by_speed() {
        for speed in [0.75f32, 1.25, 1.5] {
            let input = sine(44_100, 2, 2.0);
            let mut s = Stretch::new(44_100, 2, speed);
            let mut out = Vec::new();
            for c in input.chunks(4410 * 2) {
                s.process(c, &mut out);
            }
            s.flush(&mut out);
            let got = out.len() as f32 / 2.0 / 44_100.0;
            let want = 2.0 / speed;
            assert!((got - want).abs() < 0.08, "speed {speed}: {got}s, want {want}s");
            assert!(out.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
        }
    }

    #[test]
    fn volume_roundtrip() {
        set_volume(0.25);
        assert!((volume() - 0.25).abs() < 1e-6);
        set_volume(2.0);
        assert_eq!(volume(), 1.0);
        set_volume(0.8);
    }
}
