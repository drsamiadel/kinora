//! "Now playing" through the Windows Global System Media Transport Controls
//! (`Windows.Media.Control`, from the `windows` crate).
//!
//! Every WinRT object lives on one worker thread (MTA) that sleeps on a channel: GSMTC events
//! only send a message to it, it refreshes and posts a plain-data [`Snap`] to the shell thread.
//! The shell side never touches a WinRT pointer, and the worker never touches notch state.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender};
use kinora_shell_core::gfx::Align;
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{settings, shell, util};
use windows::core::Interface;
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager};
use windows::Storage::Streams::{DataReader, IInputStream};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows_future::IAsyncOperation;

use crate::island::with;
use crate::logic::fmt_dur;
use crate::view::*;

static GEN: AtomicU32 = AtomicU32::new(0);
const MAX_ART: u64 = 8 * 1024 * 1024;

enum Msg {
    Session,
    Props,
    Playback,
    Timeline,
    Play,
    Pause,
    Next,
    Prev,
    Seek(f64),
    Stop,
}

/// Plain-data update from the worker.
#[derive(Default)]
struct Snap {
    /// New session (reset everything).
    session: Option<String>,
    props: Option<(String, String, String)>,
    /// Artwork for `props` (only when it changed).
    art: Option<Arc<Vec<u8>>>,
    playback: Option<Playback>,
    /// (start, end, position) seconds, position already advanced to "now".
    timeline: Option<(f64, f64, f64)>,
    /// No session any more.
    gone: bool,
}

#[derive(Clone, Copy, Default)]
struct Playback {
    status: i32,
    can_play: bool,
    can_pause: bool,
    can_next: bool,
    can_prev: bool,
    can_seek: bool,
}

/// Now-playing state (shell thread).
#[derive(Default)]
pub struct Media {
    tx: Option<Sender<Msg>>,
    has_session: bool,
    title: String,
    artist: String,
    album: String,
    aumid: String,
    app_name: String,
    pb: Playback,
    start: f64,
    end: f64,
    pos: f64,
    pos_at: f64,
    art: Option<Arc<Vec<u8>>>,
    art_ver: u32,
    art_key: String,
    seek_preview: Option<f32>,
    tick: TimerId,
    shown: bool,
    shown_exp: bool,
}

impl Media {
    pub fn start(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = crossbeam_channel::unbounded();
        let tx2 = tx.clone();
        let ok = std::thread::Builder::new().name("kinora-notch-media".into()).spawn(move || worker(rx, tx2, gen)).is_ok();
        if ok {
            self.tx = Some(tx);
        }
    }

    pub fn stop(&mut self) {
        if let Some(tx) = self.tx.take() {
            GEN.fetch_add(1, Ordering::SeqCst);
            let _ = tx.send(Msg::Stop);
        }
        runtime::cancel(std::mem::take(&mut self.tick));
        let (shown, exp) = (self.shown, self.shown_exp);
        *self = Media { shown, shown_exp: exp, ..Media::default() };
    }

    fn send(&self, m: Msg) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(m);
        }
    }

    fn playing(&self) -> bool {
        self.pb.status == 4
    }

    fn position(&self) -> f64 {
        let mut p = self.pos;
        if self.playing() {
            p += util::now() - self.pos_at;
        }
        if self.end - self.start > 0.0 {
            p = p.clamp(self.start, self.end);
        }
        p
    }

    fn apply(&mut self, s: Snap, c: &mut Ctl) {
        if s.gone {
            self.has_session = false;
        }
        if let Some(aumid) = s.session {
            self.has_session = true;
            self.title.clear();
            self.artist.clear();
            self.album.clear();
            self.pb = Playback::default();
            self.start = 0.0;
            self.end = 0.0;
            self.pos = 0.0;
            self.art = None;
            self.art_ver += 1;
            self.app_name = source_name(&aumid);
            self.aumid = aumid;
        }
        if let Some((t, a, al)) = s.props {
            if (&t, &a, &al) != (&self.title, &self.artist, &self.album) {
                self.art = None;
                self.art_ver += 1;
            }
            self.title = t;
            self.artist = a;
            self.album = al;
        }
        if let Some(art) = s.art {
            self.art = Some(art);
            self.art_ver += 1;
        }
        if let Some(pb) = s.playback {
            if self.playing() && pb.status != 4 {
                self.pos = self.position(); // freeze the extrapolated position
            }
            self.pos_at = util::now();
            self.pb = pb;
        }
        if let Some((st, en, p)) = s.timeline {
            self.start = st;
            self.end = en;
            self.pos = p;
            self.pos_at = util::now();
        }
        c.update();
        c.redraw();
    }

    fn schedule(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick));
        if !self.shown || !self.playing() {
            return;
        }
        // Expanded: advance the seek bar twice a second. Compact: animate the bars at ~8 fps.
        self.tick = runtime::after(if self.shown_exp { 500 } else { 125 }, || {
            with(|n, c| {
                n.acts.media.tick = TimerId(0);
                c.redraw();
                n.acts.media.schedule();
            })
        });
    }

    fn art_or_glyph(&mut self, v: &mut View, r: Rect, rad: f32, a: f32, gsize: f32) {
        let key = format!("media:art:{}", self.art_ver);
        if key != self.art_key {
            if !self.art_key.is_empty() {
                v.c.surface().drop_bitmap(&self.art_key);
            }
            self.art_key = key.clone();
        }
        let bmp = self.art.as_ref().and_then(|b| v.c.bitmap_from_bytes(&key, b, 192));
        match bmp {
            Some(b) => v.image(&b, r, rad, a),
            None => {
                let (f, d) = (v.fill(a * 1.4), v.dim(a));
                v.fill_round(r, rad, f);
                v.icon("\u{E8D6}", r, d, gsize);
            }
        }
    }

    fn activate_source(&self) {
        let id = self.aumid.to_lowercase();
        if id.is_empty() {
            return;
        }
        let title = self.title.to_lowercase();
        let (mut exact, mut by_exe, mut by_title) = (None, None, None);
        for w in shell::windows() {
            let app = w.app_id.to_lowercase();
            let exe = w.exe.to_lowercase();
            let base = exe.rsplit('\\').next().unwrap_or(&exe).to_owned();
            let stem = base.rsplit_once('.').map(|(s, _)| s.to_owned()).unwrap_or_else(|| base.clone());
            if exact.is_none() && app == id {
                exact = Some(w.hwnd);
            }
            if by_exe.is_none() && !stem.is_empty() && (base == id || stem == id || id.contains(&stem)) {
                by_exe = Some(w.hwnd);
            }
            if by_title.is_none() && title.chars().count() > 2 && w.title.to_lowercase().contains(&title) {
                by_title = Some(w.hwnd);
            }
        }
        if let Some(h) = exact.or(by_exe).or(by_title) {
            shell::activate(h);
        } else if self.aumid.contains('!') {
            shell::launch(&self.aumid, "", false);
        }
    }
}

fn source_name(aumid: &str) -> String {
    if aumid.is_empty() {
        return String::new();
    }
    let id = aumid.to_lowercase();
    if let Some(w) = shell::windows().into_iter().find(|w| w.app_id.to_lowercase() == id) {
        return shell::display_name_for(&w.app_id);
    }
    let n = shell::display_name_for(aumid);
    if !n.is_empty() && n != aumid {
        return n;
    }
    let s = aumid.rsplit('!').next().unwrap_or(aumid);
    s.strip_suffix(".exe").or_else(|| s.strip_suffix(".EXE")).unwrap_or(s).to_owned()
}

impl Activity for Media {
    fn active(&self) -> bool {
        self.tx.is_some()
            && settings::get_bool("notch.media", true)
            && self.has_session
            && !self.title.is_empty()
            && matches!(self.pb.status, 1 | 2 | 4 | 5)
    }
    fn compact_width(&self) -> f32 {
        270.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.tick.0 == 0 {
            self.schedule(); // playback may have resumed while shown
        }
        let cy = (r.top + r.bottom) / 2.0;
        self.art_or_glyph(v, v.mir(rc(r.left, cy - 10.0, r.left + 20.0, cy + 10.0), r), 5.0, a, 11.0);
        let fg = v.fg(a);
        v.label(&self.title.clone(), v.mir(rc(r.left + 28.0, r.top, r.right - 30.0, r.bottom), r), fg, 12.0);
        // Equaliser bars (animated while playing).
        let t = util::now() as f32;
        let col = if self.playing() { v.accent(a) } else { v.faint(a) };
        for i in 0..4 {
            let fi = i as f32;
            let hgt = if self.playing() { 4.0 + 8.0 * (0.5 + 0.5 * (t * (5.1 + fi * 1.7) + fi * 1.3).sin()) } else { 3.0 };
            let x = r.right - 22.0 + fi * 5.5;
            v.fill_round(v.mir(rc(x, cy - hgt / 2.0, x + 3.0, cy + hgt / 2.0), r), 1.5, col);
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        (430.0, 150.0)
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if self.tick.0 == 0 {
            self.schedule();
        }
        let ar = v.mir(rc(r.left, r.top, r.left + 72.0, r.top + 72.0), r);
        v.region(10, ar, Hit::Button);
        let k = if v.hover(ar) { 0.85 } else { 1.0 };
        self.art_or_glyph(v, ar, 12.0, a * k, 26.0);
        let x = r.left + 86.0;
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        v.label_b(&self.title.clone(), v.mir(rc(x, r.top, r.right - 20.0, r.top + 22.0), r), fg, 15.0);
        let mut sub = self.artist.clone();
        if !self.app_name.is_empty() {
            if !sub.is_empty() {
                sub.push_str("  ·  ");
            }
            sub.push_str(&self.app_name);
        }
        v.label(&sub, v.mir(rc(x, r.top + 22.0, r.right - 4.0, r.top + 40.0), r), dim, 12.0);
        // Controls.
        let cy = r.top + 46.0;
        let mut bx = x;
        if self.pb.can_prev {
            v.button(12, v.mir(rc(bx, cy, bx + 30.0, cy + 28.0), r), "\u{E892}", 13.0, a, false);
        }
        bx += 36.0;
        v.button(13, v.mir(rc(bx, cy - 2.0, bx + 34.0, cy + 30.0), r), if self.playing() { "\u{E769}" } else { "\u{E768}" }, 16.0, a, true);
        bx += 40.0;
        if self.pb.can_next {
            v.button(14, v.mir(rc(bx, cy, bx + 30.0, cy + 28.0), r), "\u{E893}", 13.0, a, false);
        }
        // Seek bar.
        let len = self.end - self.start;
        let sy = r.top + 84.0;
        if len > 0.5 {
            let p = self.position() - self.start;
            let frac = self.seek_preview.unwrap_or((p / len) as f32);
            let shown = self.seek_preview.map(|f| f as f64 * len).unwrap_or(p);
            v.label(&fmt_dur(shown), v.mir(rc(r.left, sy, r.left + 44.0, sy + 22.0), r), faint, 10.0);
            v.label_ex(&format!("-{}", fmt_dur(len - shown)), v.mir(rc(r.right - 48.0, sy, r.right, sy + 22.0), r), faint, 10.0, false, Align::Trailing, false);
            let sr = v.mir(rc(r.left + 48.0, sy, r.right - 52.0, sy + 22.0), r);
            if self.pb.can_seek {
                let white = v.fg(1.0);
                v.slider(11, sr, frac, a, white);
            } else {
                let cyy = (sr.top + sr.bottom) / 2.0;
                v.progress(rc(sr.left, cyy - 2.0, sr.right, cyy + 2.0), frac, a, dim);
            }
        }
    }
    fn on_action(&mut self, _c: &mut Ctl, id: i32) {
        match id {
            10 => self.activate_source(),
            12 => self.send(Msg::Prev),
            13 => self.send(if self.playing() { Msg::Pause } else { Msg::Play }),
            14 => self.send(Msg::Next),
            _ => {}
        }
    }
    fn on_slider(&mut self, c: &mut Ctl, id: i32, frac: f32, done: bool) {
        if id != 11 {
            return;
        }
        self.seek_preview = Some(frac);
        if done {
            let len = self.end - self.start;
            if len > 0.0 {
                let target = self.start + frac as f64 * len;
                self.send(Msg::Seek(target));
                self.pos = target;
                self.pos_at = util::now();
            }
            self.seek_preview = None;
        }
        c.redraw();
    }
    fn on_show(&mut self, _c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown = shown;
        self.shown_exp = expanded;
        self.schedule();
    }
}

// ---- worker ------------------------------------------------------------------------------------

fn post(gen: u32, s: Snap) {
    runtime::post(move || {
        if GEN.load(Ordering::SeqCst) == gen {
            with(move |n, c| n.acts.media.apply(s, c));
        }
    });
}

struct Bound {
    s: Session,
    tokens: [i64; 3],
}

fn unbind(b: Option<Bound>) {
    if let Some(b) = b {
        let _ = b.s.RemoveMediaPropertiesChanged(b.tokens[0]);
        let _ = b.s.RemovePlaybackInfoChanged(b.tokens[1]);
        let _ = b.s.RemoveTimelinePropertiesChanged(b.tokens[2]);
    }
}

fn read_playback(s: &Session) -> Option<Playback> {
    let pi = s.GetPlaybackInfo().ok()?;
    let mut pb = Playback { status: pi.PlaybackStatus().map(|x| x.0).unwrap_or(0), ..Default::default() };
    if let Ok(c) = pi.Controls() {
        pb.can_play = c.IsPlayEnabled().unwrap_or(false);
        pb.can_pause = c.IsPauseEnabled().unwrap_or(false);
        pb.can_next = c.IsNextEnabled().unwrap_or(false);
        pb.can_prev = c.IsPreviousEnabled().unwrap_or(false);
        pb.can_seek = c.IsPlaybackPositionEnabled().unwrap_or(false);
    }
    Some(pb)
}

fn read_timeline(s: &Session, playing: bool) -> Option<(f64, f64, f64)> {
    let t = s.GetTimelineProperties().ok()?;
    let secs = |d: windows::Foundation::TimeSpan| d.Duration as f64 / 1e7;
    let start = t.StartTime().map(secs).unwrap_or(0.0);
    let end = t.EndTime().map(secs).unwrap_or(0.0);
    let mut pos = t.Position().map(secs).unwrap_or(0.0);
    if playing {
        if let Ok(u) = t.LastUpdatedTime() {
            let age = (crate::sys::filetime_now() - u.UniversalTime) as f64 / 1e7;
            if age > 0.0 && age < 6.0 * 3600.0 {
                pos += age;
            }
        }
    }
    Some((start, end, pos))
}

fn read_art(p: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<Vec<u8>> {
    let r = p.Thumbnail().ok()?;
    let stream = r.OpenReadAsync().ok()?.join().ok()?;
    let size = stream.Size().ok()?.min(MAX_ART);
    if size == 0 {
        return None;
    }
    let input: IInputStream = stream.cast().ok()?;
    let reader = DataReader::CreateDataReader(&input).ok()?;
    let op: IAsyncOperation<u32> = reader.LoadAsync(size as u32).ok()?.cast().ok()?;
    let got = op.join().ok()? as usize;
    let mut buf = vec![0u8; got];
    reader.ReadBytes(&mut buf).ok()?;
    Some(buf)
}

/// Is this media session Kinora itself (the Quran player's System Media Transport Controls)?
fn is_own_session(s: &Session) -> bool {
    let id = s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default();
    is_own_aumid(&id)
}

/// An unpackaged app's session id is its exe name (or explicit AppUserModelID).
fn is_own_aumid(id: &str) -> bool {
    let id = id.to_lowercase();
    let exe = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase())).unwrap_or_default();
    (!exe.is_empty() && (id == exe || id.ends_with(&format!("\\{exe}")))) || id == "kinora" || id == "kinora.exe" || id.starts_with("kinora.")
}

fn worker(rx: Receiver<Msg>, tx: Sender<Msg>, gen: u32) {
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    run_worker(&rx, &tx, gen);
    if com {
        unsafe { CoUninitialize() };
    }
}

fn run_worker(rx: &Receiver<Msg>, tx: &Sender<Msg>, gen: u32) {
    let mgr = match Manager::RequestAsync().and_then(|op| op.join()) {
        Ok(m) => m,
        Err(e) => {
            util::log(format!("notch: media controls unavailable ({e})"));
            return;
        }
    };
    let ev = |m: fn() -> Msg| {
        let tx = tx.clone();
        move || {
            let _ = tx.send(m());
        }
    };
    let (f1, f2) = (ev(|| Msg::Session), ev(|| Msg::Session));
    let t_cur = mgr.CurrentSessionChanged(&TypedEventHandler::new(move |_, _| {
        f1();
        Ok(())
    }));
    let t_sess = mgr.SessionsChanged(&TypedEventHandler::new(move |_, _| {
        f2();
        Ok(())
    }));
    let mut bound: Option<Bound> = None;
    let mut art_for = String::new();
    let mut playing = false;
    let _ = tx.send(Msg::Session);
    'outer: while let Ok(first) = rx.recv() {
        let mut msgs = vec![first];
        msgs.extend(rx.try_iter());
        let (mut ses, mut props, mut play, mut time) = (false, false, false, false);
        for m in msgs {
            if GEN.load(Ordering::SeqCst) != gen {
                break 'outer;
            }
            let s = bound.as_ref().map(|b| &b.s);
            match m {
                Msg::Stop => break 'outer,
                Msg::Session => ses = true,
                Msg::Props => props = true,
                Msg::Playback => play = true,
                Msg::Timeline => time = true,
                Msg::Play => {
                    if let Some(s) = s {
                        let _ = s.TryPlayAsync();
                    }
                }
                Msg::Pause => {
                    if let Some(s) = s {
                        let _ = s.TryPauseAsync();
                    }
                }
                Msg::Next => {
                    if let Some(s) = s {
                        let _ = s.TrySkipNextAsync();
                    }
                }
                Msg::Prev => {
                    if let Some(s) = s {
                        let _ = s.TrySkipPreviousAsync();
                    }
                }
                Msg::Seek(t) => {
                    if let Some(s) = s {
                        let _ = s.TryChangePlaybackPositionAsync((t * 1e7) as i64);
                    }
                }
            }
        }
        let mut snap = Snap::default();
        if ses {
            // Kinora's own Quran recitation registers with the media controls too; the notch shows
            // it as its own Quran activity, so it is not "now playing" here.
            let cur = mgr.GetCurrentSession().ok().filter(|s| !is_own_session(s));
            let same = match (&cur, &bound) {
                (Some(a), Some(b)) => a.as_raw() == b.s.as_raw() || a.cast::<windows::core::IUnknown>().ok() == b.s.cast::<windows::core::IUnknown>().ok(),
                (None, None) => true,
                _ => false,
            };
            if !same {
                unbind(bound.take());
                art_for.clear();
                match cur {
                    Some(s) => {
                        let h1 = ev(|| Msg::Props);
                        let h2 = ev(|| Msg::Playback);
                        let h3 = ev(|| Msg::Timeline);
                        let t1 = s.MediaPropertiesChanged(&TypedEventHandler::new(move |_, _| {
                            h1();
                            Ok(())
                        }));
                        let t2 = s.PlaybackInfoChanged(&TypedEventHandler::new(move |_, _| {
                            h2();
                            Ok(())
                        }));
                        let t3 = s.TimelinePropertiesChanged(&TypedEventHandler::new(move |_, _| {
                            h3();
                            Ok(())
                        }));
                        snap.session = Some(s.SourceAppUserModelId().map(|h| h.to_string()).unwrap_or_default());
                        bound = Some(Bound { s, tokens: [t1.unwrap_or(0), t2.unwrap_or(0), t3.unwrap_or(0)] });
                    }
                    None => snap.gone = true,
                }
            }
            (props, play, time) = (true, true, true);
        }
        if let Some(b) = &bound {
            if play {
                snap.playback = read_playback(&b.s);
                playing = snap.playback.map(|p| p.status == 4).unwrap_or(playing);
            }
            if time {
                snap.timeline = read_timeline(&b.s, playing);
            }
            if props {
                if let Ok(p) = b.s.TryGetMediaPropertiesAsync().and_then(|op| op.join()) {
                    let title = p.Title().map(|h| h.to_string()).unwrap_or_default();
                    let mut artist = p.Artist().map(|h| h.to_string()).unwrap_or_default();
                    if artist.is_empty() {
                        artist = p.AlbumArtist().map(|h| h.to_string()).unwrap_or_default();
                    }
                    let album = p.AlbumTitle().map(|h| h.to_string()).unwrap_or_default();
                    let key = format!("{title}\u{1f}{artist}\u{1f}{album}");
                    // Some players publish the artwork in a second update: fetch while missing.
                    if key != art_for {
                        if let Some(bytes) = read_art(&p) {
                            snap.art = Some(Arc::new(bytes));
                            art_for = key;
                        }
                    }
                    snap.props = Some((title, artist, album));
                }
            }
        }
        if GEN.load(Ordering::SeqCst) != gen {
            break;
        }
        post(gen, snap);
    }
    unbind(bound);
    if let Ok(t) = t_cur {
        let _ = mgr.RemoveCurrentSessionChanged(t);
    }
    if let Ok(t) = t_sess {
        let _ = mgr.RemoveSessionsChanged(t);
    }
}
