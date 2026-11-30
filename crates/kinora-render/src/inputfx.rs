//! Timing and placement of the input visuals: click ripples, the held-button halo, the mouse
//! graphic, the scroll badge and the keyboard-shortcut keycaps. Pure math, used by
//! [`crate::build_scene`] for preview and export alike.
//!
//! Events live in source time (like the recording). Their animations run in **output** time:
//! an event's age is `out(now) - out(event)` through the clip timeline, so a ripple lasts
//! 350 ms on screen at any clip speed, and events inside cut-out parts are never shown.

use kinora_project::{src_to_out, src_to_out_clamped, ClickEvent, Clip, Corner, KeyEvent, MouseButton, WheelEvent};

/// Ripple length (output seconds).
pub const RIPPLE_DUR: f64 = 0.35;
/// Two downs of the same button closer than this make a double click.
pub const DOUBLE_GAP: f64 = 0.4;
/// The scroll badge stays this long after the last wheel tick.
pub const SCROLL_HOLD: f64 = 0.5;
/// A shortcut stays this long after its (last) press.
pub const KEY_SHOW: f64 = 1.2;
/// The mouse graphic's highlights fade out this long after the button is released.
pub const MOUSE_FADE: f64 = 0.4;

/// Output-time view of source-time events at one frame.
pub struct Clock<'a> {
    clips: &'a [Clip],
    /// Current source time.
    pub src: f64,
    /// Current output time.
    pub now: f64,
    max_speed: f64,
}

impl<'a> Clock<'a> {
    pub fn new(clips: &'a [Clip], t_src: f64) -> Self {
        let max_speed = clips.iter().map(|c| c.speed).fold(1.0f64, f64::max).max(0.01);
        Self { clips, src: t_src, now: src_to_out_clamped(clips, t_src), max_speed }
    }

    /// Output seconds since source time `te`: `None` when `te` is cut out of the timeline or
    /// still in the future.
    pub fn age(&self, te: f64) -> Option<f64> {
        if te > self.src + 1e-9 {
            return None;
        }
        let o = src_to_out(self.clips, te)?;
        Some((self.now - o).max(0.0))
    }

    /// Earliest source time whose events can still be younger than `out_secs` of output.
    pub fn horizon(&self, out_secs: f64) -> f64 {
        self.src - out_secs * self.max_speed - 1e-6
    }
}

/// Events of a time-sorted slice with `t` in `[from, to]`, as an index range.
fn window<T>(v: &[T], t: impl Fn(&T) -> f64, from: f64, to: f64) -> std::ops::Range<usize> {
    let a = v.partition_point(|e| t(e) < from);
    let b = v.partition_point(|e| t(e) <= to);
    a..b.max(a)
}

// ------------------------------------------------------------------ ripples

/// Radius (fraction of the full size) and alpha of a ripple `age` seconds old, `None` once over.
pub fn ripple_shape(age: f64, dur: f64) -> Option<(f32, f32)> {
    if !(0.0..dur).contains(&age) {
        return None;
    }
    let p = (age / dur) as f32;
    let ease = 1.0 - (1.0 - p).powi(3);
    Some((0.35 + 0.65 * ease, 0.9 * (1.0 - p).powf(1.6)))
}

/// One ripple to draw.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ripple {
    /// Click point (content coordinates).
    pub x: f64,
    pub y: f64,
    pub button: MouseButton,
    /// Second click of a double click (drawn as a double ring).
    pub double: bool,
    pub radius: f32,
    pub alpha: f32,
}

/// Is the down at `i` the second click of a double click?
pub fn is_double(clicks: &[ClickEvent], i: usize) -> bool {
    let c = &clicks[i];
    if !c.down {
        return false;
    }
    for j in (0..i).rev() {
        let p = &clicks[j];
        if c.t - p.t > DOUBLE_GAP {
            return false;
        }
        if p.down && p.button == c.button {
            let near = (p.x - c.x).abs() < 0.02 && (p.y - c.y).abs() < 0.02;
            // a triple click is double + single, not double + double
            return near && !is_double(clicks, j);
        }
    }
    false
}

/// Ripples visible now (clicks sorted by time, content coordinates).
pub fn ripples(clicks: &[ClickEvent], clock: &Clock) -> Vec<Ripple> {
    let r = window(clicks, |c| c.t, clock.horizon(RIPPLE_DUR), clock.src);
    let mut out = vec![];
    for i in r {
        let c = &clicks[i];
        if !c.down {
            continue;
        }
        let Some(age) = clock.age(c.t) else { continue };
        if let Some((radius, alpha)) = ripple_shape(age, RIPPLE_DUR) {
            out.push(Ripple { x: c.x, y: c.y, button: c.button, double: is_double(clicks, i), radius, alpha });
        }
    }
    out
}

/// Source time since which `button` is held at the clock's time, if it is.
pub fn held_since(clicks: &[ClickEvent], button: MouseButton, clock: &Clock) -> Option<f64> {
    let i = clicks.partition_point(|c| c.t <= clock.src);
    let last = clicks[..i].iter().rev().find(|c| c.button == button)?;
    last.down.then_some(last.t)
}

/// 0..1 highlight of `button` on the mouse graphic: 1 while held, then fading out over
/// [`MOUSE_FADE`] after the release.
pub fn button_glow(clicks: &[ClickEvent], button: MouseButton, clock: &Clock) -> f32 {
    let i = clicks.partition_point(|c| c.t <= clock.src);
    let Some(last) = clicks[..i].iter().rev().find(|c| c.button == button) else { return 0.0 };
    if last.down {
        return 1.0;
    }
    match clock.age(last.t) {
        Some(a) if a < MOUSE_FADE => {
            let k = 1.0 - (a / MOUSE_FADE) as f32;
            k * k * (3.0 - 2.0 * k)
        }
        _ => 0.0,
    }
}

// ------------------------------------------------------------------ scrolling

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDir {
    Up,
    Down,
    Left,
    Right,
}

impl ScrollDir {
    pub fn of(dx: f32, dy: f32) -> ScrollDir {
        if dy.abs() >= dx.abs() {
            if dy > 0.0 {
                ScrollDir::Up
            } else {
                ScrollDir::Down
            }
        } else if dx > 0.0 {
            ScrollDir::Right
        } else {
            ScrollDir::Left
        }
    }
    pub fn key(self) -> &'static str {
        match self {
            ScrollDir::Up => "up",
            ScrollDir::Down => "down",
            ScrollDir::Left => "left",
            ScrollDir::Right => "right",
        }
    }
}

/// The current scroll burst.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollState {
    pub dir: ScrollDir,
    /// Notches accumulated in this burst (same direction, ticks less than [`SCROLL_HOLD`] apart).
    pub ticks: f32,
    /// 0..1: 1 until 0.3 s after the last tick, then fading out by [`SCROLL_HOLD`].
    pub alpha: f32,
    /// 0..1 pop on every tick.
    pub pulse: f32,
}

pub fn scroll_at(wheels: &[WheelEvent], clock: &Clock) -> Option<ScrollState> {
    let r = window(wheels, |w| w.t, clock.horizon(SCROLL_HOLD), clock.src);
    let (k, age) = r.rev().find_map(|i| clock.age(wheels[i].t).map(|a| (i, a)))?;
    if age >= SCROLL_HOLD {
        return None;
    }
    let last = wheels[k];
    let dir = ScrollDir::of(last.dx, last.dy);
    let mut ticks = last.dx.abs().max(last.dy.abs());
    let mut prev_age = age;
    for w in wheels[..k].iter().rev() {
        let Some(a) = clock.age(w.t) else { break };
        if a - prev_age >= SCROLL_HOLD || ScrollDir::of(w.dx, w.dy) != dir {
            break;
        }
        ticks += w.dx.abs().max(w.dy.abs());
        prev_age = a;
    }
    let alpha = if age < 0.3 { 1.0 } else { (1.0 - (age - 0.3) / (SCROLL_HOLD - 0.3)).clamp(0.0, 1.0) as f32 };
    let pulse = (1.0 - age / 0.15).clamp(0.0, 1.0) as f32;
    Some(ScrollState { dir, ticks, alpha, pulse })
}

/// 0..1 wheel highlight on the mouse graphic and the direction of the last tick.
pub fn wheel_glow(wheels: &[WheelEvent], clock: &Clock) -> (f32, ScrollDir) {
    scroll_at(wheels, clock).map(|s| (s.alpha, s.dir)).unwrap_or((0.0, ScrollDir::Down))
}

// ------------------------------------------------------------------ shortcuts

/// A shortcut on screen: `count` presses of the same keys merged into one show.
#[derive(Debug, Clone, PartialEq)]
pub struct ShortcutShow {
    pub label: String,
    pub count: u32,
    /// Output seconds.
    pub start: f64,
    pub end: f64,
}

impl ShortcutShow {
    /// "Ctrl + Z ×3".
    pub fn text(&self) -> String {
        display_label(&self.label, self.count)
    }
}

pub fn display_label(label: &str, count: u32) -> String {
    if count > 1 {
        format!("{label} ×{count}")
    } else {
        label.to_string()
    }
}

/// The keycaps of a label: "Ctrl + Shift + S" → ["Ctrl", "Shift", "S"].
pub fn key_parts(label: &str) -> Vec<&str> {
    label.split(" + ").map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// Group the recorded presses into shows on the output timeline. A press of the same keys
/// while the previous show is still up merges into it (×N); a different shortcut replaces the
/// one on screen. Presses in cut-out parts are dropped.
pub fn shortcut_shows(keys: &[KeyEvent], clips: &[Clip]) -> Vec<ShortcutShow> {
    let mut out: Vec<ShortcutShow> = vec![];
    for k in keys {
        let Some(t) = src_to_out(clips, k.t) else { continue };
        if let Some(last) = out.last_mut() {
            if t < last.end {
                if last.label == k.label {
                    last.count += 1;
                    last.end = t + KEY_SHOW;
                    continue;
                }
                last.end = t.max(last.start);
            }
        }
        out.push(ShortcutShow { label: k.label.clone(), count: 1, start: t, end: t + KEY_SHOW });
    }
    out
}

/// The show at output time `now` and its opacity (fade in 0.12 s, out 0.25 s).
pub fn shortcut_at(shows: &[ShortcutShow], now: f64) -> Option<(&ShortcutShow, f32)> {
    let i = shows.partition_point(|s| s.start <= now);
    let s = shows[..i].last().filter(|s| now < s.end)?;
    let a = ((now - s.start) / 0.12).min(1.0) * ((s.end - now) / 0.25).clamp(0.0, 1.0);
    Some((s, a as f32))
}

// ------------------------------------------------------------------ placement

/// Top-left of a `w`×`h` graphic next to the pointer at (`px`, `py`): below-right of it by
/// `off`, flipped to the left / above when it would leave `bounds` (x, y, width, height).
pub fn beside_pointer(px: f32, py: f32, w: f32, h: f32, off: f32, bounds: [f32; 4]) -> (f32, f32) {
    let [bx, by, bw, bh] = bounds;
    let mut x = px + off;
    if x + w > bx + bw {
        x = px - off - w;
    }
    let mut y = py + off;
    if y + h > by + bh {
        y = py - off - h;
    }
    (x.clamp(bx, (bx + bw - w).max(bx)), y.clamp(by, (by + bh - h).max(by)))
}

/// Top-left of a `w`×`h` graphic in `corner` of an `out_w`×`out_h` frame.
pub fn in_corner(corner: Corner, w: f32, h: f32, margin: f32, out_w: f32, out_h: f32) -> (f32, f32) {
    match corner {
        Corner::TopLeft => (margin, margin),
        Corner::TopRight => (out_w - margin - w, margin),
        Corner::BottomLeft => (margin, out_h - margin - h),
        Corner::BottomRight => (out_w - margin - w, out_h - margin - h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(len: f64) -> Vec<Clip> {
        vec![Clip { start: 0.0, end: len, speed: 1.0 }]
    }
    fn down(t: f64, b: MouseButton) -> ClickEvent {
        ClickEvent { t, x: 0.5, y: 0.5, button: b, down: true }
    }
    fn up(t: f64, b: MouseButton) -> ClickEvent {
        ClickEvent { t, x: 0.5, y: 0.5, button: b, down: false }
    }

    #[test]
    fn ripple_grows_and_fades() {
        let (r0, a0) = ripple_shape(0.0, RIPPLE_DUR).unwrap();
        let (r1, a1) = ripple_shape(0.17, RIPPLE_DUR).unwrap();
        let (r2, a2) = ripple_shape(0.34, RIPPLE_DUR).unwrap();
        assert!(r0 < r1 && r1 < r2 && r2 <= 1.0, "{r0} {r1} {r2}");
        assert!(a0 > a1 && a1 > a2 && a2 < 0.05, "{a0} {a1} {a2}");
        assert!((r0 - 0.35).abs() < 1e-6 && (a0 - 0.9).abs() < 1e-6);
        assert!(ripple_shape(RIPPLE_DUR, RIPPLE_DUR).is_none() && ripple_shape(-0.01, RIPPLE_DUR).is_none());
    }

    #[test]
    fn ripples_follow_cuts_and_speed() {
        let clicks = vec![down(1.0, MouseButton::Left), up(1.05, MouseButton::Left), down(5.0, MouseButton::Right)];
        // 0..3 at 1x, 3..4.5 cut out, 4.5..10 at 2x
        let clips = vec![Clip { start: 0.0, end: 3.0, speed: 1.0 }, Clip { start: 4.5, end: 10.0, speed: 2.0 }];
        let at = |t: f64| ripples(&clicks, &Clock::new(&clips, t));
        assert_eq!(at(1.1).len(), 1);
        assert!(at(1.4).is_empty(), "over after 350 ms");
        assert_eq!(at(5.0)[0].button, MouseButton::Right);
        // at 2x speed 0.5 s of source is 0.25 s on screen: still visible; 0.8 s source = 0.4 s: gone
        assert_eq!(at(5.5).len(), 1);
        assert!(at(5.8).is_empty());
        // a click inside the cut part never shows
        let cut = vec![down(4.0, MouseButton::Left)];
        assert!(ripples(&cut, &Clock::new(&clips, 4.6)).is_empty());
        assert!(Clock::new(&clips, 4.6).age(4.0).is_none());
        assert!(Clock::new(&one(10.0), 1.0).age(2.0).is_none(), "future");
    }

    #[test]
    fn double_clicks() {
        let c = vec![
            down(1.0, MouseButton::Left),
            up(1.05, MouseButton::Left),
            down(1.2, MouseButton::Left),
            up(1.25, MouseButton::Left),
            down(1.4, MouseButton::Left),
            down(3.0, MouseButton::Left),
            down(3.1, MouseButton::Right),
        ];
        assert!(!is_double(&c, 0));
        assert!(is_double(&c, 2));
        assert!(!is_double(&c, 4), "third click starts over");
        assert!(!is_double(&c, 5) && !is_double(&c, 6));
        let r = ripples(&c, &Clock::new(&one(10.0), 1.25));
        assert!(r.iter().any(|r| r.double) && r.iter().any(|r| !r.double));
    }

    #[test]
    fn mouse_highlight_press_hold_release_fade() {
        let c = vec![down(1.0, MouseButton::Left), up(2.0, MouseButton::Left), down(3.0, MouseButton::Right), up(3.05, MouseButton::Right)];
        let clips = one(10.0);
        let g = |b, t| button_glow(&c, b, &Clock::new(&clips, t));
        assert_eq!(g(MouseButton::Left, 0.9), 0.0);
        assert_eq!(g(MouseButton::Left, 1.0), 1.0, "lit on press");
        assert_eq!(g(MouseButton::Left, 1.9), 1.0, "stays lit while held");
        let f1 = g(MouseButton::Left, 2.1);
        let f2 = g(MouseButton::Left, 2.3);
        assert!(f1 < 1.0 && f2 < f1 && f2 > 0.0, "{f1} {f2}");
        assert_eq!(g(MouseButton::Left, 2.0 + MOUSE_FADE + 0.01), 0.0);
        assert_eq!(g(MouseButton::Right, 2.5), 0.0, "right untouched");
        assert!(g(MouseButton::Right, 3.2) > 0.3, "quick click still visible after release");
        assert_eq!(held_since(&c, MouseButton::Left, &Clock::new(&clips, 1.5)), Some(1.0));
        assert_eq!(held_since(&c, MouseButton::Left, &Clock::new(&clips, 2.5)), None);
    }

    #[test]
    fn scroll_bursts_accumulate_and_fade() {
        let w = |t: f64, dy: f32| WheelEvent { t, x: 0.5, y: 0.5, dx: 0.0, dy };
        let wheels = vec![w(1.0, -1.0), w(1.1, -1.0), w(1.3, -1.0), w(3.0, 1.0), w(3.05, 2.0)];
        let clips = one(10.0);
        let s = |t| scroll_at(&wheels, &Clock::new(&clips, t));
        let a = s(1.35).unwrap();
        assert_eq!(a.dir, ScrollDir::Down);
        assert_eq!(a.ticks, 3.0);
        assert_eq!(a.alpha, 1.0);
        assert!(s(1.3 + 0.4).unwrap().alpha < 1.0);
        assert!(s(1.3 + SCROLL_HOLD + 0.01).is_none(), "gone 500 ms after the last tick");
        let b = s(3.1).unwrap();
        assert_eq!((b.dir, b.ticks), (ScrollDir::Up, 3.0));
        assert!(s(0.5).is_none());
        let h = vec![WheelEvent { t: 1.0, x: 0.0, y: 0.0, dx: -1.0, dy: 0.0 }];
        assert_eq!(scroll_at(&h, &Clock::new(&clips, 1.0)).unwrap().dir, ScrollDir::Left);
        assert_eq!(wheel_glow(&wheels, &Clock::new(&clips, 3.06)), (1.0, ScrollDir::Up));
    }

    #[test]
    fn shortcut_labels_and_merging() {
        assert_eq!(key_parts("Ctrl + Shift + S"), ["Ctrl", "Shift", "S"]);
        assert_eq!(key_parts("Ctrl + -"), ["Ctrl", "-"]);
        assert_eq!(display_label("Ctrl + Z", 3), "Ctrl + Z ×3");
        assert_eq!(display_label("F5", 1), "F5");
        let k = |t: f64, l: &str| KeyEvent { t, label: l.into() };
        let keys = vec![k(1.0, "Ctrl + Z"), k(1.5, "Ctrl + Z"), k(2.4, "Ctrl + Z"), k(3.0, "Ctrl + S"), k(6.0, "Ctrl + Z"), k(8.5, "Alt + Tab")];
        // 7..8 cut out (the Alt + Tab at 8.5 maps to 7.5)
        let clips = vec![Clip { start: 0.0, end: 7.0, speed: 1.0 }, Clip { start: 8.0, end: 10.0, speed: 1.0 }];
        let shows = shortcut_shows(&keys, &clips);
        assert_eq!(shows.len(), 4);
        assert_eq!(shows[0].text(), "Ctrl + Z ×3");
        assert!((shows[0].end - 3.0).abs() < 1e-9, "replaced by Ctrl + S");
        assert_eq!(shows[1].text(), "Ctrl + S");
        assert!((shows[1].end - 4.2).abs() < 1e-9);
        assert_eq!(shows[2].count, 1, "6.0 is long after: a new show");
        assert!((shows[3].start - 7.5).abs() < 1e-9);
        let (s, a) = shortcut_at(&shows, 2.0).unwrap();
        assert_eq!(s.count, 3);
        assert_eq!(a, 1.0);
        assert!(shortcut_at(&shows, 1.0).unwrap().1 < 0.05, "fades in");
        assert!(shortcut_at(&shows, 4.1).unwrap().1 < 0.5, "fades out");
        assert!(shortcut_at(&shows, 5.0).is_none());
        // a press inside a cut part is dropped
        let cut = shortcut_shows(&[k(7.5, "Ctrl + C")], &clips);
        assert!(cut.is_empty());
        // speed: 2 presses 1 s apart in source at 2x are 0.5 s apart on screen and merge
        let fast = shortcut_shows(&[k(1.0, "Ctrl + Y"), k(3.0, "Ctrl + Y")], &[Clip { start: 0.0, end: 10.0, speed: 2.0 }]);
        assert_eq!(fast.len(), 1);
        assert_eq!(fast[0].count, 2);
    }

    #[test]
    fn mouse_graphic_flips_near_edges() {
        let b = [0.0, 0.0, 1920.0, 1080.0];
        assert_eq!(beside_pointer(500.0, 400.0, 60.0, 90.0, 20.0, b), (520.0, 420.0));
        // near the right edge: left of the pointer
        assert_eq!(beside_pointer(1900.0, 400.0, 60.0, 90.0, 20.0, b), (1820.0, 420.0));
        // near the bottom: above it
        assert_eq!(beside_pointer(500.0, 1050.0, 60.0, 90.0, 20.0, b), (520.0, 940.0));
        // bottom-right corner: both
        assert_eq!(beside_pointer(1910.0, 1070.0, 60.0, 90.0, 20.0, b), (1830.0, 960.0));
        // always inside the bounds
        let (x, y) = beside_pointer(-50.0, -50.0, 60.0, 90.0, 20.0, b);
        assert!(x >= 0.0 && y >= 0.0);
        assert_eq!(in_corner(Corner::BottomRight, 60.0, 90.0, 10.0, 1920.0, 1080.0), (1850.0, 980.0));
        assert_eq!(in_corner(Corner::TopLeft, 60.0, 90.0, 10.0, 1920.0, 1080.0), (10.0, 10.0));
    }
}
