//! Clipboard history (port of FluidWinPlus `src/center/clipboard.cpp`).
//!
//! A clipboard-format listener on the shell thread keeps the last N copies: text (with its
//! HTML / RTF formats), images (saved as PNG in `<data dir>\clipboard\`) and file lists.
//! Items can be pinned (always kept), searched and filtered; texts get "smart" actions (URL,
//! colour, e-mail, phone, path). Content flagged by password managers
//! (`ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory` = 0,
//! `Clipboard Viewer Ignore`) is never recorded.
//!
//! Thread rules: reading ([`items`], [`visible`], [`revision`]) works on any thread; actions
//! ([`paste`], [`copy`], [`toggle_pin`], [`remove`], [`clear_unpinned`]) can be called from
//! any thread and do their Win32 work on the shell thread.
//!
//! The popup (`services::open_tool(`[`POPUP_TOOL`]`)`) is opened by the `clipboard.hotkey`
//! binding. Settings keys: `clipboard.enabled`, `clipboard.hotkey` (`Win+V`),
//! `clipboard.replaceWinV` (false keeps Windows' own clipboard on Win+V), `clipboard.max`,
//! `clipboard.images`, `clipboard.files`, `clipboard.persist`, `clipboard.autoPaste`,
//! `clipboard.plain`, `clipboard.ignorePasswords`.

pub mod smart;
mod win;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use kinora_shell_core::{hotkeys, runtime, services, settings, tr, trf, util, Module};

pub use smart::{detect, Smart};
pub use win::set_text;

/// `services::open_tool` id of the clipboard quick picker.
pub const POPUP_TOOL: &str = "clipboard-popup";
/// `services::open_tool` id of the full clipboard tool view.
pub const TOOL: &str = "clipboard";

/// What an item holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ItemKind {
    /// Text (maybe with HTML / RTF).
    #[default]
    Text,
    /// Image stored as a PNG file.
    Image,
    /// File list (paths separated by `\n` in `text`).
    Files,
}

/// One history entry. Items are shared as `Arc<Item>` and replaced, never mutated in place.
#[derive(Clone, Debug, Default)]
pub struct Item {
    /// Session-unique id (address items with it; indexes change).
    pub id: u64,
    /// Kind.
    pub kind: ItemKind,
    /// Text, or file paths separated by `\n`.
    pub text: String,
    /// `HTML Format` payload (UTF-8), may be empty.
    pub html: String,
    /// `Rich Text Format` payload, may be empty.
    pub rtf: String,
    /// PNG file name in [`dir`] (images).
    pub image: String,
    /// Image width (px).
    pub width: u32,
    /// Image height (px).
    pub height: u32,
    /// Pinned items are always kept and listed first.
    pub pinned: bool,
    /// Unix time of the (last) copy.
    pub time: i64,
    /// Content hash (dedupe).
    pub hash: u64,
    /// Exe path of the app that copied it (may be empty).
    pub source: String,
}

impl Item {
    /// Has HTML or RTF besides the plain text.
    pub fn formatted(&self) -> bool {
        !self.html.is_empty() || !self.rtf.is_empty()
    }
    /// File paths of a [`ItemKind::Files`] item.
    pub fn files(&self) -> Vec<&str> {
        self.text.split('\n').filter(|s| !s.is_empty()).collect()
    }
    /// Smart content (texts only).
    pub fn smart(&self) -> Smart {
        if self.kind == ItemKind::Text {
            detect(&self.text)
        } else {
            Smart::None
        }
    }
    /// Full path of the PNG (images).
    pub fn image_path(&self) -> PathBuf {
        dir().join(&self.image)
    }
    /// Name of the app that copied it (`"chrome"`), empty if unknown.
    pub fn source_name(&self) -> &str {
        if self.source.is_empty() {
            ""
        } else {
            crate::text::file_stem(&self.source)
        }
    }
}

/// List filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// Everything.
    #[default]
    All,
    /// Pinned only.
    Pinned,
    /// Texts.
    Text,
    /// Images.
    Images,
    /// File lists.
    Files,
    /// Texts that are web links.
    Links,
}

impl Filter {
    /// Every filter in chip order.
    pub const ALL: [Filter; 6] = [Filter::All, Filter::Pinned, Filter::Text, Filter::Images, Filter::Files, Filter::Links];
    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Pinned => "Pinned",
            Filter::Text => "Text",
            Filter::Images => "Images",
            Filter::Files => "Files",
            Filter::Links => "Links",
        }
    }
    /// Next filter (Tab) / previous (Shift+Tab).
    pub fn cycle(self, back: bool) -> Filter {
        let i = Filter::ALL.iter().position(|f| *f == self).unwrap_or(0) as i32;
        let n = Filter::ALL.len() as i32;
        Filter::ALL[((i + if back { n - 1 } else { 1 }) % n) as usize]
    }
}

// ---- store --------------------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    items: Vec<Arc<Item>>,
    next_id: u64,
}

static STORE: Mutex<Store> = Mutex::new(Store { items: Vec::new(), next_id: 1 });
static REV: AtomicU64 = AtomicU64::new(1);

fn bump() {
    REV.fetch_add(1, Ordering::SeqCst);
}

/// Changes whenever the history changes (poll it from the UI while a view is open).
pub fn revision() -> u64 {
    REV.load(Ordering::SeqCst)
}

/// The clipboard data folder (`<data dir>\clipboard`), created on demand.
pub fn dir() -> PathBuf {
    let d = util::data_dir().join("clipboard");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Snapshot of the history, newest first.
pub fn items() -> Vec<Arc<Item>> {
    STORE.lock().items.clone()
}

/// One item by id.
pub fn get(id: u64) -> Option<Arc<Item>> {
    STORE.lock().items.iter().find(|i| i.id == id).cloned()
}

/// Items passing `filter` and containing `query` (case-insensitive; images never match a
/// query), pinned first, otherwise newest first.
pub fn filter_items(items: &[Arc<Item>], filter: Filter, query: &str) -> Vec<Arc<Item>> {
    let q = crate::text::lower(query.trim());
    let mut v: Vec<Arc<Item>> = items
        .iter()
        .filter(|it| match filter {
            Filter::All => true,
            Filter::Pinned => it.pinned,
            Filter::Text => it.kind == ItemKind::Text,
            Filter::Images => it.kind == ItemKind::Image,
            Filter::Files => it.kind == ItemKind::Files,
            Filter::Links => matches!(it.smart(), Smart::Url(_)),
        })
        .filter(|it| q.is_empty() || (it.kind != ItemKind::Image && crate::text::lower(&it.text).contains(&q)))
        .cloned()
        .collect();
    v.sort_by_key(|it| !it.pinned); // stable: pinned first
    v
}

/// [`filter_items`] on the live history.
pub fn visible(filter: Filter, query: &str) -> Vec<Arc<Item>> {
    filter_items(&items(), filter, query)
}

/// Put a new copy on top: an equal item (same kind + hash) moves up and keeps its pin and rich
/// formats. Returns image files that are no longer needed.
fn insert(list: &mut Vec<Arc<Item>>, mut it: Item) -> Vec<String> {
    let mut drop = Vec::new();
    if let Some(i) = list.iter().position(|x| x.hash == it.hash && x.kind == it.kind) {
        let old = list.remove(i);
        let mut keep = (*old).clone();
        keep.time = it.time;
        if keep.html.is_empty() {
            keep.html = std::mem::take(&mut it.html);
        }
        if keep.rtf.is_empty() {
            keep.rtf = std::mem::take(&mut it.rtf);
        }
        if !it.source.is_empty() {
            keep.source = it.source;
        }
        if it.kind == ItemKind::Image && !it.image.is_empty() && it.image != keep.image {
            drop.push(it.image);
        }
        list.insert(0, Arc::new(keep));
    } else {
        list.insert(0, Arc::new(it));
    }
    drop
}

/// Keep at most `max` unpinned items. Returns image files of the removed items.
fn trim(list: &mut Vec<Arc<Item>>, max: usize) -> Vec<String> {
    let mut count = 0;
    let mut drop = Vec::new();
    list.retain(|it| {
        if it.pinned {
            return true;
        }
        count += 1;
        if count > max {
            if !it.image.is_empty() {
                drop.push(it.image.clone());
            }
            false
        } else {
            true
        }
    });
    drop
}

fn delete_images(names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let d = dir();
    for n in names {
        let _ = std::fs::remove_file(d.join(n));
    }
}

fn max_items() -> usize {
    settings::get_num("clipboard.max", 50.0).clamp(1.0, 1000.0) as usize
}

/// Add a captured item (shell thread).
pub(crate) fn add(mut it: Item) {
    let drop = {
        let mut s = STORE.lock();
        it.id = s.next_id;
        s.next_id += 1;
        let mut d = insert(&mut s.items, it);
        d.extend(trim(&mut s.items, max_items()));
        d
    };
    delete_images(drop);
    bump();
    schedule_save();
}

/// Is an image with this hash already in the history? (skip re-encoding)
pub(crate) fn has_hash(kind: ItemKind, hash: u64) -> bool {
    STORE.lock().items.iter().any(|x| x.kind == kind && x.hash == hash)
}

fn update(id: u64, f: impl FnOnce(&mut Item)) {
    {
        let mut s = STORE.lock();
        let Some(i) = s.items.iter().position(|x| x.id == id) else { return };
        let mut it = (*s.items[i]).clone();
        f(&mut it);
        s.items[i] = Arc::new(it);
    }
    bump();
    schedule_save();
}

/// Pin / unpin.
pub fn toggle_pin(id: u64) {
    update(id, |it| it.pinned = !it.pinned);
}

/// Delete one item (and its image).
pub fn remove(id: u64) {
    let gone = {
        let mut s = STORE.lock();
        let Some(i) = s.items.iter().position(|x| x.id == id) else { return };
        s.items.remove(i)
    };
    if !gone.image.is_empty() {
        delete_images(vec![gone.image.clone()]);
    }
    bump();
    schedule_save();
}

/// Delete everything that is not pinned.
pub fn clear_unpinned() {
    let drop: Vec<String> = {
        let mut s = STORE.lock();
        let d = s.items.iter().filter(|x| !x.pinned && !x.image.is_empty()).map(|x| x.image.clone()).collect();
        s.items.retain(|x| x.pinned);
        d
    };
    delete_images(drop);
    bump();
    schedule_save();
}

fn move_to_top(id: u64) {
    {
        let mut s = STORE.lock();
        let Some(i) = s.items.iter().position(|x| x.id == id) else { return };
        let mut it = (*s.items.remove(i)).clone();
        it.time = crate::unix_now();
        s.items.insert(0, Arc::new(it));
    }
    bump();
    schedule_save();
}

/// Put item `id` on the clipboard and paste it into the window that had focus before the popup
/// (when `clipboard.autoPaste` is on). `plain`: text only (also forced by `clipboard.plain`).
/// Close the popup first. Any thread.
pub fn paste(id: u64, plain: bool) {
    runtime::post(move || {
        let Some(it) = get(id) else { return };
        let plain = plain || settings::get_bool("clipboard.plain", false);
        win::set_clipboard(&it, plain);
        move_to_top(id);
        if settings::get_bool("clipboard.autoPaste", true) {
            let target = crate::popup::target();
            if target != 0 {
                runtime::after(60, move || {
                    win::focus(target);
                    runtime::after(30, win::send_ctrl_v);
                });
            }
        }
    });
}

/// Put item `id` on the clipboard without pasting (tool view). Any thread.
pub fn copy(id: u64, plain: bool) {
    runtime::post(move || {
        if let Some(it) = get(id) {
            win::set_clipboard(&it, plain);
            move_to_top(id);
        }
    });
}

/// Open a smart target (URL, `mailto:`, `tel:`, or reveal a path in Explorer). Any thread.
pub fn open_smart(s: &Smart) {
    let s = s.clone();
    runtime::post(move || match &s {
        Smart::Path(p) => {
            util::open("explorer.exe", &format!("/select,\"{p}\""), false);
        }
        other => {
            if let Some(t) = other.target() {
                util::open(t, "", false);
            }
        }
    });
}

/// Reveal a file in Explorer. Any thread.
pub fn reveal(path: &str) {
    let p = path.to_owned();
    runtime::post(move || {
        util::open("explorer.exe", &format!("/select,\"{p}\""), false);
    });
}

/// "just now", "5 min ago", a time today, or a short date.
pub fn when(time: i64) -> String {
    let age = crate::unix_now() - time;
    if age < 60 {
        tr("just now")
    } else if age < 3600 {
        trf!("%d min ago", age / 60)
    } else {
        win::local_time_text(time, age < 86400)
    }
}

/// Is the history listener running?
pub fn is_running() -> bool {
    win::listening()
}

// ---- persistence ----------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    k: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    html: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    rtf: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    img: String,
    #[serde(default)]
    w: u32,
    #[serde(default)]
    h: u32,
    #[serde(default)]
    pin: bool,
    #[serde(default)]
    time: i64,
    #[serde(default)]
    hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    src: String,
}

#[derive(Serialize, Deserialize, Default)]
struct SavedFile {
    version: u32,
    items: Vec<Saved>,
}

fn history_path() -> PathBuf {
    dir().join("history.json")
}

fn to_json(items: &[Arc<Item>], persist: bool) -> String {
    let items = items
        .iter()
        .filter(|it| persist || it.pinned)
        .map(|it| Saved {
            k: match it.kind {
                ItemKind::Text => "t",
                ItemKind::Image => "i",
                ItemKind::Files => "f",
            }
            .into(),
            text: it.text.clone(),
            html: it.html.clone(),
            rtf: it.rtf.clone(),
            img: it.image.clone(),
            w: it.width,
            h: it.height,
            pin: it.pinned,
            time: it.time,
            hash: format!("{:016x}", it.hash),
            src: it.source.clone(),
        })
        .collect();
    serde_json::to_string(&SavedFile { version: 1, items }).unwrap_or_default()
}

fn from_json(text: &str) -> Vec<Item> {
    let f: SavedFile = serde_json::from_str(text).unwrap_or_default();
    f.items
        .into_iter()
        .map(|s| Item {
            id: 0,
            kind: match s.k.as_str() {
                "i" => ItemKind::Image,
                "f" => ItemKind::Files,
                _ => ItemKind::Text,
            },
            text: s.text,
            html: s.html,
            rtf: s.rtf,
            image: s.img,
            width: s.w,
            height: s.h,
            pinned: s.pin,
            time: s.time,
            hash: u64::from_str_radix(&s.hash, 16).unwrap_or(0),
            source: s.src,
        })
        .collect()
}

/// Load the saved history; delete PNGs no item references.
fn load() {
    let d = dir();
    let loaded = util::read_text(&history_path()).map(|t| from_json(&t)).unwrap_or_default();
    {
        let mut s = STORE.lock();
        s.items.clear();
        for mut it in loaded {
            if it.kind == ItemKind::Image && (it.image.is_empty() || !d.join(&it.image).exists()) {
                continue;
            }
            it.id = s.next_id;
            s.next_id += 1;
            s.items.push(Arc::new(it));
        }
    }
    let used: std::collections::HashSet<String> = STORE.lock().items.iter().map(|i| i.image.clone()).collect();
    if let Ok(rd) = std::fs::read_dir(&d) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.to_lowercase().ends_with(".png") && !used.contains(&name) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    bump();
}

fn save_now() {
    let json = to_json(&items(), settings::get_bool("clipboard.persist", true));
    if let Err(e) = util::write_atomic(&history_path(), json.as_bytes()) {
        util::log(format!("clipboard: save failed: {e}"));
    }
}

thread_local! {
    static SAVE_TIMER: std::cell::Cell<runtime::TimerId> = const { std::cell::Cell::new(runtime::TimerId(0)) };
}

/// Save 800 ms after the last change (shell thread timer; posts itself there).
fn schedule_save() {
    if !runtime::is_shell_thread() {
        if runtime::is_running() {
            runtime::post(schedule_save);
        }
        return;
    }
    SAVE_TIMER.with(|t| {
        runtime::cancel(t.get());
        t.set(runtime::after(800, || {
            SAVE_TIMER.with(|t| t.set(runtime::TimerId(0)));
            save_now();
        }));
    });
}

fn flush_save() {
    let pending = SAVE_TIMER.with(|t| t.replace(runtime::TimerId(0)));
    if pending.0 != 0 {
        runtime::cancel(pending);
        save_now();
    }
}

// ---- module -------------------------------------------------------------------------------------

/// Shell-thread module: listener, hotkey, settings page.
#[derive(Default)]
pub struct ClipboardModule {
    running: bool,
    started: bool,
    hotkey: Option<hotkeys::HotkeyId>,
}

fn on_hotkey() {
    if crate::popup::fullscreen_in_front() && !crate::popup::is_own_popup(kinora_shell_core::shell::foreground().0 as isize) {
        return;
    }
    crate::popup::capture(true);
    services::open_tool(POPUP_TOOL);
}

impl ClipboardModule {
    fn run(&mut self) {
        if self.running {
            return;
        }
        self.running = true;
        load();
        win::start_listener();
        self.bind();
    }

    fn halt(&mut self) {
        if !self.running {
            return;
        }
        self.running = false;
        if let Some(id) = self.hotkey.take() {
            hotkeys::unbind(id);
        }
        win::stop_listener();
        flush_save();
    }

    fn bind(&mut self) {
        if let Some(id) = self.hotkey.take() {
            hotkeys::unbind(id);
        }
        if !self.running {
            return;
        }
        let c = hotkeys::Combo::parse(&settings::get_str("clipboard.hotkey", "Win+V"));
        let is_win_v = c.win && !c.ctrl && !c.alt && !c.shift && c.vk == u32::from(b'V');
        if !c.valid() || (is_win_v && !settings::get_bool("clipboard.replaceWinV", true)) {
            return; // Windows keeps its own Win+V
        }
        self.hotkey = Some(hotkeys::bind("clipboard.hotkey", "Win+V", on_hotkey));
    }

    fn register_page() {
        settings::page(
            "Clipboard",
            "\u{E77F}",
            60,
            vec![
                settings::header("Clipboard history"),
                settings::toggle("clipboard.enabled", "Enable clipboard history", true),
                settings::hotkey("clipboard.hotkey", "Shortcut", "Win+V"),
                settings::toggle("clipboard.replaceWinV", "Use Kinora's clipboard on Win+V", true)
                    .hint("Turn off to keep the Windows clipboard on Win+V"),
                settings::slider("clipboard.max", "Items to keep", 10.0, 200.0, 5.0, 50.0),
                settings::toggle("clipboard.images", "Save images", true),
                settings::toggle("clipboard.files", "Save copied files", true),
                settings::toggle("clipboard.persist", "Keep history after restart", true).hint("Pinned items are always kept"),
                settings::header("Pasting"),
                settings::toggle("clipboard.autoPaste", "Paste into the active app after choosing an item", true),
                settings::toggle("clipboard.plain", "Always paste as plain text", false)
                    .hint("Right-click an item or press Shift+Enter to paste one item as plain text"),
                settings::header("Privacy"),
                settings::toggle("clipboard.ignorePasswords", "Ignore passwords from password managers", true),
                settings::button("Clear history", clear_unpinned).hint("Pinned items are kept"),
                settings::note(
                    "Keys: type to search, Up/Down to choose, Enter to paste, Shift+Enter plain text, Ctrl+P pin, Delete remove, Tab switch filter.",
                ),
            ],
        );
    }
}

impl Module for ClipboardModule {
    fn id(&self) -> &'static str {
        "clipboard"
    }
    fn order(&self) -> i32 {
        131
    }
    fn start(&mut self) {
        if !self.started {
            self.started = true;
            Self::register_page();
        }
        if settings::get_bool("clipboard.enabled", true) {
            self.run();
        }
    }
    fn stop(&mut self) {
        self.halt();
    }
    fn on_setting(&mut self, key: &str) {
        let all = key == settings::ALL;
        if all || key == "clipboard.enabled" {
            if settings::get_bool("clipboard.enabled", true) {
                self.run();
            } else {
                self.halt();
            }
        }
        if !self.running {
            return;
        }
        if all || key == "clipboard.hotkey" || key == "clipboard.replaceWinV" {
            self.bind();
        }
        if key == "clipboard.max" {
            let drop = trim(&mut STORE.lock().items, max_items());
            delete_images(drop);
            bump();
            schedule_save();
        }
        if key == "clipboard.persist" {
            schedule_save();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(id: u64, s: &str, hash: u64) -> Item {
        Item { id, kind: ItemKind::Text, text: s.into(), hash, time: id as i64, ..Item::default() }
    }

    #[test]
    fn insert_dedupes_and_keeps_pin() {
        let mut v = Vec::new();
        insert(&mut v, text(1, "a", 1));
        insert(&mut v, text(2, "b", 2));
        let mut a = text(3, "a", 1);
        a.html = "<b>a</b>".into();
        v[1] = Arc::new(Item { pinned: true, ..(*v[1]).clone() });
        insert(&mut v, a);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].text, "a");
        assert!(v[0].pinned && v[0].formatted());
        assert_eq!(v[0].time, 3);
        assert_eq!(v[0].id, 1);
    }

    #[test]
    fn trim_keeps_pinned_and_reports_images() {
        let mut v: Vec<Arc<Item>> = (0..6).map(|i| Arc::new(text(i, &i.to_string(), i))).collect();
        v[5] = Arc::new(Item { pinned: true, ..(*v[5]).clone() });
        v[4] = Arc::new(Item { kind: ItemKind::Image, image: "x.png".into(), ..(*v[4]).clone() });
        let gone = trim(&mut v, 3);
        assert_eq!(gone, vec!["x.png".to_string()]);
        let ids: Vec<u64> = v.iter().map(|i| i.id).collect();
        assert_eq!(ids, [0, 1, 2, 5]);
    }

    #[test]
    fn filters_and_search() {
        let mut url = text(1, "https://kinora.app", 1);
        url.pinned = false;
        let mut pinned = text(2, "Hello World", 2);
        pinned.pinned = true;
        let img = Arc::new(Item { id: 3, kind: ItemKind::Image, image: "a.png".into(), ..Item::default() });
        let files = Arc::new(Item { id: 4, kind: ItemKind::Files, text: "C:\\a.txt\nC:\\b.txt".into(), ..Item::default() });
        let all = vec![Arc::new(url), Arc::new(pinned), img, files];
        let ids = |f: Filter, q: &str| filter_items(&all, f, q).iter().map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(Filter::All, ""), [2, 1, 3, 4]);
        assert_eq!(ids(Filter::Pinned, ""), [2]);
        assert_eq!(ids(Filter::Links, ""), [1]);
        assert_eq!(ids(Filter::Images, ""), [3]);
        assert_eq!(ids(Filter::Files, ""), [4]);
        assert_eq!(ids(Filter::All, "WORLD"), [2]);
        assert_eq!(ids(Filter::All, "b.txt"), [4]);
        assert_eq!(all[3].files(), ["C:\\a.txt", "C:\\b.txt"]);
        assert_eq!(Filter::All.cycle(true), Filter::Links);
        assert_eq!(Filter::Links.cycle(false), Filter::All);
    }

    #[test]
    fn json_roundtrip_and_persist_flag() {
        let mut a = text(1, "a", 0xabc);
        a.pinned = true;
        a.source = "C:\\x\\chrome.exe".into();
        let b = text(2, "b", 2);
        let v = vec![Arc::new(a), Arc::new(b)];
        let back = from_json(&to_json(&v, true));
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].hash, 0xabc);
        assert!(back[0].pinned);
        assert_eq!(back[0].source, "C:\\x\\chrome.exe");
        assert_eq!(Item { source: back[0].source.clone(), ..Item::default() }.source_name(), "chrome");
        assert_eq!(from_json(&to_json(&v, false)).len(), 1);
        assert!(from_json("garbage").is_empty());
    }
}
