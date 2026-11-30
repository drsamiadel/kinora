//! # kinora-hints — "Kinora can help"
//!
//! When Kinora notices it can do something useful it offers it once, quietly: a notch card with
//! an action button ("Do it" / "Not now" / "Don't show again") and a soft edge wave
//! (`kinora_shell_core::gfx::wave`, the visual language of Game Mode's entrance).
//!
//! * **Engine** ([`engine`], pure): the master switch and each trigger's toggle (Settings →
//!   Notch → "Kinora can help"), "Don't show again" per hint kind (`notch.hints.never`), the same
//!   kind + item at most once an hour (or the hint's own cooldown, e.g. low disk space once a
//!   day — remembered across restarts), at most 6 hints an hour, and hints held back (up to 4,
//!   20 minutes) while a game, a full-screen app, a recording or Do Not Disturb is on.
//! * **Entry point**: [`kinora_shell_core::services::suggest`] (any module, any thread; this
//!   crate is its provider) or [`suggest`]. Accepted hints go to
//!   [`services::show_hint`](kinora_shell_core::services::show_hint) (the notch).
//! * **Triggers**: a copied link to a file / a video page ([`clip`]), a new archive or a big
//!   video in Downloads / Videos ([`watch`]), low space on the system drive (hourly check, once
//!   a day), a saved recording when captions are ready ([`recording_saved`], called by the app),
//!   the browser extension ([`suggest_from_browser`] or the `"hints.browser"` event). No hints
//!   during games at all (Game Mode has its own UI).
#![cfg(windows)]
#![warn(missing_docs)]

mod clip;
pub mod engine;
pub mod matchers;
mod watch;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

use kinora_shell_core::runtime::{self, ListenerId, TimerId};
use kinora_shell_core::services::{self, Hint, HintAction};
use kinora_shell_core::{settings, tr, trf, util, Module};

use engine::{Engine, Gate, Meta, Verdict};
use matchers::{FileKind, LinkKind};

/// Settings keys (all on the Notch page, section "Kinora can help").
pub mod keys {
    /// Master switch (default on).
    pub const MASTER: &str = "notch.hints";
    /// Play the edge wave with a suggestion (default on).
    pub const WAVE: &str = "notch.hints.wave";
    /// Copied links to files.
    pub const LINKS: &str = "notch.hints.links";
    /// Copied video page links.
    pub const VIDEOS: &str = "notch.hints.videos";
    /// Videos found by the browser extension.
    pub const BROWSER: &str = "notch.hints.browser";
    /// New archives in Downloads.
    pub const ARCHIVES: &str = "notch.hints.archives";
    /// New big videos in Downloads / Videos.
    pub const BIG_VIDEOS: &str = "notch.hints.bigVideos";
    /// Low disk space.
    pub const DISK: &str = "notch.hints.disk";
    /// Captions after a recording.
    pub const CAPTIONS: &str = "notch.hints.captions";
    /// Kinds the user chose "Don't show again" for (string list).
    pub const NEVER: &str = "notch.hints.never";
    /// Last time of long-cooldown hints, `kind|item=unix seconds` (string list).
    pub const LAST: &str = "notch.hints.last";
}

/// Hint kinds used by the built-in triggers.
pub mod kinds {
    /// A copied link to a downloadable file.
    pub const LINK_FILE: &str = "link.file";
    /// A copied video page link.
    pub const LINK_VIDEO: &str = "link.video";
    /// A new archive in Downloads.
    pub const FILE_ARCHIVE: &str = "file.archive";
    /// A new big video.
    pub const FILE_BIG_VIDEO: &str = "file.bigvideo";
    /// Low space on the system drive.
    pub const DISK_LOW: &str = "disk.low";
    /// The browser extension found a video on the page.
    pub const BROWSER_VIDEO: &str = "browser.video";
    /// The browser extension found a downloadable file link.
    pub const BROWSER_FILE: &str = "browser.file";
    /// A recording was saved and captions are ready.
    pub const REC_CAPTIONS: &str = "rec.captions";
}

/// Event the browser bridge may emit instead of calling [`suggest_from_browser`]:
/// payload `"<kind> <url>"`, e.g. `"video https://www.youtube.com/watch?v=…"`.
pub const BROWSER_EVENT: &str = "hints.browser";

/// The settings toggle of a hint kind (None = only the master switch).
pub fn toggle_for(kind: &str) -> Option<&'static str> {
    Some(match kind {
        kinds::LINK_FILE => keys::LINKS,
        kinds::LINK_VIDEO => keys::VIDEOS,
        kinds::FILE_ARCHIVE => keys::ARCHIVES,
        kinds::FILE_BIG_VIDEO => keys::BIG_VIDEOS,
        kinds::DISK_LOW => keys::DISK,
        kinds::BROWSER_VIDEO | kinds::BROWSER_FILE => keys::BROWSER,
        kinds::REC_CAPTIONS => keys::CAPTIONS,
        _ => return None,
    })
}

/// Suggestions on at all?
pub fn enabled() -> bool {
    settings::get_bool(keys::MASTER, true)
}

/// Is this kind allowed by the master switch and its own toggle?
pub fn kind_enabled(kind: &str) -> bool {
    enabled() && toggle_for(kind).is_none_or(|k| settings::get_bool(k, true))
}

/// Did the user choose "Don't show again" for this kind?
pub fn is_never(kind: &str) -> bool {
    settings::get_list(keys::NEVER).iter().any(|k| k == kind)
}

/// "Don't show again" for a kind (any thread).
pub fn never_show(kind: &str) {
    let mut l = settings::get_list(keys::NEVER);
    if !l.iter().any(|k| k == kind) {
        l.push(kind.to_owned());
        settings::set_list(keys::NEVER, &l);
    }
}

/// Forget every "Don't show again" (Settings button).
pub fn reset_never() {
    settings::set_list::<&str>(keys::NEVER, &[]);
}

static RECORDING: AtomicBool = AtomicBool::new(false);

/// Is a Kinora recording running (from the `"kinora.recording"` events)?
pub fn recording() -> bool {
    RECORDING.load(Ordering::SeqCst)
}

/// Should hints wait now? (a game, a full-screen app, a recording, Do Not Disturb)
pub fn busy() -> bool {
    services::game_active() || services::dnd_active() || recording() || util::foreground_is_fullscreen(None)
}

/// May the card play the edge wave? (setting + not recording; the wave itself also checks
/// games, full-screen apps, Do Not Disturb and Windows' "Show animations")
pub fn wave_enabled() -> bool {
    enabled() && settings::get_bool(keys::WAVE, true) && !recording()
}

/// Settings rows for the Notch page (section "Kinora can help").
pub fn settings_items() -> Vec<settings::Item> {
    use settings::*;
    let on = || get_bool(keys::MASTER, true);
    vec![
        header("Kinora can help"),
        toggle(keys::MASTER, "Kinora can help (suggestions)", true)
            .hint("When Kinora notices it can do something for you, it offers it once in the notch. Never during games, full-screen apps, recordings or Do Not Disturb"),
        toggle(keys::WAVE, "Show the edge wave", true)
            .hint("A soft light along the top of the screen when a suggestion appears. Off when Windows animations are off")
            .visible_if(on),
        toggle(keys::LINKS, "Copied download links", true).hint("Download a copied link to a file (zip, exe, mp4, pdf…) with Kinora: faster and resumable").visible_if(on),
        toggle(keys::VIDEOS, "Copied video links", true).hint("Listen to or download a copied YouTube or other video link").visible_if(on),
        toggle(keys::BROWSER, "Videos in the browser", true).hint("When the Kinora browser extension finds a video on the page").visible_if(on),
        toggle(keys::ARCHIVES, "Downloaded archives", true).hint("Extract a zip, rar or 7z file that just arrived in Downloads").visible_if(on),
        toggle(keys::BIG_VIDEOS, "Big videos", true).hint("Compress a new video over 500 MB in Downloads or Videos").visible_if(on),
        toggle(keys::DISK, "Low disk space", true).hint("When the system drive has less than 10 GB free, at most once a day").visible_if(on),
        toggle(keys::CAPTIONS, "Captions for new recordings", true).hint("After a recording is saved, when auto captions are on and a model is downloaded").visible_if(on),
        button("Reset “Don't show again”", reset_never)
            .hint("Show the suggestions you turned off from the notch again")
            .visible_if(|| !get_list(keys::NEVER).is_empty()),
    ]
}

// ---- engine glue ------------------------------------------------------------------------------

static ENGINE: LazyLock<Mutex<Engine<Hint>>> = LazyLock::new(|| Mutex::new(Engine::default()));
static SEEDED: AtomicBool = AtomicBool::new(false);

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn meta_of(h: &Hint) -> Meta {
    Meta { kind: h.kind.clone(), item: h.item.clone(), priority: h.priority, cooldown: h.cooldown_secs as f64 }
}

/// Long cooldowns survive restarts.
const PERSIST_MIN_SECS: u32 = 6 * 3600;

fn seed_persisted(e: &mut Engine<Hint>) {
    if SEEDED.swap(true, Ordering::SeqCst) {
        return;
    }
    for entry in settings::get_list(keys::LAST) {
        if let Some((k, t)) = entry.rsplit_once('=') {
            if let Ok(t) = t.parse::<f64>() {
                e.seed(k, t);
            }
        }
    }
}

fn persist(key: &str, at: f64) {
    let mut l: Vec<String> = settings::get_list(keys::LAST).into_iter().filter(|e| e.rsplit_once('=').is_none_or(|(k, _)| k != key)).collect();
    l.push(format!("{key}={at:.0}"));
    let n = l.len();
    if n > 20 {
        l.drain(..n - 20);
    }
    settings::set_list(keys::LAST, &l);
}

/// Offer a suggestion (any thread): the engine decides, then the notch shows it. Same as
/// [`services::suggest`].
pub fn suggest(h: Hint) {
    if h.kind.is_empty() || h.actions.is_empty() {
        return;
    }
    // Nothing can show it (notch off): drop it without spending its cooldown.
    if !services::has_show_hint() {
        return;
    }
    let gate = Gate { enabled: kind_enabled(&h.kind), never: is_never(&h.kind), busy: busy() };
    let meta = meta_of(&h);
    let now = unix_now();
    let verdict = {
        let mut e = ENGINE.lock();
        seed_persisted(&mut e);
        let v = e.decide(&meta, gate, now);
        match v {
            Verdict::Show => e.record(&meta, now),
            Verdict::Defer => e.defer(meta.clone(), h.clone(), now),
            _ => {}
        }
        v
    };
    log::debug!("hints: {} {:?}", meta.key(), verdict);
    if verdict == Verdict::Show {
        if h.cooldown_secs >= PERSIST_MIN_SECS {
            persist(&meta.key(), now);
        }
        services::show_hint(h);
    }
}

/// Try the hints that waited for the user to be free (any thread).
pub fn flush_waiting() {
    if !ENGINE.lock().has_waiting() || busy() {
        return;
    }
    let items = ENGINE.lock().take_waiting(unix_now());
    for (_, h) in items {
        suggest(h);
    }
}

// ---- triggers -----------------------------------------------------------------------------------

const G_DOWNLOAD: &str = "\u{E896}";
const G_VIDEO: &str = "\u{E714}";
const G_ARCHIVE: &str = "\u{E7B8}";
const G_DISK: &str = "\u{EDA2}";
const G_CAPTIONS: &str = "\u{ED1E}";

/// Silent download routes (`kinora_downloads::quick`): the download starts without opening the
/// Downloads page and the notch shows its progress.
pub const ROUTE_FILE_BG: &str = "download-bg:";
/// Silent video route: yt-dlp is asked in the background, the default quality is queued.
pub const ROUTE_VIDEO_BG: &str = "download-video-bg:";

fn video_hint(kind: &str, url: &str, title: String) -> Hint {
    Hint::new(kind, url, G_VIDEO, title, matchers::host_of(url))
        .tool(tr("Listen"), format!("listen:{url}"))
        .tool(tr("Download video"), format!("{ROUTE_VIDEO_BG}{url}"))
}

fn file_link_hint(kind: &str, url: &str, name: &str) -> Hint {
    let name = if name.is_empty() { matchers::host_of(url) } else { name.to_owned() };
    Hint::new(kind, url, G_DOWNLOAD, tr("Download with Kinora?"), trf!("%ls · faster and resumable", name)).tool(tr("Download now"), format!("{ROUTE_FILE_BG}{url}"))
}

/// A text was copied (shell thread, from [`clip`]).
pub(crate) fn on_copied_text(text: &str) {
    let Some((kind, url)) = matchers::link_kind(text) else { return };
    match kind {
        LinkKind::VideoPage => suggest(video_hint(kinds::LINK_VIDEO, &url, tr("Video link copied"))),
        LinkKind::File(_, name) => suggest(file_link_hint(kinds::LINK_FILE, &url, &name)),
    }
}

/// The file moved (the downloads organizer sorts new files into subfolders): look for it by
/// name and size up to two folders down.
fn resolve_moved(p: &Path, size: u64) -> PathBuf {
    if p.exists() {
        return p.to_path_buf();
    }
    let (Some(dir), Some(name)) = (p.parent(), p.file_name()) else { return p.to_path_buf() };
    let found = |d: &Path| {
        let c = d.join(name);
        c.metadata().ok().filter(|m| m.is_file() && m.len() == size).map(|_| c)
    };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if let Some(c) = found(&e.path()) {
            return c;
        }
        for e2 in std::fs::read_dir(e.path()).into_iter().flatten().flatten() {
            if e2.file_type().is_ok_and(|t| t.is_dir()) {
                if let Some(c) = found(&e2.path()) {
                    return c;
                }
            }
        }
    }
    p.to_path_buf()
}

fn route_for_file(prefix: &'static str, path: &Path, size: u64) -> HintAction {
    let path = path.to_path_buf();
    HintAction::Run(std::sync::Arc::new(move || {
        let p = resolve_moved(&path, size);
        services::open_tool(&format!("{prefix}{}", p.display()));
    }))
}

/// A finished file appeared in a watched folder (watcher thread).
pub(crate) fn on_new_file(path: &Path, size: u64) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let item = path.to_string_lossy().into_owned();
    match matchers::file_kind(&name) {
        Some(FileKind::Archive) => suggest(
            Hint::new(kinds::FILE_ARCHIVE, &item, G_ARCHIVE, tr("Archive downloaded"), name).action(tr("Extract here"), route_for_file("archive-here:", path, size)),
        ),
        Some(FileKind::Video) if matchers::is_big_video(&name, size) => suggest(
            Hint::new(kinds::FILE_BIG_VIDEO, &item, G_VIDEO, tr("Big video"), trf!("%ls · %ls. Compress it to save space.", name, matchers::fmt_size(size)))
                .action(tr("Compress video"), route_for_file("compress:", path, size)),
        ),
        _ => {}
    }
}

fn system_drive() -> String {
    let d = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
    let d = d.trim().trim_end_matches(['\\', '/']).to_owned();
    if d.is_empty() {
        "C:".into()
    } else {
        d
    }
}

fn free_bytes(root: &str) -> Option<u64> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w = util::wide(&format!("{root}\\"));
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }.ok()?;
    Some(free)
}

/// Check the system drive now (shell thread / any thread).
pub fn check_disk() {
    if !kind_enabled(kinds::DISK_LOW) {
        return;
    }
    let drive = system_drive();
    let Some(free) = free_bytes(&drive) else { return };
    if !matchers::disk_low(free) {
        return;
    }
    suggest(
        Hint::new(kinds::DISK_LOW, &drive, G_DISK, tr("Low disk space"), trf!("Only %ls free on %ls.", matchers::fmt_size(free), drive.clone()))
            .tool(tr("Free space with Cleaner"), "clean")
            .priority(1)
            .cooldown(86_400),
    );
}

/// A recording was saved to `dir` (the app calls this, any thread). `captions_ready`: auto
/// captions are on and the chosen model is downloaded. Offers "Add captions" (route
/// `captions:<dir>`, handled by the app).
pub fn recording_saved(dir: &Path, captions_ready: bool) {
    if !captions_ready {
        return;
    }
    let item = dir.to_string_lossy().into_owned();
    suggest(
        Hint::new(kinds::REC_CAPTIONS, &item, G_CAPTIONS, tr("Add captions?"), tr("Turn the speech in your new recording into captions, on this PC."))
            .tool(tr("Add captions"), format!("captions:{item}"))
            .priority(2),
    );
}

/// The browser extension reports something on the current page (any thread). `kind`:
/// `"video"` (a video Kinora can play / save: offers "Listen" / "Download video") or `"file"`
/// (a link to a downloadable file: offers "Download"). Other kinds and non-http(s) addresses are
/// ignored. Goes through the same engine (toggle "Videos in the browser", cooldowns, …).
pub fn suggest_from_browser(kind: &str, url: &str) {
    let url = url.trim();
    if !matchers::is_http_url(url) || url.chars().count() > matchers::MAX_CLIP_CHARS {
        return;
    }
    match kind {
        "video" => suggest(video_hint(kinds::BROWSER_VIDEO, url, tr("This page has a video"))),
        "file" => {
            let name = matchers::file_name_of(url);
            suggest(file_link_hint(kinds::BROWSER_FILE, url, &name));
        }
        _ => {}
    }
}

// ---- module ---------------------------------------------------------------------------------------

/// Shell-thread modules of this crate.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(HintsModule::default())]
}

#[derive(Default)]
struct HintsModule {
    listeners: Vec<ListenerId>,
    disk_t: TimerId,
    disk_first: TimerId,
    flush_t: TimerId,
}

impl HintsModule {
    fn sync_triggers(&mut self, folder_changed: bool) {
        let on = enabled();
        let want_clip = on && (settings::get_bool(keys::LINKS, true) || settings::get_bool(keys::VIDEOS, true));
        if want_clip && !clip::running() {
            clip::start();
        } else if !want_clip && clip::running() {
            clip::stop();
        }
        let want_watch = on && (settings::get_bool(keys::ARCHIVES, true) || settings::get_bool(keys::BIG_VIDEOS, true));
        if folder_changed || !want_watch {
            watch::stop();
        }
        if want_watch && !watch::running() {
            watch::start();
        }
        let want_disk = on && settings::get_bool(keys::DISK, true);
        if want_disk && self.disk_t == TimerId::default() {
            self.disk_first = runtime::after(3 * 60 * 1000, check_disk);
            self.disk_t = runtime::every(60 * 60 * 1000, check_disk);
        } else if !want_disk {
            runtime::cancel(std::mem::take(&mut self.disk_t));
            runtime::cancel(std::mem::take(&mut self.disk_first));
        }
    }
}

impl Module for HintsModule {
    fn id(&self) -> &'static str {
        "hints"
    }
    fn order(&self) -> i32 {
        130
    }
    fn start(&mut self) {
        services::set_suggest(suggest);
        if self.listeners.is_empty() {
            let l = &mut self.listeners;
            l.push(runtime::on("kinora.recording", |p| {
                let w = p.split_whitespace().next().unwrap_or("");
                match w {
                    "countdown" | "start" | "pause" => RECORDING.store(true, Ordering::SeqCst),
                    "stop" | "cancel" | "failed" => {
                        RECORDING.store(false, Ordering::SeqCst);
                        runtime::after(4000, flush_waiting);
                    }
                    _ => {}
                }
            }));
            for ev in ["game.stop", "shell.show"] {
                l.push(runtime::on(ev, |_| {
                    runtime::after(5000, flush_waiting);
                }));
            }
            l.push(runtime::on(BROWSER_EVENT, |p| {
                let (k, u) = p.trim().split_once(' ').unwrap_or((p.trim(), ""));
                suggest_from_browser(k, u);
            }));
        }
        self.flush_t = runtime::every(30_000, flush_waiting);
        self.sync_triggers(false);
    }
    fn stop(&mut self) {
        services::clear_suggest();
        clip::stop();
        watch::stop();
        for t in [&mut self.disk_t, &mut self.disk_first, &mut self.flush_t] {
            runtime::cancel(std::mem::take(t));
        }
        for id in self.listeners.drain(..) {
            runtime::off(id);
        }
    }
    fn on_setting(&mut self, key: &str) {
        if key == settings::ALL || key.starts_with(keys::MASTER) {
            self.sync_triggers(false);
        } else if key == "downloads.folder" {
            self.sync_triggers(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes(h: &Hint) -> Vec<String> {
        h.actions
            .iter()
            .map(|(_, a)| match a {
                HintAction::Tool(r) => r.clone(),
                HintAction::Run(_) => "<run>".into(),
            })
            .collect()
    }

    #[test]
    fn download_buttons_start_silently() {
        let h = file_link_hint(kinds::LINK_FILE, "https://x.org/a.zip", "a.zip");
        assert_eq!(routes(&h), vec!["download-bg:https://x.org/a.zip".to_owned()]);
        let h = video_hint(kinds::LINK_VIDEO, "https://youtu.be/x", "Video link copied".into());
        assert_eq!(routes(&h), vec!["listen:https://youtu.be/x".to_owned(), "download-video-bg:https://youtu.be/x".to_owned()]);
        // never the hub routes, which open the Kinora window
        for r in routes(&h) {
            assert!(!r.starts_with("download:") && !r.starts_with("download-video:"));
        }
    }
}
