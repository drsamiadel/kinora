//! Pure DSP for noise cancellation — no audio devices, no COM, no allocation per frame.
//!
//! Chain (48 kHz mono, frames of [`FRAME`] = 480 samples = 10 ms, samples in -1..1):
//!
//! ```text
//! mic (native rate, N ch) ─downmix─► Resampler ─► Framer ─► Processor ─► Resampler ─► ring ─► CABLE
//!                                    (→ 48 kHz)             │                (→ cable rate)
//!     high-pass 80 Hz ─► RNNoise (nnnoiseless) ─► strength mix ─► gate ─► AGC + gain ─► limiter ─► mute
//! ```
//!
//! RNNoise delays its output by exactly one frame; the dry signal used for the strength mix and
//! for bypass (A/B) is delayed by the same amount, so switching never jumps in time.

use nnnoiseless::DenoiseState;

/// Processing sample rate (RNNoise is trained for 48 kHz).
pub(crate) const RATE: u32 = 48_000;
/// RNNoise frame: 480 samples = 10 ms.
pub(crate) const FRAME: usize = DenoiseState::FRAME_SIZE;
/// RNNoise works on 16-bit-scaled floats.
const I16_SCALE: f32 = 32768.0;
/// Level floor for meters / dB maths.
pub(crate) const FLOOR_DB: f32 = -100.0;

/// Linear amplitude → dBFS (clamped at [`FLOOR_DB`]).
pub(crate) fn to_db(x: f32) -> f32 {
    if x <= 1e-5 {
        FLOOR_DB
    } else {
        (20.0 * x.log10()).max(FLOOR_DB)
    }
}

/// dB → linear gain.
pub(crate) fn from_db(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn peak(x: &[f32]) -> f32 {
    x.iter().fold(0.0f32, |m, v| m.max(v.abs()))
}

fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

/// Mean of each interleaved frame's channels (converted by `conv`), appended to `out`.
pub(crate) fn downmix<T: Copy>(interleaved: &[T], channels: usize, out: &mut Vec<f32>, conv: impl Fn(T) -> f32) {
    let ch = channels.max(1);
    let inv = 1.0 / ch as f32;
    for f in interleaved.chunks_exact(ch) {
        out.push(f.iter().map(|&s| conv(s)).sum::<f32>() * inv);
    }
}

// ---- resampling ---------------------------------------------------------------------------------

/// Streaming Catmull-Rom (cubic) resampler. Cheap, good enough for voice; equal rates copy.
/// Adds two input samples of latency.
pub(crate) struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Position of the next output between `h[1]` (0.0) and `h[2]` (1.0).
    frac: f64,
    h: [f32; 4],
    passthrough: bool,
}

impl Resampler {
    pub(crate) fn new(in_rate: u32, out_rate: u32) -> Resampler {
        let (i, o) = (in_rate.max(1), out_rate.max(1));
        Resampler { step: i as f64 / o as f64, frac: 0.0, h: [0.0; 4], passthrough: i == o }
    }

    /// Output samples per input sample (`out_rate / in_rate`).
    #[cfg(test)]
    pub(crate) fn ratio(&self) -> f64 {
        1.0 / self.step
    }

    /// Resample `input`, appending to `out` (no allocation when `out` has room).
    pub(crate) fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough {
            out.extend_from_slice(input);
            return;
        }
        for &x in input {
            self.h = [self.h[1], self.h[2], self.h[3], x];
            while self.frac < 1.0 {
                out.push(catmull_rom(&self.h, self.frac as f32));
                self.frac += self.step;
            }
            self.frac -= 1.0;
        }
    }
}

fn catmull_rom(p: &[f32; 4], t: f32) -> f32 {
    let (p0, p1, p2, p3) = (p[0], p[1], p[2], p[3]);
    0.5 * (2.0 * p1 + (p2 - p0) * t + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t * t + (3.0 * (p1 - p2) + p3 - p0) * t * t * t)
}

// ---- framing ------------------------------------------------------------------------------------

/// Collects a stream of samples into fixed [`FRAME`]-sized frames.
pub(crate) struct Framer {
    buf: [f32; FRAME],
    len: usize,
}

impl Default for Framer {
    fn default() -> Self {
        Framer { buf: [0.0; FRAME], len: 0 }
    }
}

impl Framer {
    /// Samples waiting for the next frame.
    pub(crate) fn pending(&self) -> usize {
        self.len
    }

    /// Append `input`; `on_frame` runs (in order) for every completed frame.
    pub(crate) fn push(&mut self, mut input: &[f32], mut on_frame: impl FnMut(&mut [f32; FRAME])) {
        while !input.is_empty() {
            let n = (FRAME - self.len).min(input.len());
            self.buf[self.len..self.len + n].copy_from_slice(&input[..n]);
            self.len += n;
            input = &input[n..];
            if self.len == FRAME {
                on_frame(&mut self.buf);
                self.len = 0;
            }
        }
    }
}

// ---- filters ------------------------------------------------------------------------------------

/// Biquad, transposed direct form II.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    /// RBJ high-pass (`q` 0.707 = Butterworth).
    pub(crate) fn highpass(rate: u32, f0: f32, q: f32) -> Biquad {
        let w0 = 2.0 * std::f32::consts::PI * f0 / rate as f32;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        let a0 = 1.0 + alpha;
        Biquad {
            b0: (1.0 + c) / 2.0 / a0,
            b1: -(1.0 + c) / a0,
            b2: (1.0 + c) / 2.0 / a0,
            a1: -2.0 * c / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn process(&mut self, x: &mut [f32]) {
        for v in x {
            let i = *v;
            let o = self.b0 * i + self.z1;
            self.z1 = self.b1 * i - self.a1 * o + self.z2;
            self.z2 = self.b2 * i - self.a2 * o;
            *v = o;
        }
    }
}

// ---- gate ---------------------------------------------------------------------------------------

/// Noise gate with hold, fast attack and slow release; opened by level **or** RNNoise's voice
/// probability (so quiet speech isn't chopped).
pub(crate) struct Gate {
    gain: f32,
    hold: u32,
    open: bool,
}

/// Frames the gate stays open after the last trigger (200 ms).
const GATE_HOLD_FRAMES: u32 = 20;
/// Voice probability that opens the gate by itself.
pub(crate) const VAD_VOICE: f32 = 0.6;

impl Default for Gate {
    fn default() -> Self {
        Gate { gain: 1.0, hold: GATE_HOLD_FRAMES, open: true }
    }
}

fn coef(ms: f32) -> f32 {
    1.0 - (-1.0 / (ms * 0.001 * RATE as f32)).exp()
}

impl Gate {
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Apply to one frame whose RMS level is `level_db`.
    pub(crate) fn process(&mut self, x: &mut [f32], level_db: f32, vad: f32, threshold_db: f32) {
        if level_db > threshold_db || vad >= VAD_VOICE {
            self.open = true;
            self.hold = GATE_HOLD_FRAMES;
        } else if self.hold > 0 {
            self.hold -= 1;
        } else {
            self.open = false;
        }
        let target = if self.open { 1.0 } else { 0.0 };
        let (att, rel) = (coef(2.0), coef(80.0));
        for v in x {
            let c = if target > self.gain { att } else { rel };
            self.gain += (target - self.gain) * c;
            *v *= self.gain;
        }
    }
}

// ---- AGC + limiter ------------------------------------------------------------------------------

/// "AGC-lite": while voice is detected, slowly steer the speech level towards -18 dBFS
/// (-10..+20 dB). Gain ramps across each frame (no zipper noise).
pub(crate) struct Agc {
    gain_db: f32,
}

impl Default for Agc {
    fn default() -> Self {
        Agc { gain_db: 0.0 }
    }
}

const AGC_TARGET_DB: f32 = -18.0;
const AGC_MIN_DB: f32 = -10.0;
const AGC_MAX_DB: f32 = 20.0;

impl Agc {
    pub(crate) fn gain_db(&self) -> f32 {
        self.gain_db
    }

    pub(crate) fn process(&mut self, x: &mut [f32], level_db: f32, voiced: bool) {
        let before = self.gain_db;
        if voiced && level_db > -60.0 {
            let err = AGC_TARGET_DB - (level_db + self.gain_db);
            // Up slowly (≤0.25 dB / 10 ms), down faster (≤1.5 dB / 10 ms).
            self.gain_db = (self.gain_db + (err * 0.05).clamp(-1.5, 0.25)).clamp(AGC_MIN_DB, AGC_MAX_DB);
        }
        ramp_gain(x, from_db(before), from_db(self.gain_db));
    }
}

fn ramp_gain(x: &mut [f32], from: f32, to: f32) {
    if (from - to).abs() < 1e-6 {
        if (from - 1.0).abs() > 1e-6 {
            x.iter_mut().for_each(|v| *v *= from);
        }
        return;
    }
    let n = x.len().max(1) as f32;
    for (i, v) in x.iter_mut().enumerate() {
        *v *= from + (to - from) * (i as f32 + 1.0) / n;
    }
}

/// Peak limiter at -0.2 dBFS: instant attack (per frame), ~1 dB / 10 ms release.
pub(crate) struct Limiter {
    gain: f32,
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter { gain: 1.0 }
    }
}

const LIMIT: f32 = 0.977;

impl Limiter {
    pub(crate) fn process(&mut self, x: &mut [f32]) {
        let p = peak(x);
        let need = if p > LIMIT { LIMIT / p } else { 1.0 };
        let from = self.gain;
        let to = if need < from { need } else { (from * 1.122).min(need).min(1.0) };
        if to < from {
            // Attack: the whole frame at the lower gain so the peak never passes.
            ramp_gain(x, to, to);
        } else {
            ramp_gain(x, from, to);
        }
        self.gain = to;
        for v in x {
            *v = v.clamp(-1.0, 1.0);
        }
    }
}

// ---- the processor ------------------------------------------------------------------------------

/// Per-frame settings (read from atomics by the audio thread).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Params {
    /// A/B: output the untouched (delayed) microphone.
    pub bypass: bool,
    /// 0..1: how much of the denoised signal replaces the original.
    pub strength: f32,
    /// 80 Hz high-pass (rumble, desk bumps, fans).
    pub highpass: bool,
    /// Noise gate.
    pub gate: bool,
    /// Gate threshold (dBFS RMS).
    pub gate_db: f32,
    /// Automatic gain.
    pub agc: bool,
    /// Manual gain (dB).
    pub gain_db: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params { bypass: false, strength: 1.0, highpass: true, gate: true, gate_db: -50.0, agc: false, gain_db: 0.0 }
    }
}

/// What one frame looked like (meters, voice indicator).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FrameInfo {
    /// Input peak, linear 0..1.
    pub in_peak: f32,
    /// Output peak, linear 0..1.
    pub out_peak: f32,
    /// RNNoise voice probability 0..1.
    pub vad: f32,
    /// Gate open (or gate off) and not muted.
    pub open: bool,
}

/// The whole per-frame chain (owns the RNNoise state, ~100 KB).
pub(crate) struct Processor {
    rnn: Box<DenoiseState<'static>>,
    hpf: Biquad,
    /// Previous raw frame (bypass output, aligned with RNNoise's one-frame delay).
    raw_prev: [f32; FRAME],
    /// Previous high-passed frame (dry part of the strength mix).
    dry_prev: [f32; FRAME],
    rnn_in: [f32; FRAME],
    rnn_out: [f32; FRAME],
    gate: Gate,
    agc: Agc,
    limiter: Limiter,
    frames: u64,
}

impl Default for Processor {
    fn default() -> Self {
        Processor::new()
    }
}

impl Processor {
    pub(crate) fn new() -> Processor {
        Processor {
            rnn: DenoiseState::new(),
            hpf: Biquad::highpass(RATE, 80.0, std::f32::consts::FRAC_1_SQRT_2),
            raw_prev: [0.0; FRAME],
            dry_prev: [0.0; FRAME],
            rnn_in: [0.0; FRAME],
            rnn_out: [0.0; FRAME],
            gate: Gate::default(),
            agc: Agc::default(),
            limiter: Limiter::default(),
            frames: 0,
        }
    }

    /// Algorithmic delay of [`Processor::process`] in samples (RNNoise's one frame).
    pub(crate) const DELAY: usize = FRAME;

    /// Process one frame in place. RNNoise always runs (so A/B switching is seamless and the CPU
    /// cost doesn't change); `muted` outputs silence.
    pub(crate) fn process(&mut self, x: &mut [f32; FRAME], p: &Params, muted: bool) -> FrameInfo {
        let in_peak = peak(x);
        let raw = *x;
        if p.highpass {
            self.hpf.process(x);
        }
        for (d, s) in self.rnn_in.iter_mut().zip(x.iter()) {
            *d = (s * I16_SCALE).clamp(-32768.0, 32767.0);
        }
        let vad = self.rnn.process_frame(&mut self.rnn_out, &self.rnn_in);
        let dry = std::mem::replace(&mut self.dry_prev, *x);
        let raw_delayed = std::mem::replace(&mut self.raw_prev, raw);
        self.frames += 1;
        let first = self.frames == 1; // RNNoise's very first output fades in: drop it

        let mut open = true;
        if p.bypass {
            *x = raw_delayed;
        } else {
            let s = p.strength.clamp(0.0, 1.0);
            for i in 0..FRAME {
                let wet = if first { 0.0 } else { self.rnn_out[i] / I16_SCALE };
                x[i] = dry[i] + (wet - dry[i]) * s;
            }
            let level = to_db(rms(x));
            if p.gate {
                self.gate.process(x, level, vad, p.gate_db);
                open = self.gate.is_open();
            }
            if p.agc {
                self.agc.process(x, level, vad >= VAD_VOICE && open);
            }
            if p.gain_db.abs() > 0.01 {
                let g = from_db(p.gain_db);
                x.iter_mut().for_each(|v| *v *= g);
            }
            self.limiter.process(x);
        }
        if muted {
            x.fill(0.0);
            open = false;
        }
        FrameInfo { in_peak, out_peak: peak(x), vad, open }
    }

    /// Current AGC gain (dB) — for diagnostics.
    #[allow(dead_code)]
    pub(crate) fn agc_gain_db(&self) -> f32 {
        self.agc.gain_db()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(freq: f32, rate: u32, n: usize, amp: f32) -> Vec<f32> {
        (0..n).map(|i| amp * (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin()).collect()
    }

    fn zero_crossings(x: &[f32]) -> usize {
        x.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count()
    }

    #[test]
    fn db_round_trip() {
        assert!((to_db(1.0)).abs() < 1e-4);
        assert!((to_db(0.5) + 6.0206).abs() < 1e-3);
        assert_eq!(to_db(0.0), FLOOR_DB);
        assert!((from_db(-6.0206) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn downmix_averages_channels() {
        let mut out = vec![];
        downmix(&[1.0f32, 0.0, 0.5, 0.5, -1.0, 1.0], 2, &mut out, |s| s);
        assert_eq!(out, vec![0.5, 0.5, 0.0]);
        out.clear();
        downmix(&[0.1f32, 0.2, 0.3], 1, &mut out, |s| s);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
        out.clear();
        downmix(&[i16::MAX, i16::MIN], 2, &mut out, |s| s as f32 / 32768.0);
        assert!(out[0].abs() < 1e-4);
    }

    #[test]
    fn framer_yields_whole_frames_in_order() {
        let mut f = Framer::default();
        let input: Vec<f32> = (0..2000).map(|i| i as f32).collect();
        let mut got: Vec<f32> = vec![];
        let mut frames = 0;
        // Odd callback sizes (44.1 kHz devices give 441, some drivers 512 / 1056…).
        for chunk in input.chunks(441) {
            f.push(chunk, |fr| {
                frames += 1;
                got.extend_from_slice(fr);
            });
        }
        assert_eq!(frames, 2000 / FRAME);
        assert_eq!(f.pending(), 2000 % FRAME);
        assert_eq!(got, input[..frames * FRAME].to_vec());
    }

    #[test]
    fn resampler_equal_rates_is_a_copy() {
        let mut r = Resampler::new(48_000, 48_000);
        let mut out = vec![];
        r.process(&[0.1, 0.2, 0.3], &mut out);
        assert_eq!(out, vec![0.1, 0.2, 0.3]);
        assert_eq!(r.ratio(), 1.0);
    }

    #[test]
    fn resampler_counts_match_the_rate_ratio() {
        for (i, o) in [(44_100u32, 48_000u32), (16_000, 48_000), (96_000, 48_000), (48_000, 44_100), (32_000, 48_000)] {
            let mut r = Resampler::new(i, o);
            let mut out = Vec::with_capacity(200_000);
            let mut fed = 0usize;
            // One second in 10 ms chunks.
            let chunk = (i / 100) as usize;
            for _ in 0..100 {
                r.process(&vec![0.0; chunk], &mut out);
                fed += chunk;
            }
            let expect = fed as f64 * o as f64 / i as f64;
            assert!((out.len() as f64 - expect).abs() <= 2.0, "{i}->{o}: {} vs {expect}", out.len());
        }
    }

    #[test]
    fn resampler_keeps_pitch_and_level() {
        // 1 kHz at 44.1 kHz → 48 kHz: still 1 kHz (2000 zero crossings / s), same amplitude.
        let x = sine(1000.0, 44_100, 44_100, 0.5);
        let mut r = Resampler::new(44_100, 48_000);
        let mut y = vec![];
        r.process(&x, &mut y);
        let zc = zero_crossings(&y);
        assert!((1995..=2005).contains(&zc), "zero crossings {zc}");
        let p = peak(&y[100..]);
        assert!((p - 0.5).abs() < 0.01, "peak {p}");
    }

    #[test]
    fn highpass_cuts_rumble_keeps_voice() {
        let mut lo = sine(20.0, RATE, RATE as usize, 0.5);
        let mut hi = sine(1000.0, RATE, RATE as usize, 0.5);
        Biquad::highpass(RATE, 80.0, std::f32::consts::FRAC_1_SQRT_2).process(&mut lo);
        Biquad::highpass(RATE, 80.0, std::f32::consts::FRAC_1_SQRT_2).process(&mut hi);
        let tail = RATE as usize / 2;
        assert!(peak(&lo[tail..]) < 0.5 * 0.08, "20 Hz not attenuated: {}", peak(&lo[tail..]));
        assert!((peak(&hi[tail..]) - 0.5).abs() < 0.01);
        // DC is removed.
        let mut dc = vec![0.3; RATE as usize];
        Biquad::highpass(RATE, 80.0, std::f32::consts::FRAC_1_SQRT_2).process(&mut dc);
        assert!(peak(&dc[tail..]) < 1e-3);
    }

    #[test]
    fn gate_passes_loud_and_closes_on_quiet() {
        let mut g = Gate::default();
        // Loud speech: unity after the attack.
        let mut f = [0.5f32; FRAME];
        g.process(&mut f, -6.0, 0.0, -50.0);
        assert!(g.is_open());
        assert!((f[FRAME - 1] - 0.5).abs() < 0.01);
        // Quiet noise: stays open for the hold time (200 ms), then fades to silence.
        for _ in 0..GATE_HOLD_FRAMES {
            let mut q = [0.001f32; FRAME];
            g.process(&mut q, -60.0, 0.0, -50.0);
            assert!(g.is_open());
        }
        let mut last = [0.0f32; FRAME];
        for _ in 0..60 {
            last = [0.001f32; FRAME];
            g.process(&mut last, -60.0, 0.0, -50.0);
        }
        assert!(!g.is_open());
        assert!(peak(&last) < 1e-5, "gate leak {}", peak(&last));
    }

    #[test]
    fn gate_opens_for_quiet_voice() {
        let mut g = Gate::default();
        for _ in 0..100 {
            let mut q = [0.001f32; FRAME];
            g.process(&mut q, -60.0, 0.0, -50.0);
        }
        assert!(!g.is_open());
        // Quiet but voiced (RNNoise VAD high): opens.
        let mut v = [0.001f32; FRAME];
        g.process(&mut v, -60.0, 0.9, -50.0);
        assert!(g.is_open());
    }

    #[test]
    fn limiter_never_clips() {
        let mut l = Limiter::default();
        for amp in [0.5f32, 2.0, 4.0, 1.0, 0.3] {
            let mut x = sine(440.0, RATE, FRAME, amp);
            l.process(&mut x);
            assert!(peak(&x) <= LIMIT + 1e-4, "amp {amp}: {}", peak(&x));
        }
    }

    #[test]
    fn agc_raises_quiet_voice_within_limits() {
        let mut a = Agc::default();
        for _ in 0..1000 {
            let mut x = [0.01f32; FRAME];
            a.process(&mut x, -40.0, true);
        }
        assert!(a.gain_db() > 15.0 && a.gain_db() <= AGC_MAX_DB, "{}", a.gain_db());
        // Unvoiced frames don't move it.
        let g = a.gain_db();
        let mut x = [0.01f32; FRAME];
        a.process(&mut x, -40.0, false);
        assert_eq!(a.gain_db(), g);
    }

    #[test]
    fn rnnoise_delay_is_one_frame() {
        // A very quiet tone is below RNNoise's "silence" threshold, so it passes through
        // unchanged except for the frame delay (and its gentle input high-pass).
        let n = FRAME * 20;
        let x: Vec<f32> = sine(1000.0, RATE, n, 0.002);
        let mut st = DenoiseState::new();
        let mut y = vec![0.0f32; n];
        for (i, o) in x.chunks(FRAME).zip(y.chunks_mut(FRAME)) {
            st.process_frame(o, i);
        }
        // 1 kHz repeats every 48 samples: search half a period around the expected delay.
        let corr = |d: usize| (0..n - 2 * FRAME).map(|i| x[i] * y[i + d]).sum::<f32>();
        let best = (FRAME - 24..=FRAME + 24).max_by(|&a, &b| corr(a).total_cmp(&corr(b))).unwrap();
        assert!(best.abs_diff(Processor::DELAY) <= 1, "delay {best}");
    }

    #[test]
    fn processor_bypass_is_the_delayed_input_and_mute_is_silence() {
        let mut p = Processor::new();
        let params = Params { bypass: true, ..Params::default() };
        let a = sine(300.0, RATE, FRAME, 0.3);
        let b = sine(700.0, RATE, FRAME, 0.2);
        let mut f1: [f32; FRAME] = a.clone().try_into().unwrap();
        p.process(&mut f1, &params, false);
        assert!(f1.iter().all(|v| *v == 0.0)); // first output = the (silent) previous frame
        let mut f2: [f32; FRAME] = b.try_into().unwrap();
        let info = p.process(&mut f2, &params, false);
        assert_eq!(f2.to_vec(), a); // exactly one frame later, untouched
        assert!(info.in_peak > 0.19 && info.out_peak > 0.29);
        let mut f3 = [0.4f32; FRAME];
        let info = p.process(&mut f3, &Params::default(), true);
        assert!(f3.iter().all(|v| *v == 0.0));
        assert_eq!(info.out_peak, 0.0);
        assert!(!info.open);
    }

    #[test]
    fn processor_removes_steady_noise() {
        // Fan-like noise (low-passed white noise, about -34 dBFS): after a second RNNoise and the
        // gate leave (almost) nothing. (Loud *white* noise sounds like "shhh" to RNNoise.)
        let mut p = Processor::new();
        let params = Params::default();
        let mut seed = 0x1234_5678u32;
        let mut lp = 0.0f32;
        let mut noise = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            lp = 0.98 * lp + 0.02 * (seed as f32 / u32::MAX as f32 - 0.5);
            lp
        };
        let (mut in_rms, mut out_rms) = (0.0, 0.0);
        for _ in 0..150 {
            let mut f = [0.0f32; FRAME];
            f.iter_mut().for_each(|v| *v = noise());
            in_rms = rms(&f);
            p.process(&mut f, &params, false);
            out_rms = rms(&f);
        }
        assert!(to_db(in_rms) > -45.0, "{}", to_db(in_rms));
        assert!(to_db(out_rms) < to_db(in_rms) - 25.0, "in {} dB, out {} dB", to_db(in_rms), to_db(out_rms));
    }

    #[test]
    fn processor_is_cheap() {
        // 10 s of audio; report the share of one core (release-like deps: nnnoiseless is -O2).
        let mut p = Processor::new();
        let params = Params { agc: true, ..Params::default() };
        let x = sine(220.0, RATE, FRAME, 0.3);
        let t = std::time::Instant::now();
        for _ in 0..1000 {
            let mut f: [f32; FRAME] = x.clone().try_into().unwrap();
            p.process(&mut f, &params, false);
        }
        let share = t.elapsed().as_secs_f64() / 10.0 * 100.0;
        eprintln!("denoise: {share:.2}% of one core");
        assert!(share < 25.0, "{share}% of one core");
    }
}
