//! # kinora-shot
//!
//! Screenshots for Kinora: freeze every monitor on a hotkey, select a region / window / screen
//! on a dimmed overlay with a magnifier and pixel readout, annotate (arrow, rectangle,
//! highlighter, pen, text with Arabic, blur, pixelate, crop, undo), copy / save / pin, read the
//! text with Windows OCR (Arabic + English), and a colour picker with history.
//!
//! | Module | What |
//! |---|---|
//! | [`capture`] | per-monitor `BitBlt` freeze (DPI-correct), window list, monitor ↔ window coordinates, stitched crops |
//! | [`select`] | the selection shared by the per-monitor overlays (virtual-screen pixels) |
//! | [`place`] | exact physical placement / activation of the overlay and editor windows |
//! | [`annotate`] | `Image`, `Shape`, `Doc` (undo/redo/crop) and the rasterizer |
//! | [`text`] | DirectWrite text stamps (Arabic shaping / RTL) |
//! | [`ocr`] | `Windows.Media.Ocr` + result shaping (line merge, reading order) |
//! | [`color`] | HEX / RGB / HSL, picked-colour history |
//! | [`output`] | PNG / JPG files, clipboard (DIB + PNG), loading images |
//! | [`module`] | shell-thread module: hotkeys + Settings page "Screenshots" |
//!
//! The GPUI side (`app/src/tools/shot.rs`) owns the overlay, editor and pin windows. Flow: the
//! hotkey (shell thread) calls [`request`] → a worker grabs the screen → [`take_pending`] is
//! picked up by the app through `services::open_tool("shot-capture")`.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod annotate;
pub mod capture;
pub mod color;
pub mod module;
pub mod ocr;
pub mod output;
pub mod place;
pub mod select;
pub mod text;

use std::sync::atomic::{AtomicBool, Ordering};

use kinora_shell_core::{services, Module};
use parking_lot::Mutex;

pub use capture::{Frozen, Mode};

/// Settings keys (`shell.json`).
pub mod keys {
    /// Screenshot hotkey (default [`super::DEFAULT_HOTKEY`]).
    pub const HOTKEY: &str = "shot.hotkey";
    /// Colour picker hotkey (default none).
    pub const PICKER_HOTKEY: &str = "shot.pickerHotkey";
    /// After a selection: 0 = open the editor, 1 = copy, 2 = save and copy.
    pub const AFTER: &str = "shot.after";
    /// File format: 0 = PNG, 1 = JPG.
    pub const FORMAT: &str = "shot.format";
    /// JPG quality 50–100 (default 90).
    pub const JPG_QUALITY: &str = "shot.jpgQuality";
    /// Save folder (empty = `Pictures\Kinora Screenshots`).
    pub const FOLDER: &str = "shot.folder";
    /// Magnifier + pixel readout while selecting (default on).
    pub const MAGNIFIER: &str = "shot.magnifier";
    /// OCR language: 0 = automatic (Arabic + English), 1 = Arabic, 2 = English.
    pub const OCR_LANG: &str = "shot.ocrLang";
    /// Copied colour format: 0 = HEX, 1 = RGB, 2 = HSL.
    pub const PICKER_FORMAT: &str = "shot.pickerFormat";
    /// Picked colours, newest first (`#RRGGBB` list).
    pub const COLORS: &str = "shot.colors";
    /// Editor: last annotation colour (`0xRRGGBB` as int).
    pub const PEN_COLOR: &str = "shot.penColor";
    /// Editor: last stroke size index (0..3).
    pub const PEN_SIZE: &str = "shot.penSize";
}

/// Default screenshot hotkey. Win+Shift+S stays with the Windows Snipping Tool.
pub const DEFAULT_HOTKEY: &str = "Win+Shift+A";

/// Settings page title.
pub const PAGE: &str = "Screenshots";

static PENDING: Mutex<Option<Frozen>> = Mutex::new(None);
static BUSY: AtomicBool = AtomicBool::new(false);
static REQUESTED: Mutex<Option<std::time::Instant>> = Mutex::new(None);

/// Freeze the screen after `delay_ms` on a worker thread, then ask the app to show the overlay
/// (`open_tool("shot-capture")`). Ignored while a capture or overlay is already in progress.
pub fn request(mode: Mode, delay_ms: u32) {
    if BUSY.swap(true, Ordering::SeqCst) {
        // A grab nobody picked up for a while (app busy / closed) must not block the hotkey.
        let stale = REQUESTED.lock().is_some_and(|t| t.elapsed().as_secs() > 15) && PENDING.lock().is_some();
        if !stale {
            return;
        }
        PENDING.lock().take();
    }
    *REQUESTED.lock() = Some(std::time::Instant::now());
    let spawned = std::thread::Builder::new().name("kinora-shot-grab".into()).spawn(move || {
        if delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay_ms as u64));
        }
        match capture::grab(mode) {
            Ok(f) => {
                *PENDING.lock() = Some(f);
                services::open_tool("shot-capture");
            }
            Err(e) => {
                BUSY.store(false, Ordering::SeqCst);
                log::warn!("screenshot: {e}");
                services::notify(&kinora_shell_core::tr("Screenshot"), &kinora_shell_core::tr(&e));
            }
        }
    });
    if spawned.is_err() {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// Is a frozen screen waiting for the overlay? (`open_tool("shot-capture")` from a button —
/// the notch, the tray, the hub — has none yet and must call [`request`] first.)
pub fn has_pending() -> bool {
    PENDING.lock().is_some()
}

/// The frozen screen waiting for the overlay (taken once).
pub fn take_pending() -> Option<Frozen> {
    PENDING.lock().take()
}

/// The overlay closed (or could not open): accept new hotkey presses.
pub fn overlay_closed() {
    PENDING.lock().take();
    BUSY.store(false, Ordering::SeqCst);
}

/// Shell-thread modules of this crate (started by the app inside `runtime::spawn_with`).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::ShotModule::default())]
}
