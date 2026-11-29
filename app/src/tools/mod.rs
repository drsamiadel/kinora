//! Tool views shown in the hub window's sidebar.
//!
//! Contract for every tool file `app/src/tools/<id>.rs`:
//! - `pub const INFO: ToolInfo` — id, English title (translated with `kinora_shell_core::tr` at
//!   render time), SVG icon name from `assets/icons/` (add new icons there + to the `embed!` list in
//!   main.rs), sidebar group.
//! - `pub fn view(window: &mut Window, cx: &mut App) -> AnyView` — builds the tool's root view
//!   (an `Entity<T: Render>` converted with `.into()`); called once when the tool is first opened.
//! Tool logic lives in the matching crate (`kinora-game`, `kinora-clean`, ...); views only render
//! state and send commands (settings, `kinora_shell_core::runtime::post`, crate APIs).
use gpui::*;

pub mod ai;
pub mod archives;
#[cfg(windows)]
pub mod audio;
#[cfg(windows)]
pub mod automations;
#[cfg(windows)]
pub mod clean;
#[cfg(windows)]
pub mod clipboard;
pub mod compress;
#[cfg(windows)]
pub mod devtools;
#[cfg(windows)]
pub mod diskmap;
pub mod downloads;
#[cfg(windows)]
pub mod explorer_menu;
#[cfg(windows)]
pub mod eyecare;
#[cfg(windows)]
pub mod game;
#[cfg(windows)]
pub mod health;
pub mod images;
#[cfg(windows)]
pub mod network;
pub mod notes;
pub mod organizer;
pub mod pdf;
pub mod pdftools;
pub mod prayer;
#[cfg(windows)]
pub mod processes;
#[cfg(windows)]
pub mod profiles;
pub mod quran;
pub mod rename;
#[cfg(windows)]
pub mod screentime;
pub mod share;
#[cfg(windows)]
pub mod search;
#[cfg(windows)]
pub mod shot;
#[cfg(windows)]
pub mod snippets;
#[cfg(windows)]
pub mod startup;
#[cfg(windows)]
pub mod tweaks;
#[cfg(windows)]
pub mod uninstall;
#[cfg(windows)]
pub mod wintools;
#[cfg(windows)]
pub mod workspaces;

// Helpers shared by the pages (every platform).
pub mod ui_input;
pub mod ui_query;
pub mod ui_rows;

/// Sidebar metadata for a tool.
#[derive(Clone, Copy)]
pub struct ToolInfo {
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub group: Group,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Group { Media, Performance, Cleaning, Productivity, Wellbeing, Audio, Developer }

pub type ViewFn = fn(&mut Window, &mut App) -> AnyView;

/// Every tool, in sidebar order. Recorder and audio studio are added by the hub itself.
/// Every tool page of this platform (the macOS build has the cross-platform ones only).
pub fn all() -> Vec<(ToolInfo, ViewFn)> {
    vec![
        #[cfg(windows)]
        (game::INFO, game::view),
        #[cfg(windows)]
        (profiles::INFO, profiles::view),
        #[cfg(windows)]
        (startup::INFO, startup::view),
        #[cfg(windows)]
        (processes::INFO, processes::view),
        #[cfg(windows)]
        (network::INFO, network::view),
        #[cfg(windows)]
        (health::INFO, health::view),
        #[cfg(windows)]
        (tweaks::INFO, tweaks::view),
        #[cfg(windows)]
        (clean::INFO, clean::view),
        #[cfg(windows)]
        (diskmap::INFO, diskmap::view),
        #[cfg(windows)]
        (uninstall::INFO, uninstall::view),
        #[cfg(windows)]
        (clipboard::INFO, clipboard::view),
        #[cfg(windows)]
        (search::INFO, search::view),
        #[cfg(windows)]
        (shot::INFO, shot::view),
        (share::INFO, share::view),
        (downloads::INFO, downloads::view),
        #[cfg(windows)]
        (snippets::INFO, snippets::view),
        #[cfg(windows)]
        (automations::INFO, automations::view),
        #[cfg(windows)]
        (wintools::INFO, wintools::view),
        (pdf::INFO, pdf::view),
        (ai::INFO, ai::view),
        (pdftools::INFO, pdftools::view),
        (archives::INFO, archives::view),
        (images::INFO, images::view),
        (compress::INFO, compress::view),
        #[cfg(windows)]
        (workspaces::INFO, workspaces::view),
        #[cfg(windows)]
        (screentime::INFO, screentime::view),
        #[cfg(windows)]
        (eyecare::INFO, eyecare::view),
        (rename::INFO, rename::view),
        (organizer::INFO, organizer::view),
        #[cfg(windows)]
        (explorer_menu::INFO, explorer_menu::view),
        (quran::INFO, quran::view),
        (prayer::INFO, prayer::view),
        (notes::INFO, notes::view),
        #[cfg(windows)]
        (audio::INFO, audio::view),
        #[cfg(windows)]
        (devtools::INFO, devtools::view),
    ]
}
