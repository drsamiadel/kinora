//! Downloads in the notch (`kinora-downloads`): what started silently (a suggestion's "Download
//! now" / "Download video", the browser extension, `kinora.exe --download`) and anything else
//! the download manager runs.
//!
//! Compact: a circular progress ring (accent; a spinning arc while no size is known) around a
//! download arrow, and "45%" ("3 files · 45%" for several, bytes-weighted,
//! [`kinora_downloads::quick::overall`]). Expanded: up to three rows (the wheel scrolls more):
//! name, ring, % / size, speed, time left, Pause / Resume and Cancel; finished ones offer "Show in
//! folder", failed ones "Try again" and dismiss; video pages being asked about (yt-dlp) spin, and
//! a failed one offers "Open Downloads". On completion: "Downloaded: name" with "Open" / "Show in
//! folder" for about six seconds (Settings › Downloads › notch toast), then the activity goes
//! idle. Failed downloads stay until dismissed.
//!
//! Data: the engine's snapshot, re-read when [`kinora_downloads::SIGNAL`] changes — a small
//! thread waits on it (no polling while idle) and posts at most twice a second (every 3 s during
//! a game, when the notch is hidden anyway). Commands go to the engine on short worker threads.

use std::collections::{HashMap, HashSet};
use std::f32::consts::{PI, TAU};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::time::Duration;

use kinora_downloads::quick::{self, Overall, Part, Probe};
use kinora_downloads::{engine, keys, Kind, Phase, Snapshot, Status};
use kinora_shell_core::gfx::{self, Align, Color};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{services, settings, tr, trf, util};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_OPEN, D2D_SIZE_F};
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::Vector2;

use crate::island::with;
use crate::view::*;

/// Download arrow (Segoe Fluent Icons).
const G_DOWNLOAD: &str = "\u{E896}";
const G_CHECK: &str = "\u{E73E}";
const G_ERROR: &str = "\u{E783}";
const G_PAUSE: &str = "\u{E769}";
const G_PLAY: &str = "\u{E768}";
const G_CLOSE: &str = "\u{E711}";
const G_FOLDER: &str = "\u{E838}";
const G_RETRY: &str = "\u{E72C}";
const RED: u32 = 0xFF6961;

/// A finished download stays this long (and the "Downloaded" notice with it).
const DONE_S: f64 = 6.0;
const EXP_W: f32 = 430.0;
const HEAD_H: f32 = 22.0;
const ROW_H: f32 = 46.0;
const ROWS: usize = 3;
const CHIPS_H: f32 = 28.0;
const GAP: f32 = 6.0;

const ID_HUB: i32 = 1;
const ID_OPEN: i32 = 2;
const ID_SHOW: i32 = 3;
// + row index
const ID_PAUSE: i32 = 100;
const ID_CANCEL: i32 = 200;
const ID_FOLDER: i32 = 300;
const ID_ROW_HUB: i32 = 400;

/// What a row shows.
#[derive(Clone)]
enum Row {
    Dl(Box<Snapshot>),
    Probe(Probe),
}

#[derive(Default)]
pub struct Downloads {
    started: bool,
    /// First snapshot taken (what runs at start does not peek).
    primed: bool,
    rows: Vec<Row>,
    /// Last status of every download seen.
    seen: HashMap<u64, Status>,
    /// Downloads that were queued / running while the notch ran.
    session: HashSet<u64>,
    /// When session downloads finished (`util::now`).
    done_at: HashMap<u64, f64>,
    /// Failed downloads the user dismissed.
    dismissed: HashSet<u64>,
    /// Probes already peeked for (new / failed).
    probe_seen: HashMap<u64, bool>,
    /// The current batch began (something pending after nothing was).
    batch_start: f64,
    was_pending: bool,
    /// "Downloaded: name": download id and until when.
    notice: Option<(u64, f64)>,
    scroll: usize,
    tick: TimerId,
    expire: TimerId,
    shown: bool,
    shown_exp: bool,
}

// ---- the change watcher ----------------------------------------------------------------------------

/// Bumped by every start / stop: a watcher of an older epoch ends.
static EPOCH: AtomicU64 = AtomicU64::new(0);

struct Unpark(std::thread::Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait for a future on this thread (the signal's future needs no executor).
fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = std::pin::pin!(f);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::park_timeout(Duration::from_secs(60));
    }
}

fn start_watcher() {
    let epoch = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    let _ = std::thread::Builder::new().name("kinora-notch-dl".into()).spawn(move || {
        let sig = &kinora_downloads::SIGNAL;
        let mut seen = sig.generation();
        loop {
            seen = block_on(sig.changed(seen));
            if EPOCH.load(Ordering::SeqCst) != epoch {
                return;
            }
            runtime::post(|| with(|n, c| n.acts.downloads.refresh(c)));
            // at most twice a second (the engine bumps about that often per download)
            let pause = if services::game_active() { 3000 } else { 500 };
            std::thread::sleep(Duration::from_millis(pause));
        }
    });
}

fn stop_watcher() {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    kinora_downloads::SIGNAL.bump();
}

// ---- texts -----------------------------------------------------------------------------------------

/// "12.3 MB".
fn fmt_size(b: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut x = b as f64;
    let mut i = 0;
    while x >= 1024.0 && i < U.len() - 1 {
        x /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} {}", tr(U[0]))
    } else {
        format!("{x:.1} {}", tr(U[i]))
    }
}

fn pct(f: f64) -> String {
    format!("{}%", (f * 100.0).floor().clamp(0.0, 100.0) as u32)
}

/// English error (`"message — detail"`) translated.
fn tr_error(e: &str) -> String {
    match e.split_once(" — ") {
        Some((m, d)) => format!("{} ({d})", tr(m)),
        None => tr(e),
    }
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map(|x| x.1).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(rest).to_owned()
}

fn name_of(s: &Snapshot) -> String {
    if !s.name.is_empty() {
        return s.name.clone();
    }
    kinora_downloads::naming::name_from_url(&s.url).unwrap_or_else(|| host_of(&s.url))
}

fn part(s: &Snapshot) -> Part {
    Part { status: s.status, size: s.size, done: s.done, speed: s.speed }
}

/// The second line of a download row.
fn detail(s: &Snapshot) -> String {
    let mut v: Vec<String> = Vec::new();
    if let Some((i, n)) = s.video.as_ref().and_then(|j| j.item) {
        v.push(trf!("video %d of %d", i, n));
    }
    match s.status {
        Status::Queued => v.push(tr("Queued")),
        Status::Paused => {
            v.push(tr("Paused"));
            if let Some(f) = s.fraction() {
                v.push(pct(f));
            }
        }
        Status::Completed => {
            v.push(tr("Completed"));
            v.push(fmt_size(s.size.unwrap_or(s.done).max(s.done)));
        }
        Status::Failed => v.push(s.error.as_deref().map(tr_error).unwrap_or_else(|| tr("Failed"))),
        Status::Canceled => v.push(tr("Canceled")),
        Status::Downloading => match s.phase {
            Phase::Connecting => v.push(tr("Connecting…")),
            Phase::Retrying { secs, attempt } => v.push(trf!("No connection, retrying in %d s (try %d)", secs, attempt)),
            Phase::Stopping => v.push(tr("Stopping…")),
            Phase::Finishing => v.push(tr("Finishing…")),
            Phase::Idle | Phase::Receiving => {
                match (s.fraction(), s.size) {
                    (Some(f), Some(t)) => {
                        v.push(pct(f));
                        v.push(trf!("%ls of %ls", fmt_size(s.done.min(t)), fmt_size(t)));
                    }
                    _ => v.push(fmt_size(s.done)),
                }
                if s.speed > 1.0 {
                    v.push(trf!("%ls/s", fmt_size(s.speed as u64)));
                }
                if let Some(e) = s.eta {
                    v.push(trf!("%ls left", crate::logic::fmt_dur(e as f64)));
                }
            }
        },
    }
    v.join("  ·  ")
}

// ---- the ring ----------------------------------------------------------------------------------------

fn pt(cx: f32, cy: f32, r: f32, a: f32) -> Vector2 {
    Vector2 { X: cx + r * a.cos(), Y: cy + r * a.sin() }
}

#[allow(clippy::too_many_arguments)]
/// An arc of a circle (`start` radians, 0 = 3 o'clock, clockwise; `frac` of a full turn), round
/// ends. A full turn draws the whole circle.
fn arc(v: &mut View, cx: f32, cy: f32, r: f32, thick: f32, start: f32, frac: f32, col: Color) {
    let frac = frac.clamp(0.0, 1.0);
    if frac <= 0.001 {
        return;
    }
    let rt = v.c.rt().clone();
    let Some(b) = v.c.brush(col) else { return };
    if frac >= 0.999 {
        let e = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
        unsafe { rt.DrawEllipse(&e, &b, thick, None::<&ID2D1StrokeStyle>) };
        return;
    }
    let Ok(f) = gfx::d2d() else { return };
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    let style = unsafe { f.CreateStrokeStyle(&props, None) }.ok();
    let Ok(path) = (unsafe { f.CreatePathGeometry() }) else { return };
    let Ok(sink) = (unsafe { path.Open() }) else { return };
    let end = start + frac * TAU;
    unsafe {
        sink.BeginFigure(pt(cx, cy, r, start), D2D1_FIGURE_BEGIN_HOLLOW);
        sink.AddArc(&D2D1_ARC_SEGMENT {
            point: pt(cx, cy, r, end),
            size: D2D_SIZE_F { width: r, height: r },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: if frac > 0.5 { D2D1_ARC_SIZE_LARGE } else { D2D1_ARC_SIZE_SMALL },
        });
        sink.EndFigure(D2D1_FIGURE_END_OPEN);
        if sink.Close().is_err() {
            return;
        }
    }
    let g: ID2D1Geometry = path.into();
    unsafe { rt.DrawGeometry(&g, &b, thick, style.as_ref()) };
}

#[allow(clippy::too_many_arguments)]
/// Progress ring: a faint track and the accent arc from 12 o'clock (`None`: a spinning arc).
fn ring(v: &mut View, cx: f32, cy: f32, r: f32, thick: f32, frac: Option<f32>, col: Color, a: f32) {
    let track = v.fill(a * 1.6);
    arc(v, cx, cy, r, thick, 0.0, 1.0, track);
    match frac {
        Some(f) => arc(v, cx, cy, r, thick, -PI / 2.0, f, col),
        None => {
            let t = (util::now() * 1.6).fract() as f32;
            arc(v, cx, cy, r, thick, -PI / 2.0 + t * TAU, 0.28, col);
        }
    }
}

// ---- the activity ------------------------------------------------------------------------------------

impl Downloads {
    /// The notch started: watch the engine.
    pub fn start(&mut self, c: &mut Ctl) {
        if self.started {
            return;
        }
        self.started = true;
        quick::set_presenter(true);
        start_watcher();
        // the engine loads its saved list on first use; read it off this thread's hot path
        runtime::defer(|| with(|n, c| n.acts.downloads.refresh(c)));
        c.update();
    }

    /// The notch is going away.
    pub fn stop(&mut self) {
        if !self.started {
            return;
        }
        self.started = false;
        quick::set_presenter(false);
        stop_watcher();
        runtime::cancel(std::mem::take(&mut self.tick));
        runtime::cancel(std::mem::take(&mut self.expire));
    }

    fn toast_on() -> bool {
        settings::get_bool(keys::TOAST, true)
    }

    /// Re-read the engine (the watcher posts this when something changed).
    pub fn refresh(&mut self, c: &mut Ctl) {
        if !self.started {
            return;
        }
        let list = engine().list();
        let probes = quick::probes();
        let now = util::now();
        let primed = self.primed;
        let mut peek = 0u32;
        let ids: HashSet<u64> = list.iter().map(|s| s.id).collect();
        for s in &list {
            let prev = self.seen.insert(s.id, s.status);
            // queued / running now, or new in the list since the notch started (a small file
            // can be complete before the first look)
            let fresh = s.status.is_active() || (prev.is_none() && primed);
            if fresh && self.session.insert(s.id) && primed {
                peek = peek.max(3500); // a new download started
            }
            if !self.session.contains(&s.id) {
                continue;
            }
            if prev != Some(s.status) {
                match s.status {
                    Status::Completed => {
                        self.done_at.insert(s.id, now);
                        if Self::toast_on() && !services::dnd_active() {
                            self.notice = Some((s.id, now + DONE_S));
                            peek = peek.max((DONE_S * 1000.0) as u32);
                        }
                    }
                    Status::Failed => {
                        self.dismissed.remove(&s.id);
                        peek = peek.max(5000);
                    }
                    _ => {}
                }
            }
        }
        // forget what left the list
        self.seen.retain(|id, _| ids.contains(id));
        self.session.retain(|id| ids.contains(id));
        self.done_at.retain(|id, _| ids.contains(id));
        self.dismissed.retain(|id| ids.contains(id));
        for p in &probes {
            let failed = p.error.is_some();
            match self.probe_seen.insert(p.id, failed) {
                None if primed => peek = peek.max(if failed { 5000 } else { 3500 }),
                Some(false) if failed => peek = peek.max(5000),
                _ => {}
            }
        }
        self.probe_seen.retain(|id, _| probes.iter().any(|p| p.id == *id));
        self.primed = true;
        self.build(list, probes, now);
        if peek > 0 && !self.rows.is_empty() && !self.shown_exp {
            c.peek(Act::Downloads, peek);
        }
        self.schedule_expire(now);
        self.schedule_tick();
        c.update();
        c.redraw();
    }

    /// Rebuild the rows from the last data (expiry of finished ones).
    fn recompute(&mut self, c: &mut Ctl) {
        let list: Vec<Snapshot> = self.rows.iter().filter_map(|r| if let Row::Dl(s) = r { Some((**s).clone()) } else { None }).collect();
        let probes: Vec<Probe> = self.rows.iter().filter_map(|r| if let Row::Probe(p) = r { Some(p.clone()) } else { None }).collect();
        let now = util::now();
        self.build(list, probes, now);
        self.schedule_expire(now);
        self.schedule_tick();
        c.update();
        c.redraw();
    }

    fn build(&mut self, list: Vec<Snapshot>, probes: Vec<Probe>, now: f64) {
        let pending = list.iter().any(|s| self.session.contains(&s.id) && matches!(s.status, Status::Queued | Status::Downloading | Status::Paused)) || probes.iter().any(|p| p.error.is_none());
        if pending && !self.was_pending {
            self.batch_start = now;
        }
        self.was_pending = pending;
        if self.notice.is_some_and(|(_, until)| now >= until) {
            self.notice = None;
        }
        let linger = Self::toast_on();
        let mut rows: Vec<(u8, Row)> = Vec::new();
        for s in list {
            if !self.session.contains(&s.id) {
                continue;
            }
            let rank = match s.status {
                Status::Downloading => 0,
                Status::Queued | Status::Paused => 1,
                Status::Failed if !self.dismissed.contains(&s.id) => 2,
                Status::Completed => {
                    let at = self.done_at.get(&s.id).copied().unwrap_or(0.0);
                    let keep = at > 0.0 && at >= self.batch_start - 0.5 && (pending || (linger && now - at < DONE_S));
                    if !keep {
                        continue;
                    }
                    3
                }
                _ => continue,
            };
            rows.push((rank, Row::Dl(Box::new(s))));
        }
        for p in probes {
            rows.push((if p.error.is_some() { 2 } else { 0 }, Row::Probe(p)));
        }
        rows.sort_by_key(|r| r.0);
        self.rows = rows.into_iter().map(|r| r.1).collect();
        if let Some((id, _)) = self.notice {
            if !self.rows.iter().any(|r| matches!(r, Row::Dl(s) if s.id == id)) {
                self.notice = None;
            }
        }
        self.scroll = self.scroll.min(self.rows.len().saturating_sub(ROWS));
    }

    fn pending_count(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| match r {
                Row::Dl(s) => matches!(s.status, Status::Queued | Status::Downloading | Status::Paused),
                Row::Probe(p) => p.error.is_none(),
            })
            .count()
    }

    /// Finished rows and the notice leave by themselves.
    fn schedule_expire(&mut self, now: f64) {
        runtime::cancel(std::mem::take(&mut self.expire));
        let mut next: Option<f64> = self.notice.map(|n| n.1);
        if self.pending_count() == 0 {
            for r in &self.rows {
                if let Row::Dl(s) = r {
                    if let Some(at) = self.done_at.get(&s.id).filter(|_| s.status == Status::Completed) {
                        let t = at + DONE_S;
                        next = Some(next.map_or(t, |n: f64| n.min(t)));
                    }
                }
            }
        }
        if let Some(t) = next {
            let ms = (((t - now).max(0.05)) * 1000.0) as u32 + 30;
            self.expire = runtime::after(ms, || {
                with(|n, c| {
                    n.acts.downloads.expire = TimerId(0);
                    n.acts.downloads.recompute(c);
                })
            });
        }
    }

    /// Something spins on screen: redraw about 20 times a second while shown.
    fn spinning(&self) -> bool {
        if !self.shown {
            return false;
        }
        if self.shown_exp {
            self.visible_rows().iter().any(|r| match r {
                Row::Dl(s) => s.status == Status::Downloading && s.fraction().is_none(),
                Row::Probe(p) => p.error.is_none(),
            })
        } else {
            self.notice_row().is_none() && self.pending_count() > 0 && self.total().fraction.is_none()
        }
    }

    fn schedule_tick(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        if !self.spinning() {
            return;
        }
        self.tick = runtime::after(50, || {
            with(|n, c| {
                n.acts.downloads.tick = TimerId(0);
                c.redraw();
                n.acts.downloads.schedule_tick();
            })
        });
    }

    fn total(&self) -> Overall {
        let parts: Vec<Part> = self.rows.iter().filter_map(|r| if let Row::Dl(s) = r { Some(part(s)) } else { None }).collect();
        let mut o = quick::overall(&parts);
        o.pending += self.rows.iter().filter(|r| matches!(r, Row::Probe(p) if p.error.is_none())).count();
        o
    }

    fn visible_rows(&self) -> Vec<Row> {
        self.rows.iter().skip(self.scroll).take(ROWS).cloned().collect()
    }

    /// The finished download of the "Downloaded" notice.
    fn notice_row(&self) -> Option<&Snapshot> {
        let (id, _) = self.notice?;
        self.rows.iter().find_map(|r| match r {
            Row::Dl(s) if s.id == id => Some(&**s),
            _ => None,
        })
    }

    fn failed_only(&self) -> bool {
        self.pending_count() == 0
            && self.rows.iter().any(|r| match r {
                Row::Dl(s) => s.status == Status::Failed,
                Row::Probe(p) => p.error.is_some(),
            })
    }

    /// Compact text: "45%", "3 files · 45%", "12.3 MB", "Downloaded: name", …
    fn compact_text(&self) -> String {
        if self.pending_count() == 0 {
            if let Some(s) = self.notice_row() {
                return trf!("Downloaded: %ls", name_of(s));
            }
            if self.failed_only() {
                return tr("Download failed");
            }
            return tr("Downloads complete");
        }
        let o = self.total();
        let probing_only = self.rows.iter().all(|r| matches!(r, Row::Probe(_)));
        let val = match o.fraction {
            Some(f) => pct(f),
            None if probing_only => tr("Getting video info…"),
            None if o.done > 0 => fmt_size(o.done),
            None => tr("Starting…"),
        };
        if o.pending > 1 {
            trf!("%d files · %ls", o.pending, val)
        } else {
            val
        }
    }

    // ---- commands ----

    fn row(&self, i: usize) -> Option<Row> {
        self.rows.get(i).cloned()
    }

    fn act(&mut self, c: &mut Ctl, id: i32) {
        match id {
            ID_HUB => services::open_tool("downloads"),
            ID_OPEN | ID_SHOW => {
                if let Some(p) = self.notice_row().and_then(|s| s.path.clone()) {
                    let open = id == ID_OPEN;
                    std::thread::spawn(move || {
                        if open {
                            util::open(&p.to_string_lossy(), "", false);
                        } else {
                            util::reveal(&p);
                        }
                    });
                }
                self.notice = None;
                self.recompute(c);
            }
            _ => {
                let (kind, i) = (id / 100 * 100, (id % 100) as usize);
                let Some(r) = self.row(i) else { return };
                match (kind, r) {
                    (ID_PAUSE, Row::Dl(s)) => {
                        let id = s.id;
                        match s.status {
                            Status::Queued | Status::Downloading => std::thread::spawn(move || engine().pause(id)),
                            _ => std::thread::spawn(move || engine().resume(id)),
                        };
                    }
                    (ID_CANCEL, Row::Dl(s)) => {
                        if s.status == Status::Failed {
                            self.dismissed.insert(s.id);
                            self.recompute(c);
                        } else {
                            let id = s.id;
                            std::thread::spawn(move || engine().cancel(id));
                        }
                    }
                    (ID_CANCEL, Row::Probe(p)) => quick::dismiss_probe(p.id),
                    (ID_FOLDER, Row::Dl(s)) => {
                        let p = s.path.clone().unwrap_or_else(|| s.dir.clone());
                        std::thread::spawn(move || util::reveal(&p));
                    }
                    (ID_ROW_HUB, Row::Probe(p)) => {
                        // the Downloads page with this page in "Download video" (retry, quality, …)
                        services::open_tool(&format!("{}{}", kinora_downloads::VIDEO_PREFIX, p.url));
                        quick::dismiss_probe(p.id);
                    }
                    _ => {}
                }
            }
        }
    }

    // ---- painting ----

    fn paint_row(&mut self, v: &mut View, r: Rect, row: &Row, i: usize, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        let ac = v.accent(a);
        let red = gfx::rgba(RED, a);
        let i = i as i32;
        // ring with the state glyph
        let (cx, cy, rad) = (r.left + 17.0, (r.top + r.bottom) / 2.0, 13.0);
        let cxm = if v.rtl() { r.right - (cx - r.left) } else { cx };
        let gr = rc(cxm - 13.0, cy - 13.0, cxm + 13.0, cy + 13.0);
        let (name, line, failed) = match row {
            Row::Dl(s) => {
                match s.status {
                    Status::Completed => {
                        v.dot(cxm, cy, rad + 1.5, ac);
                        let t = v.accent_text(a);
                        v.icon(G_CHECK, gr, t, 12.0);
                    }
                    Status::Failed => {
                        ring(v, cxm, cy, rad, 2.5, Some(0.0), red, a);
                        v.icon(G_ERROR, gr, red, 12.0);
                    }
                    Status::Paused => {
                        let f = s.fraction().unwrap_or(0.0) as f32;
                        let col = v.dim(a);
                        ring(v, cxm, cy, rad, 2.5, Some(f), col, a);
                        v.icon(G_PAUSE, gr, dim, 10.0);
                    }
                    _ => {
                        let f = if s.status == Status::Queued { Some(0.0) } else { s.fraction().map(|f| f as f32) };
                        ring(v, cxm, cy, rad, 2.5, f, ac, a);
                        v.icon(G_DOWNLOAD, gr, fg, 11.0);
                    }
                }
                (name_of(s), detail(s), s.status == Status::Failed)
            }
            Row::Probe(p) => {
                match &p.error {
                    None => {
                        ring(v, cxm, cy, rad, 2.5, None, ac, a);
                        v.icon(G_DOWNLOAD, gr, fg, 11.0);
                    }
                    Some(_) => {
                        ring(v, cxm, cy, rad, 2.5, Some(0.0), red, a);
                        v.icon(G_ERROR, gr, red, 12.0);
                    }
                }
                let line = match &p.error {
                    None => tr("Getting video info…"),
                    Some(e) => tr_error(e),
                };
                (host_of(&p.url), line, p.error.is_some())
            }
        };
        // buttons (right side), from the edge inwards
        let mut bx = r.right;
        let btn = |v: &mut View, bx: &mut f32, id: i32, g: &str| {
            let b = v.mir(rc(*bx - 28.0, cy - 14.0, *bx, cy + 14.0), r);
            v.button(id, b, g, 11.0, a, false);
            *bx -= 32.0;
        };
        match row {
            Row::Dl(s) => match s.status {
                Status::Queued | Status::Downloading => {
                    btn(v, &mut bx, ID_CANCEL + i, G_CLOSE);
                    btn(v, &mut bx, ID_PAUSE + i, G_PAUSE);
                }
                Status::Paused => {
                    btn(v, &mut bx, ID_CANCEL + i, G_CLOSE);
                    btn(v, &mut bx, ID_PAUSE + i, G_PLAY);
                }
                Status::Failed => {
                    btn(v, &mut bx, ID_CANCEL + i, G_CLOSE);
                    btn(v, &mut bx, ID_PAUSE + i, G_RETRY);
                }
                Status::Completed => btn(v, &mut bx, ID_FOLDER + i, G_FOLDER),
                Status::Canceled => {}
            },
            Row::Probe(p) => {
                btn(v, &mut bx, ID_CANCEL + i, G_CLOSE);
                if p.error.is_some() {
                    let label = tr("Open Downloads");
                    let w = text_width(&label, 12.0, false) + 28.0;
                    let b = v.mir(rc(bx - w, cy - 13.0, bx, cy + 13.0), r);
                    v.chip(ID_ROW_HUB + i, b, None, &label, a, true);
                    bx -= w + 4.0;
                }
            }
        }
        let tx0 = r.left + 40.0;
        let tx1 = bx - 6.0;
        v.label_b(&name, v.mir(rc(tx0, r.top + 4.0, tx1, r.top + 23.0), r), fg, 12.5);
        let col = if failed { red } else { dim };
        v.label(&line, v.mir(rc(tx0, r.top + 23.0, tx1, r.bottom - 4.0), r), col, 11.0);
    }
}

impl Activity for Downloads {
    fn active(&self) -> bool {
        self.started && !self.rows.is_empty()
    }
    fn compact_width(&self) -> f32 {
        let t = self.compact_text();
        let w = if self.pending_count() > 0 { num_width(&t, 12.0, true) } else { text_width(&t, 12.0, true) };
        (w + 40.0).clamp(84.0, 300.0)
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let cy = (r.top + r.bottom) / 2.0;
        let rad = ((r.bottom - r.top) / 2.0 - 4.0).clamp(6.0, 10.0);
        let cx = r.left + rad + 2.0;
        let cxm = if v.rtl() { r.right - (cx - r.left) } else { cx };
        let gr = rc(cxm - rad, cy - rad, cxm + rad, cy + rad);
        let (fg, ac) = (v.fg(a), v.accent(a));
        if self.pending_count() == 0 && self.notice_row().is_some() {
            v.dot(cxm, cy, rad + 1.0, ac);
            let t = v.accent_text(a);
            v.icon(G_CHECK, gr, t, 9.0);
        } else if self.failed_only() {
            let red = gfx::rgba(RED, a);
            v.icon(G_ERROR, gr, red, 12.0);
        } else {
            let o = self.total();
            let f = if self.pending_count() == 0 { Some(1.0) } else { o.fraction.map(|f| f as f32) };
            ring(v, cxm, cy, rad, 2.2, f, ac, a);
            v.icon(G_DOWNLOAD, gr, fg, 8.5);
        }
        let t = self.compact_text();
        v.label_b(&t, v.mir(rc(cx + rad + 8.0, r.top, r.right, r.bottom), r), fg, 12.0);
    }
    fn expanded_size(&self) -> (f32, f32) {
        let n = self.rows.len().clamp(1, ROWS) as f32;
        (EXP_W, HEAD_H + GAP + n * ROW_H + GAP + CHIPS_H)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        // header: "Downloads" and the overall progress
        let o = self.total();
        v.label_b(&tr("Downloads"), v.mir(rc(r.left + 2.0, r.top, r.right, r.top + HEAD_H), r), fg, 14.0);
        let mut summary = if o.pending > 0 {
            let val = o.fraction.map(pct).unwrap_or_else(|| fmt_size(o.done));
            if o.pending > 1 {
                trf!("%d files · %ls", o.pending, val)
            } else {
                val
            }
        } else {
            String::new()
        };
        if o.pending > 0 && o.speed > 1.0 {
            summary = format!("{summary}  ·  {}", trf!("%ls/s", fmt_size(o.speed as u64)));
        }
        if self.rows.len() > ROWS {
            let more = format!("{}–{} / {}", self.scroll + 1, (self.scroll + ROWS).min(self.rows.len()), self.rows.len());
            summary = if summary.is_empty() { more } else { format!("{summary}  ·  {more}") };
        }
        let al = if v.rtl() { Align::Leading } else { Align::Trailing };
        let sr = v.mir(rc(r.left + 120.0, r.top, r.right - 2.0, r.top + HEAD_H), r);
        v.label_ex(&summary, sr, dim, 11.5, false, al, false);
        // rows
        let mut y = r.top + HEAD_H + GAP;
        let rows = self.visible_rows();
        for (k, row) in rows.iter().enumerate() {
            let rr = rc(r.left, y, r.right, y + ROW_H);
            if k > 0 {
                let line = v.fill(a * 0.6);
                v.fill_round(rc(r.left + 40.0, y, r.right, y + 1.0), 0.0, line);
            }
            self.paint_row(v, rr, row, self.scroll + k, a);
            y += ROW_H;
        }
        // bottom: Open / Show in folder for the notice, "Open Downloads"
        let (y0, y1) = (r.bottom - CHIPS_H, r.bottom);
        let mut bx = r.left;
        let mut chips: Vec<(i32, &str, String, bool)> = Vec::new();
        if self.notice_row().is_some_and(|s| s.path.is_some()) {
            chips.push((ID_OPEN, "\u{E8E5}", tr("Open"), true));
            chips.push((ID_SHOW, G_FOLDER, tr("Show in folder"), false));
        }
        chips.push((ID_HUB, G_DOWNLOAD, tr("Open Downloads"), chips.is_empty()));
        for (id, g, label, accent) in chips {
            let w = text_width(&label, 12.0, false) + 44.0;
            let br = v.mir(rc(bx, y0, bx + w, y1), r);
            v.chip(id, br, Some(g), &label, a, accent);
            bx += w + 8.0;
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        self.act(c, id);
        c.redraw();
    }
    fn on_wheel(&mut self, c: &mut Ctl, _id: i32, delta: f32) -> bool {
        if !self.shown_exp || self.rows.len() <= ROWS {
            return false;
        }
        let max = self.rows.len() - ROWS;
        self.scroll = if delta > 0.0 { self.scroll.saturating_sub(1) } else { (self.scroll + 1).min(max) };
        self.schedule_tick();
        c.redraw();
        true
    }
    fn on_show(&mut self, _c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown = shown;
        self.shown_exp = shown && expanded;
        self.schedule_tick();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(pct(0.456), "45%");
        assert_eq!(pct(1.2), "100%");
        assert_eq!(fmt_size(512), "512 B");
        assert_eq!(fmt_size(1536), "1.5 KB");
        assert_eq!(host_of("https://www.youtube.com/watch?v=x"), "www.youtube.com");
        assert_eq!(tr_error("Connection problem — timed out"), "Connection problem (timed out)");
    }
}
