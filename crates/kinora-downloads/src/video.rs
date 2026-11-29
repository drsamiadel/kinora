//! Video pages (YouTube, Facebook, … everything yt-dlp supports) downloaded with **yt-dlp**.
//!
//! Kinora never bundles or silently downloads yt-dlp: [`ytdlp_path`] finds an installed copy
//! the way ffmpeg is found (`kinora_project::tools`: next to kinora.exe, PATH, registry PATH,
//! WinGet links / packages, scoop, Python `Scripts`), and [`start_ytdlp_install`] opens a
//! visible console running `winget install --id yt-dlp.yt-dlp -e --scope user` that the user
//! reads and accepts (falls back to the releases page). ffmpeg (for merging video + audio and
//! audio extraction) is passed with `--ffmpeg-location`.
//!
//! Flow: [`probe`] runs `yt-dlp -J --no-playlist` (and a flat playlist listing for the count
//! when the address has one) → [`VideoInfo`]; the user picks a [`Quality`], subtitles and
//! "whole playlist"; [`crate::Engine::add_video`] queues it like any download. The job runs
//! `yt-dlp --newline --progress-template …` (no window, below-normal priority, inside a Windows
//! job object so pause / cancel / exit also stop ffmpeg) and parses the progress into the same
//! list. Pause kills the process; resume runs the same command again (yt-dlp `--continue`).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::{lower_priority, retry_wait, sleep_unless, Engine, Inner, Job, Outcome, Phase};
use crate::naming;
use crate::state::{Kind, Record, Status};

/// Shown in the UI next to "Download video".
pub const RIGHTS_NOTE: &str = "Only download videos you have the right to save. Protected (DRM) videos can't be downloaded.";
/// Error shown for DRM-protected videos.
pub const DRM_ERROR: &str = "Protected (DRM) videos can't be downloaded.";
/// Releases page (fallback when winget is missing).
pub const RELEASES_URL: &str = "https://github.com/yt-dlp/yt-dlp/releases";

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;

// ---- finding / installing yt-dlp ---------------------------------------------------------

/// Extra places pip / winget put `yt-dlp.exe` that the ffmpeg search does not cover.
fn extra_dirs() -> Vec<PathBuf> {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut dirs = Vec::new();
    let mut roots = Vec::new();
    if let Some(l) = env("LOCALAPPDATA") {
        roots.push(l.join(r"Microsoft\WinGet\Packages"));
        // pip install --user: %APPDATA%\Python\Python3xx\Scripts; python.org installs:
        // %LOCALAPPDATA%\Programs\Python\Python3xx\Scripts
        for base in [l.join(r"Programs\Python")] {
            for e in std::fs::read_dir(&base).into_iter().flatten().flatten() {
                dirs.push(e.path().join("Scripts"));
            }
        }
    }
    if let Some(pf) = env("ProgramFiles") {
        roots.push(pf.join(r"WinGet\Packages"));
    }
    if let Some(a) = env("APPDATA") {
        for e in std::fs::read_dir(a.join("Python")).into_iter().flatten().flatten() {
            dirs.push(e.path().join("Scripts"));
        }
    }
    for root in roots {
        let mut pkgs: Vec<PathBuf> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().to_ascii_lowercase().contains("yt-dlp"))
            .map(|e| e.path())
            .collect();
        pkgs.sort();
        pkgs.reverse();
        dirs.extend(pkgs);
    }
    dirs
}

/// Installed `yt-dlp.exe`, or `None`. Misses are not cached (an install is picked up).
pub fn ytdlp_path() -> Option<PathBuf> {
    kinora_project::tools::locate("yt-dlp").or_else(|| kinora_project::tools::search("yt-dlp.exe", &extra_dirs()))
}

/// Installed `ffmpeg.exe` (Kinora's own search).
pub fn ffmpeg_path() -> Option<PathBuf> {
    kinora_project::tools::locate("ffmpeg")
}

/// The console command that installs yt-dlp with winget (user scope). The user reads and
/// accepts winget's agreements in that window; without winget the releases page opens.
pub fn ytdlp_install_command() -> String {
    format!(
        "winget install --id yt-dlp.yt-dlp -e --scope user || (echo. & echo winget could not install yt-dlp. Opening the download page... & start \"\" {RELEASES_URL}) & echo. & echo You can close this window. Kinora picks up yt-dlp by itself. & pause"
    )
}

/// Open a visible console running [`ytdlp_install_command`]. False if it could not start
/// (the caller then opens [`RELEASES_URL`]).
pub fn start_ytdlp_install() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        kinora_project::tools::clear_cache();
        Command::new("cmd.exe").arg("/d").arg("/c").raw_arg(ytdlp_install_command()).creation_flags(CREATE_NEW_CONSOLE).spawn().is_ok()
    }
    #[cfg(target_os = "macos")]
    return kinora_project::tools::start_brew_install("yt-dlp");
    #[cfg(not(any(windows, target_os = "macos")))]
    false
}

/// Open a visible console installing ffmpeg (Kinora's recorder uses the same command).
pub fn start_ffmpeg_install() -> bool {
    kinora_project::tools::start_ffmpeg_install()
}

fn hidden(exe: &Path) -> Command {
    let mut c = Command::new(exe);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    c.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1").stdin(Stdio::null());
    c
}

/// `yt-dlp -U` (only when the user clicks "Update yt-dlp"). Returns yt-dlp's last line.
pub fn update_ytdlp() -> Result<String, String> {
    let exe = ytdlp_path().ok_or_else(|| "yt-dlp is not installed.".to_owned())?;
    let out = hidden(&exe).arg("-U").arg("--no-colors").output().map_err(|e| e.to_string())?;
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let last = text.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("").to_owned();
    if out.status.success() {
        Ok(last)
    } else {
        Err(last)
    }
}

// ---- options ------------------------------------------------------------------------------

/// What to download.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    /// Best video + best audio (merged to MP4 when possible).
    #[default]
    Best,
    /// Up to 1080p.
    P1080,
    /// Up to 720p.
    P720,
    /// Up to 480p.
    P480,
    /// Audio only, M4A.
    AudioM4a,
    /// Audio only, MP3.
    AudioMp3,
}

impl Quality {
    /// All choices in UI order.
    pub const ALL: [Quality; 6] = [Quality::Best, Quality::P1080, Quality::P720, Quality::P480, Quality::AudioM4a, Quality::AudioMp3];
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Quality::Best => "Best quality",
            Quality::P1080 => "1080p",
            Quality::P720 => "720p",
            Quality::P480 => "480p",
            Quality::AudioM4a => "Audio only (M4A)",
            Quality::AudioMp3 => "Audio only (MP3)",
        }
    }
    /// Maximum height for the video choices.
    pub fn max_height(self) -> Option<u32> {
        match self {
            Quality::P1080 => Some(1080),
            Quality::P720 => Some(720),
            Quality::P480 => Some(480),
            _ => None,
        }
    }
    /// Audio only?
    pub fn is_audio(self) -> bool {
        matches!(self, Quality::AudioM4a | Quality::AudioMp3)
    }
}

/// `--cookies-from-browser` choice (off by default; the cookies are read locally by yt-dlp).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Cookies {
    /// No cookies.
    #[default]
    Off,
    /// Google Chrome.
    Chrome,
    /// Microsoft Edge.
    Edge,
    /// Firefox.
    Firefox,
}

impl Cookies {
    /// From the settings index (0 off, 1 Chrome, 2 Edge, 3 Firefox).
    pub fn from_index(i: i32) -> Cookies {
        match i {
            1 => Cookies::Chrome,
            2 => Cookies::Edge,
            3 => Cookies::Firefox,
            _ => Cookies::Off,
        }
    }
    fn browser(self) -> Option<&'static str> {
        match self {
            Cookies::Off => None,
            Cookies::Chrome => Some("chrome"),
            Cookies::Edge => Some("edge"),
            Cookies::Firefox => Some("firefox"),
        }
    }
}

/// A subtitle track offered for download.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubTrack {
    /// yt-dlp language code (`ar`, `en`, `en-US`…).
    pub lang: String,
    /// Automatic captions (machine-made) instead of real subtitles.
    pub auto: bool,
}

/// What `yt-dlp -J` says about a page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    /// Title.
    pub title: String,
    /// Channel / uploader.
    pub uploader: Option<String>,
    /// Thumbnail URL.
    pub thumbnail: Option<String>,
    /// Seconds.
    pub duration: Option<f64>,
    /// Site (yt-dlp extractor).
    pub site: String,
    /// Video heights available, highest first (empty: audio only).
    pub heights: Vec<u32>,
    /// Approximate size per height (`(height, bytes)`, best video of that height + best audio).
    pub sizes: Vec<(u32, u64)>,
    /// Arabic / English subtitle tracks.
    pub subtitles: Vec<SubTrack>,
    /// The page is (or belongs to) a playlist.
    pub playlist: Option<PlaylistInfo>,
}

/// Playlist of a page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistInfo {
    /// Title.
    pub title: String,
    /// Number of videos when known.
    pub count: Option<u32>,
}

impl VideoInfo {
    /// The quality choices that make sense for this video.
    pub fn qualities(&self) -> Vec<Quality> {
        let max = self.heights.first().copied().unwrap_or(0);
        Quality::ALL
            .into_iter()
            .filter(|q| match q.max_height() {
                Some(h) => {
                    let below = match h {
                        1080 => 720,
                        720 => 480,
                        _ => 0,
                    };
                    max > below && self.heights.iter().any(|&x| x <= h)
                }
                None => true,
            })
            .collect()
    }
    /// Choices when downloading `playlist` too: every video can differ (and a playlist page may
    /// not list formats at all), so all resolution caps are offered; yt-dlp falls back to the
    /// best available below the cap for each video.
    pub fn qualities_for(&self, playlist: bool) -> Vec<Quality> {
        if playlist {
            Quality::ALL.to_vec()
        } else {
            self.qualities()
        }
    }
    /// Approximate size for a quality, when the site tells.
    pub fn approx_size(&self, q: Quality) -> Option<u64> {
        match q.max_height() {
            Some(h) => self.sizes.iter().find(|(x, _)| *x <= h).map(|s| s.1),
            None if !q.is_audio() => self.sizes.first().map(|s| s.1),
            None => None,
        }
    }
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn s(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn is_ar_or_en(lang: &str) -> bool {
    let l = lang.to_ascii_lowercase();
    l == "ar" || l.starts_with("ar-") || l == "en" || l.starts_with("en-")
}

/// Parse `yt-dlp -J` output (a video, or a playlist with entries).
pub fn parse_info(json: &str) -> Result<VideoInfo, String> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| format!("yt-dlp gave an unreadable answer — {e}"))?;
    if !v.is_object() {
        return Err("yt-dlp gave an unreadable answer".into());
    }
    let is_playlist = v.get("_type").and_then(Value::as_str) == Some("playlist");
    let mut info = VideoInfo {
        title: s(&v["title"]).unwrap_or_else(|| "video".into()),
        uploader: s(&v["uploader"]).or_else(|| s(&v["channel"])),
        thumbnail: s(&v["thumbnail"]),
        duration: num(&v["duration"]),
        site: s(&v["extractor_key"]).or_else(|| s(&v["extractor"])).unwrap_or_default(),
        ..Default::default()
    };
    if is_playlist {
        let count = num(&v["playlist_count"]).map(|n| n as u32).or_else(|| v["entries"].as_array().map(|a| a.len() as u32));
        info.playlist = Some(PlaylistInfo { title: info.title.clone(), count });
        return Ok(info);
    }
    if let Some(pl) = s(&v["playlist_title"]).or_else(|| s(&v["playlist"])) {
        info.playlist = Some(PlaylistInfo { title: pl, count: num(&v["playlist_count"]).or_else(|| num(&v["n_entries"])).map(|n| n as u32) });
    }
    let formats = v["formats"].as_array().cloned().unwrap_or_default();
    let size_of = |f: &Value| num(&f["filesize"]).or_else(|| num(&f["filesize_approx"])).map(|x| x as u64);
    let has = |f: &Value, k: &str| f.get(k).and_then(Value::as_str).is_some_and(|c| c != "none");
    let best_audio = formats.iter().filter(|f| has(f, "acodec") && !has(f, "vcodec")).filter_map(size_of).max().unwrap_or(0);
    let mut heights: Vec<u32> = Vec::new();
    let mut sizes: Vec<(u32, u64)> = Vec::new();
    for f in &formats {
        let Some(h) = num(&f["height"]).map(|h| h as u32).filter(|&h| h > 0) else { continue };
        if f.get("vcodec").and_then(Value::as_str) == Some("none") {
            continue;
        }
        if !heights.contains(&h) {
            heights.push(h);
        }
        if let Some(sz) = size_of(f) {
            let total = sz + if has(f, "acodec") { 0 } else { best_audio };
            match sizes.iter_mut().find(|(x, _)| *x == h) {
                Some(e) => e.1 = e.1.max(total),
                None => sizes.push((h, total)),
            }
        }
    }
    if formats.is_empty() {
        if let Some(h) = num(&v["height"]).map(|h| h as u32).filter(|&h| h > 0) {
            heights.push(h);
        }
    }
    heights.sort_unstable_by(|a, b| b.cmp(a));
    sizes.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    info.heights = heights;
    info.sizes = sizes;
    for (key, auto) in [("subtitles", false), ("automatic_captions", true)] {
        if let Some(map) = v[key].as_object() {
            let mut langs: Vec<&String> = map.keys().filter(|l| is_ar_or_en(l)).collect();
            langs.sort();
            for l in langs {
                // automatic captions in the same language as real ones add nothing
                if auto && info.subtitles.iter().any(|t| t.lang == *l) {
                    continue;
                }
                info.subtitles.push(SubTrack { lang: l.clone(), auto });
            }
        }
    }
    Ok(info)
}

/// Turn yt-dlp's error output into a message for the user (English; `" — "` + detail).
pub fn friendly_error(stderr: &str) -> String {
    let err = stderr.lines().map(str::trim).filter(|l| l.starts_with("ERROR:")).last().or_else(|| stderr.lines().map(str::trim).filter(|l| !l.is_empty()).last()).unwrap_or("").to_owned();
    let low = stderr.to_ascii_lowercase();
    let detail = err.trim_start_matches("ERROR:").trim().to_owned();
    if low.contains("drm") {
        return DRM_ERROR.to_owned();
    }
    if low.contains("unsupported url") {
        return format!("This site is not supported by yt-dlp — {detail}");
    }
    if low.contains("sign in") || low.contains("login") || low.contains("log in") || low.contains("private video") || low.contains("cookies") {
        return format!("This video needs a login: turn on \"Use my browser's cookies\" in Settings › Downloads — {detail}");
    }
    if low.contains("ffmpeg") && (low.contains("not found") || low.contains("not installed")) {
        return "ffmpeg is needed to merge video and audio. Install ffmpeg, then try again.".to_owned();
    }
    if detail.is_empty() {
        "yt-dlp stopped with an error.".to_owned()
    } else {
        format!("yt-dlp could not download this — {detail}")
    }
}

fn is_network_error(msg: &str) -> bool {
    let l = msg.to_ascii_lowercase();
    ["timed out", "connection", "getaddrinfo", "network", "http error 5", "temporarily", "reset by peer"].iter().any(|k| l.contains(k))
}

fn cookie_args(c: Cookies) -> Vec<String> {
    c.browser().map(|b| vec!["--cookies-from-browser".to_owned(), b.to_owned()]).unwrap_or_default()
}

/// Ask yt-dlp about a page (blocking; call from a background thread).
pub fn probe(url: &str, cookies: Cookies) -> Result<VideoInfo, String> {
    let exe = ytdlp_path().ok_or_else(|| "yt-dlp is not installed.".to_owned())?;
    let run = |extra: &[&str]| -> Result<String, String> {
        let out = hidden(&exe)
            .args(["-J", "--no-warnings", "--no-colors", "--encoding", "utf-8"])
            .args(extra)
            .args(cookie_args(cookies))
            .arg("--")
            .arg(url)
            .output()
            .map_err(|e| format!("Could not start yt-dlp — {e}"))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(friendly_error(&String::from_utf8_lossy(&out.stderr)))
        }
    };
    let mut info = parse_info(&run(&["--no-playlist"])?)?;
    let has_list = url.contains("list=") || info.playlist.is_some();
    if has_list && info.playlist.as_ref().is_none_or(|p| p.count.is_none()) {
        if let Ok(p) = run(&["--flat-playlist", "--yes-playlist"]).and_then(|j| parse_info(&j)) {
            if let Some(pl) = p.playlist {
                info.playlist = Some(pl);
            }
        }
    }
    Ok(info)
}

// ---- the job ------------------------------------------------------------------------------

/// A queued video download (saved with the record).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VideoJob {
    /// Title from the probe.
    pub title: String,
    /// Seconds.
    pub duration: Option<f64>,
    /// Chosen quality.
    pub quality: Quality,
    /// Subtitle languages to fetch (`auto` ones need `--write-auto-subs`).
    pub subtitles: Vec<SubTrack>,
    /// Whole playlist.
    pub playlist: bool,
    /// Videos in the playlist when known.
    pub playlist_count: Option<u32>,
    /// Browser cookies.
    pub cookies: Cookies,
    /// Output name without extension (single video) or folder name (playlist).
    pub stem: String,
    /// Finished files.
    pub files: Vec<PathBuf>,
    /// Playlist position `(index, count)`.
    pub item: Option<(u32, u32)>,
}

/// A new video download.
#[derive(Clone, Debug)]
pub struct VideoRequest {
    /// Page address.
    pub url: String,
    /// What the probe found.
    pub info: VideoInfo,
    /// Quality.
    pub quality: Quality,
    /// Subtitles to fetch.
    pub subtitles: Vec<SubTrack>,
    /// Whole playlist (opt-in).
    pub playlist: bool,
    /// Folder.
    pub dir: PathBuf,
    /// Browser cookies.
    pub cookies: Cookies,
}

/// `dir\stem.*` free? → `stem`, else `stem (2)`… (yt-dlp picks the extension later).
pub fn unique_stem(dir: &Path, stem: &str) -> String {
    let names: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().to_lowercase()).collect();
    let taken = |s: &str| {
        let l = s.to_lowercase();
        names.iter().any(|n| *n == l || n.starts_with(&format!("{l}.")))
    };
    if !taken(stem) {
        return stem.to_owned();
    }
    (2..10_000).map(|i| format!("{stem} ({i})")).find(|s| !taken(s)).unwrap_or_else(|| format!("{stem} ({})", crate::engine::unix_now()))
}

/// Sanitized title used as the file name (Arabic kept; no extension handling).
pub fn title_stem(title: &str) -> String {
    let s = naming::sanitize(&title.replace(['/', '\\'], "_"));
    let s: String = s.chars().take(150).collect();
    let s = s.trim_end_matches(['.', ' ']).to_owned();
    if s.is_empty() {
        "video".into()
    } else {
        s
    }
}

impl Engine {
    /// Queue a video download (yt-dlp).
    pub fn add_video(&self, req: VideoRequest) -> Result<u64, String> {
        if !naming::is_http_url(&req.url) {
            return Err("Enter an http:// or https:// address.".into());
        }
        let _ = std::fs::create_dir_all(&req.dir);
        let playlist = req.playlist && req.info.playlist.is_some();
        let base = if playlist { req.info.playlist.as_ref().map(|p| p.title.clone()).unwrap_or_default() } else { req.info.title.clone() };
        let stem = unique_stem(&req.dir, &title_stem(&base));
        let rec = Record {
            kind: Kind::Video,
            url: req.url.trim().to_owned(),
            dir: req.dir,
            name: if playlist { stem.clone() } else { req.info.title.clone() },
            connections: 1,
            status: Status::Queued,
            video: Some(VideoJob {
                title: req.info.title.clone(),
                duration: req.info.duration,
                quality: req.quality,
                subtitles: req.subtitles,
                playlist,
                playlist_count: if playlist { req.info.playlist.as_ref().and_then(|p| p.count) } else { None },
                cookies: req.cookies,
                stem,
                files: vec![],
                item: None,
            }),
            ..Default::default()
        };
        Ok(self.add_record(rec))
    }
}

/// Escape literal text for a yt-dlp output template.
fn tmpl_lit(s: &str) -> String {
    s.replace('%', "%%")
}

/// Marker lines written by our templates.
const PROGRESS_TEMPLATE: &str = "download:KDL %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s %(progress.eta)s %(info.playlist_index)s %(info.n_entries)s";
const POST_TEMPLATE: &str = "postprocess:KPP %(progress.status)s";
const FILE_PRINT: &str = "after_move:KFILE %(filepath)s";

/// yt-dlp arguments for a job (without the executable).
pub fn build_args(job: &VideoJob, url: &str, dir: &Path, ffmpeg: Option<&Path>, rate: u64) -> Vec<String> {
    let mut a: Vec<String> = ["--newline", "--progress", "--no-colors", "--encoding", "utf-8", "--no-mtime", "--continue", "--progress-template", PROGRESS_TEMPLATE, "--progress-template", POST_TEMPLATE, "--print", FILE_PRINT]
        .iter()
        .map(|s| s.to_string())
        .collect();
    a.push("-P".into());
    a.push(dir.to_string_lossy().into_owned());
    a.push("-o".into());
    a.push(if job.playlist { format!("{}/%(playlist_index)03d - %(title).150B.%(ext)s", tmpl_lit(&job.stem)) } else { format!("{}.%(ext)s", tmpl_lit(&job.stem)) });
    a.push(if job.playlist { "--yes-playlist" } else { "--no-playlist" }.into());
    match job.quality {
        Quality::AudioM4a => a.extend(["-f", "ba[ext=m4a]/ba/b", "-x", "--audio-format", "m4a"].map(String::from)),
        Quality::AudioMp3 => a.extend(["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0"].map(String::from)),
        q => {
            let f = match q.max_height() {
                Some(h) => format!("bv*[height<={h}]+ba/b[height<={h}]/bv*+ba/b"),
                None => "bv*+ba/b".to_owned(),
            };
            a.extend(["-f".to_owned(), f, "-S".to_owned(), "res,vcodec:h264,ext:mp4:m4a".to_owned(), "--merge-output-format".to_owned(), "mp4".to_owned()]);
        }
    }
    if !job.subtitles.is_empty() {
        a.push("--write-subs".into());
        if job.subtitles.iter().any(|t| t.auto) {
            a.push("--write-auto-subs".into());
        }
        a.push("--sub-langs".into());
        a.push(job.subtitles.iter().map(|t| t.lang.as_str()).collect::<Vec<_>>().join(","));
        a.push("--convert-subs".into());
        a.push("srt".into());
    }
    if let Some(f) = ffmpeg {
        a.push("--ffmpeg-location".into());
        a.push(f.to_string_lossy().into_owned());
    }
    if rate > 0 {
        a.push("--limit-rate".into());
        a.push(rate.to_string());
    }
    a.extend(cookie_args(job.cookies));
    a.push("--".into());
    a.push(url.to_owned());
    a
}

/// One parsed progress line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// Bytes done (current file).
    pub downloaded: u64,
    /// Total (or estimate) of the current file.
    pub total: Option<u64>,
    /// Bytes per second.
    pub speed: Option<f64>,
    /// Seconds left.
    pub eta: Option<u64>,
    /// Playlist position.
    pub item: Option<(u32, u32)>,
}

/// What a yt-dlp output line means.
#[derive(Clone, Debug, PartialEq)]
pub enum Line {
    /// Download progress.
    Progress(Progress),
    /// A post-processor (merge, audio extraction) runs.
    Post,
    /// A finished file.
    File(PathBuf),
    /// Anything else.
    Other,
}

/// Parse one line of yt-dlp output produced by [`build_args`]' templates.
pub fn parse_line(line: &str) -> Line {
    let line = line.trim_end_matches(['\r', '\n']);
    let t = line.trim_start();
    if let Some(rest) = t.strip_prefix("KFILE ") {
        return Line::File(PathBuf::from(rest.trim()));
    }
    if t.starts_with("KPP ") {
        return Line::Post;
    }
    let Some(rest) = t.strip_prefix("KDL ") else { return Line::Other };
    let f: Vec<Option<f64>> = rest.split_whitespace().map(|x| x.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)).collect();
    let get = |i: usize| f.get(i).copied().flatten();
    let Some(done) = get(0) else { return Line::Other };
    let item = match (get(5), get(6)) {
        (Some(i), Some(n)) if n >= 1.0 => Some((i as u32, n as u32)),
        _ => None,
    };
    Line::Progress(Progress { downloaded: done as u64, total: get(1).or(get(2)).map(|x| x as u64), speed: get(3), eta: get(4).map(|x| x as u64), item })
}

/// Delete yt-dlp's partial files of a record (cancel / remove).
pub fn delete_partials(rec: &Record) {
    let Some(v) = &rec.video else { return };
    let (dir, prefix) = if v.playlist { (rec.dir.join(&v.stem), String::new()) } else { (rec.dir.clone(), v.stem.to_lowercase()) };
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let n = e.file_name().to_string_lossy().to_lowercase();
        if n.starts_with(&prefix) && (n.ends_with(".part") || n.ends_with(".ytdl") || n.contains(".part-frag") || n.ends_with(".temp")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Kill-on-close job object holding yt-dlp and its ffmpeg children.
#[cfg(windows)]
struct ProcJob(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl ProcJob {
    fn new() -> Option<ProcJob> {
        use windows::core::PCWSTR;
        use windows::Win32::System::JobObjects::{CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE};
        // SAFETY: plain Win32 calls with valid arguments.
        unsafe {
            let h = CreateJobObjectW(None, PCWSTR::null()).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let _ = SetInformationJobObject(h, JobObjectExtendedLimitInformation, &info as *const _ as *const _, std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
            Some(ProcJob(h))
        }
    }
    fn assign(&self, child: &std::process::Child) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;
        // SAFETY: valid job and process handles.
        unsafe {
            let _ = AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle() as _));
        }
    }
    fn kill(&self) {
        use windows::Win32::System::JobObjects::TerminateJobObject;
        // SAFETY: valid job handle.
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }
}

#[cfg(windows)]
impl Drop for ProcJob {
    fn drop(&mut self) {
        // SAFETY: we own the handle; closing it kills what is left (KILL_ON_JOB_CLOSE).
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

enum Msg {
    Line(String),
    Err(String),
    Closed,
}

fn pump(r: impl Read + Send + 'static, tx: std::sync::mpsc::Sender<Msg>, err: bool) {
    let _ = std::thread::Builder::new().name("kinora-dl-ytdlp-io".into()).spawn(move || {
        let mut br = BufReader::new(r);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let s = String::from_utf8_lossy(&buf).into_owned();
                    let _ = tx.send(if err { Msg::Err(s) } else { Msg::Line(s) });
                }
            }
        }
        let _ = tx.send(Msg::Closed);
    });
}

enum Run {
    Done,
    Stopped,
    Failed(String),
}

fn run_once(inner: &Arc<Inner>, job: &Arc<Job>, exe: &Path) -> Run {
    let (url, dir, vj) = {
        let st = job.st.lock();
        (st.rec.url.clone(), st.rec.dir.clone(), st.rec.video.clone().unwrap_or_default())
    };
    let rate = inner.cfg.read().speed_limit;
    let args = build_args(&vj, &url, &dir, ffmpeg_path().as_deref(), rate);
    let _ = std::fs::create_dir_all(&dir);
    let mut cmd = hidden(exe);
    cmd.args(&args).current_dir(&dir).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Run::Failed(format!("Could not start yt-dlp — {e}")),
    };
    #[cfg(windows)]
    let pj = ProcJob::new();
    #[cfg(windows)]
    if let Some(p) = &pj {
        p.assign(&child);
    }
    let kill = |child: &mut std::process::Child| {
        #[cfg(windows)]
        if let Some(p) = &pj {
            p.kill();
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let (tx, rx) = std::sync::mpsc::channel();
    if let Some(o) = child.stdout.take() {
        pump(o, tx.clone(), false);
    }
    if let Some(e) = child.stderr.take() {
        pump(e, tx, true);
    }
    job.set_phase(Phase::Connecting);
    let mut errors: Vec<String> = Vec::new();
    let mut closed = 0;
    let mut last_bump = std::time::Instant::now();
    while closed < 2 {
        if job.stopping() {
            kill(&mut child);
            return Run::Stopped;
        }
        let msg = match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(m) => m,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        let line = match msg {
            Msg::Closed => {
                closed += 1;
                continue;
            }
            Msg::Line(l) => l,
            Msg::Err(l) => {
                if !l.trim().is_empty() && !matches!(parse_line(&l), Line::Progress(_) | Line::Post | Line::File(_)) {
                    errors.push(l.trim().to_owned());
                    if errors.len() > 60 {
                        errors.remove(0);
                    }
                }
                l
            }
        };
        match parse_line(&line) {
            Line::Progress(p) => {
                let mut st = job.st.lock();
                st.phase = Phase::Receiving;
                st.conns = 1;
                st.rec.written = p.downloaded;
                st.rec.size = p.total.or(st.rec.size);
                st.speed = p.speed.unwrap_or(0.0);
                st.eta = p.eta;
                if let (Some(v), Some(item)) = (st.rec.video.as_mut(), p.item) {
                    v.item = Some(item);
                }
            }
            Line::Post => job.st.lock().phase = Phase::Finishing,
            Line::File(f) => {
                let mut st = job.st.lock();
                if let Some(v) = st.rec.video.as_mut() {
                    if !v.files.contains(&f) {
                        v.files.push(f.clone());
                    }
                }
                st.rec.path = Some(f);
            }
            Line::Other => {}
        }
        if last_bump.elapsed() >= Duration::from_millis(400) {
            crate::SIGNAL.bump();
            last_bump = std::time::Instant::now();
        }
    }
    let status = loop {
        if job.stopping() {
            kill(&mut child);
            return Run::Stopped;
        }
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(e) => return Run::Failed(e.to_string()),
        }
    };
    if status.success() {
        Run::Done
    } else {
        Run::Failed(friendly_error(&errors.join("\n")))
    }
}

/// Job thread body for [`Kind::Video`].
pub(crate) fn run(inner: &Arc<Inner>, job: &Arc<Job>) -> Outcome {
    lower_priority(inner.cfg.read().low_priority);
    let Some(exe) = ytdlp_path() else { return Outcome::Failed("yt-dlp is not installed. Use \"Install yt-dlp\" in Downloads › Download video.".into()) };
    let mut attempt = 0u32;
    loop {
        match run_once(inner, job, &exe) {
            Run::Done => {
                let mut st = job.st.lock();
                if let Some(v) = st.rec.video.clone() {
                    if v.playlist {
                        st.rec.path = Some(st.rec.dir.join(&v.stem));
                    }
                }
                st.rec.finished = Some(crate::engine::unix_now());
                if let Some(p) = st.rec.path.clone() {
                    if p.is_file() {
                        if let Ok(m) = std::fs::metadata(&p) {
                            st.rec.size = Some(m.len());
                            st.rec.written = m.len();
                        }
                    }
                }
                return Outcome::Done;
            }
            Run::Stopped => return Outcome::Stopped,
            Run::Failed(m) => {
                attempt += 1;
                if !is_network_error(&m) || attempt > 3 {
                    return Outcome::Failed(m);
                }
                job.st.lock().rec.error = Some(m);
                let wait = retry_wait(&inner.cfg.read(), attempt);
                job.set_phase(Phase::Retrying { secs: wait.as_secs() as u32, attempt });
                if !sleep_unless(wait, &|| job.stopping()) {
                    return Outcome::Stopped;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-written excerpt of `yt-dlp -J` (fields Kinora reads).
    const SAMPLE: &str = r#"{
        "id": "abc123", "title": "\u062f\u0631\u0633 \u0627\u0644\u0628\u0631\u0645\u062c\u0629: Rust / Part 1?",
        "uploader": "Kinora Channel", "duration": 754.0, "extractor_key": "Youtube",
        "thumbnail": "https://i.example/abc.jpg",
        "playlist_title": "Rust course", "playlist_count": 12,
        "formats": [
            {"format_id": "140", "ext": "m4a", "vcodec": "none", "acodec": "mp4a.40.2", "filesize": 5000000},
            {"format_id": "251", "ext": "webm", "vcodec": "none", "acodec": "opus", "filesize_approx": 4500000},
            {"format_id": "137", "ext": "mp4", "height": 1080, "vcodec": "avc1", "acodec": "none", "filesize": 90000000},
            {"format_id": "248", "ext": "webm", "height": 1080, "vcodec": "vp9", "acodec": "none", "filesize_approx": 80000000},
            {"format_id": "136", "ext": "mp4", "height": 720, "vcodec": "avc1", "acodec": "none", "filesize": 40000000},
            {"format_id": "18", "ext": "mp4", "height": 360, "vcodec": "avc1", "acodec": "mp4a", "filesize": 20000000},
            {"format_id": "sb0", "ext": "mhtml", "height": 90, "vcodec": "none", "acodec": "none"}
        ],
        "subtitles": {"ar": [{"ext": "vtt"}], "fr": [{"ext": "vtt"}]},
        "automatic_captions": {"ar": [{"ext": "vtt"}], "en": [{"ext": "vtt"}], "de": [{"ext": "vtt"}]}
    }"#;

    #[test]
    fn parses_video_json() {
        let i = parse_info(SAMPLE).unwrap();
        assert_eq!(i.title, "\u{62f}\u{631}\u{633} \u{627}\u{644}\u{628}\u{631}\u{645}\u{62c}\u{629}: Rust / Part 1?");
        assert_eq!(i.uploader.as_deref(), Some("Kinora Channel"));
        assert_eq!(i.duration, Some(754.0));
        assert_eq!(i.site, "Youtube");
        assert_eq!(i.heights, vec![1080, 720, 360]);
        assert_eq!(i.sizes[0], (1080, 95_000_000));
        assert_eq!(i.approx_size(Quality::P720), Some(45_000_000));
        assert_eq!(i.subtitles, vec![SubTrack { lang: "ar".into(), auto: false }, SubTrack { lang: "en".into(), auto: true }]);
        assert_eq!(i.playlist, Some(PlaylistInfo { title: "Rust course".into(), count: Some(12) }));
        assert_eq!(i.qualities(), Quality::ALL.to_vec());
    }

    #[test]
    fn parses_playlist_and_audio_only() {
        let p = parse_info(r#"{"_type": "playlist", "title": "My list", "entries": [{"id": "a"}, {"id": "b"}, {"id": "c"}]}"#).unwrap();
        assert_eq!(p.playlist, Some(PlaylistInfo { title: "My list".into(), count: Some(3) }));
        let a = parse_info(r#"{"title": "Song", "formats": [{"vcodec": "none", "acodec": "mp3", "filesize": 1}]}"#).unwrap();
        assert!(a.heights.is_empty());
        assert_eq!(a.qualities(), vec![Quality::Best, Quality::AudioM4a, Quality::AudioMp3]);
        let small = parse_info(r#"{"title": "Clip", "formats": [{"vcodec": "h264", "acodec": "aac", "height": 480}]}"#).unwrap();
        assert_eq!(small.qualities(), vec![Quality::Best, Quality::P480, Quality::AudioM4a, Quality::AudioMp3]);
        assert!(parse_info("not json").is_err());
        assert!(parse_info("[1]").is_err());
    }

    #[test]
    fn parses_progress_lines() {
        assert_eq!(
            parse_line("KDL 1048576 10485760 NA 524288.5 18 NA NA\r\n"),
            Line::Progress(Progress { downloaded: 1_048_576, total: Some(10_485_760), speed: Some(524_288.5), eta: Some(18), item: None })
        );
        assert_eq!(parse_line("  KDL 100 NA 2000.0 NA NA 3 12"), Line::Progress(Progress { downloaded: 100, total: Some(2000), speed: None, eta: None, item: Some((3, 12)) }));
        assert_eq!(parse_line("KDL NA NA NA NA NA NA NA"), Line::Other);
        assert_eq!(parse_line("KPP started"), Line::Post);
        assert_eq!(parse_line("KFILE C:\\Users\\x\\Downloads\\\u{62f}\u{631}\u{633}.mp4\r"), Line::File(PathBuf::from("C:\\Users\\x\\Downloads\\\u{62f}\u{631}\u{633}.mp4")));
        assert_eq!(parse_line("[youtube] abc123: Downloading webpage"), Line::Other);
    }

    #[test]
    fn errors_are_friendly() {
        assert_eq!(friendly_error("ERROR: [Netflix] This video is DRM protected"), DRM_ERROR);
        assert_eq!(friendly_error("WARNING: x\nERROR: The requested site is known to use DRM protection."), DRM_ERROR);
        assert!(friendly_error("ERROR: Unsupported URL: https://x").starts_with("This site is not supported"));
        assert!(friendly_error("ERROR: [facebook] Sign in to confirm").starts_with("This video needs a login"));
        assert!(friendly_error("ERROR: something odd").ends_with("something odd"));
        assert!(is_network_error("ERROR: Unable to download: timed out"));
        assert!(!is_network_error(DRM_ERROR));
    }

    #[test]
    fn filenames_and_args() {
        assert_eq!(title_stem("\u{62f}\u{631}\u{633}: Rust / Part 1?"), "\u{62f}\u{631}\u{633}_ Rust _ Part 1_");
        assert_eq!(title_stem("..."), "download");
        assert_eq!(title_stem("100% done."), "100% done");
        let dir = std::env::temp_dir().join(format!("kinora-dl-video-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(unique_stem(&dir, "Clip"), "Clip");
        std::fs::write(dir.join("clip.mp4"), b"x").unwrap();
        assert_eq!(unique_stem(&dir, "Clip"), "Clip (2)");
        std::fs::write(dir.join("Clip (2).webm.part"), b"x").unwrap();
        assert_eq!(unique_stem(&dir, "Clip"), "Clip (3)");
        // partial files of a canceled job are removed, finished ones stay
        let rec = Record { dir: dir.clone(), video: Some(VideoJob { stem: "Clip (2)".into(), ..Default::default() }), ..Default::default() };
        delete_partials(&rec);
        assert!(!dir.join("Clip (2).webm.part").exists());
        assert!(dir.join("clip.mp4").exists());
        let _ = std::fs::remove_dir_all(&dir);

        let job = VideoJob { quality: Quality::P720, stem: "100% \u{62f}".into(), subtitles: vec![SubTrack { lang: "ar".into(), auto: false }, SubTrack { lang: "en".into(), auto: true }], cookies: Cookies::Edge, ..Default::default() };
        let a = build_args(&job, "https://www.youtube.com/watch?v=x", Path::new("C:\\D"), Some(Path::new("C:\\ff\\ffmpeg.exe")), 500_000);
        let has = |x: &[&str]| a.windows(x.len()).any(|w| w.iter().zip(x).all(|(p, q)| p == q));
        assert!(has(&["-o", "100%% \u{62f}.%(ext)s"]));
        assert!(has(&["-f", "bv*[height<=720]+ba/b[height<=720]/bv*+ba/b"]));
        assert!(has(&["--no-playlist"]));
        assert!(has(&["--write-subs", "--write-auto-subs", "--sub-langs", "ar,en"]));
        assert!(has(&["--ffmpeg-location", "C:\\ff\\ffmpeg.exe"]));
        assert!(has(&["--limit-rate", "500000"]));
        assert!(has(&["--cookies-from-browser", "edge"]));
        assert!(has(&["--", "https://www.youtube.com/watch?v=x"]));
        let mp3 = VideoJob { quality: Quality::AudioMp3, playlist: true, stem: "List".into(), ..Default::default() };
        let a = build_args(&mp3, "https://x/p", Path::new("C:\\D"), None, 0);
        assert!(a.contains(&"--yes-playlist".to_owned()) && a.contains(&"mp3".to_owned()));
        assert!(a.iter().any(|x| x.starts_with("List/%(playlist_index)03d")));
        assert!(!a.contains(&"--limit-rate".to_owned()) && !a.contains(&"--cookies-from-browser".to_owned()));
    }
}
