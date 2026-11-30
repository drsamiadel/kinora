//! ffmpeg filter-graph builders shared by video export, audio export and previews.

use crate::project::LoadedProject;
use kinora_project::{atempo_chain, Clip, ProjectConfig};
use std::path::PathBuf;

/// One audio file going into the mix.
#[derive(Debug, Clone)]
pub struct MixInput {
    pub path: PathBuf,
    /// Seconds after source t=0 at which the file starts.
    pub offset: f64,
    pub volume: f32,
    /// Extra comma-joined filters (voice processing), may be empty.
    pub chain: String,
}

/// Graph that aligns, processes and mixes `inputs` (ffmpeg input indices start at `first_idx`)
/// into one 48 kHz stereo stream labelled `out`, padded to `pad_to` seconds.
pub fn mix_filter(inputs: &[MixInput], first_idx: usize, pad_to: f64, out: &str) -> String {
    let mut g = String::new();
    let mut labels = vec![];
    for (i, inp) in inputs.iter().enumerate() {
        let idx = first_idx + i;
        let mut chain = format!("[{idx}:a]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo");
        if !inp.chain.is_empty() {
            chain.push(',');
            chain.push_str(&inp.chain);
        }
        if (inp.volume - 1.0).abs() > 1e-3 {
            chain.push_str(&format!(",volume={:.3}", inp.volume));
        }
        if inp.offset > 0.0 {
            let ms = (inp.offset * 1000.0).round() as i64;
            chain.push_str(&format!(",adelay={ms}|{ms}"));
        } else if inp.offset < 0.0 {
            chain.push_str(&format!(",atrim=start={:.4},asetpts=PTS-STARTPTS", -inp.offset));
        }
        chain.push_str(&format!(",apad=whole_dur={:.4}", pad_to));
        g.push_str(&chain);
        g.push_str(&format!("[s{idx}];"));
        labels.push(format!("[s{idx}]"));
    }
    if labels.len() > 1 {
        g.push_str(&format!("{}amix=inputs={}:normalize=0:duration=longest{out}", labels.join(""), labels.len()));
    } else {
        g.push_str(&format!("{}anull{out}", labels[0]));
    }
    g
}

/// Graph that cuts / speeds `input` along `clips` and concatenates into `out`.
pub fn edit_filter(input: &str, clips: &[Clip], out: &str) -> String {
    let n = clips.len().max(1);
    let mut g = format!("{input}asplit={n}");
    for j in 0..n {
        g.push_str(&format!("[m{j}]"));
    }
    g.push(';');
    for (j, c) in clips.iter().enumerate() {
        g.push_str(&format!("[m{j}]atrim=start={:.4}:end={:.4},asetpts=PTS-STARTPTS", c.start, c.end));
        let t = atempo_chain(c.speed);
        if !t.is_empty() {
            g.push(',');
            g.push_str(&t);
        }
        g.push_str(&format!("[c{j}];"));
    }
    for j in 0..n {
        g.push_str(&format!("[c{j}]"));
    }
    g.push_str(&format!("concat=n={n}:v=0:a=1{out}"));
    g
}

/// Mic / system / click inputs of a screen recording, with the project's audio settings.
pub fn video_mix_inputs(lp: &LoadedProject, p: &ProjectConfig) -> Vec<MixInput> {
    let a = &p.audio;
    let mut v = vec![];
    if let Some(m) = &lp.meta.mic {
        if !a.mute_mic {
            let mut chain = a.voice.source_chain(48000);
            if a.noise_reduction && a.voice.noise < 0.01 {
                chain = if chain.is_empty() { "afftdn=nf=-28".into() } else { format!("afftdn=nf=-28,{chain}") };
            }
            v.push(MixInput { path: lp.dir.file(&m.file), offset: m.offset, volume: a.mic_volume, chain });
        }
    }
    if let Some(s) = &lp.meta.system_audio {
        if !a.mute_system {
            v.push(MixInput { path: lp.dir.file(&s.file), offset: s.offset, volume: a.system_volume, chain: String::new() });
        }
    }
    if p.cursor.click_sound && !p.cursor.hidden {
        let path = lp.dir.file(".clicks.wav");
        if crate::clicks::write_click_track(&lp.events.clicks, lp.meta.duration, &path).unwrap_or(false) {
            v.push(MixInput { path, offset: 0.0, volume: p.cursor.click_volume * 0.9, chain: String::new() });
        }
    }
    v
}
