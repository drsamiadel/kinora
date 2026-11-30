//! Video rate control shared by the studio export and the video compressor: quality presets,
//! a fixed bitrate or a target file size, mapped to the flags of the encoder actually used
//! (NVENC / Quick Sync / AMF / Media Foundation / x264 / x265).

use crate::{config_dir, read_json, tool_command, write_json};
use serde::{Deserialize, Serialize};

/// How the export picks its bitrate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub enum RateMode {
    /// Highest quality (constant quality, like the old "Studio").
    #[default]
    Original,
    High,
    Medium,
    /// Small file.
    Small,
    /// Fixed average video bitrate, megabits per second.
    Bitrate { mbps: f32 },
    /// Aim for this file size in megabytes (MiB, as Explorer shows them).
    TargetSize { mb: f32 },
}

impl RateMode {
    pub fn label(self) -> &'static str {
        match self {
            RateMode::Original => "Original",
            RateMode::High => "High",
            RateMode::Medium => "Medium",
            RateMode::Small => "Small file",
            RateMode::Bitrate { .. } => "Custom bitrate",
            RateMode::TargetSize { .. } => "Target size",
        }
    }

    /// Constant-quality value on the x264 CRF scale, for the preset modes.
    pub fn quality(self) -> Option<u32> {
        match self {
            RateMode::Original => Some(18),
            RateMode::High => Some(21),
            RateMode::Medium => Some(25),
            RateMode::Small => Some(29),
            _ => None,
        }
    }

    /// Video bits per second for a clip of `duration` seconds, when the mode fixes it.
    pub fn video_bps(self, duration: f64, audio_bps: u64) -> Option<u64> {
        match self {
            RateMode::Bitrate { mbps } => Some((mbps.max(0.05) as f64 * 1_000_000.0) as u64),
            RateMode::TargetSize { mb } => Some(bitrate_for_size(mb as f64, duration, audio_bps)),
            _ => None,
        }
    }

    /// Rough output size in bytes. Preset modes are estimated from the picture size (screen
    /// recordings compress far better than camera footage, so this is only a guide).
    pub fn estimate_bytes(self, w: u32, h: u32, fps: u32, duration: f64, audio_bps: u64) -> u64 {
        let v = match self.video_bps(duration, audio_bps) {
            Some(b) => b as f64,
            None => {
                let bpp = match self {
                    RateMode::Original => 0.09,
                    RateMode::High => 0.06,
                    RateMode::Medium => 0.035,
                    _ => 0.02,
                };
                w as f64 * h as f64 * fps.max(1) as f64 * bpp
            }
        };
        (((v + audio_bps as f64) * duration.max(0.0)) / 8.0 * 1.01) as u64
    }

    /// The last choice made in the export panel (new and old projects start from it).
    pub fn last() -> RateMode {
        read_json(&config_dir().join("export-rate.json")).unwrap_or_default()
    }

    pub fn save_last(self) {
        let _ = std::fs::create_dir_all(config_dir());
        let _ = write_json(&config_dir().join("export-rate.json"), &self);
    }
}

/// Bytes in the megabytes the user types (Explorer's MB are MiB).
pub const MB: f64 = 1024.0 * 1024.0;

/// Video bitrate that makes a `duration`-second file of `mb` MB with `audio_bps` audio (3 %
/// container overhead kept aside). Never below 50 kb/s.
pub fn bitrate_for_size(mb: f64, duration: f64, audio_bps: u64) -> u64 {
    let total_bits = mb.max(0.0) * MB * 8.0 * 0.97;
    let per_s = total_bits / duration.max(0.1);
    ((per_s - audio_bps as f64).max(50_000.0)) as u64
}

/// Is this ffmpeg encoder a hardware one (worth a software fallback when it fails)?
pub fn is_hardware(codec: &str) -> bool {
    ["_nvenc", "_qsv", "_amf", "_mf"].iter().any(|s| codec.ends_with(s))
}

fn s(a: &[&str]) -> Vec<String> {
    a.iter().map(|x| x.to_string()).collect()
}

/// Rate-control flags for `codec` (an ffmpeg encoder name): constant quality `q` (x264 CRF
/// scale) or an average bitrate `bps` with a 1.5× peak and a 2× buffer.
pub fn rate_args(codec: &str, q: Option<u32>, bps: Option<u64>) -> Vec<String> {
    let hevc = codec.starts_with("hevc") || codec == "libx265";
    if let Some(b) = bps {
        let (b, max, buf) = (b.to_string(), (b * 3 / 2).to_string(), (b * 2).to_string());
        return match codec {
            c if c.ends_with("_nvenc") => s(&["-preset", "p5", "-rc", "vbr", "-b:v", &b, "-maxrate", &max, "-bufsize", &buf]),
            c if c.ends_with("_qsv") => s(&["-preset", "medium", "-b:v", &b, "-maxrate", &max, "-bufsize", &buf]),
            c if c.ends_with("_amf") => s(&["-quality", "quality", "-rc", "vbr_peak", "-b:v", &b, "-maxrate", &max, "-bufsize", &buf]),
            c if c.ends_with("_mf") => s(&["-rate_control", "u_vbr", "-b:v", &b]),
            "libx265" => s(&["-preset", "medium", "-b:v", &b, "-maxrate", &max, "-bufsize", &buf, "-x265-params", "log-level=error"]),
            _ => s(&["-preset", "medium", "-b:v", &b, "-maxrate", &max, "-bufsize", &buf]),
        };
    }
    let v = q.unwrap_or(20);
    // HEVC reaches the same look at a higher CRF value.
    let vq = if hevc { v + 3 } else { v };
    match codec {
        c if c.ends_with("_nvenc") => s(&["-preset", "p5", "-rc", "vbr", "-cq", &vq.to_string(), "-b:v", "0"]),
        c if c.ends_with("_qsv") => s(&["-preset", "medium", "-global_quality", &vq.to_string()]),
        c if c.ends_with("_amf") => s(&["-quality", "quality", "-rc", "cqp", "-qp_i", &vq.to_string(), "-qp_p", &(vq + 2).to_string()]),
        c if c.ends_with("_mf") => s(&["-quality", &(100u32.saturating_sub(vq * 2)).to_string(), "-rate_control", "quality"]),
        "libx265" => s(&["-preset", "medium", "-crf", &(v + 5).to_string(), "-x265-params", "log-level=error"]),
        _ => s(&["-preset", "medium", "-crf", &v.to_string()]),
    }
}

/// Best available H.265 encoder, probed once (hardware first, `libx265` otherwise).
pub fn hevc_encoder() -> &'static str {
    static ENC: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ENC.get_or_init(|| {
        for codec in ["hevc_nvenc", "hevc_qsv", "hevc_amf", "hevc_mf"] {
            let ok = tool_command("ffmpeg")
                .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=640x360:d=0.2", "-c:v", codec, "-f", "null", "-"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if ok {
                return codec.to_string();
            }
        }
        "libx265".to_string()
    })
}

/// "4.2 MB" / "1.3 GB" (MiB / GiB like Explorer).
pub fn fmt_size(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= MB * 1024.0 {
        format!("{:.2} GB", b / MB / 1024.0)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else {
        format!("{:.0} KB", (b / 1024.0).max(1.0))
    }
}

/// "3.4 Mb/s".
pub fn fmt_bitrate(bps: u64) -> String {
    if bps >= 1_000_000 {
        format!("{:.1} Mb/s", bps as f64 / 1_000_000.0)
    } else {
        format!("{} kb/s", bps / 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_to_bitrate() {
        // 60 s, 100 MB, 128k audio -> about 13.4 Mb/s video
        let b = bitrate_for_size(100.0, 60.0, 128_000);
        assert!((13_000_000..13_600_000).contains(&b), "{b}");
        assert_eq!(bitrate_for_size(0.01, 600.0, 128_000), 50_000);
        let est = RateMode::TargetSize { mb: 100.0 }.estimate_bytes(1920, 1080, 30, 60.0, 128_000);
        assert!((est as f64 / MB - 98.0).abs() < 2.0, "{}", est as f64 / MB);
    }

    #[test]
    fn encoder_flags() {
        let a = rate_args("h264_nvenc", None, Some(4_000_000));
        assert_eq!(a, s(&["-preset", "p5", "-rc", "vbr", "-b:v", "4000000", "-maxrate", "6000000", "-bufsize", "8000000"]));
        let x = rate_args("libx264", Some(23), None);
        assert!(x.contains(&"-crf".to_string()) && x.contains(&"23".to_string()));
        let h = rate_args("libx265", Some(23), None);
        assert!(h.contains(&"28".to_string()));
        assert!(rate_args("hevc_amf", None, Some(1_000_000)).contains(&"vbr_peak".to_string()));
        assert!(is_hardware("hevc_qsv") && !is_hardware("libx264"));
    }

    #[test]
    fn rate_mode_json() {
        let m: RateMode = serde_json::from_str(r#"{"TargetSize":{"mb":25.0}}"#).unwrap();
        assert_eq!(m, RateMode::TargetSize { mb: 25.0 });
        assert_eq!(serde_json::to_string(&RateMode::High).unwrap(), "\"High\"");
    }
}
