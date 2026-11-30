//! The notch's immediate-mode painter: activities draw through a [`View`] and register
//! interactive regions while painting; the core routes mouse/keyboard input back to the
//! activity that owns the region (see [`crate::island`]).
//!
//! Coordinates are "notch units": DIPs multiplied by the size preset ([`ui`]).

use std::mem::ManuallyDrop;
use std::rc::Rc;

use kinora_shell_core::gfx::{self, Align, Canvas, Color, TextStyle};
use kinora_shell_core::{i18n, settings};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D_RECT_F, D2D_SIZE_F};
use windows::Win32::Graphics::Direct2D::*;
use windows_numerics::{Matrix3x2, Vector2};

/// DIP / notch-unit rectangle.
pub type Rect = D2D_RECT_F;

/// Rectangle from edges.
pub fn rc(l: f32, t: f32, r: f32, b: f32) -> Rect {
    Rect { left: l, top: t, right: r, bottom: b }
}

/// Point inside a rectangle?
pub fn in_rect(r: &Rect, x: f32, y: f32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Size preset multiplier (`notch.size`: compact / balanced / large).
pub fn ui() -> f32 {
    match settings::get_int("notch.size", 1) {
        0 => 0.88,
        2 => 1.15,
        _ => 1.0,
    }
}

/// `notch.style` 0: attached to the top edge; 1: floating pill.
pub fn attached() -> bool {
    settings::get_int("notch.style", 0) == 0
}

/// Height of the compact pill.
pub fn compact_h() -> f32 {
    if attached() {
        30.0
    } else {
        32.0
    }
}

/// Urgency levels: > 0 preempts the user's chosen activity while it lasts.
pub const URG_OSD: i32 = 40;
/// A toast.
pub const URG_TOAST: i32 = 60;
/// Shown over full-screen apps / while the shell is hidden.
pub const URG_IMPORTANT: i32 = 100;

/// Every activity, in cycle order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Act {
    /// Idle clock.
    Home,
    /// Now playing.
    Media,
    /// Quran recitation (live ayah).
    Quran,
    /// Kinora recording status.
    Rec,
    /// Recording setup panel (mode, target, devices, Start).
    Record,
    /// Timer / stopwatch / Pomodoro.
    Timer,
    /// Tasks & reminders.
    Tasks,
    /// File shelf.
    Shelf,
    /// CPU / RAM pill.
    Sys,
    /// Volume OSD.
    Volume,
    /// Toasts.
    Toast,
    /// Prayer alert, tasbeeh, adhkar, ayah of the day (see [`crate::faith`]).
    Faith,
    /// Quick note box (see [`crate::note`]).
    Note,
    /// Alarms: list, editor, ringing (see [`crate::alarm`]).
    Alarm,
    /// "Now listening": a video's audio playing in Kinora (see [`crate::listen`]).
    Listen,
    /// "Kinora can help" suggestion cards (see [`crate::hints`]).
    Hint,
    /// The assistant card: talk / type, steps, confirm, answer (see [`crate::assistant`]).
    Assistant,
    /// Downloads: progress ring, list, "Downloaded" notice (see [`crate::downloads`]).
    Downloads,
}

/// All activities, cycle order.
pub const ALL: [Act; 18] = [
    Act::Home,
    Act::Media,
    Act::Quran,
    Act::Listen,
    Act::Downloads,
    Act::Rec,
    Act::Record,
    Act::Timer,
    Act::Alarm,
    Act::Tasks,
    Act::Shelf,
    Act::Sys,
    Act::Volume,
    Act::Toast,
    Act::Hint,
    Act::Assistant,
    Act::Faith,
    Act::Note,
];

/// Kind of an interactive region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Click.
    Button,
    /// Drag horizontally (value 0..1).
    Slider,
    /// Drag out (file shelf).
    Drag,
    /// Text field (click focuses).
    Text,
}

/// A region registered while painting.
#[derive(Clone, Copy, Debug)]
pub struct Reg {
    /// Activity-defined id (core arrows use -1 / -2 with no owner).
    pub id: i32,
    /// Area.
    pub r: Rect,
    /// Kind.
    pub kind: Hit,
    /// Owner (None = core).
    pub owner: Option<Act>,
}

/// A notch toast request.
#[derive(Clone)]
pub struct ToastReq {
    /// Icon-font glyph (empty = default).
    pub glyph: String,
    /// Title.
    pub title: String,
    /// Second line.
    pub text: String,
    /// Duration.
    pub ms: u32,
    /// Shown over full-screen apps and through Do Not Disturb.
    pub important: bool,
    /// Click action (runs deferred, outside the notch state).
    pub click: Option<Rc<dyn Fn()>>,
}

impl ToastReq {
    /// A toast without click action.
    pub fn new(glyph: &str, title: impl Into<String>, text: impl Into<String>, ms: u32, important: bool) -> ToastReq {
        ToastReq { glyph: glyph.to_owned(), title: title.into(), text: text.into(), ms, important, click: None }
    }
}

/// Code run on the whole notch (see [`Ctl::run`]).
pub type RunFn = Box<dyn FnOnce(&mut crate::island::Notch, &mut Ctl)>;

/// Requests from activities to the notch core, applied after the activity call returns.
pub enum Cmd {
    /// Re-evaluate selection and shape.
    Update,
    /// Repaint.
    Redraw,
    /// Force-expand this activity for ms.
    Peek(Act, u32),
    /// Make it the user's chosen activity.
    Select(Act),
    /// Keep expanded (or not).
    Stick(bool),
    /// Keyboard focus to a text field.
    FocusText(Act, i32),
    /// Drop keyboard focus.
    BlurText,
    /// Show a toast.
    Toast(ToastReq),
    /// Start dragging these files out of the shelf (runs outside the notch state).
    DragOut(Vec<String>),
    /// Run code on the whole notch (reach another activity).
    Run(RunFn),
}

/// What an activity sees of the core and how it asks for things.
pub struct Ctl {
    pub(crate) cmds: Vec<Cmd>,
    /// Displayed activity (None when hidden).
    pub shown: Option<Act>,
    /// Target state is expanded.
    pub expanded: bool,
    /// Focused text field.
    pub text: Option<(Act, i32)>,
    /// Notch window.
    pub hwnd: HWND,
}

impl Ctl {
    /// Re-evaluate selection and shape.
    pub fn update(&mut self) {
        self.cmds.push(Cmd::Update);
    }
    /// Repaint.
    pub fn redraw(&mut self) {
        self.cmds.push(Cmd::Redraw);
    }
    /// Force-expand `a` for `ms`.
    pub fn peek(&mut self, a: Act, ms: u32) {
        self.cmds.push(Cmd::Peek(a, ms));
    }
    /// Make `a` the chosen activity.
    pub fn select(&mut self, a: Act) {
        self.cmds.push(Cmd::Select(a));
    }
    /// Keep expanded.
    pub fn stick(&mut self, e: bool) {
        self.cmds.push(Cmd::Stick(e));
    }
    /// Focus a text field.
    pub fn focus_text(&mut self, a: Act, id: i32) {
        self.cmds.push(Cmd::FocusText(a, id));
    }
    /// Drop keyboard focus.
    pub fn blur_text(&mut self) {
        self.cmds.push(Cmd::BlurText);
    }
    /// Show a toast (respects Do Not Disturb unless important).
    pub fn toast(&mut self, t: ToastReq) {
        self.cmds.push(Cmd::Toast(t));
    }
    /// Drag files out.
    pub fn drag_out(&mut self, paths: Vec<String>) {
        self.cmds.push(Cmd::DragOut(paths));
    }
    /// Run `f` on the whole notch after this call (to reach another activity).
    pub fn run(&mut self, f: impl FnOnce(&mut crate::island::Notch, &mut Ctl) + 'static) {
        self.cmds.push(Cmd::Run(Box::new(f)));
    }
    /// Is `a` displayed?
    pub fn is_showing(&self, a: Act) -> bool {
        self.shown == Some(a)
    }
    /// Does `a` own the focused text field `id`?
    pub fn text_focused(&self, a: Act, id: i32) -> bool {
        self.text == Some((a, id))
    }
}

/// A live activity shown in the notch.
#[allow(unused_variables)]
pub trait Activity {
    /// Has something to show now.
    fn active(&self) -> bool;
    /// > 0 while it must be shown over the user's choice.
    fn urgency(&self) -> i32 {
        0
    }
    /// Part of the wheel / arrow cycle when active.
    fn cyclable(&self) -> bool {
        true
    }
    /// Compact width (units).
    fn compact_width(&self) -> f32;
    /// Paint the compact pill content inside `r`.
    fn paint_compact(&mut self, v: &mut View, r: Rect, a: f32);
    /// Expanded size (units).
    fn expanded_size(&self) -> (f32, f32);
    /// Paint the expanded content inside `r`.
    fn paint_expanded(&mut self, v: &mut View, r: Rect, a: f32);
    /// A button region was clicked.
    fn on_action(&mut self, c: &mut Ctl, id: i32) {}
    /// Right click on a region.
    fn on_right_click(&mut self, c: &mut Ctl, id: i32) {}
    /// A button region held for half a second; true = handled (otherwise it is a click).
    fn on_long_press(&mut self, c: &mut Ctl, id: i32) -> bool {
        false
    }
    /// Slider moved (`done` on release).
    fn on_slider(&mut self, c: &mut Ctl, id: i32, frac: f32, done: bool) {}
    /// Wheel over a region (`id` 0 = anywhere); true if handled.
    fn on_wheel(&mut self, c: &mut Ctl, id: i32, delta: f32) -> bool {
        false
    }
    /// A drag region was dragged.
    fn on_drag_out(&mut self, c: &mut Ctl, id: i32) {}
    /// Click on the compact pill; false → the notch toggles expansion.
    fn on_compact_click(&mut self, c: &mut Ctl) -> bool {
        false
    }
    /// A click (press + release) on a text region at view position `x`, `y` — every click,
    /// so the field can count double / triple clicks itself.
    fn on_text_click(&mut self, c: &mut Ctl, id: i32, x: f32, y: f32) {}
    /// Typed character (focused field).
    fn on_char(&mut self, c: &mut Ctl, ch: char) {}
    /// Key (focused field).
    fn on_key(&mut self, c: &mut Ctl, vk: u32, ctrl: bool) {}
    /// Field lost focus.
    fn on_focus_lost(&mut self, c: &mut Ctl) {}
    /// Esc in a focused field; true = handled (otherwise the field just loses focus).
    fn on_escape(&mut self, c: &mut Ctl) -> bool {
        false
    }
    /// Became / stopped being the displayed activity.
    fn on_show(&mut self, c: &mut Ctl, shown: bool, expanded: bool) {}
}

// ---- painter -------------------------------------------------------------------------------------

/// Pointer / press state the painter needs for hover and pressed looks.
#[derive(Clone, Copy, Default)]
pub struct InputState {
    /// Pointer over the notch.
    pub hover: bool,
    /// Pointer position (units).
    pub mx: f32,
    /// Pointer position (units).
    pub my: f32,
    /// Left button held.
    pub pressing: bool,
    /// Pressed region id.
    pub press_id: i32,
    /// Pressed region owner.
    pub press_owner: Option<Act>,
    /// Focused text field.
    pub text: Option<(Act, i32)>,
}

/// Painter handed to activities.
pub struct View<'a, 'c> {
    /// The canvas (bitmaps, raw render target).
    pub c: &'a mut Canvas<'c>,
    regs: &'a mut Vec<Reg>,
    pub(crate) owner: Option<Act>,
    pub(crate) no_regs: bool,
    input: InputState,
    rtl: bool,
}

/// Width of a changing number / time (every digit measured as `0`), so a ticking value never
/// resizes what it sits in.
pub fn num_width(s: &str, size: f32, bold: bool) -> f32 {
    text_width(&crate::logic::digits_to_zero(s), size, bold)
}

/// Text width in units.
pub fn text_width(s: &str, size: f32, bold: bool) -> f32 {
    if s.is_empty() {
        return 0.0;
    }
    let mut st = TextStyle::new(size);
    if bold {
        st = st.bold();
    }
    st.ellipsis = false;
    gfx::measure(s, 10000.0, &st).0
}

impl<'a, 'c> View<'a, 'c> {
    pub(crate) fn new(c: &'a mut Canvas<'c>, regs: &'a mut Vec<Reg>, input: InputState) -> Self {
        View { c, regs, owner: None, no_regs: false, input, rtl: i18n::rtl() }
    }

    /// Primary text colour.
    pub fn fg(&self, a: f32) -> Color {
        gfx::rgba(0xFFFFFF, 0.96 * a)
    }
    /// Secondary text.
    pub fn dim(&self, a: f32) -> Color {
        gfx::rgba(0xFFFFFF, 0.62 * a)
    }
    /// Tertiary text.
    pub fn faint(&self, a: f32) -> Color {
        gfx::rgba(0xFFFFFF, 0.36 * a)
    }
    /// Accent colour.
    pub fn accent(&self, a: f32) -> Color {
        gfx::theme().accent.fade(a)
    }
    /// Text on accent.
    pub fn accent_text(&self, a: f32) -> Color {
        gfx::theme().accent_text.fade(a)
    }
    /// Subtle button / track fill.
    pub fn fill(&self, a: f32) -> Color {
        gfx::rgba(0xFFFFFF, (0.12 * a).min(1.0))
    }
    /// Right-to-left UI?
    pub fn rtl(&self) -> bool {
        self.rtl
    }
    /// Mirror `r` inside `bx` in RTL.
    pub fn mir(&self, r: Rect, bx: Rect) -> Rect {
        if !self.rtl {
            return r;
        }
        rc(bx.left + (bx.right - r.right), r.top, bx.left + (bx.right - r.left), r.bottom)
    }

    /// Register an interactive region for the activity being painted.
    pub fn region(&mut self, id: i32, r: Rect, kind: Hit) {
        if !self.no_regs {
            self.regs.push(Reg { id, r, kind, owner: self.owner });
        }
    }
    /// Pointer over `r`?
    pub fn hover(&self, r: Rect) -> bool {
        self.input.hover && !self.no_regs && in_rect(&r, self.input.mx, self.input.my)
    }
    /// Region `id` of the painting activity pressed?
    pub fn pressed(&self, id: i32) -> bool {
        self.input.pressing && self.input.press_id == id && self.input.press_owner == self.owner
    }
    /// Is text field `id` of the painting activity focused?
    pub fn focused(&self, id: i32) -> bool {
        !self.no_regs && self.owner.is_some() && self.input.text == self.owner.map(|o| (o, id))
    }

    // ---- primitives ----
    /// Filled (rounded) rectangle.
    pub fn fill_round(&mut self, r: Rect, radius: f32, c: Color) {
        self.c.fill_round(r, radius, c);
    }
    /// Stroked (rounded) rectangle.
    pub fn stroke_round(&mut self, r: Rect, radius: f32, c: Color, w: f32) {
        self.c.stroke_round(r, radius, c, w);
    }
    /// Filled circle.
    pub fn dot(&mut self, x: f32, y: f32, radius: f32, c: Color) {
        self.c.fill_ellipse(rc(x - radius, y - radius, x + radius, y + radius), c);
    }
    /// Text, vertically centred.
    pub fn label(&mut self, s: &str, r: Rect, c: Color, size: f32) {
        self.label_ex(s, r, c, size, false, Align::Leading, false);
    }
    /// Bold text.
    pub fn label_b(&mut self, s: &str, r: Rect, c: Color, size: f32) {
        self.label_ex(s, r, c, size, true, Align::Leading, false);
    }
    /// Text with every option.
    #[allow(clippy::too_many_arguments)]
    pub fn label_ex(&mut self, s: &str, r: Rect, c: Color, size: f32, bold: bool, al: Align, wrap: bool) {
        let mut st = TextStyle::new(size);
        if bold {
            st = st.bold();
        }
        st.align = al;
        st.wrap = wrap;
        st.vcenter = true;
        self.c.text(s, r, c, &st);
    }
    /// Icon-font glyph centred in `r`.
    pub fn icon(&mut self, g: &str, r: Rect, c: Color, size: f32) {
        self.c.glyph(g, r, c, size);
    }

    // ---- widgets ----
    /// Round icon button.
    pub fn button(&mut self, id: i32, r: Rect, g: &str, gsize: f32, a: f32, filled: bool) {
        self.region(id, r, Hit::Button);
        let rad = (r.right - r.left).min(r.bottom - r.top) / 2.0;
        let (h, p) = (self.hover(r), self.pressed(id));
        if filled || h || p {
            let k = if p { 2.2 } else if h { 1.6 } else { 1.0 };
            let col = self.fill(a * k);
            self.fill_round(r, rad, col);
        }
        let fg = self.fg(a);
        self.icon(g, r, fg, gsize);
    }
    /// Pill button with optional glyph and text.
    pub fn chip(&mut self, id: i32, r: Rect, g: Option<&str>, t: &str, a: f32, accent: bool) {
        self.region(id, r, Hit::Button);
        let (h, p) = (self.hover(r), self.pressed(id));
        let rad = (r.bottom - r.top) / 2.0;
        let bg = if accent {
            self.accent(a * if p { 0.75 } else if h { 0.9 } else { 1.0 })
        } else {
            self.fill(a * if p { 2.2 } else if h { 1.6 } else { 1.0 })
        };
        self.fill_round(r, rad, bg);
        let tc = if accent { self.accent_text(a) } else { self.fg(a) };
        let gw = if g.is_some() { 22.0 } else { 0.0 };
        let tw = text_width(t, 12.0, false) + 2.0;
        let mut x0 = (r.left + r.right) / 2.0 - (gw + tw) / 2.0;
        if x0 < r.left + 6.0 {
            x0 = r.left + 6.0;
        }
        if let Some(g) = g {
            let gr = self.mir(rc(x0, r.top, x0 + 18.0, r.bottom), r);
            self.icon(g, gr, tc, 12.0);
        }
        if !t.is_empty() {
            let tr_ = self.mir(rc(x0 + gw, r.top, (r.right - 6.0).min(x0 + gw + tw), r.bottom), r);
            self.label(t, tr_, tc, 12.0);
        }
    }
    /// Horizontal slider (value 0..1).
    pub fn slider(&mut self, id: i32, r: Rect, value: f32, a: f32, fill: Color) {
        self.region(id, r, Hit::Slider);
        let v = value.clamp(0.0, 1.0);
        let cy = (r.top + r.bottom) / 2.0;
        let active = self.hover(r) || self.pressed(id);
        let th = if active { 8.0 } else { 6.0 };
        let track = rc(r.left, cy - th / 2.0, r.right, cy + th / 2.0);
        let tc = self.fill(a * 1.4);
        self.fill_round(track, th / 2.0, tc);
        let w = (r.right - r.left) * v;
        let f = if self.rtl { rc(r.right - w, track.top, r.right, track.bottom) } else { rc(r.left, track.top, r.left + w, track.bottom) };
        if w > 0.5 {
            self.fill_round(f, th / 2.0, fill.fade(a));
        }
        if active {
            let kx = if self.rtl { r.right - w } else { r.left + w };
            self.dot(kx, cy, 7.0, gfx::rgba(0xFFFFFF, a));
        }
    }
    /// Thin progress bar (not interactive).
    pub fn progress(&mut self, r: Rect, frac: f32, a: f32, c: Color) {
        let rad = (r.bottom - r.top) / 2.0;
        let tc = self.fill(a * 1.4);
        self.fill_round(r, rad, tc);
        let w = (r.right - r.left) * frac.clamp(0.0, 1.0);
        if w > 0.5 {
            let f = self.mir(rc(r.left, r.top, r.left + w, r.bottom), r);
            self.fill_round(f, rad, c);
        }
    }
    /// Single-line text field (the caret shows when focused).
    pub fn field(&mut self, id: i32, r: Rect, t: &str, placeholder: &str, a: f32) {
        self.region(id, r, Hit::Text);
        let focused = self.focused(id);
        let rad = (r.bottom - r.top) / 2.0;
        let bg = self.fill(a * if focused { 1.6 } else if self.hover(r) { 1.3 } else { 1.0 });
        self.fill_round(r, rad, bg);
        if focused {
            let ac = self.accent(a);
            self.stroke_round(r, rad, ac, 1.5);
        }
        let inner = rc(r.left + 12.0, r.top, r.right - 12.0, r.bottom);
        let tw = text_width(t, 12.0, false);
        if t.is_empty() {
            let c = self.faint(a);
            self.label(placeholder, inner, c, 12.0);
        } else {
            let overflow = tw > (inner.right - inner.left) - 4.0;
            let c = self.fg(a);
            self.label_ex(t, inner, c, 12.0, false, if overflow { Align::Trailing } else { Align::Leading }, false);
        }
        if focused {
            let w = tw.min((inner.right - inner.left) - 2.0);
            let x = if self.rtl { inner.right - w - 1.0 } else { inner.left + w + 1.0 };
            let ac = self.accent(a);
            self.fill_round(rc(x, r.top + 7.0, x + 1.5, r.bottom - 7.0), 0.0, ac);
        }
    }
    /// Bitmap filling `r` (cropped to cover), rounded corners.
    pub fn image(&mut self, b: &ID2D1Bitmap, r: Rect, radius: f32, a: f32) {
        let bs: D2D_SIZE_F = unsafe { b.GetSize() };
        if bs.width <= 0.0 || bs.height <= 0.0 {
            return;
        }
        let (rw, rh) = (r.right - r.left, r.bottom - r.top);
        let sc = (rw / bs.width).max(rh / bs.height);
        let (sw, sh) = (rw / sc, rh / sc);
        let src = rc((bs.width - sw) / 2.0, (bs.height - sh) / 2.0, (bs.width + sw) / 2.0, (bs.height + sh) / 2.0);
        let rt = self.c.rt().clone();
        let geo: Option<ID2D1Geometry> = if radius > 0.5 {
            gfx::d2d()
                .ok()
                .and_then(|f| unsafe { f.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }) }.ok())
                .map(|g| g.into())
        } else {
            None
        };
        let mask = geo.as_ref().and_then(|g| Mask::push(&rt, g));
        unsafe { rt.DrawBitmap(b, Some(&r), a, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&src)) };
        if let Some(m) = mask {
            m.pop(&rt);
        }
    }
}

// ---- geometry ------------------------------------------------------------------------------------

/// A geometric clip pushed as a Direct2D layer; [`Mask::pop`] it before the end of drawing.
pub struct Mask {
    params: D2D1_LAYER_PARAMETERS,
    _layer: ID2D1Layer,
}

impl Mask {
    /// Push a layer clipped to `geo`.
    pub fn push(rt: &ID2D1RenderTarget, geo: &ID2D1Geometry) -> Option<Mask> {
        let layer = unsafe { rt.CreateLayer(None) }.ok()?;
        let params = D2D1_LAYER_PARAMETERS {
            contentBounds: rc(-1.0e6, -1.0e6, 1.0e6, 1.0e6),
            geometricMask: ManuallyDrop::new(Some(geo.clone())),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS_NONE,
        };
        unsafe { rt.PushLayer(&params, &layer) };
        // Layer and mask stay referenced here until PopLayer.
        Some(Mask { params, _layer: layer })
    }
    /// Pop the layer.
    pub fn pop(self, rt: &ID2D1RenderTarget) {
        unsafe { rt.PopLayer() };
        let D2D1_LAYER_PARAMETERS { geometricMask, opacityBrush, .. } = self.params;
        drop(ManuallyDrop::into_inner(geometricMask));
        drop(ManuallyDrop::into_inner(opacityBrush));
    }
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn arc(sink: &ID2D1GeometrySink, x: f32, y: f32, r: f32, cw: bool) {
    let seg = D2D1_ARC_SEGMENT {
        point: v2(x, y),
        size: D2D_SIZE_F { width: r, height: r },
        rotationAngle: 0.0,
        sweepDirection: if cw { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE },
        arcSize: D2D1_ARC_SIZE_SMALL,
    };
    unsafe { sink.AddArc(&seg) };
}

/// The island outline: attached (flares into the top edge, rounded bottom) or a rounded pill.
pub fn shape_geometry(s: Rect, r: f32, attached: bool) -> Option<ID2D1Geometry> {
    let path = unsafe { gfx::d2d().ok()?.CreatePathGeometry() }.ok()?;
    let sink = unsafe { path.Open() }.ok()?;
    let (w, h) = (s.right - s.left, s.bottom - s.top);
    let r = r.clamp(0.0, w.min(h) / 2.0);
    unsafe {
        if attached {
            let f = 10.0f32.min(h * 0.4).min(w * 0.2);
            let rr = r.min((h - f).max(0.0));
            sink.BeginFigure(v2(s.left - f, s.top), D2D1_FIGURE_BEGIN_FILLED);
            if f > 0.2 {
                arc(&sink, s.left, s.top + f, f, true);
            }
            sink.AddLine(v2(s.left, s.bottom - rr));
            if rr > 0.2 {
                arc(&sink, s.left + rr, s.bottom, rr, false);
            }
            sink.AddLine(v2(s.right - rr, s.bottom));
            if rr > 0.2 {
                arc(&sink, s.right, s.bottom - rr, rr, false);
            }
            sink.AddLine(v2(s.right, s.top + f));
            if f > 0.2 {
                arc(&sink, s.right + f, s.top, f, true);
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        } else {
            sink.BeginFigure(v2(s.left + r, s.top), D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(v2(s.right - r, s.top));
            if r > 0.2 {
                arc(&sink, s.right, s.top + r, r, true);
            }
            sink.AddLine(v2(s.right, s.bottom - r));
            if r > 0.2 {
                arc(&sink, s.right - r, s.bottom, r, true);
            }
            sink.AddLine(v2(s.left + r, s.bottom));
            if r > 0.2 {
                arc(&sink, s.left, s.bottom - r, r, true);
            }
            sink.AddLine(v2(s.left, s.top + r));
            if r > 0.2 {
                arc(&sink, s.left + r, s.top, r, true);
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        }
        sink.Close().ok()?;
    }
    Some(path.into())
}

/// A dashed rounded outline (shelf drop zone).
pub fn dashed_round(v: &mut View, r: Rect, radius: f32, c: Color, w: f32) {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: D2D1_CAP_STYLE_ROUND,
        endCap: D2D1_CAP_STYLE_ROUND,
        dashCap: D2D1_CAP_STYLE_ROUND,
        lineJoin: D2D1_LINE_JOIN_ROUND,
        miterLimit: 10.0,
        dashStyle: D2D1_DASH_STYLE_DASH,
        dashOffset: 0.0,
    };
    let style = gfx::d2d().ok().and_then(|f| unsafe { f.CreateStrokeStyle(&props, None) }.ok());
    let rt = v.c.rt().clone();
    let Some(b) = v.c.brush(c) else { return };
    let rr = D2D1_ROUNDED_RECT { rect: gfx::inset(r, w / 2.0), radiusX: radius, radiusY: radius };
    unsafe { rt.DrawRoundedRectangle(&rr, &b, w, style.as_ref()) };
}
