//! Audio studio backend: render, export, import and analysis for audio-only projects.

use crate::audio_preview::{run_graph, RATE};
use crate::mix::{edit_filter, mix_filter, MixInput};
use anyhow::{anyhow, Context, Result};
use kinora_project::*;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

/// Inputs of an audio project (mic gets the voice chain).
pub fn audio_inputs(dir: &ProjectDir, meta: &AudioRecordingMeta, p: &AudioProject, with_fx: bool) -> Vec<MixInput> {
    let mut v = vec![];
    if let Some(m) = &meta.mic {
        if !p.mute_mic {
            v.push(MixInput {
                path: dir.file(&m.file),
                offset: m.offset,
                volume: p.mic_volume,
                chain: if with_fx { p.fx.source_chain(RATE) } else { String::new() },
            });
        }
    }
    if let Some(s) = &meta.system_audio {
        if !p.mute_system {
            v.push(MixInput { path: dir.file(&s.file), offset: s.offset, volume: p.system_volume, chain: String::new() });
        }
    }
    v
}

/// The full graph: mix -> fx -> edit -> output fx, labelled `[out]`.
fn full_graph(inputs: &[MixInput], meta: &AudioRecordingMeta, p: &AudioProject, with_fx: bool) -> String {
    let mut g = mix_filter(inputs, 0, meta.duration + 0.5, "[mix]");
    g.push(';');
    let total = output_duration(&p.clips);
    let post = if with_fx { p.fx.output_chain(total) } else { String::new() };
    if post.is_empty() {
        g.push_str(&edit_filter("[mix]", &p.clips, "[out]"));
    } else {
        g.push_str(&edit_filter("[mix]", &p.clips, "[ed]"));
        g.push_str(&format!(";[ed]{post}[out]"));
    }
    g
}

/// Render the edited, processed result as interleaved stereo f32 @ 48 kHz (output time).
pub fn render_output(dir: &ProjectDir, meta: &AudioRecordingMeta, p: &AudioProject, with_fx: bool) -> Option<Vec<f32>> {
    let inputs = audio_inputs(dir, meta, p, with_fx);
    if inputs.is_empty() || p.clips.is_empty() {
        return Some(vec![]);
    }
    let g = full_graph(&inputs, meta, p, with_fx);
    let paths: Vec<_> = inputs.iter().map(|i| i.path.clone()).collect();
    run_graph(&paths, &g, "[out]")
}

/// Peak envelope (max |sample| per bucket) of an interleaved stereo buffer.
pub fn peaks(samples: &[f32], per_second: u32) -> Vec<f32> {
    let step = (RATE / per_second.max(1)) as usize * 2;
    samples.chunks(step.max(2)).map(|c| c.iter().fold(0.0f32, |m, v| m.max(v.abs()))).collect()
}

/// Export the project to `out` with its export settings.
pub fn export_audio(dir: &ProjectDir, meta: &AudioRecordingMeta, p: &AudioProject, out: &Path) -> Result<PathBuf> {
    let inputs = audio_inputs(dir, meta, p, true);
    if inputs.is_empty() {
        return Err(anyhow!("nothing to export: all tracks are muted"));
    }
    let g = full_graph(&inputs, meta, p, true);
    let es = &p.export;
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    let mut cmd = tool_command("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error", "-y"]);
    for i in &inputs {
        cmd.arg("-i").arg(&i.path);
    }
    cmd.args(["-filter_complex", &g, "-map", "[out]"]);
    cmd.args(["-ar", &es.sample_rate.clamp(8000, 96000).to_string()]);
    if es.mono {
        cmd.args(["-ac", "1"]);
    }
    cmd.args(es.format.codec_args(es.bitrate));
    for (k, v) in [("title", &es.title), ("artist", &es.artist), ("album", &es.album)] {
        if !v.trim().is_empty() {
            cmd.arg("-metadata").arg(format!("{k}={}", v.trim()));
        }
    }
    let o = cmd.arg(out).stdout(Stdio::null()).stderr(Stdio::piped()).output().context("running ffmpeg")?;
    if !o.status.success() {
        return Err(anyhow!("{}", String::from_utf8_lossy(&o.stderr)));
    }
    Ok(out.to_path_buf())
}

/// ~/Videos/Kinora/Exports/<name>.<ext>, unique.
pub fn default_audio_export_path(name: &str, f: AudioFormat) -> PathBuf {
    let dir = recordings_root().join("Exports");
    let mut p = dir.join(format!("{name}.{}", f.ext()));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{name} ({i}).{}", f.ext()));
        i += 1;
    }
    p
}

fn wav_duration(p: &Path) -> Result<f64> {
    let r = hound::WavReader::open(p)?;
    let s = r.spec();
    Ok(r.duration() as f64 / s.sample_rate as f64)
}

/// Import any audio or video file as a new audio project.
pub fn import_file(src: &Path) -> Result<ProjectDir> {
    let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "Imported".into());
    let root = recordings_root();
    let mut path = root.join(&stem);
    let mut i = 2;
    while path.exists() {
        path = root.join(format!("{stem} ({i})"));
        i += 1;
    }
    std::fs::create_dir_all(&path)?;
    let dir = ProjectDir::new(path);
    let o = tool_command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(src)
        .args(["-vn", "-ar", "48000", "-ac", "2", "-c:a", "pcm_s16le"])
        .arg(dir.file("source.wav"))
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if !o.status.success() {
        let _ = std::fs::remove_dir_all(&dir.path);
        return Err(anyhow!("could not read this file: {}", String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("")));
    }
    let duration = wav_duration(&dir.file("source.wav"))?;
    if duration < 0.05 {
        let _ = std::fs::remove_dir_all(&dir.path);
        return Err(anyhow!("this file has no audio"));
    }
    let meta = AudioRecordingMeta {
        version: 1,
        created_unix: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        duration,
        mic: Some(AudioMeta { file: "source.wav".into(), offset: 0.0 }),
        system_audio: None,
        pauses: vec![],
        imported_from: Some(src.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()),
    };
    dir.write_audio_meta(&meta)?;
    dir.audio_project_or_default()?;
    Ok(dir)
}

/// Decode the (unprocessed) mic/main track as mono f32 at `rate`, in source time.
pub fn decode_main_mono(dir: &ProjectDir, track: &AudioMeta, rate: u32, duration: f64) -> Option<Vec<f32>> {
    let mut g = String::from("[0:a]aresample=48000,pan=mono|c0=0.5*c0+0.5*c1");
    if track.offset > 0.0 {
        let ms = (track.offset * 1000.0).round() as i64;
        g.push_str(&format!(",adelay={ms}"));
    } else if track.offset < 0.0 {
        g.push_str(&format!(",atrim=start={:.4},asetpts=PTS-STARTPTS", -track.offset));
    }
    g.push_str(&format!(",apad=whole_dur={duration:.3},aresample={rate}[out]"));
    let o = tool_command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-i"])
        .arg(dir.file(&track.file))
        .args(["-filter_complex", &g, "-map", "[out]", "-f", "f32le", "-ac", "1", "-ar", &rate.to_string(), "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    Some(o.stdout.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect())
}

/// Clips that keep only the speech of `track` (source time), within the existing `clips`.
/// `sensitivity` 0..1 (higher = treat quieter sound as silence).
pub fn speech_clips(mono: &[f32], rate: u32, clips: &[Clip], sensitivity: f32) -> Vec<Clip> {
    // adaptive threshold: a bit above the noise floor
    let mut rms: Vec<f32> = mono.chunks(rate as usize / 50).map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len().max(1) as f32).sqrt()).collect();
    rms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let floor = rms.get(rms.len() / 10).copied().unwrap_or(0.0).max(1e-5);
    let floor_db = 20.0 * floor.log10();
    let thr = (floor_db + 6.0 + sensitivity.clamp(0.0, 1.0) * 14.0).clamp(-60.0, -18.0);
    let ranges = speech_ranges(mono, rate, thr, 0.45, 0.12);
    let mut out = vec![];
    for c in clips {
        for (s, e) in &ranges {
            let (a, b) = (s.max(c.start), e.min(c.end));
            if b - a > 0.1 {
                out.push(Clip { start: a, end: b, speed: c.speed });
            }
        }
    }
    if out.is_empty() {
        clips.to_vec()
    } else {
        out
    }
}
