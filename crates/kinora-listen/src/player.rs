//! The player: one engine thread owns the audio output, the ffmpeg decoder and the state; the
//! thread-safe [`Player`] handle sends it commands. yt-dlp, the playlist listing and the
//! thumbnail run on short-lived worker threads and answer through the same command channel
//! (stale answers are dropped by a generation number).
//!
//! * **Decoding**: ffmpeg reads the stream address itself (`-reconnect …`), drops the video and
//!   writes 48 kHz stereo `f32le` PCM to a pipe; a reader thread turns it into chunks, the engine
//!   resamples them to the device ([`kinora_quran::audio::Resampler`]) and keeps about half a
//!   second queued in the output.
//! * **Position** = where the current ffmpeg run started + frames the device played since then
//!   × speed. **Seeking** (and ±10 s, chapters, a new speed) restarts ffmpeg with `-ss`.
//! * **Pause** pauses the device (ffmpeg simply blocks on the full pipe); after 45 s paused the
//!   process and the device are released and resume restarts at the position.
//! * **Expiry**: before (re)starting ffmpeg an address that expires within two minutes is
//!   resolved again; when ffmpeg stops with "403 Forbidden" while playing the page is resolved
//!   again and playback continues from the current position.

use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender, TryRecvError};
use kinora_quran::audio::Resampler;
use parking_lot::Mutex;
use serde::Serialize;

use crate::output::{self, Output};
use crate::proc;
use crate::resolve::{self, Chapter, Entry, Failure, Resolved};
use crate::store::{self, Saved};

/// Paused this long: release ffmpeg and the audio device.
const IDLE_RELEASE: Duration = Duration::from_secs(45);
/// Save the position this often while playing.
const SAVE_EVERY: Duration = Duration::from_secs(15);
/// Restarts after a network error before giving up.
const MAX_RETRIES: u32 = 3;
/// Re-resolves after an expired address before giving up.
const MAX_REFRESHES: u32 = 3;
/// Event with the [`Snapshot`] as JSON (chapters left out).
pub const EVENT: &str = "listen.state";

/// Playback state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Nothing loaded (a saved item may be resumable).
    #[default]
    Idle,
    /// yt-dlp is reading the page.
    Resolving,
    /// Playing (see `buffering`).
    Playing,
    /// Paused.
    Paused,
    /// Played to the end.
    Ended,
    /// Failed (see `error` / `missing`).
    Error,
}

/// What the notch (and anyone else) sees.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Snapshot {
    /// State.
    pub state: State,
    /// Waiting for data while playing.
    pub buffering: bool,
    /// Page address.
    pub page_url: String,
    /// Title.
    pub title: String,
    /// Channel.
    pub channel: String,
    /// Thumbnail address.
    pub thumbnail: Option<String>,
    /// Length (s, 0 = unknown).
    pub duration: f64,
    /// Position (s) as of [`Snapshot::at`].
    pub position: f64,
    /// `kinora_shell_core::util::now()` when `position` was taken.
    pub at: f64,
    /// Speed (0.75–2).
    pub speed: f32,
    /// Volume (0–1).
    pub volume: f32,
    /// A live stream (no seeking).
    pub live: bool,
    /// Audio bitrate (kbps, 0 = unknown).
    pub abr: f64,
    /// About this many MB per minute (0 = unknown).
    pub mb_per_min: f64,
    /// The stream has no video.
    pub audio_only: bool,
    /// Chapters.
    #[serde(skip_serializing)]
    pub chapters: Vec<Chapter>,
    /// Current chapter.
    pub chapter: Option<usize>,
    /// The page belongs to a playlist that can be queued ("Play the playlist").
    pub playlist: bool,
    /// The playlist is being listed.
    pub playlist_loading: bool,
    /// Playlist title (when queued).
    pub playlist_title: String,
    /// Queued playlist length (0 = no queue).
    pub queue_len: usize,
    /// Index of the current item in the queue.
    pub queue_pos: Option<usize>,
    /// Message for the user (English; translate with `tr`), empty when fine.
    pub error: String,
    /// A missing tool: `"yt-dlp"`, `"ffmpeg"` or `""`.
    pub missing: String,
    /// The last item can be resumed ("Continue"): its title …
    pub resume_title: String,
    /// … and where it would start (s).
    pub resume_at: f64,
    /// Bumped whenever [`Player::thumbnail`] changes.
    pub thumb_ver: u64,
}

impl Snapshot {
    /// Something to show (an item is loaded / loading / failed).
    pub fn live(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// Position now (runs the clock on while playing).
    pub fn position_now(&self, now: f64) -> f64 {
        let mut p = self.position;
        if self.state == State::Playing && !self.buffering {
            p += (now - self.at).max(0.0) * self.speed as f64;
        }
        if self.duration > 0.0 {
            p = p.min(self.duration);
        }
        p.max(0.0)
    }
}

/// Commands to the engine.
pub(crate) enum Cmd {
    Play { url: String, start: Option<f64> },
    Toggle,
    Pause,
    Resume,
    Close,
    Seek(f64),
    Skip(f64),
    Speed(f32),
    Volume(f32),
    Chapter(usize),
    Next,
    Prev,
    QueuePlaylist,
    ResumeLast,
    Retry,
    Shutdown(Sender<()>),
    // Worker answers.
    Resolved { gen: u64, res: Result<Resolved, Failure>, start: f64, refresh: bool },
    Playlist { gen: u64, res: Result<(String, Vec<Entry>), Failure> },
    Thumb { gen: u64, bytes: Vec<u8> },
}

/// Thread-safe handle (see [`crate::player()`]).
pub struct Player {
    tx: Sender<Cmd>,
    snap: Arc<Mutex<Snapshot>>,
    thumb: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
    level: Arc<AtomicU32>,
}

impl Player {
    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
    /// Play a page (`start`: seconds; `None` = from where it was left when it is the saved
    /// item, else from the start).
    pub fn play_url(&self, url: &str, start: Option<f64>) {
        self.send(Cmd::Play { url: url.trim().to_owned(), start });
    }
    /// Play ↔ pause (idle: continue the saved item; ended: from the start).
    pub fn toggle(&self) {
        self.send(Cmd::Toggle);
    }
    /// Pause.
    pub fn pause(&self) {
        self.send(Cmd::Pause);
    }
    /// Resume.
    pub fn resume(&self) {
        self.send(Cmd::Resume);
    }
    /// Stop and hide (the item and position stay saved for "Continue").
    pub fn close(&self) {
        self.send(Cmd::Close);
    }
    /// Jump to `secs`.
    pub fn seek(&self, secs: f64) {
        self.send(Cmd::Seek(secs));
    }
    /// Jump by `delta` seconds (±10).
    pub fn skip(&self, delta: f64) {
        self.send(Cmd::Skip(delta));
    }
    /// Speed (0.75–2).
    pub fn set_speed(&self, s: f32) {
        self.send(Cmd::Speed(s));
    }
    /// Volume (0–1).
    pub fn set_volume(&self, v: f32) {
        output::set_volume(v);
        self.snap.lock().volume = v.clamp(0.0, 1.0);
        self.send(Cmd::Volume(v));
    }
    /// Jump to chapter `i`.
    pub fn chapter(&self, i: usize) {
        self.send(Cmd::Chapter(i));
    }
    /// Next chapter / playlist item.
    pub fn next(&self) {
        self.send(Cmd::Next);
    }
    /// Previous chapter / playlist item (or the start).
    pub fn prev(&self) {
        self.send(Cmd::Prev);
    }
    /// Queue the page's playlist ("Play the playlist", opt-in).
    pub fn queue_playlist(&self) {
        self.send(Cmd::QueuePlaylist);
    }
    /// Continue the saved item.
    pub fn resume_last(&self) {
        self.send(Cmd::ResumeLast);
    }
    /// Try the last address again (after installing yt-dlp / ffmpeg, a network error…).
    pub fn retry(&self) {
        self.send(Cmd::Retry);
    }
    /// Save and stop everything (app exit).
    /// Waits (at most `wait`) until the position is saved and ffmpeg is stopped.
    pub fn shutdown(&self, wait: Duration) {
        let (tx, rx) = bounded(1);
        self.send(Cmd::Shutdown(tx));
        let _ = rx.recv_timeout(wait);
    }
    /// Current state.
    pub fn snapshot(&self) -> Snapshot {
        self.snap.lock().clone()
    }
    /// Thumbnail image bytes (JPEG / PNG / WebP) of the current item.
    pub fn thumbnail(&self) -> Option<Arc<Vec<u8>>> {
        self.thumb.lock().clone()
    }
    /// Output peak level (0–1) for a level meter.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }
    /// Run one text command (`"listen.cmd"` payloads, see the crate docs). False if unknown.
    pub fn command(&self, cmd: &str) -> bool {
        let cmd = cmd.trim();
        let (verb, arg) = cmd.split_once(':').unwrap_or((cmd, ""));
        let n = arg.trim().parse::<f64>().ok().filter(|x| x.is_finite());
        match (verb, n) {
            ("play", _) if arg.trim().starts_with("http") => self.play_url(arg, None),
            ("toggle", _) => self.toggle(),
            ("pause", _) => self.pause(),
            ("resume" | "play", _) => self.resume(),
            ("close" | "stop", _) => self.close(),
            ("seek", Some(t)) => self.seek(t),
            ("skip", Some(d)) => self.skip(d),
            ("speed", Some(s)) => self.set_speed(s as f32),
            ("volume", Some(v)) => self.set_volume(v as f32),
            ("chapter", Some(i)) if i >= 0.0 => self.chapter(i as usize),
            ("next", _) => self.next(),
            ("prev", _) => self.prev(),
            ("playlist", _) => self.queue_playlist(),
            ("continue", _) => self.resume_last(),
            ("retry", _) => self.retry(),
            _ => return false,
        }
        true
    }
}

static P: OnceLock<Player> = OnceLock::new();

/// The player when something already used it (exit: nothing to start).
pub fn started() -> Option<&'static Player> {
    P.get()
}

/// The app's player (the engine thread starts on first use).
pub fn player() -> &'static Player {
    P.get_or_init(|| {
        let (tx, rx) = unbounded();
        let snap = Arc::new(Mutex::new(Snapshot::default()));
        let thumb = Arc::new(Mutex::new(None));
        let level = Arc::new(AtomicU32::new(0));
        let saved = store::load_from(&store::path()).unwrap_or_default();
        output::set_volume(saved.volume);
        let (tx2, snap2, thumb2, level2) = (tx.clone(), snap.clone(), thumb.clone(), level.clone());
        // The engine owns the cpal stream (not `Send`): build it on its own thread.
        let spawned = std::thread::Builder::new().name("kinora-listen".into()).spawn(move || {
            let engine = Engine::new(tx2, rx, snap2, thumb2, level2, saved);
            engine.publish_now();
            engine.run();
        });
        if let Err(e) = spawned {
            log::error!("listen: engine thread: {e}");
        }
        Player { tx, snap, thumb, level }
    })
}

// ---- the decoder process ----------------------------------------------------------------------

enum Chunk {
    Data(Vec<f32>),
    End,
}

/// One ffmpeg run.
struct Decode {
    child: Child,
    rx: Receiver<Chunk>,
    stderr: Arc<Mutex<String>>,
    ended: bool,
}

impl Decode {
    fn start(ffmpeg: &Path, s: &resolve::Stream, at: f64, speed: f32) -> Result<Decode, String> {
        let mut child = proc::hidden(ffmpeg)
            .args(proc::ffmpeg_args(&s.url, &s.headers, at, speed))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Could not start ffmpeg — {e}"))?;
        proc::adopt(&child);
        let mut out = child.stdout.take().ok_or("ffmpeg: no output")?;
        let err = child.stderr.take();
        // ~2 s of 48 kHz stereo ahead of the device queue.
        let (tx, rx) = bounded::<Chunk>(24);
        let _ = std::thread::Builder::new().name("kinora-listen-pcm".into()).spawn(move || {
            let mut buf = vec![0u8; 32 * 1024];
            let mut carry: Vec<u8> = Vec::with_capacity(buf.len() + 8);
            loop {
                match out.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        carry.extend_from_slice(&buf[..n]);
                        let whole = carry.len() / 8 * 8; // whole stereo f32 frames
                        if whole == 0 {
                            continue;
                        }
                        let v: Vec<f32> = carry[..whole].chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
                        carry.drain(..whole);
                        if tx.send(Chunk::Data(v)).is_err() {
                            return; // the engine dropped this run
                        }
                    }
                }
            }
            let _ = tx.send(Chunk::End);
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        if let Some(e) = err {
            let sink = stderr.clone();
            let _ = std::thread::Builder::new().name("kinora-listen-err".into()).spawn(move || {
                for line in BufReader::new(e).lines().map_while(Result::ok) {
                    let mut s = sink.lock();
                    s.push_str(line.trim());
                    s.push('\n');
                    if s.len() > 8192 {
                        let cut = s.len() - 4096;
                        let cut = (cut..s.len()).find(|i| s.is_char_boundary(*i)).unwrap_or(0);
                        s.drain(..cut);
                    }
                }
            });
        }
        Ok(Decode { child, rx, stderr, ended: false })
    }

    fn errors(&self) -> String {
        self.stderr.lock().clone()
    }
}

impl Drop for Decode {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// ---- the engine ---------------------------------------------------------------------------

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The last non-empty line of an error output.
fn last_line(s: &str) -> String {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).last().unwrap_or("").to_owned()
}

struct Engine {
    tx: Sender<Cmd>,
    rx: Receiver<Cmd>,
    shared: Arc<Mutex<Snapshot>>,
    thumb: Arc<Mutex<Option<Arc<Vec<u8>>>>>,
    thumb_ver: u64,
    level: Arc<AtomicU32>,
    saved: Saved,
    /// Address being played / resolved (for Retry).
    url: String,
    item: Option<Resolved>,
    gen: u64,
    state: State,
    buffering: bool,
    error: String,
    missing: String,
    out: Option<Output>,
    resampler: Option<Resampler>,
    tmp: Vec<f32>,
    dec: Option<Decode>,
    /// Media position where the current ffmpeg run started.
    seg_start: f64,
    /// `out.played()` when it started.
    seg_base: u64,
    /// Position while no ffmpeg runs.
    hold: f64,
    got_data: bool,
    paused_since: Option<Instant>,
    retry_at: Option<Instant>,
    retries: u32,
    refreshes: u32,
    speed: f32,
    playlist_loading: bool,
    last_save: Instant,
    last_pub: Instant,
    last_key: String,
    /// The Quran played when we started (so it is paused once, not fought with).
    quran_paused: bool,
}

impl Engine {
    fn new(tx: Sender<Cmd>, rx: Receiver<Cmd>, shared: Arc<Mutex<Snapshot>>, thumb: Arc<Mutex<Option<Arc<Vec<u8>>>>>, level: Arc<AtomicU32>, saved: Saved) -> Engine {
        let speed = saved.speed;
        Engine {
            tx,
            rx,
            shared,
            thumb,
            thumb_ver: 0,
            level,
            saved,
            url: String::new(),
            item: None,
            gen: 0,
            state: State::Idle,
            buffering: false,
            error: String::new(),
            missing: String::new(),
            out: None,
            resampler: None,
            tmp: Vec::new(),
            dec: None,
            seg_start: 0.0,
            seg_base: 0,
            hold: 0.0,
            got_data: false,
            paused_since: None,
            retry_at: None,
            retries: 0,
            refreshes: 0,
            speed,
            playlist_loading: false,
            last_save: Instant::now(),
            last_pub: Instant::now(),
            last_key: String::new(),
            quran_paused: false,
        }
    }

    fn run(mut self) {
        loop {
            let wait = match self.state {
                State::Playing if self.dec.is_some() => Duration::from_millis(15),
                State::Playing | State::Resolving | State::Paused => Duration::from_millis(200),
                _ => Duration::from_secs(1),
            };
            match self.rx.recv_timeout(wait) {
                Ok(c) => {
                    if !self.handle(c) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            let mut stop = false;
            while let Ok(c) = self.rx.try_recv() {
                if !self.handle(c) {
                    stop = true;
                    break;
                }
            }
            if stop {
                break;
            }
            self.pump();
            self.housekeeping();
            self.publish(false);
        }
        self.save();
        self.dec = None;
        self.out = None;
    }

    // ---- commands ----

    fn handle(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Play { url, start } => {
                let start = start.or_else(|| (self.saved.page_url == url && self.saved.has_item()).then(|| self.saved.resume_position()));
                let keep_queue = self.saved.queue.iter().any(|e| e.url == url);
                self.begin(url, start.unwrap_or(0.0), keep_queue);
            }
            Cmd::Toggle => match self.state {
                State::Playing => self.pause(),
                State::Paused => self.resume(),
                State::Ended => self.seek(0.0),
                State::Idle => self.resume_last(),
                State::Error => self.retry(),
                State::Resolving => {}
            },
            Cmd::Pause => self.pause(),
            Cmd::Resume => match self.state {
                State::Paused => self.resume(),
                State::Ended => self.seek(0.0),
                State::Idle => self.resume_last(),
                _ => {}
            },
            Cmd::Close => self.close(),
            Cmd::Seek(t) => self.seek(t),
            Cmd::Skip(d) => {
                let p = self.position();
                self.seek(p + d);
            }
            Cmd::Speed(s) => self.set_speed(s),
            Cmd::Volume(v) => {
                self.saved.volume = v.clamp(0.0, 1.0);
                self.last_key.clear();
            }
            Cmd::Chapter(i) => {
                if let Some(c) = self.item.as_ref().and_then(|it| it.meta.chapters.get(i)) {
                    let t = c.start;
                    self.seek(t);
                }
            }
            Cmd::Next => self.next(),
            Cmd::Prev => self.prev(),
            Cmd::QueuePlaylist => self.queue_playlist(),
            Cmd::ResumeLast => self.resume_last(),
            Cmd::Retry => self.retry(),
            Cmd::Shutdown(ack) => {
                self.save();
                self.dec = None;
                self.out = None;
                self.state = State::Idle;
                crate::smtc::update(&Snapshot::default());
                let _ = ack.send(());
                return false;
            }
            Cmd::Resolved { gen, res, start, refresh } => {
                if gen == self.gen {
                    self.on_resolved(res, start, refresh);
                }
            }
            Cmd::Playlist { gen, res } => {
                if gen == self.gen {
                    self.on_playlist(res);
                }
            }
            Cmd::Thumb { gen, bytes } => {
                if gen == self.gen && !bytes.is_empty() {
                    *self.thumb.lock() = Some(Arc::new(bytes));
                    self.thumb_ver += 1;
                }
            }
        }
        self.publish(true);
        true
    }

    /// Load a page and play it from `start`.
    fn begin(&mut self, url: String, start: f64, keep_queue: bool) {
        self.dec = None;
        if let Some(o) = &self.out {
            o.clear();
        }
        self.gen += 1;
        self.item = None;
        *self.thumb.lock() = None;
        self.thumb_ver += 1;
        self.error.clear();
        self.missing.clear();
        self.retries = 0;
        self.refreshes = 0;
        self.retry_at = None;
        self.playlist_loading = false;
        self.hold = start.max(0.0);
        if !keep_queue {
            self.saved.queue.clear();
            self.saved.queue_pos = None;
            self.saved.playlist_title.clear();
        } else {
            self.saved.queue_pos = self.saved.queue.iter().position(|e| e.url == url);
        }
        self.url = url.clone();
        if kinora_downloads::video::ffmpeg_path().is_none() {
            return self.fail_missing("ffmpeg");
        }
        if resolve::ytdlp().is_none() {
            return self.fail_missing("yt-dlp");
        }
        self.state = State::Resolving;
        self.pause_quran();
        self.spawn_resolve(url, self.hold, false);
    }

    fn spawn_resolve(&self, url: String, start: f64, refresh: bool) {
        let (tx, gen) = (self.tx.clone(), self.gen);
        let _ = std::thread::Builder::new().name("kinora-listen-resolve".into()).spawn(move || {
            let res = resolve::resolve(&url);
            let _ = tx.send(Cmd::Resolved { gen, res, start, refresh });
        });
    }

    fn fail_missing(&mut self, tool: &str) {
        self.dec = None;
        self.state = State::Error;
        self.missing = tool.to_owned();
        self.error = if tool == "ffmpeg" { "ffmpeg is needed to play the audio.".into() } else { "yt-dlp is needed to read video pages.".into() };
    }

    fn fail(&mut self, msg: String) {
        self.hold = self.position();
        self.dec = None;
        self.out = None;
        self.state = State::Error;
        self.error = msg;
        self.save();
    }

    fn on_resolved(&mut self, res: Result<Resolved, Failure>, start: f64, refresh: bool) {
        match res {
            Ok(r) => {
                let fresh = !refresh || self.item.is_none();
                if fresh {
                    if let Some(t) = r.meta.thumbnail.clone() {
                        self.spawn_thumb(t);
                    }
                    let m = &r.meta;
                    let same = self.saved.page_url == m.page_url || self.saved.page_url == self.url;
                    self.saved.page_url = m.page_url.clone();
                    self.saved.title = m.title.clone();
                    self.saved.channel = m.channel.clone();
                    self.saved.thumbnail = m.thumbnail.clone();
                    self.saved.duration = m.duration;
                    self.saved.chapters = m.chapters.clone();
                    if !same {
                        self.saved.position = 0.0;
                    }
                    self.saved.finished = false;
                    if let Some(q) = self.saved.queue_pos.and_then(|i| self.saved.queue.get_mut(i)) {
                        if q.title.is_empty() {
                            q.title = m.title.clone();
                        }
                    }
                }
                self.item = Some(r);
                let at = if let Some(d) = self.item.as_ref().and_then(|i| i.meta.duration) { start.min((d - 1.0).max(0.0)) } else { start };
                self.hold = at;
                if refresh && self.state == State::Paused {
                    return; // resume restarts with the new address
                }
                self.start_decode(at);
            }
            Err(Failure::NoYtDlp) => self.fail_missing("yt-dlp"),
            Err(Failure::Error(m)) => self.fail(m),
        }
    }

    fn spawn_thumb(&self, url: String) {
        let (tx, gen) = (self.tx.clone(), self.gen);
        let _ = std::thread::Builder::new().name("kinora-listen-thumb".into()).spawn(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_connect(Some(Duration::from_secs(10)))
                .timeout_global(Some(Duration::from_secs(20)))
                .user_agent(concat!("Kinora/", env!("CARGO_PKG_VERSION")))
                .build()
                .into();
            let bytes = agent.get(&url).call().ok().and_then(|mut r| r.body_mut().with_config().limit(4 * 1024 * 1024).read_to_vec().ok()).unwrap_or_default();
            let _ = tx.send(Cmd::Thumb { gen, bytes });
        });
    }

    /// (Re)start ffmpeg at `at` and play.
    fn start_decode(&mut self, at: f64) {
        self.dec = None;
        self.retry_at = None;
        let Some(stream) = self.item.as_ref().map(|i| i.stream.clone()) else { return };
        if resolve::needs_refresh(stream.expires, unix_now()) && self.refreshes < MAX_REFRESHES {
            self.refreshes += 1;
            return self.refresh(at);
        }
        let Some(ff) = kinora_downloads::video::ffmpeg_path() else { return self.fail_missing("ffmpeg") };
        if self.out.as_ref().is_some_and(Output::broken) {
            self.out = None;
        }
        if self.out.is_none() {
            match Output::open() {
                Ok(o) => {
                    self.resampler = Some(Resampler::new(proc::RATE, proc::CHANNELS, o.rate, o.channels));
                    self.out = Some(o);
                }
                Err(e) => return self.fail(format!("No audio output — {e}")),
            }
        }
        let out = self.out.as_ref().expect("opened above");
        out.clear();
        out.set_paused(false);
        self.resampler = Some(Resampler::new(proc::RATE, proc::CHANNELS, out.rate, out.channels));
        self.seg_start = at;
        self.seg_base = out.played();
        self.hold = at;
        match Decode::start(&ff, &stream, at, self.speed) {
            Ok(d) => self.dec = Some(d),
            Err(e) => return self.fail(e),
        }
        self.got_data = false;
        self.buffering = true;
        self.paused_since = None;
        self.state = State::Playing;
        self.error.clear();
        self.pause_quran();
    }

    /// Resolve the page again (expired address) and continue at `at`.
    fn refresh(&mut self, at: f64) {
        self.dec = None;
        self.hold = at;
        self.buffering = true;
        if self.state != State::Paused {
            self.state = State::Playing;
        }
        let url = self.item.as_ref().map(|i| i.meta.page_url.clone()).unwrap_or_else(|| self.url.clone());
        log::info!("listen: stream address expired, resolving {url} again");
        self.spawn_resolve(url, at, true);
    }

    fn pause_quran(&mut self) {
        if crate::quran_playing() {
            kinora_shell_core::runtime::emit("quran.cmd", "pause");
            self.quran_paused = true;
        }
    }

    fn pause(&mut self) {
        if self.state != State::Playing {
            return;
        }
        self.hold = self.position();
        match &self.out {
            Some(o) if self.dec.is_some() => o.set_paused(true),
            _ => self.dec = None,
        }
        self.state = State::Paused;
        self.buffering = false;
        self.paused_since = Some(Instant::now());
        self.retry_at = None;
        self.save();
    }

    fn resume(&mut self) {
        if self.state != State::Paused {
            return;
        }
        match (&self.out, &self.dec) {
            (Some(o), Some(_)) if !o.broken() => {
                o.set_paused(false);
                self.state = State::Playing;
                self.paused_since = None;
                self.pause_quran();
            }
            _ => {
                let at = self.hold;
                self.start_decode(at);
            }
        }
    }

    fn close(&mut self) {
        if self.item.is_some() && matches!(self.state, State::Playing | State::Paused) {
            self.saved.position = self.position();
        }
        self.gen += 1; // drop answers still on their way
        self.dec = None;
        self.out = None;
        self.item = None;
        self.state = State::Idle;
        self.buffering = false;
        self.error.clear();
        self.missing.clear();
        self.playlist_loading = false;
        self.retry_at = None;
        *self.thumb.lock() = None;
        self.thumb_ver += 1;
        self.save();
    }

    fn seek(&mut self, t: f64) {
        let Some(item) = &self.item else { return };
        if item.meta.live {
            return;
        }
        let dur = item.meta.duration.unwrap_or(f64::MAX);
        let t = t.clamp(0.0, (dur - 0.5).max(0.0));
        self.hold = t;
        self.refreshes = 0;
        self.retries = 0;
        match self.state {
            State::Playing | State::Ended | State::Error => self.start_decode(t),
            State::Paused => {
                // Stay paused: the next resume starts here.
                self.dec = None;
                if let Some(o) = &self.out {
                    o.clear();
                }
                self.saved.position = t;
            }
            _ => {}
        }
    }

    fn set_speed(&mut self, s: f32) {
        let s = crate::clamp_speed(s);
        if (s - self.speed).abs() < 0.001 {
            return;
        }
        let p = self.position();
        self.speed = s;
        self.saved.speed = s;
        self.hold = p;
        match self.state {
            State::Playing => self.start_decode(p),
            State::Paused => {
                self.dec = None;
                if let Some(o) = &self.out {
                    o.clear();
                }
            }
            _ => {}
        }
        self.save();
    }

    fn chapters(&self) -> &[Chapter] {
        self.item.as_ref().map(|i| i.meta.chapters.as_slice()).unwrap_or(&[])
    }

    fn next(&mut self) {
        let pos = self.position();
        if let Some(i) = resolve::chapter_at(self.chapters(), pos).map(|i| i + 1).or_else(|| (!self.chapters().is_empty()).then_some(0)) {
            if let Some(c) = self.chapters().get(i) {
                let t = c.start;
                return self.seek(t);
            }
        }
        if let Some(e) = self.queue_next() {
            return self.begin(e.url, 0.0, true);
        }
        self.seek(pos + 10.0);
    }

    fn prev(&mut self) {
        let pos = self.position();
        let chs = self.chapters();
        if let Some(i) = resolve::chapter_at(chs, pos) {
            let t = if pos - chs[i].start > 3.0 || i == 0 { chs[i].start } else { chs[i - 1].start };
            return self.seek(t);
        }
        if pos < 5.0 {
            if let Some(i) = self.saved.queue_pos.filter(|i| *i > 0) {
                let e = self.saved.queue[i - 1].clone();
                return self.begin(e.url, 0.0, true);
            }
        }
        self.seek(0.0);
    }

    fn queue_next(&self) -> Option<Entry> {
        if self.saved.queue.is_empty() {
            return None;
        }
        let next = self.saved.queue_pos.map(|i| i + 1).unwrap_or(0);
        self.saved.queue.get(next).cloned()
    }

    fn queue_playlist(&mut self) {
        let Some(item) = &self.item else { return };
        if self.playlist_loading || item.meta.playlist.is_none() || !self.saved.queue.is_empty() {
            return;
        }
        self.playlist_loading = true;
        let (tx, gen) = (self.tx.clone(), self.gen);
        // The address the user gave keeps `list=`; the canonical one may not.
        let url = if resolve::has_list_param(&self.url) { self.url.clone() } else { item.meta.page_url.clone() };
        let _ = std::thread::Builder::new().name("kinora-listen-list".into()).spawn(move || {
            let res = resolve::playlist(&url);
            let _ = tx.send(Cmd::Playlist { gen, res });
        });
    }

    fn on_playlist(&mut self, res: Result<(String, Vec<Entry>), Failure>) {
        self.playlist_loading = false;
        match res {
            Ok((title, entries)) => {
                let (id, page) = self.item.as_ref().map(|i| (i.meta.id.clone(), i.meta.page_url.clone())).unwrap_or_default();
                self.saved.queue_pos = resolve::position_in(&entries, &id, &page).or_else(|| resolve::position_in(&entries, "", &self.url));
                self.saved.queue = entries;
                self.saved.playlist_title = title;
                self.save();
            }
            Err(Failure::NoYtDlp) => self.error = "yt-dlp is needed to read video pages.".into(),
            Err(Failure::Error(m)) => self.error = m,
        }
    }

    fn resume_last(&mut self) {
        if !self.saved.has_item() {
            return;
        }
        let (url, at) = (self.saved.page_url.clone(), self.saved.resume_position());
        self.begin(url, at, true);
    }

    fn retry(&mut self) {
        if self.url.is_empty() {
            return self.resume_last();
        }
        if self.item.is_some() && self.missing.is_empty() {
            self.refreshes = 0;
            self.retries = 0;
            let at = self.hold;
            return self.start_decode(at);
        }
        let (url, at) = (self.url.clone(), self.hold);
        self.begin(url, at, true);
    }

    // ---- playing ----

    fn position(&self) -> f64 {
        let p = match (&self.dec, &self.out) {
            (Some(_), Some(o)) if matches!(self.state, State::Playing | State::Paused) => {
                let frames = o.played().saturating_sub(self.seg_base);
                self.seg_start + frames as f64 / o.rate.max(1) as f64 * self.speed as f64
            }
            _ => self.hold,
        };
        match self.item.as_ref().and_then(|i| i.meta.duration) {
            Some(d) => p.min(d),
            None => p,
        }
    }

    /// Move decoded audio into the device queue; notice the end of a run.
    fn pump(&mut self) {
        if self.state != State::Playing {
            return;
        }
        let (Some(out), Some(dec), Some(rs)) = (&self.out, &mut self.dec, &mut self.resampler) else { return };
        let target = (out.rate / 2) as usize;
        while out.queued_frames() < target {
            match dec.rx.try_recv() {
                Ok(Chunk::Data(v)) => {
                    self.got_data = true;
                    self.tmp.clear();
                    rs.process(&v, &mut self.tmp);
                    out.push(&self.tmp);
                }
                Ok(Chunk::End) | Err(TryRecvError::Disconnected) => {
                    dec.ended = true;
                    break;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        self.level.store(out.level().to_bits(), Ordering::Relaxed);
        let queued = out.queued_frames();
        let broken = out.broken();
        let ended = dec.ended;
        self.buffering = !ended && (!self.got_data || queued == 0);
        if self.got_data && queued > target / 2 {
            self.retries = 0;
            self.refreshes = 0;
        }
        if broken {
            log::info!("listen: audio device changed, reopening");
            let at = self.position();
            self.out = None;
            return self.start_decode(at);
        }
        if ended && queued == 0 {
            self.on_run_end();
        }
    }

    /// ffmpeg finished (end of the stream, an error, an expired address).
    fn on_run_end(&mut self) {
        let pos = self.position();
        let errors = self.dec.as_ref().map(Decode::errors).unwrap_or_default();
        self.dec = None;
        self.hold = pos;
        let Some(meta) = self.item.as_ref().map(|i| i.meta.clone()) else { return };
        if resolve::is_expired_error(&errors) {
            if self.refreshes < MAX_REFRESHES {
                self.refreshes += 1;
                return self.refresh(pos);
            }
            return self.fail("The stream address stopped working. Try again.".into());
        }
        let finished = match meta.duration {
            Some(d) => pos >= d - 3.0 || (errors.trim().is_empty() && self.got_data && pos >= d - 15.0),
            None => errors.trim().is_empty() && self.got_data,
        };
        if finished {
            log::info!("listen: finished {}", meta.title);
            if let Some(e) = self.queue_next() {
                return self.begin(e.url, 0.0, true);
            }
            self.state = State::Ended;
            self.hold = meta.duration.unwrap_or(pos);
            self.buffering = false;
            self.out = None;
            self.saved.finished = true;
            self.saved.position = 0.0;
            self.save();
            return;
        }
        let msg = last_line(&errors);
        log::warn!("listen: ffmpeg stopped at {pos:.1}s: {msg}");
        if self.retries < MAX_RETRIES && (self.got_data || resolve::is_network_error(&errors) || errors.trim().is_empty()) {
            self.retries += 1;
            self.buffering = true;
            self.retry_at = Some(Instant::now() + Duration::from_secs(self.retries as u64));
            return;
        }
        self.fail(if msg.is_empty() { "Playback stopped.".into() } else { format!("Playback stopped — {msg}") });
    }

    fn housekeeping(&mut self) {
        if let Some(t) = self.retry_at {
            if Instant::now() >= t && self.state == State::Playing {
                let at = self.hold;
                self.start_decode(at);
            }
        }
        if self.state == State::Paused && self.paused_since.is_some_and(|t| t.elapsed() >= IDLE_RELEASE) && (self.dec.is_some() || self.out.is_some()) {
            self.hold = self.position();
            self.dec = None;
            self.out = None;
        }
        if !matches!(self.state, State::Playing | State::Paused) && self.out.is_some() {
            self.out = None;
        }
        if self.state != State::Playing {
            self.level.store(0, Ordering::Relaxed);
        }
        if self.state == State::Playing && self.got_data && self.last_save.elapsed() >= SAVE_EVERY {
            self.save();
        }
    }

    fn save(&mut self) {
        if self.item.is_some() && matches!(self.state, State::Playing | State::Paused) {
            self.saved.position = self.position();
        }
        self.saved.speed = self.speed;
        self.saved.volume = output::volume();
        self.last_save = Instant::now();
        if let Err(e) = store::save_to(&store::path(), &self.saved) {
            log::warn!("listen: saving listen.json: {e}");
        }
    }

    // ---- snapshot ----

    fn snapshot(&self) -> Snapshot {
        let pos = self.position();
        let mut s = Snapshot {
            state: self.state,
            buffering: self.buffering && self.state == State::Playing,
            page_url: self.url.clone(),
            position: pos,
            at: kinora_shell_core::util::now(),
            speed: self.speed,
            volume: output::volume(),
            error: self.error.clone(),
            missing: self.missing.clone(),
            playlist_loading: self.playlist_loading,
            playlist_title: self.saved.playlist_title.clone(),
            queue_len: self.saved.queue.len(),
            queue_pos: self.saved.queue_pos,
            thumb_ver: self.thumb_ver,
            ..Default::default()
        };
        if let Some(it) = &self.item {
            let m = &it.meta;
            s.page_url = m.page_url.clone();
            s.title = m.title.clone();
            s.channel = m.channel.clone();
            s.thumbnail = m.thumbnail.clone();
            s.duration = m.duration.unwrap_or(0.0);
            s.live = m.live;
            s.abr = it.stream.abr.unwrap_or(0.0);
            s.mb_per_min = resolve::mb_per_minute(it.stream.abr, it.stream.filesize, m.duration).unwrap_or(0.0);
            s.audio_only = it.stream.audio_only;
            s.chapters = m.chapters.clone();
            s.chapter = resolve::chapter_at(&m.chapters, pos);
            s.playlist = m.playlist.is_some();
        } else if self.saved.has_item() && (self.saved.page_url == self.url || self.url.is_empty()) {
            // Resolving / failed / idle: what we know from last time.
            s.title = self.saved.title.clone();
            s.channel = self.saved.channel.clone();
            s.thumbnail = self.saved.thumbnail.clone();
            s.duration = self.saved.duration.unwrap_or(0.0);
            s.chapters = self.saved.chapters.clone();
            if self.state == State::Idle {
                s.position = self.saved.position;
            }
        }
        if s.title.is_empty() && self.state != State::Idle {
            s.title = self.saved.queue_pos.and_then(|i| self.saved.queue.get(i)).map(|e| e.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| self.url.clone());
        }
        if self.state == State::Idle && self.saved.has_item() {
            s.resume_title = self.saved.title.clone();
            s.resume_at = self.saved.resume_position();
        }
        if self.state == State::Ended {
            s.position = s.duration.max(pos);
        }
        s
    }

    fn publish_now(&self) {
        *self.shared.lock() = self.snapshot();
    }

    /// Share the state; emit [`EVENT`] on changes (and once a second while playing).
    fn publish(&mut self, force: bool) {
        let s = self.snapshot();
        let key = format!(
            "{:?}|{}|{}|{}|{}|{}|{}|{:?}|{}|{}|{:?}|{}|{}|{}|{}",
            s.state, s.buffering, s.title, s.channel, s.error, s.missing, s.speed, s.chapter, s.thumb_ver, s.queue_len, s.queue_pos, s.playlist_loading, s.duration, s.resume_title, s.volume
        );
        let changed = key != self.last_key;
        let tick = s.state == State::Playing && self.last_pub.elapsed() >= Duration::from_secs(1);
        if !(changed || tick || (force && s.state != State::Idle)) {
            return;
        }
        self.last_key = key;
        self.last_pub = Instant::now();
        crate::smtc::update(&s);
        let json = serde_json::to_string(&s).unwrap_or_default();
        *self.shared.lock() = s;
        if kinora_shell_core::runtime::is_running() {
            kinora_shell_core::runtime::emit(EVENT, &json);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_clock_and_json() {
        let s = Snapshot { state: State::Playing, position: 10.0, at: 100.0, speed: 1.5, duration: 20.0, ..Default::default() };
        assert_eq!(s.position_now(102.0), 13.0);
        assert_eq!(s.position_now(200.0), 20.0, "clamped to the length");
        let paused = Snapshot { state: State::Paused, ..s.clone() };
        assert_eq!(paused.position_now(150.0), 10.0);
        let buffering = Snapshot { buffering: true, ..s.clone() };
        assert_eq!(buffering.position_now(150.0), 10.0);
        let j = serde_json::to_value(Snapshot { chapters: vec![Chapter::default()], ..s }).unwrap();
        assert_eq!(j["state"], "playing");
        assert!(j.get("chapters").is_none(), "chapters stay out of the event");
        assert!(!Snapshot::default().live());
    }

    #[test]
    fn last_error_line() {
        assert_eq!(last_line("a\n\n  b  \n\n"), "b");
        assert_eq!(last_line(""), "");
    }
}
