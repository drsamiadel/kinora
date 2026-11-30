//! Silent starts: "Download now" / "Download video" on a notch suggestion, the browser
//! extension's `download` / `download_video` and `kinora.exe --download` from a second launch
//! start right away, without opening the Downloads page. The notch shows the progress (its
//! Downloads activity reads [`crate::engine()`] and [`probes`], woken by [`crate::SIGNAL`]).
//!
//! Routes (through `services::open_tool`): `download-bg:<url>` queues a file,
//! `download-video-bg:<url>` asks yt-dlp about the page in the background and queues it in the
//! default quality (Settings › Downloads › Default video quality). While yt-dlp is asked, the
//! page is listed in [`probes`]; when it fails the probe keeps the error until
//! [`dismiss_probe`] (the notch offers "Open Downloads").
//!
//! [`overall`] sums the progress of several downloads (bytes-weighted) for the notch's ring.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kinora_shell_core::settings;
use parking_lot::Mutex;

use crate::engine::NewDownload;
use crate::state::Status;
use crate::video::{self, Quality, VideoRequest};
use crate::{keys, naming, FILE_PREFIX, VIDEO_PREFIX};

/// Silent route for a file: `download-bg:<url>`.
pub const BG_FILE_PREFIX: &str = "download-bg:";
/// Silent route for a video page: `download-video-bg:<url>`.
pub const BG_VIDEO_PREFIX: &str = "download-video-bg:";

/// Choices of Settings › Downloads › Default video quality, in order.
pub const QUALITY_CHOICES: [Quality; 5] = [Quality::Best, Quality::P1080, Quality::P720, Quality::P480, Quality::AudioM4a];

/// The default quality from its settings index (unknown → Best).
pub fn quality_from_index(i: i32) -> Quality {
    usize::try_from(i).ok().and_then(|i| QUALITY_CHOICES.get(i).copied()).unwrap_or(Quality::Best)
}

/// Settings › Downloads › Default video quality.
pub fn default_quality() -> Quality {
    quality_from_index(settings::get_int(keys::VIDEO_QUALITY, 0))
}

// ---- routes ---------------------------------------------------------------------------------------

/// Is `route` a silent download route?
pub fn handles(route: &str) -> bool {
    route.starts_with(BG_FILE_PREFIX) || route.starts_with(BG_VIDEO_PREFIX)
}

/// Split a silent route: `(is_video, url)` for a valid http(s) address.
pub fn parse_route(route: &str) -> Option<(bool, String)> {
    let (video, url) = if let Some(u) = route.strip_prefix(BG_VIDEO_PREFIX) {
        (true, u)
    } else {
        (false, route.strip_prefix(BG_FILE_PREFIX)?)
    };
    let url = url.trim();
    naming::is_http_url(url).then(|| (video, url.to_owned()))
}

/// The silent route for a hub request (`download:<url>` → `download-bg:<url>`,
/// `download-video:<url>` → `download-video-bg:<url>`); anything else is returned unchanged.
pub fn to_background(route: &str) -> String {
    if let Some(u) = route.strip_prefix(VIDEO_PREFIX) {
        format!("{BG_VIDEO_PREFIX}{u}")
    } else if let Some(u) = route.strip_prefix(FILE_PREFIX) {
        format!("{BG_FILE_PREFIX}{u}")
    } else {
        route.to_owned()
    }
}

/// The hub request for a silent route (`download-bg:<url>` → `download:<url>`), used when
/// nothing can show a silent download; anything else is returned unchanged.
pub fn to_foreground(route: &str) -> String {
    if let Some(u) = route.strip_prefix(BG_VIDEO_PREFIX) {
        format!("{VIDEO_PREFIX}{u}")
    } else if let Some(u) = route.strip_prefix(BG_FILE_PREFIX) {
        format!("{FILE_PREFIX}{u}")
    } else {
        route.to_owned()
    }
}

// ---- who shows them ---------------------------------------------------------------------------

static PRESENTER: AtomicBool = AtomicBool::new(false);

/// The notch's Downloads activity is running (it shows silent downloads and the completion
/// notice; the engine's own "Download complete" toast is then left out).
pub fn set_presenter(on: bool) {
    PRESENTER.store(on, Ordering::SeqCst);
}

/// Is the notch's Downloads activity running?
pub fn has_presenter() -> bool {
    PRESENTER.load(Ordering::SeqCst)
}

/// May a download start silently? True while the notch shows downloads, and while the notch is
/// switched on but still starting (a first launch with `--download`). Otherwise the caller opens
/// the Downloads page instead ([`to_foreground`]), so a download never starts unseen.
pub fn silent_ok() -> bool {
    has_presenter() || settings::get_bool("notch.enabled", true)
}

// ---- starting -----------------------------------------------------------------------------------

/// Start a silent route (see the module docs). Errors are English (invalid address, engine).
pub fn start_route(route: &str) -> Result<(), String> {
    let (video, url) = parse_route(route).ok_or_else(|| "Enter an http:// or https:// address.".to_owned())?;
    if video {
        start_video(&url);
        Ok(())
    } else {
        crate::engine().add(NewDownload { url, ..Default::default() }).map(|_| ())
    }
}

/// A video page being asked about (yt-dlp `-J`) before it is queued.
#[derive(Clone, Debug, PartialEq)]
pub struct Probe {
    /// Id (own counter, not a download id).
    pub id: u64,
    /// Page address.
    pub url: String,
    /// Why it failed (English, `" — "` + detail); `None` while yt-dlp is asked.
    pub error: Option<String>,
}

static PROBES: Mutex<Vec<Probe>> = Mutex::new(Vec::new());
static NEXT_PROBE: AtomicU64 = AtomicU64::new(1);

/// Pages being asked about, and failed ones until dismissed (oldest first).
pub fn probes() -> Vec<Probe> {
    PROBES.lock().clone()
}

/// Forget a failed (or pending) probe.
pub fn dismiss_probe(id: u64) {
    let mut p = PROBES.lock();
    let n = p.len();
    p.retain(|x| x.id != id);
    if p.len() != n {
        drop(p);
        crate::SIGNAL.bump();
    }
}

/// Ask yt-dlp about `url` on a background thread, then queue it in the default quality to the
/// downloads folder (single video, no subtitles). The same page asked twice is asked once.
pub fn start_video(url: &str) {
    let url = url.trim().to_owned();
    let id = {
        let mut p = PROBES.lock();
        if p.iter().any(|x| x.url == url && x.error.is_none()) {
            return;
        }
        p.retain(|x| x.url != url);
        let id = NEXT_PROBE.fetch_add(1, Ordering::SeqCst);
        p.push(Probe { id, url: url.clone(), error: None });
        id
    };
    crate::SIGNAL.bump();
    let spawned = std::thread::Builder::new().name("kinora-dl-probe".into()).spawn(move || {
        let cookies = crate::video_cookies();
        let r = video::probe(&url, cookies).and_then(|info| {
            // dismissed (cancelled) while yt-dlp was asked: queue nothing
            if !PROBES.lock().iter().any(|x| x.id == id) {
                return Ok(0);
            }
            crate::engine().add_video(VideoRequest {
                url: url.clone(),
                info,
                quality: default_quality(),
                subtitles: Vec::new(),
                playlist: false,
                dir: crate::download_dir(),
                cookies,
            })
        });
        {
            let mut p = PROBES.lock();
            match r {
                Ok(_) => p.retain(|x| x.id != id),
                Err(e) => {
                    log::warn!("downloads: video probe failed: {e}");
                    if let Some(x) = p.iter_mut().find(|x| x.id == id) {
                        x.error = Some(e);
                    }
                }
            }
        }
        crate::SIGNAL.bump();
    });
    if spawned.is_err() {
        if let Some(x) = PROBES.lock().iter_mut().find(|x| x.id == id) {
            x.error = Some("Could not start yt-dlp".into());
        }
        crate::SIGNAL.bump();
    }
}

// ---- progress of several downloads ---------------------------------------------------------------

/// One download's part in [`overall`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    /// State.
    pub status: Status,
    /// Total bytes when known.
    pub size: Option<u64>,
    /// Bytes done.
    pub done: u64,
    /// Bytes per second.
    pub speed: f64,
}

/// What [`overall`] found.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Overall {
    /// Downloads not finished yet (queued, downloading, paused).
    pub pending: usize,
    /// 0..1 bytes-weighted over the downloads whose size is known (finished ones count in
    /// full); `None` when no size is known yet (the ring spins).
    pub fraction: Option<f64>,
    /// Bytes done (all parts).
    pub done: u64,
    /// Total bytes of the parts with a known size.
    pub total: u64,
    /// Bytes per second (all parts).
    pub speed: f64,
    /// Seconds left, when every unfinished size is known and something moves.
    pub eta: Option<u64>,
}

/// Sum several downloads for one ring: failed and canceled ones are left out; finished ones
/// count in full (a finished download of unknown size counts what it received); unfinished ones
/// of unknown size do not move the fraction and make the ETA unknown.
pub fn overall(parts: &[Part]) -> Overall {
    let mut o = Overall { pending: 0, fraction: None, done: 0, total: 0, speed: 0.0, eta: None };
    let mut known_done = 0u64;
    let mut unknown_left = false;
    for p in parts {
        match p.status {
            Status::Failed | Status::Canceled => continue,
            Status::Completed => {
                let size = p.size.unwrap_or(p.done).max(p.done);
                o.total += size;
                known_done += size;
                o.done += size;
            }
            Status::Queued | Status::Downloading | Status::Paused => {
                o.pending += 1;
                o.done += p.done;
                if p.status == Status::Downloading {
                    o.speed += p.speed.max(0.0);
                }
                match p.size {
                    Some(s) => {
                        o.total += s;
                        known_done += p.done.min(s);
                    }
                    None => unknown_left = true,
                }
            }
        }
    }
    if o.total > 0 {
        o.fraction = Some((known_done as f64 / o.total as f64).clamp(0.0, 1.0));
    } else if o.pending == 0 && parts.iter().any(|p| p.status == Status::Completed) {
        o.fraction = Some(1.0);
    }
    if !unknown_left && o.pending > 0 && o.speed > 1.0 {
        o.eta = Some((o.total.saturating_sub(known_done) as f64 / o.speed).ceil() as u64);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(status: Status, size: Option<u64>, done: u64) -> Part {
        Part { status, size, done, speed: if status == Status::Downloading { 100.0 } else { 0.0 } }
    }

    #[test]
    fn routes() {
        assert_eq!(parse_route("download-bg:https://x.org/a.zip"), Some((false, "https://x.org/a.zip".into())));
        assert_eq!(parse_route("download-video-bg: https://youtu.be/x "), Some((true, "https://youtu.be/x".into())));
        assert_eq!(parse_route("download-bg:file:///C:/x"), None);
        assert_eq!(parse_route("download:https://x.org/a.zip"), None, "the hub route is not silent");
        assert!(handles("download-bg:https://x") && handles("download-video-bg:https://x") && !handles("download:https://x"));
        assert_eq!(to_background("download:https://x.org/a"), "download-bg:https://x.org/a");
        assert_eq!(to_background("download-video:https://y.org/v"), "download-video-bg:https://y.org/v");
        assert_eq!(to_background("downloads"), "downloads");
        assert_eq!(to_foreground("download-bg:https://x.org/a"), "download:https://x.org/a");
        assert_eq!(to_foreground("download-video-bg:https://y.org/v"), "download-video:https://y.org/v");
        // the hub's own parser takes the foreground form back
        assert_eq!(crate::parse_request(&to_foreground("download-video-bg:https://y.org/v")), Some((true, "https://y.org/v".into())));
        // a silent route never reaches the hub's "download:" arm by accident
        assert!(!BG_FILE_PREFIX.starts_with(FILE_PREFIX) && !BG_VIDEO_PREFIX.starts_with(VIDEO_PREFIX));
    }

    #[test]
    fn quality_setting() {
        assert_eq!(quality_from_index(0), Quality::Best);
        assert_eq!(quality_from_index(2), Quality::P720);
        assert_eq!(quality_from_index(4), Quality::AudioM4a);
        assert_eq!(quality_from_index(9), Quality::Best);
        assert_eq!(quality_from_index(-1), Quality::Best);
    }

    #[test]
    fn bytes_weighted() {
        // 100 of 1000 and 900 of 9000: 10 % each; 1000 of 10000 overall
        let o = overall(&[p(Status::Downloading, Some(1000), 100), p(Status::Downloading, Some(9000), 900)]);
        assert_eq!(o.pending, 2);
        assert!((o.fraction.unwrap() - 0.1).abs() < 1e-9);
        // a small file almost done does not make a big one look half done
        let o = overall(&[p(Status::Downloading, Some(100), 90), p(Status::Downloading, Some(9900), 0)]);
        assert!((o.fraction.unwrap() - 0.009).abs() < 1e-9);
        assert_eq!(o.total, 10_000);
        assert_eq!(o.eta, Some(50), "9910 bytes at 200 B/s");
    }

    #[test]
    fn unknown_sizes() {
        let o = overall(&[p(Status::Downloading, None, 5000)]);
        assert_eq!(o.fraction, None, "spins");
        assert_eq!(o.done, 5000);
        assert_eq!(o.eta, None);
        // mixed: the known one gives the fraction, the ETA stays unknown
        let o = overall(&[p(Status::Downloading, None, 5000), p(Status::Downloading, Some(1000), 250)]);
        assert!((o.fraction.unwrap() - 0.25).abs() < 1e-9);
        assert_eq!(o.eta, None);
        // finished without a size: counts what it received
        let o = overall(&[p(Status::Completed, None, 300), p(Status::Downloading, Some(300), 0)]);
        assert!((o.fraction.unwrap() - 0.5).abs() < 1e-9);
        assert_eq!(o.pending, 1);
    }

    #[test]
    fn mixed_states() {
        let o = overall(&[
            p(Status::Completed, Some(1000), 1000),
            p(Status::Failed, Some(5000), 10),
            p(Status::Canceled, Some(5000), 0),
            p(Status::Paused, Some(1000), 500),
            p(Status::Queued, Some(2000), 0),
        ]);
        assert_eq!(o.pending, 2, "paused + queued");
        assert!((o.fraction.unwrap() - 1500.0 / 4000.0).abs() < 1e-9);
        assert_eq!(o.speed, 0.0);
        assert_eq!(o.eta, None, "nothing moves");
        // done with no sizes at all
        let o = overall(&[p(Status::Completed, None, 0)]);
        assert_eq!(o.fraction, Some(1.0));
        assert_eq!(o.pending, 0);
        // nothing at all
        let o = overall(&[]);
        assert_eq!((o.pending, o.fraction), (0, None));
        // done never above the size
        let o = overall(&[p(Status::Downloading, Some(100), 150)]);
        assert_eq!(o.fraction, Some(1.0));
    }
}
