//! Game Mode entrance effect: two comets of light race around the screen edges from the top
//! centre and meet at the bottom, then the border pulses and fades; a small pill at the top
//! shows the game's icon, name and "Game Mode on".
//!
//! Rules (the user's machine): it is drawn on four thin click-through edge strips per monitor
//! (never one big window), it lasts at most [`MAX_SECS`], and it **never sits over the game**:
//! when the game already covers its monitor it plays only on the other monitors, and as soon
//! as the game takes over its monitor the effect there is destroyed at once. With a single
//! monitor that the game covers, nothing is drawn ([`play`] returns false; the caller shows a
//! normal notch toast instead).

use std::cell::RefCell;
use std::rc::Rc;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::ID2D1StrokeStyle;
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_SEMI_BOLD;
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, HMONITOR, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindow};
use windows_numerics::Vector2;

use kinora_shell_core::gfx::wave::{border_point, hsv, round_caps, smooth, to_hsv};
use kinora_shell_core::gfx::{self, Align, Canvas, Color, Surface, SurfaceCtx, SurfaceHandler, TextStyle};
use kinora_shell_core::{i18n, runtime, settings, tr, trf, util};

use crate::detect;

/// Longest the effect may stay on screen (seconds).
pub const MAX_SECS: f64 = 1.2;
const THICK: f32 = 64.0; // strip thickness (DIP)
const INSET: f32 = 2.5; // light path inset from the screen edge (DIP)
const TIMELINE: f64 = 2.7; // effect time; played at TIMELINE / MAX_SECS speed

/// `#RRGGBB` → `0xRRGGBB` (`def` when invalid).
pub fn parse_hex(s: &str, def: u32) -> u32 {
    let t = s.trim().trim_start_matches('#');
    if t.len() < 6 {
        return def;
    }
    u32::from_str_radix(&t[..6], 16).unwrap_or(def)
}

/// State shared by every window of one effect.
struct Shared {
    t: f64,
    style: i32,
    rainbow: bool,
    base_h: f32,
    base_s: f32,
    exe: String,
    name: String,
    freed: u64,
}

impl Shared {
    fn palette(&self, u: f32, alpha: f32) -> Color {
        let t = self.t as f32;
        if self.rainbow {
            return hsv((u * 300.0 + t * 140.0) % 360.0, 0.82, 1.0, alpha);
        }
        let h = self.base_h + (u - 0.5) * 80.0 + 18.0 * (t * 3.0 + u * 6.0).sin();
        hsv(h, self.base_s.max(0.62), 1.0, alpha)
    }
}

/// Monitor geometry in DIPs.
#[derive(Clone, Copy)]
struct Geom {
    w: f32,
    h: f32,
    p: f32,
}

impl Geom {
    /// Point on the clockwise light path starting at the top centre (shared with the edge wave).
    fn at(&self, p: f32) -> (f32, f32) {
        border_point(self.w, self.h, INSET, p)
    }
    fn angle_u(&self, x: f32, y: f32) -> f32 {
        ((y - self.h / 2.0).atan2(x - self.w / 2.0) + std::f32::consts::PI) / std::f32::consts::TAU
    }
}

struct Strip {
    sh: Rc<RefCell<Shared>>,
    g: Geom,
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
        let g = self.g;
        let (sw, shh) = (c.width(), c.height());
        let mine = (self.ox, self.oy, self.ox + sw, self.oy + shh);
        let t = sh.t as f32;
        let horiz = sw > shh;
        let top = horiz && self.oy < 1.0;
        let left = !horiz && self.ox < 1.0;
        let caps = round_caps();

        // ---- border glow (end of the sweep, or the whole "Pulse" style) ----
        let env = if sh.style == 0 {
            smooth(1.0, 1.3, t) * (0.72 + 0.28 * (std::f32::consts::TAU * (t - 1.3).max(0.0) / 0.55).cos()) * (1.0 - smooth(1.95, 2.65, t))
        } else {
            smooth(0.0, 0.4, t) * (0.68 + 0.32 * (std::f32::consts::TAU * t / 0.6).cos()) * (1.0 - smooth(1.9, 2.6, t))
        };
        if env > 0.003 {
            let (a0, a1) = if horiz {
                let y = if top { INSET } else { g.h - INSET };
                ((0.0, y), (g.w, y))
            } else {
                let x = if left { INSET } else { g.w - INSET };
                ((x, self.oy), (x, self.oy + shh))
            };
            const N: usize = 24;
            for k in 0..N {
                let (f0, f1) = (k as f32 / N as f32, (k + 1) as f32 / N as f32);
                let p0 = (a0.0 + (a1.0 - a0.0) * f0, a0.1 + (a1.1 - a0.1) * f0);
                let p1 = (a0.0 + (a1.0 - a0.0) * f1, a0.1 + (a1.1 - a0.1) * f1);
                let col = sh.palette(g.angle_u((p0.0 + p1.0) / 2.0, (p0.1 + p1.1) / 2.0), 1.0);
                // inner glow bands, fading away from the edge
                for b in 0..6 {
                    let d = INSET + b as f32 * 7.0 + 7.0;
                    let r = if horiz {
                        if top {
                            gfx::rect(p0.0 - self.ox, 0.0, p1.0 - self.ox, d)
                        } else {
                            gfx::rect(p0.0 - self.ox, shh - d, p1.0 - self.ox, shh)
                        }
                    } else if left {
                        gfx::rect(0.0, p0.1 - self.oy, d, p1.1 - self.oy)
                    } else {
                        gfx::rect(sw - d, p0.1 - self.oy, sw, p1.1 - self.oy)
                    };
                    c.fill_round(r, 0.0, col.with_alpha(env * 0.055));
                }
                for (w, a) in [(16.0, 0.22), (7.0, 0.5), (2.4, 1.0)] {
                    self.line(c, p0, p1, col.with_alpha(env * a), w, &caps);
                }
            }
        }

        // ---- comets (Sweep style) ----
        if sh.style == 0 && t < 1.6 {
            let half = g.p / 2.0;
            let head = half * gfx::ease_in_out_cubic((t / 1.15).min(1.0));
            let tail_len = head.min(g.p * 0.24);
            let collapse = smooth(1.15, 1.55, t); // the tail flows into the meeting point
            let tail_start = head - tail_len * (1.0 - collapse);
            let comet_a = 1.0 - smooth(1.35, 1.6, t);
            if head - tail_start > 1.0 && comet_a > 0.0 {
                const STEP: f32 = 12.0;
                let zone = (mine.0 - 40.0, mine.1 - 40.0, mine.2 + 40.0, mine.3 + 40.0);
                for dir in 0..2 {
                    let pt = |p: f32| {
                        let (x, y) = g.at(p);
                        (if dir == 1 { g.w - x } else { x }, y)
                    };
                    let mut p = tail_start;
                    while p < head {
                        let p1 = head.min(p + STEP);
                        let (q0, q1) = (pt(p), pt(p1));
                        let (mx, my) = ((q0.0 + q1.0) / 2.0, (q0.1 + q1.1) / 2.0);
                        if mx >= zone.0 && mx <= zone.2 && my >= zone.1 && my <= zone.3 {
                            let uu = (p - tail_start) / (head - tail_start);
                            let a = uu.powf(1.6) * comet_a;
                            let mut col = sh.palette(uu * 0.9 + 0.05, 1.0);
                            if uu > 0.8 {
                                let w = (uu - 0.8) / 0.2 * 0.6;
                                col = Color { r: gfx::lerp(col.r, 1.0, w), g: gfx::lerp(col.g, 1.0, w), b: gfx::lerp(col.b, 1.0, w), a: 1.0 };
                            }
                            self.line(c, q0, q1, col.with_alpha(a * 0.16), 22.0, &caps);
                            self.line(c, q0, q1, col.with_alpha(a * 0.42), 9.0, &caps);
                            self.line(c, q0, q1, col.with_alpha(a), 3.2, &caps);
                        }
                        p += STEP;
                    }
                    // bright head: concentric discs instead of a radial gradient
                    let hp = pt(head);
                    if hp.0 > zone.0 - 40.0 && hp.0 < zone.2 + 40.0 && hp.1 > zone.1 - 40.0 && hp.1 < zone.3 + 40.0 {
                        let hc = sh.palette(0.95, 1.0);
                        for (rad, a, white) in [(40.0, 0.10, false), (26.0, 0.18, false), (14.0, 0.35, false), (6.0, 0.9, true)] {
                            let col = if white { gfx::rgba(0xFFFFFF, a * comet_a) } else { hc.with_alpha(a * comet_a) };
                            c.fill_ellipse(gfx::rect(hp.0 - rad - self.ox, hp.1 - rad - self.oy, hp.0 + rad - self.ox, hp.1 + rad - self.oy), col);
                        }
                    }
                }
            }
        }
    }
    fn hit(&mut self, _cx: &SurfaceCtx, _x: f32, _y: f32) -> bool {
        false
    }
}

struct Pill {
    sh: Rc<RefCell<Shared>>,
}

impl SurfaceHandler for Pill {
    fn paint(&mut self, c: &mut Canvas<'_>) {
        let sh = self.sh.borrow();
        let th = gfx::theme();
        let t = sh.t as f32;
        let fade_in = gfx::ease_out_cubic(t / 0.5);
        let fade_out = smooth(2.25, 2.7, t);
        let alpha = fade_in.min(1.0 - fade_out);
        if alpha <= 0.01 {
            return;
        }
        let slide = (1.0 - fade_in) * -70.0 - fade_out * 50.0;
        let ts = TextStyle { size: 15.0, weight: DWRITE_FONT_WEIGHT_SEMI_BOLD, ..Default::default() };
        let ss = TextStyle::new(12.0);
        let mut sub = tr("Game Mode on");
        if sh.freed > 0 {
            sub += &format!("  ·  {}", trf!("Freed %ls", crate::lists::fmt_mb(sh.freed)));
        }
        let content = c.measure(&sh.name, 300.0, &ts).0.max(c.measure(&sub, 300.0, &ss).0);
        let w = (64.0 + content + 22.0).clamp(220.0, (c.width() - 20.0).max(220.0));
        let h = 60.0;
        let (x, y) = ((c.width() - w) / 2.0, 16.0 + slide);
        let pr = gfx::xywh(x, y, w, h);
        c.fill_round(pr, h / 2.0, th.background.with_alpha(0.92 * alpha));
        c.stroke_round(pr, h / 2.0, sh.palette(0.5, alpha * (0.55 + 0.45 * (t * 5.0).sin())), 1.6);
        let rtl = i18n::rtl();
        let icon_x = if rtl { pr.right - 12.0 - 40.0 } else { pr.left + 12.0 };
        let ir = gfx::xywh(icon_x, y + 10.0, 40.0, 40.0);
        match c.icon_for_path(&sh.exe, 64) {
            Some(b) => c.draw_bitmap(&b, ir, alpha),
            None => c.glyph("\u{E7FC}", ir, th.accent.with_alpha(alpha), 24.0),
        }
        let (tx0, tx1) = if rtl { (pr.left + 14.0, ir.left - 12.0) } else { (ir.right + 12.0, pr.right - 14.0) };
        c.text(&sh.name, gfx::rect(tx0, y + 9.0, tx1, y + 31.0), th.text.fade(alpha), &ts.align(Align::Leading));
        c.text(&sub, gfx::rect(tx0, y + 31.0, tx1, y + 51.0), th.text_dim.fade(alpha), &ss);
    }
    fn hit(&mut self, _cx: &SurfaceCtx, _x: f32, _y: f32) -> bool {
        false
    }
}

/// The effect on one monitor. Dropping it destroys its windows.
struct Fx {
    mon: HMONITOR,
    strips: Vec<Surface<Strip>>,
    pill: Option<Surface<Pill>>,
}

impl Fx {
    fn create(sh: &Rc<RefCell<Shared>>, m: &gfx::MonitorInfo, with_pill: bool) -> Option<Fx> {
        let rc = m.rect;
        let s = m.scale.max(0.5);
        let g = Geom { w: (rc.right - rc.left) as f32 / s, h: (rc.bottom - rc.top) as f32 / s, p: 0.0 };
        let g = Geom { p: 2.0 * (g.w - 2.0 * INSET) + 2.0 * (g.h - 2.0 * INSET), ..g };
        let th = (THICK * s).round() as i32;
        let rects = [
            RECT { left: rc.left, top: rc.top, right: rc.right, bottom: rc.top + th },
            RECT { left: rc.left, top: rc.bottom - th, right: rc.right, bottom: rc.bottom },
            RECT { left: rc.left, top: rc.top + th, right: rc.left + th, bottom: rc.bottom - th },
            RECT { left: rc.right - th, top: rc.top + th, right: rc.right, bottom: rc.bottom - th },
        ];
        let mut fx = Fx { mon: m.handle, strips: Vec::new(), pill: None };
        for r in rects {
            let st = Strip { sh: sh.clone(), g, ox: (r.left - rc.left) as f32 / s, oy: (r.top - rc.top) as f32 / s };
            let surf = Surface::create("Kinora Game Intro", true, true, st).ok()?;
            surf.set_bounds(r);
            fx.strips.push(surf);
        }
        if with_pill {
            if let Ok(p) = Surface::create("Kinora Game Pill", true, true, Pill { sh: sh.clone() }) {
                let pw = (g.w.min(520.0) * s).round() as i32;
                let ph = (100.0 * s).round() as i32;
                let cx = (rc.left + rc.right) / 2;
                p.set_bounds(RECT { left: cx - pw / 2, top: rc.top, right: cx + pw / 2, bottom: rc.top + ph });
                fx.pill = Some(p);
            }
        }
        for s in &fx.strips {
            s.show(true);
        }
        if let Some(p) = &fx.pill {
            p.show(true);
        }
        Some(fx)
    }
    fn render(&self) {
        for s in &self.strips {
            s.render_now();
        }
        if let Some(p) = &self.pill {
            p.render_now();
        }
    }
    fn destroy(&self) {
        for s in &self.strips {
            s.destroy();
        }
        if let Some(p) = &self.pill {
            p.destroy();
        }
    }
}

struct Intro {
    sh: Rc<RefCell<Shared>>,
    fx: Vec<Fx>,
    real: f64,
    frame: u32,
    game: HWND,
    game_pid: u32,
    game_mon: HMONITOR,
}

thread_local! {
    static INTRO: RefCell<Option<Intro>> = const { RefCell::new(None) };
    static GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn finish() {
    let old = INTRO.with(|i| i.borrow_mut().take());
    if let Some(i) = old {
        for f in &i.fx {
            f.destroy();
        }
    }
}

/// Does a window of the game now cover its monitor? Checks the window we started with and the
/// foreground window when it belongs to the game (splash → main window).
fn game_covers(game: HWND, pid: u32) -> Option<HMONITOR> {
    let fg = unsafe { GetForegroundWindow() };
    for h in [game, fg] {
        if h.0.is_null() || !unsafe { IsWindow(Some(h)) }.as_bool() {
            continue;
        }
        if h != game && (pid == 0 || detect::pid_of(h) != pid) {
            continue;
        }
        if detect::covers_monitor(h) || (h == fg && detect::d3d_fullscreen()) {
            return Some(unsafe { MonitorFromWindow(h, MONITOR_DEFAULTTOPRIMARY) });
        }
    }
    None
}

/// Play the effect for a game window. Returns false when nothing could be shown (style "Off",
/// or one monitor that the game already covers). Shell thread.
pub fn play(game: HWND, exe: &str, name: &str) -> bool {
    stop();
    let style = settings::get_int("game.introStyle", 0);
    if style >= 2 {
        return false;
    }
    let color_mode = settings::get_int("game.introColor", 0);
    let base = if color_mode == 2 { parse_hex(&settings::get_str("game.introHex", "#7C5CFF"), 0x7C5CFF) } else { util::accent_color() };
    let (mut bh, mut bs) = to_hsv(base);
    if bs < 0.15 {
        (bh, bs) = (250.0, 0.7); // grey accent → pleasant violet
    }
    let game_pid = if game.0.is_null() { 0 } else { detect::pid_of(game) };
    let anchor = if game.0.is_null() { unsafe { GetForegroundWindow() } } else { game };
    let game_mon = unsafe { MonitorFromWindow(anchor, MONITOR_DEFAULTTOPRIMARY) };
    // Where: 0 = the game's screen (default, what the user asked for), 1 = every screen,
    // 2 = only the other screens (never draws over the game).
    let place = settings::get_int("game.introWhere", 0);
    let mons = gfx::monitors();
    let targets: Vec<&gfx::MonitorInfo> = match place {
        1 => mons.iter().collect(),
        2 => mons.iter().filter(|m| m.handle != game_mon).collect(),
        _ => mons.iter().filter(|m| m.handle == game_mon).collect(),
    };
    if targets.is_empty() {
        return false;
    }
    let sh = Rc::new(RefCell::new(Shared {
        t: 0.0,
        style,
        rainbow: color_mode == 1,
        base_h: bh,
        base_s: bs,
        exe: exe.to_owned(),
        name: name.to_owned(),
        freed: 0,
    }));
    let mut fx = Vec::new();
    for m in targets {
        if let Some(f) = Fx::create(&sh, m, fx.is_empty()) {
            fx.push(f);
        }
    }
    if fx.is_empty() {
        return false;
    }
    INTRO.with(|i| *i.borrow_mut() = Some(Intro { sh, fx, real: 0.0, frame: 0, game, game_pid, game_mon }));
    let gen = GEN.with(|g| {
        g.set(g.get() + 1);
        g.get()
    });
    runtime::animate(move |dt| {
        if GEN.with(|g| g.get()) != gen {
            return false;
        }
        let keep = INTRO.with(|i| {
            let mut b = i.borrow_mut();
            let Some(it) = b.as_mut() else { return false };
            let dt = dt.min(0.05);
            it.real += dt;
            it.sh.borrow_mut().t = (it.real * TIMELINE / MAX_SECS).min(TIMELINE);
            it.frame += 1;
            // "Other screens only": every ~100 ms, leave the game's monitor once it takes it over.
            if place == 2 && it.frame % 6 == 0 {
                if let Some(m) = game_covers(it.game, it.game_pid) {
                    it.game_mon = m;
                    let gm = it.game_mon;
                    it.fx.retain(|f| {
                        if f.mon == gm {
                            f.destroy();
                            false
                        } else {
                            true
                        }
                    });
                }
            }
            if it.fx.is_empty() || it.real >= MAX_SECS {
                return false;
            }
            for f in &it.fx {
                f.render();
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

/// Show "Freed …" in the pill once the RAM step finished.
pub fn set_freed(bytes: u64) {
    INTRO.with(|i| {
        if let Some(it) = i.borrow().as_ref() {
            it.sh.borrow_mut().freed = bytes;
        }
    });
}

/// Remove the effect now.
pub fn stop() {
    GEN.with(|g| g.set(g.get() + 1));
    finish();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_and_path() {
        assert_eq!(parse_hex("#FF3366", 0), 0xFF3366);
        assert_eq!(parse_hex(" 7c5cff ", 0), 0x7C5CFF);
        assert_eq!(parse_hex("#zz", 5), 5);
        let (h, s) = to_hsv(0xFF0000);
        assert!(h.abs() < 0.01 && (s - 1.0).abs() < 0.01);
        let c = hsv(120.0, 1.0, 1.0, 1.0);
        assert!(c.g > 0.99 && c.r < 0.01);
        let g = Geom { w: 100.0, h: 50.0, p: 2.0 * 95.0 + 2.0 * 45.0 };
        let (x, y) = g.at(0.0);
        assert!((x - 50.0).abs() < 1e-4 && (y - INSET).abs() < 1e-4);
        let (x, y) = g.at(g.p / 2.0);
        assert!((x - 50.0).abs() < 1e-3 && (y - (50.0 - INSET)).abs() < 1e-3); // comets meet at the bottom centre
    }
}
