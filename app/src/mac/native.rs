//! AppKit glue for the notch: where the hardware notch is, pinning a GPUI window over it, the
//! cursor, and running-app checks. Everything here runs on the main thread.

use gpui::Window;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2_foundation::{NSEdgeInsets, NSPoint, NSRect, NSString};

/// The notch of one screen, in AppKit points.
#[derive(Clone, Copy, Debug)]
pub struct NotchGeom {
    /// The screen's frame (global, bottom-left origin).
    pub screen: NSRect,
    /// Width of the camera housing (0 when this screen has no notch).
    pub notch_w: f64,
    /// Height of the notch / menu bar band.
    pub notch_h: f64,
    /// Horizontal centre of the notch, from the screen's left edge.
    pub center_x: f64,
    /// `CGDirectDisplayID` of the screen.
    pub display_id: u32,
}

impl NotchGeom {
    /// Does this screen have a real notch?
    pub fn has_notch(&self) -> bool {
        self.notch_w > 1.0
    }
}

fn class(name: &std::ffi::CStr) -> Option<&'static AnyClass> {
    AnyClass::get(name)
}

fn screen_id(screen: &AnyObject) -> u32 {
    unsafe {
        let desc: Option<Retained<AnyObject>> = msg_send![screen, deviceDescription];
        let Some(desc) = desc else { return 0 };
        let key = NSString::from_str("NSScreenNumber");
        let num: Option<Retained<AnyObject>> = msg_send![&*desc, objectForKey: &*key];
        match num {
            Some(n) => {
                let v: u32 = msg_send![&*n, unsignedIntValue];
                v
            }
            None => 0,
        }
    }
}

fn geom_of(screen: &AnyObject) -> NotchGeom {
    unsafe {
        let frame: NSRect = msg_send![screen, frame];
        let visible: NSRect = msg_send![screen, visibleFrame];
        let responds: bool = msg_send![screen, respondsToSelector: objc2::sel!(safeAreaInsets)];
        let insets: NSEdgeInsets = if responds { msg_send![screen, safeAreaInsets] } else { NSEdgeInsets { top: 0., left: 0., bottom: 0., right: 0. } };
        let menu_h = (frame.origin.y + frame.size.height) - (visible.origin.y + visible.size.height);
        let id = screen_id(screen);
        if insets.top > 0.0 {
            // The areas left and right of the camera housing (macOS 12+).
            let left: NSRect = msg_send![screen, auxiliaryTopLeftArea];
            let right: NSRect = msg_send![screen, auxiliaryTopRightArea];
            let notch_w = (frame.size.width - left.size.width - right.size.width).max(0.0);
            if notch_w > 1.0 {
                return NotchGeom { screen: frame, notch_w, notch_h: insets.top, center_x: left.size.width + notch_w / 2.0, display_id: id };
            }
        }
        NotchGeom { screen: frame, notch_w: 0.0, notch_h: if menu_h > 4.0 { menu_h } else { 24.0 }, center_x: frame.size.width / 2.0, display_id: id }
    }
}

/// The screen with a notch (the built-in display of a notched MacBook), else the main screen.
pub fn notch_geometry() -> NotchGeom {
    unsafe {
        let Some(cls) = class(c"NSScreen") else {
            return NotchGeom { screen: NSRect::ZERO, notch_w: 0., notch_h: 24., center_x: 0., display_id: 0 };
        };
        let screens: Option<Retained<AnyObject>> = msg_send![cls, screens];
        if let Some(screens) = screens {
            let n: usize = msg_send![&*screens, count];
            for i in 0..n {
                let s: Option<Retained<AnyObject>> = msg_send![&*screens, objectAtIndex: i];
                if let Some(s) = s {
                    let g = geom_of(&s);
                    if g.has_notch() {
                        return g;
                    }
                }
            }
        }
        let main: Option<Retained<AnyObject>> = msg_send![cls, mainScreen];
        match main {
            Some(m) => geom_of(&m),
            None => NotchGeom { screen: NSRect::ZERO, notch_w: 0., notch_h: 24., center_x: 0., display_id: 0 },
        }
    }
}

/// The `NSWindow` behind a GPUI window, as an address. AppKit calls that make the window call
/// back into GPUI (frame / key changes) must run with that address *outside* any
/// `App` borrow — from a spawned task's body, not `cx.defer` / `update` — or AppKit's callbacks
/// into GPUI find it already borrowed.
pub fn ns_window_addr(window: &Window) -> Option<usize> {
    ns_window(window).map(|w| w as usize)
}

fn ns_window(window: &Window) -> Option<*mut AnyObject> {
    let view = crate::theme::native_handle(window)? as *mut AnyObject;
    if view.is_null() {
        return None;
    }
    unsafe {
        let w: *mut AnyObject = msg_send![view, window];
        (!w.is_null()).then_some(w)
    }
}

/// `NSWindowStyleMaskBorderless | NSWindowStyleMaskNonactivatingPanel`.
const STYLE_BORDERLESS_PANEL: usize = 1 << 7;
/// `NSStatusWindowLevel`: above the menu bar (24), below menus opened from it (101).
const LEVEL_STATUS: isize = 25;
/// can join all spaces | stationary | ignores cycle | full-screen auxiliary.
const BEHAVIOR: usize = (1 << 0) | (1 << 4) | (1 << 6) | (1 << 8);

/// Make `window` a borderless, shadowless, see-through panel above the menu bar whose frame is
/// exactly `frame` (global AppKit coordinates). GPUI creates pop-ups with a title-bar style,
/// which AppKit keeps below the menu bar, so the style is replaced here.
pub fn pin(addr: usize, frame: NSRect) {
    let w = addr as *mut AnyObject;
    if w.is_null() {
        return;
    }
    unsafe {
        let _: () = msg_send![w, setStyleMask: STYLE_BORDERLESS_PANEL];
        let _: () = msg_send![w, setLevel: LEVEL_STATUS];
        let _: () = msg_send![w, setCollectionBehavior: BEHAVIOR];
        let _: () = msg_send![w, setHasShadow: false];
        let _: () = msg_send![w, setOpaque: false];
        if let Some(c) = class(c"NSColor") {
            let clear: *mut AnyObject = msg_send![c, clearColor];
            let _: () = msg_send![w, setBackgroundColor: clear];
        }
        let _: () = msg_send![w, setMovable: false];
        let _: () = msg_send![w, setHidesOnDeactivate: false];
        let _: () = msg_send![w, setFrame: frame, display: true];
        let _: () = msg_send![w, orderFrontRegardless];
    }
}

/// Let clicks through to what is below (`true`) or take them (`false`).
pub fn set_click_through(window: &Window, through: bool) {
    if let Some(w) = ns_window(window) {
        unsafe {
            let _: () = msg_send![w, setIgnoresMouseEvents: through];
        }
    }
}

/// Take keyboard focus without activating Kinora (typing a task). Outside window updates.
pub fn make_key(addr: usize) {
    let w = addr as *mut AnyObject;
    if !w.is_null() {
        unsafe {
            let _: () = msg_send![w, makeKeyWindow];
        }
    }
}

/// Give keyboard focus back after the notch closes. Outside window updates.
pub fn resign_key(addr: usize) {
    let w = addr as *mut AnyObject;
    if !w.is_null() {
        unsafe {
            let key: bool = msg_send![w, isKeyWindow];
            if key {
                let _: () = msg_send![w, resignKeyWindow];
            }
        }
    }
}

/// Cursor position, global AppKit points (bottom-left origin).
pub fn mouse_location() -> NSPoint {
    unsafe {
        match class(c"NSEvent") {
            Some(c) => msg_send![c, mouseLocation],
            None => NSPoint::new(-1e6, -1e6),
        }
    }
}

/// Is any mouse button held?
pub fn mouse_buttons_down() -> bool {
    unsafe {
        match class(c"NSEvent") {
            Some(c) => {
                let b: usize = msg_send![c, pressedMouseButtons];
                b != 0
            }
            None => false,
        }
    }
}

/// Is an app with this bundle id running? (In-process; never launches it.)
pub fn app_running(bundle_id: &str) -> bool {
    unsafe {
        let Some(c) = class(c"NSRunningApplication") else { return false };
        let id = NSString::from_str(bundle_id);
        let list: Option<Retained<AnyObject>> = msg_send![c, runningApplicationsWithBundleIdentifier: &*id];
        list.map(|l| {
            let n: usize = msg_send![&*l, count];
            n > 0
        })
        .unwrap_or(false)
    }
}
