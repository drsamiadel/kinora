//! Settings store + declarative settings pages. Usable from **any** thread.
//!
//! Values live in `%APPDATA%\Kinora\shell.json` (or `%KINORA_DATA%\shell.json`) as one flat
//! JSON object: `{ "game.hud": true, "general.language": 2, ... }`. Keys are dotted and
//! prefixed with the module id (`"game.hud"`, `"cleaner.auto"`).
//!
//! Every `set_*` / [`remove`] that changes a value:
//! 1. schedules a debounced save (400 ms, background thread; [`save`] forces it now),
//! 2. sends the key to every [`subscribe`]d channel (the GPUI side),
//! 3. calls [`Module::on_setting`](crate::runtime::Module::on_setting) on the shell thread
//!    (asynchronously, on the next message-loop turn).
//!
//! Modules describe their Settings page with [`page`] and the builders ([`toggle`],
//! [`choice`], [`slider`], [`hotkey`], [`text`], [`button`], [`list`], [`header`], [`note`]);
//! the GPUI Settings window renders every page from [`pages`]. Labels are English and get
//! translated with [`tr`](crate::i18n::tr) at render time.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use parking_lot::{Condvar, Mutex, RwLock};
use serde_json::{Map, Number, Value};

use crate::util;

/// Key sent to [`subscribe`]rs when the list of [`pages`] changed (not a real setting key).
pub const PAGES_CHANGED: &str = "@pages";
/// Key used for "everything may have changed" (after [`load`]).
pub const ALL: &str = "*";

const SAVE_DELAY: Duration = Duration::from_millis(400);

static STORE: LazyLock<RwLock<BTreeMap<String, Value>>> = LazyLock::new(|| RwLock::new(read_file()));
static SUBSCRIBERS: Mutex<Vec<Sender<String>>> = Mutex::new(Vec::new());
static PAGES: RwLock<Vec<Page>> = RwLock::new(Vec::new());

// Change generation vs. saved generation: dirty when they differ.
static GEN: AtomicU64 = AtomicU64::new(0);
static SAVED_GEN: AtomicU64 = AtomicU64::new(0);
static SAVE_LOCK: Mutex<()> = Mutex::new(());
struct Saver {
    due: Option<Instant>,
    running: bool,
}
static SAVER: Mutex<Saver> = Mutex::new(Saver { due: None, running: false });
static SAVER_CV: Condvar = Condvar::new();

/// Full path of the settings file.
pub fn path() -> PathBuf {
    util::data_dir().join("shell.json")
}

// ---- file format ---------------------------------------------------------------------------

/// Parse the settings file text (UTF-8 JSON object, BOM tolerated). Empty text → empty map.
pub fn parse(text: &str) -> Result<BTreeMap<String, Value>, String> {
    let t = text.trim_start_matches('\u{feff}').trim();
    if t.is_empty() {
        return Ok(BTreeMap::new());
    }
    match serde_json::from_str::<Value>(t).map_err(|e| e.to_string())? {
        Value::Object(m) => Ok(m.into_iter().collect()),
        _ => Err("settings file is not a JSON object".into()),
    }
}

/// Serialize a settings map (pretty, keys sorted).
pub fn serialize(map: &BTreeMap<String, Value>) -> String {
    let obj: Map<String, Value> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    serde_json::to_string_pretty(&Value::Object(obj)).unwrap_or_else(|_| "{}".into())
}

/// Read `shell.json` directly from disk without touching the in-memory store (used by the
/// watchdog process). Missing/broken file → empty map.
pub fn read_file() -> BTreeMap<String, Value> {
    let p = path();
    let Some(text) = util::read_text(&p) else { return BTreeMap::new() };
    match parse(&text) {
        Ok(m) => m,
        Err(e) => {
            util::log(format!("settings: {} is broken ({e}); kept as shell.json.bad, starting empty", p.display()));
            let _ = std::fs::copy(&p, p.with_extension("json.bad"));
            BTreeMap::new()
        }
    }
}

// ---- value coercion (lenient, so hand-edited files keep working) ---------------------------

/// Interpret a JSON value as a bool (`true`, non-zero numbers, `"1"`/`"true"`/`"yes"`/`"on"`).
pub fn value_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|f| f != 0.0),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}
/// Interpret a JSON value as an `i32` (floats are rounded, bools are 0/1, strings parsed).
pub fn value_int(v: &Value) -> Option<i32> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .map(|i| i.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
            .or_else(|| n.as_f64().map(|f| f.round() as i32)),
        Value::Bool(b) => Some(*b as i32),
        Value::String(s) => s.trim().parse::<i32>().ok().or_else(|| s.trim().parse::<f64>().ok().map(|f| f.round() as i32)),
        _ => None,
    }
}
/// Interpret a JSON value as an `f64`.
pub fn value_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(*b as i32 as f64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}
/// Interpret a JSON value as a string (numbers/bools are formatted; bools as `"1"`/`"0"`).
pub fn value_str(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
        _ => None,
    }
}
/// Interpret a JSON value as a string list (array, or legacy `"a|b|c"` string).
pub fn value_list(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().filter_map(value_str).collect(),
        Value::String(s) => s.split('|').filter(|p| !p.is_empty()).map(str::to_owned).collect(),
        _ => Vec::new(),
    }
}

// ---- typed access ----------------------------------------------------------------------------

/// Raw JSON value of `key`, if set.
pub fn get_value(key: &str) -> Option<Value> {
    STORE.read().get(key).cloned()
}
/// Is `key` present in the store?
pub fn has(key: &str) -> bool {
    STORE.read().contains_key(key)
}
/// Bool setting (`def` when missing or not convertible).
pub fn get_bool(key: &str, def: bool) -> bool {
    STORE.read().get(key).and_then(value_bool).unwrap_or(def)
}
/// Integer setting.
pub fn get_int(key: &str, def: i32) -> i32 {
    STORE.read().get(key).and_then(value_int).unwrap_or(def)
}
/// Number setting.
pub fn get_num(key: &str, def: f64) -> f64 {
    STORE.read().get(key).and_then(value_num).unwrap_or(def)
}
/// String setting.
pub fn get_str(key: &str, def: &str) -> String {
    STORE.read().get(key).and_then(value_str).unwrap_or_else(|| def.to_owned())
}
/// String-list setting (empty when missing).
pub fn get_list(key: &str) -> Vec<String> {
    STORE.read().get(key).map(value_list).unwrap_or_default()
}
/// Copy of the whole store.
pub fn snapshot() -> BTreeMap<String, Value> {
    STORE.read().clone()
}

/// Set a raw JSON value. No-op (no notification) when the value is unchanged.
pub fn set_value(key: &str, v: Value) {
    {
        let mut s = STORE.write();
        if s.get(key) == Some(&v) {
            return;
        }
        s.insert(key.to_owned(), v);
    }
    changed(key);
}
/// Set a bool.
pub fn set_bool(key: &str, v: bool) {
    set_value(key, Value::Bool(v));
}
/// Set an integer.
pub fn set_int(key: &str, v: i32) {
    set_value(key, Value::Number(v.into()));
}
/// Set a number (non-finite values are ignored).
pub fn set_num(key: &str, v: f64) {
    if let Some(n) = Number::from_f64(v) {
        set_value(key, Value::Number(n));
    }
}
/// Set a string.
pub fn set_str(key: &str, v: &str) {
    set_value(key, Value::String(v.to_owned()));
}
/// Set a string list.
pub fn set_list<S: AsRef<str>>(key: &str, v: &[S]) {
    set_value(key, Value::Array(v.iter().map(|s| Value::String(s.as_ref().to_owned())).collect()));
}
/// Remove a key (notifies like a change; no-op when absent).
pub fn remove(key: &str) {
    if STORE.write().remove(key).is_some() {
        changed(key);
    }
}

/// Re-read the file from disk and notify everyone with [`ALL`].
pub fn load() {
    let m = read_file();
    *STORE.write() = m;
    SAVED_GEN.store(GEN.load(Ordering::SeqCst), Ordering::SeqCst);
    notify(ALL);
}

/// Write pending changes to disk now (no-op when nothing changed). Call at app exit; the shell
/// runtime calls it when it stops.
pub fn save() {
    let _g = SAVE_LOCK.lock();
    let gen = GEN.load(Ordering::SeqCst);
    if gen == SAVED_GEN.load(Ordering::SeqCst) {
        return;
    }
    let text = serialize(&STORE.read());
    match util::write_atomic(&path(), text.as_bytes()) {
        Ok(()) => SAVED_GEN.store(gen, Ordering::SeqCst),
        Err(e) => util::log(format!("settings: save failed: {e}")),
    }
}

/// Receive the key of every change (and [`PAGES_CHANGED`] / [`ALL`]). Intended for the GPUI
/// side; drop the receiver to unsubscribe.
pub fn subscribe() -> Receiver<String> {
    let (tx, rx) = crossbeam_channel::unbounded();
    SUBSCRIBERS.lock().push(tx);
    rx
}

fn changed(key: &str) {
    GEN.fetch_add(1, Ordering::SeqCst);
    schedule_save();
    notify(key);
}

fn notify(key: &str) {
    if key == "general.language" || key == ALL {
        crate::i18n::load();
    }
    SUBSCRIBERS.lock().retain(|tx| tx.send(key.to_owned()).is_ok());
    crate::runtime::notify_setting(key);
}

fn schedule_save() {
    let mut s = SAVER.lock();
    s.due = Some(Instant::now() + SAVE_DELAY);
    if s.running {
        SAVER_CV.notify_one();
        return;
    }
    s.running = true;
    let spawned = std::thread::Builder::new().name("kinora-settings-save".into()).spawn(|| {
        let mut s = SAVER.lock();
        loop {
            match s.due {
                None => SAVER_CV.wait(&mut s),
                Some(d) if Instant::now() >= d => {
                    s.due = None;
                    drop(s);
                    save();
                    s = SAVER.lock();
                }
                Some(d) => {
                    SAVER_CV.wait_until(&mut s, d);
                }
            }
        }
    });
    if spawned.is_err() {
        s.running = false;
    }
}

// ---- declarative pages -----------------------------------------------------------------------

/// Kind of a settings [`Item`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Bool `key`, default `def_bool`.
    Toggle,
    /// Int `key` (index into `choices`), default `def_int`; segmented control / dropdown.
    Choice,
    /// Number `key` in `[min, max]` by `step`, default `def_num`; `unit` shown after the value.
    Slider,
    /// String `key` holding a combo like `"Win+Shift+S"` (see [`hotkeys`](crate::hotkeys));
    /// default `def_str`. Record it with [`hotkeys::capture`](crate::hotkeys::capture).
    Hotkey,
    /// String `key`, single-line text box; default `def_str`.
    Text,
    /// Runs `action` (on the shell thread).
    Button,
    /// Static text; a section header when `header` is true.
    Label,
    /// String-list `key` edited by `action` (rendered as count + "Edit…" button).
    List,
    /// Folder path `key` chosen with a folder picker (`""` = default); `def_str` is the default
    /// folder shown when nothing is chosen.
    Folder,
}

/// Button / list action. Built by [`button`] / [`list`]: calling it **posts** the user's
/// closure to the shell thread, so the GPUI side can just call `(item.action)()`.
pub type Action = Arc<dyn Fn() + Send + Sync>;
/// Visibility predicate evaluated by the Settings window (any thread; read settings in it).
pub type Visible = Arc<dyn Fn() -> bool + Send + Sync>;

/// One row of a settings page. Build with the free functions ([`toggle`], [`slider`], …) and
/// refine with the chainable modifiers ([`Item::hint`], [`Item::unit`], [`Item::visible_if`]).
#[derive(Clone)]
pub struct Item {
    /// What kind of control this is.
    pub kind: Kind,
    /// Settings key (empty for buttons / labels).
    pub key: String,
    /// English label (translate with `tr` when rendering).
    pub label: String,
    /// Optional secondary text (English).
    pub hint: String,
    /// Choice labels (English).
    pub choices: Vec<String>,
    /// Default for [`Kind::Toggle`].
    pub def_bool: bool,
    /// Default for [`Kind::Choice`].
    pub def_int: i32,
    /// Default for [`Kind::Slider`].
    pub def_num: f64,
    /// Slider minimum.
    pub min: f64,
    /// Slider maximum.
    pub max: f64,
    /// Slider step.
    pub step: f64,
    /// Default for [`Kind::Hotkey`] / [`Kind::Text`].
    pub def_str: String,
    /// Unit shown after a slider value (English, e.g. `"%"`, `"ms"`).
    pub unit: String,
    /// [`Kind::Label`] rendered as a section header.
    pub header: bool,
    /// Button / list action (posts to the shell thread).
    pub action: Option<Action>,
    /// Hide the item while this returns false.
    pub visible: Option<Visible>,
    /// Text computed when drawn (live notes such as download progress), already translated.
    pub live: Option<Arc<dyn Fn() -> String + Send + Sync>>,
}

impl std::fmt::Debug for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Item").field("kind", &self.kind).field("key", &self.key).field("label", &self.label).finish()
    }
}

impl Item {
    fn new(kind: Kind, key: &str, label: &str) -> Item {
        Item {
            kind,
            key: key.to_owned(),
            label: label.to_owned(),
            hint: String::new(),
            choices: Vec::new(),
            def_bool: false,
            def_int: 0,
            def_num: 0.0,
            min: 0.0,
            max: 1.0,
            step: 0.01,
            def_str: String::new(),
            unit: String::new(),
            header: false,
            action: None,
            visible: None,
            live: None,
        }
    }
    /// Secondary text under the label.
    pub fn hint(mut self, hint: &str) -> Item {
        self.hint = hint.to_owned();
        self
    }
    /// Unit after a slider value.
    pub fn unit(mut self, unit: &str) -> Item {
        self.unit = unit.to_owned();
        self
    }
    /// Show the item only while `f` returns true.
    pub fn visible_if(mut self, f: impl Fn() -> bool + Send + Sync + 'static) -> Item {
        self.visible = Some(Arc::new(f));
        self
    }
    /// Evaluate the visibility predicate (true when none).
    pub fn is_visible(&self) -> bool {
        self.visible.as_ref().map(|f| f()).unwrap_or(true)
    }
    /// Run the action (posted to the shell thread). No-op without one.
    pub fn run_action(&self) {
        if let Some(a) = &self.action {
            a()
        }
    }
    fn same_as(&self, o: &Item) -> bool {
        self.kind == o.kind && self.key == o.key && self.label == o.label
    }
}

fn shell_action(f: impl Fn() + Send + Sync + 'static) -> Action {
    let f: Arc<dyn Fn() + Send + Sync> = Arc::new(f);
    Arc::new(move || {
        let f = f.clone();
        crate::runtime::post(move || f());
    })
}

/// Bool switch.
pub fn toggle(key: &str, label: &str, def: bool) -> Item {
    let mut i = Item::new(Kind::Toggle, key, label);
    i.def_bool = def;
    i
}
/// Choice among English `choices`; the stored value is the index.
pub fn choice(key: &str, label: &str, choices: &[&str], def: i32) -> Item {
    let mut i = Item::new(Kind::Choice, key, label);
    i.choices = choices.iter().map(|s| (*s).to_owned()).collect();
    i.def_int = def;
    i
}
/// Number slider.
pub fn slider(key: &str, label: &str, min: f64, max: f64, step: f64, def: f64) -> Item {
    let mut i = Item::new(Kind::Slider, key, label);
    (i.min, i.max, i.step, i.def_num) = (min, max, step, def);
    i
}
/// Hotkey recorder (stores a combo string, `""` = disabled).
pub fn hotkey(key: &str, label: &str, def: &str) -> Item {
    let mut i = Item::new(Kind::Hotkey, key, label);
    i.def_str = def.to_owned();
    i
}
/// Single-line text box.
pub fn text(key: &str, label: &str, def: &str) -> Item {
    let mut i = Item::new(Kind::Text, key, label);
    i.def_str = def.to_owned();
    i
}
/// Folder picker: stores the chosen folder (`""` = use `default_display`, shown greyed).
pub fn folder(key: &str, label: &str, default_display: &str) -> Item {
    let mut i = Item::new(Kind::Folder, key, label);
    i.def_str = default_display.to_owned();
    i
}
/// Button; `action` runs on the shell thread.
pub fn button(label: &str, action: impl Fn() + Send + Sync + 'static) -> Item {
    let mut i = Item::new(Kind::Button, "", label);
    i.action = Some(shell_action(action));
    i
}
/// String list with an "Edit…" `action` (runs on the shell thread).
pub fn list(key: &str, label: &str, action: impl Fn() + Send + Sync + 'static) -> Item {
    let mut i = Item::new(Kind::List, key, label);
    i.action = Some(shell_action(action));
    i
}
/// Section header.
pub fn header(label: &str) -> Item {
    let mut i = Item::new(Kind::Label, "", label);
    i.header = true;
    i
}
/// Plain explanatory text.
pub fn note(label: &str) -> Item {
    Item::new(Kind::Label, "", label)
}
/// Note whose text is computed each time the page is drawn (already translated), e.g. a
/// download's progress. `label` is the English fallback used by search.
pub fn live_note(label: &str, text: impl Fn() -> String + Send + Sync + 'static) -> Item {
    let mut i = Item::new(Kind::Label, "", label);
    i.live = Some(Arc::new(text));
    i
}

/// A Settings page (sidebar entry).
#[derive(Clone, Debug)]
pub struct Page {
    /// English title (also the page id for [`services::open_settings`](crate::services::open_settings)).
    pub title: String,
    /// Segoe Fluent Icons glyph, e.g. `"\u{E7FC}"`.
    pub icon: String,
    /// Sidebar order (General = 0).
    pub order: i32,
    /// Rows.
    pub items: Vec<Item>,
}

/// Register a page, or add items to an existing page with the same title. Items already on
/// the page (same kind, key and label) are not added twice, so calling this on every module
/// `start()` is fine.
pub fn page(title: &str, icon: &str, order: i32, items: Vec<Item>) {
    {
        let mut pages = PAGES.write();
        if let Some(p) = pages.iter_mut().find(|p| p.title == title) {
            for it in items {
                if !p.items.iter().any(|e| e.same_as(&it)) {
                    p.items.push(it);
                }
            }
        } else {
            pages.push(Page { title: title.to_owned(), icon: icon.to_owned(), order, items });
            pages.sort_by_key(|p| p.order); // stable
        }
    }
    SUBSCRIBERS.lock().retain(|tx| tx.send(PAGES_CHANGED.to_owned()).is_ok());
}

/// Snapshot of all pages, sorted by order.
pub fn pages() -> Vec<Page> {
    PAGES.read().clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_and_serialize_roundtrip() {
        let m = parse("\u{feff}{\"b\": 2, \"a\": \"x\", \"c\": [\"p\", \"q\"]}").unwrap();
        assert_eq!(m.len(), 3);
        let back = parse(&serialize(&m)).unwrap();
        assert_eq!(m, back);
        assert!(parse("").unwrap().is_empty());
        assert!(parse("[1,2]").is_err());
        assert!(parse("{nope").is_err());
    }

    #[test]
    fn coercions() {
        assert_eq!(value_bool(&json!(true)), Some(true));
        assert_eq!(value_bool(&json!(0)), Some(false));
        assert_eq!(value_bool(&json!("1")), Some(true));
        assert_eq!(value_bool(&json!("off")), Some(false));
        assert_eq!(value_bool(&json!([1])), None);
        assert_eq!(value_int(&json!(3.6)), Some(4));
        assert_eq!(value_int(&json!("-2")), Some(-2));
        assert_eq!(value_int(&json!(true)), Some(1));
        assert_eq!(value_num(&json!("0.72")), Some(0.72));
        assert_eq!(value_str(&json!(5)), Some("5".into()));
        assert_eq!(value_str(&json!(false)), Some("0".into()));
        assert_eq!(value_list(&json!(["a", "b"])), vec!["a", "b"]);
        assert_eq!(value_list(&json!("a||b|")), vec!["a", "b"]);
    }

    #[test]
    fn pages_merge_without_duplicates() {
        page("Test page", "", 999, vec![toggle("t.a", "A", true), note("hi")]);
        page("Test page", "", 999, vec![toggle("t.a", "A", true), slider("t.b", "B", 0.0, 1.0, 0.1, 0.5).unit("%")]);
        let p = pages().into_iter().find(|p| p.title == "Test page").unwrap();
        assert_eq!(p.items.len(), 3);
        assert_eq!(p.items[2].unit, "%");
        assert!(p.items[0].is_visible());
    }
}
