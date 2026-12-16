//! When to stop listening: an energy detector with an adaptive noise floor (pure, unit-tested).
//!
//! Speech = a chunk louder than `max(MIN_SPEECH, 3 × noise floor)`; once the user has spoken, also
//! louder than a quarter of their voice level (fans, game audio or a noisy room under the
//! voice then count as quiet instead of keeping the request open). After speech, 1.2 s of quiet
//! stops ([`Stop::Silence`]); nothing said for 8 s stops ([`Stop::NoSpeech`]); 30 s is the
//! longest request ([`Stop::MaxLength`]). Holding the key (push-to-talk) turns the silence rules
//! off: only the release or the length limit ends it.
//!
//! Early transcription: once [`EARLY_MS`] of quiet follows speech ([`Detector::early_ready`]),
//! the caller may start whisper on the audio so far. If no loud chunk came after it
//! ([`Detector::last_loud_ms`] unchanged), that transcript is the request's, and is often ready
//! by the time the silence rule fires.

/// Quiet after speech that ends the request (ms).
pub const SILENCE_MS: f32 = 1200.0;
/// Longest request (ms).
pub const MAX_MS: f32 = 30_000.0;
/// Give up when nothing was said for this long (ms).
pub const NO_SPEECH_MS: f32 = 8000.0;
/// Quietest level (RMS, full scale = 1) that can count as speech.
pub const MIN_SPEECH: f32 = 0.012;
/// Quiet after speech before an early transcription may start (ms).
pub const EARLY_MS: f32 = 300.0;
/// Quiet after speech that ends a request early when its transcript is a quick command (ms).
pub const QUICK_STOP_MS: f32 = 450.0;
/// Speech needs this many ms above the threshold before it counts (a click is not speech).
const SPEECH_MIN_MS: f32 = 120.0;
/// Once speech was heard, a chunk quieter than this share of the voice level is quiet.
const VOICE_SHARE: f32 = 0.25;

/// Why listening stopped by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Silence,
    NoSpeech,
    MaxLength,
}

/// The detector state.
#[derive(Clone, Debug)]
pub struct Detector {
    /// Silence rules on (off while push-to-talk is held).
    pub auto: bool,
    noise: f32,
    loud_ms: f32,
    quiet_ms: f32,
    total_ms: f32,
    speech: bool,
    /// Level of the user's voice (average of the loud chunks), 0 before speech.
    voice: f32,
    last_loud_ms: f32,
}

impl Detector {
    pub fn new(auto: bool) -> Detector {
        Detector { auto, noise: 0.004, loud_ms: 0.0, quiet_ms: 0.0, total_ms: 0.0, speech: false, voice: 0.0, last_loud_ms: 0.0 }
    }

    /// Something was said.
    pub fn heard_speech(&self) -> bool {
        self.speech
    }

    /// Milliseconds fed so far.
    pub fn elapsed_ms(&self) -> f32 {
        self.total_ms
    }

    /// Quiet so far since the last loud chunk (ms).
    pub fn quiet_ms(&self) -> f32 {
        self.quiet_ms
    }

    /// When the last loud chunk ended (ms from the start); changes whenever the user speaks again.
    pub fn last_loud_ms(&self) -> f32 {
        self.last_loud_ms
    }

    /// Speech, then at least [`EARLY_MS`] of quiet: a transcript started now is likely final.
    pub fn early_ready(&self) -> bool {
        self.speech && self.quiet_ms >= EARLY_MS
    }

    /// Speech threshold now.
    pub fn threshold(&self) -> f32 {
        (self.noise * 3.0).max(MIN_SPEECH)
    }

    /// Feed one chunk (`rms` of `ms` milliseconds of audio); `Some` = stop now.
    pub fn feed(&mut self, rms: f32, ms: f32) -> Option<Stop> {
        let rms = if rms.is_finite() { rms.max(0.0) } else { 0.0 };
        self.total_ms += ms;
        let cut = if self.speech { self.threshold().max(self.voice * VOICE_SHARE) } else { self.threshold() };
        let loud = rms > cut;
        let step = (ms / 50.0).min(1.0);
        if loud {
            self.last_loud_ms = self.total_ms;
            self.loud_ms += ms;
            self.quiet_ms = 0.0;
            if self.loud_ms >= SPEECH_MIN_MS {
                self.speech = true;
            }
            self.voice = if self.voice == 0.0 { rms } else { self.voice + (rms - self.voice) * 0.05 * step };
            // A steady loud hum slowly lifts the floor (speech has gaps that pull it back down).
            self.noise += (rms - self.noise) * 0.01 * step;
        } else {
            self.loud_ms = 0.0;
            self.quiet_ms += ms;
            // The floor follows quiet chunks quickly down and slowly up (fans, hum).
            let k = if rms < self.noise { 0.3 } else { 0.03 };
            self.noise += (rms - self.noise) * k * step;
        }
        self.noise = self.noise.clamp(0.0005, 0.06);
        if self.total_ms >= MAX_MS {
            return Some(Stop::MaxLength);
        }
        if !self.auto {
            return None;
        }
        if self.speech && self.quiet_ms >= SILENCE_MS {
            return Some(Stop::Silence);
        }
        if !self.speech && self.total_ms >= NO_SPEECH_MS {
            return Some(Stop::NoSpeech);
        }
        None
    }
}

/// Root mean square of a chunk.
pub fn rms(x: &[f32]) -> f32 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(d: &mut Detector, rms: f32, ms: f32) -> Option<Stop> {
        let mut t = 0.0;
        while t < ms {
            if let Some(s) = d.feed(rms, 20.0) {
                return Some(s);
            }
            t += 20.0;
        }
        None
    }

    #[test]
    fn stops_after_speech_then_silence() {
        let mut d = Detector::new(true);
        assert_eq!(run(&mut d, 0.002, 500.0), None);
        assert_eq!(run(&mut d, 0.2, 1500.0), None);
        assert!(d.heard_speech());
        assert_eq!(run(&mut d, 0.002, 1000.0), None, "a short pause between words keeps listening");
        assert_eq!(run(&mut d, 0.2, 300.0), None);
        assert_eq!(run(&mut d, 0.002, 1300.0), Some(Stop::Silence));
    }

    #[test]
    fn a_click_is_not_speech() {
        let mut d = Detector::new(true);
        assert_eq!(d.feed(0.5, 20.0), None);
        for _ in 0..10 {
            d.feed(0.001, 20.0);
        }
        assert!(!d.heard_speech());
    }

    #[test]
    fn gives_up_without_speech_and_caps_length() {
        let mut d = Detector::new(true);
        assert_eq!(run(&mut d, 0.003, 9000.0), Some(Stop::NoSpeech));
        let mut d = Detector::new(true);
        assert_eq!(run(&mut d, 0.3, 31_000.0), Some(Stop::MaxLength));
    }

    #[test]
    fn stops_over_steady_background_noise() {
        // Game audio / fans at 0.05 under a voice at 0.25: the pause after the request must
        // still end it quickly.
        let mut d = Detector::new(true);
        assert_eq!(run(&mut d, 0.05, 400.0), None);
        assert_eq!(run(&mut d, 0.25, 2000.0), None);
        assert_eq!(run(&mut d, 0.05, 1500.0), Some(Stop::Silence));
    }

    #[test]
    fn push_to_talk_ignores_silence() {
        let mut d = Detector::new(false);
        assert_eq!(run(&mut d, 0.2, 500.0), None);
        assert_eq!(run(&mut d, 0.001, 9000.0), None);
        assert_eq!(run(&mut d, 0.001, 21_000.0), Some(Stop::MaxLength));
    }

    #[test]
    fn early_transcription_window() {
        let mut d = Detector::new(true);
        run(&mut d, 0.2, 600.0);
        let spoke = d.last_loud_ms();
        assert!(spoke >= 580.0 && !d.early_ready());
        run(&mut d, 0.002, 280.0);
        assert!(!d.early_ready());
        run(&mut d, 0.002, 40.0);
        assert!(d.early_ready() && d.quiet_ms() >= EARLY_MS);
        assert_eq!(d.last_loud_ms(), spoke, "quiet keeps the mark");
        run(&mut d, 0.2, 100.0);
        assert!(d.last_loud_ms() > spoke && !d.early_ready(), "speaking again moves the mark");
        // A click before any speech never opens the window.
        let mut d = Detector::new(true);
        d.feed(0.5, 20.0);
        run(&mut d, 0.001, 600.0);
        assert!(!d.early_ready());
    }

    #[test]
    fn noise_floor_adapts() {
        // A steady fan must not keep the request open forever.
        let mut d2 = Detector::new(true);
        for _ in 0..200 {
            d2.feed(0.018, 20.0);
        }
        assert!(d2.threshold() > 0.03, "threshold rises over a noisy room: {}", d2.threshold());
        assert!((rms(&[0.5, -0.5]) - 0.5).abs() < 1e-6);
        assert_eq!(rms(&[]), 0.0);
    }
}
