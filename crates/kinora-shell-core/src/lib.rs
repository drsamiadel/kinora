//! # kinora-shell-core
//!
//! The Windows side of Kinora that does not draw app windows: a dedicated **shell thread**
//! (raw Win32 message loop) that hosts feature [`Module`]s, plus the services
//! they share. Port of FluidWinPlus `src/core/*`, trimmed to a PC-enhancement tool (no dock,
//! no taskbar replacement, no glass panels). Most user-facing UI lives in GPUI windows of the
//! app; the only things drawn here are [`gfx::Surface`]s: the notch pill and small top-most
//! overlays (Game Mode HUD, mic-mute indicator).
//!
//! | Module | What it gives you | Thread |
//! |---|---|---|
//! | [`runtime`] | `spawn`, `post`, `defer`, `after`/`every`/`cancel`, `animate`, `emit`/`on`, `quit`, crash safety | `post`/`emit`/`quit`: any; rest: shell |
//! | [`settings`] | `shell.json` store, typed get/set, `subscribe()`, declarative settings pages | any |
//! | [`i18n`] | `tr`, [`trf!`], `rtl`, languages, `lang\<code>[.<module>].txt` | any |
//! | [`hotkeys`] | one `WH_KEYBOARD_LL` hook, `Combo`, `bind`, `listen`, `capture` | `capture`/`is_down`: any; rest: shell |
//! | [`shell`] | window tracker (WinEvents), app ids, activate/launch, installed apps | tracker: shell; helpers: any COM thread |
//! | [`gfx`] | layered Direct2D `Surface` (notch, overlays), `Theme`, text, bitmaps, `Spring`, monitors | shell (`theme`: any) |
//! | [`services`] | cross-module hooks (`notify`, `notch_toast`, `dnd_active`/`set_dnd`, `game_active`, `run_cleaner`, `open_hub`, `open_settings`, `open_tool`) | any |
//! | [`tray`] | notification-area icon: left click → hub, right-click menu from `add_item` | any |
//! | [`watchdog`] | `--watchdog <pid>` process that restores Windows if Kinora dies | – |
//! | [`util`] | data dir, `shell.log`, `open`, system dark/accent, full-screen detection | any |
//!
//! ## Writing a module
//!
//! ```ignore
//! use kinora_shell_core::{runtime::{self, Module}, settings, hotkeys};
//!
//! #[derive(Default)]
//! struct Hello { hk: Option<hotkeys::HotkeyId> }
//! impl Module for Hello {
//!     fn id(&self) -> &'static str { "hello" }
//!     fn start(&mut self) {
//!         settings::page("Hello", "\u{E8BD}", 50, vec![
//!             settings::toggle("hello.enabled", "Say hello", true),
//!             settings::hotkey("hello.hotkey", "Shortcut", "Win+Alt+H"),
//!         ]);
//!         self.hk = Some(hotkeys::bind("hello.hotkey", "Win+Alt+H", || {
//!             kinora_shell_core::services::notify("Hello", "from the shell thread");
//!         }));
//!     }
//!     fn stop(&mut self) { if let Some(id) = self.hk.take() { hotkeys::unbind(id) } }
//! }
//!
//! let shell = runtime::spawn(vec![Box::new(Hello::default())]);
//! // ... later, at app exit:
//! shell.stop();
//! ```
#![warn(missing_docs)]

// Windows-only parts: the Direct2D overlay surfaces, the low-level hotkey hook, the window
// tracker, the notification-area icon and the crash watchdog.
#[cfg(windows)]
pub mod gfx;
#[cfg(windows)]
pub mod hotkeys;
#[cfg(not(windows))]
#[path = "hotkeys_portable.rs"]
pub mod hotkeys;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
pub mod tray;
#[cfg(windows)]
pub mod watchdog;

// Shared by every platform: settings, translations, services and the shell thread.
pub mod i18n;
pub mod services;
pub mod settings;
#[cfg(windows)]
pub mod runtime;
#[cfg(not(windows))]
#[path = "runtime_portable.rs"]
pub mod runtime;
#[cfg(windows)]
pub mod util;
#[cfg(not(windows))]
#[path = "util_portable.rs"]
pub mod util;

pub use i18n::tr;
pub use runtime::{Module, ShellHandle};

/// Re-export of the `windows` crate version this crate is built against, so modules can use
/// the exact same Win32 types (`HWND`, `RECT`, …) without version skew.
#[cfg(windows)]
pub use windows;
