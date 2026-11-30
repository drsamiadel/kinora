//! The selection shared by the per-monitor overlay windows. Everything is in virtual-screen
//! physical pixels, so an area or a window can span monitors with different scaling, and every
//! overlay draws its own part of it.

use crate::annotate::Rect;
use crate::capture::{virtual_bounds, Frozen};

/// What a click selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SelMode {
    /// Drag an area; a plain click takes the window under the cursor.
    #[default]
    Region,
    /// Click a window.
    Window,
    /// Click a monitor.
    Screen,
}

/// A press moved less than this (physical px, both axes) is a click, not an area.
pub const MIN_DRAG: i32 = 5;

/// Mouse state of the overlay session.
#[derive(Clone, Debug, Default)]
pub struct Selection {
    /// Region / window / screen.
    pub mode: SelMode,
    /// Last cursor position.
    pub cursor: Option<(i32, i32)>,
    /// Where the left button went down (None when not pressed).
    pub start: Option<(i32, i32)>,
    /// Current drag end.
    pub end: Option<(i32, i32)>,
}

impl Selection {
    /// Left button down at `p`.
    pub fn press(&mut self, p: (i32, i32)) {
        self.cursor = Some(p);
        self.start = Some(p);
        self.end = Some(p);
    }

    /// Mouse moved to `p`.
    pub fn move_to(&mut self, p: (i32, i32)) {
        self.cursor = Some(p);
        if self.start.is_some() {
            self.end = Some(p);
        }
    }

    /// Is the left button down (pressed on the overlay)?
    pub fn pressed(&self) -> bool {
        self.start.is_some()
    }

    /// Left button up at `p`: the selection it makes (None for nothing; the press is reset).
    pub fn release(&mut self, p: (i32, i32), f: &Frozen) -> Option<Rect> {
        self.move_to(p);
        let r = self.target(f);
        self.start = None;
        self.end = None;
        r
    }

    /// The dragged area (endpoints inclusive), None while it is still a click.
    pub fn drag_rect(&self) -> Option<Rect> {
        let (a, b) = (self.start?, self.end?);
        if (a.0 - b.0).abs() < MIN_DRAG && (a.1 - b.1).abs() < MIN_DRAG {
            return None;
        }
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0) + 1);
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1) + 1);
        Some(Rect::new(x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// Monitor index under the cursor (else the one the capture started on).
    pub fn cursor_monitor(&self, f: &Frozen) -> usize {
        self.cursor.and_then(|(x, y)| f.monitor_at(x, y)).unwrap_or_else(|| f.cursor_monitor())
    }

    /// Full rectangle of the monitor under the cursor (`F`).
    pub fn screen_rect(&self, f: &Frozen) -> Option<Rect> {
        f.monitors.get(self.cursor_monitor(f)).map(|m| m.rect)
    }

    /// What a release / Enter would select now (clipped to the virtual screen).
    pub fn target(&self, f: &Frozen) -> Option<Rect> {
        let vb = virtual_bounds(&f.monitors);
        if self.mode == SelMode::Screen {
            return self.screen_rect(f);
        }
        if self.mode == SelMode::Region {
            if let Some(r) = self.drag_rect() {
                return r.intersect(&vb);
            }
        }
        let (x, y) = self.end.or(self.cursor)?;
        match f.window_at(x, y).and_then(|w| w.rect.intersect(&vb)) {
            Some(r) => Some(r),
            None => self.screen_rect(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotate::Image;
    use crate::capture::{Mode, Monitor, WinRect};

    /// DISPLAY2 at (−1920, 0) 125 %, DISPLAY1 primary at (0, 0) 100 %, both 1920 × 1080.
    fn desk() -> Frozen {
        let m = |x: i32, scale: f32, primary: bool| Monitor { rect: Rect::new(x, 0, 1920, 1080), scale, primary, img: Image::new(1920, 1080) };
        Frozen {
            mode: Mode::Shot,
            monitors: vec![m(0, 1.0, true), m(-1920, 1.25, false)],
            windows: vec![
                WinRect { rect: Rect::new(-400, 100, 800, 600), title: "spans both".into() },
                WinRect { rect: Rect::new(-1900, 50, 300, 200), title: "left".into() },
            ],
            cursor: (-100, 300),
        }
    }

    #[test]
    fn drag_across_monitors() {
        let f = desk();
        let mut s = Selection::default();
        s.press((-50, 10));
        s.move_to((49, 109));
        assert_eq!(s.drag_rect(), Some(Rect::new(-50, 10, 100, 100)));
        assert_eq!(s.release((49, 109), &f), Some(Rect::new(-50, 10, 100, 100)));
        assert!(!s.pressed());
        // dragged past the virtual screen: clipped
        s.press((-1900, 1000));
        assert_eq!(s.release((-2500, 1200), &f), Some(Rect::new(-1920, 1000, 21, 80)));
    }

    #[test]
    fn click_picks_window_then_screen() {
        let f = desk();
        let mut s = Selection::default();
        s.press((-100, 300));
        assert_eq!(s.release((-102, 302), &f), Some(Rect::new(-400, 100, 800, 600)));
        s.press((-1800, 60));
        assert_eq!(s.release((-1800, 60), &f), Some(Rect::new(-1900, 50, 300, 200)));
        // nothing under the cursor: that monitor
        s.press((-1000, 1000));
        assert_eq!(s.release((-1000, 1000), &f), Some(Rect::new(-1920, 0, 1920, 1080)));
        s.mode = SelMode::Screen;
        s.move_to((10, 10));
        assert_eq!(s.target(&f), Some(Rect::new(0, 0, 1920, 1080)));
        s.mode = SelMode::Window;
        s.press((-60, 200));
        s.move_to((1000, 900));
        assert_eq!(s.target(&f), Some(Rect::new(0, 0, 1920, 1080)), "window mode ignores drags: nothing under the end point");
        s.move_to((300, 600));
        assert_eq!(s.target(&f), Some(Rect::new(-400, 100, 800, 600)));
    }

    #[test]
    fn screen_key_uses_cursor_monitor() {
        let f = desk();
        let mut s = Selection::default();
        assert_eq!(s.screen_rect(&f), Some(Rect::new(-1920, 0, 1920, 1080)), "no cursor yet: capture's cursor");
        s.move_to((5, 5));
        assert_eq!(s.screen_rect(&f), Some(Rect::new(0, 0, 1920, 1080)));
    }
}
