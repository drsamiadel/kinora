//! The player: one engine thread (decode → stretch → resample → cpal queue), two background
//! workers (surah loads, ayah MP3 downloads with prefetch of the next 2 ayahs), and a cheap
//! [`Snapshot`] for views. Every call on [`Player`] is non-blocking and thread-safe.
//!
//! Gapless: the next ayah is decoded into the same output queue right after the previous one;
//! a marker at the boundary tells the engine when the next ayah becomes *audible*, which is when
//! the snapshot changes and `"quran.ayah"` is emitted.

use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use parking_lot::RwLock;
use serde::Serialize;

use kinora_shell_core::{runtime, settings};

use crate::audio::{self, Chain, Output};
use crate::cache::{ayah_count, global_number};
use crate::keys;
use crate::library::{self, ARABIC_EDITION};
use crate::models::{Surah, SurahEdition};
use crate::playlist::{has_basmala, Item, Playlist, Step, REPEAT_CHOICES, SPEED_CHOICES};

/// The basmala as shown while it is recited before a surah.
pub const BASMALA_TEXT: &str = "بِسْمِ ٱللَّهِ ٱلرَّحْمَٰنِ ٱلرَّحِيمِ";
/// English basmala shown as its translation.
pub const BASMALA_EN: &str = "In the name of Allah, the Entirely Merciful, the Especially Merciful.";

/// Seconds of audio kept decoded ahead of the speaker.
const AHEAD_S: f64 = 0.35;
/// Ayah downloads between two cache-cap checks.
const CAP_EVERY: u32 = 25;

/// Play state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PlayState {
    /// Nothing playing.
    #[default]
    Stopped,
    /// Fetching the surah before the first ayah plays.
    Loading,
    /// Audible (or buffering the next ayah).
    Playing,
    /// Paused (position kept).
    Paused,
}

/// Sleep timer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sleep {
    /// Off.
    #[default]
    Off,
    /// Pause after this many minutes.
    Minutes(u32),
    /// Stop at the end of the current surah / range.
    EndOfSurah,
}

/// Notch preferences carried in the payload (so the notch needs no settings lookups).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct NotchPrefs {
    /// `quran.notchAyah`.
    pub show: bool,
    /// `quran.notchTranslation`.
    pub translation: bool,
    /// `quran.notchTextSize` (px).
    pub size: f32,
}

/// What the player is doing; also the JSON payload of `"quran.ayah"` / `"quran.state"`.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Snapshot {
    /// `"stopped" | "loading" | "playing" | "paused"`.
    pub state: PlayState,
    /// `state == playing`.
    pub playing: bool,
    /// Playing but waiting for the next ayah to download.
    pub buffering: bool,
    /// Surah (0 = none yet).
    pub surah: u16,
    /// Arabic surah name.
    pub surah_name_ar: String,
    /// Transliterated surah name.
    pub surah_name_en: String,
    /// English meaning of the name.
    pub surah_meaning: String,
    /// Current ayah (1-based; 1 while the basmala plays).
    pub ayah: u16,
    /// Ayahs in the surah.
    pub ayah_count: u16,
    /// The basmala before ayah 1 is playing.
    pub basmala: bool,
    /// Arabic text of the current ayah (Uthmani script).
    pub text_ar: String,
    /// Translation of the current ayah (empty when off).
    pub translation: String,
    /// Reciter id.
    pub reciter: String,
    /// Reciter English name.
    pub reciter_name: String,
    /// Reciter Arabic name.
    pub reciter_name_ar: String,
    /// Range start.
    pub from: u16,
    /// Range end.
    pub to: u16,
    /// Times each ayah plays (0 = forever).
    pub repeat_ayah: u32,
    /// Range loops.
    pub repeat_range: bool,
    /// Playback speed.
    pub speed: f32,
    /// Volume 0..=1.
    pub volume: f32,
    /// `"off" | "end" | "timer"`.
    pub sleep: String,
    /// Seconds left on the sleep timer.
    pub sleep_left: u32,
    /// Seconds into the current ayah (refreshed while playing, not re-emitted).
    pub elapsed: f32,
    /// Length of the current ayah in seconds (0 = unknown).
    pub duration: f32,
    /// 0..=1 through the surah.
    pub progress: f32,
    /// Last error ("" = none).
    pub error: String,
    /// Notch preferences.
    pub notch: NotchPrefs,
}

impl Snapshot {
    /// JSON payload.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".into())
    }
}

// ---- commands ---------------------------------------------------------------------------------

enum Purpose {
    /// Start playing at the playlist's current item.
    Fresh,
    /// The previous surah ended: continue gaplessly.
    Continue,
    /// Reciter / translation changed: reload, keep the position.
    Reload,
}

struct Loaded {
    surah: Surah,
    arabic: Arc<SurahEdition>,
    audio: Arc<SurahEdition>,
    translation: Option<Arc<SurahEdition>>,
    basmala_url: Option<String>,
    reciter: String,
    translation_id: String,
}

enum Cmd {
    PlaySurah { surah: u16, from: u16, to: u16 },
    PlayOne { surah: u16, ayah: u16 },
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Prev,
    Seek(u16),
    Sleep(Sleep),
    Settings,
    Loaded { gen: u64, purpose: Purpose, result: Result<Box<Loaded>, String> },
    AudioReady { reciter: String, global: u32, result: Result<PathBuf, String> },
}

enum Job {
    Load { gen: u64, purpose: Purpose, surah: u16, reciter: String, translation: String },
    Audio { reciter: String, global: u32, url: String },
}

// ---- handle -----------------------------------------------------------------------------------

/// Handle to the player (see [`player`]).
pub struct Player {
    tx: Sender<Cmd>,
    snap: Arc<RwLock<Snapshot>>,
    rev: Arc<AtomicU64>,
}

static STARTED: AtomicBool = AtomicBool::new(false);

/// The process-wide player (the engine thread starts on first use).
pub fn player() -> &'static Player {
    static P: LazyLock<Player> = LazyLock::new(Player::start);
    &P
}

/// Has [`player`] been used yet? (Lets callers avoid starting the engine for nothing.)
pub fn player_started() -> bool {
    STARTED.load(Ordering::Relaxed)
}

impl Player {
    fn start() -> Player {
        STARTED.store(true, Ordering::Relaxed);
        let (tx, rx) = unbounded::<Cmd>();
        let (jtx, jrx) = unbounded::<Job>();
        let snap = Arc::new(RwLock::new(Snapshot::default()));
        let rev = Arc::new(AtomicU64::new(1));
        for i in 0..2 {
            let (jrx, tx) = (jrx.clone(), tx.clone());
            let _ = std::thread::Builder::new().name(format!("kinora-quran-worker{i}")).spawn(move || worker(jrx, tx));
        }
        let (s2, r2) = (snap.clone(), rev.clone());
        let _ = std::thread::Builder::new().name("kinora-quran-engine".into()).spawn(move || {
            let mut e = Engine::new(rx, jtx, s2, r2);
            e.run();
        });
        let p = Player { tx, snap, rev };
        p.apply_settings();
        p
    }

    fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }

    /// Play `surah` from `from_ayah` to its end.
    pub fn play_surah(&self, surah: u16, from_ayah: u16) {
        self.play_range(surah, from_ayah, 0);
    }

    /// Play `surah` from `from` to `to` (`to == 0`: to the end).
    pub fn play_range(&self, surah: u16, from: u16, to: u16) {
        if ayah_count(surah) > 0 {
            self.send(Cmd::PlaySurah { surah, from: from.max(1), to });
        }
    }

    /// Play one ayah and stop (no basmala, repeat or auto-continue): `"play-one:<s>:<a>"`.
    pub fn play_one(&self, surah: u16, ayah: u16) {
        if ayah_count(surah) > 0 {
            self.send(Cmd::PlayOne { surah, ayah: ayah.max(1) });
        }
    }

    /// Resume, or start from the saved position (`quran.last`).
    pub fn play(&self) {
        self.send(Cmd::Play);
    }
    /// Pause.
    pub fn pause(&self) {
        self.send(Cmd::Pause);
    }
    /// Play ↔ pause.
    pub fn toggle(&self) {
        self.send(Cmd::Toggle);
    }
    /// Stop (the position is saved for the next play).
    pub fn stop(&self) {
        self.send(Cmd::Stop);
    }
    /// Next ayah.
    pub fn next(&self) {
        self.send(Cmd::Next);
    }
    /// Previous ayah.
    pub fn prev(&self) {
        self.send(Cmd::Prev);
    }
    /// Jump to an ayah of the current surah.
    pub fn seek_ayah(&self, ayah: u16) {
        self.send(Cmd::Seek(ayah));
    }
    /// Sleep timer.
    pub fn set_sleep(&self, s: Sleep) {
        self.send(Cmd::Sleep(s));
    }
    /// Volume 0..=1 (saved, immediate).
    pub fn set_volume(&self, v: f32) {
        audio::set_volume(v);
        settings::set_num(keys::VOLUME, (v.clamp(0.0, 1.0) * 100.0).round() as f64);
        self.snap.write().volume = v.clamp(0.0, 1.0);
        self.rev.fetch_add(1, Ordering::Relaxed);
    }
    /// Speed index into [`SPEED_CHOICES`] (saved).
    pub fn set_speed_index(&self, i: usize) {
        settings::set_int(keys::SPEED, i.min(SPEED_CHOICES.len() - 1) as i32);
        self.apply_settings();
    }
    /// Repeat index into [`REPEAT_CHOICES`] (saved).
    pub fn set_repeat_index(&self, i: usize) {
        settings::set_int(keys::REPEAT_AYAH, i.min(REPEAT_CHOICES.len() - 1) as i32);
        self.apply_settings();
    }
    /// Loop the range (saved).
    pub fn set_repeat_range(&self, on: bool) {
        settings::set_bool(keys::REPEAT_RANGE, on);
        self.apply_settings();
    }
    /// Re-read every `quran.*` setting (reciter, translation, speed, repeat, …).
    pub fn apply_settings(&self) {
        audio::set_volume(volume_setting());
        self.send(Cmd::Settings);
    }

    /// Text command (the `"quran.cmd"` protocol). Returns false when not understood.
    pub fn command(&self, cmd: &str) -> bool {
        let cmd = cmd.trim();
        let (verb, arg) = cmd.split_once(':').unwrap_or((cmd, ""));
        let nums: Vec<u16> = arg.split(':').filter_map(|s| s.trim().parse().ok()).collect();
        match verb.trim().to_ascii_lowercase().as_str() {
            "play" if nums.is_empty() => self.play(),
            "play" => self.play_surah(nums[0], nums.get(1).copied().unwrap_or(1)),
            "play-one" if nums.len() >= 2 => self.play_one(nums[0], nums[1]),
            "pause" => self.pause(),
            "toggle" => self.toggle(),
            "stop" => self.stop(),
            "next" => self.next(),
            "prev" | "previous" => self.prev(),
            "seek" if !nums.is_empty() => self.seek_ayah(nums[0]),
            "volume" => match arg.trim().parse::<f32>() {
                Ok(v) => self.set_volume(v),
                Err(_) => return false,
            },
            "speed" => match arg.trim().parse::<f32>() {
                Ok(v) => {
                    let i = SPEED_CHOICES
                        .iter()
                        .enumerate()
                        .min_by(|a, b| (a.1 - v).abs().total_cmp(&(b.1 - v).abs()))
                        .map(|(i, _)| i)
                        .unwrap_or(2);
                    self.set_speed_index(i)
                }
                Err(_) => return false,
            },
            "sleep" => match arg.trim() {
                "off" | "" => self.set_sleep(Sleep::Off),
                "end" => self.set_sleep(Sleep::EndOfSurah),
                m => match m.parse::<u32>() {
                    Ok(m) if m > 0 => self.set_sleep(Sleep::Minutes(m)),
                    _ => return false,
                },
            },
            _ => return false,
        }
        true
    }

    /// Current state (cheap clone).
    pub fn snapshot(&self) -> Snapshot {
        self.snap.read().clone()
    }

    /// Bumped on every snapshot change (poll this from views).
    pub fn revision(&self) -> u64 {
        self.rev.load(Ordering::Relaxed)
    }
}

fn volume_setting() -> f32 {
    (settings::get_num(keys::VOLUME, 80.0) / 100.0).clamp(0.0, 1.0) as f32
}

fn speed_setting() -> f32 {
    let i = settings::get_int(keys::SPEED, 2).clamp(0, SPEED_CHOICES.len() as i32 - 1) as usize;
    SPEED_CHOICES[i]
}

fn repeat_setting() -> u32 {
    let i = settings::get_int(keys::REPEAT_AYAH, 0).clamp(0, REPEAT_CHOICES.len() as i32 - 1) as usize;
    REPEAT_CHOICES[i]
}

/// Parse `quran.last` (`"surah:ayah"`).
pub fn parse_last(s: &str) -> Option<(u16, u16)> {
    let (a, b) = s.trim().split_once(':')?;
    let (s, a) = (a.trim().parse::<u16>().ok()?, b.trim().parse::<u16>().ok()?);
    let n = ayah_count(s);
    (n > 0).then(|| (s, a.clamp(1, n)))
}

// ---- workers ----------------------------------------------------------------------------------

fn worker(rx: Receiver<Job>, tx: Sender<Cmd>) {
    crate::background_thread();
    while let Ok(job) = rx.recv() {
        match job {
            Job::Load { gen, purpose, surah, reciter, translation } => {
                let result = load(surah, &reciter, &translation).map(Box::new);
                let _ = tx.send(Cmd::Loaded { gen, purpose, result });
            }
            Job::Audio { reciter, global, url } => {
                let result = library::cache().audio(&reciter, global, &url);
                let _ = tx.send(Cmd::AudioReady { reciter, global, result });
            }
        }
    }
}

fn load(surah: u16, reciter: &str, translation: &str) -> Result<Loaded, String> {
    let list = library::surahs_blocking()?;
    let info = list.get((surah as usize).wrapping_sub(1)).cloned().ok_or("bad surah")?;
    let mut eds = vec![ARABIC_EDITION, reciter];
    if !translation.is_empty() {
        eds.push(translation);
    }
    let mut t = library::texts_blocking(surah, &eds)?;
    let translation_ed = if translation.is_empty() { None } else { t.pop() };
    let audio = t.pop().ok_or("no audio")?;
    let arabic = t.pop().ok_or("no text")?;
    let basmala_url = if has_basmala(surah) {
        library::texts_blocking(1, &[reciter]).ok().and_then(|t| t[0].audio_url(1).map(str::to_owned))
    } else {
        None
    };
    Ok(Loaded {
        surah: info,
        arabic,
        audio,
        translation: translation_ed,
        basmala_url,
        reciter: reciter.to_owned(),
        translation_id: translation.to_owned(),
    })
}

// ---- engine -----------------------------------------------------------------------------------

struct Engine {
    rx: Receiver<Cmd>,
    jobs: Sender<Job>,
    snap: Arc<RwLock<Snapshot>>,
    rev: Arc<AtomicU64>,

    state: PlayState,
    pl: Option<Playlist>,
    data: Option<Arc<Loaded>>,
    gen: u64,
    reciter: String,
    translation: String,
    speed: f32,
    error: String,

    out: Option<Output>,
    chain: Option<Chain>,
    /// Item being decoded and the output position where it started.
    chain_item: Option<(Item, u64)>,
    /// Item whose MP3 is being downloaded before it can be decoded.
    waiting: Option<Item>,
    /// Frame position → item that becomes audible there (`None` = end of playback).
    markers: VecDeque<(u64, Option<Item>)>,
    pushed: u64,
    audible: Option<Item>,
    audible_start: u64,
    /// Output length (s) of items decoded recently.
    durations: HashMap<Item, f32>,
    downloading: HashSet<u32>,
    retried: HashSet<u32>,
    downloads: u32,

    sleep: Sleep,
    sleep_deadline: Option<Instant>,
    last_emitted: Snapshot,
    buffering: bool,
    buf: Vec<f32>,
}

enum Nav {
    Item(Item),
    Surah(u16),
    End,
}

impl Engine {
    fn new(rx: Receiver<Cmd>, jobs: Sender<Job>, snap: Arc<RwLock<Snapshot>>, rev: Arc<AtomicU64>) -> Engine {
        Engine {
            rx,
            jobs,
            snap,
            rev,
            state: PlayState::Stopped,
            pl: None,
            data: None,
            gen: 0,
            reciter: crate::reciter(),
            translation: crate::translation(),
            speed: speed_setting(),
            error: String::new(),
            out: None,
            chain: None,
            chain_item: None,
            waiting: None,
            markers: VecDeque::new(),
            pushed: 0,
            audible: None,
            audible_start: 0,
            durations: HashMap::new(),
            downloading: HashSet::new(),
            retried: HashSet::new(),
            downloads: 0,
            sleep: Sleep::Off,
            sleep_deadline: None,
            last_emitted: Snapshot::default(),
            buffering: false,
            buf: Vec::new(),
        }
    }

    fn run(&mut self) {
        loop {
            let first = match self.wait_time() {
                Some(t) => match self.rx.recv_timeout(t) {
                    Ok(c) => Some(c),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match self.rx.recv() {
                    Ok(c) => Some(c),
                    Err(_) => return,
                },
            };
            let mut cmds: Vec<Cmd> = first.into_iter().collect();
            cmds.extend(self.rx.try_iter());
            let r = catch_unwind(AssertUnwindSafe(|| {
                for c in cmds {
                    self.handle(c);
                }
                self.tick();
            }));
            if r.is_err() {
                log::error!("quran engine panicked; playback stopped");
                self.out = None;
                self.chain = None;
                self.chain_item = None;
                self.waiting = None;
                self.markers.clear();
                self.state = PlayState::Stopped;
                self.error = "internal error".into();
                self.publish();
            }
        }
    }

    /// How long to wait for a command before the next tick (None = until one arrives).
    fn wait_time(&self) -> Option<Duration> {
        let mut t: Option<Duration> = None;
        if self.state == PlayState::Playing {
            let ms = match &self.out {
                Some(o) => {
                    let ahead = o.queued_frames() as f64 / o.rate.max(1) as f64;
                    ((ahead - AHEAD_S / 2.0) * 1000.0).clamp(5.0, 40.0)
                }
                None => 40.0,
            };
            t = Some(Duration::from_millis(ms as u64));
        }
        if let Some(d) = self.sleep_deadline {
            let left = d.saturating_duration_since(Instant::now()).max(Duration::from_millis(5));
            t = Some(t.map_or(left, |x| x.min(left)));
        }
        t
    }

    // ---- commands -------------------------------------------------------------------------------

    fn handle(&mut self, c: Cmd) {
        match c {
            Cmd::PlaySurah { surah, from, to } => self.play_surah(surah, from, to),
            Cmd::PlayOne { surah, ayah } => {
                let mut pl = Playlist::new(surah, ayah, ayah).with(1, false, false, false);
                pl.stop_at_end = true;
                self.start_playlist(pl);
            }
            Cmd::Play => self.resume(),
            Cmd::Pause => self.pause(),
            Cmd::Toggle => match self.state {
                PlayState::Playing | PlayState::Loading => self.pause(),
                _ => self.resume(),
            },
            Cmd::Stop => self.stop(),
            Cmd::Next => self.navigate(|pl| match pl.next() {
                Step::Play(i) => Nav::Item(i),
                Step::NextSurah(s) => Nav::Surah(s),
                Step::End => Nav::End,
            }),
            Cmd::Prev => self.navigate(|pl| Nav::Item(pl.prev())),
            Cmd::Seek(a) => self.navigate(move |pl| Nav::Item(pl.seek(a))),
            Cmd::Sleep(s) => self.set_sleep(s),
            Cmd::Settings => self.settings(),
            Cmd::Loaded { gen, purpose, result } => self.loaded(gen, purpose, result),
            Cmd::AudioReady { reciter, global, result } => self.audio_ready(reciter, global, result),
        }
        self.publish();
    }

    fn playlist_for(&self, surah: u16, from: u16, to: u16) -> Playlist {
        let mut p = Playlist::new(surah, from, to).with(
            repeat_setting(),
            settings::get_bool(keys::REPEAT_RANGE, false),
            settings::get_bool(keys::AUTO_NEXT, true),
            settings::get_bool(keys::BASMALA, true),
        );
        p.stop_at_end = self.sleep == Sleep::EndOfSurah;
        p
    }

    fn request_load(&mut self, surah: u16, purpose: Purpose) {
        self.gen += 1;
        let _ = self.jobs.send(Job::Load {
            gen: self.gen,
            purpose,
            surah,
            reciter: self.reciter.clone(),
            translation: self.translation.clone(),
        });
    }

    fn data_ok(&self, surah: u16) -> bool {
        self.data
            .as_ref()
            .map(|d| d.surah.number == surah && d.reciter == self.reciter && d.translation_id == self.translation)
            .unwrap_or(false)
    }

    fn play_surah(&mut self, surah: u16, from: u16, to: u16) {
        let pl = self.playlist_for(surah, from, to);
        self.start_playlist(pl);
    }

    fn start_playlist(&mut self, pl: Playlist) {
        let surah = pl.surah;
        self.flush_audio();
        self.error.clear();
        self.retried.clear();
        self.audible = Some(pl.cur);
        self.pl = Some(pl);
        if self.data_ok(surah) {
            self.state = PlayState::Playing;
            self.begin_current();
        } else {
            self.state = PlayState::Loading;
            self.request_load(surah, Purpose::Fresh);
        }
    }

    fn resume(&mut self) {
        match self.state {
            PlayState::Paused => {
                let surah = self.pl.as_ref().map(|p| p.surah).unwrap_or(1);
                if !self.data_ok(surah) {
                    self.state = PlayState::Loading;
                    self.request_load(surah, Purpose::Fresh);
                    return;
                }
                self.state = PlayState::Playing;
                let primed = self.out.is_some() && (self.chain.is_some() || self.waiting.is_some() || !self.markers.is_empty());
                if primed {
                    if let Some(o) = &self.out {
                        o.set_paused(false);
                    }
                } else {
                    if let (Some(a), Some(pl)) = (self.audible, self.pl.as_mut()) {
                        pl.cur = a;
                    }
                    self.begin_current();
                }
            }
            PlayState::Stopped => {
                let (s, a) = match self.audible {
                    Some(i) if self.pl.is_some() => (i.surah, i.ayah),
                    _ => parse_last(&settings::get_str(keys::LAST, "")).unwrap_or((1, 1)),
                };
                self.play_surah(s, a, 0);
            }
            _ => {}
        }
    }

    fn pause(&mut self) {
        match self.state {
            PlayState::Playing => {
                if let Some(o) = &self.out {
                    o.set_paused(true);
                }
                self.state = PlayState::Paused;
            }
            PlayState::Loading => self.state = PlayState::Paused,
            _ => {}
        }
    }

    fn stop(&mut self) {
        self.flush_audio();
        self.out = None;
        self.state = PlayState::Stopped;
        if let Some(i) = self.audible.filter(|i| !i.basmala) {
            settings::set_str(keys::LAST, &format!("{}:{}", i.surah, i.ayah));
        }
        self.sleep = Sleep::Off;
        self.sleep_deadline = None;
    }

    fn navigate(&mut self, f: impl FnOnce(&mut Playlist) -> Nav) {
        let audible = self.audible;
        let Some(pl) = self.pl.as_mut() else { return };
        if let Some(a) = audible.filter(|a| a.surah == pl.surah) {
            pl.cur = a;
        }
        let nav = f(pl);
        self.flush_audio();
        match nav {
            Nav::Item(i) => {
                self.audible = Some(i);
                match self.state {
                    PlayState::Playing => self.begin_current(),
                    PlayState::Stopped => self.state = PlayState::Paused,
                    _ => {}
                }
                self.prefetch();
            }
            Nav::Surah(s) => {
                let pl = self.playlist_for(s, 1, 0);
                self.audible = Some(pl.cur);
                self.pl = Some(pl);
                self.state = if self.state == PlayState::Playing { PlayState::Loading } else { PlayState::Paused };
                self.request_load(s, Purpose::Fresh);
            }
            Nav::End => {}
        }
    }

    fn set_sleep(&mut self, s: Sleep) {
        self.sleep = s;
        self.sleep_deadline = match s {
            Sleep::Minutes(m) => Some(Instant::now() + Duration::from_secs(m as u64 * 60)),
            _ => None,
        };
        if let Some(pl) = self.pl.as_mut() {
            pl.stop_at_end = s == Sleep::EndOfSurah;
        }
    }

    fn settings(&mut self) {
        let (rec, tr) = (crate::reciter(), crate::translation());
        self.speed = speed_setting();
        if let Some(c) = self.chain.as_mut() {
            c.set_speed(self.speed);
        }
        if let Some(pl) = self.pl.as_mut() {
            pl.repeat_ayah = repeat_setting();
            pl.repeat_range = settings::get_bool(keys::REPEAT_RANGE, false);
            pl.auto_next = settings::get_bool(keys::AUTO_NEXT, true);
            pl.basmala = settings::get_bool(keys::BASMALA, true);
        }
        let changed_reciter = rec != self.reciter;
        let changed_tr = tr != self.translation;
        self.reciter = rec;
        self.translation = tr;
        if changed_reciter {
            self.downloading.clear();
            self.retried.clear();
        }
        if !(changed_reciter || changed_tr) {
            return;
        }
        let Some(surah) = self.pl.as_ref().map(|p| p.surah) else { return };
        if changed_reciter {
            // The queued audio is the old voice: restart the audible ayah with the new one.
            if let (Some(a), Some(pl)) = (self.audible, self.pl.as_mut()) {
                pl.cur = a;
            }
            self.flush_audio();
        }
        self.request_load(surah, Purpose::Reload);
    }

    fn loaded(&mut self, gen: u64, purpose: Purpose, result: Result<Box<Loaded>, String>) {
        if gen != self.gen {
            return;
        }
        let d = match result {
            Ok(d) => Arc::new(*d),
            Err(e) => {
                self.error = e;
                match purpose {
                    Purpose::Fresh if self.state == PlayState::Loading => {
                        self.flush_audio();
                        self.out = None;
                        self.state = PlayState::Stopped;
                    }
                    // Let the queued audio finish, then stop.
                    Purpose::Continue => self.markers.push_back((self.pushed, None)),
                    _ => {}
                }
                return;
            }
        };
        self.error.clear();
        self.data = Some(d.clone());
        match purpose {
            Purpose::Fresh => {
                if self.state == PlayState::Loading {
                    self.state = PlayState::Playing;
                    self.begin_current();
                } else {
                    self.prefetch();
                }
            }
            Purpose::Continue => {
                let pl = self.playlist_for(d.surah.number, 1, 0);
                let cur = pl.cur;
                self.pl = Some(pl);
                self.markers.push_back((self.pushed, Some(cur)));
                self.start_item(cur);
            }
            Purpose::Reload => {
                if self.state == PlayState::Playing && self.chain.is_none() && self.waiting.is_none() && self.markers.is_empty() {
                    self.begin_current();
                } else {
                    self.prefetch();
                }
            }
        }
    }

    fn audio_ready(&mut self, reciter: String, global: u32, result: Result<PathBuf, String>) {
        if reciter != self.reciter {
            return;
        }
        self.downloading.remove(&global);
        self.downloads += 1;
        if self.downloads.is_multiple_of(CAP_EVERY) {
            spawn_cap_check();
        }
        let Some(w) = self.waiting else { return };
        let (s, a) = w.audio_ref();
        if global_number(s, a) != global {
            return;
        }
        match result {
            Ok(_) => {
                if matches!(self.state, PlayState::Playing | PlayState::Paused) {
                    self.start_item(w);
                }
            }
            Err(e) => {
                log::warn!("quran: {e}");
                self.error = e;
                self.waiting = None;
                // Offline and not cached: play what is queued, then stop.
                self.markers.push_back((self.pushed, None));
            }
        }
    }

    // ---- audio plumbing -------------------------------------------------------------------------

    fn flush_audio(&mut self) {
        if let Some(o) = &self.out {
            o.clear();
            self.pushed = o.played();
        }
        self.chain = None;
        self.chain_item = None;
        self.waiting = None;
        self.markers.clear();
        self.durations.clear();
    }

    fn ensure_output(&mut self) -> bool {
        if self.out.as_ref().map(|o| o.shared.broken.load(Ordering::Relaxed)).unwrap_or(false) {
            self.out = None;
        }
        if self.out.is_none() {
            match Output::open() {
                Ok(o) => {
                    self.pushed = o.played();
                    self.out = Some(o);
                }
                Err(e) => {
                    self.error = format!("audio output: {e}");
                    self.state = PlayState::Stopped;
                    return false;
                }
            }
        }
        if let Some(o) = &self.out {
            o.set_paused(self.state != PlayState::Playing);
        }
        true
    }

    /// Start the playlist's current item from silence.
    fn begin_current(&mut self) {
        let Some(cur) = self.pl.as_ref().map(|p| p.cur) else { return };
        if !self.ensure_output() {
            return;
        }
        self.flush_audio();
        self.markers.push_back((self.pushed, Some(cur)));
        self.start_item(cur);
    }

    fn file_for(&self, it: Item) -> Option<(u32, String)> {
        let d = self.data.as_ref()?;
        if d.reciter != self.reciter {
            return None;
        }
        let (s, a) = it.audio_ref();
        let url = if it.basmala { d.basmala_url.clone()? } else { d.audio.audio_url(a)?.to_owned() };
        Some((global_number(s, a), url))
    }

    fn request_audio(&mut self, global: u32, url: String) {
        if self.downloading.insert(global) {
            let _ = self.jobs.send(Job::Audio { reciter: self.reciter.clone(), global, url });
        }
    }

    /// Open the decoder for `it`, or download its MP3 first.
    fn start_item(&mut self, it: Item) {
        self.chain = None;
        self.chain_item = None;
        self.waiting = None;
        let Some((global, url)) = self.file_for(it) else {
            self.error = format!("no audio for {}:{}", it.surah, it.ayah);
            self.markers.push_back((self.pushed, None));
            return;
        };
        let cache = library::cache();
        if cache.has_audio(&self.reciter, global) {
            let path = cache.audio_path(&self.reciter, global);
            let (rate, ch) = self.out.as_ref().map(|o| (o.rate, o.channels)).unwrap_or((48_000, 2));
            match Chain::open(&path, rate, ch, self.speed) {
                Ok(c) => {
                    cache.touch(&path);
                    let known = c.dec.duration() as f32 / self.speed.max(0.1);
                    if known > 0.0 {
                        self.durations.insert(it, known);
                    }
                    self.chain = Some(c);
                    self.chain_item = Some((it, self.pushed));
                }
                Err(e) => {
                    log::warn!("quran: {e}");
                    let _ = std::fs::remove_file(&path);
                    if self.retried.insert(global) {
                        // Broken file: download it again once.
                        self.waiting = Some(it);
                        self.request_audio(global, url);
                    } else {
                        self.error = e;
                        self.markers.push_back((self.pushed, None));
                    }
                }
            }
        } else {
            self.waiting = Some(it);
            self.request_audio(global, url);
        }
        self.prefetch();
    }

    /// Download the current item and the next 2 ahead of time.
    fn prefetch(&mut self) {
        let Some(pl) = self.pl.as_ref() else { return };
        let mut want: Vec<Item> = vec![pl.cur];
        want.extend(pl.upcoming(2));
        for it in want {
            if let Some((g, url)) = self.file_for(it) {
                if !library::cache().has_audio(&self.reciter, g) {
                    self.request_audio(g, url);
                }
            }
        }
    }

    /// The decoding item ended: queue what comes next.
    fn item_done(&mut self) {
        let Some(pl) = self.pl.as_mut() else { return };
        match pl.advance() {
            Step::Play(next) => {
                self.markers.push_back((self.pushed, Some(next)));
                self.start_item(next);
            }
            Step::NextSurah(s) => self.request_load(s, Purpose::Continue),
            Step::End => self.markers.push_back((self.pushed, None)),
        }
    }

    fn tick(&mut self) {
        if let Some(d) = self.sleep_deadline {
            if Instant::now() >= d {
                self.sleep_deadline = None;
                self.sleep = Sleep::Off;
                self.pause();
                self.publish();
            }
        }
        if self.state != PlayState::Playing {
            return;
        }
        let Some((played, rate, ch, broken)) =
            self.out.as_ref().map(|o| (o.played(), o.rate.max(1), o.channels.max(1), o.shared.broken.load(Ordering::Relaxed)))
        else {
            return;
        };
        if broken {
            // Output device changed: restart the audible ayah on the new device.
            if let (Some(a), Some(pl)) = (self.audible, self.pl.as_mut()) {
                pl.cur = a;
            }
            self.out = None;
            self.begin_current();
            self.publish();
            return;
        }
        // Markers that became audible.
        let mut changed = false;
        while let Some(&(pos, it)) = self.markers.front() {
            if pos > played {
                break;
            }
            self.markers.pop_front();
            changed = true;
            match it {
                Some(i) => {
                    self.audible = Some(i);
                    self.audible_start = pos;
                    if !i.basmala {
                        settings::set_str(keys::LAST, &format!("{}:{}", i.surah, i.ayah));
                    }
                }
                None => {
                    // Natural end of playback.
                    if let Some(pl) = &self.pl {
                        settings::set_str(keys::LAST, &format!("{}:{}", pl.surah, pl.from));
                        self.audible = Some(Item { surah: pl.surah, ayah: pl.from, basmala: false });
                    }
                    if self.sleep == Sleep::EndOfSurah {
                        self.sleep = Sleep::Off;
                        if let Some(pl) = self.pl.as_mut() {
                            pl.stop_at_end = false;
                        }
                    }
                    self.flush_audio();
                    self.out = None;
                    self.state = PlayState::Stopped;
                    self.publish();
                    return;
                }
            }
        }
        // Keep ~AHEAD_S decoded ahead of the speaker.
        let target = (AHEAD_S * rate as f64) as usize;
        let mut guard = 0;
        while guard < 64 && self.out.as_ref().map(|o| o.queued_frames() < target).unwrap_or(false) {
            guard += 1;
            let Some(chain) = self.chain.as_mut() else { break };
            self.buf.clear();
            let more = chain.pump(&mut self.buf);
            if let Some(o) = &self.out {
                o.push(&self.buf);
            }
            self.pushed += (self.buf.len() / ch) as u64;
            if !more {
                if let Some((it, start)) = self.chain_item.take() {
                    self.durations.insert(it, self.pushed.saturating_sub(start) as f32 / rate as f32);
                }
                self.chain = None;
                self.item_done();
            }
        }
        // Live progress (no event).
        let queued_empty = self.out.as_ref().map(|o| o.queued_frames() == 0).unwrap_or(true);
        let buffering = self.waiting.is_some() && queued_empty;
        if buffering != self.buffering {
            self.buffering = buffering;
            changed = true;
        }
        if changed {
            self.publish();
        }
        {
            let mut s = self.snap.write();
            s.elapsed = played.saturating_sub(self.audible_start) as f32 / rate as f32;
            s.duration = self.audible.and_then(|a| self.durations.get(&a).copied()).unwrap_or(0.0);
            if s.duration > 0.0 && s.ayah_count > 0 && !s.basmala {
                let frac = (s.elapsed / s.duration).clamp(0.0, 1.0);
                s.progress = ((s.ayah as f32 - 1.0 + frac) / s.ayah_count as f32).clamp(0.0, 1.0);
            }
        }
        self.rev.fetch_add(1, Ordering::Relaxed);
    }

    // ---- snapshot ---------------------------------------------------------------------------------

    fn build(&self) -> Snapshot {
        let (en, ar) = library::edition_names(&self.reciter);
        let mut s = Snapshot {
            state: self.state,
            playing: self.state == PlayState::Playing,
            buffering: self.buffering,
            reciter: self.reciter.clone(),
            reciter_name: en,
            reciter_name_ar: ar,
            repeat_ayah: repeat_setting(),
            repeat_range: settings::get_bool(keys::REPEAT_RANGE, false),
            speed: self.speed,
            volume: audio::volume(),
            sleep: match self.sleep {
                Sleep::Off => "off",
                Sleep::Minutes(_) => "timer",
                Sleep::EndOfSurah => "end",
            }
            .into(),
            sleep_left: self.sleep_deadline.map(|d| d.saturating_duration_since(Instant::now()).as_secs() as u32).unwrap_or(0),
            error: self.error.clone(),
            notch: NotchPrefs {
                show: settings::get_bool(keys::NOTCH_AYAH, true),
                translation: settings::get_bool(keys::NOTCH_TRANSLATION, false),
                size: settings::get_num(keys::NOTCH_SIZE, 16.0) as f32,
            },
            ..Default::default()
        };
        let Some(i) = self.audible.or(self.pl.as_ref().map(|p| p.cur)) else { return s };
        s.surah = i.surah;
        s.ayah = i.ayah;
        s.basmala = i.basmala;
        s.ayah_count = ayah_count(i.surah);
        if let Some(pl) = self.pl.as_ref().filter(|p| p.surah == i.surah) {
            s.from = pl.from;
            s.to = pl.to;
        }
        if let Some(info) = library::surah(i.surah) {
            s.surah_name_ar = info.name;
            s.surah_name_en = info.english_name;
            s.surah_meaning = info.english_name_translation;
        }
        if let Some(d) = self.data.as_ref().filter(|d| d.surah.number == i.surah) {
            s.surah_name_ar = d.surah.name.clone();
            s.surah_name_en = d.surah.english_name.clone();
            s.surah_meaning = d.surah.english_name_translation.clone();
            if i.basmala {
                s.text_ar = BASMALA_TEXT.into();
                if d.translation.is_some() && self.translation.starts_with("en.") {
                    s.translation = BASMALA_EN.into();
                }
            } else {
                s.text_ar = d.arabic.text(i.ayah).unwrap_or_default().to_owned();
                s.translation = d.translation.as_ref().and_then(|t| t.text(i.ayah)).unwrap_or_default().to_owned();
            }
        }
        s.progress = if i.basmala { 0.0 } else { ((i.ayah as f32 - 1.0) / s.ayah_count.max(1) as f32).clamp(0.0, 1.0) };
        s.duration = self.durations.get(&i).copied().unwrap_or(0.0);
        s
    }

    /// Update the snapshot; emit `"quran.ayah"` / `"quran.state"` when something visible changed.
    fn publish(&mut self) {
        let s = self.build();
        let l = &self.last_emitted;
        let state_changed = s.state != l.state || s.buffering != l.buffering;
        let ayah_changed = s.surah != l.surah
            || s.ayah != l.ayah
            || s.basmala != l.basmala
            || s.text_ar != l.text_ar
            || s.translation != l.translation
            || s.reciter != l.reciter
            || s.error != l.error
            || s.notch != l.notch;
        *self.snap.write() = s.clone();
        self.rev.fetch_add(1, Ordering::Relaxed);
        if !(ayah_changed || state_changed) {
            return;
        }
        crate::smtc::update(&s);
        if runtime::is_running() {
            let json = s.to_json();
            runtime::emit("quran.ayah", &json);
            if state_changed {
                runtime::emit("quran.state", &json);
            }
        }
        self.last_emitted = s;
    }
}

fn spawn_cap_check() {
    let cap = crate::cache_cap_bytes();
    if cap == 0 {
        return;
    }
    let _ = std::thread::Builder::new().name("kinora-quran-cap".into()).spawn(move || {
        crate::background_thread();
        let freed = library::cache().enforce_cap(cap, &[]);
        if freed > 0 {
            log::info!("quran cache: freed {} MB", freed / (1024 * 1024));
        }
    });
}

/// Enforce the audio cache cap now (background thread).
pub fn enforce_cache_cap() {
    spawn_cap_check();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_position_parsing() {
        assert_eq!(parse_last("2:255"), Some((2, 255)));
        assert_eq!(parse_last(" 1 : 99 "), Some((1, 7)));
        assert_eq!(parse_last("115:1"), None);
        assert_eq!(parse_last("x"), None);
        assert_eq!(parse_last(""), None);
    }

    #[test]
    fn snapshot_json_has_the_notch_fields() {
        let s = Snapshot { state: PlayState::Playing, playing: true, surah: 1, ayah: 2, ayah_count: 7, ..Default::default() };
        let v: serde_json::Value = serde_json::from_str(&s.to_json()).unwrap();
        for k in ["playing", "surah", "surah_name_ar", "surah_name_en", "ayah", "ayah_count", "text_ar", "translation", "reciter", "state", "notch"] {
            assert!(v.get(k).is_some(), "missing {k}");
        }
        assert_eq!(v["state"], "playing");
    }
}
