//! Jumps of the hub's deep search into a tool page ("Snap layouts" inside Window tools, …).
//!
//! The hub opens the tool and sets a **target text** (English, [`set_target`]). The shared
//! helpers that draw section titles, rows and buttons (`theme::label`, `label_row`, `button`,
//! `primary_button`, `chip`, the tools' card titles) pass their text through [`mark`]: the one
//! whose text is the target (English, translated or in visual order) records its bounds and is
//! highlighted for a moment. The hub then scrolls it into view with a posted mouse wheel over
//! the page ([`scroll_into_view`]), so tools need no scroll handle of their own. A target that
//! no helper draws just opens the tool.

use crate::theme::ZOOM;
use gpui::prelude::*;
use gpui::*;
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

/// How long the target stays highlighted once drawn.
pub const SHOW_FOR: Duration = Duration::from_millis(2200);
/// Wheel steps a jump may take to bring its target into view.
pub const MAX_SCROLLS: u8 = 12;
/// Give up looking for an undrawn target after this long.
pub const LOOK_FOR: Duration = Duration::from_millis(1200);

struct Target {
    /// Forms the text can be drawn in: English, translated, visual order (lower-case).
    forms: Vec<String>,
    since: Instant,
}

thread_local! {
    static TARGET: RefCell<Option<Target>> = const { RefCell::new(None) };
    static FOUND: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
}

/// A jump in progress (kept by the hub).
pub struct Jump {
    pub since: Instant,
    /// Scroll steps made (see [`MAX_SCROLLS`]).
    pub scrolls: u8,
}

fn norm(s: &str) -> String {
    s.trim().trim_end_matches(['…', '.', ':']).trim().to_lowercase()
}

/// Point at `english` (a text of the open tool) until [`clear`].
pub fn set_target(english: &str) -> Jump {
    let tr = kinora_shell_core::tr(english);
    let mut forms = vec![norm(english), norm(&tr), norm(&crate::rtl_text::t(english))];
    forms.sort();
    forms.dedup();
    forms.retain(|f| !f.is_empty());
    TARGET.with(|t| *t.borrow_mut() = Some(Target { forms, since: Instant::now() }));
    FOUND.with(|f| f.set(None));
    Jump { since: Instant::now(), scrolls: 0 }
}

pub fn clear() {
    TARGET.with(|t| *t.borrow_mut() = None);
    FOUND.with(|f| f.set(None));
}

/// Bounds of the target as last drawn.
pub fn found() -> Option<Bounds<Pixels>> {
    FOUND.with(|f| f.get())
}

/// Is `text` the target? (Cheap when there is none.)
pub fn is_target(text: &str) -> bool {
    TARGET.with(|t| {
        let t = t.borrow();
        let Some(t) = t.as_ref() else { return false };
        if t.since.elapsed() > LOOK_FOR + SHOW_FOR {
            return false;
        }
        let n = norm(text);
        !n.is_empty() && t.forms.iter().any(|f| *f == n)
    })
}

/// Wrap an element drawn with `text`: when it is the target, record its bounds and highlight it.
pub fn mark<E: ParentElement + Styled>(el: E, text: &str) -> E {
    if !is_target(text) {
        return el;
    }
    el.relative().child(
        div()
            .absolute()
            .top(px(-3.))
            .left(px(-4.))
            .right(px(-4.))
            .bottom(px(-3.))
            .rounded(px(8.))
            .border_2()
            .border_color(rgb(ZOOM))
            .bg(rgba(0x8b6cff26))
            .child(canvas(|b, _, _| FOUND.with(|f| f.set(Some(b))), |_, _, _, _| {}).size_full()),
    )
}

/// Scroll so that `target` shows near the top of `page`: a mouse wheel message posted to the
/// window over the page, which the scroll area under that point handles (call again until it
/// returns false; each call scrolls up to ~10 wheel notches). Returns false when it is already
/// visible.
pub fn scroll_into_view(target: Bounds<Pixels>, page: Bounds<Pixels>, window: &mut Window) -> bool {
    if page.size.height <= px(0.) {
        return false;
    }
    let top = page.origin.y + px(60.);
    let bottom = page.origin.y + page.size.height - px(16.);
    if target.origin.y >= top - px(30.) && target.origin.y + target.size.height <= bottom {
        return false;
    }
    let dy = f32::from(target.origin.y - top);
    let x = (target.origin.x + target.size.width / 2.).clamp(page.origin.x + px(10.), page.origin.x + page.size.width - px(10.));
    let y = (target.origin.y + target.size.height / 2.).clamp(top, bottom - px(4.));
    post_wheel(window, point(x, y), dy)
}

/// Post `WM_MOUSEWHEEL` at window point `p`: content moves up by about `dy` pixels (negative:
/// down). The window handles it from its message loop, like a real wheel.
#[cfg(windows)]
fn post_wheel(window: &Window, p: Point<Pixels>, dy: f32) -> bool {
    #[repr(C)]
    struct Pt {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    extern "system" {
        fn ClientToScreen(hwnd: isize, p: *mut Pt) -> i32;
        fn PostMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> i32;
    }
    const WM_MOUSEWHEEL: u32 = 0x020A;
    let Some(h) = crate::theme::native_handle(window) else { return false };
    let s = window.scale_factor();
    let mut pt = Pt { x: (f32::from(p.x) * s) as i32, y: (f32::from(p.y) * s) as i32 };
    // ~40 px per notch; at most 10 notches per call (the jump calls again until visible).
    let notches = (dy.abs() / 40.0).round().clamp(1.0, 10.0) as i32;
    let delta = (if dy > 0.0 { -120 } else { 120 }) * notches;
    // SAFETY: plain Win32 calls on our own window handle; the message is posted, not sent, so
    // it is handled from the message loop, outside GPUI's event dispatch.
    unsafe {
        if ClientToScreen(h, &mut pt) == 0 {
            return false;
        }
        let wparam = ((delta as i16 as u16 as usize) << 16) as usize;
        let lparam = ((pt.y as i16 as u16 as isize) << 16) | (pt.x as i16 as u16 as isize);
        PostMessageW(h, WM_MOUSEWHEEL, wparam, lparam) != 0
    }
}

#[cfg(not(windows))]
fn post_wheel(_window: &Window, _p: Point<Pixels>, _dy: f32) -> bool {
    false
}
