//! Layered per-pixel-alpha popup window drawn with Direct2D — the notch and the overlays.
//!
//! A [`Surface<H>`] is a borderless tool window (optionally top-most) that never shows in
//! Alt+Tab / the taskbar and **never activates on click**. It is either click-through (HUDs)
//! or interactive (the notch: mouse, wheel, hover/leave, hit-test). When it needs typed text
//! (notch quick-add task) call [`SurfaceCtx::focus`]: it becomes activatable, takes the
//! foreground and receives [`SurfaceHandler::key_down`] / [`SurfaceHandler::char_input`]
//! until it loses focus ([`SurfaceHandler::focus_changed`]), then drops back to
//! non-activating. Content is painted by your [`SurfaceHandler`] into a 32-bit DIB through an
//! `ID2D1DCRenderTarget` and pushed with `UpdateLayeredWindow` — no swap chain, nothing that
//! could touch a game.
//!
//! ## Ownership model
//!
//! `Surface<H>` is a cheap clonable handle (`Rc`) that **owns your handler state `H`**.
//! * Inside callbacks you get `&mut self` (the state) plus `&SurfaceCtx` (bounds, show,
//!   invalidate…).
//! * From outside (timers, hotkeys, other events) use [`Surface::update`] to mutate the state
//!   and schedule a repaint, or [`Surface::state`] to read it.
//! * Window operations (`set_bounds`, `show`, `set_opacity`, `invalidate`, `focus`…) are on
//!   [`SurfaceCtx`], reachable from the handle through `Deref`.
//! * Don't store a strong `Surface` inside its own handler (that is a cycle); use
//!   [`Surface::downgrade`] or the `SurfaceCtx` passed to callbacks.
//! * Dropping the last handle (or [`SurfaceCtx::destroy`]) destroys the window.
//! * Re-entrancy is safe: if a callback triggers a message to the same surface while its state
//!   is borrowed, that nested callback is skipped (default handling) instead of panicking.
//!
//! Repaints are coalesced: [`SurfaceCtx::invalidate`] marks the surface dirty and renders it
//! once on the next frame of the [`runtime::animate`] clock.
//! Bitmaps (app icons, album art) are cached per surface by key; see [`Canvas::icon_for_path`],
//! [`Canvas::bitmap_from_file`], [`Canvas::bitmap_from_bytes`].
//!
//! ```ignore
//! struct Pill { hover: bool, title: String }
//! impl SurfaceHandler for Pill {
//!     fn paint(&mut self, c: &mut Canvas) {
//!         let t = gfx::theme();
//!         let r = gfx::xywh(0.0, 0.0, c.width(), c.height());
//!         c.fill_round(r, c.height() / 2.0, gfx::rgba(0x000000, if self.hover { 0.95 } else { 0.85 }));
//!         c.text(&self.title, gfx::inset(r, 12.0), t.accent, &TextStyle::new(13.0).bold().align(Align::Center));
//!     }
//!     fn mouse_move(&mut self, cx: &SurfaceCtx, _x: f32, _y: f32) { if !self.hover { self.hover = true; cx.invalidate() } }
//!     fn mouse_leave(&mut self, cx: &SurfaceCtx) { self.hover = false; cx.invalidate() }
//! }
//! let pill = Surface::create("Kinora Notch", false, true, Pill { hover: false, title: "12:30".into() })?;
//! pill.set_bounds(RECT { left: 860, top: 0, right: 1060, bottom: 36 });
//! pill.show(true);
//! pill.update(|p| p.title = "Now playing".into()); // later, from a timer/event
//! ```

use std::cell::{Cell, Ref, RefCell, RefMut};
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::{Rc, Weak};

use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::{COLORREF, D2DERR_RECREATE_TARGET, GENERIC_READ, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL;
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_EXCLUDED_FROM_PEEK, DWMWA_TRANSITIONS_FORCEDISABLED};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Matrix3x2;

use super::{d2d, icon_font, text_format, wic, Align, Color, TextStyle};
use crate::{runtime, util};

/// Window class of every surface (the window tracker ignores it).
pub const CLASS: &str = "Kinora.Surface";

/// `WM_MOUSELEAVE` (lives in `Win32_UI_Controls`, not worth the feature).
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Mouse button for [`SurfaceHandler::mouse_down`] / [`SurfaceHandler::mouse_up`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    /// Left.
    Left,
    /// Right.
    Right,
    /// Middle.
    Middle,
}

/// Your surface's state + drawing + input. All callbacks run on the shell thread; mouse
/// coordinates are DIPs relative to the surface.
#[allow(unused_variables)]
pub trait SurfaceHandler: 'static {
    /// Draw everything. The surface is cleared to transparent before.
    fn paint(&mut self, canvas: &mut Canvas<'_>);
    /// Return false to let the mouse fall through at this point (interactive surfaces).
    fn hit(&mut self, cx: &SurfaceCtx, x: f32, y: f32) -> bool {
        true
    }
    /// Mouse moved over the surface.
    fn mouse_move(&mut self, cx: &SurfaceCtx, x: f32, y: f32) {}
    /// Mouse left the surface.
    fn mouse_leave(&mut self, cx: &SurfaceCtx) {}
    /// Button pressed (left press captures the mouse until release).
    fn mouse_down(&mut self, cx: &SurfaceCtx, x: f32, y: f32, button: MouseButton) {}
    /// Button released.
    fn mouse_up(&mut self, cx: &SurfaceCtx, x: f32, y: f32, button: MouseButton) {}
    /// Left double-click.
    fn double_click(&mut self, cx: &SurfaceCtx, x: f32, y: f32) {}
    /// Wheel; `delta` in notches (+1 = away from the user).
    fn wheel(&mut self, cx: &SurfaceCtx, x: f32, y: f32, delta: f32) {}
    /// Key pressed while focused ([`SurfaceCtx::focus`]); return true if handled.
    fn key_down(&mut self, cx: &SurfaceCtx, vk: u32) -> bool {
        false
    }
    /// Typed character while focused (already combined from surrogate pairs; control chars
    /// such as backspace `'\u{8}'` and enter `'\r'` included).
    fn char_input(&mut self, cx: &SurfaceCtx, ch: char) {}
    /// Keyboard focus gained / lost. After losing it the surface is non-activating again.
    fn focus_changed(&mut self, cx: &SurfaceCtx, focused: bool) {}
    /// The monitor DPI changed (called before the next paint).
    fn dpi_changed(&mut self, cx: &SurfaceCtx) {}
    /// Any other window message; return `Some(result)` to handle it (runs before the
    /// built-in handling).
    fn message(&mut self, cx: &SurfaceCtx, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        None
    }
}

trait Erased {
    fn ctx(&self) -> &SurfaceCtx;
    fn render(&self) -> bool;
    fn dispatch(&self, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT;
}

thread_local! {
    static SURFACES: RefCell<HashMap<isize, Weak<dyn Erased>>> = RefCell::new(HashMap::new());
    static CLASS_OK: Cell<bool> = const { Cell::new(false) };
}

#[derive(Default)]
struct GfxState {
    mem_dc: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    w: i32,
    h: i32,
    rt: Option<ID2D1DCRenderTarget>,
    brush: Option<ID2D1SolidColorBrush>,
    bitmaps: HashMap<String, Option<ID2D1Bitmap>>, // None = remembered failure
}

impl GfxState {
    fn release(&mut self) {
        // D2D objects bound to the DC go first.
        self.bitmaps.clear();
        self.brush = None;
        self.rt = None;
        // Take the GDI handles out before freeing them, so they can never be freed twice.
        // (Assigning `*self = default()` here would run Drop on the old value — i.e. free the
        // same handles again — which crashed in gdi32full when overlays were destroyed.)
        let dc = std::mem::take(&mut self.mem_dc);
        let dib = std::mem::take(&mut self.dib);
        let old = std::mem::take(&mut self.old);
        self.w = 0;
        self.h = 0;
        unsafe {
            if !dc.is_invalid() {
                if !old.is_invalid() {
                    SelectObject(dc, old);
                }
                let _ = DeleteDC(dc);
            }
            if !dib.is_invalid() {
                let _ = DeleteObject(dib.into());
            }
        }
    }
}

impl Drop for GfxState {
    fn drop(&mut self) {
        self.release();
    }
}

/// Window-level state and operations of a surface (everything except your handler).
pub struct SurfaceCtx {
    hwnd: Cell<HWND>,
    bounds: Cell<RECT>,
    visible: Cell<bool>,
    dirty: Cell<bool>,
    dpi_dirty: Cell<bool>,
    click_through: Cell<bool>,
    activatable: Cell<bool>,
    focused: Cell<bool>,
    tracking: Cell<bool>,
    high_surrogate: Cell<u16>,
    topmost: bool,
    scale: Cell<f32>,
    opacity: Cell<f32>,
    show_pending: Cell<bool>,
    gfx: RefCell<GfxState>,
    this: RefCell<Option<Weak<dyn Erased>>>,
}

struct Inner<H> {
    ctx: SurfaceCtx,
    handler: RefCell<H>,
}

/// Handle to a surface window owning handler state `H` (see the [module docs](self)).
pub struct Surface<H: SurfaceHandler>(Rc<Inner<H>>);

/// Weak handle; [`WeakSurface::upgrade`] while the surface lives.
pub struct WeakSurface<H: SurfaceHandler>(Weak<Inner<H>>);

impl<H: SurfaceHandler> Clone for Surface<H> {
    fn clone(&self) -> Self {
        Surface(self.0.clone())
    }
}
impl<H: SurfaceHandler> Clone for WeakSurface<H> {
    fn clone(&self) -> Self {
        WeakSurface(self.0.clone())
    }
}
impl<H: SurfaceHandler> WeakSurface<H> {
    /// Strong handle if the surface still exists.
    pub fn upgrade(&self) -> Option<Surface<H>> {
        self.0.upgrade().map(Surface)
    }
}

impl<H: SurfaceHandler> Deref for Surface<H> {
    type Target = SurfaceCtx;
    fn deref(&self) -> &SurfaceCtx {
        &self.0.ctx
    }
}

fn ensure_class() -> Result<()> {
    if CLASS_OK.with(|c| c.get()) {
        return Ok(());
    }
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let cls = util::wide(CLASS);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(surface_proc),
            hInstance: inst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(cls.as_ptr()),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
    CLASS_OK.with(|c| c.set(true));
    Ok(())
}

impl<H: SurfaceHandler> Surface<H> {
    /// Create a hidden surface window. `click_through`: mouse passes through
    /// (`WS_EX_TRANSPARENT`, for HUDs). `topmost`: stays above normal windows. It never
    /// activates on click and never appears in Alt+Tab. Shell thread only.
    pub fn create(name: &str, click_through: bool, topmost: bool, handler: H) -> Result<Surface<H>> {
        ensure_class()?;
        let mut ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if topmost {
            ex |= WS_EX_TOPMOST;
        }
        if click_through {
            ex |= WS_EX_TRANSPARENT;
        }
        let cls = util::wide(CLASS);
        let title = util::wide(name);
        let hwnd = unsafe {
            let inst = GetModuleHandleW(None)?;
            CreateWindowExW(ex, PCWSTR(cls.as_ptr()), PCWSTR(title.as_ptr()), WS_POPUP, 0, 0, 1, 1, None, None, Some(inst.into()), None)?
        };
        unsafe {
            let t = windows::core::BOOL(1);
            let p = &t as *const _ as *const core::ffi::c_void;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, p, 4);
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, p, 4);
        }
        let inner = Rc::new(Inner {
            ctx: SurfaceCtx {
                hwnd: Cell::new(hwnd),
                bounds: Cell::new(RECT::default()),
                visible: Cell::new(false),
                dirty: Cell::new(false),
                dpi_dirty: Cell::new(false),
                click_through: Cell::new(click_through),
                activatable: Cell::new(false),
                focused: Cell::new(false),
                tracking: Cell::new(false),
                high_surrogate: Cell::new(0),
                topmost,
                scale: Cell::new(1.0),
                opacity: Cell::new(1.0),
                show_pending: Cell::new(false),
                gfx: RefCell::new(GfxState::default()),
                this: RefCell::new(None),
            },
            handler: RefCell::new(handler),
        });
        let erased: Rc<dyn Erased> = inner.clone();
        let weak = Rc::downgrade(&erased);
        *inner.ctx.this.borrow_mut() = Some(weak.clone());
        SURFACES.with(|s| s.borrow_mut().insert(hwnd.0 as isize, weak));
        Ok(Surface(inner))
    }

    /// Borrow the handler state. Panics if it is mutably borrowed (i.e. called from inside one
    /// of this surface's own callbacks — use `self` there).
    pub fn state(&self) -> Ref<'_, H> {
        self.0.handler.borrow()
    }
    /// Mutably borrow the handler state (call [`SurfaceCtx::invalidate`] if the look changed).
    pub fn state_mut(&self) -> RefMut<'_, H> {
        self.0.handler.borrow_mut()
    }
    /// Non-panicking [`Surface::state_mut`].
    pub fn try_state_mut(&self) -> Option<RefMut<'_, H>> {
        self.0.handler.try_borrow_mut().ok()
    }
    /// Mutate the state and schedule a repaint.
    pub fn update<R>(&self, f: impl FnOnce(&mut H) -> R) -> R {
        let r = f(&mut self.0.handler.borrow_mut());
        self.invalidate();
        r
    }
    /// Weak handle (for closures that must not keep the window alive).
    pub fn downgrade(&self) -> WeakSurface<H> {
        WeakSurface(Rc::downgrade(&self.0))
    }
}

impl SurfaceCtx {
    /// The window handle (null after [`SurfaceCtx::destroy`]).
    pub fn hwnd(&self) -> HWND {
        self.hwnd.get()
    }
    /// Window rectangle in physical screen pixels.
    pub fn bounds(&self) -> RECT {
        self.bounds.get()
    }
    /// Physical pixels per DIP for the monitor the surface is on.
    pub fn scale(&self) -> f32 {
        self.scale.get()
    }
    /// Width in DIPs.
    pub fn width_dip(&self) -> f32 {
        let b = self.bounds.get();
        (b.right - b.left) as f32 / self.scale.get()
    }
    /// Height in DIPs.
    pub fn height_dip(&self) -> f32 {
        let b = self.bounds.get();
        (b.bottom - b.top) as f32 / self.scale.get()
    }
    /// Screen point (physical px) → surface DIPs.
    pub fn to_dip(&self, p: POINT) -> (f32, f32) {
        let b = self.bounds.get();
        let s = self.scale.get();
        ((p.x - b.left) as f32 / s, (p.y - b.top) as f32 / s)
    }
    /// Is the window shown?
    pub fn visible(&self) -> bool {
        self.visible.get()
    }
    /// Whole-surface alpha multiplier (0..1).
    pub fn opacity(&self) -> f32 {
        self.opacity.get()
    }
    /// Is the mouse passing through?
    pub fn click_through(&self) -> bool {
        self.click_through.get()
    }
    /// Does it currently have keyboard focus?
    pub fn focused(&self) -> bool {
        self.focused.get()
    }

    /// Move / resize (physical px). Size or DPI changes repaint on the next frame; a pure move
    /// of a visible surface is applied immediately.
    pub fn set_bounds(&self, r: RECT) {
        let old = self.bounds.get();
        let size_changed = (r.right - r.left) != (old.right - old.left) || (r.bottom - r.top) != (old.bottom - old.top);
        self.bounds.set(r);
        let s = super::dpi_scale_for(unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) });
        let dpi = s != self.scale.get();
        self.scale.set(s);
        if dpi {
            self.dpi_dirty.set(true);
        }
        let h = self.hwnd.get();
        if size_changed || dpi {
            self.invalidate();
        } else if !h.0.is_null() && self.visible.get() {
            let pos = POINT { x: r.left, y: r.top };
            unsafe {
                let _ = UpdateLayeredWindow(h, None, Some(&pos), None, None, None, COLORREF(0), None, UPDATE_LAYERED_WINDOW_FLAGS(0));
            }
        }
    }

    /// Show or hide (never activates). Showing paints first so no stale frame appears.
    pub fn show(&self, visible: bool) {
        let h = self.hwnd.get();
        if h.0.is_null() {
            return;
        }
        if visible && !self.visible.get() {
            self.visible.set(true);
            if self.render_now() {
                self.show_window();
            } else {
                self.show_pending.set(true);
                self.invalidate();
            }
        } else if !visible && self.visible.get() {
            self.visible.set(false);
            self.show_pending.set(false);
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
    }

    fn show_window(&self) {
        let h = self.hwnd.get();
        unsafe {
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            if self.topmost {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// Re-assert top-most z-order (e.g. after another top-most window appeared).
    pub fn raise(&self) {
        let h = self.hwnd.get();
        if !h.0.is_null() && self.topmost {
            unsafe {
                let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    fn set_ex_flag(&self, flag: WINDOW_EX_STYLE, on: bool) {
        let h = self.hwnd.get();
        if h.0.is_null() {
            return;
        }
        unsafe {
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            let f = flag.0 as isize;
            SetWindowLongPtrW(h, GWL_EXSTYLE, if on { ex | f } else { ex & !f });
        }
    }

    /// Toggle mouse pass-through.
    pub fn set_click_through(&self, on: bool) {
        if on != self.click_through.get() {
            self.click_through.set(on);
            self.set_ex_flag(WS_EX_TRANSPARENT, on);
        }
    }

    /// Take keyboard focus (makes the surface activatable and brings it to the foreground).
    /// Keys then arrive in [`SurfaceHandler::key_down`] / [`SurfaceHandler::char_input`].
    /// Focus ends when the user clicks elsewhere or on [`SurfaceCtx::blur`].
    pub fn focus(&self) {
        let h = self.hwnd.get();
        if h.0.is_null() {
            return;
        }
        self.activatable.set(true);
        self.set_ex_flag(WS_EX_NOACTIVATE, false);
        crate::shell::activate(h);
        unsafe {
            let _ = SetFocus(Some(h));
        }
    }

    /// Give keyboard focus back (to the previously active window) and become non-activating.
    pub fn blur(&self) {
        let h = self.hwnd.get();
        if h.0.is_null() || !self.activatable.get() {
            return;
        }
        self.activatable.set(false);
        self.set_ex_flag(WS_EX_NOACTIVATE, true);
        if self.focused.get() {
            unsafe {
                // Hand the foreground to the next window in z-order.
                if let Ok(next) = GetWindow(h, GW_HWNDNEXT) {
                    let _ = SetForegroundWindow(next);
                }
            }
        }
    }

    /// Whole-surface alpha (0..1); repaints when changed.
    pub fn set_opacity(&self, a: f32) {
        let a = a.clamp(0.0, 1.0);
        if a != self.opacity.get() {
            self.opacity.set(a);
            self.invalidate();
        }
    }

    /// Schedule a repaint on the next frame (coalesced). Shell thread only.
    pub fn invalidate(&self) {
        if self.dirty.get() || self.hwnd.get().0.is_null() {
            return;
        }
        self.dirty.set(true);
        let weak = self.this.borrow().clone();
        runtime::animate(move |_| {
            if let Some(s) = weak.as_ref().and_then(Weak::upgrade) {
                if s.ctx().dirty.get() {
                    s.render();
                }
            }
            false
        });
    }

    /// Paint right now (rarely needed; prefer [`SurfaceCtx::invalidate`]). Returns false when
    /// it could not paint (hidden, destroyed, or busy).
    pub fn render_now(&self) -> bool {
        let s = self.this.borrow().as_ref().and_then(Weak::upgrade);
        s.map(|s| s.render()).unwrap_or(false)
    }

    /// Forget a cached bitmap (e.g. album art changed under the same key).
    pub fn drop_bitmap(&self, key: &str) {
        if let Ok(mut g) = self.gfx.try_borrow_mut() {
            g.bitmaps.remove(key);
        }
    }

    /// Forget every cached bitmap.
    pub fn clear_bitmaps(&self) {
        if let Ok(mut g) = self.gfx.try_borrow_mut() {
            g.bitmaps.clear();
        }
    }

    /// Destroy the window now (the handle stays valid but inert).
    pub fn destroy(&self) {
        let h = self.hwnd.replace(HWND::default());
        if !h.0.is_null() {
            let _ = SURFACES.try_with(|s| {
                if let Ok(mut m) = s.try_borrow_mut() {
                    m.remove(&(h.0 as isize));
                }
            });
            unsafe {
                let _ = DestroyWindow(h);
            }
        }
        self.visible.set(false);
        if let Ok(mut g) = self.gfx.try_borrow_mut() {
            g.release();
        }
    }
}

impl Drop for SurfaceCtx {
    fn drop(&mut self) {
        self.destroy();
    }
}

fn ensure_target(g: &mut GfxState, w: i32, h: i32) -> Result<()> {
    if g.rt.is_none() {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = unsafe { d2d()?.CreateDCRenderTarget(&props)? };
        unsafe { rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE) };
        g.rt = Some(rt);
        g.brush = None;
        g.bitmaps.clear();
    }
    if w != g.w || h != g.h || g.dib.is_invalid() {
        unsafe {
            if g.mem_dc.is_invalid() {
                g.mem_dc = CreateCompatibleDC(None);
            }
            if !g.dib.is_invalid() {
                SelectObject(g.mem_dc, g.old);
                let _ = DeleteObject(g.dib.into());
                g.dib = HBITMAP::default();
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            g.dib = CreateDIBSection(Some(g.mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)?;
            g.old = SelectObject(g.mem_dc, g.dib.into());
        }
        g.w = w;
        g.h = h;
    }
    Ok(())
}

fn lp_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32)
}

impl<H: SurfaceHandler> Inner<H> {
    /// Call the handler unless it is already borrowed (re-entrant message).
    fn with<R>(&self, f: impl FnOnce(&mut H, &SurfaceCtx) -> R) -> Option<R> {
        self.handler.try_borrow_mut().ok().map(|mut h| f(&mut h, &self.ctx))
    }
}

impl<H: SurfaceHandler> Erased for Inner<H> {
    fn ctx(&self) -> &SurfaceCtx {
        &self.ctx
    }

    fn render(&self) -> bool {
        let c = &self.ctx;
        c.dirty.set(false);
        let hwnd = c.hwnd.get();
        if hwnd.0.is_null() || !c.visible.get() {
            return false;
        }
        let (Ok(mut handler), Ok(mut g)) = (self.handler.try_borrow_mut(), c.gfx.try_borrow_mut()) else {
            c.invalidate(); // busy (re-entrant call): try again next frame
            return false;
        };
        if c.dpi_dirty.replace(false) {
            handler.dpi_changed(c);
        }
        let b = c.bounds.get();
        let (w, h) = ((b.right - b.left).max(1), (b.bottom - b.top).max(1));
        if let Err(e) = ensure_target(&mut g, w, h) {
            util::log(format!("surface: render target failed: {e}"));
            return false;
        }
        let Some(dc) = g.rt.clone() else { return false };
        let rc = RECT { left: 0, top: 0, right: w, bottom: h };
        if unsafe { dc.BindDC(g.mem_dc, &rc) }.is_err() {
            return false;
        }
        let rt: ID2D1RenderTarget = (*dc).clone();
        let scale = c.scale.get();
        unsafe {
            rt.BeginDraw();
            rt.Clear(Some(&Color::default().d2d()));
            rt.SetTransform(&Matrix3x2::scale(scale, scale));
        }
        {
            let mut canvas = Canvas { rt: &rt, g: &mut g, width: w as f32 / scale, height: h as f32 / scale, scale, ctx: c };
            handler.paint(&mut canvas);
        }
        drop(handler);
        let end = unsafe {
            rt.SetTransform(&Matrix3x2::identity());
            rt.EndDraw(None, None)
        };
        if let Err(e) = end {
            if e.code() == D2DERR_RECREATE_TARGET {
                g.bitmaps.clear();
                g.brush = None;
                g.rt = None;
                drop(g);
                c.invalidate();
            }
            return false;
        }
        let src = POINT { x: 0, y: 0 };
        let pos = POINT { x: b.left, y: b.top };
        let size = SIZE { cx: w, cy: h };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: (c.opacity.get() * 255.0).round() as u8,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = unsafe {
            UpdateLayeredWindow(hwnd, None, Some(&pos), Some(&size), Some(g.mem_dc), Some(&src), COLORREF(0), Some(&blend), ULW_ALPHA)
        }
        .is_ok();
        drop(g);
        if ok && c.show_pending.replace(false) && c.visible.get() {
            c.show_window();
        }
        ok
    }

    fn dispatch(&self, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let c = &self.ctx;
        let hwnd = c.hwnd.get();
        if let Some(Some(r)) = self.with(|h, c| h.message(c, m, wp, lp)) {
            return r;
        }
        let s = c.scale.get();
        let dip = |lp: LPARAM| {
            let (x, y) = lp_xy(lp);
            (x as f32 / s, y as f32 / s)
        };
        let button = |m: u32| match m {
            WM_LBUTTONDOWN | WM_LBUTTONUP => MouseButton::Left,
            WM_RBUTTONDOWN | WM_RBUTTONUP => MouseButton::Right,
            _ => MouseButton::Middle,
        };
        match m {
            // Surfaces (notch, overlays, indicators) are never minimized or maximized: "minimize
            // all" / Win+M / Show desktop otherwise park them as a 160×28 iconic stub at the
            // bottom-left of the screen.
            WM_SYSCOMMAND => {
                let cmd = (wp.0 & 0xFFF0) as u32;
                if cmd == SC_MINIMIZE || cmd == SC_MAXIMIZE {
                    return LRESULT(0);
                }
            }
            WM_SIZE if wp.0 as u32 == SIZE_MINIMIZED => {
                let weak = c.this.borrow().clone();
                runtime::defer(move || {
                    if let Some(s) = weak.as_ref().and_then(Weak::upgrade) {
                        let c = s.ctx();
                        let h = c.hwnd.get();
                        if !h.0.is_null() && c.visible.get() {
                            unsafe {
                                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                            }
                            c.raise();
                            c.dirty.set(false);
                            c.invalidate();
                        }
                    }
                });
                return LRESULT(0);
            }
            WM_MOUSEACTIVATE => {
                if !c.activatable.get() {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
            }
            WM_NCHITTEST => {
                let (x, y) = c.to_dip(POINT { x: lp_xy(lp).0, y: lp_xy(lp).1 });
                let hit = self.with(|h, c| h.hit(c, x, y)).unwrap_or(true);
                return LRESULT(if hit { HTCLIENT as isize } else { HTTRANSPARENT as isize });
            }
            WM_MOUSEMOVE => {
                if !c.tracking.get() {
                    let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    if unsafe { TrackMouseEvent(&mut t) }.is_ok() {
                        c.tracking.set(true);
                    }
                }
                let (x, y) = dip(lp);
                self.with(|h, c| h.mouse_move(c, x, y));
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                c.tracking.set(false);
                self.with(|h, c| h.mouse_leave(c));
                return LRESULT(0);
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
                if m == WM_LBUTTONDOWN {
                    unsafe { SetCapture(hwnd) };
                }
                let (x, y) = dip(lp);
                self.with(|h, c| h.mouse_down(c, x, y, button(m)));
                return LRESULT(0);
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
                if m == WM_LBUTTONUP {
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
                let (x, y) = dip(lp);
                self.with(|h, c| h.mouse_up(c, x, y, button(m)));
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                let (x, y) = dip(lp);
                self.with(|h, c| h.double_click(c, x, y));
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                // Wheel coordinates are screen-based.
                let (x, y) = c.to_dip(POINT { x: lp_xy(lp).0, y: lp_xy(lp).1 });
                let delta = ((wp.0 >> 16) & 0xFFFF) as i16 as f32 / 120.0;
                self.with(|h, c| h.wheel(c, x, y, delta));
                return LRESULT(0);
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                if self.with(|h, c| h.key_down(c, wp.0 as u32)).unwrap_or(false) {
                    return LRESULT(0);
                }
            }
            WM_CHAR => {
                let u = wp.0 as u16;
                let ch = if (0xD800..0xDC00).contains(&u) {
                    c.high_surrogate.set(u);
                    None
                } else if (0xDC00..0xE000).contains(&u) {
                    let hi = c.high_surrogate.replace(0);
                    char::decode_utf16([hi, u]).next().and_then(|r| r.ok())
                } else {
                    char::from_u32(u as u32)
                };
                if let Some(ch) = ch {
                    self.with(|h, c| h.char_input(c, ch));
                }
                return LRESULT(0);
            }
            WM_SETFOCUS => {
                c.focused.set(true);
                self.with(|h, c| h.focus_changed(c, true));
                return LRESULT(0);
            }
            WM_KILLFOCUS => {
                c.focused.set(false);
                if c.activatable.replace(false) {
                    c.set_ex_flag(WS_EX_NOACTIVATE, true);
                }
                self.with(|h, c| h.focus_changed(c, false));
                return LRESULT(0);
            }
            WM_DPICHANGED => return LRESULT(0), // we size ourselves
            WM_DISPLAYCHANGE => {
                c.invalidate();
                return LRESULT(0);
            }
            _ => {}
        }
        unsafe { DefWindowProcW(hwnd, m, wp, lp) }
    }
}

unsafe extern "system" fn surface_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let target = SURFACES.with(|s| s.try_borrow().ok().and_then(|s| s.get(&(h.0 as isize)).and_then(Weak::upgrade)));
    match target {
        Some(t) => runtime::guard("surface window", || t.dispatch(m, w, l)).unwrap_or(LRESULT(0)),
        None => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

/// Drawing context passed to [`SurfaceHandler::paint`]. Coordinates are DIPs.
pub struct Canvas<'a> {
    rt: &'a ID2D1RenderTarget,
    g: &'a mut GfxState,
    width: f32,
    height: f32,
    scale: f32,
    ctx: &'a SurfaceCtx,
}

impl Canvas<'_> {
    /// The raw render target for custom Direct2D drawing.
    pub fn rt(&self) -> &ID2D1RenderTarget {
        self.rt
    }
    /// Surface width in DIPs.
    pub fn width(&self) -> f32 {
        self.width
    }
    /// Surface height in DIPs.
    pub fn height(&self) -> f32 {
        self.height
    }
    /// Physical px per DIP.
    pub fn scale(&self) -> f32 {
        self.scale
    }
    /// The surface being painted (e.g. to `invalidate()` for the next frame).
    pub fn surface(&self) -> &SurfaceCtx {
        self.ctx
    }
    /// A solid brush set to `c` (one cached brush per surface).
    pub fn brush(&mut self, c: Color) -> Option<ID2D1SolidColorBrush> {
        let col = c.d2d();
        if let Some(b) = self.g.brush.as_ref() {
            unsafe { b.SetColor(&col) };
        } else {
            self.g.brush = unsafe { self.rt.CreateSolidColorBrush(&col, None) }.ok();
        }
        self.g.brush.clone()
    }
    /// Fill a (rounded when `radius > 0.5`) rectangle.
    pub fn fill_round(&mut self, r: D2D_RECT_F, radius: f32, c: Color) {
        let Some(b) = self.brush(c) else { return };
        unsafe {
            if radius <= 0.5 {
                self.rt.FillRectangle(&r, &b);
            } else {
                self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius }, &b);
            }
        }
    }
    /// Stroke a (rounded) rectangle inside `r` with a `width`-DIP line.
    pub fn stroke_round(&mut self, r: D2D_RECT_F, radius: f32, c: Color, width: f32) {
        let Some(b) = self.brush(c) else { return };
        let q = super::inset(r, width / 2.0);
        unsafe {
            if radius <= 0.5 {
                self.rt.DrawRectangle(&q, &b, width, None);
            } else {
                self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: q, radiusX: radius, radiusY: radius }, &b, width, None);
            }
        }
    }
    /// Fill an ellipse inscribed in `r`.
    pub fn fill_ellipse(&mut self, r: D2D_RECT_F, c: Color) {
        let Some(b) = self.brush(c) else { return };
        let e = D2D1_ELLIPSE {
            point: windows_numerics::Vector2 { X: (r.left + r.right) / 2.0, Y: (r.top + r.bottom) / 2.0 },
            radiusX: (r.right - r.left) / 2.0,
            radiusY: (r.bottom - r.top) / 2.0,
        };
        unsafe { self.rt.FillEllipse(&e, &b) };
    }
    /// Clip following drawing to `r` until [`Canvas::pop_clip`].
    pub fn push_clip(&mut self, r: D2D_RECT_F) {
        unsafe { self.rt.PushAxisAlignedClip(&r, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE) };
    }
    /// End the last [`Canvas::push_clip`].
    pub fn pop_clip(&mut self) {
        unsafe { self.rt.PopAxisAlignedClip() };
    }
    /// Draw text in `r` (direction follows the UI language; alignment per `st`).
    pub fn text(&mut self, s: &str, r: D2D_RECT_F, c: Color, st: &TextStyle) {
        if s.is_empty() {
            return;
        }
        let (Some(f), Some(b)) = (text_format(st), self.brush(c)) else { return };
        let w: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            self.rt.DrawText(&w, &f, &r, &b, D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, DWRITE_MEASURING_MODE_NATURAL);
        }
    }
    /// Same as [`gfx::measure`](super::measure).
    pub fn measure(&self, s: &str, max_width: f32, st: &TextStyle) -> (f32, f32) {
        super::measure(s, max_width, st)
    }
    /// Draw an icon-font glyph (e.g. `"\u{E720}"`) centred in `r`.
    pub fn glyph(&mut self, g: &str, r: D2D_RECT_F, c: Color, size: f32) {
        let st = TextStyle { size, align: Align::Center, ellipsis: false, family: Some(icon_font()), ..Default::default() };
        self.text(g, r, c, &st);
    }

    // ---- bitmaps (cached per surface by key) ---------------------------------------------

    /// Draw a bitmap stretched into `r` with `alpha`.
    pub fn draw_bitmap(&mut self, b: &ID2D1Bitmap, r: D2D_RECT_F, alpha: f32) {
        unsafe { self.rt.DrawBitmap(b, Some(&r), alpha, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None) };
    }

    fn cached(&self, key: &str) -> Option<Option<ID2D1Bitmap>> {
        self.g.bitmaps.get(key).cloned()
    }

    fn remember(&mut self, key: &str, b: Option<ID2D1Bitmap>) -> Option<ID2D1Bitmap> {
        self.g.bitmaps.insert(key.to_owned(), b.clone());
        b
    }

    /// Convert any WIC source to a D2D bitmap and cache it under `key` (replacing).
    pub fn bitmap_from_wic(&mut self, key: &str, src: &IWICBitmapSource) -> Option<ID2D1Bitmap> {
        let b = (|| unsafe {
            let conv = wic().ok()?.CreateFormatConverter().ok()?;
            conv.Initialize(src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut).ok()?;
            self.rt.CreateBitmapFromWicBitmap(&conv, None).ok()
        })();
        self.remember(key, b)
    }

    fn decode_frame(&mut self, key: &str, frame: &IWICBitmapFrameDecode, max_px: u32) -> Option<ID2D1Bitmap> {
        let (mut w, mut h) = (0u32, 0u32);
        unsafe { frame.GetSize(&mut w, &mut h) }.ok()?;
        if max_px > 0 && (w > max_px || h > max_px) {
            let s = max_px as f64 / w.max(h) as f64;
            let scaler = unsafe { wic().ok()?.CreateBitmapScaler() }.ok()?;
            let (nw, nh) = (((w as f64 * s) as u32).max(1), ((h as f64 * s) as u32).max(1));
            if unsafe { scaler.Initialize(frame, nw, nh, WICBitmapInterpolationModeFant) }.is_ok() {
                return self.bitmap_from_wic(key, &scaler.into());
            }
        }
        let src: IWICBitmapSource = frame.clone().into();
        self.bitmap_from_wic(key, &src)
    }

    /// Image file (PNG/JPEG/…) scaled down to fit `max_px` (0 = original size). Cached by
    /// `key`; failures are remembered too ([`SurfaceCtx::drop_bitmap`] to retry).
    pub fn bitmap_from_file(&mut self, key: &str, file: &str, max_px: u32) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.cached(key) {
            return b;
        }
        let w = util::wide(file);
        let frame = unsafe {
            wic()
                .ok()
                .and_then(|f| f.CreateDecoderFromFilename(PCWSTR(w.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).ok())
                .and_then(|d| d.GetFrame(0).ok())
        };
        match frame {
            Some(fr) => self.decode_frame(key, &fr, max_px),
            None => self.remember(key, None),
        }
    }

    /// Encoded image bytes in memory (album art thumbnails…), like [`Canvas::bitmap_from_file`].
    pub fn bitmap_from_bytes(&mut self, key: &str, bytes: &[u8], max_px: u32) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.cached(key) {
            return b;
        }
        let frame = (|| unsafe {
            let f = wic().ok()?;
            let stream = f.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad).ok()?;
            dec.GetFrame(0).ok()
        })();
        // The D2D bitmap copies the pixels, so `bytes` only has to outlive this call.
        match frame {
            Some(fr) => self.decode_frame(key, &fr, max_px),
            None => self.remember(key, None),
        }
    }

    /// Icon handle → bitmap, cached by `key` (the caller keeps owning `icon`).
    pub fn icon_from_hicon(&mut self, key: &str, icon: HICON) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.cached(key) {
            return b;
        }
        let wb = unsafe { wic().ok().and_then(|f| f.CreateBitmapFromHICON(icon).ok()) };
        match wb {
            Some(wb) => self.bitmap_from_wic(key, &wb.into()),
            None => self.remember(key, None),
        }
    }

    /// GDI bitmap (32-bit with alpha) → bitmap, cached by `key` (the caller keeps `bmp`).
    pub fn bitmap_from_hbitmap(&mut self, key: &str, bmp: HBITMAP) -> Option<ID2D1Bitmap> {
        let wb = unsafe { wic().ok().and_then(|f| f.CreateBitmapFromHBITMAP(bmp, HPALETTE::default(), WICBitmapUseAlpha).ok()) };
        match wb {
            Some(wb) => self.bitmap_from_wic(key, &wb.into()),
            None => self.remember(key, None),
        }
    }

    /// Icon of an exe / shortcut / file / folder path or an AUMID (Store app), `size_px`
    /// physical pixels. Cached as `"path:<p>@<size>"`.
    pub fn icon_for_path(&mut self, path_or_aumid: &str, size_px: i32) -> Option<ID2D1Bitmap> {
        let key = format!("path:{path_or_aumid}@{size_px}");
        if let Some(b) = self.cached(&key) {
            return b;
        }
        if path_or_aumid.is_empty() {
            return None;
        }
        // AUMIDs have no backslash: route them through the AppsFolder.
        let parse = if !path_or_aumid.contains('\\') && !path_or_aumid.contains("::") {
            format!("shell:AppsFolder\\{path_or_aumid}")
        } else {
            path_or_aumid.to_owned()
        };
        let w = util::wide(&parse);
        let hb = unsafe {
            SHCreateItemFromParsingName::<_, _, IShellItemImageFactory>(PCWSTR(w.as_ptr()), None)
                .ok()
                .and_then(|f| f.GetImage(SIZE { cx: size_px, cy: size_px }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok())
        };
        let mut r = None;
        if let Some(hb) = hb {
            r = self.bitmap_from_hbitmap(&key, hb);
            unsafe {
                let _ = DeleteObject(hb.into());
            }
        }
        if r.is_none() {
            let p = util::wide(path_or_aumid);
            let mut sfi = SHFILEINFOW::default();
            let ok = unsafe {
                SHGetFileInfoW(PCWSTR(p.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(0), Some(&mut sfi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_LARGEICON)
            };
            if ok != 0 && !sfi.hIcon.is_invalid() {
                self.g.bitmaps.remove(&key);
                r = self.icon_from_hicon(&key, sfi.hIcon);
                unsafe {
                    let _ = DestroyIcon(sfi.hIcon);
                }
            }
        }
        if r.is_none() {
            self.remember(&key, None);
        }
        r
    }
}
