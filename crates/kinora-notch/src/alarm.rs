//! Alarms in the notch: the list (switch each alarm on / off, next alarm countdown), the editor
//! (compact time picker following Windows' 12 / 24-hour clock, label, repeat days with the week
//! starting on the user's first day, sound, volume, snooze length) and the ring itself.
//!
//! ## Ringing
//!
//! A ringing alarm is the most urgent activity: it shows over full-screen apps, through Do Not
//! Disturb and while Game Mode hides the shell. Outside games the notch opens on it (big Stop /
//! Snooze); during a game or any full-screen app only the compact pill appears (no focus is ever
//! taken). Clicking the card gives it the keyboard: Esc stops, Space snoozes. The sound loops
//! (rising from softer) until stopped or [`alarms::RING_SECS`] pass; then the ring counts as
//! missed and a "Missed alarm" notice stays until dismissed.
//!
//! ## Scheduling
//!
//! Every switched-on alarm keeps its next ring (`next_at`, saved in `alarms.json`). One
//! waitable timer (absolute UTC due time) is armed for the earliest ring and signals a small
//! waiting thread, which posts a check to the shell thread; a plain shell timer (at most five
//! minutes) backs it up, and so does every `"power"` broadcast (resume from sleep). Absolute
//! waitable timers that passed while the PC slept signal as soon as it resumes, so an alarm due
//! during sleep rings right away ("Missed alarm at 07:00" when more than 15 minutes late; more
//! than 12 hours late only leaves the notice). With "Wake the PC for alarms" the timer is set
//! with `fResume`, so Windows wakes from sleep for it when its power plan allows wake timers.
//! Each check re-arms the remaining alarms from the current time, which follows DST and time
//! zone changes. Kinora must be running for alarms to ring.

use std::cell::Cell;
use std::path::PathBuf;

use kinora_shell_core::gfx::{self, Align};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{i18n, services, settings, tr, trf, util};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::Threading::{CancelWaitableTimer, CreateEventW, CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects, INFINITE, TIMER_ALL_ACCESS};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_RETURN, VK_SPACE};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileOpenDialog, IFileOpenDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, SIGDN_FILESYSPATH};

use crate::alarms::{self, Alarm, Fired, Late, Repeat, Tone};
use crate::island::with;
use crate::view::*;
use crate::{alarm_sound, sys};

/// Bell glyph (alarms everywhere in the notch).
pub const GLYPH: &str = "\u{EA8F}";
const ORANGE: u32 = 0xFF9F0A;

/// Settings: alarms on (bool, true).
pub const KEY_ON: &str = "notch.alarms";
/// Settings: wake the PC from sleep for alarms (bool, false).
pub const KEY_WAKE: &str = "notch.alarms.wake";
/// Settings: show the next alarm in the closed notch (bool, false).
pub const KEY_SHOW_NEXT: &str = "notch.alarms.showNext";
/// Settings: first day of the week (0 automatic, 1 Saturday, 2 Sunday, 3 Monday).
pub const KEY_WEEK_START: &str = "notch.alarms.weekStart";
/// Week-start choices (index = [`KEY_WEEK_START`] value).
pub const WEEK_STARTS: [&str; 4] = ["Automatic", "Saturday", "Sunday", "Monday"];

/// Short day names, 0 = Sunday.
const DAY_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

// Region ids.
const ID_KEYS: i32 = 1;
const ID_STOP: i32 = 2;
const ID_SNOOZE: i32 = 3;
const ID_DISMISS: i32 = 4;
const ID_ADD: i32 = 10;
const ID_LIST: i32 = 11;
const ID_ROW: i32 = 100; // ..=199
const ID_TOG: i32 = 200; // ..=299
const ID_H_DN: i32 = 300;
const ID_H_UP: i32 = 301;
const ID_H_VAL: i32 = 302;
const ID_M_DN: i32 = 303;
const ID_M_UP: i32 = 304;
const ID_M_VAL: i32 = 305;
const ID_AMPM: i32 = 306;
const ID_LABEL: i32 = 310;
const ID_REP: i32 = 320; // ..=323
const ID_DAY: i32 = 330; // ..=336 (weekday)
const ID_TONE: i32 = 340;
const ID_PLAY: i32 = 341;
const ID_FILE: i32 = 342;
const ID_VOL: i32 = 343;
const ID_SNZ: i32 = 350; // ..=352
const ID_DELETE: i32 = 360;
const ID_SAVE: i32 = 362;
const ID_BACK: i32 = 363;

/// Rows shown in the list.
const LIST_ROWS: usize = 4;
const ROW_H: f32 = 40.0;
/// Card padding (see `island::draw_act`).
const PAD_V: f32 = 24.0;

thread_local! {
    /// The next ring (for the closed notch), published by [`Alarms::arm_timers`].
    static NEXT: Cell<Option<i64>> = const { Cell::new(None) };
}

/// The next alarm ring (UTC epoch s) when the closed notch should show it.
pub fn next_for_compact() -> Option<i64> {
    if !settings::get_bool(KEY_SHOW_NEXT, false) || !settings::get_bool(KEY_ON, true) {
        return None;
    }
    NEXT.with(Cell::get)
}

/// The next alarm ring (UTC epoch s), whatever the closed-notch setting.
pub fn next_ring() -> Option<i64> {
    if !settings::get_bool(KEY_ON, true) {
        return None;
    }
    NEXT.with(Cell::get)
}

/// Open the alarm list (Time menu in the notch).
pub fn open(c: &mut Ctl) {
    c.run(|n, c| n.acts.alarm.open_list(c));
}

/// Open the alarm list from Settings.
pub fn open_from_settings() {
    with(|n, c| n.acts.alarm.open_list(c));
}

fn file_path() -> PathBuf {
    util::data_dir().join("alarms.json")
}

fn epoch_ms() -> i64 {
    (sys::filetime_now() - 116_444_736_000_000_000) / 10_000
}

/// A game or a full-screen app is in front: ring without opening the notch.
fn gameish() -> bool {
    services::game_active() || util::foreground_is_fullscreen(None)
}

/// First day of the week, 0 = Sunday (settings, else Windows; Saturday for Arabic).
pub fn week_start() -> u32 {
    match settings::get_int(KEY_WEEK_START, 0) {
        1 => 6,
        2 => 0,
        3 => 1,
        _ if i18n::code() == "ar" => 6,
        _ => sys::first_weekday(),
    }
}

/// Working days (for "Weekdays"): every day except the weekend chosen in Screen time
/// (`wellbeing.weekend`; Friday + Saturday by default in Arabic, else Saturday + Sunday).
fn workdays() -> u8 {
    let def = if i18n::code() == "ar" { 1 } else { 0 };
    let weekend: &[u32] = match settings::get_int("wellbeing.weekend", def) {
        1 => &[5, 6],
        2 => &[5],
        3 => &[0],
        _ => &[6, 0],
    };
    alarms::workdays_mask(weekend)
}

/// "7 h 12 min" / "2 d 3 h" / "5 min".
fn countdown(secs: i64) -> String {
    let (d, h, m) = alarms::until_parts(secs);
    if d > 0 {
        trf!("%d d %d h", d, h)
    } else if h > 0 {
        trf!("%d h %d min", h, m)
    } else {
        trf!("%d min", m)
    }
}

fn repeat_text(a: &Alarm) -> String {
    match alarms::repeat_kind(a.days, workdays()) {
        Repeat::Once => {
            if a.enabled && a.next_at > 0 {
                sys::fmt_day(a.next_at)
            } else {
                tr("Once")
            }
        }
        Repeat::Daily => tr("Every day"),
        Repeat::Weekdays => tr("Weekdays"),
        Repeat::Weekend => tr("Weekends"),
        Repeat::Custom => alarms::week_order(week_start())
            .iter()
            .filter(|d| a.days & (1 << **d) != 0)
            .map(|d| tr(DAY_SHORT[*d as usize]))
            .collect::<Vec<_>>()
            .join(" "),
    }
}

// ---- waitable timer --------------------------------------------------------------------------------

/// One waitable timer (absolute UTC due times) and the thread waiting on it.
struct WakeTimer {
    timer: isize,
    quit: isize,
    th: Option<std::thread::JoinHandle<()>>,
}

impl WakeTimer {
    fn new() -> Option<WakeTimer> {
        let timer = unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), 0, TIMER_ALL_ACCESS.0) }.ok()?;
        let Ok(quit) = (unsafe { CreateEventW(None, true, false, PCWSTR::null()) }) else {
            unsafe {
                let _ = CloseHandle(timer);
            }
            return None;
        };
        let (t, q) = (timer.0 as isize, quit.0 as isize);
        let th = std::thread::Builder::new().name("kinora-alarm-timer".into()).spawn(move || loop {
            let hs = [HANDLE(t as _), HANDLE(q as _)];
            let r = unsafe { WaitForMultipleObjects(&hs, false, INFINITE) };
            if r != WAIT_OBJECT_0 {
                break;
            }
            runtime::post(|| with(|n, c| n.acts.alarm.check(c)));
        });
        match th {
            Ok(th) => Some(WakeTimer { timer: t, quit: q, th: Some(th) }),
            Err(_) => {
                unsafe {
                    let _ = CloseHandle(timer);
                    let _ = CloseHandle(quit);
                }
                None
            }
        }
    }

    /// Signal at `at` (UTC epoch s); `wake` lets it wake the PC from sleep.
    fn set(&self, at: i64, wake: bool) {
        // Positive due time = absolute FILETIME (UTC, 100 ns since 1601).
        let due: i64 = at * 10_000_000 + 116_444_736_000_000_000;
        if let Err(e) = unsafe { SetWaitableTimer(HANDLE(self.timer as _), &due, 0, None, None, wake) } {
            util::log(format!("notch: alarm timer: {e}"));
        }
    }

    fn cancel(&self) {
        unsafe {
            let _ = CancelWaitableTimer(HANDLE(self.timer as _));
        }
    }
}

impl Drop for WakeTimer {
    fn drop(&mut self) {
        unsafe {
            let _ = CancelWaitableTimer(HANDLE(self.timer as _));
            let _ = SetEvent(HANDLE(self.quit as _));
        }
        if let Some(th) = self.th.take() {
            let _ = th.join();
        }
        unsafe {
            let _ = CloseHandle(HANDLE(self.timer as _));
            let _ = CloseHandle(HANDLE(self.quit as _));
        }
    }
}

// ---- file picker -------------------------------------------------------------------------------------

/// Open dialog for a custom sound (own STA thread); the result goes to [`Alarms::file_chosen`].
fn pick_file() {
    let _ = std::thread::Builder::new().name("kinora-alarm-file".into()).spawn(|| {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        let r = match open_dialog() {
            Ok(r) => r,
            Err(e) => {
                util::log(format!("notch: alarm sound dialog: {e}"));
                None
            }
        };
        if com {
            unsafe { CoUninitialize() };
        }
        runtime::post(move || with(move |n, c| n.acts.alarm.file_chosen(r, c)));
    });
}

fn open_dialog() -> windows::core::Result<Option<String>> {
    let name = HSTRING::from(tr("Audio files"));
    let filters = [COMDLG_FILTERSPEC { pszName: PCWSTR(name.as_ptr()), pszSpec: w!("*.mp3;*.wav") }];
    unsafe {
        let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        d.SetFileTypes(&filters)?;
        d.SetTitle(&HSTRING::from(tr("Choose an alarm sound")))?;
        d.SetOptions(d.GetOptions()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM)?;
        if d.Show(None::<HWND>).is_err() {
            return Ok(None);
        }
        let item = d.GetResult()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        Ok(if s.is_empty() { None } else { Some(s) })
    }
}

// ---- activity ------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Closed,
    List,
    Edit,
}

/// An alarm ringing now (a copy: it may be edited or deleted meanwhile).
struct Ring {
    alarm: Alarm,
    late: Late,
    snoozed: bool,
}

/// A ring nobody answered (or one far too late to ring).
struct Missed {
    hour: u32,
    minute: u32,
    label: String,
}

#[derive(Default)]
pub struct Alarms {
    list: Vec<Alarm>,
    loaded: bool,
    started: bool,
    rings: Vec<Ring>,
    missed: Vec<Missed>,
    page: Page,
    draft: Alarm,
    draft_new: bool,
    scroll: usize,
    /// The custom-sound dialog is open (keep the editor while the notch is closed).
    picking: bool,
    shown_exp: bool,
    wake: Option<WakeTimer>,
    check_t: TimerId,
    ring_t: TimerId,
    tick_t: TimerId,
}

impl Alarms {
    fn load(&mut self) {
        self.list = util::read_text(&file_path()).map(|s| alarms::alarms_from_json(&s)).unwrap_or_default();
        alarms::sort_alarms(&mut self.list);
    }

    fn save(&self) {
        if let Err(e) = util::write_atomic(&file_path(), alarms::alarms_to_json(&self.list).as_bytes()) {
            util::log(format!("notch: could not save alarms.json ({e})"));
        }
    }

    fn on(&self) -> bool {
        self.started && settings::get_bool(KEY_ON, true)
    }

    /// Notch start: load and schedule (an alarm missed while Kinora was closed shows now).
    pub fn start(&mut self, c: &mut Ctl) {
        if self.started {
            return;
        }
        if !self.loaded {
            self.load();
            self.loaded = true;
        }
        self.started = true;
        self.check(c);
    }

    /// Notch stop.
    pub fn stop(&mut self) {
        for t in [&mut self.check_t, &mut self.ring_t, &mut self.tick_t] {
            runtime::cancel(std::mem::take(t));
        }
        if !self.rings.is_empty() || alarm_sound::playing() {
            alarm_sound::stop();
        }
        self.rings.clear();
        self.page = Page::Closed;
        self.wake = None;
        self.started = false;
        NEXT.with(|n| n.set(None));
    }

    /// Settings changed (alarms on / off, wake option).
    pub fn sync(&mut self, c: &mut Ctl) {
        if !self.started {
            return;
        }
        if !settings::get_bool(KEY_ON, true) {
            if !self.rings.is_empty() {
                alarm_sound::stop();
                runtime::cancel(std::mem::take(&mut self.ring_t));
                self.rings.clear();
            }
            self.page = Page::Closed;
            self.missed.clear();
        }
        self.check(c);
    }

    /// Resume from sleep / power changes: catch up at once.
    pub fn recheck(&mut self, c: &mut Ctl) {
        if self.started {
            self.check(c);
        }
    }

    /// Fire what is due, re-arm the rest, set the timers.
    fn check(&mut self, c: &mut Ctl) {
        runtime::cancel(std::mem::take(&mut self.check_t));
        if !self.on() {
            if let Some(w) = &self.wake {
                w.cancel();
            }
            NEXT.with(|n| n.set(None));
            return;
        }
        let now = sys::epoch_now();
        let before: Vec<(i64, i64, bool)> = self.list.iter().map(|a| (a.next_at, a.snooze_at, a.enabled)).collect();
        let fired = alarms::take_due(&mut self.list, now, &sys::WinZone);
        let after: Vec<(i64, i64, bool)> = self.list.iter().map(|a| (a.next_at, a.snooze_at, a.enabled)).collect();
        if before != after {
            self.save();
        }
        for f in fired {
            self.fire(f, c);
        }
        self.arm_timers();
        c.redraw();
    }

    fn arm_timers(&mut self) {
        let next = alarms::next_due(&self.list).map(|x| x.1);
        NEXT.with(|n| n.set(next));
        let Some(at) = next else {
            if let Some(w) = &self.wake {
                w.cancel();
            }
            return;
        };
        if self.wake.is_none() {
            self.wake = WakeTimer::new();
        }
        if let Some(w) = &self.wake {
            w.set(at, settings::get_bool(KEY_WAKE, false));
        }
        // Backup (and the regular re-arm that follows time-zone changes).
        self.check_t = runtime::after(alarms::recheck_ms(at, epoch_ms()), || {
            with(|n, c| {
                n.acts.alarm.check_t = TimerId(0);
                n.acts.alarm.check(c);
            })
        });
    }

    fn fire(&mut self, f: Fired, c: &mut Ctl) {
        let Some(a) = self.list.iter().find(|a| a.id == f.id).cloned() else { return };
        util::log(format!("notch: alarm {} ({:02}:{:02}) due, {:?}{}", a.id, a.hour, a.minute, f.late, if f.snoozed { ", snoozed" } else { "" }));
        if f.late == Late::Stale {
            self.add_missed(&a, c);
            return;
        }
        self.rings.push(Ring { alarm: a, late: f.late, snoozed: f.snoozed });
        if self.rings.len() == 1 {
            self.begin_ring(c);
        }
    }

    fn add_missed(&mut self, a: &Alarm, c: &mut Ctl) {
        self.missed.push(Missed { hour: a.hour, minute: a.minute, label: a.label.clone() });
        if self.missed.len() > 5 {
            self.missed.remove(0);
        }
        c.select(Act::Alarm);
        c.peek(Act::Alarm, 8000);
        c.update();
    }

    fn begin_ring(&mut self, c: &mut Ctl) {
        let Some(r) = self.rings.first() else { return };
        let a = &r.alarm;
        alarm_sound::ring(a.tone, &a.file, a.volume as f32 / 100.0, alarms::RING_SECS as u64 + 5);
        runtime::cancel(self.ring_t);
        self.ring_t = runtime::after(alarms::RING_SECS as u32 * 1000, || {
            with(|n, c| {
                n.acts.alarm.ring_t = TimerId(0);
                n.acts.alarm.ring_timeout(c);
            })
        });
        // Open on it, unless a game / full-screen app is in front (the pill shows anyway).
        if !gameish() {
            c.peek(Act::Alarm, alarms::RING_SECS as u32 * 1000);
        }
        c.update();
        c.redraw();
    }

    /// The current ring ends (stopped, snoozed or timed out): next one, or back to normal.
    fn end_ring(&mut self, c: &mut Ctl) {
        alarm_sound::stop();
        runtime::cancel(std::mem::take(&mut self.ring_t));
        if !self.rings.is_empty() {
            self.rings.remove(0);
        }
        if c.text_focused(Act::Alarm, ID_KEYS) {
            c.blur_text();
        }
        if self.rings.is_empty() {
            c.peek(Act::Alarm, 0); // end the forced expansion
            c.update();
        } else {
            self.begin_ring(c);
        }
        c.redraw();
    }

    fn stop_ring(&mut self, c: &mut Ctl) {
        self.end_ring(c);
    }

    fn snooze_ring(&mut self, c: &mut Ctl) {
        let Some(id) = self.rings.first().map(|r| r.alarm.id) else { return };
        let now = sys::epoch_now();
        let mut at = None;
        if let Some(a) = self.list.iter_mut().find(|a| a.id == id) {
            alarms::snooze(a, now);
            at = Some(a.snooze_at);
        }
        self.save();
        self.end_ring(c);
        if let Some(at) = at {
            c.toast(ToastReq::new(GLYPH, tr("Alarm snoozed"), trf!("Rings again at %s", sys::fmt_clock(at)), 2500, true));
        }
        self.check(c);
    }

    fn ring_timeout(&mut self, c: &mut Ctl) {
        if let Some(r) = self.rings.first() {
            let a = r.alarm.clone();
            self.end_ring(c);
            self.add_missed(&a, c);
        }
    }

    fn open_list(&mut self, c: &mut Ctl) {
        if !self.on() {
            return;
        }
        self.page = Page::List;
        self.scroll = 0;
        c.stick(true);
        c.select(Act::Alarm);
        c.update();
    }

    fn open_edit(&mut self, c: &mut Ctl, a: Option<Alarm>) {
        self.draft_new = a.is_none();
        self.draft = a.unwrap_or_else(|| {
            // A new alarm: the next full hour from now, once.
            let (h, m) = sys::local_hm();
            Alarm { hour: (h + 1 + u32::from(m > 45)) % 24, ..Default::default() }
        });
        self.page = Page::Edit;
        c.stick(true);
        c.update();
        c.redraw();
    }

    fn close_edit(&mut self, c: &mut Ctl) {
        // Stop a preview (never a ring).
        if self.rings.is_empty() && alarm_sound::playing() {
            alarm_sound::stop();
        }
        if c.text_focused(Act::Alarm, ID_LABEL) {
            c.blur_text();
        }
        self.page = Page::List;
        c.update();
        c.redraw();
    }

    /// Add an alarm from outside the notch (the agent tools, [`crate::agent`]): saved and
    /// scheduled at once. Returns `(id, next ring epoch)`.
    pub(crate) fn add_external(&mut self, c: &mut Ctl, mut a: Alarm) -> Result<(i64, i64), String> {
        if !self.started {
            return Err("alarms are not running".into());
        }
        if self.list.len() >= alarms::MAX_ALARMS {
            return Err(format!("up to {} alarms", alarms::MAX_ALARMS));
        }
        a.sanitize();
        a.enabled = true;
        a.snooze_at = 0;
        a.id = alarms::new_id(&self.list);
        alarms::arm(&mut a, sys::epoch_now(), &sys::WinZone);
        let r = (a.id, a.next_at);
        self.list.push(a);
        alarms::sort_alarms(&mut self.list);
        self.save();
        if r.1 > 0 {
            let left = countdown(r.1 - sys::epoch_now());
            c.toast(ToastReq::new(GLYPH, tr("Alarm set"), trf!("Rings in %s", left), 2200, false));
        }
        self.check(c);
        Ok(r)
    }

    fn save_draft(&mut self, c: &mut Ctl) {
        let mut a = self.draft.clone();
        a.sanitize();
        a.enabled = true;
        a.snooze_at = 0;
        alarms::arm(&mut a, sys::epoch_now(), &sys::WinZone);
        if self.draft_new || !self.list.iter().any(|x| x.id == a.id) {
            if self.list.len() >= alarms::MAX_ALARMS {
                c.toast(ToastReq::new(GLYPH, tr("Too many alarms"), trf!("Up to %d alarms", alarms::MAX_ALARMS), 2500, false));
                return;
            }
            a.id = alarms::new_id(&self.list);
            self.list.push(a.clone());
        } else if let Some(x) = self.list.iter_mut().find(|x| x.id == a.id) {
            *x = a.clone();
        }
        alarms::sort_alarms(&mut self.list);
        self.save();
        self.close_edit(c);
        if a.next_at > 0 {
            let left = countdown(a.next_at - sys::epoch_now());
            c.toast(ToastReq::new(GLYPH, tr("Alarm set"), trf!("Rings in %s", left), 2200, false));
        }
        self.check(c);
    }

    fn delete_draft(&mut self, c: &mut Ctl) {
        let id = self.draft.id;
        if !self.draft_new {
            self.list.retain(|a| a.id != id);
            self.save();
        }
        self.close_edit(c);
        self.check(c);
    }

    fn toggle(&mut self, i: usize, c: &mut Ctl) {
        let Some(a) = self.list.get_mut(i) else { return };
        a.enabled = !a.enabled;
        if !a.enabled {
            a.snooze_at = 0;
        }
        alarms::arm(a, sys::epoch_now(), &sys::WinZone);
        self.save();
        self.check(c);
    }

    fn file_chosen(&mut self, path: Option<String>, c: &mut Ctl) {
        self.picking = false;
        if let Some(p) = path {
            self.draft.file = p;
            self.draft.tone = Tone::Custom;
        }
        if self.page == Page::Edit {
            c.stick(true);
            c.select(Act::Alarm);
        }
        c.update();
        c.redraw();
    }

    fn preview(&self) {
        if self.rings.is_empty() {
            alarm_sound::preview(self.draft.tone, &self.draft.file, self.draft.volume as f32 / 100.0);
        }
    }

    /// Repaint the countdowns each minute while the list is open.
    fn schedule_tick(&mut self) {
        runtime::cancel(std::mem::take(&mut self.tick_t));
        if !self.shown_exp || self.page == Page::Closed {
            return;
        }
        self.tick_t = runtime::after(sys::ms_to_next_minute(), || {
            with(|n, c| {
                n.acts.alarm.tick_t = TimerId(0);
                c.redraw();
                n.acts.alarm.schedule_tick();
            })
        });
    }

    fn list_rows(&self) -> usize {
        self.list.len().clamp(1, LIST_ROWS)
    }

    // ---- painting ----

    fn ring_title(r: &Ring) -> String {
        if r.late == Late::Missed {
            trf!("Missed alarm at %s", sys::fmt_hm(r.alarm.hour, r.alarm.minute))
        } else if r.snoozed {
            tr("Snoozed alarm")
        } else {
            tr("Alarm")
        }
    }

    fn paint_ring(&mut self, v: &mut View, r: Rect, a: f32) {
        let Some(ring) = self.rings.first() else { return };
        // The whole card takes the keyboard on click (Esc stops, Space snoozes).
        v.region(ID_KEYS, r, Hit::Text);
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        let ic = v.mir(rc(r.left, r.top + 4.0, r.left + 48.0, r.top + 52.0), r);
        v.fill_round(ic, 24.0, gfx::rgba(ORANGE, a * 0.9));
        v.icon(GLYPH, ic, gfx::rgba(0xFFFFFF, a), 20.0);
        let x = r.left + 60.0;
        v.label(&Self::ring_title(ring), v.mir(rc(x, r.top, r.right, r.top + 18.0), r), dim, 11.5);
        let t = sys::fmt_hm(ring.alarm.hour, ring.alarm.minute);
        let tw = text_width(&t, 30.0, true) + 6.0;
        v.label_b(&t, v.mir(rc(x, r.top + 16.0, x + tw, r.top + 56.0), r), fg, 30.0);
        if !ring.alarm.label.is_empty() {
            v.label(&ring.alarm.label, v.mir(rc(x + tw + 8.0, r.top + 22.0, r.right, r.top + 52.0), r), fg, 14.0);
        }
        if v.focused(ID_KEYS) {
            let hint = tr("Esc stops · Space snoozes");
            v.label_ex(&hint, v.mir(rc(r.right - 200.0, r.top, r.right, r.top + 18.0), r), faint, 10.5, false, Align::Trailing, false);
        }
        if self.rings.len() > 1 {
            let more = trf!("+%d more", self.rings.len() - 1);
            v.label_ex(&more, v.mir(rc(r.right - 120.0, r.top + 18.0, r.right, r.top + 36.0), r), faint, 11.0, false, Align::Trailing, false);
        }
        // Big buttons.
        let (y, gap) = (r.bottom - 40.0, 10.0);
        let bw = ((r.right - r.left) - gap) / 2.0;
        let snz = trf!("Snooze %d min", ring.alarm.snooze);
        v.chip(ID_SNOOZE, v.mir(rc(r.left, y, r.left + bw, y + 40.0), r), Some("\u{E708}"), &snz, a, false);
        v.chip(ID_STOP, v.mir(rc(r.left + bw + gap, y, r.right, y + 40.0), r), Some("\u{E71A}"), &tr("Stop"), a, true);
    }

    fn paint_missed(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        v.icon(GLYPH, v.mir(rc(r.left, r.top, r.left + 22.0, r.top + 24.0), r), gfx::rgba(ORANGE, a), 14.0);
        let title = if self.missed.len() == 1 { tr("Missed alarm") } else { trf!("%d missed alarms", self.missed.len()) };
        v.label_b(&title, v.mir(rc(r.left + 30.0, r.top, r.right, r.top + 24.0), r), fg, 13.0);
        for (i, m) in self.missed.iter().rev().take(3).enumerate() {
            let y = r.top + 28.0 + i as f32 * 22.0;
            let mut s = sys::fmt_hm(m.hour, m.minute);
            if !m.label.is_empty() {
                s = format!("{s}  ·  {}", m.label);
            }
            v.label(&s, v.mir(rc(r.left + 30.0, y, r.right, y + 22.0), r), dim, 12.0);
        }
        let by = r.bottom - 28.0;
        v.chip(ID_DISMISS, v.mir(rc(r.right - 110.0, by, r.right, by + 28.0), r), Some("\u{E73E}"), &tr("Dismiss"), a, true);
    }

    fn paint_list(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim, faint) = (v.fg(a), v.dim(a), v.faint(a));
        // Header: bell, title, Add.
        v.icon(GLYPH, v.mir(rc(r.left, r.top, r.left + 22.0, r.top + 28.0), r), gfx::rgba(ORANGE, a), 13.0);
        v.label_b(&tr("Alarms"), v.mir(rc(r.left + 28.0, r.top, r.right - 100.0, r.top + 28.0), r), fg, 14.0);
        let full = self.list.len() >= alarms::MAX_ALARMS;
        if !full {
            let at = tr("Add");
            let aw = text_width(&at, 12.0, false) + 44.0;
            v.chip(ID_ADD, v.mir(rc(r.right - aw, r.top, r.right, r.top + 28.0), r), Some("\u{E710}"), &at, a, true);
        }
        // Next alarm.
        let now = sys::epoch_now();
        let next = alarms::next_due(&self.list);
        let line = match next {
            Some((_, at)) => trf!("Next alarm in %s", countdown(at - now)),
            None => tr("No alarm is on"),
        };
        let ly = r.top + 32.0;
        v.label(&line, v.mir(rc(r.left, ly, r.right, ly + 18.0), r), dim, 11.5);
        // Rows.
        let top = ly + 24.0;
        let rows = self.list_rows();
        self.scroll = self.scroll.min(self.list.len().saturating_sub(rows));
        v.region(ID_LIST, rc(r.left, top, r.right, top + rows as f32 * ROW_H), Hit::Button);
        if self.list.is_empty() {
            v.label_ex(&tr("No alarms yet. Add one."), rc(r.left, top, r.right, top + ROW_H), faint, 12.0, false, Align::Center, false);
        }
        for k in 0..rows {
            let i = self.scroll + k;
            let Some(al) = self.list.get(i).cloned() else { break };
            let y = top + k as f32 * ROW_H;
            let row = rc(r.left, y + 2.0, r.right, y + ROW_H - 2.0);
            let id = ID_ROW + i as i32;
            v.region(id, row, Hit::Button);
            let kf = if v.pressed(id) { 2.0 } else if v.hover(row) { 1.3 } else { 0.55 };
            let f = v.fill(a * kf);
            v.fill_round(row, 10.0, f);
            let on = al.enabled || al.snooze_at > 0;
            let t = sys::fmt_hm(al.hour, al.minute);
            let tw = num_width(&t, 17.0, true) + 8.0;
            v.label_b(&t, v.mir(rc(row.left + 12.0, row.top, row.left + 12.0 + tw, row.bottom), row), if on { fg } else { faint }, 17.0);
            let tx = row.left + 20.0 + tw;
            let sw = 40.0;
            let text_r = row.right - sw - 14.0;
            let mut sub = repeat_text(&al);
            if al.snooze_at > 0 {
                sub = trf!("Snoozed until %s", sys::fmt_clock(al.snooze_at));
            }
            if al.label.is_empty() {
                v.label(&sub, v.mir(rc(tx, row.top, text_r, row.bottom), row), if on { dim } else { faint }, 12.0);
            } else {
                v.label(&al.label, v.mir(rc(tx, row.top + 3.0, text_r, row.top + 20.0), row), if on { fg } else { faint }, 12.0);
                v.label(&sub, v.mir(rc(tx, row.top + 19.0, text_r, row.bottom - 2.0), row), if on { dim } else { faint }, 10.5);
            }
            let sr = v.mir(rc(row.right - sw - 8.0, row.top + 7.0, row.right - 8.0, row.bottom - 7.0), row);
            switch(v, ID_TOG + i as i32, sr, al.enabled, a);
        }
        if self.list.len() > rows {
            let more = trf!("%d of %d", (self.scroll + rows).min(self.list.len()), self.list.len());
            v.label_ex(&more, v.mir(rc(r.right - 80.0, ly, r.right, ly + 18.0), r), faint, 10.0, false, Align::Trailing, false);
        }
        // Kinora must run.
        let fy = top + rows as f32 * ROW_H + 4.0;
        v.label_ex(&tr("Kinora must be running; it starts with Windows if you enabled that."), rc(r.left, fy, r.right, r.bottom), faint, 10.5, false, Align::Leading, true);
    }

    fn paint_edit(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        // Header: back, title, delete, save.
        let back = if v.rtl() { "\u{E72A}" } else { "\u{E72B}" };
        v.button(ID_BACK, v.mir(rc(r.left, r.top, r.left + 28.0, r.top + 28.0), r), back, 11.0, a, true);
        let title = if self.draft_new { tr("New alarm") } else { tr("Edit alarm") };
        v.label_b(&title, v.mir(rc(r.left + 38.0, r.top, r.right - 160.0, r.top + 28.0), r), fg, 13.0);
        let st = tr("Save");
        let sw = text_width(&st, 12.0, false) + 44.0;
        v.chip(ID_SAVE, v.mir(rc(r.right - sw, r.top, r.right, r.top + 28.0), r), Some("\u{E73E}"), &st, a, true);
        if !self.draft_new {
            v.button(ID_DELETE, v.mir(rc(r.right - sw - 36.0, r.top, r.right - sw - 8.0, r.top + 28.0), r), "\u{E74D}", 12.0, a, true);
        }
        // Time picker: [−] hh [+] : [−] mm [+] [AM/PM]   "Rings in …"
        let y = r.top + 36.0;
        let h12 = sys::clock_12h();
        let (hv, pm) = alarms::to_12h(self.draft.hour);
        let hs = if h12 { hv.to_string() } else { format!("{:02}", self.draft.hour) };
        let ms = format!("{:02}", self.draft.minute);
        let mut x = r.left;
        let bh = 26.0;
        let by = y + (44.0 - bh) / 2.0;
        v.button(ID_H_DN, v.mir(rc(x, by, x + bh, by + bh), r), "\u{E738}", 10.0, a, true);
        x += bh + 2.0;
        let hr = v.mir(rc(x, y, x + 48.0, y + 44.0), r);
        v.region(ID_H_VAL, hr, Hit::Button);
        v.label_ex(&hs, hr, fg, 28.0, true, Align::Center, false);
        x += 50.0;
        v.button(ID_H_UP, v.mir(rc(x, by, x + bh, by + bh), r), "\u{E710}", 10.0, a, true);
        x += bh;
        v.label_ex(":", v.mir(rc(x, y, x + 12.0, y + 44.0), r), dim, 26.0, true, Align::Center, false);
        x += 12.0;
        v.button(ID_M_DN, v.mir(rc(x, by, x + bh, by + bh), r), "\u{E738}", 10.0, a, true);
        x += bh + 2.0;
        let mr = v.mir(rc(x, y, x + 48.0, y + 44.0), r);
        v.region(ID_M_VAL, mr, Hit::Button);
        v.label_ex(&ms, mr, fg, 28.0, true, Align::Center, false);
        x += 50.0;
        v.button(ID_M_UP, v.mir(rc(x, by, x + bh, by + bh), r), "\u{E710}", 10.0, a, true);
        x += bh + 8.0;
        if h12 {
            let (am, pmn) = sys::am_pm();
            v.chip(ID_AMPM, v.mir(rc(x, by, x + 54.0, by + bh), r), None, if pm { &pmn } else { &am }, a, false);
            x += 62.0;
        }
        // When it would ring.
        let now = sys::epoch_now();
        if let Some(at) = alarms::next_fire(&self.draft, now, &sys::WinZone) {
            let s = trf!("Rings in %s", countdown(at - now));
            v.label_ex(&s, v.mir(rc(x, y, r.right, y + 44.0), r), dim, 11.0, false, Align::Trailing, true);
        }
        // Label.
        let ly = y + 50.0;
        let label = self.draft.label.clone();
        v.field(ID_LABEL, rc(r.left, ly, r.right, ly + 28.0), &label, &tr("Label (optional)"), a);
        // Repeat presets.
        let ry = ly + 34.0;
        let wd = workdays();
        let kind = alarms::repeat_kind(self.draft.days, wd);
        let presets = [("Once", Repeat::Once), ("Every day", Repeat::Daily), ("Weekdays", Repeat::Weekdays), ("Custom", Repeat::Custom)];
        let pw = ((r.right - r.left) - 3.0 * 6.0) / 4.0;
        for (i, (name, k)) in presets.iter().enumerate() {
            let px = r.left + i as f32 * (pw + 6.0);
            let lit = kind == *k || (*k == Repeat::Custom && kind == Repeat::Weekend);
            v.chip(ID_REP + i as i32, v.mir(rc(px, ry, px + pw, ry + 26.0), r), None, &tr(name), a, lit);
        }
        // Days (week order).
        let dy = ry + 32.0;
        let dw = ((r.right - r.left) - 6.0 * 5.0) / 7.0;
        for (i, d) in alarms::week_order(week_start()).iter().enumerate() {
            let dx = r.left + i as f32 * (dw + 5.0);
            let on = self.draft.days & (1 << d) != 0;
            v.chip(ID_DAY + *d as i32, v.mir(rc(dx, dy, dx + dw, dy + 24.0), r), None, &tr(DAY_SHORT[*d as usize]), a * if on { 1.0 } else { 0.8 }, on);
        }
        // Sound: tone (click = next), test, file.
        let sy = dy + 32.0;
        v.label(&tr("Sound"), v.mir(rc(r.left, sy, r.left + 56.0, sy + 26.0), r), dim, 12.0);
        let tone_r = v.mir(rc(r.left + 60.0, sy, r.left + 196.0, sy + 26.0), r);
        v.chip(ID_TONE, tone_r, Some("\u{E8D6}"), &tr(self.draft.tone.name()), a, false);
        let playing = alarm_sound::playing() && self.rings.is_empty();
        v.button(ID_PLAY, v.mir(rc(r.left + 202.0, sy, r.left + 228.0, sy + 26.0), r), if playing { "\u{E71A}" } else { "\u{E768}" }, 10.0, a, true);
        if self.draft.tone == Tone::Custom || !self.draft.file.is_empty() {
            let name = std::path::Path::new(&self.draft.file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| tr("Choose file…"));
            v.chip(ID_FILE, v.mir(rc(r.left + 236.0, sy, r.right, sy + 26.0), r), Some("\u{E8B7}"), &name, a, false);
        } else if self.draft.tone == Tone::Windows {
            v.label(&tr("Uses the Windows volume"), v.mir(rc(r.left + 236.0, sy, r.right, sy + 26.0), r), dim, 11.0);
        }
        // Volume and snooze.
        let vy = sy + 32.0;
        v.icon("\u{E767}", v.mir(rc(r.left, vy, r.left + 20.0, vy + 26.0), r), dim, 12.0);
        // Snooze chips wide enough for "10 min" / "15 min" (and the Arabic "10 د"), the slider
        // takes what is left.
        const CHIP_W: f32 = 56.0;
        const CHIP_STEP: f32 = CHIP_W + 4.0;
        let chips_left = r.right - 3.0 * CHIP_STEP;
        let snooze_lbl_w = 52.0;
        let pct_w = 38.0;
        let slider_right = (chips_left - snooze_lbl_w - pct_w - 10.0).max(r.left + 80.0);
        let sl = v.mir(rc(r.left + 26.0, vy, slider_right, vy + 26.0), r);
        let ac = v.accent(1.0);
        v.slider(ID_VOL, sl, self.draft.volume as f32 / 100.0, a, ac);
        v.label(&format!("{}%", self.draft.volume), v.mir(rc(slider_right + 6.0, vy, slider_right + 6.0 + pct_w, vy + 26.0), r), dim, 11.0);
        v.label(&tr("Snooze"), v.mir(rc(chips_left - snooze_lbl_w, vy, chips_left - 4.0, vy + 26.0), r), dim, 12.0);
        for (i, m) in alarms::SNOOZE_CHOICES.iter().enumerate() {
            let cx = chips_left + i as f32 * CHIP_STEP;
            v.chip(ID_SNZ + i as i32, v.mir(rc(cx, vy, cx + CHIP_W, vy + 26.0), r), None, &trf!("%d min", m), a, self.draft.snooze == *m);
        }
    }

    fn edit_action(&mut self, id: i32, c: &mut Ctl) {
        let d = &mut self.draft;
        match id {
            ID_H_DN => d.hour = alarms::step_hour(d.hour, -1),
            ID_H_UP => d.hour = alarms::step_hour(d.hour, 1),
            ID_M_DN => d.minute = alarms::step_minute(d.minute, -5),
            ID_M_UP => d.minute = alarms::step_minute(d.minute, 5),
            ID_AMPM => d.hour = (d.hour + 12) % 24,
            ID_REP => d.days = 0,
            x if x == ID_REP + 1 => d.days = alarms::EVERY_DAY,
            x if x == ID_REP + 2 => d.days = workdays(),
            x if x == ID_REP + 3 => {
                // Custom: start from today's weekday when nothing is picked yet.
                if d.days == 0 || d.days == alarms::EVERY_DAY {
                    d.days = 1 << sys::local_weekday();
                }
            }
            ID_DAY..=336 => d.days ^= 1 << (id - ID_DAY),
            ID_TONE => {
                d.tone = d.tone.next();
                self.preview();
            }
            ID_PLAY => {
                if alarm_sound::playing() && self.rings.is_empty() {
                    alarm_sound::stop();
                } else {
                    self.preview();
                }
            }
            ID_FILE => {
                self.picking = true;
                pick_file();
            }
            ID_SNZ..=352 => d.snooze = alarms::SNOOZE_CHOICES[(id - ID_SNZ) as usize],
            ID_SAVE => {
                if c.text_focused(Act::Alarm, ID_LABEL) {
                    c.blur_text();
                }
                self.save_draft(c);
                return;
            }
            ID_DELETE => {
                self.delete_draft(c);
                return;
            }
            ID_BACK => {
                self.close_edit(c);
                return;
            }
            _ => {}
        }
        c.redraw();
    }
}

/// On / off switch.
fn switch(v: &mut View, id: i32, r: Rect, on: bool, a: f32) {
    v.region(id, r, Hit::Button);
    let h = r.bottom - r.top;
    let bg = if on { v.accent(a) } else { v.fill(a * if v.hover(r) { 2.2 } else { 1.6 }) };
    v.fill_round(r, h / 2.0, bg);
    let d = h - 6.0;
    let right = on != v.rtl();
    let x = if right { r.right - 3.0 - d } else { r.left + 3.0 };
    v.fill_round(rc(x, r.top + 3.0, x + d, r.bottom - 3.0), d / 2.0, gfx::rgba(0xFFFFFF, a));
}

impl Activity for Alarms {
    fn active(&self) -> bool {
        self.on() && (!self.rings.is_empty() || self.page != Page::Closed || !self.missed.is_empty())
    }
    fn urgency(&self) -> i32 {
        if self.on() && !self.rings.is_empty() {
            URG_IMPORTANT + 10 // above timer / reminder alerts
        } else {
            0
        }
    }
    fn compact_width(&self) -> f32 {
        if let Some(r) = self.rings.first() {
            let t = sys::fmt_hm(r.alarm.hour, r.alarm.minute);
            let lw = if r.alarm.label.is_empty() { text_width(&tr("Alarm"), 12.0, false) } else { text_width(&r.alarm.label, 12.0, false).min(150.0) };
            return 40.0 + num_width(&t, 13.0, true) + lw;
        }
        if !self.missed.is_empty() && self.page == Page::Closed {
            return 250.0;
        }
        210.0
    }
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32) {
        let (fg, dim) = (v.fg(a), v.dim(a));
        let ic = v.mir(rc(r.left, r.top, r.left + 22.0, r.bottom), r);
        v.icon(GLYPH, ic, gfx::rgba(ORANGE, a), 14.0);
        if let Some(ring) = self.rings.first() {
            let t = sys::fmt_hm(ring.alarm.hour, ring.alarm.minute);
            let tw = num_width(&t, 13.0, true) + 4.0;
            v.label_b(&t, v.mir(rc(r.left + 28.0, r.top, r.left + 28.0 + tw, r.bottom), r), fg, 13.0);
            let l = if ring.alarm.label.is_empty() { tr("Alarm") } else { ring.alarm.label.clone() };
            v.label(&l, v.mir(rc(r.left + 34.0 + tw, r.top, r.right, r.bottom), r), dim, 12.0);
            return;
        }
        if self.page == Page::Closed {
            if let Some(m) = self.missed.last() {
                let s = trf!("Missed alarm at %s", sys::fmt_hm(m.hour, m.minute));
                v.label_b(&s, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
                return;
            }
        }
        v.label_b(&tr("Alarms"), v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), fg, 12.0);
        if let Some((_, at)) = alarms::next_due(&self.list) {
            let s = sys::fmt_clock(at);
            v.label_ex(&s, v.mir(rc(r.left + 28.0, r.top, r.right, r.bottom), r), dim, 12.0, false, Align::Trailing, false);
        }
    }
    fn expanded_size(&self) -> (f32, f32) {
        if !self.rings.is_empty() {
            return (420.0, 128.0);
        }
        match self.page {
            Page::Edit => (440.0, 36.0 + 50.0 + 34.0 + 32.0 + 32.0 + 32.0 + 26.0 + PAD_V),
            Page::List => (420.0, 56.0 + self.list_rows() as f32 * ROW_H + 34.0 + PAD_V),
            Page::Closed => (400.0, 28.0 + self.missed.len().min(3) as f32 * 22.0 + 36.0 + PAD_V),
        }
    }
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32) {
        if !self.rings.is_empty() {
            self.paint_ring(v, r, a);
            return;
        }
        match self.page {
            Page::Edit => self.paint_edit(v, r, a),
            Page::List => self.paint_list(v, r, a),
            Page::Closed => self.paint_missed(v, r, a),
        }
    }
    fn on_action(&mut self, c: &mut Ctl, id: i32) {
        if !self.rings.is_empty() {
            match id {
                ID_STOP => self.stop_ring(c),
                ID_SNOOZE => self.snooze_ring(c),
                _ => {}
            }
            return;
        }
        match id {
            ID_DISMISS => {
                self.missed.clear();
                c.peek(Act::Alarm, 0);
                c.update();
            }
            ID_ADD => self.open_edit(c, None),
            ID_ROW..=199 => {
                if let Some(al) = self.list.get((id - ID_ROW) as usize).cloned() {
                    self.open_edit(c, Some(al));
                }
            }
            ID_TOG..=299 => self.toggle((id - ID_TOG) as usize, c),
            300..=399 => self.edit_action(id, c),
            _ => {}
        }
    }
    fn on_right_click(&mut self, c: &mut Ctl, id: i32) {
        // Right-click a row: switch it on / off.
        if (ID_ROW..=199).contains(&id) && self.rings.is_empty() {
            self.toggle((id - ID_ROW) as usize, c);
        }
    }
    fn on_slider(&mut self, c: &mut Ctl, id: i32, frac: f32, done: bool) {
        if id == ID_VOL {
            self.draft.volume = (frac.clamp(0.0, 1.0) * 100.0).round() as u32;
            if done {
                self.preview();
            }
            c.redraw();
        }
    }
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, d: f32) -> bool {
        let step = if d > 0.0 { 1 } else { -1 };
        match (self.page, id) {
            (Page::Edit, ID_H_VAL) => self.draft.hour = alarms::step_hour(self.draft.hour, step),
            (Page::Edit, ID_M_VAL) => self.draft.minute = alarms::step_minute(self.draft.minute, step),
            (Page::List, _) if id == ID_LIST || (ID_ROW..300).contains(&id) => {
                let max = self.list.len().saturating_sub(self.list_rows()) as i32;
                let ns = (self.scroll as i32 - step).clamp(0, max);
                if ns as usize == self.scroll {
                    return max > 0;
                }
                self.scroll = ns as usize;
            }
            _ => return false,
        }
        c.redraw();
        true
    }
    fn on_char(&mut self, _c: &mut Ctl, ch: char) {
        if self.page == Page::Edit && self.rings.is_empty() && self.draft.label.chars().count() < 60 {
            self.draft.label.push(ch);
        }
    }
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {
        if c.text_focused(Act::Alarm, ID_KEYS) {
            if vk == VK_SPACE.0 as u32 && !self.rings.is_empty() {
                self.snooze_ring(c);
            }
            return;
        }
        if vk == VK_RETURN.0 as u32 {
            c.blur_text();
        } else if vk == VK_BACK.0 as u32 {
            if ctrl {
                self.draft.label.clear();
            } else {
                self.draft.label.pop();
            }
        }
    }
    fn on_escape(&mut self, c: &mut Ctl) -> bool {
        if c.text_focused(Act::Alarm, ID_KEYS) && !self.rings.is_empty() {
            self.stop_ring(c);
            return true;
        }
        false
    }
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {
        self.shown_exp = shown && expanded;
        if (!shown || !expanded) && self.page != Page::Closed && !self.picking && !c.text_focused(Act::Alarm, ID_LABEL) {
            // Closing the notch closes the list / editor (an unsaved edit is dropped).
            if self.page == Page::Edit && self.rings.is_empty() && alarm_sound::playing() {
                alarm_sound::stop();
            }
            self.page = Page::Closed;
            c.update();
        }
        self.schedule_tick();
    }
}
