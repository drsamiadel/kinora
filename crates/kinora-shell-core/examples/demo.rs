//! Smoke test for kinora-shell-core: a pill at the top centre of the primary monitor that
//! slides in with a spring, shows text, reacts to hover/click/wheel, and quits on
//! Win+Alt+Q (or a click on it).
//!
//! `cargo run -p kinora-shell-core --example demo`
//! (set `KINORA_DATA` to a scratch folder to keep your real settings untouched)

#[cfg(not(windows))]
pub fn main() {
    eprintln!("the demo draws a Direct2D surface: Windows only");
}

#[cfg(windows)]
fn main() {
    win::main();
}

#[cfg(windows)]
mod win {
use std::cell::RefCell;
use std::rc::Rc;

use kinora_shell_core::gfx::{self, Align, Canvas, MouseButton, Spring, Surface, SurfaceCtx, SurfaceHandler, TextStyle};
use kinora_shell_core::windows::Win32::Foundation::RECT;
use kinora_shell_core::{hotkeys, runtime, settings, tr, Module};

const W: f32 = 260.0;
const H: f32 = 44.0;

struct Pill {
    hover: bool,
    wheel: i32,
}

impl SurfaceHandler for Pill {
    fn paint(&mut self, c: &mut Canvas<'_>) {
        let t = gfx::theme();
        let r = gfx::xywh(0.0, 0.0, c.width(), c.height());
        c.fill_round(r, c.height() / 2.0, gfx::rgba(0x000000, if self.hover { 0.92 } else { 0.82 }));
        c.stroke_round(r, c.height() / 2.0, gfx::rgba(0xFFFFFF, 0.12), 1.0);
        let dot = gfx::xywh(14.0, c.height() / 2.0 - 5.0, 10.0, 10.0);
        c.fill_ellipse(dot, t.accent);
        let text = format!("{} · {} · Win+Alt+Q", tr("Kinora shell"), self.wheel);
        c.text(&text, gfx::rect(32.0, 0.0, c.width() - 36.0, c.height()), gfx::rgba(0xFFFFFF, 0.95), &TextStyle::new(13.0).bold().align(Align::Center));
        c.glyph("\u{E713}", gfx::xywh(c.width() - 34.0, 0.0, 28.0, c.height()), gfx::rgba(0xFFFFFF, 0.6), 14.0);
    }
    fn mouse_move(&mut self, cx: &SurfaceCtx, _x: f32, _y: f32) {
        if !self.hover {
            self.hover = true;
            cx.invalidate();
        }
    }
    fn mouse_leave(&mut self, cx: &SurfaceCtx) {
        self.hover = false;
        cx.invalidate();
    }
    fn wheel(&mut self, cx: &SurfaceCtx, _x: f32, _y: f32, delta: f32) {
        self.wheel += delta.round() as i32;
        cx.invalidate();
    }
    fn mouse_up(&mut self, _cx: &SurfaceCtx, _x: f32, _y: f32, button: MouseButton) {
        if button == MouseButton::Left {
            runtime::quit();
        }
    }
}

#[derive(Default)]
struct Demo {
    pill: Option<Surface<Pill>>,
    quit_key: Option<hotkeys::HotkeyId>,
}

impl Module for Demo {
    fn id(&self) -> &'static str {
        "demo"
    }

    fn start(&mut self) {
        settings::page("Demo", "\u{E7FC}", 900, vec![settings::hotkey("demo.hotkey", "Quit the demo", "Win+Alt+Q")]);
        self.quit_key = Some(hotkeys::bind("demo.hotkey", "Win+Alt+Q", runtime::quit));

        let pill = match Surface::create("Kinora demo", false, true, Pill { hover: false, wheel: 0 }) {
            Ok(p) => p,
            Err(e) => {
                kinora_shell_core::shell_log!("demo: surface failed: {e}");
                runtime::quit();
                return;
            }
        };
        let mon = gfx::primary();
        let s = mon.scale;
        let (w, h) = ((W * s) as i32, (H * s) as i32);
        let left = (mon.rect.left + mon.rect.right - w) / 2;
        let top_final = mon.rect.top + (8.0 * s) as i32;
        let place = move |y: f32| RECT { left, top: y as i32, right: left + w, bottom: y as i32 + h };

        // Entrance: spring from above the screen edge down to its resting place.
        let spring = Rc::new(RefCell::new(Spring::new((mon.rect.top - h) as f32)));
        spring.borrow_mut().target = top_final as f32;
        pill.set_bounds(place(spring.borrow().x));
        pill.show(true);
        let weak = pill.downgrade();
        runtime::animate(move |dt| {
            let moving = spring.borrow_mut().step(dt);
            if let Some(p) = weak.upgrade() {
                p.set_bounds(place(spring.borrow().x));
            }
            moving
        });
        // Fade a little after 3 s, just to exercise timers + opacity.
        let weak = pill.downgrade();
        runtime::after(3000, move || {
            if let Some(p) = weak.upgrade() {
                p.set_opacity(0.85);
            }
        });
        self.pill = Some(pill);
    }

    fn stop(&mut self) {
        if let Some(id) = self.quit_key.take() {
            hotkeys::unbind(id);
        }
        self.pill = None; // destroys the window
    }
}

pub fn main() {
    let shell = runtime::spawn_with(|| vec![Box::new(Demo::default()) as Box<dyn Module>]);
    shell.wait();
    println!("shell stopped");
}

}
