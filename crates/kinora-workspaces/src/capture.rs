//! "Save current layout as…": record every app window (app, launch arguments, title pattern,
//! monitor, normalised position, state, virtual desktop). Read-only: nothing on screen changes.

use std::collections::HashMap;

use kinora_shell_core::shell;

use crate::cmdline::base_name;
use crate::geom;
use crate::matching::{self, file_name, is_code_editor};
use crate::model::{Item, Kind, WinState, Workspace};
use crate::sys::{self, ComGuard, DpiGuard, WinInfo};

/// Explorer's AppUserModelID.
pub const EXPLORER_AUMID: &str = "Microsoft.Windows.Explorer";

fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn is_explorer(w: &WinInfo) -> bool {
    w.app_id.eq_ignore_ascii_case(EXPLORER_AUMID) || file_name(&w.exe) == "explorer.exe"
}

/// An open app window, for "add a running app" and the close-apps list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningApp {
    /// Friendly name.
    pub name: String,
    /// App id.
    pub app_id: String,
    /// Exe path.
    pub exe: String,
    /// A window title.
    pub title: String,
    /// Runs as administrator.
    pub elevated: bool,
}

/// Apps with a window right now (one row per app), front to back.
pub fn running_apps() -> Vec<RunningApp> {
    let _com = ComGuard::new();
    let mut out: Vec<RunningApp> = Vec::new();
    for w in sys::app_windows() {
        if out.iter().any(|a| a.app_id.eq_ignore_ascii_case(&w.app_id)) {
            continue;
        }
        out.push(RunningApp { name: shell::display_name_for(&w.app_id), app_id: w.app_id, exe: w.exe, title: w.title, elevated: w.elevated });
    }
    out
}

/// Item for one window (without monitor / rect, filled by the caller).
fn item_for(w: &WinInfo, explorer: &HashMap<isize, String>, editors: &mut HashMap<String, Vec<String>>) -> Item {
    let mut it = Item { app_id: w.app_id.clone(), exe: w.exe.clone(), title: w.title.clone(), ..Item::default() };
    if is_explorer(w) {
        if let Some(path) = explorer.get(&w.hwnd) {
            it.kind = Kind::Folder;
            it.target = path.clone();
            it.name = base_name(path);
            it.title_pattern = matching::pattern_from_title(&w.title, &w.exe);
            return it;
        }
    }
    if is_code_editor(&w.exe) {
        if let Some(folder) = sys::editor_folder_of(w, editors) {
            it.kind = Kind::Project;
            it.name = base_name(&folder);
            it.target = folder;
            it.title_pattern = matching::pattern_from_title(&w.title, &w.exe);
            return it;
        }
    }
    it.name = shell::display_name_for(&w.app_id);
    if !w.elevated {
        it.args = sys::launch_args(w);
    }
    it.title_pattern = matching::pattern_from_title(&w.title, &w.exe);
    it
}

/// Capture every app window into a new (unsaved, id 0) workspace called `name`.
pub fn capture(name: &str) -> Workspace {
    let _com = ComGuard::new();
    let _dpi = DpiGuard::new();
    let mons = sys::monitors();
    let wins = sys::app_windows();
    let explorer = sys::explorer_folders();
    let desks = sys::desktops(&wins.iter().map(|w| w.hwnd).collect::<Vec<_>>());
    let mut editors = HashMap::new();
    let mut ws = Workspace {
        name: name.to_owned(),
        monitors: mons.iter().map(|(_, s)| s.clone()).collect(),
        created: unix_now(),
        ..Workspace::default()
    };
    for w in &wins {
        let mut it = item_for(w, &explorer, &mut editors);
        let frame = sys::saved_frame(w);
        let mi = if w.minimized { sys::monitor_index(&mons, sys::hwnd(w.hwnd), Some(&frame)) } else { sys::monitor_index(&mons, sys::hwnd(w.hwnd), None) };
        it.monitor = mi;
        if let Some((_, sig)) = mons.get(mi) {
            it.rect = geom::normalize(&frame, &sig.work);
        }
        it.state = if w.minimized {
            WinState::Minimized
        } else if w.maximized {
            WinState::Maximized
        } else {
            WinState::Normal
        };
        it.desktop = desks.get(&w.hwnd).cloned().unwrap_or_default();
        ws.add(it);
    }
    // Focus what the user was working in (the front-most window that is not minimized).
    ws.focus = ws.items.iter().find(|i| i.state != WinState::Minimized).map(|i| i.id);
    ws
}

/// Update the positions / states of an existing workspace's items from their open windows
/// (matched with the restore rules); items without a window are left as they are. Returns how
/// many items were updated.
pub fn update_positions(ws: &mut Workspace) -> usize {
    let _com = ComGuard::new();
    let _dpi = DpiGuard::new();
    let mons = sys::monitors();
    let wins = sys::app_windows();
    let cands: Vec<matching::Cand> =
        wins.iter().map(|w| matching::Cand { hwnd: w.hwnd, app_id: w.app_id.clone(), exe: w.exe.clone(), title: w.title.clone() }).collect();
    let refs: Vec<&Item> = ws.items.iter().collect();
    let got = matching::assign(&refs, &cands, &[]);
    // Replace the saved monitor layout with today's one, remapping items not found on screen.
    let current: Vec<_> = mons.iter().map(|(_, s)| s.clone()).collect();
    let map = crate::monitors::remap(&ws.monitors, &current);
    let mut n = 0;
    for (ii, g) in got.into_iter().enumerate() {
        let it = &mut ws.items[ii];
        match g {
            Some(ci) => {
                let w = &wins[ci];
                let frame = sys::saved_frame(w);
                let mi = sys::monitor_index(&mons, sys::hwnd(w.hwnd), if w.minimized { Some(&frame) } else { None });
                it.monitor = mi;
                if let Some((_, sig)) = mons.get(mi) {
                    it.rect = geom::normalize(&frame, &sig.work);
                }
                it.state = if w.minimized {
                    WinState::Minimized
                } else if w.maximized {
                    WinState::Maximized
                } else {
                    WinState::Normal
                };
                it.title = w.title.clone();
                n += 1;
            }
            None => it.monitor = map.get(it.monitor).copied().unwrap_or(0),
        }
    }
    ws.monitors = current;
    n
}
