//! What the Workspaces view (and the module) call. Functions marked *blocking* touch COM /
//! enumerate windows: call them from a background task, never on the GPUI main thread.

use kinora_shell_core::{settings, shell, tr, util};
use windows::Win32::UI::Shell::{FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};

pub use crate::capture::RunningApp;
pub use crate::restore::{
    cancel, clear_progress, confirm_close, is_running, pending_close, progress, restore, version as progress_version, CloseApp, PendingClose, Problem,
    ProblemKind, Progress, Source,
};

use crate::capture::{self, EXPLORER_AUMID};
use crate::cmdline::base_name;
use crate::geom::Preset;
use crate::matching::{file_name, is_browser};
use crate::model::{Item, Kind, Workspace};
use crate::sys::{self, ComGuard};
use crate::templates::{self, Resolved, Target};
use crate::{monitors, store};

/// Settings key: id of the workspace restored when Kinora starts with Windows ("" = none).
pub const KEY_STARTUP: &str = "workspaces.startup";
/// Settings key: seconds to wait after sign-in before that restore (default 10).
pub const KEY_STARTUP_DELAY: &str = "workspaces.startupDelay";
/// Settings key: list workspaces in the tray menu (default true).
pub const KEY_TRAY: &str = "workspaces.tray";
/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Workspaces";

/// Settings key of a workspace's shortcut.
pub fn hotkey_key(id: u64) -> String {
    format!("workspaces.hotkey.{id}")
}

/// A workspace's shortcut text ("" = none).
pub fn hotkey(id: u64) -> String {
    settings::get_str(&hotkey_key(id), "")
}

/// Id of the workspace restored at startup (0 = none).
pub fn startup_id() -> u64 {
    settings::get_str(KEY_STARTUP, "").trim().parse().unwrap_or(0)
}

/// Choose the workspace restored at startup (0 = none).
pub fn set_startup(id: u64) {
    settings::set_str(KEY_STARTUP, &if id == 0 { String::new() } else { id.to_string() });
}

/// Every workspace, in display order.
pub fn list() -> Vec<Workspace> {
    store::load().workspaces
}

/// One workspace.
pub fn get(id: u64) -> Option<Workspace> {
    store::get(id)
}

/// Save (insert or replace) a workspace; returns its id.
pub fn save(ws: Workspace) -> u64 {
    store::put(ws)
}

/// Delete a workspace and its shortcut / startup choice.
pub fn delete(id: u64) {
    store::delete(id);
    settings::remove(&hotkey_key(id));
    if startup_id() == id {
        set_startup(0);
    }
}

/// Move a workspace up / down.
pub fn shift(id: u64, by: i32) {
    store::shift(id, by)
}

/// Store version (changes on every save).
pub fn version() -> u64 {
    store::version()
}

/// A name not used yet.
pub fn unique_name(base: &str) -> String {
    store::unique_name(base)
}

/// *Blocking.* Record the current layout (not saved).
pub fn capture(name: &str) -> Workspace {
    capture::capture(name)
}

/// *Blocking.* Re-read the positions of `ws`'s items from their open windows.
pub fn update_positions(ws: &mut Workspace) -> usize {
    capture::update_positions(ws)
}

/// *Blocking.* Apps with a window now.
pub fn running_apps() -> Vec<RunningApp> {
    capture::running_apps()
}

/// Export one workspace to a file.
pub fn export_to(id: u64, file: &std::path::Path) -> Result<(), String> {
    store::export_to(id, file)
}

/// Import a workspace file; returns the new id.
pub fn import_from(file: &std::path::Path) -> Result<u64, String> {
    store::import_from(file)
}

// ---- templates ------------------------------------------------------------------------------------

fn known_folder(name: &str) -> Option<String> {
    let id = match name {
        "Documents" => &FOLDERID_Documents,
        "Pictures" => &FOLDERID_Pictures,
        "Downloads" => &FOLDERID_Downloads,
        _ => return None,
    };
    let p = unsafe { SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None) }.ok()?;
    let s = unsafe { p.to_string() }.unwrap_or_default();
    unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _)) };
    (!s.is_empty()).then_some(s)
}

fn from_entry(a: shell::AppEntry) -> Resolved {
    if a.app_id.contains('\\') {
        Resolved { name: a.name, kind: Kind::App, app_id: a.app_id, exe: a.icon_path, target: String::new() }
    } else {
        Resolved { name: a.name, kind: Kind::App, app_id: a.app_id, exe: String::new(), target: String::new() }
    }
}

/// The default browser as a template / website app.
fn browser() -> Option<Resolved> {
    if let Some(exe) = sys::default_browser() {
        let app_id = util::lower(&exe);
        return Some(Resolved { name: shell::display_name_for(&app_id), kind: Kind::App, app_id, exe, target: String::new() });
    }
    sys::find_installed(&["msedge.exe", "chrome.exe", "firefox.exe", "brave.exe"], &["MSEdge"], &["Microsoft Edge", "Google Chrome", "Firefox"]).map(from_entry)
}

/// *Blocking.* Resolve a template slot on this PC.
pub fn resolve(t: &Target) -> Option<Resolved> {
    match t {
        Target::Browser => browser(),
        Target::Folder(f) => {
            let path = known_folder(f)?;
            Some(Resolved { name: shell::display_name_for(&path), kind: Kind::Folder, app_id: EXPLORER_AUMID.into(), exe: String::new(), target: path })
        }
        Target::App { exes, aumids, names } => sys::find_installed(exes, aumids, names).map(from_entry),
    }
}

/// *Blocking.* Create and save a workspace from a built-in template. Returns its id and the
/// (English) labels of apps that are not installed.
pub fn create_from_template(key: &str) -> Option<(u64, Vec<&'static str>)> {
    let t = templates::find(key)?;
    let _com = ComGuard::new();
    let _dpi = sys::DpiGuard::new();
    let mons: Vec<_> = sys::monitors().into_iter().map(|(_, s)| s).collect();
    let (mut ws, missing) = templates::instantiate(t, &unique_name(&tr(t.name)), &mons, &resolve);
    ws.created = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    Some((save(ws), missing))
}

// ---- items added by hand --------------------------------------------------------------------------

/// Item for a running app.
pub fn app_item(a: &RunningApp) -> Item {
    Item {
        kind: Kind::App,
        name: a.name.clone(),
        app_id: a.app_id.clone(),
        exe: a.exe.clone(),
        title: a.title.clone(),
        title_pattern: crate::matching::pattern_from_title(&a.title, &a.exe),
        rect: Preset::Center.rect(),
        ..Item::default()
    }
}

/// *Blocking.* Item for an exe / shortcut the user picked.
pub fn exe_item(path: &str) -> Item {
    let _com = ComGuard::new();
    let app_id = util::lower(path);
    Item { kind: Kind::App, name: shell::display_name_for(&app_id), app_id, exe: path.to_owned(), rect: Preset::Center.rect(), ..Item::default() }
}

/// *Blocking.* Item for a folder in File Explorer.
pub fn folder_item(path: &str) -> Item {
    let _com = ComGuard::new();
    let name = shell::display_name_for(path);
    let name = if name.is_empty() { base_name(path) } else { name };
    Item {
        kind: Kind::Folder,
        title_pattern: format!("{name}*"),
        name,
        app_id: EXPLORER_AUMID.into(),
        target: path.to_owned(),
        rect: Preset::Center.rect(),
        ..Item::default()
    }
}

/// *Blocking.* Item for a VS Code project folder (`None` when no VS Code family editor is
/// installed).
pub fn project_item(path: &str) -> Option<Item> {
    let _com = ComGuard::new();
    let r = resolve(&Target::App { exes: &["code.exe", "cursor.exe", "code - insiders.exe", "windsurf.exe", "vscodium.exe"], aumids: &[], names: &[] })?;
    let name = base_name(path);
    Some(Item {
        kind: Kind::Project,
        title_pattern: format!("*{name} - *"),
        name,
        app_id: r.app_id,
        exe: r.exe,
        target: path.to_owned(),
        rect: Preset::Full.rect(),
        state: crate::model::WinState::Maximized,
        ..Item::default()
    })
}

/// *Blocking.* Item for a website, opened in the default browser (whose window is placed).
pub fn url_item(url: &str) -> Item {
    let _com = ComGuard::new();
    let mut url = url.trim().to_owned();
    if !url.contains("://") {
        url = format!("https://{url}");
    }
    let host = url.split("://").nth(1).unwrap_or(&url).split(['/', '?', '#']).next().unwrap_or("").to_owned();
    let mut it = Item { kind: Kind::Url, name: if host.is_empty() { url.clone() } else { host }, target: url, rect: Preset::Center.rect(), ..Item::default() };
    if let Some(b) = browser() {
        it.app_id = b.app_id;
        it.exe = b.exe;
    }
    it
}

/// Is this item's app a web browser? (for hints in the view)
pub fn item_is_browser(it: &Item) -> bool {
    is_browser(&it.exe) || is_browser(&it.app_id)
}

/// Short monitor description: `"Monitor 2 · 1920×1080"` (+ " · main").
pub fn monitor_label(ws: &Workspace, idx: usize) -> String {
    match ws.monitors.get(idx) {
        Some(m) => {
            let (w, h) = m.resolution();
            let mut s = format!("{} {} · {w}×{h}", tr("Monitor"), idx + 1);
            if m.primary {
                s.push_str(&format!(" · {}", tr("main")));
            }
            s
        }
        None => format!("{} {}", tr("Monitor"), idx + 1),
    }
}

/// *Blocking.* Would this workspace land on other monitors than it was saved on?
pub fn monitors_changed(ws: &Workspace) -> bool {
    let _dpi = sys::DpiGuard::new();
    let cur: Vec<_> = sys::monitors().into_iter().map(|(_, s)| s).collect();
    !ws.monitors.is_empty() && !monitors::same_layout(&ws.monitors, &cur)
}

/// Exe file name of an item's app (for display).
pub fn exe_name(it: &Item) -> String {
    if !it.exe.is_empty() {
        file_name(&it.exe)
    } else if it.app_id.contains('\\') {
        file_name(&it.app_id)
    } else {
        String::new()
    }
}
