//! Focus tools in the notch: the browser extension's anti-doomscrolling settings
//! (`browser.*`, owned by `kinora-bridge`, Settings → Browser) as quick on / off switches, and a
//! Pomodoro focus session that blocks the distracting sites while it runs.
//!
//! Writes go through [`settings::set_bool`], so the bridge's `on_setting` hook bumps the config
//! revision and the extension picks the change up live. The panel itself is drawn by
//! [`crate::home`] (`Panel::Focus`).

use kinora_bridge::config::{self as bridge, keys};
use kinora_shell_core::{services, settings, tr, trf};

use crate::logic::{group_state, group_toggle, GroupState};
use crate::timer::{self, LiveInfo, Mode};
use crate::view::Ctl;

/// Glyph of the Focus action and panel (shield).
pub const GLYPH: &str = "\u{EA18}";
/// Settings page of the extension's options (`kinora_bridge::module::PAGE`).
pub const PAGE: &str = kinora_bridge::module::PAGE;

/// A switch of the Focus panel: one or more `browser.*` keys shown as one.
pub struct Row {
    /// English title.
    pub title: &'static str,
    /// Icon-font glyph.
    pub glyph: &'static str,
    /// Settings keys written together.
    pub keys: &'static [&'static str],
}

/// The switches, in panel order.
pub const ROWS: [Row; 6] = [
    Row { title: "Hide Shorts & Reels", glyph: "\u{E714}", keys: &[keys::YT_SHORTS, keys::IG_REELS, keys::FB_REELS] },
    Row { title: "Hide feeds & recommendations", glyph: "\u{E8FD}", keys: &[keys::YT_RECS, keys::IG_FEED, keys::FB_FEED] },
    Row { title: "Pause before distracting sites", glyph: "\u{E769}", keys: &[keys::PAUSE] },
    Row { title: "Scroll brake", glyph: "\u{E74B}", keys: &[keys::SCROLL_BRAKE] },
    Row { title: "Grayscale on distracting sites", glyph: "\u{E790}", keys: &[keys::GRAYSCALE] },
    Row { title: "Daily time limits", glyph: "\u{E823}", keys: &[keys::LIMITS] },
];

fn values(r: &Row) -> Vec<bool> {
    r.keys.iter().map(|k| settings::get_bool(k, false)).collect()
}

/// State of switch `i`.
pub fn state(i: usize) -> GroupState {
    ROWS.get(i).map_or(GroupState::Off, |r| group_state(&values(r)))
}

/// Flip switch `i` (a partly-on group turns fully on).
pub fn toggle(i: usize) {
    let Some(r) = ROWS.get(i) else { return };
    for (k, on) in group_toggle(r.keys, &values(r)) {
        settings::set_bool(k, on);
    }
}

/// Second line of switch `i`.
pub fn subtitle(i: usize) -> String {
    let partly = state(i) == GroupState::Partly;
    let s = match i {
        0 | 1 => "YouTube, Instagram, Facebook".to_owned(),
        2 => {
            let secs = settings::get_num(keys::PAUSE_SECONDS, 5.0).clamp(3.0, 30.0).round() as i32;
            trf!("A %d s breather before the site opens", secs)
        }
        3 => {
            let n = settings::get_num(keys::SCROLL_SCREENS, 20.0).clamp(5.0, 100.0).round() as i32;
            trf!("Asks after %d screens of a feed", n)
        }
        4 => tr("Takes the colour out of the feeds"),
        5 => limits_text(),
        _ => String::new(),
    };
    if partly {
        trf!("Partly on · %ls", s)
    } else {
        s
    }
}

/// "youtube.com 60 min, instagram.com 30 min" (or where to set them).
fn limits_text() -> String {
    let list = bridge::parse_limits(&settings::get_str(keys::LIMIT_LIST, bridge::DEFAULT_LIMITS));
    if list.is_empty() {
        return tr("Set the sites in Settings → Browser");
    }
    let mut parts: Vec<String> = list.iter().take(3).map(|(site, m)| format!("{site} {}", trf!("%d min", m))).collect();
    if list.len() > 3 {
        parts.push(trf!("+%d more", list.len() - 3));
    }
    parts.join(", ")
}

/// The Pomodoro in progress (running or paused), if any.
pub fn session() -> Option<LiveInfo> {
    timer::live().filter(|l| l.mode == Mode::Pomo)
}

/// Lit when a switch is (partly) on or a focus session is in progress.
pub fn active() -> bool {
    session().is_some() || (0..ROWS.len()).any(|i| state(i) != GroupState::Off)
}

/// Can the notch start a session (Settings → Notch → Timer on)?
pub fn timer_on() -> bool {
    settings::get_bool("notch.timer", true)
}

/// Second line of the session row.
pub fn session_text() -> String {
    if !timer_on() {
        return tr("Turn the notch timer on in Settings → Notch");
    }
    match (session(), timer::live()) {
        (Some(l), _) if !l.running => trf!("Paused · %ls left", l.text),
        (Some(l), _) if l.focus => trf!("Focus · %ls left · distracting sites blocked", l.text),
        (Some(l), _) => trf!("Break · %ls left", l.text),
        (None, Some(_)) => tr("Replaces the timer in progress"),
        (None, None) => {
            let work = settings::get_num("notch.pomodoro.work", 25.0).clamp(1.0, 180.0) as i32;
            trf!("%d min Pomodoro, distracting sites blocked", work)
        }
    }
}

/// Start a focus session and make the extension block the distracting sites during it.
pub fn start_session(c: &mut Ctl) {
    if !timer_on() {
        services::open_settings("Notch");
        return;
    }
    settings::set_bool(keys::FOCUS_POMODORO, true);
    timer::start_focus(c);
}

/// End the session in progress.
pub fn end_session(c: &mut Ctl) {
    if session().is_some() {
        timer::end(c);
    }
}

/// Is the Kinora host registered with Chrome / Edge (Settings → Browser → Connect)?
pub fn connected() -> bool {
    kinora_bridge::register::is_connected()
}

/// Open Settings → Browser.
pub fn open_settings() {
    services::open_settings(PAGE);
}
