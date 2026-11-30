//! Voice / audio effects shared by the video editor and the audio studio.
//!
//! Everything is expressed as ffmpeg filter chains so preview and export are identical.

use serde::{Deserialize, Serialize};

pub const EQ_FREQS: [u32; 10] = [32, 64, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum EqPreset {
    #[default]
    Flat,
    VoiceClarity,
    WarmVoice,
    Podcast,
    BassBoost,
    Treble,
    Pop,
    Rock,
    Jazz,
    Classical,
    Electronic,
    HipHop,
    Acoustic,
    Custom,
}

impl EqPreset {
    pub const ALL: [EqPreset; 14] = [
        EqPreset::Flat,
        EqPreset::VoiceClarity,
        EqPreset::WarmVoice,
        EqPreset::Podcast,
        EqPreset::BassBoost,
        EqPreset::Treble,
        EqPreset::Pop,
        EqPreset::Rock,
        EqPreset::Jazz,
        EqPreset::Classical,
        EqPreset::Electronic,
        EqPreset::HipHop,
        EqPreset::Acoustic,
        EqPreset::Custom,
    ];
    pub fn label(self) -> &'static str {
        match self {
            EqPreset::Flat => "Flat",
            EqPreset::VoiceClarity => "Voice clarity",
            EqPreset::WarmVoice => "Warm voice",
            EqPreset::Podcast => "Podcast",
            EqPreset::BassBoost => "Bass boost",
            EqPreset::Treble => "Treble",
            EqPreset::Pop => "Pop",
            EqPreset::Rock => "Rock",
            EqPreset::Jazz => "Jazz",
            EqPreset::Classical => "Classical",
            EqPreset::Electronic => "Electronic",
            EqPreset::HipHop => "Hip-hop",
            EqPreset::Acoustic => "Acoustic",
            EqPreset::Custom => "Custom",
        }
    }
    /// Gains in dB for [`EQ_FREQS`]; `None` for Custom.
    pub fn bands(self) -> Option<[f32; 10]> {
        Some(match self {
            EqPreset::Flat => [0.0; 10],
            EqPreset::VoiceClarity => [-6.0, -4.0, -2.0, -1.0, 0.0, 1.0, 3.0, 4.0, 2.0, 0.0],
            EqPreset::WarmVoice => [-3.0, 0.0, 2.0, 2.0, 0.0, -1.0, 0.0, 1.0, 0.0, -2.0],
            EqPreset::Podcast => [-8.0, -4.0, 0.0, 1.0, -1.0, 0.0, 2.0, 3.0, 1.0, -1.0],
            EqPreset::BassBoost => [8.0, 7.0, 5.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            EqPreset::Treble => [0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 3.0, 5.0, 7.0, 8.0],
            EqPreset::Pop => [-1.0, 1.0, 3.0, 4.0, 3.0, 0.0, -1.0, -1.0, 1.0, 2.0],
            EqPreset::Rock => [5.0, 4.0, 2.0, -1.0, -3.0, -1.0, 2.0, 4.0, 5.0, 5.0],
            EqPreset::Jazz => [4.0, 3.0, 1.0, 2.0, -2.0, -2.0, 0.0, 2.0, 3.0, 4.0],
            EqPreset::Classical => [5.0, 4.0, 3.0, 1.0, -1.0, -1.0, 0.0, 2.0, 3.0, 4.0],
            EqPreset::Electronic => [6.0, 5.0, 1.0, 0.0, -2.0, 2.0, 1.0, 2.0, 6.0, 7.0],
            EqPreset::HipHop => [7.0, 6.0, 2.0, 3.0, -1.0, -1.0, 2.0, -1.0, 2.0, 3.0],
            EqPreset::Acoustic => [4.0, 4.0, 3.0, 1.0, 2.0, 2.0, 3.0, 3.0, 3.0, 2.0],
            EqPreset::Custom => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Loudness {
    #[default]
    Off,
    /// -14 LUFS (YouTube, Spotify)
    Streaming,
    /// -16 LUFS (podcasts, Apple)
    Podcast,
    /// -23 LUFS (EBU R128 broadcast)
    Broadcast,
}

impl Loudness {
    pub const ALL: [Loudness; 4] = [Loudness::Off, Loudness::Streaming, Loudness::Podcast, Loudness::Broadcast];
    pub fn label(self) -> &'static str {
        match self {
            Loudness::Off => "Off",
            Loudness::Streaming => "-14 LUFS",
            Loudness::Podcast => "-16 LUFS",
            Loudness::Broadcast => "-23 LUFS",
        }
    }
    pub fn lufs(self) -> Option<f32> {
        match self {
            Loudness::Off => None,
            Loudness::Streaming => Some(-14.0),
            Loudness::Podcast => Some(-16.0),
            Loudness::Broadcast => Some(-23.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Reverb {
    #[default]
    None,
    Room,
    Studio,
    Hall,
    Plate,
    Cathedral,
}

impl Reverb {
    pub const ALL: [Reverb; 6] = [Reverb::None, Reverb::Room, Reverb::Studio, Reverb::Hall, Reverb::Plate, Reverb::Cathedral];
    pub fn label(self) -> &'static str {
        match self {
            Reverb::None => "None",
            Reverb::Room => "Room",
            Reverb::Studio => "Studio",
            Reverb::Hall => "Hall",
            Reverb::Plate => "Plate",
            Reverb::Cathedral => "Cathedral",
        }
    }
    /// (delays ms, decays)
    fn taps(self) -> Option<(&'static [u32], &'static [f32])> {
        Some(match self {
            Reverb::None => return None,
            Reverb::Room => (&[23, 41, 67, 97], &[0.32, 0.26, 0.2, 0.14]),
            Reverb::Studio => (&[11, 19, 31, 47], &[0.25, 0.2, 0.15, 0.1]),
            Reverb::Hall => (&[61, 103, 149, 211, 277], &[0.4, 0.34, 0.28, 0.22, 0.16]),
            Reverb::Plate => (&[17, 29, 43, 59, 79, 101], &[0.36, 0.32, 0.28, 0.24, 0.2, 0.16]),
            Reverb::Cathedral => (&[127, 211, 307, 419, 557, 719], &[0.45, 0.4, 0.35, 0.3, 0.25, 0.2]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Character {
    #[default]
    None,
    Telephone,
    Radio,
    LoFi,
    Megaphone,
    Robot,
    Underwater,
}

impl Character {
    pub const ALL: [Character; 7] =
        [Character::None, Character::Telephone, Character::Radio, Character::LoFi, Character::Megaphone, Character::Robot, Character::Underwater];
    pub fn label(self) -> &'static str {
        match self {
            Character::None => "None",
            Character::Telephone => "Telephone",
            Character::Radio => "Radio",
            Character::LoFi => "Lo-fi",
            Character::Megaphone => "Megaphone",
            Character::Robot => "Robot",
            Character::Underwater => "Underwater",
        }
    }
    fn chain(self) -> Option<&'static str> {
        Some(match self {
            Character::None => return None,
            Character::Telephone => "highpass=f=300,lowpass=f=3400,acompressor=threshold=0.2:ratio=4,volume=1.4",
            Character::Radio => "highpass=f=180,lowpass=f=5200,acrusher=bits=11:mix=0.35,equalizer=f=1500:t=q:w=1:g=5",
            Character::LoFi => "acrusher=bits=8:samples=3:mix=0.7,lowpass=f=5000,highpass=f=120",
            Character::Megaphone => "highpass=f=550,lowpass=f=3800,asoftclip=type=atan:threshold=0.35,volume=1.3",
            Character::Robot => "afftfilt=real='hypot(re,im)*sin(0)':imag='hypot(re,im)*cos(0)':win_size=512:overlap=0.75",
            Character::Underwater => "lowpass=f=650,aecho=0.8:0.7:40|70:0.4|0.3,volume=1.6",
        })
    }
}

fn d_one() -> f32 {
    1.0
}

/// A complete voice processing setup. All fields default to "off".
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceFx {
    /// One-click studio voice: rumble filter, presence, gentle compression, de-essing.
    pub enhance: bool,
    /// Background noise reduction 0 (off) .. 1 (strong).
    pub noise: f32,
    /// Cut low rumble (< 80 Hz).
    pub rumble: bool,
    pub deess: bool,
    /// Compressor amount 0 (off) .. 1.
    pub compress: f32,
    pub eq: EqPreset,
    /// Custom EQ gains (dB), used when `eq == Custom`.
    pub bands: [f32; 10],
    /// Pitch shift in semitones (formant-preserving when possible).
    pub pitch: f32,
    pub reverb: Reverb,
    /// 0..1
    pub reverb_mix: f32,
    /// Echo amount 0 (off) .. 1.
    pub echo: f32,
    pub character: Character,
    /// Output gain in dB (applied before loudness normalization).
    pub gain_db: f32,
    /// Left / right balance -1 .. 1.
    pub balance: f32,
    #[serde(default = "d_one")]
    pub width: f32,
    pub fade_in: f32,
    pub fade_out: f32,
    pub loudness: Loudness,
}

impl Default for VoiceFx {
    fn default() -> Self {
        Self {
            enhance: false,
            noise: 0.0,
            rumble: false,
            deess: false,
            compress: 0.0,
            eq: EqPreset::Flat,
            bands: [0.0; 10],
            pitch: 0.0,
            reverb: Reverb::None,
            reverb_mix: 0.35,
            echo: 0.0,
            character: Character::None,
            gain_db: 0.0,
            balance: 0.0,
            width: 1.0,
            fade_in: 0.0,
            fade_out: 0.0,
            loudness: Loudness::Off,
        }
    }
}

/// Ready-made voice looks for one-click use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoicePreset {
    Natural,
    Studio,
    Podcast,
    Broadcast,
    Clean,
}

impl VoicePreset {
    pub const ALL: [VoicePreset; 5] = [VoicePreset::Natural, VoicePreset::Studio, VoicePreset::Podcast, VoicePreset::Broadcast, VoicePreset::Clean];
    pub fn label(self) -> &'static str {
        match self {
            VoicePreset::Natural => "Natural",
            VoicePreset::Studio => "Studio",
            VoicePreset::Podcast => "Podcast",
            VoicePreset::Broadcast => "Broadcast",
            VoicePreset::Clean => "Clean up",
        }
    }
    pub fn fx(self) -> VoiceFx {
        let d = VoiceFx::default();
        match self {
            VoicePreset::Natural => d,
            VoicePreset::Studio => VoiceFx {
                enhance: true,
                noise: 0.35,
                rumble: true,
                deess: true,
                compress: 0.4,
                eq: EqPreset::VoiceClarity,
                loudness: Loudness::Streaming,
                ..d
            },
            VoicePreset::Podcast => VoiceFx {
                enhance: true,
                noise: 0.45,
                rumble: true,
                deess: true,
                compress: 0.6,
                eq: EqPreset::Podcast,
                loudness: Loudness::Podcast,
                ..d
            },
            VoicePreset::Broadcast => VoiceFx {
                enhance: true,
                noise: 0.3,
                rumble: true,
                deess: true,
                compress: 0.75,
                eq: EqPreset::WarmVoice,
                loudness: Loudness::Broadcast,
                ..d
            },
            VoicePreset::Clean => VoiceFx { noise: 0.6, rumble: true, ..d },
        }
    }
}

impl VoiceFx {
    pub fn is_neutral(&self) -> bool {
        let d = VoiceFx::default();
        VoiceFx { fade_in: 0.0, fade_out: 0.0, ..*self } == VoiceFx { fade_in: 0.0, fade_out: 0.0, ..d }
    }

    pub fn eq_bands(&self) -> [f32; 10] {
        self.eq.bands().unwrap_or(self.bands)
    }

    /// Filters applied to the source signal (before editing). Comma-joined, may be empty.
    /// Expects 48 kHz stereo float input.
    pub fn source_chain(&self, sample_rate: u32) -> String {
        let mut f: Vec<String> = vec![];
        if self.rumble || self.enhance {
            f.push("highpass=f=80".into());
        }
        if self.noise > 0.01 {
            let nr = 6.0 + self.noise.clamp(0.0, 1.0) * 30.0;
            f.push(format!("afftdn=nr={nr:.1}:nf=-32:tn=1"));
        }
        if self.enhance {
            f.push("equalizer=f=220:t=q:w=1:g=-2".into());
            f.push("equalizer=f=3200:t=q:w=1.4:g=3.5".into());
            f.push("equalizer=f=10000:t=h:w=0.7:g=2".into());
        }
        let bands = self.eq_bands();
        for (freq, g) in EQ_FREQS.iter().zip(bands) {
            if g.abs() > 0.05 {
                f.push(format!("equalizer=f={freq}:t=o:w=1:g={g:.1}"));
            }
        }
        if self.deess || self.enhance {
            f.push("deesser=i=0.35:m=0.5:f=0.5".into());
        }
        let comp = if self.enhance { self.compress.max(0.3) } else { self.compress };
        if comp > 0.01 {
            let c = comp.clamp(0.0, 1.0);
            f.push(format!(
                "acompressor=threshold={:.3}:ratio={:.1}:attack=8:release=140:makeup={:.2}",
                0.25 - c * 0.17,
                2.0 + c * 5.0,
                1.0 + c * 1.6
            ));
        }
        if self.pitch.abs() > 0.05 {
            let r = 2f32.powf(self.pitch / 12.0);
            f.push(format!("rubberband=pitch={r:.4}:formant=preserved"));
        }
        if let Some(ch) = self.character.chain() {
            f.push(ch.into());
        }
        if let Some((delays, decays)) = self.reverb.taps() {
            let m = self.reverb_mix.clamp(0.0, 1.0);
            let d: Vec<String> = delays.iter().map(|x| x.to_string()).collect();
            let k: Vec<String> = decays.iter().map(|x| format!("{:.3}", x * m * 1.6)).collect();
            f.push(format!("aecho=1:{:.2}:{}:{}", 1.0 - m * 0.25, d.join("|"), k.join("|")));
        }
        if self.echo > 0.01 {
            let e = self.echo.clamp(0.0, 1.0);
            f.push(format!("aecho=1:0.9:320|640|960:{:.3}|{:.3}|{:.3}", 0.45 * e, 0.25 * e, 0.12 * e));
        }
        if (self.width - 1.0).abs() > 0.02 {
            f.push(format!("extrastereo=m={:.2}:c=1", self.width.clamp(0.0, 3.0)));
        }
        if self.balance.abs() > 0.01 {
            let b = self.balance.clamp(-1.0, 1.0);
            let (l, r) = (if b > 0.0 { 1.0 - b } else { 1.0 }, if b < 0.0 { 1.0 + b } else { 1.0 });
            f.push(format!("pan=stereo|c0={l:.3}*c0|c1={r:.3}*c1"));
        }
        let _ = sample_rate;
        f.join(",")
    }

    /// Filters applied to the final edited output of length `duration` seconds.
    pub fn output_chain(&self, duration: f64) -> String {
        let mut f: Vec<String> = vec![];
        if self.gain_db.abs() > 0.05 {
            f.push(format!("volume={:.2}dB", self.gain_db));
        }
        if let Some(l) = self.loudness.lufs() {
            f.push(format!("loudnorm=I={l}:TP=-1.5:LRA=11"));
            f.push("aresample=48000".into());
        } else if self.gain_db > 0.05 || self.compress > 0.01 || self.enhance {
            f.push("alimiter=limit=0.97:level=0".into());
        }
        let fi = (self.fade_in as f64).min(duration / 2.0);
        let fo = (self.fade_out as f64).min(duration / 2.0);
        if fi > 0.01 {
            f.push(format!("afade=t=in:st=0:d={fi:.3}"));
        }
        if fo > 0.01 {
            f.push(format!("afade=t=out:st={:.3}:d={fo:.3}", (duration - fo).max(0.0)));
        }
        f.join(",")
    }
}

/// Speed change as a chain of atempo filters (each limited to 0.5..2).
pub fn atempo_chain(speed: f64) -> String {
    let mut out = vec![];
    let mut sp = speed;
    while sp > 2.0 + 1e-6 {
        out.push("atempo=2.0".to_string());
        sp /= 2.0;
    }
    while sp < 0.5 - 1e-6 {
        out.push("atempo=0.5".to_string());
        sp /= 0.5;
    }
    if (sp - 1.0).abs() > 1e-6 {
        out.push(format!("atempo={sp:.4}"));
    }
    out.join(",")
}

/// Find speech (non-silent) regions in a mono signal.
/// Returns source ranges to keep, padded by `pad` seconds.
pub fn speech_ranges(mono: &[f32], rate: u32, threshold_db: f32, min_silence: f64, pad: f64) -> Vec<(f64, f64)> {
    let win = (rate as f64 * 0.02) as usize; // 20 ms
    if win == 0 || mono.is_empty() {
        return vec![];
    }
    let thr = 10f32.powf(threshold_db / 20.0);
    let n = mono.len() / win;
    let loud: Vec<bool> = (0..n)
        .map(|i| {
            let s = &mono[i * win..(i + 1) * win];
            let rms = (s.iter().map(|v| v * v).sum::<f32>() / win as f32).sqrt();
            rms > thr
        })
        .collect();
    let dt = win as f64 / rate as f64;
    let total = mono.len() as f64 / rate as f64;
    // collect loud runs
    let mut runs: Vec<(f64, f64)> = vec![];
    let mut i = 0;
    while i < n {
        if loud[i] {
            let s = i;
            while i < n && loud[i] {
                i += 1;
            }
            runs.push((s as f64 * dt, i as f64 * dt));
        } else {
            i += 1;
        }
    }
    // merge runs separated by short silences, pad
    let mut out: Vec<(f64, f64)> = vec![];
    for (s, e) in runs {
        let (s, e) = ((s - pad).max(0.0), (e + pad).min(total));
        if let Some(l) = out.last_mut() {
            if s - l.1 < min_silence {
                l.1 = l.1.max(e);
                continue;
            }
        }
        out.push((s, e));
    }
    out.retain(|(s, e)| e - s > 0.12);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_has_no_filters() {
        let fx = VoiceFx::default();
        assert!(fx.source_chain(48000).is_empty());
        assert!(fx.output_chain(10.0).is_empty());
        assert!(fx.is_neutral());
    }

    #[test]
    fn speech_detection() {
        let rate = 1000;
        let mut v = vec![0.0f32; 3000];
        for x in v.iter_mut().take(2000).skip(1000) {
            *x = 0.5;
        }
        let r = speech_ranges(&v, rate, -40.0, 0.3, 0.05);
        assert_eq!(r.len(), 1);
        assert!((r[0].0 - 0.95).abs() < 0.03 && (r[0].1 - 2.05).abs() < 0.03, "{r:?}");
    }
}
