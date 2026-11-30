//! Quick search: apps, open windows, Windows Settings pages, calculator, unit conversions,
//! indexed files and a web-search fallback (port of FluidWinPlus `launcher_*.cpp`).
//!
//! * [`search`] runs the instant providers (any thread; cheap). Files come later from
//!   [`files::request`] / [`files::take`] (worker, newest query wins) — merge them with
//!   [`merge_files`].
//! * [`run`] performs a hit (Enter / Ctrl+Enter admin / Shift+Enter open location) on the
//!   shell thread.
//! * The popup is opened by [`SearchModule`]'s hotkey through
//!   `services::open_tool(`[`POPUP_TOOL`]`)`.
//!
//! Settings keys: `search.enabled`, `search.hotkey` (`Alt+Space`), `search.keepStart`
//! (true: a tap of Win alone stays the Start menu; false: it also opens quick search),
//! `search.apps`, `search.windows`, `search.settings`, `search.files`, `search.calc`,
//! `search.convert`, `search.web`, `search.engine` (0 Google, 1 Bing, 2 DuckDuckGo, 3 Brave,
//! 4 Ecosia), `search.hidden` / `search.favorites` (app-id lists).

pub mod calc;
pub mod convert;
pub mod files;
pub mod frecency;
pub mod fuzzy;
pub mod icons;
pub mod pages;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;

use kinora_shell_core::{hotkeys, runtime, services, settings, shell, tr, trf, util, Module};

/// `services::open_tool` id of the quick-search popup.
pub const POPUP_TOOL: &str = "search-popup";
/// `services::open_tool` id of the full tool view (settings, hidden apps / favourites).
pub const TOOL: &str = "search";

/// What a hit is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Installed app (target = app id).
    #[default]
    App,
    /// Open window (`hwnd`).
    Window,
    /// Windows Settings page (target = URI).
    Setting,
    /// File (target = path).
    File,
    /// Folder (target = path).
    Folder,
    /// Calculator result (target = number to copy).
    Calc,
    /// Unit conversion (target = number to copy).
    Convert,
    /// Web search (target = URL).
    Web,
}

/// One search result.
#[derive(Clone, Debug, Default)]
pub struct Hit {
    /// Kind.
    pub kind: Kind,
    /// Main line (already translated where needed).
    pub title: String,
    /// Second line detail (window's app, file's folder); see [`subtitle`] for the full text.
    pub subtitle: String,
    /// App id / path / URI / text to copy.
    pub target: String,
    /// Window handle for [`Kind::Window`] (`HWND.0 as isize`).
    pub hwnd: isize,
    /// Path or app id usable to fetch an icon (may be empty).
    pub icon_path: String,
    /// Ranking score (higher first).
    pub score: f64,
}

impl Hit {
    /// Stable identity (keeps the selection when file results arrive).
    pub fn key(&self) -> String {
        format!("{:?}|{}|{}|{}", self.kind, self.title, self.target, self.hwnd)
    }
}

/// Second line under a hit, translated.
pub fn subtitle(h: &Hit) -> String {
    match h.kind {
        Kind::App => tr("Application"),
        Kind::Window if h.subtitle.is_empty() => tr("Open window"),
        Kind::Window => format!("{} · {}", tr("Open window"), h.subtitle),
        Kind::Setting => tr("Settings"),
        Kind::File | Kind::Folder => h.subtitle.clone(),
        Kind::Calc | Kind::Convert => tr("Press Enter to copy the result"),
        Kind::Web => String::new(),
    }
}

/// What Enter does, translated (`"Open"`, `"Switch to"`, `"Copy"`…).
pub fn action_hint(h: &Hit) -> String {
    tr(match h.kind {
        Kind::App | Kind::Setting | Kind::File => "Open",
        Kind::Window => "Switch to",
        Kind::Folder => "Open folder",
        Kind::Calc | Kind::Convert => "Copy",
        Kind::Web => "Search",
    })
}

// ---- sections (how the popup groups results) ------------------------------------------------------

/// Result sections of the popup.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    /// Calculator and unit conversions.
    Calculator,
    /// Installed apps.
    Apps,
    /// Open windows.
    Windows,
    /// Windows Settings pages.
    Settings,
    /// Files and folders.
    Files,
    /// The web-search fallback.
    Web,
}

impl Section {
    /// Section of a hit kind.
    pub fn of(kind: Kind) -> Section {
        match kind {
            Kind::Calc | Kind::Convert => Section::Calculator,
            Kind::App => Section::Apps,
            Kind::Window => Section::Windows,
            Kind::Setting => Section::Settings,
            Kind::File | Kind::Folder => Section::Files,
            Kind::Web => Section::Web,
        }
    }

    /// Header text, translated.
    pub fn title(self) -> String {
        tr(match self {
            Section::Calculator => "Calculator",
            Section::Apps => "Apps",
            Section::Windows => "Windows",
            Section::Settings => "Settings",
            Section::Files => "Files",
            Section::Web => "Web",
        })
    }
}

/// Reorder hits into contiguous sections, sections ordered by their best hit (results are sorted
/// best first, so: by first appearance), the web fallback always last; order inside a section is
/// kept. Returns the new index of the hit that was at `selected`.
pub fn group_by_section(results: &mut [Hit], selected: usize) -> usize {
    let keep = results.get(selected).map(Hit::key);
    let mut rank: Vec<Section> = Vec::new();
    for h in results.iter() {
        let s = Section::of(h.kind);
        if s != Section::Web && !rank.contains(&s) {
            rank.push(s);
        }
    }
    let pos = |k: Kind| {
        let s = Section::of(k);
        rank.iter().position(|&r| r == s).unwrap_or(usize::MAX)
    };
    results.sort_by_key(|h| pos(h.kind)); // stable
    keep.and_then(|k| results.iter().position(|h| h.key() == k)).unwrap_or(0)
}

/// Is this hit a favourite app?
pub fn is_favorite(h: &Hit) -> bool {
    h.kind == Kind::App && in_list("search.favorites", &h.target)
}

// ---- web engines --------------------------------------------------------------------------------

/// Search engine names (index = `search.engine`).
pub const ENGINES: &[&str] = &["Google", "Bing", "DuckDuckGo", "Brave", "Ecosia"];
const ENGINE_URLS: &[&str] = &[
    "https://www.google.com/search?q=",
    "https://www.bing.com/search?q=",
    "https://duckduckgo.com/?q=",
    "https://search.brave.com/search?q=",
    "https://www.ecosia.org/search?q=",
];

/// URL searching `q` with engine `i`.
pub fn web_url(i: i32, q: &str) -> String {
    let i = i.clamp(0, ENGINES.len() as i32 - 1) as usize;
    format!("{}{}", ENGINE_URLS[i], crate::text::url_encode(q))
}

// ---- open windows & installed apps snapshots ----------------------------------------------------

#[derive(Clone)]
struct WinSnap {
    hwnd: isize,
    title: String,
    app_name: String,
    icon: String,
}

static WINDOWS: Mutex<Vec<WinSnap>> = Mutex::new(Vec::new());
static APP_NAMES: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
static APPS: Mutex<Option<(Arc<Vec<shell::AppEntry>>, Instant)>> = Mutex::new(None);
static APPS_LOADING: Mutex<bool> = Mutex::new(false);

/// Snapshot the open windows (shell thread: the tracker lives there). Called by the hotkey
/// before the popup opens; [`refresh_windows`] does it from any thread.
fn snapshot_windows() {
    let wins = shell::windows();
    let mut names = APP_NAMES.lock();
    let names = names.get_or_insert_with(HashMap::new);
    let mut out = Vec::with_capacity(wins.len());
    let mut sorted = wins;
    sorted.sort_by_key(|w| std::cmp::Reverse(w.last_active));
    for w in sorted {
        if w.cloaked || crate::popup::is_own_popup(w.hwnd.0 as isize) {
            continue;
        }
        let app_name = names.entry(w.app_id.clone()).or_insert_with(|| shell::display_name_for(&w.app_id)).clone();
        out.push(WinSnap { hwnd: w.hwnd.0 as isize, title: w.title, app_name, icon: if w.app_id.is_empty() { w.exe } else { w.app_id } });
    }
    *WINDOWS.lock() = out;
}

/// Refresh the open-windows snapshot (posts to the shell thread). Any thread.
pub fn refresh_windows() {
    runtime::post(snapshot_windows);
}

/// Load / refresh the installed-apps list on a background worker when missing or older than
/// five minutes. Any thread.
pub fn refresh_apps() {
    let stale = APPS.lock().as_ref().map(|(_, t)| t.elapsed().as_secs() > 300).unwrap_or(true);
    if !stale {
        return;
    }
    {
        let mut l = APPS_LOADING.lock();
        if *l {
            return;
        }
        *l = true;
    }
    let spawned = std::thread::Builder::new().name("kinora-search-apps".into()).spawn(|| {
        crate::background_thread();
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let apps = shell::refresh_installed_apps();
        *APPS.lock() = Some((apps, Instant::now()));
        *APPS_LOADING.lock() = false;
        if com {
            unsafe { CoUninitialize() };
        }
    });
    if spawned.is_err() {
        *APPS_LOADING.lock() = false;
    }
}

/// Installed apps (empty until the first background scan is done).
pub fn apps() -> Arc<Vec<shell::AppEntry>> {
    APPS.lock().as_ref().map(|(a, _)| a.clone()).unwrap_or_default()
}

fn list_has(v: &[String], id: &str) -> bool {
    v.iter().any(|x| x.eq_ignore_ascii_case(id))
}

/// Is `app_id` in the setting list `key` (`search.hidden` / `search.favorites`)?
pub fn in_list(key: &str, app_id: &str) -> bool {
    list_has(&settings::get_list(key), app_id)
}

/// Add or remove `app_id` from the setting list `key`.
pub fn toggle_in_list(key: &str, app_id: &str) {
    let mut v = settings::get_list(key);
    if let Some(i) = v.iter().position(|x| x.eq_ignore_ascii_case(app_id)) {
        v.remove(i);
    } else {
        v.push(app_id.to_owned());
    }
    settings::set_list(key, &v);
}

// ---- the search ---------------------------------------------------------------------------------

/// Instant results for `raw` (normalised inside), best first, then the web fallback.
/// Empty query: favourites and recently launched apps. Any thread.
pub fn search(raw: &str) -> Vec<Hit> {
    let q = fuzzy::normalise(raw);
    let mut out = Vec::new();
    let on = |k: &str| settings::get_bool(k, true);

    if !q.is_empty() && on("search.calc") && (q.starts_with('=') || calc::looks_like_math(&q)) {
        if let Some(v) = calc::evaluate(&q) {
            let s = calc::format_number(v);
            out.push(Hit { kind: Kind::Calc, title: format!("= {s}"), target: s, score: 200.0, ..Hit::default() });
        }
    }
    if !q.is_empty() && on("search.convert") {
        if let Some(c) = convert::convert(&q) {
            out.push(Hit { kind: Kind::Convert, title: c.title, target: c.value, score: 190.0, ..Hit::default() });
        }
    }

    if on("search.apps") {
        let hidden = settings::get_list("search.hidden");
        let favs = settings::get_list("search.favorites");
        for a in apps().iter() {
            if list_has(&hidden, &a.app_id) {
                continue;
            }
            let fav = favs.iter().position(|x| x.eq_ignore_ascii_case(&a.app_id));
            let key = format!("app:{}", a.app_id);
            let s = if q.is_empty() {
                let f = frecency::bonus(&key);
                match fav {
                    Some(i) => 1000.0 - i as f64,
                    None if f > 0.0 => f,
                    None => continue,
                }
            } else {
                let mut s = fuzzy::score(&q, &a.name);
                if a.app_id.contains('\\') {
                    s = s.max(fuzzy::score(&q, crate::text::file_stem(&a.app_id)) * 0.8);
                }
                if s < 0.0 {
                    continue;
                }
                s + frecency::bonus(&key) + if fav.is_some() { 12.0 } else { 0.0 }
            };
            let icon = if a.icon_path.is_empty() { a.app_id.clone() } else { a.icon_path.clone() };
            out.push(Hit { kind: Kind::App, title: a.name.clone(), target: a.app_id.clone(), icon_path: icon, score: s, ..Hit::default() });
        }
    }

    if !q.is_empty() && on("search.windows") {
        for w in WINDOWS.lock().iter() {
            let s = fuzzy::score(&q, &w.title).max(fuzzy::score(&q, &w.app_name) * 0.9);
            if s < 0.0 {
                continue;
            }
            out.push(Hit {
                kind: Kind::Window,
                title: if w.title.is_empty() { w.app_name.clone() } else { w.title.clone() },
                subtitle: w.app_name.clone(),
                hwnd: w.hwnd,
                icon_path: w.icon.clone(),
                score: s - 4.0,
                ..Hit::default()
            });
        }
    }

    if !q.is_empty() && on("search.settings") {
        for p in pages::PAGES {
            let name = tr(p.name);
            let s = pages::page_score(&q, p, &name);
            if s < 30.0 {
                continue;
            }
            out.push(Hit { kind: Kind::Setting, title: name, target: p.uri.to_owned(), score: s - 10.0, ..Hit::default() });
        }
    }

    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(40);

    if !q.is_empty() && on("search.web") {
        let eng = settings::get_int("search.engine", 0).clamp(0, ENGINES.len() as i32 - 1);
        out.push(Hit {
            kind: Kind::Web,
            title: trf!("Search %ls for “%ls”", ENGINES[eng as usize], q),
            target: web_url(eng, &q),
            score: -1000.0,
            ..Hit::default()
        });
    }
    out
}

/// Insert file hits after the instant results and before the web fallback. Returns the new
/// index of the hit that was selected (by [`Hit::key`]).
pub fn merge_files(results: &mut Vec<Hit>, files: Vec<Hit>, selected: usize) -> usize {
    if files.is_empty() {
        return selected;
    }
    let keep = results.get(selected).map(Hit::key);
    let mut at = results.len();
    if at > 0 && results[at - 1].kind == Kind::Web {
        at -= 1;
    }
    let known: std::collections::HashSet<String> = results.iter().map(|h| h.target.to_lowercase()).collect();
    let files: Vec<Hit> = files.into_iter().filter(|f| !known.contains(&f.target.to_lowercase())).collect();
    results.splice(at..at, files);
    keep.and_then(|k| results.iter().position(|h| h.key() == k)).unwrap_or(selected)
}

/// Do a hit: `admin` = Ctrl+Enter (run as administrator), `location` = Shift+Enter (open the
/// containing folder). Posts to the shell thread; call after closing the popup.
pub fn run(hit: Hit, admin: bool, location: bool) {
    runtime::post(move || run_now(&hit, admin, location));
}

fn reveal(path: &str) {
    util::open("explorer.exe", &format!("/select,\"{path}\""), false);
}

fn run_now(r: &Hit, admin: bool, location: bool) {
    match r.kind {
        Kind::App => {
            frecency::record(&format!("app:{}", r.target));
            if location {
                if r.target.contains('\\') {
                    reveal(&r.target);
                }
                return;
            }
            shell::launch(&r.target, "", admin);
        }
        Kind::Window => {
            let h = HWND(r.hwnd as *mut _);
            if unsafe { IsWindow(Some(h)) }.as_bool() {
                shell::activate(h);
            }
        }
        Kind::Setting => {
            util::open(&r.target, "", false);
        }
        Kind::File | Kind::Folder => {
            frecency::record(&format!("file:{}", r.target));
            if location {
                reveal(&r.target);
            } else {
                util::open(&r.target, "", admin && r.kind == Kind::File);
            }
        }
        Kind::Calc | Kind::Convert => {
            crate::clipboard::set_text(&r.target);
            services::notch_toast("\u{E8C8}", &tr("Copied"), &r.target, 1500);
        }
        Kind::Web => {
            if !r.target.is_empty() {
                util::open(&r.target, "", false);
            }
        }
    }
}

/// Forget the launch history (ranking of frequently used apps and files).
pub fn clear_history() {
    frecency::clear();
}

// ---- module -------------------------------------------------------------------------------------

/// Shell-thread module: settings page, hotkeys (`search.hotkey`, Win tap), app-list warm-up.
#[derive(Default)]
pub struct SearchModule {
    binds: Vec<hotkeys::HotkeyId>,
    running: bool,
}

fn open_popup() {
    if !settings::get_bool("search.enabled", true) {
        return;
    }
    if crate::popup::fullscreen_in_front() && !crate::popup::is_own_popup(shell::foreground().0 as isize) {
        return;
    }
    crate::popup::capture(false);
    snapshot_windows();
    refresh_apps();
    services::open_tool(POPUP_TOOL);
}

impl SearchModule {
    fn rebind(&mut self) {
        for id in self.binds.drain(..) {
            hotkeys::unbind(id);
        }
        if !settings::get_bool("search.enabled", true) {
            return;
        }
        let keep_start = settings::get_bool("search.keepStart", true);
        let combo = hotkeys::Combo::parse(&settings::get_str("search.hotkey", "Alt+Space"));
        if combo.valid() && !(combo.is_win_tap() && keep_start) {
            self.binds.push(hotkeys::bind("search.hotkey", "Alt+Space", open_popup));
        }
        if !keep_start && !combo.is_win_tap() {
            // Not shown in Settings: always "Win".
            self.binds.push(hotkeys::bind("search.winTapCombo", "Win", open_popup));
        }
    }

    fn register_page() {
        let web_on = || settings::get_bool("search.web", true);
        settings::page(
            "Quick search",
            "\u{E721}",
            61,
            vec![
                settings::toggle("search.enabled", "Enable quick search", true).hint("Search apps, windows, settings and files from one box."),
                settings::hotkey("search.hotkey", "Open quick search", "Alt+Space"),
                settings::toggle("search.keepStart", "Keep the Win key for the Start menu", true)
                    .hint("Turn off to also open quick search with a tap of the Win key."),
                settings::header("Results"),
                settings::toggle("search.apps", "Apps", true),
                settings::toggle("search.windows", "Open windows", true),
                settings::toggle("search.settings", "Windows settings", true),
                settings::toggle("search.files", "Files and folders (Windows Search index)", true),
                settings::toggle("search.calc", "Calculator", true),
                settings::toggle("search.convert", "Unit conversions (length, weight, temperature)", true),
                settings::toggle("search.web", "Web search", true),
                settings::choice("search.engine", "Search engine", ENGINES, 0).visible_if(web_on),
                settings::header("Apps"),
                settings::list("search.favorites", "Favourite apps", || services::open_tool(TOOL)).hint("Favourites are listed first."),
                settings::list("search.hidden", "Hidden apps", || services::open_tool(TOOL)).hint("Choose which apps appear in quick search."),
                settings::button("Clear launch history", clear_history).hint("Resets the ranking of frequently used apps and files."),
                settings::note("Keys: Up/Down choose, Enter opens, Ctrl+Enter runs as administrator, Shift+Enter opens the file location, Esc closes."),
            ],
        );
    }
}

impl Module for SearchModule {
    fn id(&self) -> &'static str {
        "search"
    }
    fn order(&self) -> i32 {
        143
    }
    fn start(&mut self) {
        Self::register_page();
        self.running = true;
        self.rebind();
        if settings::get_bool("search.enabled", true) && settings::get_bool("search.apps", true) {
            refresh_apps();
        }
    }
    fn stop(&mut self) {
        self.running = false;
        for id in self.binds.drain(..) {
            hotkeys::unbind(id);
        }
        files::shutdown();
    }
    fn on_setting(&mut self, key: &str) {
        if !self.running {
            return;
        }
        if key == settings::ALL || key == "search.enabled" || key == "search.hotkey" || key == "search.keepStart" {
            self.rebind();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(kind: Kind, t: &str) -> Hit {
        Hit { kind, title: t.into(), target: t.into(), ..Hit::default() }
    }

    #[test]
    fn files_go_before_web_and_keep_selection() {
        let mut r = vec![h(Kind::App, "a"), h(Kind::App, "b"), h(Kind::Web, "w")];
        let sel = merge_files(&mut r, vec![h(Kind::File, "f1"), h(Kind::File, "b")], 1);
        let titles: Vec<&str> = r.iter().map(|x| x.title.as_str()).collect();
        assert_eq!(titles, ["a", "b", "f1", "w"]);
        assert_eq!(sel, 1);
    }

    #[test]
    fn sections_are_contiguous_by_best_hit() {
        let mut r = vec![
            h(Kind::Window, "w1"),
            h(Kind::App, "a1"),
            h(Kind::Window, "w2"),
            h(Kind::File, "f1"),
            h(Kind::App, "a2"),
            h(Kind::Web, "web"),
            h(Kind::Folder, "d1"),
        ];
        let sel = group_by_section(&mut r, 4); // a2
        let titles: Vec<&str> = r.iter().map(|x| x.title.as_str()).collect();
        assert_eq!(titles, ["w1", "w2", "a1", "a2", "f1", "d1", "web"]);
        assert_eq!(sel, 3);
        assert_eq!(group_by_section(&mut [], 0), 0);
    }

    #[test]
    fn web_urls() {
        assert_eq!(web_url(0, "a b"), "https://www.google.com/search?q=a+b");
        assert_eq!(web_url(99, "x"), "https://www.ecosia.org/search?q=x");
    }
}
