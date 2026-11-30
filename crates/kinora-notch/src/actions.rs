//! Quick actions: things the notch can start (play the Quran, take a screenshot, record, open a
//! timer, the tasbeeh counter, a quick note, clipboard history, quick search, prayer times,
//! toggle Game Mode, mute the microphone, the Focus panel). The home page shows them as a grid panel (the
//! "apps" button) and pins up to three on a small rail beside the clock.
//!
//! Settings: `notch.actions` (ordered list of the ids shown in the menu, see
//! [`crate::logic::QA_IDS`]) and `notch.actions.rail` (up to three pinned ids). Both are edited
//! in the notch itself (Settings → Notch → Quick actions → Edit…).

use std::cell::Cell;

use kinora_shell_core::{runtime, services, settings, tr};

use crate::logic::{clean_actions, clean_rail, QA_IDS, QA_RAIL_DEFAULT};
use crate::timer::{self, Mode};
use crate::view::*;

/// Settings key: actions shown in the menu, in order.
pub const KEY_LIST: &str = "notch.actions";
/// Settings key: actions pinned to the side rail.
pub const KEY_RAIL: &str = "notch.actions.rail";

thread_local! {
    static MIC_MUTED: Cell<bool> = const { Cell::new(false) };
}

/// Remember the microphone state (from `"voice.micmute"`) for the Mic tile.
pub fn set_mic_muted(m: bool) {
    MIC_MUTED.with(|x| x.set(m));
}

/// Actions shown in the menu, in order.
pub fn shown() -> Vec<&'static str> {
    if settings::has(KEY_LIST) {
        clean_actions(&settings::get_list(KEY_LIST))
    } else {
        QA_IDS.to_vec()
    }
}

/// Actions pinned to the rail.
pub fn rail() -> Vec<&'static str> {
    if settings::has(KEY_RAIL) {
        clean_rail(&settings::get_list(KEY_RAIL))
    } else {
        QA_RAIL_DEFAULT.to_vec()
    }
}

/// Save the menu list.
pub fn save_shown(v: &[&'static str]) {
    settings::set_list(KEY_LIST, v);
}

/// Save the rail.
pub fn save_rail(v: &[&'static str]) {
    settings::set_list(KEY_RAIL, v);
}

/// Write the defaults once, so Settings shows real counts.
pub fn ensure_defaults() {
    if !settings::has(KEY_LIST) {
        save_shown(&QA_IDS);
    }
    if !settings::has(KEY_RAIL) {
        save_rail(&QA_RAIL_DEFAULT);
    }
}

/// How a tile looks right now.
pub struct Look {
    /// Icon-font glyph.
    pub glyph: &'static str,
    /// Label (translated).
    pub label: String,
    /// Lit (playing, on, muted…).
    pub on: bool,
    /// Lit in red (a warning state, e.g. microphone muted) instead of the accent.
    pub warn: bool,
}

/// The English name of an action (settings / editor).
pub fn name(id: &str) -> &'static str {
    match id {
        "quran" => "Play Quran",
        "screenshot" => "Screenshot",
        "record" => "Record screen",
        "timer" => "Timer",
        "tasbeeh" => "Tasbeeh",
        "note" => "Quick note",
        "clipboard" => "Clipboard",
        "search" => "Quick search",
        "prayer" => "Prayer times",
        "game" => "Game Mode",
        "mic" => "Mute microphone",
        "listen" => "Listen to a video",
        "focus" => "Focus",
        "assistant" => "Ask Kinora",
        _ => "",
    }
}

/// Default glyph of an action.
pub fn glyph(id: &str) -> &'static str {
    match id {
        "quran" => "\u{E736}",
        "screenshot" => "\u{E722}",
        "record" => "\u{E7C8}",
        "timer" => timer::glyph_for(Mode::Timer),
        "tasbeeh" => "\u{E8EF}",
        "note" => "\u{E70B}",
        "clipboard" => "\u{E77F}",
        "search" => "\u{E721}",
        "prayer" => crate::faith::MOON,
        "game" => "\u{E7FC}",
        "mic" => "\u{E720}",
        "listen" => "\u{E7F6}",
        "focus" => crate::focus::GLYPH,
        "assistant" => crate::assistant::GLYPH,
        _ => "\u{E712}",
    }
}

/// Live look of an action.
pub fn look(id: &str) -> Look {
    let mut l = Look { glyph: glyph(id), label: tr(name(id)), on: false, warn: false };
    match id {
        "quran" if crate::quran::is_playing() => {
            l.label = tr("Pause Quran");
            l.on = true;
        }
        "timer" => l.on = timer::live().is_some_and(|t| t.running),
        "game" => l.on = services::game_active(),
        "focus" => l.on = crate::focus::active(),
        "mic" if MIC_MUTED.with(Cell::get) => {
            l.glyph = "\u{F781}";
            l.label = tr("Unmute microphone");
            l.on = true;
            l.warn = true;
        }
        _ => {}
    }
    l
}

/// Collapse the notch, then run `f` once it is out of the way (screenshots must not show the
/// open card; popups should not open under it).
fn after_collapse(c: &mut Ctl, ms: u32, f: impl FnOnce() + 'static) {
    c.run(|n, c| n.collapse(c));
    runtime::after(ms, f);
}

/// Run an action.
pub fn run(id: &str, c: &mut Ctl) {
    match id {
        "quran" => {
            if crate::quran::is_playing() {
                crate::quran::cmd("pause");
            } else {
                // Resumes where the user stopped (or the saved position).
                crate::quran::cmd("play");
                c.select(Act::Quran);
                c.run(|n, c| n.collapse(c));
            }
        }
        "screenshot" => after_collapse(c, 380, || services::open_tool("shot-capture")),
        "record" => crate::record::open(c),
        "timer" => match timer::live() {
            Some(l) => timer::open(c, l.mode),
            None => timer::open(c, Mode::Timer),
        },
        "tasbeeh" => c.run(|n, c| n.acts.faith.open_tasbeeh(c)),
        "note" => crate::note::open(c),
        "listen" => crate::listen::open(c),
        "focus" => crate::home::open_focus(c),
        "assistant" => crate::assistant::open(c),
        "clipboard" => after_collapse(c, 60, || services::open_tool("clipboard-popup")),
        "search" => after_collapse(c, 60, || services::open_tool("search-popup")),
        "prayer" => c.run(|n, c| n.acts.faith.open_menu(c)),
        "game" => {
            kinora_game::api::toggle_game_mode();
            c.run(|n, c| n.collapse(c));
        }
        "mic" => {
            kinora_voice::toggle_mute();
            c.redraw();
        }
        _ => {}
    }
}

/// Play surah `n` from its start.
pub fn play_surah(n: u16, c: &mut Ctl) {
    crate::quran::cmd(format!("play:{n}"));
    c.select(Act::Quran);
    c.run(|n, c| n.collapse(c));
}
