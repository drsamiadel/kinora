//! Synthesized mouse-click sounds, written as a track in source time.

use anyhow::Result;
use kinora_project::{ClickEvent, MouseButton};
use std::path::Path;

pub const CLICK_RATE: u32 = 48_000;

/// A short, soft "tick" (mono, 48 kHz). `strength` 0..1 (button up clicks are softer).
pub fn click_sample(strength: f32) -> Vec<f32> {
    let n = (CLICK_RATE as f32 * 0.045) as usize;
    let mut seed: u32 = 0x9E37_79B9;
    let mut prev = 0.0f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / CLICK_RATE as f32;
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = (seed as f32 / u32::MAX as f32) * 2.0 - 1.0;
            // crude high-pass on the noise for a crisp transient
            let hp = noise - prev * 0.85;
            prev = noise;
            let transient = hp * (-t / 0.0018).exp() * 0.55;
            let body = (2.0 * std::f32::consts::PI * 2100.0 * t).sin() * (-t / 0.006).exp() * 0.35;
            let thock = (2.0 * std::f32::consts::PI * 190.0 * t).sin() * (-t / 0.011).exp() * 0.4;
            (transient + body + thock) * strength
        })
        .collect()
}

/// Write a mono WAV with a click at every button press/release (source seconds).
/// Returns false if there are no clicks.
pub fn write_click_track(clicks: &[ClickEvent], duration: f64, path: &Path) -> Result<bool> {
    let presses: Vec<&ClickEvent> = clicks.iter().filter(|c| c.t >= 0.0 && c.t < duration && c.button != MouseButton::Middle).collect();
    if presses.is_empty() {
        return Ok(false);
    }
    let down = click_sample(1.0);
    let up = click_sample(0.45);
    let total = ((duration + 0.2) * CLICK_RATE as f64) as usize;
    let mut buf = vec![0.0f32; total];
    for c in presses {
        let s = if c.down { &down } else { &up };
        let at = (c.t * CLICK_RATE as f64) as usize;
        for (i, v) in s.iter().enumerate() {
            if let Some(o) = buf.get_mut(at + i) {
                *o += v;
            }
        }
    }
    let spec = hound::WavSpec { channels: 1, sample_rate: CLICK_RATE, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec)?;
    for v in buf {
        w.write_sample(v.clamp(-1.0, 1.0))?;
    }
    w.finalize()?;
    Ok(true)
}
