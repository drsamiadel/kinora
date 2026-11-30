//! `workspaces.json` in the data dir: cached load, atomic save, export / import, and the
//! `"workspaces.changed"` event the module listens to (hotkeys, tray, settings page).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use kinora_shell_core::{runtime, util};
use parking_lot::Mutex;

use crate::model::{self, Store, Workspace};

/// App event fired (payload empty) after every save.
pub const CHANGED: &str = "workspaces.changed";

static CACHE: Mutex<Option<Store>> = Mutex::new(None);
static VERSION: AtomicU64 = AtomicU64::new(1);

/// Path of `workspaces.json`.
pub fn path() -> PathBuf {
    util::data_dir().join("workspaces.json")
}

fn read_disk() -> Store {
    match util::read_text(&path()) {
        Some(t) => Store::from_json(&t).unwrap_or_else(|e| {
            util::log(format!("workspaces: workspaces.json unreadable ({e}); keeping a copy and starting empty"));
            let _ = std::fs::copy(path(), path().with_extension("json.bad"));
            Store::default()
        }),
        None => Store::default(),
    }
}

/// The store (cached after the first read).
pub fn load() -> Store {
    let mut c = CACHE.lock();
    if c.is_none() {
        *c = Some(read_disk());
    }
    c.clone().unwrap_or_default()
}

/// Bumped on every save (views poll it).
pub fn version() -> u64 {
    VERSION.load(Ordering::SeqCst)
}

/// Save the whole store.
pub fn save(s: &Store) {
    let mut s = s.clone();
    s.version = model::VERSION;
    if let Err(e) = util::write_atomic(&path(), s.to_json().as_bytes()) {
        util::log(format!("workspaces: could not save ({e})"));
    }
    *CACHE.lock() = Some(s);
    VERSION.fetch_add(1, Ordering::SeqCst);
    runtime::emit(CHANGED, "");
}

/// Load, change, save.
pub fn update<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut s = load();
    let r = f(&mut s);
    save(&s);
    r
}

/// One workspace.
pub fn get(id: u64) -> Option<Workspace> {
    load().get(id).cloned()
}

/// Name of a workspace (used by settings visibility predicates; any thread).
pub fn name_of(id: u64) -> Option<String> {
    let cached = CACHE.lock().as_ref().map(|s| s.get(id).map(|w| w.name.clone()));
    match cached {
        Some(v) => v,
        None => get(id).map(|w| w.name),
    }
}

/// Insert or replace a workspace (new ones get an id when `ws.id == 0`); returns its id.
pub fn put(mut ws: Workspace) -> u64 {
    update(|s| {
        if ws.id == 0 {
            ws.id = s.next_id();
        }
        let id = ws.id;
        match s.workspaces.iter_mut().find(|w| w.id == id) {
            Some(w) => *w = ws,
            None => s.workspaces.push(ws),
        }
        id
    })
}

/// Delete a workspace.
pub fn delete(id: u64) {
    update(|s| s.workspaces.retain(|w| w.id != id));
}

/// Move a workspace up (`-1`) or down (`+1`) in the list.
pub fn shift(id: u64, by: i32) {
    update(|s| {
        if let Some(i) = s.workspaces.iter().position(|w| w.id == id) {
            let j = (i as i32 + by).clamp(0, s.workspaces.len() as i32 - 1) as usize;
            s.workspaces.swap(i, j);
        }
    });
}

/// A name not used yet (`"Development"`, `"Development 2"`…).
pub fn unique_name(base: &str) -> String {
    let s = load();
    let taken = |n: &str| s.workspaces.iter().any(|w| w.name.eq_ignore_ascii_case(n));
    if !taken(base) {
        return base.to_owned();
    }
    (2..).map(|i| format!("{base} {i}")).find(|n| !taken(n)).unwrap_or_else(|| base.to_owned())
}

/// Write one workspace to a file.
pub fn export_to(id: u64, file: &Path) -> Result<(), String> {
    let ws = get(id).ok_or_else(|| "no such workspace".to_string())?;
    std::fs::write(file, model::export_json(&ws)).map_err(|e| e.to_string())
}

/// Read a workspace file and add it (new id, unique name); returns the new id.
pub fn import_from(file: &Path) -> Result<u64, String> {
    let text = util::read_text(file).ok_or_else(|| "the file could not be read".to_string())?;
    let mut ws = model::import_json(&text)?;
    ws.id = 0;
    ws.name = unique_name(if ws.name.trim().is_empty() { "Workspace" } else { ws.name.trim() });
    Ok(put(ws))
}
