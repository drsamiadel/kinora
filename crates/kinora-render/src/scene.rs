//! Turns (project, motion, time) into a list of layers. Pure CPU math, shared by preview and export.

use crate::inputfx::{self as fx, Clock, ScrollDir};
use crate::overlay::{KeystrokeCache, MousePart, MOUSE_BODY};
use crate::Image;
use kinora_motion::Motion;
use kinora_project::*;
use std::collections::HashMap;

#[derive(Clone)]
pub enum Tex {
    None,
    Screen,
    Camera,
    /// Cached by key (cursor id, keystroke label...)
    Image(String, Image),
}

#[derive(Clone)]
pub struct Layer {
    pub kind: u32,
    pub tex: Tex,
    pub samples: u32,
    pub quad: [f32; 4],
    pub rect: [f32; 4],
    pub prm: [f32; 4],
    pub c1: [f32; 4],
    pub c2: [f32; 4],
    pub view: [f32; 4],
    pub pview: [f32; 4],
    pub crop: [f32; 4],
    pub vel: [f32; 4],
}

impl Default for Layer {
    fn default() -> Self {
        Self {
            kind: 0,
            tex: Tex::None,
            samples: 1,
            quad: [0.0; 4],
            rect: [0.0; 4],
            prm: [0.0, 0.0, 1.0, 0.0],
            c1: [0.0; 4],
            c2: [0.0; 4],
            view: [0.0, 0.0, 1.0, 0.0],
            pview: [0.0, 0.0, 1.0, 0.0],
            crop: [0.0, 0.0, 1.0, 1.0],
            vel: [0.0; 4],
        }
    }
}

pub struct Scene {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<Layer>,
}

/// Cursor bitmaps of a recording + crisp vector replacements.
pub struct CursorAssets {
    pub images: HashMap<String, (CursorImage, Image)>,
    pub vector_arrow: Option<Image>,
    pub shapes: Vec<CursorShapeEvent>,
}

const ARROW_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 32 32"><path d="M2 2 L2 24.6 L7.7 19.3 L11.4 27.8 L15.2 26.2 L11.5 17.9 L19.2 17.9 Z" fill="#000" stroke="#fff" stroke-width="1.7" stroke-linejoin="round"/></svg>"##;

pub fn rasterize_svg(svg: &str, size: u32) -> Option<Image> {
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).ok()?;
    let mut pm = resvg::tiny_skia::Pixmap::new(size, size)?;
    let s = size as f32 / tree.size().width();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(s, s), &mut pm.as_mut());
    // tiny-skia is premultiplied; un-premultiply
    let mut px = pm.take();
    for c in px.chunks_exact_mut(4) {
        let a = c[3] as u32;
        if a > 0 && a < 255 {
            for i in 0..3 {
                c[i] = ((c[i] as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Some(Image::new(size, size, px))
}

impl CursorAssets {
    pub fn load(dir: &ProjectDir, events: &InputEvents) -> Self {
        let mut images = HashMap::new();
        for ci in &events.images {
            if let Ok(img) = image::open(dir.file(&ci.file)) {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                images.insert(ci.id.clone(), (ci.clone(), Image::new(w, h, rgba.into_raw())));
            }
        }
        Self { images, vector_arrow: rasterize_svg(ARROW_SVG, 128), shapes: events.shapes.clone() }
    }

    fn shape_at(&self, t: f64) -> Option<&str> {
        let i = self.shapes.partition_point(|s| s.t <= t);
        if i == 0 {
            self.shapes.first().map(|s| s.id.as_str())
        } else {
            Some(self.shapes[i - 1].id.as_str())
        }
    }
}

pub struct SceneInputs<'a> {
    pub meta: &'a RecordingMeta,
    pub project: &'a ProjectConfig,
    pub motion: &'a Motion,
    pub cursors: &'a CursorAssets,
    pub keys: &'a [KeyEvent],
    pub keystrokes: Option<&'a KeystrokeCache>,
    /// Text overlays (None: not drawn).
    pub texts: Option<&'a crate::text::TextCache>,
    /// Draw caption text items (the export can leave them to the .srt file).
    pub burn_captions: bool,
    pub has_camera_frame: bool,
    pub camera_size: (u32, u32),
    /// Output frame duration (seconds of source time), drives motion blur.
    pub frame_dt: f64,
}

/// Output pixel size for a project at a given "resolution" (shorter side).
pub fn output_size(meta: &RecordingMeta, aspect: Aspect, short_side: u32) -> (u32, u32) {
    let cw = meta.screen.width as f64 * meta.screen.crop.w;
    let ch = meta.screen.height as f64 * meta.screen.crop.h;
    let r = aspect.ratio(cw / ch.max(1.0));
    let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
    if r >= 1.0 {
        (even(short_side as f64 * r), even(short_side as f64))
    } else {
        (even(short_side as f64), even(short_side as f64 / r))
    }
}

fn rgb(c: u32) -> [f32; 4] {
    [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0, 1.0]
}

pub fn build_scene(inp: &SceneInputs, t: f64, width: u32, height: u32) -> Scene {
    let p = inp.project;
    let meta = inp.meta;
    let (w, h) = (width as f32, height as f32);
    let m = w.min(h);
    let mut layers = vec![];

    // ---- background
    let mut bg = Layer { kind: 0, quad: [0.0, 0.0, w, h], ..Default::default() };
    match p.background.kind {
        BackgroundKind::Gradient { from, to, angle } => {
            bg.c1 = rgb(from);
            bg.c2 = rgb(to);
            bg.view[3] = angle.to_radians();
        }
        BackgroundKind::Solid { color } => {
            bg.c1 = rgb(color);
            bg.c2 = rgb(color);
        }
    }
    layers.push(bg);

    // ---- frame rect
    let crop = meta.screen.crop;
    let cw = meta.screen.width as f64 * crop.w;
    let ch = meta.screen.height as f64 * crop.h;
    let content_aspect = (cw / ch.max(1.0)) as f32;
    let pad = p.background.padding.clamp(0.0, 0.3) * m;
    let (aw, ah) = ((w - 2.0 * pad).max(2.0), (h - 2.0 * pad).max(2.0));
    let fit = |aw: f32, ah: f32| if aw / ah > content_aspect { (ah * content_aspect, ah) } else { (aw, aw / content_aspect) };
    let (fw0, fh0) = fit(aw, ah);
    let frame_n = [(w - fw0) / 2.0, (h - fh0) / 2.0, fw0, fh0];
    let lw = layout_weights(&p.layouts, t);
    let side = if inp.has_camera_frame { lw.side as f32 } else { 0.0 };
    // side by side: screen + camera panel next to each other (stacked on tall outputs)
    let (frame_s, panel) = {
        let gap = m * 0.025;
        if w >= h {
            let cpw = aw * 0.3;
            let (sw_, sh_) = fit((aw - cpw - gap).max(2.0), ah);
            let x0 = (w - (sw_ + gap + cpw)) / 2.0;
            let y0 = (h - sh_) / 2.0;
            ([x0, y0, sw_, sh_], [x0 + sw_ + gap, y0, cpw, sh_])
        } else {
            let cph = ah * 0.32;
            let (sw_, sh_) = fit(aw, (ah - cph - gap).max(2.0));
            let y0 = (h - (sh_ + gap + cph)) / 2.0;
            let x0 = (w - sw_) / 2.0;
            ([x0, y0, sw_, sh_], [x0, y0 + sh_ + gap, sw_, cph])
        }
    };
    let lerp4 = |a: [f32; 4], b: [f32; 4], k: f32| [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k, a[3] + (b[3] - a[3]) * k];
    let frame = lerp4(frame_n, frame_s, side);
    let (fw, fh) = (frame[2], frame[3]);
    let radius = if pad < 0.5 && side < 0.01 { 0.0 } else { p.background.radius * m.max(1.0) };

    // ---- shadow
    if p.background.shadow > 0.01 && pad > 1.0 {
        let soft = m * 0.035 * (0.5 + p.background.shadow);
        let off = m * 0.012 * p.background.shadow;
        let r = [frame[0], frame[1] + off, frame[2], frame[3]];
        layers.push(Layer {
            kind: 1,
            quad: [r[0] - soft * 2.0, r[1] - soft * 2.0, r[2] + soft * 4.0, r[3] + soft * 4.0],
            rect: r,
            prm: [radius, soft, 0.55 * p.background.shadow, 0.0],
            ..Default::default()
        });
    }

    // ---- screen with zoom
    let z = inp.motion.zoom.sample(t);
    let zp = inp.motion.zoom.sample((t - inp.frame_dt * 0.9).max(0.0));
    let (ox, oy, s) = z.view();
    let (pox, poy, ps) = zp.view();
    let delta_px = (((ox - pox).abs() + (oy - poy).abs()) / s + (s - ps).abs() / s) as f32 * fw.max(fh);
    let blur = p.zoom.motion_blur.clamp(0.0, 1.0);
    let samples = if blur > 0.01 && delta_px > 1.5 { ((delta_px * blur).ceil() as u32).clamp(2, 16) } else { 1 };
    let (bpx, bpy, bps) = if samples > 1 {
        let k = blur as f64;
        (ox + (pox - ox) * k, oy + (poy - oy) * k, s + (ps - s) * k)
    } else {
        (ox, oy, s)
    };
    layers.push(Layer {
        kind: 2,
        tex: Tex::Screen,
        samples,
        quad: frame,
        rect: frame,
        prm: [radius, 0.0, 1.0, 0.0],
        view: [ox as f32, oy as f32, s as f32, 0.0],
        pview: [bpx as f32, bpy as f32, bps as f32, 0.0],
        crop: [crop.x as f32, crop.y as f32, crop.w as f32, crop.h as f32],
        ..Default::default()
    });

    let to_px = |cx: f64, cy: f64| -> (f32, f32) {
        (frame[0] + ((cx - ox) / s) as f32 * fw, frame[1] + ((cy - oy) / s) as f32 * fh)
    };
    // screen pixels -> output pixels at the current zoom
    let scr_to_out = (fw as f64 / cw / s) as f32;

    // ---- masks (blur / pixelate) and highlight
    for e in p.effects.iter().filter(|e| e.kind.has_rect() && t >= e.start && t <= e.end) {
        let wgt = e.weight(t);
        if wgt <= 0.001 {
            continue;
        }
        let (x0, y0) = to_px(e.rect.x, e.rect.y);
        let (x1, y1) = to_px(e.rect.x + e.rect.w, e.rect.y + e.rect.h);
        let mr = [x0.min(x1), y0.min(y1), (x1 - x0).abs(), (y1 - y0).abs()];
        match e.kind {
            EffectKind::Blur | EffectKind::Pixelate => {
                let q = [mr[0].max(frame[0]), mr[1].max(frame[1]), 0.0, 0.0];
                let qx1 = (mr[0] + mr[2]).min(frame[0] + frame[2]);
                let qy1 = (mr[1] + mr[3]).min(frame[1] + frame[3]);
                if qx1 <= q[0] || qy1 <= q[1] {
                    continue;
                }
                layers.push(Layer {
                    kind: 7,
                    tex: Tex::Screen,
                    quad: [q[0], q[1], qx1 - q[0], qy1 - q[1]],
                    rect: frame,
                    prm: [radius, e.strength.clamp(0.0, 1.0), wgt, if e.kind == EffectKind::Pixelate { 1.0 } else { 0.0 }],
                    c1: mr,
                    view: [ox as f32, oy as f32, s as f32, 0.0],
                    crop: [crop.x as f32, crop.y as f32, crop.w as f32, crop.h as f32],
                    ..Default::default()
                });
            }
            EffectKind::Highlight => {
                layers.push(Layer {
                    kind: 8,
                    quad: frame,
                    rect: frame,
                    prm: [radius, (m * 0.012).max(4.0), (0.35 + 0.55 * e.strength.clamp(0.0, 1.0)) * wgt, m * 0.01],
                    c1: mr,
                    ..Default::default()
                });
            }
            EffectKind::RawCursor => {}
        }
    }

    // ---- click ripples (events in source time, animated in output time: see `inputfx`)
    let clock = Clock::new(&p.clips, t);
    let cfx = &p.clicks;
    let click_base = 14.0 * scr_to_out.max(0.4) * meta.screen.scale as f32 * cfx.size.clamp(0.3, 4.0);
    // a ring (mode 0), soft disc (1) or notched ring (2) centred on (x, y)
    let ring = |layers: &mut Vec<Layer>, x: f32, y: f32, r: f32, width: f32, a: f32, color: u32, mode: f32| {
        layers.push(Layer {
            kind: 4,
            quad: [x - r - 4.0, y - r - 4.0, (r + 4.0) * 2.0, (r + 4.0) * 2.0],
            rect: frame,
            prm: [r, width, a, mode],
            c1: rgb(color),
            vel: [0.0, 0.0, 0.0, radius],
            ..Default::default()
        });
    };
    let cs = inp.motion.cursor.sample(t);
    if p.cursor.click_effect && !p.cursor.hidden && cfx.visual.ripple() {
        let width = (2.6 * scr_to_out.max(0.5)).min(6.0) * cfx.size.clamp(0.5, 2.5).sqrt();
        for rp in fx::ripples(&inp.motion.clicks, &clock) {
            let (x, y) = to_px(rp.x, rp.y);
            let r = click_base * 2.1 * rp.radius;
            let (color, mode) = if rp.button == MouseButton::Right { (cfx.right_color, 2.0) } else { (cfx.left_color, 0.0) };
            ring(&mut layers, x, y, r, width, rp.alpha, color, mode);
            if rp.double {
                ring(&mut layers, x, y, r * 0.6, width, rp.alpha, color, mode);
            }
        }
    }
    // soft halo around the cursor while a button is held
    if p.cursor.click_effect && !p.cursor.hidden && cfx.hold_halo && inp.motion.cursor.has_data && cs.opacity > 0.01 {
        let held = [MouseButton::Right, MouseButton::Left, MouseButton::Middle]
            .into_iter()
            .find_map(|b| fx::held_since(&inp.motion.clicks, b, &clock).map(|s| (b, s)));
        if let Some((b, since)) = held {
            let ramp = clock.age(since).map(|a| (a / 0.08).min(1.0) as f32).unwrap_or(1.0);
            let (x, y) = to_px(cs.x, cs.y);
            let color = if b == MouseButton::Right { cfx.right_color } else { cfx.left_color };
            ring(&mut layers, x, y, click_base * 1.9, 0.0, 0.34 * ramp * cs.opacity as f32, color, 1.0);
        }
    }

    // ---- cursor
    if !p.cursor.hidden && inp.motion.cursor.has_data && cs.opacity > 0.01 {
        if let Some(id) = inp.cursors.shape_at(t) {
            if let Some((ci, img)) = inp.cursors.images.get(id) {
                let press = inp.motion.press(t) as f32;
                let scale = p.cursor.size * scr_to_out * (1.0 - 0.12 * press);
                let use_vec = p.cursor.vector_cursors && ci.kind.as_deref() == Some("arrow") && inp.cursors.vector_arrow.is_some();
                let (tex_img, key, qw, qh, hx, hy) = if use_vec {
                    // vector arrow drawn in the same 32-unit box, tip at (2,2)
                    let box_px = ci.width as f32 * scale;
                    let u = box_px / 32.0;
                    (inp.cursors.vector_arrow.clone().unwrap(), "vec:arrow".to_string(), box_px, box_px, 2.0 * u, 2.0 * u)
                } else {
                    (
                        img.clone(),
                        format!("cur:{id}"),
                        ci.width as f32 * scale,
                        ci.height as f32 * scale,
                        ci.hotspot_x as f32 * scale,
                        ci.hotspot_y as f32 * scale,
                    )
                };
                let (x, y) = to_px(cs.x, cs.y);
                let (vx, vy) = ((cs.vx / s) as f32 * fw, (cs.vy / s) as f32 * fh);
                let mb = p.cursor.motion_blur.clamp(0.0, 1.0);
                let shutter = inp.frame_dt as f32 * mb;
                let (bx, by) = (vx * shutter, vy * shutter);
                let blen = (bx * bx + by * by).sqrt();
                let samples = if blen > 2.0 { (blen / 1.5).ceil().clamp(2.0, 12.0) as u32 } else { 1 };
                let q = [x - hx, y - hy, qw, qh];
                let (ex, ey) = (bx.abs() * 0.5 + 1.0, by.abs() * 0.5 + 1.0);
                layers.push(Layer {
                    kind: 3,
                    tex: Tex::Image(key, tex_img),
                    samples,
                    quad: [q[0] - ex, q[1] - ey, q[2] + ex * 2.0, q[3] + ey * 2.0],
                    rect: frame,
                    prm: [0.0, 0.0, cs.opacity as f32, 0.0],
                    c2: q,
                    vel: [bx, by, 0.0, radius],
                    ..Default::default()
                });
            }
        }
    }

    // ---- camera (bubble, or full frame during "Camera only" layouts)
    let (cam_full, cam_hide) = (lw.camera, lw.screen);
    let show_cam = inp.has_camera_frame && (!p.camera.hidden || cam_full > 0.001 || side > 0.001) && cam_hide < 0.999;
    if show_cam {
        let e = cam_full as f32;
        let hide = if p.camera.hidden { 1.0 - e.max(side) } else { cam_hide as f32 };
        let scale = inp.motion.camera_scale(t, p.camera.zoom_scale) as f32;
        let size = p.camera.size * m * scale * (1.0 - 0.25 * hide);
        let margin = (pad * 0.55).max(m * 0.025);
        let (bx, by) = match p.camera.corner {
            Corner::TopLeft => (margin, margin),
            Corner::TopRight => (w - margin - size, margin),
            Corner::BottomLeft => (margin, h - margin - size),
            Corner::BottomRight => (w - margin - size, h - margin - size),
        };
        // smart framing: slide to the mirrored side while the cursor is under the bubble
        let flip = inp.motion.camera_flip(t) as f32;
        let bx = bx + ((w - size - bx) - bx) * flip;
        let r_b = (p.camera.roundness.clamp(0.0, 1.0) * size * 0.5).max(size * 0.08);
        let bubble = [bx, by, size, size];
        let q1 = lerp4(bubble, panel, side);
        let r1 = r_b + (radius - r_b) * side;
        // full layout = the screen frame rect
        let quad = lerp4(q1, frame, e);
        let r = r1 + (radius - r1) * e;
        // cover-crop camera to the quad's aspect
        let (camw, camh) = (inp.camera_size.0.max(1) as f32, inp.camera_size.1.max(1) as f32);
        let qa = quad[2] / quad[3].max(1.0);
        let ca = camw / camh;
        let crop = if ca > qa {
            let f = qa / ca;
            [(1.0 - f) / 2.0, 0.0, f, 1.0]
        } else {
            let f = ca / qa;
            [0.0, (1.0 - f) / 2.0, 1.0, f]
        };
        let opacity = 1.0 - hide;
        if p.camera.shadow > 0.01 && e < 0.99 {
            let soft = size * 0.08;
            layers.push(Layer {
                kind: 1,
                quad: [quad[0] - soft * 2.0, quad[1] - soft * 2.0 + soft * 0.4, quad[2] + soft * 4.0, quad[3] + soft * 4.0],
                rect: [quad[0], quad[1] + soft * 0.3, quad[2], quad[3]],
                prm: [r, soft, 0.5 * p.camera.shadow * opacity * (1.0 - e), 0.0],
                ..Default::default()
            });
        }
        layers.push(Layer {
            kind: 5,
            tex: Tex::Camera,
            quad,
            prm: [r, 0.0, opacity, 0.0],
            crop,
            vel: [0.0, 0.0, if p.camera.mirror { 1.0 } else { 0.0 }, 0.0],
            ..Default::default()
        });
    }

    // ---- scroll badge (ripple style) and mouse graphic (mouse style)
    if let Some(cache) = inp.keystrokes {
        let mouse_on = p.cursor.click_effect && cfx.visual.mouse();
        let pointer = to_px(cs.x, cs.y);
        let has_pointer = inp.motion.cursor.has_data && cs.opacity > 0.01;
        if p.scroll.enabled && !mouse_on && has_pointer {
            if let Some(s) = fx::scroll_at(&inp.motion.wheels, &clock) {
                let b0 = (m * 0.05 * p.scroll.size.clamp(0.3, 3.0)).round().max(12.0);
                if let Some((key, img)) = cache.scroll_badge(s.dir, s.ticks >= 3.0, b0 as u32) {
                    let (bx, by) = fx::beside_pointer(pointer.0, pointer.1, b0, b0, b0 * 0.35, [0.0, 0.0, w, h]);
                    let bs = b0 * (1.0 + 0.12 * s.pulse);
                    let q = [bx - (bs - b0) / 2.0, by - (bs - b0) / 2.0, bs, bs];
                    layers.push(Layer { kind: 6, tex: Tex::Image(key, img), quad: q, prm: [0.0, 0.0, s.alpha, 0.0], ..Default::default() });
                }
            }
        }
        if mouse_on {
            let clicks = &inp.motion.clicks;
            let gl = fx::button_glow(clicks, MouseButton::Left, &clock);
            let gr = fx::button_glow(clicks, MouseButton::Right, &clock);
            let gm = fx::button_glow(clicks, MouseButton::Middle, &clock);
            let (gw, wdir) = if p.scroll.enabled { fx::wheel_glow(&inp.motion.wheels, &clock) } else { (0.0, ScrollDir::Down) };
            let active = gl.max(gr).max(gm).max(gw);
            let size = (m * 0.07 * cfx.mouse_size.clamp(0.3, 3.0)).round().max(12.0);
            let (bw, bh) = (size * MOUSE_BODY[2], size * MOUSE_BODY[3]);
            let placed = match cfx.mouse_place {
                MousePlacement::NextToCursor => has_pointer.then(|| {
                    let (x, y) = fx::beside_pointer(pointer.0, pointer.1, bw, bh, size * 0.18, [0.0, 0.0, w, h]);
                    ((x, y), active * cs.opacity as f32)
                }),
                MousePlacement::Corner(c) => {
                    let margin = (pad * 0.55).max(m * 0.025);
                    Some((fx::in_corner(c, bw, bh, margin, w, h), if cfx.mouse_always { 1.0 } else { active }))
                }
            };
            if let Some(((vx, vy), vis)) = placed.filter(|(_, v)| *v > 0.005) {
                let quad = [vx - size * MOUSE_BODY[0], vy - size * MOUSE_BODY[1], size, size];
                let op = cfx.mouse_opacity.clamp(0.0, 1.0);
                let mut parts = vec![
                    (MousePart::Fill, 0, vis * op),
                    (MousePart::Left, cfx.mouse_left, gl * vis),
                    (MousePart::Right, cfx.mouse_right, gr * vis),
                    (MousePart::Wheel, cfx.mouse_wheel, gm.max(gw) * vis),
                    (MousePart::Lines, 0, vis * op.max(0.6)),
                ];
                if gw > 0.01 {
                    parts.push((MousePart::Arrow(wdir), cfx.mouse_wheel, gw * vis));
                }
                for (part, color, a) in parts {
                    if a <= 0.01 {
                        continue;
                    }
                    if let Some((key, img)) = cache.mouse(part, cfx.mouse_body, color, size as u32) {
                        layers.push(Layer { kind: 6, tex: Tex::Image(key, img), quad, prm: [0.0, 0.0, a, 0.0], ..Default::default() });
                    }
                }
            }
        }
    }

    // ---- keyboard shortcuts (keycaps)
    if p.keystrokes.enabled {
        if let Some(cache) = inp.keystrokes {
            let shows = fx::shortcut_shows(inp.keys, &p.clips);
            if let Some((sh, a)) = fx::shortcut_at(&shows, clock.now) {
                let px = (m * 0.03 * p.keystrokes.size).round().max(10.0);
                if let Some((key, img)) = cache.keycaps(&sh.label, sh.count, px, p.keystrokes.theme) {
                    let (iw, ih) = (img.width as f32, img.height as f32);
                    let margin = (pad * 0.5).max(m * 0.03);
                    let (ax, top) = p.keystrokes.position.anchor();
                    let x = (margin + (w - 2.0 * margin - iw).max(0.0) * ax).round();
                    let slide = (1.0 - a) * 8.0;
                    let y = if top { margin - slide } else { h - ih - margin + slide };
                    layers.push(Layer { kind: 6, tex: Tex::Image(key, img), quad: [x, y, iw, ih], prm: [0.0, 0.0, a, 0.0], ..Default::default() });
                }
            }
        }
    }

    // ---- text overlays (titles, captions), on top of everything
    if let Some(cache) = inp.texts {
        for it in p.texts.iter().filter(|x| t >= x.start && t <= x.end && (inp.burn_captions || !x.caption)) {
            let a = it.opacity(t);
            if a <= 0.001 {
                continue;
            }
            if let Some((quad, key, img)) = cache.place(it, width, height) {
                layers.push(Layer { kind: 6, tex: Tex::Image(key, img), quad, prm: [0.0, 0.0, a, 0.0], ..Default::default() });
            }
        }
    }

    Scene { width, height, layers }
}

