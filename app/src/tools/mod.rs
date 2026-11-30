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
pub mod audio;
pub mod automations;
pub mod clean;
pub mod clipboard;
pub mod compress;
pub mod devtools;
pub mod diskmap;
pub mod downloads;
pub mod explorer_menu;
pub mod eyecare;
pub mod game;
pub mod health;
pub mod images;
pub mod network;
pub mod notes;
pub mod organizer;
pub mod pdf;
pub mod pdftools;
pub mod prayer;
pub mod processes;
pub mod profiles;
pub mod quran;
pub mod rename;
pub mod screentime;
pub mod share;
pub mod search;
pub mod shot;
pub mod snippets;
pub mod startup;
pub mod tweaks;
pub mod uninstall;
pub mod wintools;
pub mod workspaces;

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
pub fn all() -> Vec<(ToolInfo, ViewFn)> {
    vec![
        (game::INFO, game::view),
        (profiles::INFO, profiles::view),
        (startup::INFO, startup::view),
        (processes::INFO, processes::view),
        (network::INFO, network::view),
        (health::INFO, health::view),
        (tweaks::INFO, tweaks::view),
        (clean::INFO, clean::view),
        (diskmap::INFO, diskmap::view),
        (uninstall::INFO, uninstall::view),
        (clipboard::INFO, clipboard::view),
        (search::INFO, search::view),
        (shot::INFO, shot::view),
        (share::INFO, share::view),
        (downloads::INFO, downloads::view),
        (snippets::INFO, snippets::view),
        (automations::INFO, automations::view),
        (wintools::INFO, wintools::view),
        (pdf::INFO, pdf::view),
        (ai::INFO, ai::view),
        (pdftools::INFO, pdftools::view),
        (archives::INFO, archives::view),
        (images::INFO, images::view),
        (compress::INFO, compress::view),
        (workspaces::INFO, workspaces::view),
        (screentime::INFO, screentime::view),
        (eyecare::INFO, eyecare::view),
        (rename::INFO, rename::view),
        (organizer::INFO, organizer::view),
        (explorer_menu::INFO, explorer_menu::view),
        (quran::INFO, quran::view),
        (prayer::INFO, prayer::view),
        (notes::INFO, notes::view),
        (audio::INFO, audio::view),
        (devtools::INFO, devtools::view),
    ]
}
