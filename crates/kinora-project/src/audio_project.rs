//! Audio-only recordings ("Audio studio").
//!
//! An audio folder contains:
//! - `audio.json`          — what was captured ([`AudioRecordingMeta`])
//! - `audio_project.json`  — the user's edit ([`AudioProject`])
//! - `mic.wav`, `system.wav` (recorded) or `source.wav` (imported file)

use crate::{clips_without_pauses, read_json, write_json, AudioMeta, Clip, ProjectDir, VoiceFx, VoicePreset};
use anyhow::Result;
use serde::{Deserialize, Serialize};

pub const AUDIO_FILE: &str = "audio.json";
pub const AUDIO_PROJECT_FILE: &str = "audio_project.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioRecordingMeta {
    pub version: u32,
    pub created_unix: u64,
    /// Seconds.
    pub duration: f64,
    pub mic: Option<AudioMeta>,
    pub system_audio: Option<AudioMeta>,
    /// Paused intervals (seconds), become cuts.
    #[serde(default)]
    pub pauses: Vec<(f64, f64)>,
    /// Original file name when imported instead of recorded.
    #[serde(default)]
    pub imported_from: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioFormat {
    #[default]
    Mp3,
    M4a,
    Wav,
    Flac,
    Ogg,
    Opus,
}

impl AudioFormat {
    pub const ALL: [AudioFormat; 6] = [AudioFormat::Mp3, AudioFormat::M4a, AudioFormat::Wav, AudioFormat::Flac, AudioFormat::Ogg, AudioFormat::Opus];
    pub fn ext(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "mp3",
            AudioFormat::M4a => "m4a",
            AudioFormat::Wav => "wav",
            AudioFormat::Flac => "flac",
            AudioFormat::Ogg => "ogg",
            AudioFormat::Opus => "opus",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            AudioFormat::Mp3 => "MP3",
            AudioFormat::M4a => "M4A",
            AudioFormat::Wav => "WAV",
            AudioFormat::Flac => "FLAC",
            AudioFormat::Ogg => "OGG",
            AudioFormat::Opus => "Opus",
        }
    }
    pub fn lossless(self) -> bool {
        matches!(self, AudioFormat::Wav | AudioFormat::Flac)
    }
    /// ffmpeg codec args for a bitrate (kbps, ignored for lossless).
    pub fn codec_args(self, kbps: u32) -> Vec<String> {
        let b = format!("{kbps}k");
        let v: Vec<&str> = match self {
            AudioFormat::Mp3 => vec!["-c:a", "libmp3lame", "-b:a", &b],
            AudioFormat::M4a => vec!["-c:a", "aac", "-b:a", &b, "-movflags", "+faststart"],
            AudioFormat::Wav => vec!["-c:a", "pcm_s16le"],
            AudioFormat::Flac => vec!["-c:a", "flac"],
            AudioFormat::Ogg => vec!["-c:a", "libvorbis", "-b:a", &b],
            AudioFormat::Opus => vec!["-c:a", "libopus", "-b:a", &b],
        };
        v.into_iter().map(String::from).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioExportSettings {
    pub format: AudioFormat,
    pub bitrate: u32,
    pub sample_rate: u32,
    pub mono: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
}

impl Default for AudioExportSettings {
    fn default() -> Self {
        Self { format: AudioFormat::Mp3, bitrate: 192, sample_rate: 48000, mono: false, title: String::new(), artist: String::new(), album: String::new() }
    }
}

/// A named point on the timeline (chapter / note).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub id: u64,
    /// Output time, seconds.
    pub t: f64,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioProject {
    pub version: u32,
    pub name: String,
    pub clips: Vec<Clip>,
    pub fx: VoiceFx,
    #[serde(default = "one")]
    pub mic_volume: f32,
    #[serde(default = "one")]
    pub system_volume: f32,
    #[serde(default)]
    pub mute_mic: bool,
    #[serde(default)]
    pub mute_system: bool,
    #[serde(default)]
    pub export: AudioExportSettings,
    #[serde(default)]
    pub markers: Vec<Marker>,
}

fn one() -> f32 {
    1.0
}

impl AudioProject {
    pub fn new_for(meta: &AudioRecordingMeta, name: String) -> Self {
        let fx = match read_json::<VoiceFx>(&crate::config_dir().join("voice.json")) {
            Ok(v) => v,
            Err(_) => {
                if meta.imported_from.is_some() {
                    VoiceFx::default()
                } else {
                    VoicePreset::Studio.fx()
                }
            }
        };
        Self {
            version: 1,
            export: AudioExportSettings { title: name.clone(), ..Default::default() },
            name,
            clips: clips_without_pauses(meta.duration, &meta.pauses),
            fx,
            mic_volume: 1.0,
            system_volume: 0.8,
            mute_mic: false,
            mute_system: false,
            markers: vec![],
        }
    }

    pub fn next_marker_id(&self) -> u64 {
        self.markers.iter().map(|m| m.id).max().unwrap_or(0) + 1
    }
}

/// Remember a voice setup for new audio recordings.
pub fn save_default_voice(fx: &VoiceFx) -> Result<()> {
    std::fs::create_dir_all(crate::config_dir())?;
    write_json(&crate::config_dir().join("voice.json"), fx)
}

impl ProjectDir {
    pub fn is_audio(&self) -> bool {
        self.file(AUDIO_FILE).exists()
    }
    pub fn read_audio_meta(&self) -> Result<AudioRecordingMeta> {
        read_json(&self.file(AUDIO_FILE))
    }
    pub fn write_audio_meta(&self, m: &AudioRecordingMeta) -> Result<()> {
        write_json(&self.file(AUDIO_FILE), m)
    }
    pub fn read_audio_project(&self) -> Result<AudioProject> {
        read_json(&self.file(AUDIO_PROJECT_FILE))
    }
    pub fn write_audio_project(&self, p: &AudioProject) -> Result<()> {
        write_json(&self.file(AUDIO_PROJECT_FILE), p)
    }
    /// Load the edit, creating a default one if missing.
    pub fn audio_project_or_default(&self) -> Result<AudioProject> {
        match self.read_audio_project() {
            Ok(p) => Ok(p),
            Err(_) => {
                let m = self.read_audio_meta()?;
                let p = AudioProject::new_for(&m, self.name());
                self.write_audio_project(&p)?;
                Ok(p)
            }
        }
    }
}
