//! # kinora-game — Game Mode + per-app profiles
//!
//! Port of FluidWinPlus `src/game/*` (the fixed version) plus app profiles. See
//! `docs/specs/2026-11-26-kinora-shell-design.md`, rules 2–5.
//!
//! | Module | What |
//! |---|---|
//! | [`module`] | the shell-thread [`Module`]: event-driven detection, sessions, profiles, hotkeys, settings page |
//! | [`detect`] | game libraries (Steam, Epic, GOG, Ubisoft, Xbox, EA, Riot…), user lists, full-screen heuristics |
//! | [`boost`] | apply / restore machinery (power plan, priority, DND, hide notch, close apps, timer, optional RAM) |
//! | [`power`] | power-plan resolution + a nesting request stack with watchdog restore |
//! | [`profiles`] | app profile model, storage (`game.profiles`) and matching |
//! | [`intro`] | entrance effect (edge strips on screens the game does not cover, ≤ 1.2 s) |
//! | [`hud`] | click-through HUD (CPU/GPU/RAM/VRAM/FPS); PDH + ETW only while visible, on a worker |
//! | [`fps`] | ETW present counter (administrator only) |
//! | [`api`] | thread-safe status + commands for the GPUI views |
//! | [`lists`] | pure name/path logic (protected processes, list matching, library paths) |
//!
//! Defaults that keep games safe: no RAM trim / standby purge, ABOVE_NORMAL (never HIGH),
//! Windows core / anti-cheat / launchers never touched, nothing drawn over the game's monitor
//! except the HUD the user turns on, no work while a game runs except the exit wait.
//!
//! Events: emits `"game.start"` (payload: exe path), `"game.stop"`, `"shell.hide"` /
//! `"shell.show"` (notch). Provides `services::game_active`; uses `services::set_dnd`,
//! `services::notch_toast`.
//!
//! Settings keys (all `game.*`): `enabled`, `autoDetect`, `detectFullscreen`, `list`,
//! `exclude`, `hotkey` (Ctrl+Alt+G), `introStyle`, `introColor`, `introHex`, `highPriority`,
//! `powerPlan`, `dnd`, `hideShell`, `timer`, `closeApps`, `closeList`, `reopenApps`,
//! `trimRam`, `purgeStandby`, `overlayAuto`, `overlayHotkey` (Ctrl+Shift+O), `overlayCorner`,
//! `overlayLayout`, `overlayOpacity`, `fps`, `summary`, `profiles`, `profilesEnabled`,
//! `lastSession`.
#![cfg(windows)]

pub mod api;
pub mod boost;
pub mod detect;
pub mod fps;
pub mod hud;
pub mod intro;
pub mod lists;
pub mod module;
pub mod power;
pub mod profiles;

use kinora_shell_core::Module;

pub use module::GameModule;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(GameModule::default())]
}
