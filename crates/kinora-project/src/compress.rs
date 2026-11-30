//! "Compress videos" tool logic: probe a file with ffprobe, decide a target (preset, bitrate or
//! file size, optional resolution cap, H.264 / H.265), encode with ffmpeg (hardware encoder when
//! available, software fallback), report progress from `-progress pipe:1` and the honest result.
//!
//! The original is never touched: the output is `<name> (compressed).mp4` (then
//! `(compressed 2)`, …) next to it or in the videos folder, written with ffmpeg's `-n` (never
//! overwrite). A failed, cancelled or not-smaller output is deleted.

use crate::encode::{bitrate_for_size, fmt_bitrate, fmt_size, hevc_encoder, is_hardware, rate_args};
use crate::{h264_encoder, tool_command};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

/// What ffprobe says about a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoInfo {
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub vcodec: String,
    /// Video stream bitrate (estimated from the total minus audio when the stream has none).
    pub video_bps: u64,
    pub audio_bps: u64,
    pub has_audio: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Preset {
    High,
    #[default]
    Medium,
    Small,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::High, Preset::Medium, Preset::Small];
    pub fn label(self) -> &'static str {
        match self {
            Preset::High => "High",
            Preset::Medium => "Medium",
            Preset::Small => "Small",
        }
    }
    /// Share of the current bitrate kept.
    fn keep(self) -> f64 {
        match self {
            Preset::High => 0.6,
            Preset::Medium => 0.4,
            Preset::Small => 0.25,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum Target {
    Preset(Preset),
    /// Video megabits per second.
    Bitrate(f32),
    /// Whole file, megabytes.
    Size(f32),
}

impl Default for Target {
    fn default() -> Self {
        Target::Preset(Preset::Medium)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ResCap {
    #[default]
    Keep,
    P1080,
    P720,
}

impl ResCap {
    pub const ALL: [ResCap; 3] = [ResCap::Keep, ResCap::P1080, ResCap::P720];
    pub fn label(self) -> &'static str {
        match self {
            ResCap::Keep => "Keep",
            ResCap::P1080 => "1080p",
            ResCap::P720 => "720p",
        }
    }
    fn short_side(self) -> Option<u32> {
        match self {
            ResCap::Keep => None,
            ResCap::P1080 => Some(1080),
            ResCap::P720 => Some(720),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Codec {
    #[default]
    H264,
    H265,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AudioMode {
    #[default]
    Aac128,
    Copy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum OutDir {
    #[default]
    NextToOriginal,
    /// [`crate::recordings_root`] (the user's videos folder for Kinora).
    VideosFolder,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Options {
    #[serde(default)]
    pub target: Target,
    #[serde(default)]
    pub res: ResCap,
    #[serde(default)]
    pub codec: Codec,
    #[serde(default = "d_true")]
    pub hardware: bool,
    #[serde(default)]
    pub audio: AudioMode,
    #[serde(default)]
    pub out: OutDir,
}

fn d_true() -> bool {
    true
}

impl Options {
    /// Last options used in the tool.
    pub fn load() -> Options {
        crate::read_json(&crate::config_dir().join("compress.json")).unwrap_or(Options { hardware: true, ..Default::default() })
    }
    pub fn save(&self) {
        let _ = std::fs::create_dir_all(crate::config_dir());
        let _ = crate::write_json(&crate::config_dir().join("compress.json"), self);
    }
}

/// What will be done with one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub width: u32,
    pub height: u32,
    pub video_bps: u64,
    pub audio_bps: u64,
    /// Expected output size, bytes.
    pub estimate: u64,
    /// True when the picture is scaled down.
    pub scaled: bool,
}

// ---------------------------------------------------------------------------------------- probe

fn num(v: &serde_json::Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn ratio(s: &str) -> Option<f64> {
    let (a, b) = s.split_once('/')?;
    let (a, b): (f64, f64) = (a.parse().ok()?, b.parse().ok()?);
    (b > 0.0 && a > 0.0).then(|| a / b)
}

/// Parse `ffprobe -print_format json -show_format -show_streams` output.
pub fn parse_probe(json: &str, file_size: u64) -> Result<VideoInfo, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("ffprobe output: {e}"))?;
    let streams = v["streams"].as_array().cloned().unwrap_or_default();
    let video = streams
        .iter()
        .find(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"].as_i64().unwrap_or(0) == 0)
        .ok_or("no video stream")?;
    let audio = streams.iter().find(|s| s["codec_type"] == "audio");
    let duration = num(&v["format"]["duration"]).or_else(|| num(&video["duration"])).unwrap_or(0.0);
    if duration <= 0.0 {
        return Err("unknown duration".into());
    }
    let size = num(&v["format"]["size"]).map(|s| s as u64).filter(|s| *s > 0).unwrap_or(file_size);
    let total = num(&v["format"]["bit_rate"]).map(|b| b as u64).unwrap_or((size as f64 * 8.0 / duration) as u64);
    let audio_bps = audio.and_then(|a| num(&a["bit_rate"])).map(|b| b as u64).unwrap_or(if audio.is_some() { 128_000 } else { 0 });
    let video_bps = num(&video["bit_rate"]).map(|b| b as u64).unwrap_or_else(|| total.saturating_sub(audio_bps).max(1));
    let fps = video["avg_frame_rate"].as_str().and_then(ratio).or_else(|| video["r_frame_rate"].as_str().and_then(ratio)).unwrap_or(30.0);
    // Phone videos: a 90° rotation swaps the shown width and height.
    let rot = video["tags"]["rotate"].as_str().and_then(|r| r.parse::<i32>().ok()).unwrap_or(0)
        + video["side_data_list"].as_array().and_then(|l| l.iter().find_map(|d| d["rotation"].as_i64())).unwrap_or(0) as i32;
    let (mut w, mut h) = (video["width"].as_u64().unwrap_or(0) as u32, video["height"].as_u64().unwrap_or(0) as u32);
    if rot.rem_euclid(180) == 90 {
        std::mem::swap(&mut w, &mut h);
    }
    Ok(VideoInfo {
        duration,
        width: w,
        height: h,
        fps,
        vcodec: video["codec_name"].as_str().unwrap_or("?").to_string(),
        video_bps,
        audio_bps,
        has_audio: audio.is_some(),
        size,
    })
}

/// Run ffprobe on `path`.
pub fn probe(path: &Path) -> Result<VideoInfo, String> {
    let size = std::fs::metadata(path).map(|m| m.len()).map_err(|e| e.to_string())?;
    let o = tool_command("ffprobe")
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ffprobe: {e}"))?;
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr);
        return Err(e.lines().last().unwrap_or("ffprobe failed").trim().to_string());
    }
    parse_probe(&String::from_utf8_lossy(&o.stdout), size)
}

// ----------------------------------------------------------------------------------------- plan

/// Output size after the resolution cap (short side), even numbers.
pub fn capped_size(w: u32, h: u32, cap: ResCap) -> (u32, u32, bool) {
    let short = w.min(h);
    match cap.short_side() {
        Some(c) if short > c => {
            let k = c as f64 / short as f64;
            let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
            (even(w as f64 * k), even(h as f64 * k), true)
        }
        _ => (w, h, false),
    }
}

/// Why a file is not compressed (formatted by the UI, which translates it).
#[derive(Debug, Clone, PartialEq)]
pub enum Skip {
    /// The preset would not make it smaller; the current video bitrate.
    AlreadySmall { current: u64 },
    /// The asked bitrate is not lower than the current one.
    TargetNotLower { target: u64, current: u64 },
    /// The file is already under the asked size.
    AlreadyUnderSize { size: u64 },
    /// The asked size is too small for the length.
    SizeTooSmall,
}

impl Skip {
    /// English text (for logs and tests).
    pub fn english(&self) -> String {
        match self {
            Skip::AlreadySmall { current } => format!("Already small: the video is {} and this preset would not make it smaller.", fmt_bitrate(*current)),
            Skip::TargetNotLower { target, current } => format!("The target ({}) is not lower than the current bitrate ({}).", fmt_bitrate(*target), fmt_bitrate(*current)),
            Skip::AlreadyUnderSize { size } => format!("The file is already {}, not bigger than the target.", fmt_size(*size)),
            Skip::SizeTooSmall => "The target size is too small for this length.".into(),
        }
    }
}

/// Why a compression did not produce a file.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Skipped(Skip),
    Cancelled,
    /// The result was not smaller and was removed: (result size, original size).
    NotSmaller { after: u64, before: u64 },
    /// ffmpeg's (or the file system's) own message.
    Error(String),
}

/// Decide the bitrate for one file, or explain why compressing it makes no sense.
pub fn plan(info: &VideoInfo, o: &Options) -> Result<Plan, Skip> {
    let (w, h, scaled) = capped_size(info.width, info.height, o.res);
    let audio_bps = if !info.has_audio {
        0
    } else if o.audio == AudioMode::Copy {
        info.audio_bps
    } else {
        128_000
    };
    let pixels = |w: u32, h: u32| (w as f64 * h as f64).max(1.0);
    let area = pixels(w, h) / pixels(info.width, info.height);
    let cur = info.video_bps;
    let hevc = o.codec == Codec::H265;
    let video_bps = match o.target {
        Target::Preset(p) => {
            let base = cur as f64 * area;
            let floor = pixels(w, h) * info.fps.clamp(1.0, 120.0) * 0.025 * if hevc { 0.7 } else { 1.0 };
            let k = p.keep() * if hevc { 0.75 } else { 1.0 };
            let t = (base * k).max(floor);
            if !scaled && t >= cur as f64 * 0.9 {
                return Err(Skip::AlreadySmall { current: cur });
            }
            t as u64
        }
        Target::Bitrate(mbps) => {
            let t = (mbps.max(0.05) as f64 * 1_000_000.0) as u64;
            if !scaled && t as f64 >= cur as f64 * 0.95 {
                return Err(Skip::TargetNotLower { target: t, current: cur });
            }
            t
        }
        Target::Size(mb) => {
            let want = (mb.max(0.1) as f64 * crate::encode::MB) as u64;
            if want >= info.size {
                return Err(Skip::AlreadyUnderSize { size: info.size });
            }
            let t = bitrate_for_size(mb as f64, info.duration, audio_bps);
            if t <= 50_000 {
                return Err(Skip::SizeTooSmall);
            }
            t
        }
    };
    let estimate = ((video_bps + audio_bps) as f64 * info.duration / 8.0 * 1.01) as u64;
    Ok(Plan { width: w, height: h, video_bps, audio_bps, estimate, scaled })
}

/// `<dir>/<stem> (compressed).mp4`, or `(compressed 2)`, … — a name that does not exist yet.
pub fn output_path(src: &Path, out: OutDir) -> PathBuf {
    let dir = match out {
        OutDir::NextToOriginal => src.parent().map(Path::to_path_buf).unwrap_or_default(),
        OutDir::VideosFolder => crate::recordings_root(),
    };
    let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "video".into());
    let mut p = dir.join(format!("{stem} (compressed).mp4"));
    let mut i = 2;
    while p.exists() || p == src {
        p = dir.join(format!("{stem} (compressed {i}).mp4"));
        i += 1;
    }
    p
}

/// ffmpeg arguments (after the program name) to make `dst` from `src` with `codec`.
pub fn ffmpeg_args(src: &Path, dst: &Path, info: &VideoInfo, plan: &Plan, o: &Options, codec: &str) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = vec![];
    let mut push = |s: &str| a.push(s.into());
    for x in ["-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-n", "-i"] {
        push(x);
    }
    a.push(src.as_os_str().to_owned());
    let mut push = |s: &str| a.push(s.into());
    for x in ["-map", "0:v:0", "-map", "0:a:0?", "-map_metadata", "0", "-c:v", codec] {
        push(x);
    }
    if plan.scaled {
        push("-vf");
        push(&format!("scale={}:{}:flags=lanczos", plan.width, plan.height));
    }
    for x in rate_args(codec, None, Some(plan.video_bps)) {
        push(&x);
    }
    if !is_hardware(codec) {
        let half = std::thread::available_parallelism().map(|n| n.get() / 2).unwrap_or(2).max(1);
        push("-threads");
        push(&half.to_string());
    }
    if codec.starts_with("hevc") || codec == "libx265" {
        push("-tag:v");
        push("hvc1");
    }
    push("-pix_fmt");
    push("yuv420p");
    if info.has_audio {
        match o.audio {
            AudioMode::Copy => {
                push("-c:a");
                push("copy");
            }
            AudioMode::Aac128 => {
                for x in ["-c:a", "aac", "-b:a", "128k"] {
                    push(x);
                }
            }
        }
    }
    push("-movflags");
    push("+faststart");
    a.push(dst.as_os_str().to_owned());
    a
}

// ------------------------------------------------------------------------------------------ run

/// The finished job.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub output: PathBuf,
    pub before: u64,
    pub after: u64,
    pub encoder: String,
}

impl Outcome {
    /// "120.4 MB → 31.2 MB (−74 %)".
    pub fn summary(&self) -> String {
        let pct = if self.before > 0 { 100.0 - self.after as f64 * 100.0 / self.before as f64 } else { 0.0 };
        format!("{} → {} (−{:.0} %)", fmt_size(self.before), fmt_size(self.after), pct)
    }
}

/// Hardware encoder for the codec when allowed, else the software one.
pub fn pick_encoder(codec: Codec, hardware: bool) -> String {
    match (codec, hardware) {
        (Codec::H264, true) => h264_encoder().0.clone(),
        (Codec::H265, true) => hevc_encoder().to_string(),
        (Codec::H264, false) => "libx264".into(),
        (Codec::H265, false) => "libx265".into(),
    }
}

fn software(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "libx264",
        Codec::H265 => "libx265",
    }
}

/// One ffmpeg run. `Ok(true)` = done, `Ok(false)` = cancelled.
fn encode_once(args: &[std::ffi::OsString], duration: f64, cancel: &AtomicBool, progress: &mut dyn FnMut(f32)) -> Result<bool, String> {
    let mut cmd = tool_command("ffmpeg");
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS: never a console, never lag a game.
        cmd.creation_flags(0x0800_0000 | 0x0000_4000);
    }
    let mut child = cmd.spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    loop {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(false);
        }
        match rx.recv_timeout(std::time::Duration::from_millis(150)) {
            Ok(line) => {
                if let Some(us) = line.strip_prefix("out_time_us=").or_else(|| line.strip_prefix("out_time_ms=")) {
                    if let Ok(us) = us.trim().parse::<f64>() {
                        progress(((us / 1_000_000.0) / duration.max(0.01)).clamp(0.0, 1.0) as f32);
                    }
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = err_thread.join().unwrap_or_default();
    if status.success() {
        Ok(true)
    } else {
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("ffmpeg failed").trim().to_string();
        Err(last)
    }
}

/// Compress `src`. Progress is 0..1.
pub fn compress(src: &Path, info: &VideoInfo, o: &Options, cancel: &AtomicBool, mut progress: impl FnMut(f32)) -> Result<Outcome, Failure> {
    let plan = plan(info, o).map_err(Failure::Skipped)?;
    let dst = output_path(src, o.out);
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d).map_err(|e| Failure::Error(e.to_string()))?;
    }
    let mut codec = pick_encoder(o.codec, o.hardware);
    let mut result = encode_once(&ffmpeg_args(src, &dst, info, &plan, o, &codec), info.duration, cancel, &mut progress);
    if result.is_err() && is_hardware(&codec) {
        log::warn!("compress: {codec} failed ({:?}); retrying with {}", result.as_ref().err(), software(o.codec));
        let _ = std::fs::remove_file(&dst);
        codec = software(o.codec).to_string();
        progress(0.0);
        result = encode_once(&ffmpeg_args(src, &dst, info, &plan, o, &codec), info.duration, cancel, &mut progress);
    }
    match result {
        Ok(true) => {}
        Ok(false) => {
            let _ = std::fs::remove_file(&dst);
            return Err(Failure::Cancelled);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&dst);
            return Err(Failure::Error(e));
        }
    }
    let after = std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0);
    if after == 0 {
        let _ = std::fs::remove_file(&dst);
        return Err(Failure::Error("ffmpeg wrote an empty file".into()));
    }
    if after >= info.size {
        let _ = std::fs::remove_file(&dst);
        return Err(Failure::NotSmaller { after, before: info.size });
    }
    progress(1.0);
    Ok(Outcome { output: dst, before: info.size, after, encoder: codec })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROBE: &str = r#"{"streams":[
        {"codec_type":"video","codec_name":"h264","width":1920,"height":1080,"avg_frame_rate":"30/1","bit_rate":"8000000","disposition":{"attached_pic":0}},
        {"codec_type":"audio","codec_name":"aac","bit_rate":"192000"}],
        "format":{"duration":"60.0","size":"61440000","bit_rate":"8192000"}}"#;

    #[test]
    fn parses_ffprobe() {
        let i = parse_probe(PROBE, 1).unwrap();
        assert_eq!((i.width, i.height, i.video_bps, i.audio_bps), (1920, 1080, 8_000_000, 192_000));
        assert!((i.fps - 30.0).abs() < 1e-9 && i.has_audio && i.size == 61_440_000);
        assert!(parse_probe(r#"{"streams":[],"format":{}}"#, 1).is_err());
    }

    #[test]
    fn plans() {
        let i = parse_probe(PROBE, 1).unwrap();
        let o = Options { hardware: false, ..Default::default() };
        let p = plan(&i, &o).unwrap();
        assert_eq!(p.video_bps, 3_200_000);
        assert!(!p.scaled);
        // a higher bitrate than now is refused
        assert!(plan(&i, &Options { target: Target::Bitrate(9.0), ..o }).is_err());
        // ...unless the picture gets smaller
        let p = plan(&i, &Options { target: Target::Bitrate(9.0), res: ResCap::P720, ..o }).unwrap();
        assert_eq!((p.width, p.height, p.scaled), (1280, 720, true));
        // target size bigger than the file
        assert!(plan(&i, &Options { target: Target::Size(100.0), ..o }).is_err());
        let p = plan(&i, &Options { target: Target::Size(20.0), ..o }).unwrap();
        assert!((p.estimate as f64 / crate::encode::MB - 19.6).abs() < 0.8, "{}", p.estimate as f64 / crate::encode::MB);
        let args = ffmpeg_args(Path::new("a.mp4"), Path::new("b.mp4"), &i, &p, &o, "libx264");
        let s: Vec<String> = args.iter().map(|x| x.to_string_lossy().to_string()).collect();
        assert!(s.contains(&"-n".to_string()) && s.contains(&"aac".to_string()) && s.contains(&"pipe:1".to_string()));
    }

    #[test]
    fn output_names_never_clash() {
        let d = std::env::temp_dir().join(format!("kinora-compress-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("clip.mov");
        std::fs::write(&src, b"x").unwrap();
        let a = output_path(&src, OutDir::NextToOriginal);
        assert_eq!(a.file_name().unwrap(), "clip (compressed).mp4");
        std::fs::write(&a, b"x").unwrap();
        assert_eq!(output_path(&src, OutDir::NextToOriginal).file_name().unwrap(), "clip (compressed 2).mp4");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn caps() {
        assert_eq!(capped_size(1080, 1920, ResCap::P720), (720, 1280, true));
        assert_eq!(capped_size(1280, 720, ResCap::P1080), (1280, 720, false));
    }

    /// Real ffmpeg run on a generated clip. `KINORA_TEST_DIR=<dir> cargo test -p kinora-project -- --ignored real_compression --nocapture`
    #[test]
    #[ignore]
    fn real_compression() {
        let dir = PathBuf::from(std::env::var("KINORA_TEST_DIR").expect("KINORA_TEST_DIR")).join("compress-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        let st = tool_command("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=30:duration=8", "-f", "lavfi", "-i", "sine=frequency=440:duration=8"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-b:v", "8M", "-threads", "2", "-c:a", "aac", "-b:a", "192k", "-shortest"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let info = probe(&src).unwrap();
        eprintln!("source: {info:?}");
        for (name, o) in [
            ("medium preset, hardware", Options { hardware: true, ..Default::default() }),
            ("target 2 MB, software", Options { target: Target::Size(2.0), hardware: false, ..Default::default() }),
            ("H.265 bitrate 1 Mbps, hardware", Options { target: Target::Bitrate(1.0), codec: Codec::H265, hardware: true, ..Default::default() }),
        ] {
            let mut last = 0.0;
            let r = compress(&src, &info, &o, &AtomicBool::new(false), |f| last = f).unwrap();
            eprintln!("{name}: {} with {} (progress reached {last:.2}) -> {}", r.summary(), r.encoder, r.output.display());
            assert!(r.after < r.before && r.output != src && last > 0.9);
            if let Target::Size(mb) = o.target {
                assert!((r.after as f64) < mb as f64 * crate::encode::MB * 1.1);
            }
            std::fs::remove_file(&r.output).unwrap();
        }
        // bitrate higher than the source is refused before ffmpeg runs
        let e = compress(&src, &info, &Options { target: Target::Bitrate(50.0), ..Default::default() }, &AtomicBool::new(false), |_| {}).unwrap_err();
        eprintln!("refused: {e:?}");
        assert!(matches!(e, Failure::Skipped(Skip::TargetNotLower { .. })));
        // cancel works and leaves nothing behind
        let c = AtomicBool::new(true);
        assert_eq!(compress(&src, &info, &Options { hardware: false, ..Default::default() }, &c, |_| {}).unwrap_err(), Failure::Cancelled);
        assert!(!dir.join("clip (compressed).mp4").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
