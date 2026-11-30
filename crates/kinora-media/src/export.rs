//! Export: render every output frame on the GPU, pipe to ffmpeg, then mux the edited audio.

use crate::decode::VideoDecoder;
use crate::project::LoadedProject;
use anyhow::{anyhow, Context, Result};
use kinora_project::*;
use kinora_render::{build_scene, output_size, Image, Renderer};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy)]
pub struct ExportProgress {
    pub done: u64,
    pub total: u64,
    pub stage: &'static str,
}

pub fn export(
    dir: &ProjectDir,
    project: &ProjectConfig,
    out: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(ExportProgress),
) -> Result<PathBuf> {
    let lp = LoadedProject::load(dir)?;
    let p = project;
    let es = p.export;
    let fps = es.fps.max(10) as f64;
    let (w, h) = output_size(&lp.meta, p.aspect, es.resolution);
    let motion = lp.motion(p);
    let total_out = output_duration(&p.clips);
    let total_frames = (total_out * fps).ceil().max(1.0) as u64;
    let mut renderer = Renderer::new()?;
    log::info!("export {w}x{h}@{fps} on {}", renderer.adapter_name);

    let tmp_video = dir.file(".export-video.mp4");
    let (codec, _) = h264_encoder().clone();
    let mut enc = tool_command("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s"])
        .arg(format!("{w}x{h}"))
        .args(["-framerate", &es.fps.to_string(), "-i", "-", "-c:v", &codec])
        .args(kinora_project::encode::rate_args(&codec, es.rate.quality(), es.rate.video_bps(total_out, 192_000)))
        .args(["-pix_fmt", "yuv420p", "-movflags", "+faststart"])
        .arg(&tmp_video)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting ffmpeg encoder")?;
    let mut stdin = enc.stdin.take().unwrap();

    // decode at the size the frame occupies on screen (never upscale beyond source)
    let max_w = (w as f64 * 2.2) as u32;
    let (sw, sh) = lp.screen_decode_size(max_w.max(640));
    let mut screen = VideoDecoder::new(&dir.file(&lp.meta.screen.file), lp.meta.screen.fps as f64, sw, sh);
    let mut camera = lp.meta.camera.as_ref().filter(|_| !p.camera.hidden || p.layouts.iter().any(|l| l.kind.shows_camera())).map(|c| {
        let (cw, ch) = (c.width & !1, c.height & !1);
        (VideoDecoder::new(&dir.file(&c.file), c.fps as f64, cw, ch), cw, ch)
    });

    let frame_dt = 1.0 / fps;
    for k in 0..total_frames {
        if cancel.load(Ordering::Relaxed) {
            drop(stdin);
            let _ = enc.kill();
            let _ = std::fs::remove_file(&tmp_video);
            return Err(anyhow!("cancelled"));
        }
        let to = k as f64 / fps;
        let (ci, ts) = out_to_src(&p.clips, to);
        let speed = p.clips[ci].speed;
        let idx = lp.frames.frame_at(ts);
        if let Some(f) = screen.frame(idx)? {
            renderer.set_screen(&Image::new(sw, sh, f.to_vec()));
        }
        let mut has_cam = false;
        let mut cam_size = (1, 1);
        if let (Some((dec, cw, ch)), Some(ci)) = (camera.as_mut(), lp.camera_frame_index(ts)) {
            if let Some(f) = dec.frame(ci)? {
                renderer.set_camera(&Image::new(*cw, *ch, f.to_vec()));
                has_cam = true;
                cam_size = (*cw, *ch);
            }
        }
        let mut inputs = lp.scene_inputs(p, &motion, has_cam, cam_size, frame_dt * speed);
        inputs.burn_captions = es.burn_captions;
        let scene = build_scene(&inputs, ts, w, h);
        let rgba = renderer.render(&scene)?;
        if stdin.write_all(&rgba).is_err() {
            break;
        }
        if k % 5 == 0 {
            progress(ExportProgress { done: k, total: total_frames, stage: "Rendering" });
        }
    }
    drop(stdin);
    let o = enc.wait_with_output()?;
    if !o.status.success() {
        return Err(anyhow!("encoder failed: {}", String::from_utf8_lossy(&o.stderr)));
    }
    progress(ExportProgress { done: total_frames, total: total_frames, stage: "Mixing audio" });

    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    match es.format {
        ExportFormat::Gif => {
            let gw = w.min(960);
            let st = tool_command("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
                .arg(&tmp_video)
                .args([
                    "-vf",
                    &format!("fps=15,scale={gw}:-2:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[pal];[b][pal]paletteuse=dither=bayer:bayer_scale=4"),
                ])
                .arg(out)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()?;
            let _ = std::fs::remove_file(&tmp_video);
            if !st.status.success() {
                return Err(anyhow!("GIF conversion failed: {}", String::from_utf8_lossy(&st.stderr)));
            }
        }
        ExportFormat::Mp4 => {
            let inputs = crate::mix::video_mix_inputs(&lp, p);
            if inputs.is_empty() {
                if out.exists() {
                    std::fs::remove_file(out).ok();
                }
                std::fs::rename(&tmp_video, out).or_else(|_| std::fs::copy(&tmp_video, out).map(|_| ()))?;
                let _ = std::fs::remove_file(&tmp_video);
            } else {
                let mut graph = crate::mix::mix_filter(&inputs, 1, lp.meta.duration + 1.0, "[mix]");
                graph.push(';');
                let post = p.audio.voice.output_chain(total_out);
                if post.is_empty() {
                    graph.push_str(&crate::mix::edit_filter("[mix]", &p.clips, "[aout]"));
                } else {
                    graph.push_str(&crate::mix::edit_filter("[mix]", &p.clips, "[ed]"));
                    graph.push_str(&format!(";[ed]{post}[aout]"));
                }
                let mut cmd = tool_command("ffmpeg");
                cmd.args(["-hide_banner", "-loglevel", "error", "-y", "-i"]).arg(&tmp_video);
                for inp in &inputs {
                    cmd.arg("-i").arg(&inp.path);
                }
                let o = cmd
                    .args(["-filter_complex", &graph, "-map", "0:v", "-map", "[aout]", "-c:v", "copy", "-c:a", "aac", "-b:a", "192k"])
                    .args(["-t", &format!("{:.4}", total_out), "-movflags", "+faststart"])
                    .arg(out)
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .output()?;
                let _ = std::fs::remove_file(&tmp_video);
                if !o.status.success() {
                    return Err(anyhow!("audio mix failed: {}", String::from_utf8_lossy(&o.stderr)));
                }
            }
        }
    }
    if es.subtitle_files && es.format == ExportFormat::Mp4 {
        if let Err(e) = write_subtitles(p, out) {
            log::warn!("subtitles: {e:#}");
        }
    }
    progress(ExportProgress { done: total_frames, total: total_frames, stage: "Done" });
    Ok(out.to_path_buf())
}

/// Write `<video>.srt` and `<video>.vtt` with the project's captions (output times). Nothing
/// when the project has no captions. Returns the .srt path when written.
pub fn write_subtitles(p: &ProjectConfig, video: &Path) -> Result<Option<PathBuf>> {
    let cues = kinora_project::captions::project_cues(p);
    if cues.is_empty() {
        return Ok(None);
    }
    let srt = video.with_extension("srt");
    std::fs::write(&srt, kinora_project::captions::to_srt(&cues))?;
    std::fs::write(video.with_extension("vtt"), kinora_project::captions::to_vtt(&cues))?;
    Ok(Some(srt))
}

/// Default export path: ~/Videos/Kinora/Exports/<name>.mp4 (unique).
pub fn default_export_path(name: &str, format: ExportFormat) -> PathBuf {
    let ext = match format {
        ExportFormat::Mp4 => "mp4",
        ExportFormat::Gif => "gif",
    };
    let dir = recordings_root().join("Exports");
    let mut p = dir.join(format!("{name}.{ext}"));
    let mut i = 2;
    while p.exists() {
        p = dir.join(format!("{name} ({i}).{ext}"));
        i += 1;
    }
    p
}
