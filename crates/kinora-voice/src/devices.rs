//! Default-device switching: "next device" hotkeys, up to three pinned favourites per
//! direction with their own hotkeys, and the notch toast naming the new device.
//!
//! Favourites are endpoint ids in `voice.favOutputs` / `voice.favInputs` (string lists, slot
//! order). Switching sets the device as default for all three roles (console, multimedia,
//! communications) through [`policy::set_default_endpoint`].

use kinora_shell_core::{services, settings, tr, trf};

use crate::com::{self, Device, Flow};
use crate::{keys, policy};

/// Pinned favourites per direction.
pub const MAX_FAVOURITES: usize = 3;

/// Settings key of the favourites list.
pub(crate) fn fav_key(flow: Flow) -> &'static str {
    match flow {
        Flow::Output => keys::FAV_OUTPUTS,
        Flow::Input => keys::FAV_INPUTS,
    }
}

/// Pinned endpoint ids (slot order, at most [`MAX_FAVOURITES`]).
pub fn favourites(flow: Flow) -> Vec<String> {
    let mut v = settings::get_list(fav_key(flow));
    v.truncate(MAX_FAVOURITES);
    v
}

/// Pin / unpin `id`. Returns false when pinning but all slots are taken.
pub fn toggle_favourite(flow: Flow, id: &str) -> bool {
    match toggled(&favourites(flow), id, MAX_FAVOURITES) {
        Some(v) => {
            settings::set_list(fav_key(flow), &v);
            crate::bump();
            true
        }
        None => false,
    }
}

/// `list` with `id` removed if present, else appended if there is room (None = full).
pub(crate) fn toggled(list: &[String], id: &str, max: usize) -> Option<Vec<String>> {
    let mut v = list.to_vec();
    if let Some(p) = v.iter().position(|x| x == id) {
        v.remove(p);
        Some(v)
    } else if v.len() < max {
        v.push(id.to_owned());
        Some(v)
    } else {
        None
    }
}

/// Index after `cur` in a list of `n` (first when nothing is default).
pub(crate) fn next_index(cur: Option<usize>, n: usize) -> usize {
    match cur {
        Some(i) if n > 0 => (i + 1) % n,
        _ => 0,
    }
}

/// Hotkey: make the next active device of `flow` the default.
pub(crate) fn cycle(flow: Flow) {
    let list = com::devices(flow);
    if list.is_empty() {
        toast(flow, &tr("No device found"));
        return;
    }
    let cur = list.iter().position(|d| d.default);
    let next = &list[next_index(cur, list.len())];
    switch_to(flow, next);
}

/// Hotkey: switch to favourite `slot` (0-based) of `flow`.
pub(crate) fn favourite(flow: Flow, slot: usize) {
    let favs = favourites(flow);
    let Some(id) = favs.get(slot) else {
        toast(flow, &trf!("No favourite pinned in slot %d", slot + 1));
        return;
    };
    match com::devices(flow).into_iter().find(|d| &d.id == id) {
        Some(d) => switch_to(flow, &d),
        None => toast(flow, &tr("That favourite device is not connected")),
    }
}

fn switch_to(flow: Flow, d: &Device) {
    if !(d.default && d.comm_default) && !policy::set_default_endpoint(&d.id) {
        toast(flow, &tr("Windows refused to switch the device"));
        return;
    }
    crate::bump();
    toast(flow, &d.name);
}

fn toast(flow: Flow, text: &str) {
    if !settings::get_bool(keys::TOAST, true) {
        return;
    }
    let (glyph, title) = match flow {
        Flow::Output => ("\u{E767}", tr("Output device")),
        Flow::Input => ("\u{E720}", tr("Input device")),
    };
    if services::has_notch_toast() {
        services::notch_toast(glyph, &title, text, 0);
    } else {
        services::notify(&title, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn favourites_toggle() {
        let a = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(toggled(&a(&[]), "x", 3), Some(a(&["x"])));
        assert_eq!(toggled(&a(&["x", "y"]), "x", 3), Some(a(&["y"])));
        assert_eq!(toggled(&a(&["x", "y", "z"]), "w", 3), None);
        assert_eq!(toggled(&a(&["x", "y", "z"]), "y", 3), Some(a(&["x", "z"])));
    }

    #[test]
    fn cycling() {
        assert_eq!(next_index(None, 3), 0);
        assert_eq!(next_index(Some(0), 3), 1);
        assert_eq!(next_index(Some(2), 3), 0);
        assert_eq!(next_index(Some(0), 1), 0);
        assert_eq!(next_index(Some(5), 0), 0);
    }
}
