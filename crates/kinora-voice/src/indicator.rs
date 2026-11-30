//! The "mic muted" badge: a small click-through top-most circle in a screen corner, shown only
//! while the microphone is muted. Never placed on the monitor of a full-screen foreground app /
//! game unless `voice.indicatorOverGames` is on (it moves to another monitor, or hides).
//!
//! It watches window activation, display changes and Game Mode events, plus a 2 s re-check,
//! **only while it is wanted** (mic muted + indicator on); otherwise nothing runs.

use std::cell::{Cell, RefCell};

use kinora_shell_core::gfx::{self, Canvas, Surface, SurfaceHandler};
use kinora_shell_core::runtime::{self, ListenerId, TimerId};
use kinora_shell_core::windows::Win32::Foundation::RECT;
use kinora_shell_core::{settings, shell, util};
use windows_numerics::Vector2;

use crate::keys;

/// Diameter in DIPs.
const SIZE: f32 = 34.0;
/// Distance from the work-area edges in DIPs.
const MARGIN: f32 = 14.0;

struct Badge;

impl SurfaceHandler for Badge {
    fn paint(&mut self, c: &mut Canvas<'_>) {
        let (w, h) = (c.width(), c.height());
        let r = gfx::xywh(0.0, 0.0, w, h);
        let red = gfx::rgba(0xD13438, 0.94);
        c.fill_round(r, h / 2.0, red);
        c.stroke_round(gfx::inset(r, 0.5), h / 2.0 - 0.5, gfx::rgba(0xFFFFFF, 0.28), 1.0);
        c.glyph("\u{E720}", r, gfx::rgba(0xFFFFFF, 1.0), h * 0.46);
        // Slash across the mic: a red gap line under a white line.
        let s = h * 0.27;
        let (cx, cy) = (w / 2.0, h / 2.0);
        let (a, b) = (Vector2 { X: cx - s, Y: cy - s }, Vector2 { X: cx + s, Y: cy + s });
        if let Some(br) = c.brush(red) {
            unsafe { c.rt().DrawLine(a, b, &br, 4.5, None) };
        }
        if let Some(br) = c.brush(gfx::rgba(0xFFFFFF, 1.0)) {
            unsafe { c.rt().DrawLine(a, b, &br, 1.8, None) };
        }
    }
}

struct Watch {
    shell: shell::ListenerId,
    events: Vec<ListenerId>,
    timer: TimerId,
}

#[derive(Default)]
struct Ind {
    surface: Option<Surface<Badge>>,
    wanted: bool,
    watch: Option<Watch>,
}

thread_local! {
    static IND: RefCell<Ind> = RefCell::new(Ind::default());
    static PLACE_PENDING: Cell<bool> = const { Cell::new(false) };
}

/// The mic is (not) muted now. Shell thread.
pub(crate) fn set_muted(muted: bool) {
    let wanted = muted && settings::get_bool(keys::INDICATOR, true);
    let changed = IND.with(|i| {
        let mut i = i.borrow_mut();
        let c = i.wanted != wanted;
        i.wanted = wanted;
        c
    });
    if changed {
        if wanted {
            watch_on();
        } else {
            watch_off();
        }
    }
    place();
}

/// Settings changed (corner, over-games, on/off): re-evaluate with the last mute state.
pub(crate) fn refresh(muted: bool) {
    set_muted(muted);
    schedule();
}

/// Remove the window and every watcher (module stop).
pub(crate) fn destroy() {
    watch_off();
    IND.with(|i| {
        let mut i = i.borrow_mut();
        i.wanted = false;
        if let Some(s) = i.surface.take() {
            s.destroy();
        }
    });
}

fn schedule() {
    if !PLACE_PENDING.with(|p| p.replace(true)) {
        runtime::defer(|| {
            PLACE_PENDING.with(|p| p.set(false));
            place();
        });
    }
}

fn watch_on() {
    if IND.with(|i| i.borrow().watch.is_some()) {
        return;
    }
    let sh = shell::listen(|ev, _| {
        use shell::Event::*;
        if matches!(ev, Activated | Changed | MoveSizeEnd | Destroyed | MinimizeStart | MinimizeEnd) {
            schedule();
        }
    });
    let events = ["display", "workarea", "game.start", "game.stop"].iter().map(|n| runtime::on(n, |_| schedule())).collect();
    let timer = runtime::every(2000, schedule);
    IND.with(|i| i.borrow_mut().watch = Some(Watch { shell: sh, events, timer }));
}

fn watch_off() {
    if let Some(w) = IND.with(|i| i.borrow_mut().watch.take()) {
        shell::unlisten(w.shell);
        for e in w.events {
            runtime::off(e);
        }
        runtime::cancel(w.timer);
    }
}

/// Corner index: 0 top-left, 1 top-right, 2 bottom-left, 3 bottom-right.
pub(crate) fn corner_rect(work: RECT, scale: f32, corner: i32) -> RECT {
    let size = (SIZE * scale).round() as i32;
    let m = (MARGIN * scale).round() as i32;
    let left = matches!(corner, 0 | 2);
    let top = matches!(corner, 0 | 1);
    let x = if left { work.left + m } else { work.right - m - size };
    let y = if top { work.top + m } else { work.bottom - m - size };
    RECT { left: x, top: y, right: x + size, bottom: y + size }
}

/// Where the badge goes now (None = nowhere acceptable).
fn target_rect() -> Option<RECT> {
    let corner = settings::get_int(keys::INDICATOR_CORNER, 1).clamp(0, 3);
    let over_games = settings::get_bool(keys::INDICATOR_OVER_GAMES, false);
    let mut mons = gfx::monitors();
    mons.sort_by_key(|m| !m.primary); // primary first, then the others
    let m = mons.into_iter().find(|m| over_games || !util::foreground_is_fullscreen(Some(m.handle)))?;
    Some(corner_rect(m.work, m.scale, corner))
}

fn place() {
    let wanted = IND.with(|i| i.borrow().wanted);
    let rect = if wanted { target_rect() } else { None };
    let Some(r) = rect else {
        IND.with(|i| {
            if let Some(s) = i.borrow().surface.as_ref() {
                if s.visible() {
                    s.show(false);
                }
            }
        });
        return;
    };
    let surface = IND.with(|i| i.borrow().surface.clone());
    let s = match surface {
        Some(s) => s,
        None => match Surface::create("Kinora mic muted", true, true, Badge) {
            Ok(s) => {
                IND.with(|i| i.borrow_mut().surface = Some(s.clone()));
                s
            }
            Err(e) => {
                util::log(format!("voice: indicator surface failed: {e}"));
                return;
            }
        },
    };
    if s.bounds() != r {
        s.set_bounds(r);
        s.invalidate();
    }
    if !s.visible() {
        s.show(true);
    } else {
        s.raise();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corners() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let tl = corner_rect(work, 1.0, 0);
        assert_eq!((tl.left, tl.top, tl.right - tl.left), (14, 14, 34));
        let tr = corner_rect(work, 1.0, 1);
        assert_eq!((tr.right, tr.top), (1906, 14));
        let br = corner_rect(work, 1.5, 3);
        assert_eq!((br.right, br.bottom), (1920 - 21, 1040 - 21));
        assert_eq!(br.right - br.left, 51);
        let bl = corner_rect(RECT { left: -1920, top: 0, right: 0, bottom: 1080 }, 1.0, 2);
        assert_eq!((bl.left, bl.bottom), (-1906, 1066));
    }
}
