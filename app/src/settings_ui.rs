//! The Settings window: renders every page registered with `kinora_shell_core::settings::page`
//! (modules register theirs on the shell thread; the app registers **General** here), with a
//! search box that filters items across pages. Item kinds: toggle, choice (segmented ≤ 3,
//! dropdown otherwise), slider (drag, with unit), hotkey (click → `hotkeys::capture`, Esc
//! cancels, Backspace clears), text (commit on Enter / blur), button, header, note and list
//! (count + "Edit…"). Re-renders on every `settings::subscribe()` change (see `changed`).
//!
//! Also home of [`TextField`], the single-line text box (shared editing model of
//! [`crate::text_edit`], IME-aware through `EntityInputHandler`) used here, by the hub and tools.

#[cfg(windows)]
use crate::elevation;
#[cfg(windows)]
use kinora_shell_core::watchdog;

/// macOS: no administrator mode and no crash watchdog; the keys stay so settings files from a
/// Windows PC import cleanly (and are skipped the same way).
#[cfg(not(windows))]
mod elevation {
    pub const KEY: &str = "general.runAsAdmin";
    pub const STATE_KEY: &str = "general.adminTask";
    pub fn task_on() -> bool {
        false
    }
    pub fn elevated() -> bool {
        false
    }
}
#[cfg(not(windows))]
mod watchdog {
    pub const KEY: &str = "watchdog.restore";
}
use crate::theme::*;
use crate::titlebar::TitleDrag;
use crate::UiCmd;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::hotkeys::{self, Combo};
use kinora_shell_core::settings::{self, Item, Kind, Page};
use crate::rtl_text::{self, t, tf, tpara};
use crate::text_edit::{self, Buffer, KeyResult};
use kinora_shell_core::{i18n, services, tr, trf, util};
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

// ================================================================================================
// TextField
// ================================================================================================

/// Events of a [`TextField`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextEvent {
    /// The text changed (typing, paste, backspace).
    Changed,
    /// Enter.
    Submit,
    /// Escape.
    Cancel,
    /// Lost focus.
    Blur,
}

/// Single-line text box on the shared editing model ([`crate::text_edit`]): caret and
/// selection (Shift+arrows, Ctrl+A), Ctrl+arrows by word, Backspace / Delete replacing the
/// selection (Ctrl = word), Ctrl+C / X / V, Enter, Escape; typing through the platform input
/// handler (so IME / Arabic layouts work). The logical text is edited; it is drawn in visual
/// order ([`rtl_text`]).
pub struct TextField {
    focus: FocusHandle,
    buf: Buffer,
    /// English placeholder (translated when drawn).
    placeholder: String,
    /// Draw the magnifier (search / filter boxes).
    search: bool,
    /// Where the text is drawn, and the mouse selection in progress.
    hits: text_edit::Hits,
    mouse: text_edit::MouseSel,
    _blur: Subscription,
}

impl EventEmitter<TextEvent> for TextField {}

impl text_edit::MouseText for TextField {
    fn mouse_parts(&mut self) -> (&mut Buffer, &text_edit::Hits, &mut text_edit::MouseSel) {
        (&mut self.buf, &self.hits, &mut self.mouse)
    }
    fn mouse_focus(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        window.focus(&self.focus);
    }
}

impl TextField {
    pub fn new(text: String, placeholder: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |this, _, cx| {
            this.buf.unmark();
            cx.emit(TextEvent::Blur);
            cx.notify();
        });
        TextField {
            focus,
            buf: text_edit::buffer(&text, false),
            placeholder: placeholder.to_owned(),
            search: false,
            hits: text_edit::Hits::new(),
            mouse: text_edit::MouseSel::default(),
            _blur: blur,
        }
    }

    /// A search / filter box: [`TextField::new`] with the magnifier of every search field.
    pub fn new_search(placeholder: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        TextField { search: true, ..Self::new(String::new(), placeholder, window, cx) }
    }

    pub fn text(&self) -> &str {
        self.buf.text()
    }

    pub fn set_text(&mut self, text: impl Into<String>, cx: &mut Context<Self>) {
        let text = text.into();
        if self.buf.text() != text {
            self.buf.set_text(&text);
            cx.notify();
        }
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// Move the keyboard focus here.
    pub fn focus(&self, window: &mut Window) {
        window.focus(&self.focus);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(TextEvent::Changed);
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        match text_edit::apply_key(&mut self.buf, &ev.keystroke, false, false, cx) {
            KeyResult::Ignored => return,
            KeyResult::Handled => {}
            KeyResult::Changed => self.changed(cx),
            KeyResult::Submit => cx.emit(TextEvent::Submit),
            KeyResult::Cancel => cx.emit(TextEvent::Cancel),
        }
        cx.notify();
        cx.stop_propagation();
    }
}

text_edit::impl_buffer_input_handler!(TextField, buf, changed);

impl Render for TextField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        // Shared look of every field: placeholder only while empty and unfocused, caret otherwise.
        // Mouse: click places the caret, Shift+click extends, double click selects a word, triple
        // click everything, dragging selects.
        let shell = field_shell(focused).id("text-field").key_context("TextField").track_focus(&self.focus).relative().cursor(CursorStyle::IBeam).on_key_down(cx.listener(Self::on_key));
        let (shell, watch) = text_edit::mouse_text(shell, false, cx);
        shell
            .when(self.search, |d| d.child(icon("search", 14., if focused { FG } else { MUTED })))
            .child(text_edit::line_field_with(&self.buf, &self.placeholder, focused, if self.search { 13. } else { 12.5 }, Some(&self.hits)))
            .child(text_edit::input_canvas(&self.focus, cx.entity()))
            .child(watch)
    }
}

// ================================================================================================
// General page
// ================================================================================================

/// Register the app's own **General** settings page (order 0). Call once from the GPUI side.
pub fn register_general() {
    let langs: Vec<&str> = i18n::LANGUAGES.iter().map(|l| l.name).collect();
    settings::page(
        "General",
        "\u{E713}",
        0,
        vec![
            settings::choice("general.language", "Language", &langs, 0),
            settings::header("Startup"),
            settings::toggle("general.startup", "Start with Windows", false)
                .hint("Kinora starts hidden in the notification area.")
                .visible_if(|| cfg!(windows) && !elevation::task_on()),
            settings::note("Kinora starts with Windows as administrator (Task Scheduler task \"Kinora (administrator)\"). Turn off Run as administrator to use the normal startup entry again.")
                .visible_if(elevation::task_on),
            settings::toggle("general.tray", if cfg!(windows) { "Show icon in the notification area" } else { "Show icon in the menu bar" }, true)
                .hint("Closing the Kinora window keeps it running there."),
            settings::toggle("general.notify", "Show notifications", true).hint("Important alerts are always shown, never over a full-screen game."),
            settings::header("Output folders"),
            settings::folder("general.videoFolder", "Videos", &kinora_project::default_recordings_root().display().to_string())
                .hint("Recordings, edited videos and compressed videos are saved here. Recordings already in the old folder stay listed."),
            settings::folder(
                "general.imageFolder",
                "Images",
                &std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                    .map(|p| std::path::PathBuf::from(p).join("Pictures").join("Kinora Screenshots").display().to_string())
                    .unwrap_or_default(),
            )
            .hint("Screenshots are saved here unless Screenshots has its own folder."),
            settings::header("Administrator").visible_if(|| cfg!(windows)),
            settings::note(if elevation::elevated() {
                "Kinora is running as administrator."
            } else {
                "Kinora is running without administrator rights."
            })
            .visible_if(|| cfg!(windows)),
            settings::toggle(elevation::KEY, "Run as administrator", false).visible_if(|| cfg!(windows)).hint(
                "Starts Kinora as administrator when you sign in (a Task Scheduler task, so Windows does not ask every time). Needed for the FPS counter in Game Mode and some tools. While Kinora runs as administrator, Windows does not let you drag files from normal apps (File Explorer, browsers) into Kinora windows.",
            ),
            settings::button("Restart as administrator", || crate::send(UiCmd::RestartElevated("settings")))
                .hint("Windows asks for permission once. Kinora closes and opens again as administrator; if you say no, it keeps running as it is.")
                .visible_if(|| cfg!(windows) && !elevation::elevated()),
            settings::header("Settings file"),
            settings::button("Open data folder", || {
                util::open(&util::data_dir().display().to_string(), "", false);
            })
            .hint("Settings, logs, clipboard history and tasks live here."),
            settings::button("Export settings…", || crate::send(UiCmd::ExportSettings)),
            settings::button("Import settings…", || crate::send(UiCmd::ImportSettings)),
            settings::header("Kinora"),
            settings::live_note("Version", || {
                if cfg!(windows) {
                    kinora_shell_core::trf!("Kinora %s — everything Kinora changes in Windows goes back to normal when you quit.", env!("CARGO_PKG_VERSION"))
                } else {
                    kinora_shell_core::trf!("Kinora %s for macOS.", env!("CARGO_PKG_VERSION"))
                }
            }),
            settings::button("Quit Kinora", || crate::send(UiCmd::Quit)),
        ]
        .into_iter()
        .chain(kinora_update::settings_items())
        .collect(),
    );
}

/// Export settings (without crash-restore entries) to a JSON file the user picks.
pub fn export_settings(cx: &mut App) {
    let dir = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|p| std::path::PathBuf::from(p).join("Documents")).unwrap_or_else(util::data_dir);
    let rx = cx.prompt_for_new_path(&dir, Some("kinora-settings.json"));
    cx.spawn(async move |_| {
        let Ok(Ok(Some(path))) = rx.await else { return };
        let mut map = settings::snapshot();
        map.remove(watchdog::KEY);
        // What this PC has registered, not a preference.
        map.remove(elevation::STATE_KEY);
        match std::fs::write(&path, settings::serialize(&map)) {
            Ok(()) => services::notify(&tr("Settings exported"), &path.display().to_string()),
            Err(e) => services::notify_important(&tr("Export failed"), &e.to_string()),
        }
    })
    .detach();
}

/// Merge settings from a JSON file the user picks (crash-restore entries are never imported).
pub fn import_settings(cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Import settings…").into()) });
    cx.spawn(async move |_| {
        let Ok(Ok(Some(paths))) = rx.await else { return };
        let Some(p) = paths.into_iter().next() else { return };
        let parsed = util::read_text(&p).ok_or_else(|| tr("The file could not be read.")).and_then(|t| settings::parse(&t));
        match parsed {
            Ok(map) => {
                let mut n = 0;
                for (k, v) in map {
                    // Never import crash-restore entries or another PC's administrator task state
                    // (the toggle follows what is registered here; see `elevation`).
                    if k.starts_with("watchdog.") || k == elevation::STATE_KEY || k == elevation::KEY {
                        continue;
                    }
                    settings::set_value(&k, v);
                    n += 1;
                }
                settings::save();
                services::notify(&tr("Settings imported"), &trf!("%d settings", n));
            }
            Err(e) => services::notify_important(&tr("Import failed"), &e),
        }
    })
    .detach();
}

// ================================================================================================
// Settings window
// ================================================================================================

struct SettingsWindow(WindowHandle<SettingsView>);
impl Global for SettingsWindow {}

/// Open (or focus) Settings, on the page with this English title (`""` = keep / first page).
pub fn open(cx: &mut App, page: &str) {
    if let Some(h) = cx.try_global::<SettingsWindow>().map(|g| g.0) {
        let p = page.to_owned();
        let r = h.update(cx, |v, window, cx| {
            if !p.is_empty() {
                v.select_page(&p, cx);
            }
            window.activate_window();
        });
        if r.is_ok() {
            return;
        }
    }
    let sz = size(px(940.), px(680.));
    let bounds = Bounds::centered(None, sz, cx);
    let p = page.to_owned();
    let r = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(tr("Kinora Settings").into()), appears_transparent: true, traffic_light_position: NATIVE_WINDOW_BUTTONS.then(|| point(px(16.), px(16.))) }),
            window_min_size: Some(size(px(720.), px(480.))),
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        |window, cx| {
            let v = cx.new(|cx| SettingsView::new(&p, window, cx));
            window.on_window_should_close(cx, |_, _| {
                hotkeys::end_capture();
                true
            });
            v
        },
    );
    match r {
        Ok(h) => {
            let _ = h.update(cx, |_, window, _| window.activate_window());
            cx.set_global(SettingsWindow(h));
        }
        Err(e) => log::error!("open settings: {e:#}"),
    }
}

/// Stable id of a settings item (its key, or `label:<English label>` for keyless items).
pub fn item_id(item: &settings::Item) -> String {
    if item.key.is_empty() {
        format!("label:{}", item.label)
    } else {
        item.key.clone()
    }
}

/// Open Settings on `page` and point at one item (id from [`crate::hub_search::item_id`]):
/// scrolled into view and highlighted for a moment. Used by the hub's global search.
pub fn open_item(cx: &mut App, page: &str, item: &str) {
    open(cx, page);
    let Some(h) = cx.try_global::<SettingsWindow>().map(|g| g.0) else { return };
    let item = item.to_owned();
    let _ = h.update(cx, |v, window, cx| v.highlight_item(item, window, cx));
}

/// Ask in the Settings window (`answers` already translated); `then` gets the index of the
/// button (None: closed). False when Settings is not open (nothing asked).
pub fn ask(cx: &mut App, level: PromptLevel, msg: &str, detail: &str, answers: &[PromptButton], then: impl FnOnce(Option<usize>, &mut App) + 'static) -> bool {
    let Some(h) = cx.try_global::<SettingsWindow>().map(|g| g.0) else { return false };
    let Ok(rx) = h.update(cx, |_, window, cx| {
        window.activate_window();
        window.prompt(level, msg, Some(detail), answers, cx)
    }) else {
        return false;
    };
    cx.spawn(async move |cx| {
        let answer = rx.await.ok();
        let _ = cx.update(|cx| then(answer, cx));
    })
    .detach();
    true
}

/// A setting (or the page list) changed: re-render the Settings window if it is open.
pub fn changed(cx: &mut App, key: &str) {
    let Some(h) = cx.try_global::<SettingsWindow>().map(|g| g.0) else { return };
    let k = key.to_owned();
    let _ = h.update(cx, |v, window, cx| v.on_changed(&k, window, cx));
}

/// A combo recorded by `hotkeys::capture` arrived from the shell thread.
pub fn hotkey_captured(cx: &mut App, c: Combo) {
    match cx.try_global::<SettingsWindow>().map(|g| g.0) {
        Some(h) => {
            if h.update(cx, |v, _, cx| v.captured(c, cx)).is_err() {
                hotkeys::end_capture();
            }
        }
        None => hotkeys::end_capture(),
    }
}

#[derive(Clone)]
struct SliderDrag {
    key: String,
    min: f64,
    max: f64,
    step: f64,
    track: Rc<Cell<Bounds<Pixels>>>,
}

pub struct SettingsView {
    /// A redraw for live notes is scheduled.
    live_tick: bool,
    page: String,
    search: Entity<TextField>,
    query: String,
    /// Key of the hotkey being recorded.
    capturing: Option<String>,
    /// Text items: field + default value.
    texts: HashMap<String, (Entity<TextField>, String)>,
    /// Key of the open dropdown.
    dropdown: Option<String>,
    drag: Option<SliderDrag>,
    tracks: HashMap<String, Rc<Cell<Bounds<Pixels>>>>,
    subs: Vec<Subscription>,
    /// Item pointed at by the hub's search (id, since when).
    highlight: Option<(String, std::time::Instant)>,
    /// Scroll the highlighted item into view on the next frame.
    pending_scroll: bool,
    hl_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    scroll: ScrollHandle,
    /// Folded sidebar groups (keys of [`GROUPS`], persisted in `settings.collapsed`).
    collapsed: std::collections::HashSet<&'static str>,
}

impl Drop for SettingsView {
    fn drop(&mut self) {
        if self.capturing.is_some() {
            hotkeys::end_capture();
        }
    }
}

/// Settings sidebar groups (mirroring the hub's): (key in `settings.collapsed`, English title,
/// English page titles). Pages not listed go to "More"; new pages only need a line here.
const GROUPS: &[(&str, &str, &[&str])] = &[
    ("general", "General & appearance", &["General", "Notch"]),
    ("media", "Media", &["Recording", "Screenshots", "Captions", "Compress videos", "Quran", "Mic & audio"]),
    ("performance", "Games & performance", &["Game Mode", "Network", "Startup & performance", "Health", "Tweaks & apps"]),
    ("cleaning", "Cleaning & disk", &["Cleaner", "Disk space", "Uninstaller"]),
    (
        "productivity",
        "Productivity",
        &["Clipboard", "Quick search", "Quick notes", "Notes", "Tasks", "Text expander", "Workspaces", "PDF reader", "AI", "Window tools", "Send to phone", "Browser", "Downloads"],
    ),
    ("wellbeing", "Wellbeing", &["Screen time", "Eye care & breaks", "Prayer & adhkar"]),
    ("developer", "Developer & files", &["Developer tools", "Explorer menu", "Files"]),
];
/// Folded settings groups (list of group keys).
const COLLAPSED_KEY: &str = "settings.collapsed";

/// [`GROUPS`] plus the catch-all "More" group.
fn groups_with_other() -> Vec<(&'static str, &'static str, &'static [&'static str])> {
    let mut g = GROUPS.to_vec();
    g.push(("other", "More", &[]));
    g
}

/// Index in [`groups_with_other`] of a page's group.
fn page_group(title: &str) -> usize {
    GROUPS.iter().position(|(_, _, pages)| pages.iter().any(|p| p.eq_ignore_ascii_case(title))).unwrap_or(GROUPS.len())
}

fn is_svg_name(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn fmt_num(v: f64, step: f64) -> String {
    let decimals = if step >= 1.0 || step <= 0.0 { 0 } else { ((-step.log10()).ceil().max(0.0) as usize).min(3) };
    format!("{v:.decimals$}")
}

/// Width reserved for a slider's value text (approximate 12 px UI font, tabular digits).
fn slider_value_width(s: &str) -> f32 {
    let shown = rtl_text::v(s.to_owned());
    (shown.chars().count() as f32 * 7.0 + 4.0).clamp(40.0, 140.0)
}

fn with_unit(v: String, unit: &str) -> String {
    if unit.is_empty() {
        v
    } else if unit.chars().next().is_some_and(|c| c.is_alphanumeric()) {
        format!("{v} {}", tr(unit))
    } else {
        format!("{v}{}", tr(unit))
    }
}

fn item_matches(item: &Item, q: &str) -> bool {
    if item.kind == Kind::Label || !item.is_visible() {
        return false;
    }
    [tr(&item.label), item.label.clone(), tr(&item.hint), item.hint.clone()]
        .iter()
        .chain(item.choices.iter().flat_map(|c| [tr(c), c.clone()]).collect::<Vec<_>>().iter())
        .any(|s| !s.is_empty() && s.to_lowercase().contains(q))
}

impl SettingsView {
    fn new(page: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextField::new_search("Find a setting", window, cx));
        let sub = cx.subscribe(&search, |this: &mut Self, field, ev: &TextEvent, cx| match ev {
            TextEvent::Changed => {
                this.query = field.read(cx).text().trim().to_lowercase();
                this.dropdown = None;
                cx.notify();
            }
            TextEvent::Cancel => {
                field.update(cx, |f, cx| f.set_text(String::new(), cx));
                this.query.clear();
                cx.notify();
            }
            _ => {}
        });
        let mut me = SettingsView {
            live_tick: false,
            page: String::new(),
            search,
            query: String::new(),
            capturing: None,
            texts: HashMap::new(),
            dropdown: None,
            drag: None,
            tracks: HashMap::new(),
            subs: vec![sub],
            highlight: None,
            pending_scroll: false,
            hl_bounds: Rc::new(Cell::new(None)),
            scroll: ScrollHandle::new(),
            collapsed: settings::get_list(COLLAPSED_KEY).iter().filter_map(|k| groups_with_other().iter().map(|g| g.0).find(|g| *g == k.as_str())).collect(),
        };
        me.select_page(page, cx);
        me
    }

    fn select_page(&mut self, title: &str, cx: &mut Context<Self>) {
        let pages = settings::pages();
        let found = pages
            .iter()
            .find(|p| p.title == title)
            .or_else(|| pages.iter().find(|p| p.title.eq_ignore_ascii_case(title)))
            .or_else(|| pages.first());
        self.page = found.map(|p| p.title.clone()).unwrap_or_default();
        self.dropdown = None;
        if !self.query.is_empty() {
            self.query.clear();
            self.search.update(cx, |f, cx| f.set_text(String::new(), cx));
        }
        cx.notify();
    }

    fn highlight_item(&mut self, item: String, window: &mut Window, cx: &mut Context<Self>) {
        self.highlight = Some((item, std::time::Instant::now()));
        self.pending_scroll = true;
        self.hl_bounds.set(None);
        window.activate_window();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(1800)).await;
            let _ = this.update(cx, |v: &mut SettingsView, cx| {
                if v.highlight.as_ref().is_some_and(|(_, t)| t.elapsed().as_millis() >= 1700) {
                    v.highlight = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Bring the highlighted row into view (its bounds were measured during the last paint).
    fn scroll_to_highlight(&mut self, window: &mut Window) {
        if !self.pending_scroll {
            return;
        }
        let Some(b) = self.hl_bounds.get() else {
            // Not drawn (hidden item / other page): stop trying after a moment.
            if self.highlight.as_ref().is_some_and(|(_, t)| t.elapsed().as_millis() < 1000) {
                window.request_animation_frame();
            } else {
                self.pending_scroll = false;
            }
            return;
        };
        self.pending_scroll = false;
        let view = self.scroll.bounds();
        let off = self.scroll.offset();
        let max = self.scroll.max_offset().height;
        let delta = b.origin.y - view.origin.y - px(60.);
        let y = (off.y - delta).min(px(0.)).max(-max);
        self.scroll.set_offset(point(off.x, y));
        window.refresh();
    }

    fn on_changed(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let all = key == settings::ALL;
        for (k, (field, def)) in &self.texts {
            if (all || k == key) && !field.read(cx).is_focused(window) {
                let v = settings::get_str(k, def);
                field.update(cx, |f, cx| f.set_text(v, cx));
            }
        }
        cx.notify();
    }

    fn start_capture(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.capturing.is_some() {
            hotkeys::end_capture();
        }
        self.capturing = Some(key.to_owned());
        hotkeys::capture(|c| crate::send(UiCmd::HotkeyCaptured(c)));
        cx.notify();
    }

    fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        if self.capturing.take().is_some() {
            hotkeys::end_capture();
        }
        cx.notify();
    }

    fn captured(&mut self, c: Combo, cx: &mut Context<Self>) {
        let Some(key) = self.capturing.clone() else {
            hotkeys::end_capture();
            return;
        };
        if !c.valid() {
            return;
        }
        let plain = !c.win && !c.ctrl && !c.alt && !c.shift;
        const VK_ESCAPE: u32 = 0x1B;
        const VK_BACK: u32 = 0x08;
        if plain && c.vk == VK_ESCAPE {
            // cancelled: keep the old combo
        } else if plain && c.vk == VK_BACK {
            settings::set_str(&key, "");
        } else {
            settings::set_str(&key, &c.to_string());
        }
        self.capturing = None;
        hotkeys::end_capture();
        cx.notify();
    }

    fn drag_to(&mut self, x: Pixels) {
        let Some(d) = &self.drag else { return };
        let b = d.track.get();
        let w = f32::from(b.size.width);
        if w <= 0.0 {
            return;
        }
        let mut t = ((f32::from(x) - f32::from(b.origin.x)) / w).clamp(0.0, 1.0) as f64;
        if i18n::rtl() {
            t = 1.0 - t;
        }
        let mut v = d.min + t * (d.max - d.min);
        if d.step > 0.0 {
            v = d.min + ((v - d.min) / d.step).round() * d.step;
        }
        let v = (v.clamp(d.min.min(d.max), d.max.max(d.min)) * 1e6).round() / 1e6;
        settings::set_num(&d.key, v);
    }

    fn text_field(&mut self, key: &str, def: &str, window: &mut Window, cx: &mut Context<Self>) -> Entity<TextField> {
        if let Some((f, _)) = self.texts.get(key) {
            return f.clone();
        }
        let value = settings::get_str(key, def);
        let field = cx.new(|cx| TextField::new(value, "Type here", window, cx));
        let k = key.to_owned();
        let d = def.to_owned();
        let sub = cx.subscribe(&field, move |_: &mut Self, field, ev: &TextEvent, cx| match ev {
            TextEvent::Submit | TextEvent::Blur => {
                let t = field.read(cx).text().to_owned();
                settings::set_str(&k, &t);
            }
            TextEvent::Cancel => {
                let v = settings::get_str(&k, &d);
                field.update(cx, |f, cx| f.set_text(v, cx));
            }
            TextEvent::Changed => {}
        });
        self.subs.push(sub);
        self.texts.insert(key.to_owned(), (field.clone(), def.to_owned()));
        field
    }

    // ------------------------------------------------------------ item rendering

    /// One settings row (plus the open dropdown list under a choice).
    fn item_elements(&mut self, item: &Item, rtl: bool, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let key = item.key.clone();
        let mut out = Vec::new();
        let control: AnyElement = match item.kind {
            Kind::Label => {
                // notes (headers are handled by the caller)
                out.push(
                    div()
                        .px(px(14.))
                        .py(px(10.))
                        .text_size(px(12.))
                        .text_color(rgb(MUTED))
                        .when(rtl, |d| d.text_right())
                        .child(match &item.live {
                            Some(f) => rtl_text::para(f()),
                            None => tpara(&item.label),
                        })
                        .into_any_element(),
                );
                if item.live.is_some() && !self.live_tick {
                    // Live notes (progress) redraw twice a second while they are on screen.
                    self.live_tick = true;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                        let _ = this.update(cx, |v, cx| {
                            v.live_tick = false;
                            cx.notify();
                        });
                    })
                    .detach();
                }
                return out;
            }
            Kind::Toggle => {
                let on = settings::get_bool(&key, item.def_bool);
                div()
                    .id(SharedString::from(format!("tg-{key}")))
                    .cursor_pointer()
                    .child(toggle(on))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        settings::set_bool(&key, !on);
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Kind::Choice => {
                let n = item.choices.len() as i32;
                let cur = settings::get_int(&key, item.def_int).clamp(0, (n - 1).max(0));
                // Segmented buttons only when they fit next to the label: short labels (in the
                // current language). Long ones ("Base — about 150 MB, fast…") use the dropdown.
                let chars: usize = item.choices.iter().map(|c| tr(c).chars().count()).sum();
                if n <= 3 && chars <= 30 {
                    div()
                        .flex()
                        .when(rtl, |d| d.flex_row_reverse())
                        .gap(px(4.))
                        .p(px(3.))
                        .rounded(px(9.))
                        .bg(rgb(BG))
                        .children(item.choices.iter().enumerate().map(|(i, c)| {
                            let k = key.clone();
                            chip(SharedString::from(format!("ch-{key}-{i}")), t(c), i as i32 == cur).on_click(cx.listener(move |_, _, _, cx| {
                                settings::set_int(&k, i as i32);
                                cx.notify();
                            }))
                        }))
                        .into_any_element()
                } else {
                    let open = self.dropdown.as_deref() == Some(key.as_str());
                    let k = key.clone();
                    if open {
                        let list = div()
                            .mx(px(14.))
                            .mb(px(10.))
                            .p(px(4.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .rounded(px(10.))
                            .bg(rgb(BG))
                            .border_1()
                            .border_color(rgb(LINE))
                            .children(item.choices.iter().enumerate().map(|(i, c)| {
                                let k = key.clone();
                                let sel = i as i32 == cur;
                                div()
                                    .id(SharedString::from(format!("dd-{key}-{i}")))
                                    .flex()
                                    .when(rtl, |d| d.flex_row_reverse())
                                    .items_center()
                                    .justify_between()
                                    .px(px(10.))
                                    .py(px(6.))
                                    .rounded(px(7.))
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .text_color(rgb(if sel { FG } else { MUTED }))
                                    .hover(|s| s.bg(rgb(RAISE)).text_color(rgb(FG)))
                                    .child(t(c))
                                    .when(sel, |d| d.child(icon("check", 13., ZOOM)))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        settings::set_int(&k, i as i32);
                                        this.dropdown = None;
                                        cx.notify();
                                    }))
                            }));
                        // pushed after the row below
                        out.push(list.into_any_element());
                    }
                    div()
                        .id(SharedString::from(format!("dd-{key}")))
                        .min_w(px(170.))
                        .flex()
                        .when(rtl, |d| d.flex_row_reverse())
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .bg(rgb(RAISE2))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .text_color(rgb(FG))
                        .child(item.choices.get(cur as usize).map(|c| t(c)).unwrap_or_default())
                        .child(icon("chevron", 12., if open { FG } else { MUTED }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dropdown = if this.dropdown.as_deref() == Some(k.as_str()) { None } else { Some(k.clone()) };
                            cx.notify();
                        }))
                        .into_any_element()
                }
            }
            Kind::Slider => {
                let (min, max, step) = (item.min, item.max, item.step);
                let v = settings::get_num(&key, item.def_num);
                let t = if max > min { ((v - min) / (max - min)).clamp(0.0, 1.0) as f32 } else { 0.0 };
                let vis = if rtl { 1.0 - t } else { t };
                let track = self.tracks.entry(key.clone()).or_insert_with(|| Rc::new(Cell::new(Bounds::default()))).clone();
                let track2 = track.clone();
                let k = key.clone();
                div()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id(SharedString::from(format!("sl-{key}")))
                            .relative()
                            .w(px(200.))
                            .h(px(20.))
                            .cursor_pointer()
                            .child(canvas(move |b, _, _| track2.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                            .child(
                                div().absolute().top(px(8.)).left_0().w_full().h(px(4.)).rounded_full().bg(rgb(LINE)).child(
                                    div()
                                        .absolute()
                                        .top_0()
                                        .h_full()
                                        .rounded_full()
                                        .bg(rgb(ZOOM))
                                        .when(!rtl, |d| d.left_0().w(relative(vis)))
                                        .when(rtl, |d| d.left(relative(vis)).right_0()),
                                ),
                            )
                            .child(div().absolute().top(px(3.)).left(relative(vis)).ml(px(-7.)).size(px(14.)).rounded_full().bg(rgb(0xffffff)).shadow_sm())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                                    this.drag = Some(SliderDrag { key: k.clone(), min, max, step, track: track.clone() });
                                    this.drag_to(e.position.x);
                                    cx.notify();
                                }),
                            ),
                    )
                    .child(
                        // One line, fixed minimum width (the widest value of the range), so the
                        // value never wraps ("4000 tokens") and the track never moves.
                        tabular(div())
                            .flex_none()
                            .min_w(px(slider_value_width(&with_unit(fmt_num(max, step), &item.unit)).max(slider_value_width(&with_unit(fmt_num(min, step), &item.unit)))))
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .when(rtl, |d| d.text_right())
                            .child(rtl_text::v(with_unit(fmt_num(v, step), &item.unit))),
                    )
                    .into_any_element()
            }
            Kind::Hotkey => {
                let cur = settings::get_str(&key, &item.def_str);
                let cap = self.capturing.as_deref() == Some(key.as_str());
                let text: SharedString = if cap {
                    t("Press keys… (Esc cancel, ⌫ off)")
                } else if cur.is_empty() {
                    t("Off")
                } else {
                    cur.into()
                };
                div()
                    .id(SharedString::from(format!("hk-{key}")))
                    .min_w(px(150.))
                    .flex()
                    .justify_center()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(if cap { ZOOM } else { RAISE2 }))
                    .bg(rgb(if cap { 0x1d1a2e } else { RAISE2 }))
                    .cursor_pointer()
                    .text_size(px(12.5))
                    .text_color(rgb(FG))
                    .child(text)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.capturing.as_deref() == Some(key.as_str()) {
                            this.cancel_capture(cx);
                        } else {
                            this.start_capture(&key, cx);
                        }
                    }))
                    .into_any_element()
            }
            Kind::Text => {
                let field = self.text_field(&key, &item.def_str, window, cx);
                div().w(px(240.)).child(field).into_any_element()
            }
            Kind::Folder => {
                let cur = settings::get_str(&key, "");
                let custom = !cur.trim().is_empty();
                let shown = if custom { cur.clone() } else { item.def_str.clone() };
                let (k_pick, k_reset) = (key.clone(), key.clone());
                div()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .max_w(px(260.))
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .text_color(rgb(if custom { FG } else { MUTED }))
                            .child(rtl_text::v(shown)),
                    )
                    .child(button(SharedString::from(format!("fd-{key}")), t("Change…")).on_click(cx.listener(move |_, _, _, cx| {
                        let k = k_pick.clone();
                        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
                        cx.spawn(async move |this, cx| {
                            if let Ok(Ok(Some(mut paths))) = rx.await {
                                if let Some(p) = paths.pop() {
                                    settings::set_str(&k, &p.display().to_string());
                                    let _ = this.update(cx, |_, cx| cx.notify());
                                }
                            }
                        })
                        .detach();
                    })))
                    .when(custom, |d| {
                        d.child(button(SharedString::from(format!("fr-{key}")), t("Reset")).on_click(cx.listener(move |_, _, _, cx| {
                            settings::set_str(&k_reset, "");
                            cx.notify();
                        })))
                    })
                    .into_any_element()
            }
            // The whole row is the button (below): label and hint on the start side, an arrow
            // on the end side.
            Kind::Button => icon(if rtl { "chevron-left" } else { "chevron-right" }, 14., MUTED).into_any_element(),
            Kind::List => {
                let n = settings::get_list(&key).len();
                let action = item.action.clone();
                div()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(10.))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(tf!("%d items", n)))
                    .child(button(SharedString::from(format!("ls-{key}")), t("Edit…")).on_click(move |_, _, _| {
                        if let Some(a) = &action {
                            a()
                        }
                    }))
                    .into_any_element()
            }
        };
        // Logical text: the label and hint wrap (Arabic lines are reordered after wrapping).
        let label = tr(&item.label);
        let lit = self.highlight.as_ref().is_some_and(|(id, _)| *id == item_id(item));
        let hl = self.hl_bounds.clone();
        let row = div()
            .relative()
            .flex()
            .when(rtl, |d| d.flex_row_reverse())
            .items_center()
            .gap(px(16.))
            .px(px(14.))
            .py(px(10.))
            .min_h(px(48.))
            .when(lit, |d| {
                d.bg(rgba(0x8b6cff2e)).child(canvas(move |b, _, _| hl.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            })
            .child(
                div()
                    .flex_1()
                    // Never squeezed to a column of single letters by a wide control.
                    .min_w(px(140.))
                    .flex()
                    .flex_col()
                    .when(rtl, |d| d.text_right())
                    .gap(px(2.))
                    .when(!label.is_empty(), |d| d.child(div().text_size(px(13.)).text_color(rgb(FG)).child(rtl_text::para(label))))
                    .when(!item.hint.is_empty(), |d| d.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).when(rtl, |d| d.text_right()).child(tpara(&item.hint)))),
            )
            .child(div().flex_shrink().min_w_0().max_w(relative(0.62)).overflow_hidden().child(control));
        let row = if item.kind == Kind::Button {
            // A button item is one full-width clickable row (it has no separate label).
            let action = item.action.clone();
            row.id(SharedString::from(format!("bt-{}", item.label)))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISE)))
                .on_click(move |_, _, _| {
                    if let Some(a) = &action {
                        a()
                    }
                })
                .into_any_element()
        } else {
            row.into_any_element()
        };
        out.insert(0, row);
        out
    }

    /// Items laid out as cards separated by section headers.
    fn items_column(&mut self, items: &[Item], rtl: bool, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().gap(px(10.));
        let mut card: Vec<AnyElement> = Vec::new();
        let flush = |col: Div, card: &mut Vec<AnyElement>| -> Div {
            if card.is_empty() {
                return col;
            }
            let rows = std::mem::take(card);
            col.child(
                div().flex().flex_col().rounded(px(12.)).bg(rgb(RAISE)).overflow_hidden().children(
                    rows.into_iter().enumerate().map(|(i, r)| div().when(i > 0, |d| d.border_t_1().border_color(rgb(LINE))).child(r)),
                ),
            )
        };
        for item in items.iter().filter(|i| i.is_visible()) {
            if item.kind == Kind::Label && item.header {
                col = flush(col, &mut card);
                col = col.child(
                    div()
                        .flex()
                        .when(rtl, |d| d.flex_row_reverse())
                        .pt(px(8.))
                        .px(px(4.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(MUTED))
                        .child(t(&item.label)),
                );
                continue;
            }
            let els = self.item_elements(item, rtl, window, cx);
            // a choice's open dropdown list belongs to the same card cell as its row
            let mut it = els.into_iter();
            if let Some(first) = it.next() {
                let cell = div().flex().flex_col().child(first).children(it);
                card.push(cell.into_any_element());
            }
        }
        flush(col, &mut card)
    }

    fn sidebar(&self, pages: &[Page], rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let searching = !self.query.is_empty();
        div()
            .w(px(224.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .when(rtl, |d| d.border_l_1())
            .when(!rtl, |d| d.border_r_1())
            .border_color(rgb(LINE))
            .child(
                div()
                    .h(px(46.))
                    .flex_none()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(9.))
                    .px(px(16.))
                    .title_drag()
                    .child(icon("gear", 16., FG))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Settings"))),
            )
            .child(div().flex_none().px(px(12.)).pb(px(8.)).child(self.search.clone()))
            .child({
                let mut list = div().id("settings-pages").flex_1().min_h_0().overflow_y_scroll().px(px(10.)).pb(px(10.)).flex().flex_col().gap(px(2.));
                let cur_group = page_group(&self.page);
                for (gi, (gkey, gtitle, _)) in groups_with_other().into_iter().enumerate() {
                    let in_group: Vec<(usize, &Page)> = pages.iter().enumerate().filter(|(_, p)| page_group(&p.title) == gi).collect();
                    if in_group.is_empty() {
                        continue;
                    }
                    let folded = self.collapsed.contains(gkey) && gi != cur_group;
                    let chevron = if !folded {
                        "chevron"
                    } else if rtl {
                        "chevron-left"
                    } else {
                        "chevron-right"
                    };
                    list = list.child(
                        div()
                            .id(SharedString::from(format!("set-grp-{gkey}")))
                            .flex()
                            .when(rtl, |d| d.flex_row_reverse())
                            .items_center()
                            .gap(px(6.))
                            .mt(px(8.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(RAISE)))
                            .child(icon(chevron, 10., MUTED))
                            .child(div().flex_1().min_w_0().flex().when(rtl, |d| d.flex_row_reverse()).child(label(t(gtitle))))
                            .when(folded, |d| d.child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child(in_group.len().to_string())))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(gkey, cx)))
                            // Right click: fold / unfold every group.
                            .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| this.toggle_all_groups(cx))),
                    );
                    if folded {
                        continue;
                    }
                    for (i, p) in in_group {
                        let sel = !searching && p.title == self.page;
                        let title = p.title.clone();
                        let glyph = if is_svg_name(&p.icon) {
                            icon(&p.icon, 15., if sel { FG } else { MUTED }).into_any_element()
                        } else {
                            div()
                                .w(px(16.))
                                .flex_none()
                                .font_family("Segoe Fluent Icons")
                                .text_size(px(14.))
                                .text_color(rgb(if sel { FG } else { MUTED }))
                                .child(p.icon.clone())
                                .into_any_element()
                        };
                        list = list.child(
                            div()
                                .id(SharedString::from(format!("page-{i}")))
                                .flex()
                                .when(rtl, |d| d.flex_row_reverse())
                                .items_center()
                                .gap(px(10.))
                                .px(px(10.))
                                .py(px(7.))
                                .rounded(px(8.))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .when(sel, |d| d.bg(rgb(RAISE2)).text_color(rgb(FG)).font_weight(FontWeight::MEDIUM))
                                .when(!sel, |d| d.text_color(rgb(MUTED)).hover(|s| s.bg(rgb(RAISE)).text_color(rgb(FG))))
                                .child(glyph)
                                .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().when(rtl, |d| d.text_right()).child(t(&p.title)))
                                .on_click(cx.listener(move |this, _, _, cx| this.select_page(&title, cx))),
                        );
                    }
                }
                list
            })
    }

    /// Fold / unfold a sidebar group (the open page's group stays open).
    fn toggle_group(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let cur = groups_with_other().get(page_group(&self.page)).map(|g| g.0);
        if !self.collapsed.remove(key) && cur != Some(key) {
            self.collapsed.insert(key);
        }
        self.save_collapsed();
        cx.notify();
    }

    /// Fold every group but the open page's, or unfold all when they are all folded.
    fn toggle_all_groups(&mut self, cx: &mut Context<Self>) {
        let cur = groups_with_other().get(page_group(&self.page)).map(|g| g.0);
        let others: Vec<&'static str> = groups_with_other().iter().map(|g| g.0).filter(|k| Some(*k) != cur).collect();
        if others.iter().all(|k| self.collapsed.contains(k)) {
            self.collapsed.clear();
        } else {
            self.collapsed = others.into_iter().collect();
        }
        self.save_collapsed();
        cx.notify();
    }

    fn save_collapsed(&self) {
        let keys: Vec<&str> = groups_with_other().iter().map(|g| g.0).filter(|k| self.collapsed.contains(k)).collect();
        settings::set_list(COLLAPSED_KEY, &keys);
    }

    fn header(&self, title: SharedString, rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(46.))
            .flex_none()
            .flex()
            .when(rtl, |d| d.flex_row_reverse())
            .items_center()
            .gap(px(4.))
            .when(rtl, |d| d.pl(px(10.)))
            .when(!rtl, |d| d.pr(px(10.)))
            .child(
                // The whole bar except the buttons drags the window (double click: maximize).
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .px(px(20.))
                    .when(NATIVE_WINDOW_BUTTONS && !rtl, |d| d.pl(px(TITLEBAR_PAD_LEFT)))
                    .title_drag()
                    .child(div().whitespace_nowrap().overflow_hidden().text_ellipsis().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(title)),
            )
            .when(!NATIVE_WINDOW_BUTTONS, |d| {
                d.child(icon_button("set-min", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, window, _| window.minimize_window())))
                    .child(icon_button("set-close", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|this, _, window, cx| {
                        this.cancel_capture(cx);
                        window.remove_window();
                    })))
            })
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rtl = i18n::rtl();
        let pages = settings::pages();
        if !pages.iter().any(|p| p.title == self.page) {
            self.page = pages.first().map(|p| p.title.clone()).unwrap_or_default();
        }
        self.scroll_to_highlight(window);
        let searching = !self.query.is_empty();
        let (title, body) = if searching {
            let q = self.query.clone();
            let mut col = div().flex().flex_col().gap(px(12.));
            let mut any = false;
            for p in &pages {
                let hits: Vec<Item> = p.items.iter().filter(|i| item_matches(i, &q)).cloned().collect();
                if hits.is_empty() {
                    continue;
                }
                any = true;
                let t = p.title.clone();
                col = col
                    .child(
                        div()
                            .id(SharedString::from(format!("hit-page-{}", p.title)))
                            .flex()
                            .when(rtl, |d| d.flex_row_reverse())
                            .px(px(4.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(MUTED))
                            .cursor_pointer()
                            .hover(|s| s.text_color(rgb(FG)))
                            .child(rtl_text::t(&p.title))
                            .on_click(cx.listener(move |this, _, _, cx| this.select_page(&t, cx))),
                    )
                    .child(self.items_column(&hits, rtl, window, cx));
            }
            if !any {
                col = col.child(div().py(px(20.)).text_size(px(13.)).text_color(rgb(MUTED)).child(t("No settings match your search.")));
            }
            let raw = self.search.read(cx).text().to_owned();
            (tf!("Results for \"%ls\"", raw), col)
        } else {
            let items = pages.iter().find(|p| p.title == self.page).map(|p| p.items.clone()).unwrap_or_default();
            (t(&self.page), self.items_column(&items, rtl, window, cx))
        };
        div()
            .id("settings-root")
            .size_full()
            .flex()
            .when(rtl, |d| d.flex_row_reverse())
            .bg(rgb(PANEL))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.drag.is_some() {
                    if e.pressed_button == Some(MouseButton::Left) {
                        this.drag_to(e.position.x);
                        cx.notify();
                    } else {
                        this.drag = None;
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.drag = None))
            .child(self.sidebar(&pages, rtl, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.header(title, rtl, cx))
                    .child(
                        div()
                            .id("settings-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px(px(20.))
                            .pb(px(24.))
                            .child(body),
                    ),
            )
    }
}
