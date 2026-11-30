//! Short mute / unmute cues, synthesised once into in-memory WAV files and played with
//! `PlaySound(SND_MEMORY | SND_ASYNC)` (no files, no audio engine of our own).

use std::sync::LazyLock;

use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};

const RATE: u32 = 24_000;

/// Falling two-note cue.
static MUTE: LazyLock<Vec<u8>> = LazyLock::new(|| wav(&[(659.3, 0.065), (440.0, 0.085)]));
/// Rising two-note cue.
static UNMUTE: LazyLock<Vec<u8>> = LazyLock::new(|| wav(&[(440.0, 0.065), (659.3, 0.085)]));

/// Play the mute (`true`) or unmute cue, asynchronously. Any thread.
pub fn play(muted: bool) {
    let buf: &'static [u8] = if muted { &MUTE } else { &UNMUTE };
    unsafe {
        let _ = PlaySoundW(PCWSTR(buf.as_ptr() as *const u16), None, SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

/// 16-bit mono PCM WAV of sine `notes` (`(hz, seconds)`), each with a short fade in/out and a
/// small gap between notes.
pub(crate) fn wav(notes: &[(f32, f32)]) -> Vec<u8> {
    let mut pcm: Vec<i16> = vec![];
    let gap = (RATE as f32 * 0.012) as usize;
    for (i, &(hz, secs)) in notes.iter().enumerate() {
        if i > 0 {
            pcm.extend(std::iter::repeat_n(0, gap));
        }
        let n = (RATE as f32 * secs) as usize;
        let fade = (RATE as f32 * 0.008) as usize;
        for k in 0..n {
            let t = k as f32 / RATE as f32;
            let env = (k.min(n - 1 - k) as f32 / fade as f32).min(1.0);
            let v = (t * hz * std::f32::consts::TAU).sin() * env * 0.22;
            pcm.push((v * i16::MAX as f32) as i16);
        }
    }
    let data_len = (pcm.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_is_valid() {
        let w = wav(&[(440.0, 0.05), (660.0, 0.05)]);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        let riff = u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize;
        assert_eq!(riff + 8, w.len());
        let data = u32::from_le_bytes(w[40..44].try_into().unwrap()) as usize;
        assert_eq!(data + 44, w.len());
        assert_eq!(data % 2, 0);
        // Starts and ends silent (fades), so no clicks.
        assert_eq!(i16::from_le_bytes([w[44], w[45]]), 0);
        let end = w.len();
        assert!(i16::from_le_bytes([w[end - 2], w[end - 1]]).abs() < 200);
    }
}
