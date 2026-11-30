//! Page → audio stream with **yt-dlp**, plus the pure parsing behind it (tested with hand-written
//! JSON, no network).
//!
//! [`resolve`] runs `yt-dlp -J --no-playlist -f "bestaudio[abr<=160]/bestaudio/best" -- <url>`
//! once: with a single format selected, yt-dlp puts that format's `url`, `abr`, `acodec` and
//! `http_headers` at the top of the JSON next to the title, channel, thumbnails, duration and
//! chapters, so one call gives both the stream and what the notch shows (no separate `-g`). When
//! the top level has no URL (older yt-dlp, odd extractors) [`select_format`] applies the same
//! rule to `formats` itself. The trailing `/best` keeps sites that only have muxed formats
//! working (ffmpeg drops the video with `-vn`).
//!
//! Stream URLs expire (YouTube: `expire=<unix time>` in the URL, about 6 h). [`url_expiry`] reads
//! it, [`needs_refresh`] says when to resolve again before reopening, and [`is_expired_error`]
//! recognises ffmpeg's "403 Forbidden" when the address died while playing.

use std::path::PathBuf;
use std::process::Stdio;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// yt-dlp format selector: best audio-only format up to 160 kbps, else the best audio-only
/// format, else the best muxed one.
pub const FORMAT: &str = "bestaudio[abr<=160]/bestaudio/best";
/// Bitrate cap of [`FORMAT`] (kbps).
pub const MAX_ABR: f64 = 160.0;
/// Resolve again when the stream address expires within this many seconds.
pub const EXPIRY_MARGIN: u64 = 120;

/// A chapter of the video.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    /// Start (s).
    pub start: f64,
    /// End (s; the next chapter's start or the video's end).
    pub end: f64,
    /// Title (may be empty).
    pub title: String,
}

/// The audio stream chosen for a page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stream {
    /// Direct media address (handed to ffmpeg).
    pub url: String,
    /// HTTP headers yt-dlp says the address needs (`Accept-Encoding` left out).
    pub headers: Vec<(String, String)>,
    /// yt-dlp format id.
    pub format_id: String,
    /// Audio bitrate (kbps) when known.
    pub abr: Option<f64>,
    /// Audio codec (`opus`, `mp4a.40.2`…).
    pub acodec: String,
    /// The format has no video (false: a muxed fallback, more data per minute).
    pub audio_only: bool,
    /// Size of the stream in bytes when the site tells.
    pub filesize: Option<u64>,
    /// When the address stops working (unix seconds), when it says.
    pub expires: Option<u64>,
}

/// The page's playlist (from the address or the JSON).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlaylistRef {
    /// Title when known.
    pub title: String,
    /// Number of videos when known.
    pub count: Option<u32>,
}

/// What the notch shows about a page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    /// Video id (yt-dlp `id`).
    pub id: String,
    /// Canonical page address (`webpage_url`, else the address given).
    pub page_url: String,
    /// Title.
    pub title: String,
    /// Channel / uploader.
    pub channel: String,
    /// Thumbnail address (JPEG / PNG preferred, about 480 px wide).
    pub thumbnail: Option<String>,
    /// Length (s) when known.
    pub duration: Option<f64>,
    /// Chapters, in order.
    pub chapters: Vec<Chapter>,
    /// A live stream (no seeking, no end).
    pub live: bool,
    /// The page belongs to a playlist.
    pub playlist: Option<PlaylistRef>,
}

/// A resolved page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    /// What to show.
    pub meta: Meta,
    /// What to play.
    pub stream: Stream,
}

/// A playlist entry (from a flat listing).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Page address.
    pub url: String,
    /// Title (may be empty).
    #[serde(default)]
    pub title: String,
    /// Video id (may be empty).
    #[serde(default)]
    pub id: String,
}

/// Why resolving failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// yt-dlp is not installed.
    NoYtDlp,
    /// Anything else (English message for the user).
    Error(String),
}

fn num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

fn s(v: &Value) -> Option<String> {
    v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn has_codec(f: &Value, k: &str) -> bool {
    f.get(k).and_then(Value::as_str).is_some_and(|c| !c.is_empty() && c != "none")
}

/// Has audio and no video?
fn audio_only(f: &Value) -> bool {
    let vcodec = f.get("vcodec").and_then(Value::as_str);
    has_codec(f, "acodec") && (vcodec == Some("none") || (vcodec.is_none() && f.get("video_ext").and_then(Value::as_str) == Some("none")))
}

/// Usable at all (has an address, not DRM, not a storyboard)?
fn playable(f: &Value) -> bool {
    s(&f["url"]).is_some() && !f["has_drm"].as_bool().unwrap_or(false) && f.get("protocol").and_then(Value::as_str) != Some("mhtml")
}

/// The format yt-dlp's [`FORMAT`] would pick from a `formats` list (sorted worst → best, like
/// yt-dlp writes it): the highest-bitrate audio-only format up to `max_abr` kbps (unknown
/// bitrates fail the cap, as in yt-dlp), else the best audio-only format, else the best format
/// that has audio.
pub fn select_format(formats: &[Value], max_abr: f64) -> Option<&Value> {
    let rate = |f: &Value| num(&f["abr"]).or_else(|| if audio_only(f) { num(&f["tbr"]) } else { None });
    let best = |pred: &dyn Fn(&Value) -> bool| -> Option<usize> {
        // Ties (and unknown rates) go to the later format: yt-dlp lists better ones last.
        let mut best: Option<(usize, f64)> = None;
        for (i, f) in formats.iter().enumerate() {
            if !pred(f) {
                continue;
            }
            let r = rate(f).unwrap_or(-1.0);
            if best.is_none_or(|(_, br)| r >= br) {
                best = Some((i, r));
            }
        }
        best.map(|b| b.0)
    };
    let audio = |f: &Value| playable(f) && audio_only(f);
    let pick = best(&|f| audio(f) && rate(f).is_some_and(|r| r <= max_abr))
        .or_else(|| best(&audio))
        // Muxed fallback: yt-dlp's `best` is the last format with audio.
        .or_else(|| formats.iter().rposition(|f| playable(f) && has_codec(f, "acodec")))?;
    formats.get(pick)
}

/// A thumbnail for the notch and the media flyout: JPEG / PNG (WebP needs an extra Windows
/// codec) about 480 px wide; else yt-dlp's `thumbnail`.
pub fn pick_thumbnail(v: &Value) -> Option<String> {
    let mut best: Option<(i64, String)> = None;
    for t in v["thumbnails"].as_array().into_iter().flatten() {
        let Some(url) = s(&t["url"]) else { continue };
        if !url.starts_with("http") {
            continue;
        }
        let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
        let webp = path.ends_with(".webp") || path.contains("/vi_webp/");
        let score = if webp { 1_000_000 } else { 0 }
            + match num(&t["width"]) {
                Some(w) => (w - 480.0).abs() as i64,
                None => 50_000,
            };
        // yt-dlp sorts thumbnails worst → best: ties go to the later one.
        if best.as_ref().is_none_or(|(b, _)| score <= *b) {
            best = Some((score, url));
        }
    }
    match best {
        Some((score, url)) if score < 1_000_000 => Some(url),
        other => s(&v["thumbnail"]).filter(|u| u.starts_with("http")).or(other.map(|b| b.1)),
    }
}

/// Chapters from yt-dlp's `chapters` (sorted; a missing end is the next start or the length).
pub fn parse_chapters(v: &Value) -> Vec<Chapter> {
    let duration = num(&v["duration"]);
    let mut out: Vec<Chapter> = v["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let start = num(&c["start_time"])?.max(0.0);
            Some(Chapter { start, end: num(&c["end_time"]).unwrap_or(-1.0), title: s(&c["title"]).unwrap_or_default() })
        })
        .collect();
    out.sort_by(|a, b| a.start.total_cmp(&b.start));
    out.dedup_by(|b, a| (a.start - b.start).abs() < 0.001);
    let n = out.len();
    for i in 0..n {
        let next = if i + 1 < n { Some(out[i + 1].start) } else { duration };
        let c = &mut out[i];
        if c.end <= c.start {
            c.end = next.unwrap_or(c.start);
        }
        if let Some(nx) = next {
            c.end = c.end.min(nx.max(c.start));
        }
    }
    // A single chapter covering everything says nothing.
    if out.len() == 1 && out[0].start < 1.0 && duration.is_none_or(|d| out[0].end >= d - 1.0) {
        out.clear();
    }
    out
}

/// Index of the chapter playing at `pos` seconds.
pub fn chapter_at(chapters: &[Chapter], pos: f64) -> Option<usize> {
    chapters.iter().rposition(|c| pos + 0.25 >= c.start)
}

/// Expiry (unix seconds) of a stream address: YouTube's `expire=` query parameter or
/// `/expire/<n>/` path part.
pub fn url_expiry(url: &str) -> Option<u64> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    for kv in query.split('&') {
        if let Some(v) = kv.strip_prefix("expire=") {
            return v.parse().ok();
        }
    }
    let mut parts = path.split('/');
    while let Some(p) = parts.next() {
        if p == "expire" {
            return parts.next().and_then(|v| v.parse().ok());
        }
    }
    None
}

/// Should the address be resolved again before (re)opening it at `now` (unix seconds)?
pub fn needs_refresh(expires: Option<u64>, now: u64) -> bool {
    expires.is_some_and(|e| now + EXPIRY_MARGIN >= e)
}

/// Does ffmpeg's error output say the address is no longer valid (expired / forbidden)?
pub fn is_expired_error(stderr: &str) -> bool {
    let l = stderr.to_ascii_lowercase();
    l.contains("403 forbidden") || l.contains("http error 403") || l.contains("410 gone") || l.contains("http error 410") || l.contains("server returned 403")
}

/// Network trouble that a plain retry may fix.
pub fn is_network_error(stderr: &str) -> bool {
    let l = stderr.to_ascii_lowercase();
    ["timed out", "connection", "network", "http error 5", "server returned 5", "temporarily", "reset by peer", "end of file", "i/o error", "input/output error"].iter().any(|k| l.contains(k))
}

/// Megabytes per minute of a stream: from the bitrate, else from the size and length.
pub fn mb_per_minute(abr: Option<f64>, filesize: Option<u64>, duration: Option<f64>) -> Option<f64> {
    if let Some(k) = abr.filter(|k| *k > 0.0) {
        return Some(k * 1000.0 / 8.0 * 60.0 / 1_000_000.0);
    }
    match (filesize, duration) {
        (Some(b), Some(d)) if d > 1.0 && b > 0 => Some(b as f64 / d * 60.0 / 1_000_000.0),
        _ => None,
    }
}

/// "1", "0.7", "12": megabytes per minute for the data-saver note.
pub fn fmt_mb(mb: f64) -> String {
    if mb >= 9.5 {
        format!("{:.0}", mb)
    } else if (mb - mb.round()).abs() < 0.05 && mb >= 0.95 {
        format!("{:.0}", mb.round())
    } else {
        format!("{:.1}", mb.max(0.1))
    }
}

fn headers_of(f: &Value) -> Vec<(String, String)> {
    let mut h: Vec<(String, String)> = f["http_headers"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
        // ffmpeg would get a compressed body it does not expect.
        .filter(|(k, v)| !k.eq_ignore_ascii_case("accept-encoding") && !k.contains(['\r', '\n', ':']) && !v.contains(['\r', '\n']))
        .collect();
    h.sort();
    h
}

fn stream_of(f: &Value) -> Stream {
    let url = s(&f["url"]).unwrap_or_default();
    Stream {
        expires: url_expiry(&url),
        url,
        headers: headers_of(f),
        format_id: s(&f["format_id"]).unwrap_or_default(),
        abr: num(&f["abr"]).filter(|x| *x > 0.0).or_else(|| if audio_only(f) { num(&f["tbr"]).filter(|x| *x > 0.0) } else { None }),
        acodec: s(&f["acodec"]).unwrap_or_default(),
        audio_only: audio_only(f),
        filesize: num(&f["filesize"]).or_else(|| num(&f["filesize_approx"])).filter(|x| *x > 0.0).map(|x| x as u64),
    }
}

/// YouTube video id of a watch / short / youtu.be address.
pub fn video_id(url: &str) -> Option<String> {
    let lower = url.to_ascii_lowercase();
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    if lower.contains("youtube.com/") || lower.contains("youtube-nocookie.com/") {
        for kv in query.split(['&', '#']) {
            if let Some(v) = kv.strip_prefix("v=") {
                return Some(v.to_owned()).filter(|v| !v.is_empty());
            }
        }
        for key in ["/shorts/", "/live/", "/embed/"] {
            if let Some(i) = path.find(key) {
                return path[i + key.len()..].split('/').next().map(str::to_owned).filter(|v| !v.is_empty());
            }
        }
    }
    if let Some(i) = lower.find("youtu.be/") {
        return path.get(i + 9..)?.split('/').next().map(str::to_owned).filter(|v| !v.is_empty());
    }
    None
}

/// Does the address name a playlist (`list=`)?
pub fn has_list_param(url: &str) -> bool {
    url.split_once('?').is_some_and(|(_, q)| q.split(['&', '#']).any(|kv| kv.strip_prefix("list=").is_some_and(|v| !v.is_empty())))
}

/// Parse `yt-dlp -J -f FORMAT --no-playlist` output. `page_url` is the address that was asked
/// (kept when yt-dlp gives no `webpage_url`).
pub fn parse_resolved(json: &str, page_url: &str) -> Result<Resolved, String> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| format!("yt-dlp gave an unreadable answer — {e}"))?;
    if !v.is_object() {
        return Err("yt-dlp gave an unreadable answer".into());
    }
    if v.get("_type").and_then(Value::as_str) == Some("playlist") {
        return Err("This address is a playlist. Open one of its videos.".into());
    }
    let formats = v["formats"].as_array().cloned().unwrap_or_default();
    // 1. The selected format at the top level; 2. the audio part of a merge; 3. our own pick.
    let stream = if s(&v["url"]).is_some() && v["format_id"].is_string() && playable(&v) {
        stream_of(&v)
    } else if let Some(f) = v["requested_formats"].as_array().and_then(|r| r.iter().find(|f| has_codec(f, "acodec") && playable(f))) {
        stream_of(f)
    } else if let Some(f) = select_format(&formats, MAX_ABR) {
        stream_of(f)
    } else if formats.iter().any(|f| f["has_drm"].as_bool().unwrap_or(false)) {
        return Err(kinora_downloads::video::DRM_ERROR.into());
    } else {
        return Err("No audio stream was found on this page.".into());
    };
    let live = v["is_live"].as_bool().unwrap_or(false) || v.get("live_status").and_then(Value::as_str) == Some("is_live");
    let mut playlist = s(&v["playlist_title"]).or_else(|| s(&v["playlist"])).map(|t| PlaylistRef { title: t, count: num(&v["playlist_count"]).or_else(|| num(&v["n_entries"])).map(|n| n as u32) });
    if playlist.is_none() && has_list_param(page_url) {
        playlist = Some(PlaylistRef::default());
    }
    let meta = Meta {
        id: s(&v["id"]).unwrap_or_default(),
        page_url: s(&v["webpage_url"]).filter(|u| u.starts_with("http")).unwrap_or_else(|| page_url.to_owned()),
        title: s(&v["title"]).or_else(|| s(&v["fulltitle"])).unwrap_or_else(|| page_url.to_owned()),
        channel: s(&v["channel"]).or_else(|| s(&v["uploader"])).or_else(|| s(&v["creator"])).unwrap_or_default(),
        thumbnail: pick_thumbnail(&v),
        duration: if live { None } else { num(&v["duration"]).filter(|d| *d > 0.0) },
        chapters: if live { Vec::new() } else { parse_chapters(&v) },
        live,
        playlist,
    };
    Ok(Resolved { meta, stream })
}

/// Parse `yt-dlp -J --flat-playlist --yes-playlist` output: (playlist title, entries).
pub fn parse_playlist(json: &str) -> Result<(String, Vec<Entry>), String> {
    let v: Value = serde_json::from_str(json.trim()).map_err(|e| format!("yt-dlp gave an unreadable answer — {e}"))?;
    let title = s(&v["title"]).unwrap_or_default();
    let mut entries = Vec::new();
    for e in v["entries"].as_array().into_iter().flatten() {
        let id = s(&e["id"]).unwrap_or_default();
        let url = match s(&e["url"]).or_else(|| s(&e["webpage_url"])) {
            Some(u) if u.starts_with("http") => u,
            _ if !id.is_empty() && e.get("ie_key").and_then(Value::as_str).is_some_and(|k| k.eq_ignore_ascii_case("youtube")) => format!("https://www.youtube.com/watch?v={id}"),
            _ => continue,
        };
        // Deleted / private videos of a playlist.
        let t = s(&e["title"]).unwrap_or_default();
        if t == "[Deleted video]" || t == "[Private video]" {
            continue;
        }
        entries.push(Entry { url, title: t, id });
    }
    if entries.is_empty() {
        return Err("This playlist has no videos Kinora can play.".into());
    }
    Ok((title, entries))
}

/// Where the current video sits in a playlist (by id, else by address).
pub fn position_in(entries: &[Entry], id: &str, page_url: &str) -> Option<usize> {
    let vid = video_id(page_url);
    entries.iter().position(|e| (!id.is_empty() && e.id == id) || (vid.is_some() && video_id(&e.url) == vid) || e.url == page_url)
}

// ---- running yt-dlp ------------------------------------------------------------------------

fn cookie_args() -> Vec<String> {
    use kinora_downloads::video::Cookies;
    let b = match kinora_downloads::video_cookies() {
        Cookies::Off => return Vec::new(),
        Cookies::Chrome => "chrome",
        Cookies::Edge => "edge",
        Cookies::Firefox => "firefox",
    };
    vec!["--cookies-from-browser".into(), b.into()]
}

/// Installed yt-dlp (`kinora_downloads` search).
pub fn ytdlp() -> Option<PathBuf> {
    kinora_downloads::video::ytdlp_path()
}

fn run_ytdlp(extra: &[&str], url: &str) -> Result<String, Failure> {
    let exe = ytdlp().ok_or(Failure::NoYtDlp)?;
    let child = crate::proc::hidden(&exe)
        .args(["-J", "--no-warnings", "--no-colors", "--encoding", "utf-8"])
        .args(extra)
        .args(cookie_args())
        .arg("--")
        .arg(url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Failure::Error(format!("Could not start yt-dlp — {e}")))?;
    crate::proc::adopt(&child);
    let out = child.wait_with_output().map_err(|e| Failure::Error(format!("yt-dlp — {e}")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(Failure::Error(kinora_downloads::video::friendly_error(&String::from_utf8_lossy(&out.stderr))))
    }
}

/// Resolve a page to its audio stream (blocking: a worker thread only).
pub fn resolve(url: &str) -> Result<Resolved, Failure> {
    let json = run_ytdlp(&["--no-playlist", "-f", FORMAT], url)?;
    parse_resolved(&json, url).map_err(Failure::Error)
}

/// The videos of the page's playlist (blocking: a worker thread only).
pub fn playlist(url: &str) -> Result<(String, Vec<Entry>), Failure> {
    let json = run_ytdlp(&["--flat-playlist", "--yes-playlist"], url)?;
    parse_playlist(&json).map_err(Failure::Error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fmts() -> Vec<Value> {
        vec![
            json!({"format_id": "sb0", "url": "https://i.ytimg.com/sb/x", "protocol": "mhtml", "vcodec": "none", "acodec": "none"}),
            json!({"format_id": "139", "url": "https://r1.googlevideo.com/a?itag=139", "vcodec": "none", "acodec": "mp4a.40.5", "abr": 48.8}),
            json!({"format_id": "249", "url": "https://r1.googlevideo.com/a?itag=249", "vcodec": "none", "acodec": "opus", "abr": 50.1}),
            json!({"format_id": "140", "url": "https://r1.googlevideo.com/a?itag=140", "vcodec": "none", "acodec": "mp4a.40.2", "abr": 129.5}),
            json!({"format_id": "251", "url": "https://r1.googlevideo.com/a?itag=251", "vcodec": "none", "acodec": "opus", "abr": 135.2}),
            json!({"format_id": "774", "url": "https://r1.googlevideo.com/a?itag=774", "vcodec": "none", "acodec": "opus", "abr": 256.0}),
            json!({"format_id": "18", "url": "https://r1.googlevideo.com/a?itag=18", "vcodec": "avc1", "acodec": "mp4a.40.2", "tbr": 500.0}),
            json!({"format_id": "137", "url": "https://r1.googlevideo.com/a?itag=137", "vcodec": "avc1", "acodec": "none", "tbr": 4000.0}),
        ]
    }

    #[test]
    fn format_selection_caps_at_160_kbps() {
        let f = fmts();
        assert_eq!(select_format(&f, MAX_ABR).unwrap()["format_id"], "251");
        // Without anything under the cap: the best audio-only format.
        let high: Vec<Value> = f.iter().filter(|x| x["format_id"] == "774" || x["format_id"] == "18").cloned().collect();
        assert_eq!(select_format(&high, MAX_ABR).unwrap()["format_id"], "774");
        // Unknown bitrate fails the cap but is still audio.
        let unknown = vec![json!({"format_id": "a", "url": "https://x/a", "vcodec": "none", "acodec": "mp3"}), json!({"format_id": "v", "url": "https://x/v", "vcodec": "h264", "acodec": "aac"})];
        assert_eq!(select_format(&unknown, MAX_ABR).unwrap()["format_id"], "a");
        // Only muxed formats: the last one with audio.
        let muxed = vec![
            json!({"format_id": "low", "url": "https://x/1", "vcodec": "h264", "acodec": "aac"}),
            json!({"format_id": "high", "url": "https://x/2", "vcodec": "h264", "acodec": "aac"}),
            json!({"format_id": "silent", "url": "https://x/3", "vcodec": "h264", "acodec": "none"}),
        ];
        assert_eq!(select_format(&muxed, MAX_ABR).unwrap()["format_id"], "high");
        // DRM and storyboards are never picked.
        let drm = vec![json!({"format_id": "d", "url": "https://x/d", "vcodec": "none", "acodec": "aac", "abr": 128, "has_drm": true})];
        assert!(select_format(&drm, MAX_ABR).is_none());
        assert!(select_format(&[], MAX_ABR).is_none());
    }

    fn video_json() -> Value {
        json!({
            "id": "abcDEF12345",
            "title": "  Long talk ",
            "channel": "Some Channel",
            "uploader": "someone",
            "webpage_url": "https://www.youtube.com/watch?v=abcDEF12345",
            "duration": 3600,
            "thumbnail": "https://i.ytimg.com/vi_webp/abcDEF12345/maxresdefault.webp",
            "thumbnails": [
                {"url": "https://i.ytimg.com/vi/abcDEF12345/default.jpg", "width": 120, "height": 90},
                {"url": "https://i.ytimg.com/vi/abcDEF12345/hqdefault.jpg?sqp=x", "width": 480, "height": 360},
                {"url": "https://i.ytimg.com/vi_webp/abcDEF12345/sddefault.webp", "width": 480, "height": 360},
                {"url": "https://i.ytimg.com/vi/abcDEF12345/maxresdefault.jpg", "width": 1920, "height": 1080}
            ],
            "chapters": [
                {"start_time": 600.0, "end_time": 1800.0, "title": "Second"},
                {"start_time": 0.0, "end_time": 600.0, "title": "Intro"},
                {"start_time": 1800.0, "title": "Last"}
            ],
            "format_id": "251",
            "url": "https://rr3.googlevideo.com/videoplayback?expire=1700021600&ei=x&itag=251",
            "acodec": "opus",
            "vcodec": "none",
            "abr": 135.2,
            "filesize": 60_000_000,
            "http_headers": {"User-Agent": "Mozilla/5.0", "Accept": "*/*", "Accept-Encoding": "gzip", "Bad\r\nHeader": "x"},
            "formats": fmts()
        })
    }

    #[test]
    fn parses_a_resolved_video() {
        let r = parse_resolved(&video_json().to_string(), "https://youtu.be/abcDEF12345").unwrap();
        assert_eq!(r.meta.title, "Long talk");
        assert_eq!(r.meta.channel, "Some Channel");
        assert_eq!(r.meta.page_url, "https://www.youtube.com/watch?v=abcDEF12345");
        assert_eq!(r.meta.duration, Some(3600.0));
        assert_eq!(r.meta.thumbnail.as_deref(), Some("https://i.ytimg.com/vi/abcDEF12345/hqdefault.jpg?sqp=x"));
        assert!(!r.meta.live && r.meta.playlist.is_none());
        assert_eq!(r.stream.format_id, "251");
        assert_eq!(r.stream.abr, Some(135.2));
        assert!(r.stream.audio_only);
        assert_eq!(r.stream.expires, Some(1_700_021_600));
        assert_eq!(r.stream.headers, vec![("Accept".to_owned(), "*/*".to_owned()), ("User-Agent".to_owned(), "Mozilla/5.0".to_owned())]);
        assert_eq!(r.meta.chapters.len(), 3);
    }

    #[test]
    fn falls_back_to_own_selection_and_requested_formats() {
        let mut v = video_json();
        v.as_object_mut().unwrap().remove("url");
        let r = parse_resolved(&v.to_string(), "https://www.youtube.com/watch?v=abcDEF12345&list=PL1").unwrap();
        assert_eq!(r.stream.format_id, "251");
        assert_eq!(r.meta.playlist, Some(PlaylistRef::default()), "list= in the address offers the playlist");
        v["requested_formats"] = json!([fmts()[7].clone(), fmts()[3].clone()]);
        let r = parse_resolved(&v.to_string(), "x").unwrap();
        assert_eq!(r.stream.format_id, "140", "audio part of a merge");
        let mut drm = json!({"title": "x", "formats": [{"format_id": "d", "url": "https://x", "acodec": "aac", "vcodec": "none", "has_drm": true}]});
        assert!(parse_resolved(&drm.to_string(), "x").unwrap_err().contains("DRM"));
        drm["formats"] = json!([]);
        assert!(parse_resolved(&drm.to_string(), "x").is_err());
        assert!(parse_resolved("not json", "x").is_err());
        assert!(parse_resolved(r#"{"_type":"playlist","entries":[]}"#, "x").is_err());
    }

    #[test]
    fn live_streams_have_no_length_or_chapters() {
        let mut v = video_json();
        v["live_status"] = json!("is_live");
        let r = parse_resolved(&v.to_string(), "x").unwrap();
        assert!(r.meta.live && r.meta.duration.is_none() && r.meta.chapters.is_empty());
    }

    #[test]
    fn chapter_parsing() {
        let c = parse_chapters(&video_json());
        assert_eq!(c.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(), ["Intro", "Second", "Last"]);
        assert_eq!((c[0].start, c[0].end), (0.0, 600.0));
        assert_eq!((c[2].start, c[2].end), (1800.0, 3600.0), "missing end = the video's end");
        assert_eq!(chapter_at(&c, 0.0), Some(0));
        assert_eq!(chapter_at(&c, 599.9), Some(1), "a quarter second early counts (seek lands just before)");
        assert_eq!(chapter_at(&c, 2000.0), Some(2));
        // No end times, unsorted, a duplicate, overlapping ends.
        let v = json!({"duration": 100, "chapters": [{"start_time": 50, "title": "B"}, {"start_time": "0", "title": "A"}, {"start_time": 50.0, "title": "dup"}, {"start_time": 80, "end_time": 70}]});
        let c = parse_chapters(&v);
        assert_eq!(c.len(), 3);
        assert_eq!((c[0].end, c[1].end, c[2].end), (50.0, 80.0, 100.0));
        // One chapter covering everything is no chapter list; none at all is fine.
        assert!(parse_chapters(&json!({"duration": 100, "chapters": [{"start_time": 0, "end_time": 100, "title": "All"}]})).is_empty());
        assert!(parse_chapters(&json!({"chapters": null})).is_empty());
        assert_eq!(chapter_at(&[], 5.0), None);
        let late = parse_chapters(&json!({"duration": 100, "chapters": [{"start_time": 10, "title": "x"}, {"start_time": 60, "title": "y"}]}));
        assert_eq!(chapter_at(&late, 3.0), None, "before the first chapter");
    }

    #[test]
    fn url_expiry_handling() {
        assert_eq!(url_expiry("https://r.googlevideo.com/videoplayback?a=1&expire=1700000000&b=2"), Some(1_700_000_000));
        assert_eq!(url_expiry("https://manifest.googlevideo.com/api/manifest/hls_playlist/expire/1700000123/ei/x/file/index.m3u8"), Some(1_700_000_123));
        assert_eq!(url_expiry("https://cdn.example.com/a.m4a"), None);
        assert_eq!(url_expiry("https://x/a?expire=soon"), None);
        assert!(!needs_refresh(None, 1_700_000_000));
        assert!(!needs_refresh(Some(1_700_000_000), 1_700_000_000 - EXPIRY_MARGIN - 1));
        assert!(needs_refresh(Some(1_700_000_000), 1_700_000_000 - EXPIRY_MARGIN));
        assert!(needs_refresh(Some(1_700_000_000), 1_700_009_999));
        assert!(is_expired_error("[https @ 000001] HTTP error 403 Forbidden\nError opening input: Server returned 403 Forbidden (access denied)"));
        assert!(is_expired_error("Server returned 403 Forbidden (access denied)"));
        assert!(is_expired_error("HTTP error 410 Gone"));
        assert!(!is_expired_error("Connection timed out"));
        assert!(is_network_error("[tls @ 0] Error in the pull function.\nConnection reset by peer"));
        assert!(!is_network_error("Invalid data found when processing input"));
    }

    #[test]
    fn data_saver_numbers() {
        assert!((mb_per_minute(Some(128.0), None, None).unwrap() - 0.96).abs() < 1e-9);
        assert_eq!(fmt_mb(mb_per_minute(Some(128.0), None, None).unwrap()), "1");
        assert_eq!(fmt_mb(mb_per_minute(Some(135.2), None, None).unwrap()), "1");
        assert_eq!(fmt_mb(mb_per_minute(Some(50.0), None, None).unwrap()), "0.4");
        assert_eq!(fmt_mb(mb_per_minute(Some(256.0), None, None).unwrap()), "1.9");
        assert_eq!(fmt_mb(12.4), "12");
        assert!((mb_per_minute(None, Some(60_000_000), Some(3600.0)).unwrap() - 1.0).abs() < 1e-9);
        assert_eq!(mb_per_minute(None, Some(1), None), None);
        assert_eq!(mb_per_minute(Some(0.0), None, None), None);
    }

    #[test]
    fn ids_and_playlists() {
        assert_eq!(video_id("https://www.youtube.com/watch?v=abc&list=PL1").as_deref(), Some("abc"));
        assert_eq!(video_id("https://m.youtube.com/watch?feature=x&v=abc").as_deref(), Some("abc"));
        assert_eq!(video_id("https://youtu.be/abc?t=10").as_deref(), Some("abc"));
        assert_eq!(video_id("https://www.youtube.com/shorts/abc").as_deref(), Some("abc"));
        assert_eq!(video_id("https://vimeo.com/123"), None);
        assert!(has_list_param("https://www.youtube.com/watch?v=abc&list=PL1"));
        assert!(!has_list_param("https://www.youtube.com/watch?v=abc&list="));
        assert!(!has_list_param("https://www.youtube.com/watch?v=abc"));
        let j = json!({
            "_type": "playlist", "title": "My list",
            "entries": [
                {"_type": "url", "ie_key": "Youtube", "id": "one", "url": "https://www.youtube.com/watch?v=one", "title": "First"},
                {"_type": "url", "ie_key": "Youtube", "id": "two", "title": "Second"},
                {"_type": "url", "ie_key": "Youtube", "id": "gone", "url": "https://www.youtube.com/watch?v=gone", "title": "[Deleted video]"},
                {"_type": "url", "ie_key": "Other", "id": "nourl"},
                {"_type": "url", "id": "three", "url": "https://www.youtube.com/watch?v=three"}
            ]
        });
        let (title, e) = parse_playlist(&j.to_string()).unwrap();
        assert_eq!(title, "My list");
        assert_eq!(e.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["one", "two", "three"]);
        assert_eq!(e[1].url, "https://www.youtube.com/watch?v=two");
        assert_eq!(position_in(&e, "", "https://youtu.be/two"), Some(1));
        assert_eq!(position_in(&e, "three", "x"), Some(2));
        assert_eq!(position_in(&e, "zzz", "https://youtu.be/zzz"), None);
        assert!(parse_playlist(r#"{"entries":[]}"#).is_err());
    }
}
