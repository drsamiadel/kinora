//! Audio-only recording: microphone and/or system audio, with pause support.

use crate::audio::{AudioCapture, AudioSource};
use anyhow::{anyhow, Context, Result};
use kinora_project::*;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct AudioSession {
    pub dir: ProjectDir,
    started: Instant,
    mic: Option<AudioCapture>,
    system: Option<AudioCapture>,
    pauses: Vec<(Instant, Option<Instant>)>,
    pub warnings: Vec<String>,
}

impl AudioSession {
    /// `mic`: `Some(None)` = default microphone, `Some(Some(name))` = that device, `None` = no mic.
    pub fn start(mic: Option<Option<String>>, system_audio: bool) -> Result<Self> {
        if mic.is_none() && !system_audio {
            return Err(anyhow!("turn on the microphone or system audio to record sound"));
        }
        let name = chrono::Local::now().format("Audio %Y-%m-%d %H-%M-%S").to_string();
        let path = recordings_root().join(&name);
        std::fs::create_dir_all(&path).with_context(|| format!("creating {}", path.display()))?;
        let dir = ProjectDir::new(path);
        let mut warnings = vec![];
        let mic = match mic {
            Some(n) => match AudioCapture::start(AudioSource::Mic(n), dir.file("mic.wav")) {
                Ok(a) => Some(a),
                Err(e) => {
                    warnings.push(format!("Microphone: {e}"));
                    None
                }
            },
            None => None,
        };
        let system = if system_audio {
            match AudioCapture::start(AudioSource::System, dir.file("system.wav")) {
                Ok(a) => Some(a),
                Err(e) => {
                    warnings.push(format!("System audio: {e}"));
                    None
                }
            }
        } else {
            None
        };
        if mic.is_none() && system.is_none() {
            let _ = std::fs::remove_dir_all(&dir.path);
            return Err(anyhow!("no audio source could be opened: {}", warnings.join("; ")));
        }
        Ok(Self { dir, started: Instant::now(), mic, system, pauses: vec![], warnings })
    }

    pub fn is_paused(&self) -> bool {
        matches!(self.pauses.last(), Some((_, None)))
    }
    pub fn pause(&mut self) {
        if !self.is_paused() {
            self.pauses.push((Instant::now(), None));
        }
    }
    pub fn resume(&mut self) {
        if let Some((_, end @ None)) = self.pauses.last_mut() {
            *end = Some(Instant::now());
        }
    }
    pub fn elapsed(&self) -> f64 {
        let now = Instant::now();
        let total = now.duration_since(self.started).as_secs_f64();
        let paused: f64 = self.pauses.iter().map(|(a, b)| b.unwrap_or(now).duration_since(*a).as_secs_f64()).sum();
        (total - paused).max(0.0)
    }
    pub fn mic_level(&self) -> f32 {
        self.mic.as_ref().or(self.system.as_ref()).map(|m| m.level()).unwrap_or(0.0)
    }

    pub fn discard(mut self) {
        if let Some(m) = self.mic.take() {
            let _ = m.stop();
        }
        if let Some(m) = self.system.take() {
            let _ = m.stop();
        }
        let _ = std::fs::remove_dir_all(&self.dir.path);
    }

    pub fn stop(mut self) -> Result<ProjectDir> {
        self.resume();
        let end = Instant::now();
        let mic_first = self.mic.as_ref().and_then(|m| m.first_sample());
        let sys_first = self.system.as_ref().and_then(|m| m.first_sample());
        if let Some(m) = self.mic.take() {
            if let Err(e) = m.stop() {
                log::error!("mic stop: {e}");
            }
        }
        if let Some(m) = self.system.take() {
            if let Err(e) = m.stop() {
                log::error!("system audio stop: {e}");
            }
        }
        let t0 = self.started;
        let rel = |i: Instant| if i >= t0 { i.duration_since(t0).as_secs_f64() } else { -t0.duration_since(i).as_secs_f64() };
        let duration = rel(end).max(0.1);
        let audio_meta = |file: &str, first: Option<Instant>| -> Option<AudioMeta> {
            let p = self.dir.file(file);
            let ok = p.exists() && std::fs::metadata(&p).map(|m| m.len() > 1024).unwrap_or(false);
            ok.then(|| AudioMeta { file: file.to_string(), offset: first.map(rel).unwrap_or(0.0) })
        };
        let meta = AudioRecordingMeta {
            version: 1,
            created_unix: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            duration,
            mic: audio_meta("mic.wav", mic_first),
            system_audio: audio_meta("system.wav", sys_first),
            pauses: self
                .pauses
                .iter()
                .map(|(a, b)| (rel(*a).max(0.0), rel(b.unwrap_or(end)).min(duration)))
                .filter(|(a, b)| b > a)
                .collect(),
            imported_from: None,
        };
        if meta.mic.is_none() && meta.system_audio.is_none() {
            return Err(anyhow!("no audio was captured"));
        }
        self.dir.write_audio_meta(&meta)?;
        self.dir.audio_project_or_default()?;
        Ok(self.dir.clone())
    }
}
