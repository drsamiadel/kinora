//! The notch core: one [`Surface`] owning all notch state ([`Notch`]), activity selection,
//! the morphing shape (springs on width / height / radius / expansion / alpha / cross-fade),
//! input routing and painting.
//!
//! ## Re-entrancy rules (the C++ notch crashed in -O2 builds)
//!
//! All state lives in the surface's handler. Surface callbacks get `&mut Notch` directly.
//! Everything else (timers, COM callbacks forwarded with `runtime::post`, events, hotkeys)
//! goes through [`with`], which borrows the state only if it is free and otherwise retries on
//! the next loop turn (`runtime::defer`) — never a double borrow. Activities never call the
//! core directly: they push [`Cmd`]s into a [`Ctl`] that the core applies after the call.
//! Work that runs a modal loop (OLE drag-out) runs outside the borrow.
//!
//! ## Pointer model
//!
//! The window is click-through (`WS_EX_TRANSPARENT`) unless [`Core::ptr`] says otherwise, so
//! clicks, drags and the wheel over the pill reach the app below. A cursor poll (only while the
//! notch is on screen) installs the low-level mouse hook ([`crate::ptrhook`]) while the cursor is
//! near; hook events, polls and the window's own mouse messages feed [`HoverIntent`], whose
//! decision ([`PtrDecision`]) makes the window interactive (rest ~0.3 s on the pill), drop-ready
//! (a file dragged in) or click-through again (left, or a press that belongs to the app below).
//! [`SurfaceHandler::hit`] only claims the visible shape.

use std::cell::RefCell;
use std::collections::HashMap;

use kinora_shell_core::gfx::{self, Canvas, MonitorInfo, MouseButton, Spring, Surface, SurfaceCtx, SurfaceHandler};
use kinora_shell_core::runtime::{self, TimerId};
use kinora_shell_core::{services, settings, shell, util};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, ReleaseCapture, VK_CONTROL, VK_ESCAPE, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetClipCursor, GetWindowLongW, GWL_STYLE, WS_CAPTION, GetCursorInfo, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsWindow, IsZoomed,
    LoadCursorW, SetCursor, SetForegroundWindow, WindowFromPoint, CURSORINFO, CURSOR_SHOWING, CURSOR_SUPPRESSED, GA_ROOT, IDC_SIZEWE,
};
use windows_numerics::Matrix3x2;

use crate::view::*;
use crate::logic::{self, ping_level, HoverIntent, Ping, PtrDecision, DWELL_GAME_S, DWELL_S};
use crate::{alarm, assistant, audio, downloads, faith, hints, home, listen, media, note, ptrhook, quran, rec, record, shelf, sysinfo, tasks, timer, toast};

/// Who gets the mouse over the notch window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ptr {
    /// Click-through (the default): everything reaches the window below.
    Through,
    /// The user rested on the pill (or it is open under the cursor): the notch takes clicks.
    Hover,
    /// A file is being dragged in: hit-testable for the shelf's drop target, not expanded.
    Drop,
}

/// Cursor poll interval while the cursor is near the notch (the mouse hook is installed).
const POLL_NEAR_MS: u32 = 100;
/// Cursor poll interval otherwise (only while the notch is on screen).
const POLL_FAR_MS: u32 = 250;
/// A press held this long on a button is a long press (secondary action).
const LONG_PRESS_S: f64 = 0.5;

/// Settings key: the notch's centre along the top edge, as a fraction of the monitor's width
/// (0.5 = centre). Changed by dragging the open notch (see [`Drag`]).
pub const KEY_POS_X: &str = "notch.posX";

/// Put the notch back in the middle of the top edge (animated through the setting change).
pub fn reset_position() {
    settings::set_num(KEY_POS_X, 0.5);
}

/// A press on an empty part of the open notch, which becomes a move along the top edge once the
/// cursor travels [`logic::MOVE_START`] DIPs. Screen coordinates (the window moves under the
/// cursor, so window-relative ones would drift).
#[derive(Clone, Copy, Debug)]
struct Drag {
    /// Where the press started (physical px, screen).
    start: POINT,
    /// Cursor x minus the notch centre at the press (physical px), kept while moving.
    grab: f32,
    /// The notch centre now (physical px from the monitor's left edge).
    cx: f32,
    /// Moved far enough: the notch follows the cursor (until then it is a plain press).
    active: bool,
}

/// Microphone / camera use, from the ConsentStore watcher.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Privacy {
    /// Some app uses the microphone.
    pub mic: bool,
    /// Some app uses the camera.
    pub cam: bool,
    /// Who uses the microphone.
    pub mic_apps: String,
    /// Who uses the camera.
    pub cam_apps: String,
}

/// Every activity.
pub struct Acts {
    pub home: home::Home,
    pub media: media::Media,
    pub quran: quran::Quran,
    pub rec: rec::Rec,
    pub record: record::Record,
    pub timer: timer::Timer,
    pub tasks: tasks::Tasks,
    pub shelf: shelf::Shelf,
    pub sys: sysinfo::SysPill,
    pub volume: audio::Volume,
    pub toast: toast::Toasts,
    pub faith: faith::Faith,
    pub note: note::Note,
    pub alarm: alarm::Alarms,
    pub listen: listen::Listen,
    pub hint: hints::HintCard,
    pub assistant: assistant::Assistant,
    pub downloads: downloads::Downloads,
}

impl Acts {
    fn new() -> Acts {
        Acts {
            home: home::Home::default(),
            media: media::Media::default(),
            quran: quran::Quran::default(),
            rec: rec::Rec::default(),
            record: record::Record::default(),
            timer: timer::Timer::default(),
            tasks: tasks::Tasks::default(),
            shelf: shelf::Shelf::default(),
            sys: sysinfo::SysPill::default(),
            volume: audio::Volume::default(),
            toast: toast::Toasts::default(),
            faith: faith::Faith::default(),
            note: note::Note::default(),
            alarm: alarm::Alarms::default(),
            listen: listen::Listen::default(),
            hint: hints::HintCard::default(),
            assistant: assistant::Assistant::default(),
            downloads: downloads::Downloads::default(),
        }
    }
    /// Activity by id.
    pub fn get(&mut self, a: Act) -> &mut dyn Activity {
        match a {
            Act::Home => &mut self.home,
            Act::Media => &mut self.media,
            Act::Quran => &mut self.quran,
            Act::Rec => &mut self.rec,
            Act::Record => &mut self.record,
            Act::Timer => &mut self.timer,
            Act::Tasks => &mut self.tasks,
            Act::Shelf => &mut self.shelf,
            Act::Sys => &mut self.sys,
            Act::Volume => &mut self.volume,
            Act::Toast => &mut self.toast,
            Act::Faith => &mut self.faith,
            Act::Note => &mut self.note,
            Act::Alarm => &mut self.alarm,
            Act::Listen => &mut self.listen,
            Act::Hint => &mut self.hint,
            Act::Assistant => &mut self.assistant,
            Act::Downloads => &mut self.downloads,
        }
    }
    /// Activity by id (shared).
    pub fn get_ref(&self, a: Act) -> &dyn Activity {
        match a {
            Act::Home => &self.home,
            Act::Media => &self.media,
            Act::Quran => &self.quran,
            Act::Rec => &self.rec,
            Act::Record => &self.record,
            Act::Timer => &self.timer,
            Act::Tasks => &self.tasks,
            Act::Shelf => &self.shelf,
            Act::Sys => &self.sys,
            Act::Volume => &self.volume,
            Act::Toast => &self.toast,
            Act::Faith => &self.faith,
            Act::Note => &self.note,
            Act::Alarm => &self.alarm,
            Act::Listen => &self.listen,
            Act::Hint => &self.hint,
            Act::Assistant => &self.assistant,
            Act::Downloads => &self.downloads,
        }
    }
}

/// Core state (shape, selection, pointer).
pub struct Core {
    was: HashMap<Act, bool>,
    mru: Vec<Act>,
    pub cur: Act,
    prev: Option<Act>,
    pub shown: Option<Act>,
    shown_exp: bool,
    regs: Vec<Reg>,
    hover_reg: i32,
    input: InputState,
    hover_exp: bool,
    sticky: bool,
    pub shell_hidden: bool,
    pub fullscreen: bool,
    hidden: bool,
    suppressed: bool,
    force_until: f64,
    force_act: Option<Act>,
    leave_t: TimerId,
    peek_t: TimerId,
    stick_t: TimerId,
    sw: Spring,
    sh: Spring,
    sr: Spring,
    se: Spring,
    sa: Spring,
    sf: Spring,
    /// Centre of the notch along the top edge (physical px from the monitor's left edge).
    sx: Spring,
    /// Monitor `sx` was computed for (it jumps, not slides, to another monitor).
    sx_mon: isize,
    /// A press on an empty part of the open notch (moving the notch).
    drag: Option<Drag>,
    anim: bool,
    win_w: f32,
    win_h: f32,
    pub mon: MonitorInfo,
    shape: Rect,
    compact_press: bool,
    press_kind: Hit,
    press_rect: Rect,
    px: f32,
    py: f32,
    prev_fg: HWND,
    wheel_acc: f32,
    pub privacy: Privacy,
    pub mic_muted: bool,
    /// Who gets the mouse (the window is click-through unless the user shows intent).
    pub ptr: Ptr,
    /// Pointer intent over the pill (hook + polls).
    intent: HoverIntent,
    /// Re-decide when the rest over the pill is long enough.
    dwell_t: TimerId,
    /// Cheap cursor poll that installs the mouse hook near the notch.
    prox_t: TimerId,
    /// Cursor over the (possibly hidden) pill: reveals a hidden-until-needed notch.
    near: bool,
    /// When the left button went down on the notch (long press).
    press_at: f64,
    /// When the user last picked an activity (wheel / arrows / opening one); the Quran
    /// activity does not take the notch back for [`QURAN_YIELD_SECS`] after that.
    picked_at: f64,
    /// Latest `"net.ping"` reading, shown as a pill in the compact notch (None = hidden).
    pub ping: Option<Ping>,
    ping_t: TimerId,
}

/// The notch: core + activities. Owned by the surface.
pub struct Notch {
    pub core: Core,
    pub acts: Acts,
}

thread_local! {
    static SURF: RefCell<Option<Surface<Notch>>> = const { RefCell::new(None) };
}

/// The notch surface while it runs.
pub fn surface() -> Option<Surface<Notch>> {
    SURF.with(|s| s.try_borrow().ok().and_then(|s| s.clone()))
}

/// Is the notch running?
pub fn running() -> bool {
    surface().is_some()
}

/// Run `f` on the notch state now, or as soon as it is free (next loop turn). No-op when the
/// notch is not running. Shell thread only.
pub fn with(f: impl FnOnce(&mut Notch, &mut Ctl) + 'static) {
    with_tries(f, 0);
}

fn with_tries(f: impl FnOnce(&mut Notch, &mut Ctl) + 'static, tries: u32) {
    let Some(s) = surface() else { return };
    let Some(mut n) = s.try_state_mut() else {
        // Busy (we are inside one of the notch's own callbacks): retry outside of it.
        match tries {
            0 => runtime::defer(move || with_tries(f, 1)),
            1..=60 => {
                runtime::after(16, move || with_tries(f, tries + 1));
            }
            _ => util::log("notch: state busy for 1 s, dropped an update"),
        }
        return;
    };
    let mut c = n.ctl(&s);
    f(&mut n, &mut c);
    n.apply(c, &s);
}

/// Like [`with`] but only when the state is free right now.
pub fn with_now<R>(f: impl FnOnce(&mut Notch, &mut Ctl, &SurfaceCtx) -> R) -> Option<R> {
    let s = surface()?;
    let mut n = s.try_state_mut()?;
    let mut c = n.ctl(&s);
    let r = f(&mut n, &mut c, &s);
    n.apply(c, &s);
    Some(r)
}

// ---- lifecycle ---------------------------------------------------------------------------------

/// Create the window and start every enabled activity.
pub fn start() -> bool {
    if running() {
        return true;
    }
    let n = Notch { core: Core::new(), acts: Acts::new() };
    // Click-through from the start: the notch takes the mouse only on intent (see `ptr_eval`).
    want_click_through(true);
    let s = match Surface::create("Kinora Notch", true, true, n) {
        Ok(s) => s,
        Err(e) => {
            util::log(format!("notch: surface failed: {e}"));
            return false;
        }
    };
    SURF.with(|x| *x.borrow_mut() = Some(s));
    with_now(|n, c, s| n.init(c, s));
    true
}

/// Stop every activity and destroy the window.
pub fn stop() {
    let Some(s) = surface() else { return };
    if with_now(|n, c, s| n.shutdown(c, s)).is_none() {
        util::log("notch: stop while busy; releasing anyway");
    }
    drop(s);
    let s = SURF.with(|x| x.borrow_mut().take());
    drop(s); // destroys the window (and drops activity state)
}

fn now() -> f64 {
    util::now()
}

impl Core {
    fn new() -> Core {
        let mut sw = Spring::new(80.0);
        let mut sh = Spring::new(4.0);
        let mut sr = Spring::new(2.0);
        for s in [&mut sw, &mut sh, &mut sr] {
            s.stiffness = 320.0;
            s.damping = 27.0;
        }
        let se = Spring { stiffness: 260.0, damping: 30.0, ..Spring::new(0.0) };
        let sa = Spring { stiffness: 220.0, damping: 30.0, ..Spring::new(0.0) };
        let sf = Spring { stiffness: 240.0, damping: 32.0, ..Spring::new(1.0) };
        let sx = Spring { stiffness: 300.0, damping: 30.0, ..Spring::new(0.0) };
        Core {
            was: HashMap::new(),
            mru: Vec::new(),
            cur: Act::Home,
            prev: None,
            shown: None,
            shown_exp: false,
            regs: Vec::new(),
            hover_reg: -1,
            input: InputState { mx: -1.0, my: -1.0, ..Default::default() },
            hover_exp: false,
            sticky: false,
            shell_hidden: false,
            fullscreen: false,
            hidden: false,
            suppressed: false,
            force_until: 0.0,
            force_act: None,
            leave_t: TimerId(0),
            peek_t: TimerId(0),
            stick_t: TimerId(0),
            sw,
            sh,
            sr,
            se,
            sa,
            sf,
            sx,
            sx_mon: 0,
            drag: None,
            anim: false,
            win_w: 0.0,
            win_h: 0.0,
            mon: gfx::primary(),
            shape: rc(0.0, 0.0, 0.0, 0.0),
            compact_press: false,
            press_kind: Hit::Button,
            press_rect: rc(0.0, 0.0, 0.0, 0.0),
            px: 0.0,
            py: 0.0,
            prev_fg: HWND::default(),
            wheel_acc: 0.0,
            privacy: Privacy::default(),
            mic_muted: false,
            ptr: Ptr::Through,
            intent: HoverIntent::default(),
            dwell_t: TimerId(0),
            prox_t: TimerId(0),
            near: false,
            press_at: 0.0,
            picked_at: 0.0,
            ping: None,
            ping_t: TimerId(0),
        }
    }

    fn mru_front(&mut self, a: Act) {
        self.mru.retain(|x| *x != a);
        self.mru.insert(0, a);
    }

    /// Width reserved for the ping pill in the compact notch.
    fn ping_w(&self) -> f32 {
        if self.ping.is_some() {
            PING_W
        } else {
            0.0
        }
    }

    /// Privacy / mic-mute dots are shown.
    pub fn has_dots(&self) -> bool {
        (settings::get_bool("notch.privacy", true) && (self.privacy.mic || self.privacy.cam))
            || (settings::get_bool("notch.micmute", true) && self.mic_muted)
    }

    fn top_y(&self) -> f32 {
        if attached() {
            0.0
        } else {
            8.0
        }
    }
}

impl Notch {
    fn ctl(&self, s: &SurfaceCtx) -> Ctl {
        Ctl { cmds: Vec::new(), shown: self.core.shown, expanded: self.core.se.target > 0.5, text: self.core.input.text, hwnd: s.hwnd() }
    }

    fn refresh_ctl(&self, c: &mut Ctl) {
        c.shown = self.core.shown;
        c.expanded = self.core.se.target > 0.5;
        c.text = self.core.input.text;
    }

    /// Apply the requests activities made.
    pub(crate) fn apply(&mut self, mut c: Ctl, s: &SurfaceCtx) {
        let (mut need_update, mut need_redraw, mut rounds) = (false, false, 0);
        loop {
            let cmds = std::mem::take(&mut c.cmds);
            if cmds.is_empty() {
                if need_update && rounds < 16 {
                    need_update = false;
                    rounds += 1;
                    self.update(s, &mut c);
                    self.refresh_ctl(&mut c);
                    continue;
                }
                break;
            }
            for cmd in cmds {
                match cmd {
                    Cmd::Update => need_update = true,
                    Cmd::Redraw => need_redraw = true,
                    Cmd::Peek(a, ms) => {
                        self.peek(a, ms);
                        need_update = true;
                    }
                    Cmd::Select(a) => {
                        if a != Act::Quran {
                            self.core.picked_at = now();
                        }
                        self.core.mru_front(a);
                        need_update = true;
                    }
                    Cmd::Stick(e) => {
                        self.stick(e);
                        need_update = true;
                    }
                    Cmd::FocusText(a, id) => {
                        self.focus_text(a, id, s);
                        need_update = true;
                    }
                    Cmd::BlurText => {
                        self.blur_text(s, &mut c);
                        need_update = true;
                    }
                    Cmd::Toast(t) => self.toast(t, &mut c),
                    Cmd::Run(f) => f(self, &mut c),
                    Cmd::DragOut(paths) => {
                        let h = s.hwnd();
                        runtime::defer(move || shelf::drag_out(h, paths));
                    }
                }
                self.refresh_ctl(&mut c);
            }
        }
        if need_redraw {
            self.redraw(s);
        }
    }

    fn init(&mut self, c: &mut Ctl, s: &SurfaceCtx) {
        self.pick_monitor();
        if settings::get_int("notch.monitor", 0) == 1 {
            self.core.mon = gfx::monitor_at(shell::cursor());
        }
        self.place(s, true);
        self.acts.toast.start();
        self.acts.tasks.start(c);
        self.acts.alarm.start(c);
        self.acts.downloads.start(c);
        self.sync_subsystems(c, s);
        self.core.fullscreen = util::foreground_is_fullscreen(Some(self.core.mon.handle));
        // Things already there at startup (pending tasks, parked files) don't take over the
        // clock; only activities that start later do. The system pill shows when enabled.
        for a in ALL {
            let act = self.acts.get_ref(a).active();
            self.core.was.insert(a, act);
        }
        if self.acts.sys.active() {
            self.core.mru_front(Act::Sys);
        }
        c.update();
    }

    fn shutdown(&mut self, c: &mut Ctl, s: &SurfaceCtx) {
        self.blur_text(s, c);
        c.cmds.clear();
        for t in [&mut self.core.leave_t, &mut self.core.peek_t, &mut self.core.stick_t, &mut self.core.ping_t, &mut self.core.dwell_t, &mut self.core.prox_t] {
            runtime::cancel(std::mem::take(t));
        }
        ptrhook::set_installed(None);
        if let Some(a) = self.core.shown.take() {
            self.acts.get(a).on_show(c, false, false);
        }
        crate::privacy::stop();
        self.acts.shelf.stop(s.hwnd());
        self.acts.volume.stop();
        self.acts.media.stop();
        self.acts.quran.stop();
        self.acts.listen.stop();
        self.acts.timer.stop();
        self.acts.tasks.stop();
        self.acts.sys.stop();
        self.acts.toast.stop();
        self.acts.hint.stop();
        self.acts.assistant.stop();
        self.acts.downloads.stop();
        self.acts.rec.stop();
        self.acts.record.stop();
        self.acts.home.stop();
        self.acts.faith.stop();
        self.acts.alarm.stop();
        c.cmds.clear();
        s.show(false);
    }

    /// Start / stop subsystems after a settings change.
    pub fn sync_subsystems(&mut self, c: &mut Ctl, s: &SurfaceCtx) {
        if settings::get_bool("notch.media", true) {
            self.acts.media.start();
        } else {
            self.acts.media.stop();
        }
        if settings::get_bool("notch.volume", true) || settings::get_bool("notch.devices", true) {
            self.acts.volume.start();
        } else {
            self.acts.volume.stop();
        }
        if settings::get_bool("notch.shelf", true) {
            self.acts.shelf.start(s.hwnd());
        } else {
            self.acts.shelf.stop(s.hwnd());
        }
        if settings::get_bool("notch.privacy", true) {
            crate::privacy::start();
        } else {
            crate::privacy::stop();
            self.core.privacy = Privacy::default();
        }
        if !settings::get_bool("notch.timer", true) {
            self.acts.timer.stop();
        }
        self.acts.alarm.sync(c);
        if !settings::get_bool("notch.sys", false) {
            self.acts.sys.stop();
        }
        c.update();
    }

    /// A `notch.*` setting changed.
    pub fn on_setting(&mut self, key: &str, c: &mut Ctl, s: &SurfaceCtx) {
        self.sync_subsystems(c, s);
        if key == "notch.style" || key == "notch.size" || key == "notch.monitor" || key == settings::ALL {
            if key == "notch.monitor" && settings::get_int("notch.monitor", 0) == 1 {
                self.core.mon = gfx::monitor_at(shell::cursor());
            }
            self.pick_monitor();
            self.core.win_w = 0.0;
            self.core.win_h = 0.0;
            self.place(s, true);
        }
        c.update();
        c.redraw();
    }

    /// Displays changed.
    pub fn on_display(&mut self, c: &mut Ctl, s: &SurfaceCtx) {
        self.pick_monitor();
        self.place(s, true);
        c.update();
    }

    /// The foreground window changed.
    pub fn on_activated(&mut self, h: HWND, c: &mut Ctl, s: &SurfaceCtx) {
        if settings::get_int("notch.monitor", 0) == 1 && h != s.hwnd() {
            let m = gfx::monitor_at(shell::cursor());
            if m.handle != self.core.mon.handle {
                self.core.mon = m;
                self.place(s, true);
                c.update();
            }
        }
        let fs = util::foreground_is_fullscreen(Some(self.core.mon.handle));
        if fs != self.core.fullscreen {
            log::info!("notch: foreground full-screen = {fs}");
            self.core.fullscreen = fs;
            c.update();
        }
    }

    /// Expand / collapse hotkey.
    pub fn toggle_hotkey(&mut self, c: &mut Ctl) {
        if self.core.se.target > 0.5 {
            self.collapse(c);
        } else {
            c.stick(true);
        }
    }

    /// Collapse now (it stays collapsed while the cursor rests on it, until clicked).
    pub fn collapse(&mut self, c: &mut Ctl) {
        self.core.sticky = false;
        self.core.hover_exp = false;
        self.core.force_until = 0.0;
        c.blur_text();
        c.update();
    }

    /// `services::notch_toast` provider.
    pub fn service_toast(&mut self, glyph: &str, title: &str, text: &str, ms: u32, c: &mut Ctl) {
        let important = services::is_important(glyph);
        if !important && !settings::get_bool("notch.toasts", true) {
            return;
        }
        let ms = if ms > 0 { ms } else { 3000 };
        c.toast(ToastReq::new(services::strip_important(glyph), title, text, ms, important));
    }

    fn toast(&mut self, t: ToastReq, c: &mut Ctl) {
        if !t.important && services::dnd_active() {
            return;
        }
        self.acts.toast.push(t, c);
    }

    // ---- selection & shape -------------------------------------------------------------------

    fn cycle_list(&self) -> Vec<Act> {
        ALL.into_iter().filter(|a| {
            let x = self.acts.get_ref(*a);
            x.cyclable() && x.active()
        })
        .collect()
    }

    fn choose(&self) -> Act {
        let mut best: Option<Act> = None;
        let mut bu = 0;
        for a in ALL {
            let x = self.acts.get_ref(a);
            if !x.active() {
                continue;
            }
            let u = x.urgency();
            if u > bu {
                bu = u;
                best = Some(a);
            }
        }
        if let Some(b) = best {
            return b;
        }
        if let Some(f) = self.core.force_act {
            if self.acts.get_ref(f).active() && now() < self.core.force_until {
                return f;
            }
        }
        for a in &self.core.mru {
            let x = self.acts.get_ref(*a);
            if x.active() && x.cyclable() {
                return *a;
            }
        }
        Act::Home
    }

    fn want_expanded(&self) -> bool {
        let k = &self.core;
        if k.input.text.map(|t| t.0) == Some(k.cur) {
            return true;
        }
        if k.input.pressing && k.press_kind == Hit::Slider {
            return true;
        }
        if k.drag.is_some_and(|d| d.active) {
            return true;
        }
        if now() < k.force_until && (k.force_act.is_none() || k.force_act == Some(k.cur)) {
            return true;
        }
        k.hover_exp || k.sticky
    }

    fn pick_monitor(&mut self) {
        let k = &mut self.core;
        if settings::get_int("notch.monitor", 0) == 1 && !k.mon.handle.is_invalid() {
            let r = k.mon.rect;
            k.mon = gfx::monitor_at(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
        } else {
            k.mon = gfx::primary();
        }
    }

    /// Where the notch centre belongs (physical px from the monitor's left edge): under the
    /// cursor while it is being moved, else the stored `notch.posX` on the current monitor, kept
    /// on screen for the current (or coming) width — an open notch near an edge is held further
    /// in than the compact pill.
    fn x_target(&self) -> f32 {
        let k = &self.core;
        if let Some(d) = k.drag.filter(|d| d.active) {
            return d.cx;
        }
        let width = (k.mon.rect.right - k.mon.rect.left) as f32;
        let frac = settings::get_num(KEY_POS_X, 0.5);
        logic::pos_center(width, frac, self.half_px(k.sw.x.max(k.sw.target)))
    }

    /// Half the room (physical px) a shape `w` units wide needs on the current monitor.
    fn half_px(&self, w: f32) -> f32 {
        let k = &self.core;
        (w / 2.0 + logic::EDGE_GAP) * k.mon.scale * ui()
    }

    fn place(&mut self, s: &SurfaceCtx, settle: bool) {
        // First placement, another monitor, or coming back on screen: no slide.
        let mon_id = self.core.mon.handle.0 as isize;
        if self.core.sx_mon != mon_id || !s.visible() {
            let t = self.x_target();
            self.core.sx.snap(t);
            self.core.sx_mon = mon_id;
        }
        let k = &mut self.core;
        let need_w = k.sw.x.max(k.sw.target) + 56.0;
        let need_h = k.top_y() + k.sh.x.max(k.sh.target) + 34.0;
        if settle || need_w > k.win_w || need_h > k.win_h {
            k.win_w = if settle { need_w } else { need_w + 24.0 };
            k.win_h = if settle { need_h } else { need_h + 16.0 };
        }
        let px = k.mon.scale * ui();
        let (w, h) = ((k.win_w * px).ceil() as i32, (k.win_h * px).ceil() as i32);
        let cx = k.mon.rect.left + k.sx.x.round() as i32;
        let r = RECT { left: cx - w / 2, top: k.mon.rect.top, right: cx - w / 2 + w, bottom: k.mon.rect.top + h };
        let b = s.bounds();
        if (r.left, r.top, r.right, r.bottom) != (b.left, b.top, b.right, b.bottom) {
            s.set_bounds(r);
        }
    }

    fn notify_show(&mut self, s: &SurfaceCtx, c: &mut Ctl) {
        let k = &self.core;
        let vis = s.visible() && !k.suppressed && !k.hidden;
        let sh = if vis { Some(k.cur) } else { None };
        let e = k.se.target > 0.5;
        if sh != k.shown {
            let old = k.shown;
            self.core.shown = sh;
            self.core.shown_exp = e;
            self.refresh_ctl(c);
            if let Some(o) = old {
                self.acts.get(o).on_show(c, false, false);
            }
            if let Some(n) = sh {
                self.acts.get(n).on_show(c, true, e);
            }
        } else if let Some(n) = sh {
            if e != k.shown_exp {
                self.core.shown_exp = e;
                self.refresh_ctl(c);
                self.acts.get(n).on_show(c, true, e);
            }
        }
    }

    /// Re-evaluate the selected activity and the target shape.
    fn update(&mut self, s: &SurfaceCtx, c: &mut Ctl) {
        for a in ALL {
            let x = self.acts.get_ref(a);
            let act = x.active();
            let was = self.core.was.get(&a).copied().unwrap_or(false);
            // The Quran only comes to the front when it may (see `quran_may_take_focus`).
            if act && !was && x.cyclable() && a != Act::Home && (a != Act::Quran || self.quran_may_take_focus()) {
                self.core.mru_front(a);
            }
            self.core.was.insert(a, act);
        }
        let sel = self.choose();
        if sel != self.core.cur {
            self.core.prev = Some(self.core.cur);
            self.core.cur = sel;
            self.core.sf.x = 0.0;
            self.core.sf.v = 0.0;
            self.core.sf.target = 1.0;
            if let Some((t, _)) = self.core.input.text {
                if t != sel {
                    runtime::defer(|| {
                        with(|n, c| {
                            if n.core.input.text.is_some_and(|(t, _)| t != n.core.cur) {
                                c.blur_text();
                            }
                        })
                    });
                }
            }
        }
        let exp = self.want_expanded();
        let dots = self.core.has_dots();
        let ping_w = self.core.ping_w();
        let cur = self.acts.get_ref(self.core.cur);
        let (mut tw, mut th, mut tr) = if exp {
            let (w, h) = cur.expanded_size();
            (w, h, if attached() { 22.0 } else { 26.0 })
        } else {
            let th = compact_h();
            ((th * 2.0).max(cur.compact_width() + if dots { 14.0 } else { 0.0 } + ping_w), th, if attached() { th * 0.42 } else { th / 2.0 })
        };
        let k = &mut self.core;
        k.hidden = !exp && k.cur == Act::Home && settings::get_bool("notch.hideIdle", false) && !k.input.hover && !k.near && !dots && k.ping.is_none();
        // During a game session Game Mode's "hide the notch" choice decides; elsewhere the
        // notch's own "hide over full-screen apps" setting does.
        let in_game = kinora_shell_core::services::game_active();
        let fs_hide = if in_game {
            settings::get_bool("game.hideShell", true)
        } else {
            settings::get_bool("notch.hideFullscreen", true)
        };
        let was = k.suppressed;
        k.suppressed = (k.shell_hidden || (k.fullscreen && fs_hide)) && cur.urgency() < URG_IMPORTANT;
        if was != k.suppressed {
            log::info!("notch: suppressed = {} (shell_hidden {}, fullscreen {})", k.suppressed, k.shell_hidden, k.fullscreen);
        }
        if k.hidden {
            (tw, th, tr) = (120.0, if attached() { 4.0 } else { 6.0 }, 2.0);
        }
        k.sw.target = tw;
        k.sh.target = th;
        k.sr.target = tr;
        k.se.target = if exp { 1.0 } else { 0.0 };
        k.sa.target = if k.hidden || k.suppressed { 0.0 } else { 1.0 };
        let xt = self.x_target();
        let k = &mut self.core;
        k.sx.target = xt;
        if !k.suppressed && !s.visible() {
            self.place(s, true);
            s.show(true);
        }
        self.refresh_ctl(c);
        self.notify_show(s, c);
        self.kick();
        if !self.core.anim {
            self.redraw(s);
        }
        self.ensure_poll(s);
    }

    fn redraw(&self, s: &SurfaceCtx) {
        if s.visible() && !self.core.anim {
            s.invalidate();
        }
    }

    fn kick(&mut self) {
        if self.core.anim {
            return;
        }
        self.core.anim = true;
        runtime::animate(frame);
    }

    /// One animation step: (keep animating, repaint).
    fn anim_step(&mut self, dt: f64, s: &SurfaceCtx) -> bool {
        let k = &mut self.core;
        let mut any = false;
        for sp in [&mut k.sw, &mut k.sh, &mut k.sr, &mut k.se, &mut k.sa, &mut k.sf] {
            any |= sp.step(dt);
        }
        // The position follows the width just stepped (held in from an edge while it opens).
        let xt = self.x_target();
        self.core.sx.target = xt;
        any |= self.core.sx.step(dt);
        if !any {
            self.core.anim = false;
            self.place(s, true);
            if self.core.suppressed && self.core.sa.x <= 0.001 {
                s.show(false);
            }
            if self.core.prev.is_some() && self.core.sf.x >= 1.0 {
                self.core.prev = None;
            }
            return false;
        }
        self.place(s, false);
        true
    }

    fn peek(&mut self, a: Act, ms: u32) {
        self.core.force_act = Some(a);
        self.core.force_until = now() + ms as f64 / 1000.0;
        runtime::cancel(self.core.peek_t);
        self.core.peek_t = runtime::after(ms + 30, || {
            with(|n, c| {
                n.core.peek_t = TimerId(0);
                c.update();
            })
        });
    }

    fn stick(&mut self, e: bool) {
        self.core.sticky = e;
        runtime::cancel(std::mem::take(&mut self.core.stick_t));
        if e {
            self.core.stick_t = runtime::after(12_000, || {
                with(|n, c| {
                    n.core.stick_t = TimerId(0);
                    if !n.core.input.hover && n.core.input.text.is_none() {
                        n.core.sticky = false;
                        c.update();
                    }
                })
            });
        }
    }

    fn focus_text(&mut self, a: Act, id: i32, s: &SurfaceCtx) {
        self.core.input.text = Some((a, id));
        let fg = unsafe { GetForegroundWindow() };
        if fg != s.hwnd() {
            self.core.prev_fg = fg;
        }
        s.focus();
    }

    fn blur_text(&mut self, s: &SurfaceCtx, c: &mut Ctl) {
        let Some((o, _)) = self.core.input.text.take() else { return };
        let h = s.hwnd();
        let prev = std::mem::take(&mut self.core.prev_fg);
        unsafe {
            // Give the keyboard back to the window the user was in.
            if GetForegroundWindow() == h && !prev.is_invalid() && IsWindow(Some(prev)).as_bool() {
                let _ = SetForegroundWindow(prev);
            }
        }
        s.blur();
        self.refresh_ctl(c);
        self.acts.get(o).on_focus_lost(c);
        c.update();
    }

    fn leave_now(&mut self, s: &SurfaceCtx) {
        let k = &mut self.core;
        k.input.hover = false;
        k.input.mx = -1.0;
        k.input.my = -1.0;
        k.hover_reg = -1;
        runtime::cancel(k.leave_t);
        k.leave_t = runtime::after(380, || {
            with(|n, c| {
                n.core.leave_t = TimerId(0);
                if n.core.input.hover || (n.core.ptr != Ptr::Through && n.core.intent.inside()) {
                    return;
                }
                n.core.hover_exp = false;
                n.core.sticky = false;
                c.update();
            })
        });
        self.redraw(s);
    }

    fn cycle(&mut self, dir: i32, c: &mut Ctl) {
        let list = self.cycle_list();
        if list.len() < 2 {
            return;
        }
        self.core.picked_at = now();
        let n = list.len() as i32;
        let i = list.iter().position(|a| *a == self.core.cur).unwrap_or(0) as i32;
        c.select(list[((i + dir) % n + n) as usize % n as usize]);
    }

    fn region_at(&self, x: f32, y: f32) -> Option<(usize, Reg)> {
        self.core.regs.iter().enumerate().rev().find(|(_, r)| in_rect(&r.r, x, y)).map(|(i, r)| (i, *r))
    }


    // ---- painting --------------------------------------------------------------------------------

    fn paint_all(&mut self, canvas: &mut Canvas<'_>) {
        let s = ui();
        let dpi = canvas.scale();
        let rt = canvas.rt().clone();
        unsafe { rt.SetTransform(&Matrix3x2::scale(dpi * s, dpi * s)) };
        self.core.regs.clear();
        let k = &self.core;
        let wdt = canvas.width() / s;
        let (w, h, alpha) = (k.sw.x.max(1.0), k.sh.x.max(1.0), k.sa.x.clamp(0.0, 1.0));
        let (cx, top) = (wdt / 2.0, k.top_y());
        let shape = rc(cx - w / 2.0, top, cx + w / 2.0, top + h);
        let rad = k.sr.x.clamp(0.0, w.min(h) / 2.0);
        let att = attached();
        let (e, f) = (k.se.x.clamp(0.0, 1.0), k.sf.x.clamp(0.0, 1.0));
        let dots = k.has_dots();
        let ping = k.ping;
        let ping_w = k.ping_w();
        let (cur, prev) = (k.cur, k.prev);
        let list = self.cycle_list();
        let priv_on = settings::get_bool("notch.privacy", true);
        let dot_cam = priv_on && k.privacy.cam;
        let dot_mic = priv_on && k.privacy.mic;
        let dot_mute = k.mic_muted && settings::get_bool("notch.micmute", true);
        let moving = k.drag.is_some_and(|d| d.active);
        self.core.shape = shape;

        // Where the mouse hook looks for the cursor: the pill, or the top-edge zone that reveals
        // a hidden notch (the window itself stays click-through until the user shows intent).
        let (hot, band) = self.hot_rects(canvas.surface());
        ptrhook::set_rects(hot, band);
        if alpha > 0.004 {
            let geo = shape_geometry(shape, rad, att);
            // "Opacity" (Settings → Notch) fades only the black background (and its shadow, which
            // would show through a see-through pill); text, icons and artwork stay fully opaque so
            // they remain readable. A slightly stronger edge keeps a faint pill outlined.
            let op = logic::notch_opacity(settings::get_num("notch.opacity", 100.0));
            // Soft shadow (fake blur) under the shape.
            for i in (1..=5).rev() {
                let g = i as f32 * 1.8;
                let sr = rc(shape.left - g * 0.5, if att { shape.top } else { shape.top - g * 0.2 + 2.0 }, shape.right + g * 0.5, shape.bottom + g + 1.0);
                canvas.fill_round(sr, rad + g, gfx::rgba(0x000000, 0.035 * (6 - i) as f32 * alpha * op * op));
            }
            if let Some(geo) = &geo {
                if let Some(b) = canvas.brush(gfx::rgba(0x000000, 0.95 * alpha * op)) {
                    unsafe { rt.FillGeometry(geo, &b, None::<&windows::Win32::Graphics::Direct2D::ID2D1Brush>) };
                }
                // A brighter edge while the notch is being moved.
                let edge = if moving { 0.26 } else { 0.07 + 0.08 * (1.0 - op) };
                if let Some(b) = canvas.brush(gfx::rgba(0xFFFFFF, edge * alpha)) {
                    unsafe { rt.DrawGeometry(geo, &b, 1.0, None::<&windows::Win32::Graphics::Direct2D::ID2D1StrokeStyle>) };
                }
            }
            let mask = geo.as_ref().and_then(|g| Mask::push(&rt, g));
            let info = PaintInfo { e, cx, top, dots, ping_w, att, list, cur };
            {
                let mut v = View::new(canvas, &mut self.core.regs, self.core.input);
                if let Some(p) = prev {
                    if p != cur && f < 1.0 {
                        draw_act(&mut self.acts, &mut v, &info, p, alpha * (1.0 - f), false);
                    }
                }
                draw_act(&mut self.acts, &mut v, &info, cur, alpha * f, true);

                // Ping pill (compact only), between the activity and the dots.
                if let Some(p) = ping {
                    let pa = alpha * (1.0 - e / 0.6).clamp(0.0, 1.0);
                    if pa > 0.004 {
                        let right = shape.right - compact_h() * 0.42 - if dots { 14.0 } else { 0.0 };
                        let cy = top + h / 2.0;
                        let pr = v.mir(rc(right - PING_W + 6.0, cy - 8.0, right, cy + 8.0), shape);
                        draw_ping(&mut v, pr, p, pa);
                    }
                }
                // Privacy dots (green = camera, orange = microphone, red = microphone muted).
                if dots {
                    let dy = if e < 0.5 { top + h / 2.0 } else { top + if att { 14.0 } else { 16.0 } };
                    let mut dx = if e < 0.5 { shape.right - compact_h() * 0.42 - 4.0 } else { shape.right - 14.0 };
                    if v.rtl() {
                        dx = shape.left + (shape.right - dx);
                    }
                    let step = if v.rtl() { 9.0 } else { -9.0 };
                    if dot_cam {
                        v.dot(dx, dy, 3.2, gfx::rgba(0x30D158, alpha));
                        dx += step;
                    }
                    if dot_mic {
                        v.dot(dx, dy, 3.2, gfx::rgba(0xFF9F0A, alpha));
                        dx += step;
                    }
                    if dot_mute {
                        v.dot(dx, dy, 3.2, gfx::rgba(0xFF453A, alpha));
                    }
                }
            }
            // Moving: a small grip bar in the top padding of the open notch.
            if moving {
                let g = rc(cx - 16.0, top + 4.0, cx + 16.0, top + 7.0);
                canvas.fill_round(g, 1.5, gfx::rgba(0xFFFFFF, 0.45 * alpha));
            }
            if let Some(m) = mask {
                m.pop(&rt);
            }
        }
        unsafe { rt.SetTransform(&Matrix3x2::scale(dpi, dpi)) };
    }
}

struct PaintInfo {
    e: f32,
    cx: f32,
    top: f32,
    dots: bool,
    ping_w: f32,
    att: bool,
    list: Vec<Act>,
    cur: Act,
}

fn draw_act(acts: &mut Acts, v: &mut View, p: &PaintInfo, act: Act, alpha: f32, regs: bool) {
    if alpha <= 0.004 {
        return;
    }
    v.owner = Some(act);
    v.no_regs = !regs;
    let a = acts.get(act);
    let ch = compact_h();
    if p.e < 0.6 {
        let ca = alpha * (1.0 - p.e / 0.6).clamp(0.0, 1.0);
        let side = if p.dots { 14.0 } else { 0.0 } + p.ping_w;
        let cw = (ch * 2.0).max(a.compact_width() + side);
        let mut cr = rc(p.cx - cw / 2.0 + ch * 0.42, p.top, p.cx + cw / 2.0 - ch * 0.42, p.top + ch);
        if v.rtl() {
            cr.left += side;
        } else {
            cr.right -= side;
        }
        if ca > 0.004 {
            a.paint_compact(v, cr, ca);
        }
    }
    if p.e > 0.4 {
        let ea = alpha * ((p.e - 0.4) / 0.6).clamp(0.0, 1.0);
        let (ew, eh) = a.expanded_size();
        let full = rc(p.cx - ew / 2.0, p.top, p.cx + ew / 2.0, p.top + eh);
        let er = rc(full.left + 18.0, full.top + if p.att { 10.0 } else { 12.0 }, full.right - 18.0, full.bottom - 12.0);
        if ea > 0.004 {
            a.paint_expanded(v, er, ea);
            // Cycle arrows + page dots for persistent activities.
            if a.cyclable() && p.list.len() > 1 && act == p.cur {
                v.owner = None;
                let my = (full.top + full.bottom) / 2.0;
                let l = v.mir(rc(full.left + 2.0, my - 9.0, full.left + 16.0, my + 9.0), full);
                v.button(-1, l, "\u{E76B}", 9.0, ea * 0.8, false);
                let r = v.mir(rc(full.right - 16.0, my - 9.0, full.right - 2.0, my + 9.0), full);
                v.button(-2, r, "\u{E76C}", 9.0, ea * 0.8, false);
                let dw = 8.0 * p.list.len() as f32;
                let dx = (full.left + full.right) / 2.0 - dw / 2.0;
                for (i, x) in p.list.iter().enumerate() {
                    let i = i as f32;
                    let dr = v.mir(rc(dx + i * 8.0 + 2.0, full.bottom - 6.0, dx + i * 8.0 + 6.0, full.bottom - 2.0), full);
                    let col = if *x == act { v.fg(ea * 0.9) } else { v.faint(ea) };
                    v.fill_round(dr, 2.0, col);
                }
            }
        }
    }
    v.no_regs = false;
    v.owner = None;
}

/// Width of the ping pill (units, incl. its gap).
const PING_W: f32 = 46.0;
/// A ping reading with no news for this long is dropped (the sender went away).
const PING_STALE_MS: u32 = 10_000;
/// After the user picks an activity, the Quran waits this long before taking the notch back.
pub const QURAN_YIELD_SECS: f64 = 6.0;

/// The ping pill: coloured dot + milliseconds ("—" when lost).
fn draw_ping(v: &mut View, r: Rect, p: Ping, a: f32) {
    let rgb = match ping_level(p) {
        0 => 0x30D158,
        1 => 0xFFD60A,
        _ => 0xFF453A,
    };
    v.fill_round(r, (r.bottom - r.top) / 2.0, gfx::rgba(rgb, 0.18 * a));
    let cy = (r.top + r.bottom) / 2.0;
    let d = v.mir(rc(r.left + 5.0, cy - 3.0, r.left + 11.0, cy + 3.0), r);
    v.dot((d.left + d.right) / 2.0, cy, 2.6, gfx::rgba(rgb, a));
    let t = match p {
        Ping::Ms(ms) if ms > 999 => "999+".to_owned(),
        Ping::Ms(ms) => ms.to_string(),
        _ => "\u{2014}".to_owned(),
    };
    let tr_ = v.mir(rc(r.left + 13.0, r.top, r.right - 4.0, r.bottom), r);
    let fg = v.fg(a);
    v.label_ex(&t, tr_, fg, 10.5, true, gfx::Align::Center, false);
}

impl Notch {
    /// May the Quran activity become the displayed one now (playback started / the ayah
    /// changed)? Never over a recording, an open Record panel or an important toast, nor while
    /// the user is interacting with the notch or picked another activity in the last seconds.
    pub fn quran_may_take_focus(&self) -> bool {
        let k = &self.core;
        if k.cur == Act::Quran {
            return true;
        }
        if self.acts.rec.active() || self.acts.record.active() {
            return false;
        }
        if self.acts.toast.active() && self.acts.toast.urgency() >= URG_IMPORTANT {
            return false;
        }
        if k.input.text.is_some() || k.input.pressing || k.input.hover || k.sticky {
            return false;
        }
        now() - k.picked_at >= QURAN_YIELD_SECS
    }

    /// Apply a `"net.ping"` reading (hidden on [`Ping::Off`] or after 10 s without news).
    pub fn on_ping(&mut self, p: Ping, c: &mut Ctl) {
        runtime::cancel(std::mem::take(&mut self.core.ping_t));
        let next = if p == Ping::Off { None } else { Some(p) };
        if next.is_some() {
            self.core.ping_t = runtime::after(PING_STALE_MS, || {
                with(|n, c| {
                    n.core.ping_t = TimerId(0);
                    n.core.ping = None;
                    c.update();
                    c.redraw();
                })
            });
        }
        if next != self.core.ping {
            self.core.ping = next;
            c.update();
        }
        c.redraw();
    }
}

/// Frame clock step (runs outside any borrow).
fn frame(dt: f64) -> bool {
    let Some(s) = surface() else { return false };
    let keep = match s.try_state_mut() {
        Some(mut n) => n.anim_step(dt, &s),
        None => return true, // busy: try again next frame
    };
    if s.visible() {
        s.render_now();
    }
    keep
}

fn slider_frac(x: f32, r: &Rect) -> f32 {
    let mut f = (x - r.left) / (r.right - r.left).max(1.0);
    if kinora_shell_core::i18n::rtl() {
        f = 1.0 - f;
    }
    f.clamp(0.0, 1.0)
}

fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

/// Is another app's title bar under the pill `hot` (a maximized window, or a captioned one
/// whose top edge touches the top of the monitor `mon`)? Hit-tests the pill centre; the notch
/// itself is click-through here, so this finds the window underneath. A borderless window
/// covering the whole monitor (a game, full-screen video) has no title bar: false.
fn title_bar_under(hot: RECT, mon: RECT) -> bool {
    let pt = POINT { x: (hot.left + hot.right) / 2, y: (hot.top + hot.bottom) / 2 };
    unsafe {
        let w = GetAncestor(WindowFromPoint(pt), GA_ROOT);
        if w.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, Some(&mut pid));
        if pid == std::process::id() {
            return false;
        }
        // The desktop (Progman / WorkerW) spans the screen but has no title bar.
        let mut cls = [0u16; 32];
        let n = GetClassNameW(w, &mut cls) as usize;
        let cls = String::from_utf16_lossy(&cls[..n.min(cls.len())]);
        if matches!(cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(w, &mut r).is_err() {
            return false;
        }
        let caption = (GetWindowLongW(w, GWL_STYLE) as u32 & WS_CAPTION.0) == WS_CAPTION.0;
        let covers = r.left <= mon.left && r.top <= mon.top && r.right >= mon.right && r.bottom >= mon.bottom;
        if covers && !caption {
            return false; // borderless full screen: games, videos
        }
        if IsZoomed(w).as_bool() {
            return true;
        }
        caption && r.top <= mon.top + 2 && r.bottom > hot.bottom
    }
}

/// Does a game own the mouse (mouse-look)? True when the cursor is hidden (not merely
/// suppressed by pen / touch input) or confined to less than its monitor. Two cheap syscalls.
fn cursor_captured() -> bool {
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    if unsafe { GetCursorInfo(&mut ci) }.is_err() {
        return false;
    }
    if ci.flags.0 & (CURSOR_SHOWING.0 | CURSOR_SUPPRESSED.0) == 0 {
        return true;
    }
    let mut clip = RECT::default();
    if unsafe { GetClipCursor(&mut clip) }.is_err() {
        return false;
    }
    let m = gfx::monitor_at(ci.ptScreenPos).rect;
    clip.left > m.left || clip.top > m.top || clip.right < m.right || clip.bottom < m.bottom
}

thread_local! {
    /// Click-through wanted right now; applied outside any notch callback (the style change
    /// sends messages to the window), always with the latest value.
    static WANT_CT: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

fn want_click_through(on: bool) {
    WANT_CT.with(|w| w.set(on));
    runtime::defer(|| {
        if let Some(s) = surface() {
            s.set_click_through(WANT_CT.with(std::cell::Cell::get));
        }
    });
}

/// Any mouse button physically held?
fn buttons_held() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|v| unsafe { GetAsyncKeyState(v.0 as i32) } < 0)
}

impl Notch {
    /// A game session or a full-screen app is in front.
    fn gameish(&self) -> bool {
        services::game_active() || self.core.fullscreen
    }

    /// Pointer input while a game owns the cursor is ignored (no hover, no clicks) and the
    /// notch turns click-through; the cursor poll does not take it back while the game holds
    /// the cursor. Returns true when the input must be ignored.
    fn guard_cursor(&mut self, s: &SurfaceCtx) -> bool {
        if !cursor_captured() {
            return false;
        }
        if self.core.input.hover {
            self.leave_now(s);
        }
        self.set_ptr(Ptr::Through);
        true
    }

    /// Screen rectangles (physical px) of the visible pill (`hot`; the top-edge zone while the
    /// notch hides until needed) and of the band around it where the mouse hook runs.
    fn hot_rects(&self, s: &SurfaceCtx) -> (RECT, RECT) {
        let k = &self.core;
        let none = RECT::default();
        if !s.visible() || k.suppressed {
            return (none, none);
        }
        let u = s.scale() * ui();
        let b = s.bounds();
        let r = if k.hidden {
            let c = (b.right - b.left) as f32 / u / 2.0;
            rc(c - 90.0, 0.0, c + 90.0, 8.0)
        } else if k.shape.right > k.shape.left {
            // The attached shape flares into the top edge: include the edge itself.
            rc(k.shape.left - 2.0, 0.0, k.shape.right + 2.0, k.shape.bottom + 2.0)
        } else {
            return (none, none);
        };
        let px = |x: f32| (x * u).round() as i32;
        let mut hot = RECT { left: b.left + px(r.left), top: b.top + px(r.top), right: b.left + px(r.right), bottom: b.top + px(r.bottom) };
        // While the notch lets the mouse through and a window's title bar sits under the pill (a
        // maximized window, or one dragged to the top), only the very top edge of the screen
        // wakes it (push the pointer to the top, like a hot corner): resting lower belongs to
        // that window, whose title bar / tabs must drag and click exactly as without Kinora.
        // Over the desktop or a lower window the whole pill wakes it on hover as usual.
        // Only for the CLOSED notch: an open card (a confirmation, a suggestion, an alarm) must
        // take the click on its buttons at once, even over a maximized window.
        let open = k.se.target > 0.5 || k.sticky;
        if k.ptr == Ptr::Through && !open && title_bar_under(hot, k.mon.rect) {
            hot.top = k.mon.rect.top;
            hot.bottom = k.mon.rect.top + (2.0 * s.scale()).ceil().max(2.0) as i32;
        }
        let m = (60.0 * s.scale()).round() as i32;
        let band = RECT { left: hot.left - m, top: k.mon.rect.top.min(hot.top), right: hot.right + m, bottom: hot.bottom + m };
        (hot, band)
    }

    /// Only while the notch is on screen is the cursor polled.
    fn poll_wanted(&self, s: &SurfaceCtx) -> bool {
        s.visible() && !self.core.suppressed
    }

    fn ensure_poll(&mut self, s: &SurfaceCtx) {
        if self.core.prox_t.0 == 0 && self.poll_wanted(s) {
            self.core.prox_t = runtime::after(POLL_FAR_MS, poll_now);
        }
    }

    /// Cheap cursor check: install the mouse hook only while the cursor is near the notch (and
    /// no game owns it), and feed the pointer intent (covers moves the hook did not report).
    fn poll(&mut self, s: &SurfaceCtx, c: &mut Ctl) {
        self.core.prox_t = TimerId(0);
        if !self.poll_wanted(s) {
            ptrhook::set_installed(None);
            if self.core.ptr != Ptr::Through || self.core.intent.inside() {
                self.ptr_input(false, false, s, c);
            }
            return;
        }
        let mut pt = POINT::default();
        let ok = unsafe { GetCursorPos(&mut pt) }.is_ok();
        let (hot, band) = self.hot_rects(s);
        ptrhook::set_rects(hot, band);
        let near = ok && ptrhook::in_rc(&band, pt) && !cursor_captured();
        ptrhook::set_installed(if near { Some(s.hwnd()) } else { None });
        let inside = near && ptrhook::in_rc(&hot, pt);
        if inside != self.core.intent.inside() || near || self.core.ptr != Ptr::Through {
            self.ptr_input(inside, buttons_held(), s, c);
        }
        self.core.prox_t = runtime::after(if near { POLL_NEAR_MS } else { POLL_FAR_MS }, poll_now);
    }

    /// New pointer facts (from the hook, the poll or the window's own mouse messages).
    fn ptr_input(&mut self, inside: bool, held: bool, s: &SurfaceCtx, c: &mut Ctl) {
        let interactive = self.core.ptr != Ptr::Through;
        self.core.intent.update(inside, held, now(), interactive);
        self.ptr_eval(s, c);
    }

    /// Decide who gets the mouse now (see [`HoverIntent::decide`]).
    fn ptr_eval(&mut self, s: &SurfaceCtx, c: &mut Ctl) {
        runtime::cancel(std::mem::take(&mut self.core.dwell_t));
        let dwell = if self.gameish() { DWELL_GAME_S } else { DWELL_S };
        let k = &self.core;
        // Open because the user asked (hover, click, hotkey, typing): no dwell needed. Open on
        // its own (a toast, the volume OSD) under a resting cursor still waits for intent.
        let exp = k.se.target > 0.5 && (k.sticky || k.hover_exp || k.input.text.is_some() || k.input.pressing);
        let drop_ok = settings::get_bool("notch.shelf", true);
        let d = k.intent.decide(now(), exp, k.ptr == Ptr::Hover, drop_ok, dwell);
        let near = k.intent.inside();
        if near != k.near {
            self.core.near = near;
            c.update();
        }
        match d {
            PtrDecision::Through => {
                if self.core.ptr != Ptr::Through {
                    self.set_ptr(Ptr::Through);
                    if !self.core.input.pressing {
                        self.leave_now(s);
                    }
                }
            }
            PtrDecision::Wait(t) => {
                if self.core.ptr == Ptr::Drop {
                    self.set_ptr(Ptr::Through);
                }
                self.core.dwell_t = runtime::after((t * 1000.0).ceil() as u32 + 5, || {
                    with(|n, c| {
                        n.core.dwell_t = TimerId(0);
                        if let Some(s) = surface() {
                            n.ptr_eval(&s, c);
                        }
                    })
                });
            }
            PtrDecision::Interactive | PtrDecision::Expand => {
                let was = self.core.ptr;
                self.set_ptr(Ptr::Hover);
                runtime::cancel(std::mem::take(&mut self.core.leave_t));
                let mut changed = false;
                if was != Ptr::Hover || !self.core.input.hover {
                    self.take_hover(s);
                    changed = true;
                }
                if d == PtrDecision::Expand && settings::get_bool("notch.hoverExpand", true) && !self.core.hover_exp {
                    self.core.hover_exp = true;
                    changed = true;
                }
                if changed {
                    c.update();
                    c.redraw();
                }
            }
            PtrDecision::DropReady => self.set_ptr(Ptr::Drop),
        }
    }

    /// The notch took the mouse with the cursor already on it: hover looks start now (the
    /// window gets no mouse move until the cursor moves).
    fn take_hover(&mut self, s: &SurfaceCtx) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            let (x, y) = s.to_dip(pt);
            self.core.input.mx = x / ui();
            self.core.input.my = y / ui();
        }
        self.core.input.hover = true;
    }

    fn set_ptr(&mut self, p: Ptr) {
        let old = self.core.ptr;
        if old == p {
            return;
        }
        self.core.ptr = p;
        if (old == Ptr::Through) != (p == Ptr::Through) {
            want_click_through(p == Ptr::Through);
        }
    }

    /// May a press at `x`, `y` (units, window) on no control move the notch? Only while it is
    /// open (and has the mouse through hover, not a file drag) and on its shape.
    fn movable_at(&self, x: f32, y: f32) -> bool {
        let k = &self.core;
        k.se.target > 0.5 && k.se.x > 0.6 && k.ptr == Ptr::Hover && k.sa.x > 0.5 && in_rect(&k.shape, x, y)
    }

    /// The pointer moved during a press that may move the notch. Returns true when the notch is
    /// being moved (the press is no longer a click; the caller skips the usual handling).
    fn drag_move(&mut self, s: &SurfaceCtx) -> bool {
        let Some(mut d) = self.core.drag else { return false };
        if !buttons_held() {
            // The release never reached us (capture lost): end the move where it is.
            self.core.drag = None;
            if d.active {
                self.save_position(d);
            }
            return false;
        }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return d.active;
        }
        let sc = self.core.mon.scale;
        if !d.active {
            if !logic::move_started((pt.x - d.start.x) as f32, (pt.y - d.start.y) as f32, logic::MOVE_START * sc) {
                return false;
            }
            d.active = true;
            self.core.hover_reg = -1;
            self.core.compact_press = false;
        }
        // Along the top edge only, on this monitor (the vertical position never changes).
        let k = &self.core;
        let width = (k.mon.rect.right - k.mon.rect.left) as f32;
        let want = (pt.x - k.mon.rect.left) as f32 - d.grab;
        let half = self.half_px(k.sw.x.max(k.sw.target));
        d.cx = logic::drag_center(width, want, half, logic::MOVE_SNAP * sc);
        self.core.drag = Some(d);
        self.core.sx.snap(d.cx);
        self.place(s, false);
        // The window has the capture while the button is held, so no WM_SETCURSOR resets this;
        // the arrow comes back with the first move after the release.
        unsafe {
            if let Ok(h) = LoadCursorW(None, IDC_SIZEWE) {
                SetCursor(Some(h));
            }
        }
        s.invalidate();
        true
    }

    /// A move ended: remember the spot as a fraction of this monitor's width (`notch.posX`).
    fn save_position(&self, d: Drag) {
        let width = (self.core.mon.rect.right - self.core.mon.rect.left) as f32;
        settings::set_num(KEY_POS_X, logic::center_frac(width, d.cx));
    }

    /// Is the cursor over the pill?
    fn cursor_on_pill(&self, s: &SurfaceCtx) -> bool {
        let mut pt = POINT::default();
        unsafe { GetCursorPos(&mut pt) }.is_ok() && ptrhook::in_rc(&self.hot_rects(s).0, pt)
    }
}

/// Cursor poll timer callback.
fn poll_now() {
    with(|n, c| {
        if let Some(s) = surface() {
            n.poll(&s, c);
        } else {
            n.core.prox_t = TimerId(0);
        }
    });
}

impl SurfaceHandler for Notch {
    fn paint(&mut self, canvas: &mut Canvas<'_>) {
        self.paint_all(canvas);
    }

    fn hit(&mut self, _cx: &SurfaceCtx, x: f32, y: f32) -> bool {
        // Only the visible shape; transparent margins (room for expanding, the shadow) never
        // take the mouse.
        let s = ui();
        let (x, y) = (x / s, y / s);
        let k = &self.core;
        let r = rc(k.shape.left - 2.0, 0.0, k.shape.right + 2.0, k.shape.bottom + 2.0);
        in_rect(&r, x, y) && k.sa.x > 0.05
    }

    fn message(&mut self, cx: &SurfaceCtx, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        if msg != ptrhook::WM_NOTCH_PTR {
            return None;
        }
        let held = match wp.0 {
            ptrhook::EV_DOWN => true,
            ptrhook::EV_UP => false,
            _ => buttons_held(),
        };
        let mut c = self.ctl(cx);
        self.ptr_input(lp.0 != 0, held, cx, &mut c);
        self.apply(c, cx);
        Some(LRESULT(0))
    }

    fn mouse_move(&mut self, cx: &SurfaceCtx, x: f32, y: f32) {
        if !self.core.input.pressing && self.guard_cursor(cx) {
            return;
        }
        let mut c = self.ctl(cx);
        let s = ui();
        let (x, y) = (x / s, y / s);
        self.core.input.mx = x;
        self.core.input.my = y;
        if !self.core.input.hover {
            self.core.input.hover = true;
            c.update();
        }
        runtime::cancel(std::mem::take(&mut self.core.leave_t));
        if !self.core.input.pressing {
            let sh = self.core.shape;
            let on = in_rect(&rc(sh.left - 2.0, 0.0, sh.right + 2.0, sh.bottom + 2.0), x, y);
            if on != self.core.intent.inside() {
                self.ptr_input(on, false, cx, &mut c);
            }
        }
        if self.core.input.pressing && self.core.drag.is_some() {
            if self.drag_move(cx) {
                self.apply(c, cx);
                return;
            }
        }
        if self.core.input.pressing {
            let (kind, owner, id) = (self.core.press_kind, self.core.input.press_owner, self.core.input.press_id);
            if kind == Hit::Slider {
                if let Some(o) = owner {
                    let fr = slider_frac(x, &self.core.press_rect);
                    self.acts.get(o).on_slider(&mut c, id, fr, false);
                    c.redraw();
                }
            } else if kind == Hit::Drag && owner.is_some() && (x - self.core.px).hypot(y - self.core.py) > 6.0 {
                self.core.input.pressing = false;
                self.core.input.press_owner = None;
                self.core.input.press_id = 0;
                unsafe {
                    let _ = ReleaseCapture();
                }
                if let Some(o) = owner {
                    self.acts.get(o).on_drag_out(&mut c, id);
                }
                self.apply(c, cx);
                return;
            }
        }
        let idx = self.region_at(x, y).map(|(i, _)| i as i32).unwrap_or(-1);
        if idx != self.core.hover_reg {
            self.core.hover_reg = idx;
            cx.invalidate();
        }
        self.apply(c, cx);
    }

    fn mouse_leave(&mut self, cx: &SurfaceCtx) {
        if self.core.input.pressing {
            return;
        }
        // Leaving because we just turned click-through is not news; otherwise check where the
        // cursor really is (it may sit in the transparent margin).
        if self.core.ptr == Ptr::Through {
            if self.core.input.hover {
                self.leave_now(cx);
            }
            return;
        }
        let mut c = self.ctl(cx);
        let on = self.cursor_on_pill(cx);
        self.ptr_input(on, buttons_held(), cx, &mut c);
        if !on {
            self.leave_now(cx);
        }
        self.apply(c, cx);
    }

    fn mouse_down(&mut self, cx: &SurfaceCtx, x: f32, y: f32, button: MouseButton) {
        if !self.core.input.pressing && self.guard_cursor(cx) {
            return;
        }
        let mut c = self.ctl(cx);
        let s = ui();
        let (x, y) = (x / s, y / s);
        self.core.input.mx = x;
        self.core.input.my = y;
        if button != MouseButton::Left {
            return;
        }
        self.core.press_at = now();
        let r = self.region_at(x, y).map(|(_, r)| r);
        if let Some((towner, _)) = self.core.input.text {
            if !r.is_some_and(|r| r.kind == Hit::Text && r.owner == Some(towner)) {
                c.blur_text();
            }
        }
        // A press on an empty part of the open notch may become a move (see `drag_move`). Never
        // on a control (buttons, sliders, the shelf's files, text fields: they all register a
        // region), never while collapsed or drop-ready.
        let movable = r.is_none() && self.movable_at(x, y);
        self.core.drag = None;
        if movable {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                let (at, left) = (self.core.sx.x, self.core.mon.rect.left);
                self.core.drag = Some(Drag { start: pt, grab: (pt.x - left) as f32 - at, cx: at, active: false });
            }
        }
        let k = &mut self.core;
        k.input.pressing = true;
        k.px = x;
        k.py = y;
        match r {
            Some(r) => {
                k.input.press_id = r.id;
                k.input.press_owner = r.owner;
                k.press_kind = r.kind;
                k.press_rect = r.r;
                k.compact_press = false;
                if r.kind == Hit::Slider {
                    if let Some(o) = r.owner {
                        let fr = slider_frac(x, &r.r);
                        self.acts.get(o).on_slider(&mut c, r.id, fr, false);
                    }
                }
            }
            None => {
                k.input.press_id = 0;
                k.input.press_owner = None;
                k.press_kind = Hit::Button;
                k.compact_press = k.se.target < 0.5;
            }
        }
        c.redraw();
        c.update();
        self.apply(c, cx);
    }

    fn mouse_up(&mut self, cx: &SurfaceCtx, x: f32, y: f32, button: MouseButton) {
        if !self.core.input.pressing && self.guard_cursor(cx) {
            return;
        }
        let mut c = self.ctl(cx);
        let s = ui();
        let (x, y) = (x / s, y / s);
        self.core.input.mx = x;
        self.core.input.my = y;
        if button == MouseButton::Right {
            match self.region_at(x, y) {
                Some((_, Reg { owner: Some(o), id, .. })) => self.acts.get(o).on_right_click(&mut c, id),
                _ => services::open_settings("Notch"),
            }
            self.apply(c, cx);
            return;
        }
        if button != MouseButton::Left || !self.core.input.pressing {
            return;
        }
        self.core.input.pressing = false;
        let moved = self.core.drag.take().filter(|d| d.active);
        let r = self.region_at(x, y).map(|(_, r)| r);
        let (id, owner, kind) = (self.core.input.press_id, self.core.input.press_owner, self.core.press_kind);
        self.core.input.press_id = 0;
        self.core.input.press_owner = None;
        if let Some(d) = moved {
            self.save_position(d);
        } else if kind == Hit::Slider && id != 0 && owner.is_some() {
            let fr = slider_frac(x, &self.core.press_rect);
            if let Some(o) = owner {
                self.acts.get(o).on_slider(&mut c, id, fr, true);
            }
        } else if id != 0 && r.is_some_and(|r| r.id == id && r.owner == owner) {
            let r = r.unwrap_or(Reg { id, r: rc(0.0, 0.0, 0.0, 0.0), kind, owner });
            let long = now() - self.core.press_at >= LONG_PRESS_S;
            match owner {
                Some(o) if r.kind == Hit::Text => {
                    c.focus_text(o, id);
                    // Caret placement / double-click word / triple-click line (note.rs).
                    self.acts.get(o).on_text_click(&mut c, id, x, y);
                }
                Some(o) => {
                    if !(long && self.acts.get(o).on_long_press(&mut c, id)) {
                        self.acts.get(o).on_action(&mut c, id);
                    }
                }
                None => match id {
                    -1 => self.cycle(-1, &mut c),
                    -2 => self.cycle(1, &mut c),
                    _ => {}
                },
            }
        } else if id == 0 && self.core.compact_press && in_rect(&self.core.shape, x, y) {
            let cur = self.core.cur;
            if !self.acts.get(cur).on_compact_click(&mut c) {
                let exp = self.core.se.target > 0.5;
                self.core.sticky = !exp;
                if exp {
                    self.core.hover_exp = false;
                    self.core.force_until = 0.0;
                }
                c.update();
            }
        }
        self.core.compact_press = false;
        // Released off the pill (after a slider drag, say): hand the mouse back.
        let on = self.cursor_on_pill(cx);
        self.ptr_input(on, false, cx, &mut c);
        if !on {
            self.leave_now(cx);
        }
        c.update();
        c.redraw();
        self.apply(c, cx);
    }

    fn double_click(&mut self, cx: &SurfaceCtx, x: f32, y: f32) {
        // Double-click on an empty part of the open notch: back to the centre.
        let s = ui();
        if self.region_at(x / s, y / s).is_none() && self.movable_at(x / s, y / s) && !cursor_captured() {
            self.core.drag = None;
            reset_position();
            return;
        }
        self.mouse_down(cx, x, y, MouseButton::Left);
    }

    fn wheel(&mut self, cx: &SurfaceCtx, x: f32, y: f32, delta: f32) {
        if self.guard_cursor(cx) {
            return;
        }
        let mut c = self.ctl(cx);
        let s = ui();
        let (x, y) = (x / s, y / s);
        self.core.wheel_acc += delta;
        if self.core.wheel_acc.abs() < 0.99 {
            return;
        }
        let d = if self.core.wheel_acc > 0.0 { 1.0 } else { -1.0 };
        self.core.wheel_acc = 0.0;
        let handled = match self.region_at(x, y) {
            Some((_, Reg { owner: Some(o), id, .. })) => self.acts.get(o).on_wheel(&mut c, id, d),
            _ => false,
        };
        if handled {
            c.redraw();
        } else {
            let cur = self.core.cur;
            if self.acts.get(cur).on_wheel(&mut c, 0, d) {
                c.redraw();
            } else {
                self.cycle(if d > 0.0 { -1 } else { 1 }, &mut c);
            }
        }
        self.apply(c, cx);
    }
    fn key_down(&mut self, cx: &SurfaceCtx, vk: u32) -> bool {
        let Some((o, _)) = self.core.input.text else { return false };
        let mut c = self.ctl(cx);
        if vk == VK_ESCAPE.0 as u32 {
            if !self.acts.get(o).on_escape(&mut c) {
                c.blur_text();
            }
        } else {
            self.acts.get(o).on_key(&mut c, vk, ctrl_down());
            c.redraw();
        }
        self.apply(c, cx);
        true
    }

    fn char_input(&mut self, cx: &SurfaceCtx, ch: char) {
        let Some((o, _)) = self.core.input.text else { return };
        if (ch as u32) < 32 || ch == '\u{7f}' {
            return;
        }
        let mut c = self.ctl(cx);
        self.acts.get(o).on_char(&mut c, ch);
        c.redraw();
        self.apply(c, cx);
    }

    fn focus_changed(&mut self, cx: &SurfaceCtx, focused: bool) {
        if !focused && self.core.input.text.is_some() {
            let mut c = self.ctl(cx);
            c.blur_text();
            self.apply(c, cx);
        }
    }

    fn dpi_changed(&mut self, cx: &SurfaceCtx) {
        cx.clear_bitmaps();
    }
}
