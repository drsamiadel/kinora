//! Edge wave: a soft pass of light along the screen edges, the visual language of Game Mode's
//! entrance effect (`kinora-game` `intro.rs`, which shares the helpers here), used quietly when
//! Kinora has something useful to offer ("Kinora can help").
//!
//! ```ignore
//! // shell thread, e.g. when a notch suggestion appears under the notch at x 900..1300:
//! gfx::wave::edge_wave(WaveKind::Top { from: Some((900, 1300)) }, monitor);
//! ```
//!
//! Rules: drawn on thin click-through, never-activating, top-most edge strips (never one big
//! window); at most [`WaveStyle::secs`] long (default [`GENTLE_SECS`]); never while a game runs
//! (`services::game_active`), a full-screen app is in front on that monitor, Do Not Disturb is
//! on, or Windows "Show animations" is off ([`reduce_motion`]) — [`edge_wave`] returns false
//! then and the caller shows its hint without the wave. A full-screen app that comes to the
//! front during the wave ends it at once. Callers check their own settings (e.g.
//! `notch.hints.wave`) and their own "recording" state before calling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows::core::BOOL;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::{
    ID2D1StrokeStyle, D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_LINE_JOIN_ROUND, D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
use windows_numerics::Vector2;

use super::{Canvas, Color, Surface, SurfaceCtx, SurfaceHandler};
use crate::{runtime, services, util};

/// Default length of the gentle wave (seconds).
pub const GENTLE_SECS: f64 = 1.2;
/// Light path inset from the screen edge (DIP).
pub const INSET: f32 = 2.5;
/// Thickness of the edge strips (DIP).
const THICK: f32 = 40.0;

// ---- shared helpers (also used by Game Mode's intro) ----------------------------------------

/// HSV (hue in degrees, saturation and value 0..1) to a colour with alpha `a`.
pub fn hsv(h: f32, s: f32, v: f32, a: f32) -> Color {
    let h = h.rem_euclid(360.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match h {
        h if h < 60.0 => (c, x, 0.0),
        h if h < 120.0 => (x, c, 0.0),
        h if h < 180.0 => (0.0, c, x),
        h if h < 240.0 => (0.0, x, c),
        h if h < 300.0 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    Color { r: r + m, g: g + m, b: b + m, a }
}

/// `0xRRGGBB` → (hue in degrees, saturation 0..1).
pub fn to_hsv(rgb: u32) -> (f32, f32) {
    let (r, g, b) = (((rgb >> 16) & 255) as f32 / 255.0, ((rgb >> 8) & 255) as f32 / 255.0, (rgb & 255) as f32 / 255.0);
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let d = mx - mn;
    let s = if mx > 0.0 { d / mx } else { 0.0 };
    let mut h = if d <= 0.0 {
        0.0
    } else if mx == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    if h < 0.0 {
        h += 360.0;
    }
    (h, s)
}

/// Smoothstep of `x` between `a` and `b` (0..1).
pub fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Point on the clockwise border path of a `w` × `h` DIP screen, `inset` from the edges,
/// starting at the top centre; `p` is the distance travelled (wraps around).
pub fn border_point(w: f32, h: f32, inset: f32, p: f32) -> (f32, f32) {
    let i = inset;
    let (iw, ih) = (w - 2.0 * i, h - 2.0 * i);
    let per = 2.0 * iw + 2.0 * ih;
    let mut p = p.rem_euclid(per.max(1.0));
    let a = w / 2.0 - i;
    if p < a {
        return (w / 2.0 + p, i);
    }
    p -= a;
    if p < ih {
        return (w - i, i + p);
    }
    p -= ih;
    if p < iw {
        return (w - i - p, h - i);
    }
    p -= iw;
    if p < ih {
        return (i, h - i - p);
    }
    p -= ih;
    (i + p, i)
}

/// Length of the [`border_point`] path.
pub fn border_len(w: f32, h: f32, inset: f32) -> f32 {
    2.0 * (w - 2.0 * inset) + 2.0 * (h - 2.0 * inset)
}

thread_local! {
    static ROUND: RefCell<Option<ID2D1StrokeStyle>> = const { RefCell::new(None) };
}

/// Shared round-cap / round-join stroke style (shell thread).
pub fn round_caps() -> Option<ID2D1StrokeStyle> {
    ROUND.with(|r| {
        if r.borrow().is_none() {
            let props = D2D1_STROKE_STYLE_PROPERTIES {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                dashCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                miterLimit: 10.0,
                dashStyle: D2D1_DASH_STYLE_SOLID,
                dashOffset: 0.0,
            };
            *r.borrow_mut() = super::d2d().ok().and_then(|f| unsafe { f.CreateStrokeStyle(&props, None) }.ok());
        }
        r.borrow().clone()
    })
}

/// Windows "Show animations in Windows" is off (`SPI_GETCLIENTAREAANIMATION`): no wave, only
/// the hint itself.
pub fn reduce_motion() -> bool {
    let mut on = BOOL(1);
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut BOOL as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
    ok.is_ok() && !on.as_bool()
}

/// Would a wave on `monitor` be suppressed now (reduce motion, a game, a full-screen app on that
/// monitor, Do Not Disturb)?
pub fn suppressed(monitor: HMONITOR) -> bool {
    reduce_motion() || services::game_active() || services::dnd_active() || util::foreground_is_fullscreen(Some(monitor))
}

// ---- the wave ---------------------------------------------------------------------------------

/// Shape of the wave.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WaveKind {
    /// One soft pass of light from a span of the top edge (screen px, left/right — e.g. the
    /// notch) outward to both corners and a little way down the sides. `None` = top centre.
    Top {
        /// Span the light starts beside (physical screen x), e.g. the notch's window.
        from: Option<(i32, i32)>,
    },
    /// Two soft comets once around the whole border from the top centre, meeting at the bottom
    /// (Game Mode's sweep, quieter).
    Border,
}

/// Look of a wave.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaveStyle {
    /// `0xRRGGBB` (None = the Windows accent / Kinora theme accent).
    pub color: Option<u32>,
    /// Peak opacity of the light core (0..1); the glow is much fainter.
    pub strength: f32,
    /// Duration in seconds (clamped to 0.4..2.5).
    pub secs: f64,
}

impl Default for WaveStyle {
    fn default() -> WaveStyle {
        WaveStyle { color: None, strength: 0.55, secs: GENTLE_SECS }
    }
}

/// Geometry of one wave on one monitor (DIPs, monitor-relative).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Path {
    kind: WaveKind,
    w: f32,
    h: f32,
    /// Start of the left / right comet along the top edge (Top).
    start_l: f32,
    start_r: f32,
    /// How far down the sides the Top wave runs.
    side: f32,
}

impl Path {
    /// Path for a `w` × `h` DIP monitor; `from` is the start span in DIPs from the monitor's left.
    pub fn new(kind: WaveKind, w: f32, h: f32, from: Option<(f32, f32)>) -> Path {
        let (l, r) = from.unwrap_or((w / 2.0, w / 2.0));
        let (l, r) = (l.clamp(INSET, w - INSET), r.clamp(INSET, w - INSET));
        Path { kind, w, h, start_l: l.min(r), start_r: l.max(r), side: (h * 0.32).max(40.0) }
    }
    /// Length travelled by comet `dir` (0 = left / counter-clockwise, 1 = right / clockwise).
    pub fn len(&self, dir: usize) -> f32 {
        match self.kind {
            WaveKind::Top { .. } => self.top_len(dir) + self.side,
            WaveKind::Border => border_len(self.w, self.h, INSET) / 2.0,
        }
    }
    /// Length of comet `dir`'s run along the top edge (Top).
    pub fn top_len(&self, dir: usize) -> f32 {
        if dir == 0 {
            (self.start_l - INSET).max(0.0)
        } else {
            (self.w - INSET - self.start_r).max(0.0)
        }
    }
    /// Point of comet `dir` after travelling `s`.
    pub fn at(&self, dir: usize, s: f32) -> (f32, f32) {
        match self.kind {
            WaveKind::Top { .. } => {
                let top = self.top_len(dir);
                let s = s.clamp(0.0, top + self.side);
                if s <= top {
                    if dir == 0 {
                        (self.start_l - s, INSET)
                    } else {
                        (self.start_r + s, INSET)
                    }
                } else {
                    let y = INSET + (s - top);
                    if dir == 0 {
                        (INSET, y)
                    } else {
                        (self.w - INSET, y)
                    }
                }
            }
            WaveKind::Border => {
                let (x, y) = border_point(self.w, self.h, INSET, s);
                if dir == 0 {
                    (self.w - x, y)
                } else {
                    (x, y)
                }
            }
        }
    }
    /// Extra fade at distance `s` (the Top wave dies out down the sides).
    pub fn fade_at(&self, dir: usize, s: f32) -> f32 {
        match self.kind {
            WaveKind::Top { .. } => {
                let top = self.top_len(dir);
                1.0 - 0.9 * smooth(top, top + self.side, s)
            }
            WaveKind::Border => 1.0,
        }
    }
}

/// Head position and tail start of a comet at effect time `t` (0..1) on a path of length `len`.
pub fn comet_span(t: f32, len: f32) -> (f32, f32) {
    let head = len * super::ease_out_cubic((t / 0.82).clamp(0.0, 1.0));
    let tail = head - head.min(len * 0.34);
    (head, tail)
}

/// Overall opacity envelope at effect time `t` (0..1): quick fade in, long fade out.
pub fn envelope(t: f32) -> f32 {
    smooth(0.0, 0.12, t) * (1.0 - smooth(0.6, 1.0, t))
}

struct Shared {
    t: f32,
    path: Path,
    hue: f32,
    sat: f32,
    strength: f32,
}

impl Shared {
    fn color(&self, u: f32, a: f32) -> Color {
        hsv(self.hue + (u - 0.5) * 36.0, self.sat.max(0.55), 1.0, a)
    }
}

struct Strip {
    sh: Rc<RefCell<Shared>>,
    ox: f32,
    oy: f32,
}

impl Strip {
    fn line(&self, c: &mut Canvas<'_>, a: (f32, f32), b: (f32, f32), col: Color, width: f32, caps: &Option<ID2D1StrokeStyle>) {
        if let Some(br) = c.brush(col) {
            let p0 = Vector2 { X: a.0 - self.ox, Y: a.1 - self.oy };
            let p1 = Vector2 { X: b.0 - self.ox, Y: b.1 - self.oy };
            unsafe { c.rt().DrawLine(p0, p1, &br, width, caps.as_ref()) };
        }
    }
}

impl SurfaceHandler for Strip {
    fn paint(&mut self, c: &mut Canvas<'_>) {
        let sh = self.sh.borrow();
        let env = envelope(sh.t) * sh.strength;
        if env <= 0.004 {
            return;
        }
        let caps = round_caps();
        let zone = (self.ox - 30.0, self.oy - 30.0, self.ox + c.width() + 30.0, self.oy + c.height() + 30.0);
        let inside = |p: (f32, f32)| p.0 >= zone.0 && p.0 <= zone.2 && p.1 >= zone.1 && p.1 <= zone.3;
        const STEP: f32 = 10.0;
        for dir in 0..2 {
            let len = sh.path.len(dir);
            if len < 2.0 {
                continue;
            }
            let (head, tail) = comet_span(sh.t, len);
            if head - tail < 1.0 {
                continue;
            }
            let mut s = tail;
            while s < head {
                let s1 = head.min(s + STEP);
                let (q0, q1) = (sh.path.at(dir, s), sh.path.at(dir, s1));
                if inside(((q0.0 + q1.0) / 2.0, (q0.1 + q1.1) / 2.0)) {
                    let u = (s - tail) / (head - tail);
                    let a = u.powf(1.6) * env * sh.path.fade_at(dir, s);
                    let col = sh.color(u, 1.0);
                    self.line(c, q0, q1, col.with_alpha(a * 0.12), 18.0, &caps);
                    self.line(c, q0, q1, col.with_alpha(a * 0.32), 7.0, &caps);
                    self.line(c, q0, q1, col.with_alpha(a), 2.4, &caps);
                }
                s += STEP;
            }
            // soft head: concentric discs
            let hp = sh.path.at(dir, head);
            if inside(hp) {
                let a = env * sh.path.fade_at(dir, head);
                let hc = sh.color(0.95, 1.0);
                for (rad, k, white) in [(22.0, 0.08, false), (12.0, 0.18, false), (4.5, 0.75, true)] {
                    let col = if white { super::rgba(0xFFFFFF, k * a) } else { hc.with_alpha(k * a) };
                    c.fill_ellipse(super::rect(hp.0 - rad - self.ox, hp.1 - rad - self.oy, hp.0 + rad - self.ox, hp.1 + rad - self.oy), col);
                }
            }
        }
    }
    fn hit(&mut self, _cx: &SurfaceCtx, _x: f32, _y: f32) -> bool {
        false
    }
}

struct Wave {
    sh: Rc<RefCell<Shared>>,
    strips: Vec<Surface<Strip>>,
    mon: HMONITOR,
    real: f64,
    secs: f64,
    frame: u32,
}

impl Wave {
    fn destroy(&self) {
        for s in &self.strips {
            s.destroy();
        }
    }
}

thread_local! {
    static WAVE: RefCell<Option<Wave>> = const { RefCell::new(None) };
    static GEN: Cell<u64> = const { Cell::new(0) };
}

fn finish() {
    if let Some(w) = WAVE.with(|w| w.borrow_mut().take()) {
        w.destroy();
    }
}

/// Remove a running wave now (shell thread).
pub fn stop_wave() {
    GEN.with(|g| g.set(g.get() + 1));
    finish();
}

/// Is a wave on screen? (shell thread)
pub fn wave_running() -> bool {
    WAVE.with(|w| w.borrow().is_some())
}

/// Play the default gentle wave on `monitor` (accent colour, [`GENTLE_SECS`]). Returns false
/// when it is suppressed (see [`suppressed`]) or could not be created. Shell thread only.
pub fn edge_wave(kind: WaveKind, monitor: HMONITOR) -> bool {
    edge_wave_with(kind, monitor, WaveStyle::default())
}

/// [`edge_wave`] with a custom colour / strength / duration.
pub fn edge_wave_with(kind: WaveKind, monitor: HMONITOR, style: WaveStyle) -> bool {
    if !runtime::is_shell_thread() || suppressed(monitor) {
        return false;
    }
    stop_wave();
    let Some(m) = super::monitors().into_iter().find(|m| m.handle == monitor) else { return false };
    let rc = m.rect;
    let s = m.scale.max(0.5);
    let (w, h) = ((rc.right - rc.left) as f32 / s, (rc.bottom - rc.top) as f32 / s);
    let from = match kind {
        WaveKind::Top { from: Some((l, r)) } => Some(((l - rc.left) as f32 / s - 6.0, (r - rc.left) as f32 / s + 6.0)),
        _ => None,
    };
    let path = Path::new(kind, w, h, from);
    let rgb = style.color.unwrap_or_else(|| {
        let a = super::theme().accent;
        ((a.r * 255.0) as u32) << 16 | ((a.g * 255.0) as u32) << 8 | (a.b * 255.0) as u32
    });
    let (mut hue, mut sat) = to_hsv(rgb);
    if sat < 0.15 {
        (hue, sat) = (250.0, 0.7); // grey accent → pleasant violet
    }
    let sh = Rc::new(RefCell::new(Shared { t: 0.0, path, hue, sat, strength: style.strength.clamp(0.05, 1.0) }));
    let th = (THICK * s).round() as i32;
    let rects: Vec<RECT> = match kind {
        WaveKind::Top { .. } => {
            let side = ((path.side + 30.0) * s).round() as i32;
            vec![
                RECT { left: rc.left, top: rc.top, right: rc.right, bottom: rc.top + th },
                RECT { left: rc.left, top: rc.top + th, right: rc.left + th, bottom: (rc.top + th + side).min(rc.bottom) },
                RECT { left: rc.right - th, top: rc.top + th, right: rc.right, bottom: (rc.top + th + side).min(rc.bottom) },
            ]
        }
        WaveKind::Border => vec![
            RECT { left: rc.left, top: rc.top, right: rc.right, bottom: rc.top + th },
            RECT { left: rc.left, top: rc.bottom - th, right: rc.right, bottom: rc.bottom },
            RECT { left: rc.left, top: rc.top + th, right: rc.left + th, bottom: rc.bottom - th },
            RECT { left: rc.right - th, top: rc.top + th, right: rc.right, bottom: rc.bottom - th },
        ],
    };
    let mut strips = Vec::new();
    for r in rects {
        let st = Strip { sh: sh.clone(), ox: (r.left - rc.left) as f32 / s, oy: (r.top - rc.top) as f32 / s };
        match Surface::create("Kinora Edge Wave", true, true, st) {
            Ok(surf) => {
                surf.set_bounds(r);
                strips.push(surf);
            }
            Err(_) => {
                for x in &strips {
                    x.destroy();
                }
                return false;
            }
        }
    }
    for x in &strips {
        x.show(true);
    }
    let secs = style.secs.clamp(0.4, 2.5);
    WAVE.with(|w| *w.borrow_mut() = Some(Wave { sh, strips, mon: monitor, real: 0.0, secs, frame: 0 }));
    let gen = GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    runtime::animate(move |dt| {
        if GEN.with(|g| g.get()) != gen {
            return false;
        }
        let keep = WAVE.with(|w| {
            let mut b = w.borrow_mut();
            let Some(wv) = b.as_mut() else { return false };
            wv.real += dt.min(0.05);
            wv.frame += 1;
            if wv.real >= wv.secs {
                return false;
            }
            // A game / full-screen app took over: leave at once (~100 ms checks).
            if wv.frame % 6 == 0 && (services::game_active() || util::foreground_is_fullscreen(Some(wv.mon))) {
                return false;
            }
            wv.sh.borrow_mut().t = (wv.real / wv.secs) as f32;
            for s in &wv.strips {
                s.render_now();
            }
            true
        });
        if !keep {
            finish();
        }
        keep
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        let (h, s) = to_hsv(0xFF0000);
        assert!(h.abs() < 0.01 && (s - 1.0).abs() < 0.01);
        let c = hsv(120.0, 1.0, 1.0, 1.0);
        assert!(c.g > 0.99 && c.r < 0.01);
        assert_eq!(smooth(0.0, 1.0, -1.0), 0.0);
        assert_eq!(smooth(0.0, 1.0, 2.0), 1.0);
    }

    #[test]
    fn border_path() {
        let (x, y) = border_point(100.0, 50.0, INSET, 0.0);
        assert!((x - 50.0).abs() < 1e-4 && (y - INSET).abs() < 1e-4);
        let half = border_len(100.0, 50.0, INSET) / 2.0;
        let (x, y) = border_point(100.0, 50.0, INSET, half);
        assert!((x - 50.0).abs() < 1e-3 && (y - (50.0 - INSET)).abs() < 1e-3);
    }

    #[test]
    fn top_path_runs_outward_from_the_notch() {
        let p = Path::new(WaveKind::Top { from: None }, 1000.0, 600.0, Some((400.0, 600.0)));
        assert_eq!(p.at(0, 0.0), (400.0, INSET));
        assert_eq!(p.at(1, 0.0), (600.0, INSET));
        // left comet reaches the corner, then goes down
        let top = p.top_len(0);
        assert!((top - (400.0 - INSET)).abs() < 1e-3);
        assert_eq!(p.at(0, top + 10.0), (INSET, INSET + 10.0));
        assert_eq!(p.at(1, p.len(1) + 50.0).0, 1000.0 - INSET);
        // fades out down the side
        assert!(p.fade_at(0, 0.0) > 0.99 && p.fade_at(0, p.len(0)) < 0.11);
    }

    #[test]
    fn timing() {
        assert_eq!(envelope(0.0), 0.0);
        assert!(envelope(0.3) > 0.99);
        assert!(envelope(1.0) < 1e-6);
        let (h, t) = comet_span(1.0, 500.0);
        assert!((h - 500.0).abs() < 1e-3 && t < h);
        let (h0, t0) = comet_span(0.0, 500.0);
        assert_eq!((h0, t0), (0.0, 0.0));
    }
}
