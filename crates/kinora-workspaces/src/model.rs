//! Data model of `workspaces.json` (pure data, no Win32).
//!
//! A [`Workspace`] is a named list of [`Item`]s (apps, websites, folders, VS Code projects) plus
//! the monitor layout it was saved on ([`MonitorSig`]). Positions are stored normalised to the
//! monitor's work area ([`NRect`]) so they survive resolution, DPI and monitor changes.

use serde::{Deserialize, Serialize};

/// File format version written by this build.
pub const VERSION: u32 = 1;

/// Integer rectangle in physical screen pixels (left, top, right, bottom).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IRect {
    /// Left edge.
    pub l: i32,
    /// Top edge.
    pub t: i32,
    /// Right edge (exclusive).
    pub r: i32,
    /// Bottom edge (exclusive).
    pub b: i32,
}

impl IRect {
    /// Build from edges.
    pub const fn new(l: i32, t: i32, r: i32, b: i32) -> IRect {
        IRect { l, t, r, b }
    }
    /// Width.
    pub fn w(&self) -> i32 {
        self.r - self.l
    }
    /// Height.
    pub fn h(&self) -> i32 {
        self.b - self.t
    }
    /// Empty or inverted?
    pub fn is_empty(&self) -> bool {
        self.w() <= 0 || self.h() <= 0
    }
    /// Centre point.
    pub fn center(&self) -> (i32, i32) {
        ((self.l + self.r) / 2, (self.t + self.b) / 2)
    }
    /// Does it contain the point?
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    /// Area of the intersection with `o` (0 when disjoint).
    pub fn overlap(&self, o: &IRect) -> i64 {
        let w = (self.r.min(o.r) - self.l.max(o.l)).max(0) as i64;
        let h = (self.b.min(o.b) - self.t.max(o.t)).max(0) as i64;
        w * h
    }
}

/// Rectangle as fractions of a monitor's work area (0..1 = inside the work area).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NRect {
    /// Left, fraction of the work-area width from its left edge.
    pub x: f64,
    /// Top, fraction of the work-area height from its top edge.
    pub y: f64,
    /// Width, fraction of the work-area width.
    pub w: f64,
    /// Height, fraction of the work-area height.
    pub h: f64,
}

impl NRect {
    /// Build.
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> NRect {
        NRect { x, y, w, h }
    }
}

/// Window state to restore.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WinState {
    /// Normal window at the saved rectangle.
    #[default]
    Normal,
    /// Maximized on the saved monitor (the normal rectangle is kept for un-maximize).
    Maximized,
    /// Minimized (placed first, so it restores where it belongs).
    Minimized,
}

impl WinState {
    /// Every state, for pickers.
    pub const ALL: [WinState; 3] = [WinState::Normal, WinState::Maximized, WinState::Minimized];
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            WinState::Normal => "Normal",
            WinState::Maximized => "Maximized",
            WinState::Minimized => "Minimized",
        }
    }
}

/// What an item opens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// An app (`app_id` / `exe` + `args`).
    #[default]
    App,
    /// A website (`target` = URL), opened in `exe` when set, else in the default browser.
    Url,
    /// A folder (`target` = path) in File Explorer.
    Folder,
    /// A VS Code (or compatible editor) project folder (`target`), opened with `exe`.
    Project,
}

impl Kind {
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Kind::App => "App",
            Kind::Url => "Website",
            Kind::Folder => "Folder",
            Kind::Project => "VS Code project",
        }
    }
}

/// One entry of a workspace.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// Id unique inside its workspace.
    pub id: u64,
    /// Restored? (unticked items are kept but skipped)
    pub enabled: bool,
    /// What this item opens.
    pub kind: Kind,
    /// Display name ("Visual Studio Code", "kinora", "clinic.example.com").
    pub name: String,
    /// App id: AUMID or lower-case exe path (see `kinora_shell_core::shell::app_id_for`).
    pub app_id: String,
    /// Exe path of the app (launch target for desktop apps; may be empty for Store apps).
    pub exe: String,
    /// Extra launch arguments (browser profile, file to open…).
    pub args: String,
    /// URL / folder / project path for [`Kind::Url`], [`Kind::Folder`], [`Kind::Project`].
    pub target: String,
    /// Title of the window when it was saved (shown to the user only).
    pub title: String,
    /// Title pattern used to tell windows of the same app apart (`*` and `?` wildcards,
    /// case-insensitive; empty = any window of the app).
    pub title_pattern: String,
    /// Index into [`Workspace::monitors`].
    pub monitor: usize,
    /// Position, normalised to the monitor's work area (visible frame, without the invisible
    /// resize borders).
    pub rect: NRect,
    /// State to restore.
    pub state: WinState,
    /// Virtual-desktop GUID it was on (informational: Windows lets no app move other apps'
    /// windows between desktops).
    pub desktop: String,
    /// Wait this long before launching this item (launch order = list order).
    pub delay_ms: u32,
    /// Launch the app when no matching window exists.
    pub launch: bool,
    /// Place the window (false = only open it).
    pub place: bool,
}

impl Default for Item {
    fn default() -> Item {
        Item {
            id: 0,
            enabled: true,
            kind: Kind::App,
            name: String::new(),
            app_id: String::new(),
            exe: String::new(),
            args: String::new(),
            target: String::new(),
            title: String::new(),
            title_pattern: String::new(),
            monitor: 0,
            rect: NRect::new(0.1, 0.1, 0.8, 0.8),
            state: WinState::Normal,
            desktop: String::new(),
            delay_ms: 0,
            launch: true,
            place: true,
        }
    }
}

impl Item {
    /// Must the window title match [`Item::title_pattern`]? True when the pattern is what
    /// identifies the window: folders, projects, and apps launched with arguments (a file or a
    /// profile) — then a window of the same app with another title is not "this" window.
    pub fn strict(&self) -> bool {
        if self.title_pattern.trim().is_empty() {
            return false;
        }
        match self.kind {
            Kind::Folder | Kind::Project => true,
            Kind::Url => false,
            Kind::App => !self.args.trim().is_empty(),
        }
    }

    /// Can a window of this item be found / placed at all?
    pub fn placeable(&self) -> bool {
        self.place && (!self.app_id.is_empty() || !self.exe.is_empty())
    }
}

/// A monitor as seen when a workspace was saved.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorSig {
    /// GDI device name (`\\.\DISPLAY1`); can change between boots / docking.
    pub device: String,
    /// Monitor device interface path (stable per physical monitor + port).
    pub device_id: String,
    /// Friendly name ("LG ULTRAGEAR"), for the UI.
    pub name: String,
    /// Full monitor rectangle (physical px).
    pub rect: IRect,
    /// Work area (physical px).
    pub work: IRect,
    /// DPI scale (1.0 = 100 %).
    pub scale: f32,
    /// Primary monitor?
    pub primary: bool,
}

impl MonitorSig {
    /// Resolution `(w, h)`.
    pub fn resolution(&self) -> (i32, i32) {
        (self.rect.w(), self.rect.h())
    }
}

/// A saved set of apps and positions.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Workspace {
    /// Unique id (also used in the hotkey settings key `workspaces.hotkey.<id>`).
    pub id: u64,
    /// Name shown everywhere.
    pub name: String,
    /// Items, in launch order.
    pub items: Vec<Item>,
    /// Monitor layout when saved.
    pub monitors: Vec<MonitorSig>,
    /// Item to focus at the end (`None` = leave focus alone).
    pub focus: Option<u64>,
    /// Close other apps (only the ticked [`Workspace::close_apps`], after a confirmation).
    pub close_others: bool,
    /// App ids (or exe names) the user ticked for closing.
    pub close_apps: Vec<String>,
    /// Template key it was made from (`"dev"`, `"clinic"`, …) or empty.
    pub template: String,
    /// Unix time (s) of creation.
    pub created: u64,
}

impl Workspace {
    /// Next free item id.
    pub fn next_item_id(&self) -> u64 {
        self.items.iter().map(|i| i.id).max().unwrap_or(0) + 1
    }
    /// Enabled items.
    pub fn enabled(&self) -> impl Iterator<Item = &Item> {
        self.items.iter().filter(|i| i.enabled)
    }
    /// Push an item with a fresh id; returns the id.
    pub fn add(&mut self, mut item: Item) -> u64 {
        item.id = self.next_item_id();
        let id = item.id;
        self.items.push(item);
        id
    }
}

/// Root of `workspaces.json` (and of an exported workspace file, with one workspace).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    /// File format version.
    pub version: u32,
    /// Workspaces in display order.
    pub workspaces: Vec<Workspace>,
}

impl Default for Store {
    fn default() -> Store {
        Store { version: VERSION, workspaces: Vec::new() }
    }
}

impl Store {
    /// Next free workspace id.
    pub fn next_id(&self) -> u64 {
        self.workspaces.iter().map(|w| w.id).max().unwrap_or(0) + 1
    }
    /// Workspace by id.
    pub fn get(&self, id: u64) -> Option<&Workspace> {
        self.workspaces.iter().find(|w| w.id == id)
    }
    /// Parse JSON (tolerant: unknown fields ignored, missing fields defaulted).
    pub fn from_json(text: &str) -> Result<Store, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }
    /// Pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }
}

/// Exported single-workspace file (`*.kinora-workspace.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportFile {
    /// Always `"kinora-workspace"`.
    pub kind: String,
    /// File format version.
    pub version: u32,
    /// The workspace.
    pub workspace: Workspace,
}

impl Default for ExportFile {
    fn default() -> ExportFile {
        ExportFile { kind: EXPORT_KIND.into(), version: VERSION, workspace: Workspace::default() }
    }
}

/// [`ExportFile::kind`] marker.
pub const EXPORT_KIND: &str = "kinora-workspace";

/// Serialise one workspace for export.
pub fn export_json(ws: &Workspace) -> String {
    let f = ExportFile { kind: EXPORT_KIND.into(), version: VERSION, workspace: ws.clone() };
    serde_json::to_string_pretty(&f).unwrap_or_else(|_| "{}".into())
}

/// Parse an exported workspace (also accepts a bare workspace object, or a whole
/// `workspaces.json` with exactly one workspace).
pub fn import_json(text: &str) -> Result<Workspace, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    if v.get("kind").and_then(|k| k.as_str()) == Some(EXPORT_KIND) {
        let f: ExportFile = serde_json::from_value(v).map_err(|e| e.to_string())?;
        return Ok(f.workspace);
    }
    if let Some(list) = v.get("workspaces").and_then(|w| w.as_array()) {
        if list.len() == 1 {
            return serde_json::from_value(list[0].clone()).map_err(|e| e.to_string());
        }
        return Err("the file holds several workspaces".into());
    }
    if v.get("items").is_some() {
        return serde_json::from_value(v).map_err(|e| e.to_string());
    }
    Err("not a Kinora workspace file".into())
}
