//! The Mac notch: Kinora grows out of the MacBook's own camera notch instead of drawing a second
//! pill.
//!
//! * **Idle**: the black shape is exactly the hardware notch, so nothing shows.
//! * **Live** (recording, countdown, a running timer, music playing): it widens into two small
//!   "wings" left and right of the camera: a status dot or icon on one side, a time on the other.
//! * **Toast**: it drops down a little to show a message for a few seconds.
//! * **Open** (rest the pointer on the notch): a card with Home (clock, now playing, recording
//!   controls), Timer and Tasks.
//!
//! The window is one transparent panel over the notch, pinned above the menu bar
//! ([`native::pin`]). It ignores the mouse while closed (the menu bar keeps working), and a
//! cheap cursor poll opens it. The shape is drawn by GPUI and animated with springs. Tasks share
//! `tasks.json` and the quick-add parser with the Windows notch ([`kinora_notch::logic`]).

use super::media::{self, NowPlaying};
use super::native::{self, NotchGeom};
use crate::rtl_text::{t, v};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use futures::channel::mpsc::{unbounded, UnboundedSender};
use futures::StreamExt;
use gpui::prelude::*;
use gpui::*;
use kinora_notch::logic::{self, LocalClock, QuranSnap, QuranState, RecEvent, RecState, Task};
use kinora_shell_core::{settings as store, tr, util};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

// ---- layout ------------------------------------------------------------------------------------

/// Width of each wing beside the camera while something is live.
const WING: f32 = 78.;
/// Open card width and the body height below the notch band.
const OPEN_W: f32 = 520.;
const BODY_H: f32 = 196.;
/// Toast drop height below the band.
const TOAST_H: f32 = 58.;
/// Rest this long on the notch to open it; leave the card this long to close it.
const DWELL: Duration = Duration::from_millis(140);
const LEAVE: Duration = Duration::from_millis(380);
/// Cursor poll interval.
const POLL: Duration = Duration::from_millis(45);
/// Pure black, so the shape is the hardware notch's colour.
const NOTCH_BG: u32 = 0x000000;

// ---- messages from the rest of Kinora ----------------------------------------------------------

/// Things the notch reacts to (any thread → the notch, through [`send`]).
pub enum NotchMsg {
    /// A `"kinora.recording"` payload from the recorder.
    Rec(String),
    /// A toast: title, text, important.
    Toast(String, String, bool),
    /// A setting changed.
    Setting(String),
    /// Open the card (or close it when open): menu item / keyboard.
    Toggle,
    /// A `"quran.ayah"` / `"quran.state"` snapshot (JSON) from the Quran player.
    Quran(String),
    /// A prayer-times event: (`"faith.prayer"` | `"faith.pre"` | `"faith.adhkar"`, payload).
    Faith(&'static str, String),
}

static TX: Mutex<Option<UnboundedSender<NotchMsg>>> = Mutex::new(None);
static WINDOW: Mutex<Option<WindowHandle<NotchView>>> = Mutex::new(None);

/// Deliver a message to the notch (any thread). False when the notch is not running.
pub fn send(m: NotchMsg) -> bool {
    WINDOW.lock().is_some() && TX.lock().as_ref().is_some_and(|tx| tx.unbounded_send(m).is_ok())
}

/// Is the notch on screen?
pub fn running() -> bool {
    WINDOW.lock().is_some()
}

pub fn enabled() -> bool {
    store::get_bool("notch.enabled", true)
}

/// Open the notch window (once). Call on the GPUI thread.
pub fn open(cx: &mut App) {
    if WINDOW.lock().is_some() || !enabled() {
        return;
    }
    let geom = native::notch_geometry();
    let (win_w, win_h) = window_size(&geom);
    let display = cx.displays().into_iter().find(|d| u32::from(d.id()) == geom.display_id).map(|d| d.id());
    let frame = NSRect::new(
        NSPoint::new(geom.screen.origin.x + geom.center_x - win_w as f64 / 2.0, geom.screen.origin.y + geom.screen.size.height - win_h as f64),
        NSSize::new(win_w as f64, win_h as f64),
    );
    let opts = WindowOptions {
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: display,
        window_background: WindowBackgroundAppearance::Transparent,
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px((geom.center_x as f32 - win_w / 2.0).max(0.)), px(0.)),
            size: size(px(win_w), px(win_h)),
        })),
        ..Default::default()
    };
    let res = cx.open_window(opts, |window, cx| cx.new(|cx| NotchView::new(geom, frame, win_w, win_h, window, cx)));
    let handle = match res {
        Ok(h) => h,
        Err(e) => {
            log::error!("notch: could not open its window: {e}");
            return;
        }
    };
    // Pin it over the notch once the window exists: a frame change inside `open_window`'s build
    // closure re-enters GPUI ("RefCell already borrowed").
    let addr = handle.update(cx, |_, window, _| {
        native::set_click_through(window, true);
        native::ns_window_addr(window)
    });
    if let Ok(Some(addr)) = addr {
        cx.spawn(async move |_| native::pin(addr, frame)).detach();
    }
    *WINDOW.lock() = Some(handle);
    // The notch shows silent downloads and their completion (like the Windows notch).
    kinora_downloads::quick::set_presenter(true);
    log::info!("notch: on display {} (hardware notch {}x{} pt)", geom.display_id, geom.notch_w, geom.notch_h);

    // Messages from other threads.
    let (tx, mut rx) = unbounded::<NotchMsg>();
    *TX.lock() = Some(tx);
    cx.spawn(async move |cx| {
        while let Some(m) = rx.next().await {
            let r = handle.update(cx, |view, window, cx| view.on_msg(m, window, cx));
            if r.is_err() {
                break;
            }
        }
    })
    .detach();

    // Cursor poll (open / close) and the clock.
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(POLL).await;
        if handle.update(cx, |view, window, cx| view.poll(window, cx)).is_err() {
            break;
        }
    })
    .detach();

    // Now playing (every 2.5 s, only when a player is running).
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(Duration::from_millis(2500)).await;
        let Ok(players) = handle.update(cx, |_, _, _| if store::get_bool("notch.media", true) { media::running_players() } else { Vec::new() }) else { break };
        let np = if players.is_empty() { None } else { cx.background_executor().spawn(async move { media::query(&players) }).await };
        if handle.update(cx, |view, _, cx| view.set_media(np, cx)).is_err() {
            break;
        }
    })
    .detach();
}

/// Close the notch window.
pub fn close(cx: &mut App) {
    *TX.lock() = None;
    kinora_downloads::quick::set_presenter(false);
    if let Some(h) = WINDOW.lock().take() {
        let _ = h.update(cx, |_, window, _| window.remove_window());
    }
}

/// Re-create the notch (display layout changed, setting toggled).
pub fn reopen(cx: &mut App) {
    close(cx);
    open(cx);
}

fn window_size(g: &NotchGeom) -> (f32, f32) {
    let band = g.notch_h as f32;
    let w = OPEN_W.max(g.notch_w as f32 + 2.0 * WING + 40.0);
    (w, band + BODY_H)
}

// ---- springs -----------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Spring {
    x: f32,
    v: f32,
}

impl Spring {
    /// Critically-damped-ish step towards `target`; true while still moving.
    fn step(&mut self, target: f32, dt: f32) -> bool {
        const K: f32 = 520.0;
        const C: f32 = 40.0;
        let a = K * (target - self.x) - C * self.v;
        self.v += a * dt;
        self.x += self.v * dt;
        if (target - self.x).abs() < 0.25 && self.v.abs() < 0.5 {
            self.x = target;
            self.v = 0.0;
            false
        } else {
            true
        }
    }
}

// ---- state -------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Home,
    Timer,
    Tasks,
}

#[derive(Clone, Copy, PartialEq)]
enum Rec {
    Idle,
    Countdown(u32),
    Recording { base: f64, since: Instant },
    Paused(f64),
}

impl Rec {
    fn elapsed(&self) -> f64 {
        match *self {
            Rec::Recording { base, since } => base + since.elapsed().as_secs_f64(),
            Rec::Paused(s) => s,
            _ => 0.0,
        }
    }
    fn active(&self) -> bool {
        !matches!(self, Rec::Idle)
    }
}

struct Toast {
    title: String,
    text: String,
    important: bool,
    until: Instant,
}

#[derive(Clone, Copy, PartialEq)]
enum TimerMode {
    Countdown,
    Stopwatch,
}

struct Timer {
    mode: TimerMode,
    /// Countdown length (seconds).
    total: f64,
    /// Seconds counted before the current run.
    acc: f64,
    /// Running since.
    since: Option<Instant>,
    /// The countdown finished (shown until reset).
    done: bool,
}

impl Timer {
    fn counted(&self) -> f64 {
        self.acc + self.since.map(|s| s.elapsed().as_secs_f64()).unwrap_or(0.0)
    }
    /// What to show: remaining (countdown) or elapsed (stopwatch) seconds.
    fn shown(&self) -> f64 {
        match self.mode {
            TimerMode::Countdown => (self.total - self.counted()).max(0.0),
            TimerMode::Stopwatch => self.counted(),
        }
    }
    fn running(&self) -> bool {
        self.since.is_some()
    }
    fn live(&self) -> bool {
        self.running() || self.done || (self.acc > 0.0)
    }
}

struct Clock;
impl LocalClock for Clock {
    fn now(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
    fn at_local(&self, day_offset: i32, h: u32, m: u32) -> i64 {
        use chrono::{Duration as CD, Local, TimeZone};
        let d = Local::now().date_naive() + CD::days(day_offset as i64);
        let naive = d.and_hms_opt(h.min(23), m.min(59), 0).unwrap_or_default();
        Local.from_local_datetime(&naive).earliest().map(|t| t.timestamp()).unwrap_or(0)
    }
}

fn tasks_path() -> std::path::PathBuf {
    util::data_dir().join("tasks.json")
}

fn load_tasks() -> Vec<Task> {
    util::read_text(&tasks_path()).map(|s| logic::tasks_from_json(&s)).unwrap_or_default()
}

fn save_tasks(tasks: &[Task]) {
    if let Err(e) = util::write_atomic(&tasks_path(), logic::tasks_to_json(tasks).as_bytes()) {
        log::warn!("notch: could not save tasks.json ({e})");
    }
}

fn due_label(due: i64) -> String {
    use chrono::{Local, TimeZone};
    let Some(t) = Local.timestamp_opt(due, 0).single() else { return String::new() };
    let today = Local::now().date_naive();
    if t.date_naive() == today {
        t.format("%H:%M").to_string()
    } else if t.date_naive() == today.succ_opt().unwrap_or(today) {
        format!("{} {}", tr("Tomorrow"), t.format("%H:%M"))
    } else {
        t.format("%b %-d, %H:%M").to_string()
    }
}

fn play_sound(name: &str) {
    let p = format!("/System/Library/Sounds/{name}.aiff");
    std::thread::spawn(move || {
        let _ = std::process::Command::new("/usr/bin/afplay").arg(p).status();
    });
}

pub struct NotchView {
    geom: NotchGeom,
    /// The window's frame (global AppKit points).
    frame: NSRect,
    win_w: f32,
    win_h: f32,
    w: Spring,
    h: Spring,
    r: Spring,
    last_frame: Instant,
    open: bool,
    /// Opened from the menu: stays open until toggled, a click outside, or the pointer has been
    /// in and left again.
    pinned: bool,
    hover_since: Option<Instant>,
    out_since: Option<Instant>,
    click_through: bool,
    tab: Tab,
    rec: Rec,
    toast: Option<Toast>,
    timer: Timer,
    tasks: Vec<Task>,
    task_field: Entity<TextField>,
    next_due_check: Instant,
    media: Option<NowPlaying>,
    /// The Quran player while something is (about to be) recited.
    quran: Option<QuranSnap>,
    /// Next prayer line ("Asr 3:12 PM · in 1:05"), refreshed every 20 s.
    prayer_line: Option<String>,
    next_prayer_check: Instant,
    /// Downloads not finished yet, from the download engine.
    downloads: Vec<kinora_downloads::Snapshot>,
    /// Download engine change counter last read.
    dl_gen: u64,
    /// Downloads that were unfinished at the last read (to announce completions once).
    dl_pending: std::collections::HashSet<u64>,
    /// Last second drawn (redraw once a second for clocks).
    last_sec: u64,
    _sub: Subscription,
}

impl NotchView {
    fn new(geom: NotchGeom, frame: NSRect, win_w: f32, win_h: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let task_field = cx.new(|cx| TextField::new(String::new(), "Add a task… (e.g. call Ali at 5pm)", window, cx));
        let sub = cx.subscribe_in(&task_field, window, |this: &mut Self, field, ev: &TextEvent, window, cx| match ev {
            TextEvent::Submit => {
                let text = field.read(cx).text().trim().to_owned();
                if !text.is_empty() {
                    this.add_task(&text);
                    field.update(cx, |f, cx| f.set_text("", cx));
                }
                cx.notify();
            }
            TextEvent::Cancel => {
                field.update(cx, |f, cx| f.set_text("", cx));
                this.set_open(false, window, cx);
            }
            _ => {}
        });
        let nw = geom.notch_w.max(0.0) as f32;
        // First start: say where Kinora lives.
        let intro = (!store::get_bool("notch.introShown", false)).then(|| {
            store::set_bool("notch.introShown", true);
            Toast { title: tr("Kinora is in your notch"), text: tr("Rest the pointer on it to open it."), important: false, until: Instant::now() + Duration::from_secs(8) }
        });
        NotchView {
            geom,
            frame,
            win_w,
            win_h,
            w: Spring { x: nw, v: 0.0 },
            h: Spring { x: geom.notch_h as f32, v: 0.0 },
            r: Spring { x: 9.0, v: 0.0 },
            last_frame: Instant::now(),
            open: false,
            pinned: false,
            hover_since: None,
            out_since: None,
            click_through: true,
            tab: Tab::Home,
            rec: Rec::Idle,
            toast: intro,
            timer: Timer { mode: TimerMode::Countdown, total: 300.0, acc: 0.0, since: None, done: false },
            tasks: load_tasks(),
            task_field,
            next_due_check: Instant::now(),
            media: None,
            quran: None,
            prayer_line: None,
            next_prayer_check: Instant::now(),
            downloads: Vec::new(),
            dl_gen: u64::MAX,
            dl_pending: std::collections::HashSet::new(),
            last_sec: 0,
            _sub: sub,
        }
    }

    fn band(&self) -> f32 {
        self.geom.notch_h as f32
    }

    fn notch_w(&self) -> f32 {
        self.geom.notch_w as f32
    }

    /// Something worth showing in the wings while closed.
    fn live(&self) -> bool {
        self.rec.active() || self.quran_live() || !self.downloads.is_empty() || self.timer.live() || self.media.as_ref().is_some_and(|m| m.playing)
    }

    fn quran_live(&self) -> bool {
        self.quran.as_ref().is_some_and(|q| q.live())
    }

    /// Overall download progress 0..1 (None while sizes are unknown).
    fn dl_fraction(&self) -> Option<f64> {
        let parts: Vec<kinora_downloads::quick::Part> =
            self.downloads.iter().map(|d| kinora_downloads::quick::Part { status: d.status, size: d.size, done: d.done, speed: d.speed }).collect();
        kinora_downloads::quick::overall(&parts).fraction
    }

    /// Re-read the download engine when it changed; announce finished downloads.
    fn refresh_downloads(&mut self) -> bool {
        use kinora_downloads::Status;
        let gen = kinora_downloads::SIGNAL.generation();
        if gen == self.dl_gen {
            return false;
        }
        self.dl_gen = gen;
        let all = kinora_downloads::engine().list();
        for d in &all {
            if self.dl_pending.contains(&d.id) && d.status == Status::Completed {
                let name = if d.name.is_empty() { d.url.clone() } else { d.name.clone() };
                self.show_toast(tr("Download complete"), name, false);
            }
        }
        self.downloads = all.into_iter().filter(|d| matches!(d.status, Status::Queued | Status::Downloading | Status::Paused)).collect();
        self.dl_pending = self.downloads.iter().map(|d| d.id).collect();
        true
    }

    fn refresh_prayer(&mut self) {
        self.prayer_line = kinora_faith::next_prayer().map(|(i, t)| {
            let now = kinora_faith::tz::now();
            let loc = kinora_faith::location();
            let local = kinora_faith::tz::local_parts(&loc.tz, t).1;
            format!("{} {}  ·  {}", tr(kinora_faith::NAMES[i.min(5)]), kinora_faith::fmt_hm(local), kinora_shell_core::trf!("in %s", kinora_faith::fmt_countdown(t - now)))
        });
    }

    /// The target shape: width, height, bottom corner radius.
    fn target(&self) -> (f32, f32, f32) {
        let band = self.band();
        if self.open {
            return (self.win_w, self.win_h, 24.0);
        }
        let wings = self.notch_w() + 2.0 * WING;
        if self.toast.is_some() {
            return (wings.max(380.0).min(self.win_w), band + TOAST_H, 20.0);
        }
        if self.live() {
            return (wings, band, 12.0);
        }
        // Idle: exactly the camera housing (no notch: nothing at all).
        (self.notch_w(), band, 9.0)
    }

    /// The shape's rectangle in window coordinates (top-left origin, points).
    fn shape_rect(&self) -> (f32, f32, f32, f32) {
        let w = self.w.x.max(self.notch_w());
        ((self.win_w - w) / 2.0, 0.0, w, self.h.x)
    }

    // ---- input -------------------------------------------------------------------------------

    fn poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        // Cursor in window coordinates.
        let m = native::mouse_location();
        let lx = (m.x - self.frame.origin.x) as f32;
        let ly = (self.frame.origin.y + self.frame.size.height - m.y) as f32;
        let (sx, sy, sw, sh) = self.shape_rect();
        let inside = if self.open {
            lx >= sx - 10.0 && lx <= sx + sw + 10.0 && ly >= sy - 2.0 && ly <= sy + sh + 12.0
        } else {
            // The camera housing (or the top-centre strip on screens without a notch) plus the wings.
            let hot_w = sw.max(if self.geom.has_notch() { 0.0 } else { 200.0 });
            let hx = (self.win_w - hot_w) / 2.0;
            lx >= hx - 4.0 && lx <= hx + hot_w + 4.0 && ly >= -2.0 && ly <= self.band() + 4.0
        };
        let typing = self.tab == Tab::Tasks && self.task_field.read(cx).is_focused(window) && !self.task_field.read(cx).text().is_empty();
        if !self.open {
            if inside && !native::mouse_buttons_down() {
                let since = *self.hover_since.get_or_insert(now);
                if now.duration_since(since) >= DWELL {
                    self.set_open(true, window, cx);
                }
            } else {
                self.hover_since = None;
            }
        } else if self.pinned {
            if inside {
                // The pointer arrived: from now on the card behaves as if opened by hover.
                self.pinned = false;
            } else if native::mouse_buttons_down() {
                self.set_open(false, window, cx);
            }
        } else if inside || typing || native::mouse_buttons_down() {
            self.out_since = None;
        } else {
            let since = *self.out_since.get_or_insert(now);
            if now.duration_since(since) >= LEAVE {
                self.set_open(false, window, cx);
            }
        }

        // Toast expiry, reminders, timer end.
        if self.toast.as_ref().is_some_and(|t| now >= t.until) {
            self.toast = None;
            cx.notify();
        }
        if now >= self.next_due_check {
            self.next_due_check = now + Duration::from_secs(5);
            self.check_reminders(cx);
        }
        if self.timer.mode == TimerMode::Countdown && self.timer.running() && self.timer.shown() <= 0.0 {
            self.timer.acc = self.timer.total;
            self.timer.since = None;
            self.timer.done = true;
            play_sound("Glass");
            self.show_toast(tr("Timer finished"), logic::fmt_dur(self.timer.total), true);
            cx.notify();
        }
        if self.refresh_downloads() {
            cx.notify();
        }
        if now >= self.next_prayer_check {
            self.next_prayer_check = now + Duration::from_secs(20);
            self.refresh_prayer();
        }
        // Clocks and counters: once a second.
        let sec = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        if sec != self.last_sec {
            self.last_sec = sec;
            cx.notify();
        }
    }

    fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.open == open {
            return;
        }
        self.open = open;
        if !open {
            self.pinned = false;
        }
        self.hover_since = None;
        self.out_since = None;
        if open {
            self.tasks = load_tasks();
            if self.rec.active() || self.toast.is_some() {
                self.tab = Tab::Home;
            }
        } else if let Some(addr) = native::ns_window_addr(window) {
            cx.spawn(async move |_, _| native::resign_key(addr)).detach();
        }
        self.click_through = !open;
        native::set_click_through(window, !open);
        cx.notify();
    }

    fn on_msg(&mut self, m: NotchMsg, window: &mut Window, cx: &mut Context<Self>) {
        match m {
            NotchMsg::Rec(p) => match logic::parse_rec_event(&p) {
                Some(RecEvent::Countdown(n)) => self.rec = Rec::Countdown(n),
                Some(RecEvent::State(RecState::Recording, s)) => self.rec = Rec::Recording { base: s.unwrap_or(0.0), since: Instant::now() },
                Some(RecEvent::State(RecState::Paused, s)) => self.rec = Rec::Paused(s.unwrap_or_else(|| self.rec.elapsed())),
                Some(RecEvent::State(RecState::Stopped, _)) | Some(RecEvent::Cancelled) => self.rec = Rec::Idle,
                Some(RecEvent::Failed(msg)) => {
                    self.rec = Rec::Idle;
                    self.show_toast(tr("Recording failed"), msg, true);
                }
                None => {}
            },
            NotchMsg::Toast(title, text, important) => {
                if important {
                    play_sound("Tink");
                }
                self.show_toast(title, text, important);
            }
            NotchMsg::Toggle => {
                let open = !self.open;
                self.set_open(open, window, cx);
                self.pinned = open;
            }
            NotchMsg::Quran(json) => {
                self.quran = logic::parse_quran_snapshot(&json).filter(|q| q.live());
            }
            NotchMsg::Faith(kind, payload) => {
                let name = |i: usize| tr(kinora_faith::NAMES[i.min(5)]);
                match kind {
                    "faith.prayer" => {
                        if let Ok(i) = payload.trim().parse::<usize>() {
                            self.show_toast(kinora_shell_core::trf!("It's time for %s", name(i)), String::new(), true);
                        }
                    }
                    "faith.pre" => {
                        let mut it = payload.split(':');
                        if let (Some(Ok(i)), Some(Ok(m))) = (it.next().map(str::parse::<usize>), it.next().map(str::parse::<i32>)) {
                            self.show_toast(name(i), kinora_shell_core::trf!("in %d min", m), false);
                        }
                    }
                    "faith.adhkar" => self.show_toast(tr("Adhkar"), tr("Time for your adhkar"), false),
                    _ => {}
                }
                self.refresh_prayer();
            }
            NotchMsg::Setting(key) => {
                if key == "notch.media" && !store::get_bool("notch.media", true) {
                    self.media = None;
                }
            }
        }
        let _ = window;
        cx.notify();
    }

    fn show_toast(&mut self, title: String, text: String, important: bool) {
        let secs = if important { 7 } else { 4 };
        self.toast = Some(Toast { title, text, important, until: Instant::now() + Duration::from_secs(secs) });
    }

    fn set_media(&mut self, np: Option<NowPlaying>, cx: &mut Context<Self>) {
        if self.media != np {
            self.media = np;
            cx.notify();
        }
    }

    fn add_task(&mut self, text: &str) {
        let (body, due) = logic::parse_quick(text, &Clock);
        let now = Clock.now();
        let id = logic::new_task_id(&self.tasks, now);
        self.tasks.insert(0, Task { id, due, done: false, notified: false, text: body });
        save_tasks(&self.tasks);
    }

    fn check_reminders(&mut self, cx: &mut Context<Self>) {
        let (fired, _) = logic::check_due(&mut self.tasks, Clock.now());
        if fired.is_empty() {
            return;
        }
        save_tasks(&self.tasks);
        for id in fired {
            if let Some(t) = self.tasks.iter().find(|t| t.id == id) {
                let text = t.text.clone();
                play_sound("Glass");
                self.show_toast(tr("Reminder"), text, true);
            }
        }
        cx.notify();
    }

    // ---- drawing -----------------------------------------------------------------------------

    fn step(&mut self, window: &mut Window) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32().clamp(1.0 / 240.0, 1.0 / 30.0);
        self.last_frame = now;
        let (tw, th, tr_) = self.target();
        let a = self.w.step(tw, dt);
        let b = self.h.step(th, dt);
        let c = self.r.step(tr_, dt);
        if a || b || c {
            window.request_animation_frame();
        }
    }

    /// 0 → 1 as the shape grows from the band to the open card.
    fn open_frac(&self) -> f32 {
        let band = self.band();
        ((self.h.x - band) / (self.win_h - band)).clamp(0.0, 1.0)
    }

    fn wings_frac(&self) -> f32 {
        ((self.w.x - self.notch_w()) / (2.0 * WING)).clamp(0.0, 1.0)
    }

    fn left_wing(&self) -> AnyElement {
        let row = div().flex().items_center().gap(px(6.)).pl(px(14.));
        match self.rec {
            Rec::Recording { .. } => row.child(div().size(px(9.)).rounded_full().bg(rgb(REC))).into_any_element(),
            Rec::Paused(_) => row.child(icon("pause", 12., REC)).into_any_element(),
            Rec::Countdown(_) => row.child(icon("record", 12., REC)).into_any_element(),
            Rec::Idle if self.quran_live() => row.child(icon("quran", 14., OK)).into_any_element(),
            Rec::Idle if !self.downloads.is_empty() => row.child(icon("download", 13., CLIP)).into_any_element(),
            Rec::Idle if self.timer.live() => row.child(icon("restart", 13., if self.timer.done { REC } else { 0xffb340 })).into_any_element(),
            Rec::Idle => match &self.media {
                Some(m) if m.playing => row.child(icon("wave", 14., OK)).into_any_element(),
                _ => row.into_any_element(),
            },
        }
    }

    fn right_wing(&self) -> AnyElement {
        let txt = |s: String, c: u32| div().pr(px(14.)).text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(c)).child(s).into_any_element();
        match self.rec {
            Rec::Recording { .. } => txt(logic::fmt_dur(self.rec.elapsed()), FG),
            Rec::Paused(s) => txt(logic::fmt_dur(s), MUTED),
            Rec::Countdown(n) => txt(n.to_string(), REC),
            Rec::Idle if self.quran_live() => {
                let q = self.quran.as_ref().map(|q| format!("{}:{}", q.surah, q.ayah.max(1))).unwrap_or_default();
                txt(q, if self.quran.as_ref().is_some_and(|q| q.state == QuranState::Paused) { MUTED } else { FG })
            }
            Rec::Idle if !self.downloads.is_empty() => match self.dl_fraction() {
                Some(f) => txt(format!("{:.0}%", f * 100.0), FG),
                None => txt(format!("{}", self.downloads.len()), MUTED),
            },
            Rec::Idle if self.timer.live() => txt(logic::fmt_dur(self.timer.shown()), if self.timer.done { REC } else { FG }),
            Rec::Idle => match &self.media {
                Some(m) if m.playing => div()
                    .pr(px(14.))
                    .max_w(px(WING - 6.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(px(11.5))
                    .text_color(rgb(MUTED))
                    .child(m.title.clone())
                    .into_any_element(),
                _ => div().into_any_element(),
            },
        }
    }

    fn band_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let nw = self.notch_w();
        let wing_alpha = if self.open { 1.0 } else { self.wings_frac() };
        let left: AnyElement = if self.open {
            div().pl(px(18.)).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(chrono::Local::now().format("%a %-d %b").to_string()).into_any_element()
        } else {
            self.left_wing()
        };
        let right: AnyElement = if self.open { self.tabs(cx).into_any_element() } else { self.right_wing() };
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(self.band()))
            .w_full()
            .opacity(wing_alpha)
            .child(div().flex_1().flex().items_center().justify_start().overflow_hidden().child(left))
            .child(div().w(px(nw)).flex_none())
            .child(div().flex_1().flex().items_center().justify_end().overflow_hidden().child(right))
    }

    fn tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, name: &str, which: Tab, this: &Self, cx: &mut Context<Self>| {
            let on = this.tab == which;
            icon_button(id, name, 13.)
                .when(on, |d| d.bg(rgb(RAISE)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = which;
                    cx.notify();
                }))
        };
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .pr(px(12.))
            .child(tab("n-home", "monitor", Tab::Home, self, cx))
            .child(tab("n-timer", "restart", Tab::Timer, self, cx))
            .child(tab("n-tasks", "check", Tab::Tasks, self, cx))
            .child(icon_button("n-gear", "gear", 13.).on_click(|_, _, _| kinora_shell_core::services::open_settings("Notch")))
    }

    fn body(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let inner = match self.tab {
            Tab::Home => self.home(cx).into_any_element(),
            Tab::Timer => self.timer_tab(cx).into_any_element(),
            Tab::Tasks => self.tasks_tab(window, cx).into_any_element(),
        };
        div().flex_1().w_full().px(px(18.)).pb(px(14.)).pt(px(6.)).opacity(self.open_frac()).child(inner).into_any_element()
    }

    fn home(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let now = chrono::Local::now();
        let clock = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(div().text_size(px(40.)).font_weight(FontWeight::BOLD).text_color(rgb(FG)).child(now.format("%H:%M").to_string()))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(now.format("%A, %B %-d").to_string()))
            .children(self.prayer_line.clone().map(|l| {
                div().id("n-prayer").mt(px(6.)).flex().items_center().gap(px(6.)).cursor_pointer().on_click(|_, _, _| crate::send(crate::UiCmd::OpenTool("prayer".into())))
                    .child(icon("mosque", 13., OK))
                    .child(div().text_size(px(12.)).text_color(rgb(FG)).child(l))
            }));

        let right: AnyElement = if self.rec.active() {
            self.rec_card(cx).into_any_element()
        } else if let Some(q) = self.quran.as_ref().filter(|q| q.live()) {
            self.quran_card(q).into_any_element()
        } else if !self.downloads.is_empty() {
            self.downloads_card().into_any_element()
        } else if let Some(m) = &self.media {
            self.media_card(m, cx).into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    primary_button("n-rec", "Record screen").on_click(|_, _, cx| {
                        crate::send(crate::UiCmd::OpenTool("record-start".into()));
                        let _ = cx;
                    }),
                )
                .child(button("n-rec-open", "Recorder…").on_click(|_, _, _| crate::send(crate::UiCmd::Recorder { audio: false })))
                .child(button("n-hub", "Open Kinora").on_click(|_, _, _| crate::send(crate::UiCmd::OpenHub)))
                .into_any_element()
        };

        let toast: Option<AnyElement> = self.toast.as_ref().map(|t| {
            div()
                .mt(px(10.))
                .px(px(12.))
                .py(px(8.))
                .rounded(px(10.))
                .bg(rgb(PANEL))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(if t.important { REC } else { FG })).child(v(t.title.clone())))
                .child(div().text_size(px(12.)).text_color(rgb(MUTED)).line_clamp(2).child(v(t.text.clone())))
                .into_any_element()
        });

        div()
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex().items_start().justify_between().gap(px(16.)).child(clock).child(right))
            .children(toast)
    }

    fn quran_card(&self, q: &QuranSnap) -> impl IntoElement {
        let cmd = |c: &'static str| move |_: &ClickEvent, _: &mut Window, _: &mut App| kinora_shell_core::runtime::emit("quran.cmd", c);
        let title = if q.surah_name_en.is_empty() { format!("{} {}", tr("Surah"), q.surah) } else { q.surah_name_en.clone() };
        let status = if q.state == QuranState::Loading || q.buffering { tr("Loading…") } else { format!("{} {}/{}", tr("Ayah"), q.ayah.max(1), q.ayah_count.max(1)) };
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.))
            .max_w(px(270.))
            .child(div().flex().items_center().gap(px(6.)).child(icon("quran", 13., OK)).child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(title)))
            .child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(format!("{status}  ·  {}", q.reciter_name)))
            .when(!q.translation.is_empty(), |d| {
                d.child(div().max_w(px(270.)).text_size(px(11.5)).text_color(rgb(FAINT)).line_clamp(2).text_right().child(q.translation.clone()))
            })
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .child(icon_button("n-q-prev", "chevron-left", 14.).on_click(cmd("prev")))
                    .child(icon_button("n-q-play", if q.state == QuranState::Playing { "pause" } else { "play" }, 14.).on_click(cmd("toggle")))
                    .child(icon_button("n-q-next", "chevron-right", 14.).on_click(cmd("next")))
                    .child(icon_button("n-q-stop", "stop", 13.).on_click(cmd("stop"))),
            )
    }

    fn downloads_card(&self) -> impl IntoElement {
        let rows = self.downloads.iter().take(2).map(|d| {
            let name = if d.name.is_empty() { d.url.clone() } else { d.name.clone() };
            let frac = d.size.filter(|s| *s > 0).map(|s| (d.done as f64 / s as f64).clamp(0.0, 1.0));
            let detail = match (frac, d.status) {
                (_, kinora_downloads::Status::Paused) => tr("Paused"),
                (_, kinora_downloads::Status::Queued) => tr("Waiting"),
                (Some(f), _) => format!("{:.0}%  ·  {}/s", f * 100.0, kinora_files_size(d.speed as u64)),
                (None, _) => format!("{}/s", kinora_files_size(d.speed as u64)),
            };
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .w(px(240.))
                .child(div().text_size(px(12.5)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(name))
                .child(div().h(px(4.)).w_full().rounded(px(2.)).bg(rgb(RAISE)).child(div().h_full().rounded(px(2.)).bg(rgb(CLIP)).w(px(240. * frac.unwrap_or(0.0) as f32))))
                .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(detail))
        });
        div()
            .id("n-dl")
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .cursor_pointer()
            .on_click(|_, _, _| crate::send(crate::UiCmd::OpenTool("downloads".into())))
            .child(div().flex().items_center().gap(px(6.)).child(icon("download", 13., CLIP)).child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(kinora_shell_core::trf!("%d downloading", self.downloads.len() as i32))))
            .children(rows)
    }

    fn rec_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, color) = match self.rec {
            Rec::Countdown(n) => (format!("{} {n}", tr("Starting in")), REC),
            Rec::Paused(_) => (tr("Paused"), MUTED),
            _ => (tr("Recording"), REC),
        };
        let paused = matches!(self.rec, Rec::Paused(_));
        let counting = matches!(self.rec, Rec::Countdown(_));
        let _ = cx;
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().size(px(9.)).rounded_full().bg(rgb(color)))
                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(title))
                    .when(!counting, |d| d.child(div().text_size(px(13.)).text_color(rgb(MUTED)).child(logic::fmt_dur(self.rec.elapsed())))),
            )
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .when(!counting, |d| {
                        d.child(
                            button("n-pause", if paused { "Resume" } else { "Pause" })
                                .on_click(|_, _, _| crate::send(crate::UiCmd::OpenTool("record-pause".into()))),
                        )
                    })
                    .child(primary_button("n-stop", if counting { "Cancel" } else { "Stop" }).on_click(|_, _, _| crate::send(crate::UiCmd::OpenTool("record-toggle".into())))),
            )
    }

    fn media_card(&self, m: &NowPlaying, cx: &mut Context<Self>) -> impl IntoElement {
        let app = m.app;
        let _ = cx;
        div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(6.))
            .max_w(px(260.))
            .child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(app))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().max_w(px(260.)).child(m.title.clone()))
            .child(div().text_size(px(12.)).text_color(rgb(MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().max_w(px(260.)).child(m.artist.clone()))
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .child(icon_button("n-prev", "chevron-left", 14.).on_click(move |_, _, _| media::control(app, "prev")))
                    .child(icon_button("n-play", if m.playing { "pause" } else { "play" }, 14.).on_click(move |_, _, _| media::control(app, "play")))
                    .child(icon_button("n-next", "chevron-right", 14.).on_click(move |_, _, _| media::control(app, "next"))),
            )
    }

    fn timer_tab(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tm = &self.timer;
        let running = tm.running();
        let preset = |id: &'static str, mins: u32, cx: &mut Context<Self>| {
            chip(id, format!("{mins} min"), tm.mode == TimerMode::Countdown && (tm.total - mins as f64 * 60.0).abs() < 0.5).on_click(cx.listener(move |this, _, _, cx| {
                this.timer = Timer { mode: TimerMode::Countdown, total: mins as f64 * 60.0, acc: 0.0, since: Some(Instant::now()), done: false };
                cx.notify();
            }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(40.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(if tm.done { REC } else { FG }))
                            .child(logic::fmt_dur(tm.shown())),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                primary_button("n-t-go", if running { "Pause" } else if tm.done { "Restart" } else { "Start" }).on_click(cx.listener(|this, _, _, cx| {
                                    let t = &mut this.timer;
                                    if t.running() {
                                        t.acc = t.counted();
                                        t.since = None;
                                    } else {
                                        if t.done {
                                            t.acc = 0.0;
                                            t.done = false;
                                        }
                                        t.since = Some(Instant::now());
                                    }
                                    cx.notify();
                                })),
                            )
                            .child(button("n-t-reset", "Reset").on_click(cx.listener(|this, _, _, cx| {
                                let t = &mut this.timer;
                                t.acc = 0.0;
                                t.since = None;
                                t.done = false;
                                cx.notify();
                            }))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(preset("n-p1", 1, cx))
                    .child(preset("n-p5", 5, cx))
                    .child(preset("n-p10", 10, cx))
                    .child(preset("n-p15", 15, cx))
                    .child(preset("n-p25", 25, cx))
                    .child(preset("n-p45", 45, cx))
                    .child(chip("n-sw", t("Stopwatch"), tm.mode == TimerMode::Stopwatch).on_click(cx.listener(|this, _, _, cx| {
                        this.timer = Timer { mode: TimerMode::Stopwatch, total: 0.0, acc: 0.0, since: Some(Instant::now()), done: false };
                        cx.notify();
                    }))),
            )
    }

    fn tasks_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _ = window;
        let open: Vec<Task> = self.tasks.iter().filter(|t| !t.done).cloned().collect();
        let done_n = self.tasks.len() - open.len();
        let field = self.task_field.clone();
        let rows = open.into_iter().take(5).map(|task| {
            let id = task.id;
            div()
                .id(("n-task", id as u64))
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(3.))
                .child(
                    div()
                        .id(("n-task-check", id as u64))
                        .size(px(15.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(rgb(MUTED))
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(OK)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(t) = this.tasks.iter_mut().find(|t| t.id == id) {
                                t.done = true;
                            }
                            save_tasks(&this.tasks);
                            cx.notify();
                        })),
                )
                .child(div().flex_1().text_size(px(12.5)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(task.text.clone())))
                .when(task.due > 0, |d| d.child(div().text_size(px(11.)).text_color(rgb(if task.due <= Clock.now() { REC } else { MUTED })).child(due_label(task.due))))
                .child(icon_button(("n-task-del", id as u64), "x", 11.).on_click(cx.listener(move |this, _, _, cx| {
                    this.tasks.retain(|t| t.id != id);
                    save_tasks(&this.tasks);
                    cx.notify();
                })))
        });
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .id("n-task-field")
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        if let Some(addr) = native::ns_window_addr(window) {
                            cx.spawn(async move |_| native::make_key(addr)).detach();
                        }
                    })
                    .child(field),
            )
            .children(rows)
            .when(done_n > 0, |d| {
                d.child(
                    div()
                        .id("n-task-clear")
                        .text_size(px(11.))
                        .text_color(rgb(FAINT))
                        .cursor_pointer()
                        .hover(|s| s.text_color(rgb(MUTED)))
                        .child(kinora_shell_core::trf!("Clear %d done", done_n))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tasks.retain(|t| !t.done);
                            save_tasks(&this.tasks);
                            cx.notify();
                        })),
                )
            })
    }

    fn toast_body(&self) -> Option<AnyElement> {
        let t = self.toast.as_ref()?;
        let frac = ((self.h.x - self.band()) / TOAST_H).clamp(0.0, 1.0);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .px(px(18.))
                .pt(px(4.))
                .opacity(frac)
                .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(if t.important { REC } else { FG })).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(t.title.clone())))
                .child(div().text_size(px(12.)).text_color(rgb(MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(t.text.clone())))
                .into_any_element(),
        )
    }
}

impl Render for NotchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.step(window);
        let (w, h, r) = (self.w.x.max(0.0), self.h.x.max(0.0), self.r.x.max(0.0));
        let show_body = self.open && self.open_frac() > 0.25;
        let body = if show_body { Some(self.body(window, cx)) } else { None };
        let toast = if !self.open && self.toast.is_some() { self.toast_body() } else { None };
        let band = self.band_row(cx);
        div().size_full().flex().flex_col().items_center().child(
            div()
                .id("notch")
                .flex_none()
                .w(px(w))
                .h(px(h))
                .bg(rgb(NOTCH_BG))
                .rounded_bl(px(r))
                .rounded_br(px(r))
                .overflow_hidden()
                .flex()
                .flex_col()
                .font_family(ui_font())
                .child(band)
                .children(toast)
                .children(body)
                .on_click(cx.listener(|this, _, _, cx| {
                    // A click on a toast while closed dismisses it.
                    if !this.open && this.toast.is_some() {
                        this.toast = None;
                        cx.notify();
                    }
                })),
        )
    }
}

/// "1.4 MB" style sizes.
fn kinora_files_size(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / 1073741824.0)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / 1048576.0)
    } else if b >= 1024 {
        format!("{:.0} KB", b as f64 / 1024.0)
    } else {
        format!("{b} B")
    }
}
