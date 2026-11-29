//! "Archives": open ZIP / 7z / RAR / TAR(.GZ/.XZ/.BZ2/.ZST) / GZ / XZ / BZ2 / ZST, browse the
//! tree (sizes, packed sizes, dates, locks), preview a text or image entry, extract everything
//! or the selection (into a folder named after the archive, next to it, or a chosen folder);
//! create ZIP / 7z / TAR.GZ / TAR.ZST (level, password, encrypted names). Questions (overwrite,
//! zip bomb, password) and progress of the background jobs show in the "Jobs" panel.
//! Logic: `kinora_archive` (one job at a time, background priority).

use super::ui_rows::{hrow, note, row_shell, text_col};
use super::rename::{caption, checkbox, drop_zone, page_head, panel, rtl, small, status_line};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_archive::create::CreateFormat;
use kinora_archive::extract::{ConflictChoice, ExtractRequest, Resolution};
use kinora_archive::job::{self, Answer, Outcome, Question, Request, Task};
use kinora_archive::names::NameEncoding;
use kinora_archive::preview::{self, Kind as PreviewKind};
use kinora_archive::wintime::{display as fmt_date, fmt_size};
use kinora_archive::{Error, Listing};
use kinora_shell_core::{tr, trf};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "archives", title: "Archives", icon: "package", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| ArchivesView::new(window, cx)).into()
}

/// Hub routes of the Explorer menu: `archive-open:`, `archive-here:`, `archive-to:`,
/// `archive-zip:`, `archive-7z:`, `archive-new:` + `|`-joined paths.
pub fn handles(id: &str) -> bool {
    ["archive-open:", "archive-here:", "archive-to:", "archive-zip:", "archive-7z:", "archive-new:"].iter().any(|p| id.starts_with(p))
}

/// Route an Explorer request (GPUI thread): queue the job / hand the paths to the view, then
/// show the Archives page (progress and questions are there).
pub fn open_request(cx: &mut App, id: &str) {
    let (prefix, _) = id.split_once(':').unwrap_or((id, ""));
    let paths = kinora_archive::route_paths(id, prefix).unwrap_or_default();
    match prefix {
        "archive-open" => {
            if let Some(p) = paths.into_iter().next() {
                job::request(Request::Open(p));
            }
        }
        "archive-here" => {
            job::extract_here(&paths);
        }
        "archive-to" => {
            job::extract_to_folders(&paths);
        }
        "archive-zip" => {
            job::add_to(paths, CreateFormat::Zip);
        }
        "archive-7z" => {
            job::add_to(paths, CreateFormat::SevenZ);
        }
        "archive-new" => job::request(Request::Compose(paths)),
        _ => {}
    }
    crate::hub::open(cx, Some(INFO.id));
}

/// "Open with → Kinora" / a command-line path that is an archive.
pub fn open_archive(cx: &mut App, path: &str) {
    job::request(Request::Open(PathBuf::from(path)));
    crate::hub::open(cx, Some(INFO.id));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Browse,
    Create,
}

#[derive(Clone, PartialEq, Eq)]
enum Dest {
    /// `<folder>\<archive name>\`.
    OwnFolder,
    /// The archive's folder.
    Here,
    /// A chosen folder.
    Custom(PathBuf),
}

/// One row of the current folder.
#[derive(Clone)]
struct Child {
    /// Full entry path.
    path: String,
    name: String,
    is_dir: bool,
    size: u64,
    size_known: bool,
    packed: Option<u64>,
    modified: Option<std::time::SystemTime>,
    encrypted: bool,
    link: bool,
}

enum PreviewData {
    Loading,
    Text(String),
    Image(Arc<RenderImage>),
    Failed(String),
}

/// Rows shown at most (GPUI lays out every row).
const MAX_ROWS: usize = 400;

fn err_text(e: &Error) -> String {
    match e.detail() {
        Some(d) => format!("{} {d}", tr(e.english())),
        None => tr(e.english()),
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

/// Children of `cwd` (folders first, then files, natural order).
fn children(l: &Listing, cwd: &str) -> Vec<Child> {
    let prefix = if cwd.is_empty() { String::new() } else { format!("{cwd}/") };
    let mut map: BTreeMap<String, Child> = BTreeMap::new();
    for e in &l.entries {
        let Some(rest) = e.path.strip_prefix(prefix.as_str()) else { continue };
        if rest.is_empty() {
            continue;
        }
        let (head, deeper) = match rest.split_once('/') {
            Some((h, _)) => (h, true),
            None => (rest, false),
        };
        let key = head.to_lowercase();
        let c = map.entry(key).or_insert_with(|| Child {
            path: format!("{prefix}{head}"),
            name: head.to_owned(),
            is_dir: deeper || e.is_dir,
            size: 0,
            size_known: true,
            packed: None,
            modified: None,
            encrypted: false,
            link: false,
        });
        if deeper || e.is_dir {
            c.is_dir = true;
        }
        c.size += e.size;
        c.size_known &= e.size_known;
        if let Some(p) = e.packed {
            c.packed = Some(c.packed.unwrap_or(0) + p);
        }
        c.encrypted |= e.encrypted;
        if !deeper {
            c.modified = e.modified.or(c.modified);
            c.link = e.link;
        }
    }
    let mut v: Vec<Child> = map.into_values().collect();
    v.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| kinora_files::fsx::natural_cmp(&a.name, &b.name)));
    v
}

pub struct ArchivesView {
    tab: Tab,
    // ---- browse ----
    archive: Option<PathBuf>,
    listing: Option<Listing>,
    rows: Vec<Child>,
    loading: bool,
    load_error: Option<String>,
    needs_password: bool,
    password: Entity<TextField>,
    encoding: NameEncoding,
    cwd: String,
    selected: BTreeSet<String>,
    dest: Dest,
    preview: Option<(String, PreviewData)>,
    // ---- create ----
    inputs: Vec<PathBuf>,
    format: CreateFormat,
    level: u32,
    cpassword: Entity<TextField>,
    encrypt_names: bool,
    cname: Entity<TextField>,
    cname_edited: bool,
    cdir: Option<PathBuf>,
    // ---- jobs ----
    snap: job::Snapshot,
    answer_pw: Entity<TextField>,
    apply_all: bool,
    msg: Option<(String, bool)>,
    seen_finished: u64,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

impl ArchivesView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let password = cx.new(|cx| TextField::new(String::new(), "Password", window, cx));
        let cpassword = cx.new(|cx| TextField::new(String::new(), "No password", window, cx));
        let cname = cx.new(|cx| TextField::new(String::new(), "Archive name", window, cx));
        let answer_pw = cx.new(|cx| TextField::new(String::new(), "Password", window, cx));
        let subs = vec![
            cx.subscribe(&password, |v: &mut ArchivesView, _, ev: &TextEvent, cx| {
                if *ev == TextEvent::Submit && v.needs_password {
                    v.reload(cx);
                }
                cx.notify();
            }),
            cx.subscribe(&cpassword, |_: &mut ArchivesView, _, _: &TextEvent, cx| cx.notify()),
            cx.subscribe(&cname, |v: &mut ArchivesView, _, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    v.cname_edited = true;
                }
                cx.notify();
            }),
            cx.subscribe(&answer_pw, |v: &mut ArchivesView, _, ev: &TextEvent, cx| {
                if *ev == TextEvent::Submit {
                    v.answer_password(true, cx);
                }
                cx.notify();
            }),
        ];
        // Wake on job / request changes (no polling while idle).
        cx.spawn(async move |this, cx| {
            let mut seen = kinora_archive::SIGNAL.generation();
            loop {
                kinora_archive::SIGNAL.changed(seen).await;
                cx.background_executor().timer(Duration::from_millis(80)).await;
                seen = kinora_archive::SIGNAL.generation();
                if this.update(cx, |v, cx| v.refresh(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let snap = job::snapshot();
        let seen_finished = snap.finished.last().map(|f| f.id).unwrap_or(0);
        let mut v = ArchivesView {
            tab: Tab::Browse,
            archive: None,
            listing: None,
            rows: Vec::new(),
            loading: false,
            load_error: None,
            needs_password: false,
            password,
            encoding: NameEncoding::Auto,
            cwd: String::new(),
            selected: BTreeSet::new(),
            dest: Dest::OwnFolder,
            preview: None,
            inputs: Vec::new(),
            format: CreateFormat::Zip,
            level: 5,
            cpassword,
            encrypt_names: true,
            cname,
            cname_edited: false,
            cdir: None,
            snap,
            answer_pw,
            apply_all: false,
            msg: None,
            seen_finished,
            scroll: ScrollHandle::new(),
            _subs: subs,
        };
        v.take_requests(cx);
        v
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.snap = job::snapshot();
        // An extraction / creation that just finished: refresh what it touched.
        if let Some(last) = self.snap.finished.last() {
            if last.id > self.seen_finished {
                self.seen_finished = last.id;
                if let Ok(Outcome::Created(c)) = &last.result {
                    self.msg = Some((trf!("Created %ls (%ls).", file_name(&c.path), fmt_size(c.size)), false));
                }
            }
        }
        self.take_requests(cx);
        cx.notify();
    }

    fn take_requests(&mut self, cx: &mut Context<Self>) {
        for r in job::take_requests() {
            match r {
                Request::Open(p) => {
                    self.tab = Tab::Browse;
                    self.open(p, cx);
                }
                Request::Compose(paths) => {
                    self.tab = Tab::Create;
                    self.add_inputs(paths, cx);
                }
            }
        }
    }

    // ---- browse ----------------------------------------------------------------------------------

    fn open(&mut self, p: PathBuf, cx: &mut Context<Self>) {
        self.archive = Some(p);
        self.listing = None;
        self.rows.clear();
        self.cwd.clear();
        self.selected.clear();
        self.preview = None;
        self.needs_password = false;
        self.encoding = NameEncoding::Auto;
        self.password.update(cx, |f, cx| f.set_text("", cx));
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(p) = self.archive.clone() else { return };
        let pw = Some(self.password.read(cx).text().to_owned()).filter(|s| !s.is_empty());
        let enc = self.encoding;
        self.loading = true;
        self.load_error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let p2 = p.clone();
            let res = cx.background_executor().spawn(async move { kinora_archive::low_priority(|| kinora_archive::list(&kinora_archive::format::first_volume(&p2), pw.as_deref(), enc)) }).await;
            let _ = this.update(cx, |v, cx| {
                if v.archive.as_deref() != Some(p.as_path()) {
                    return;
                }
                v.loading = false;
                match res {
                    Ok(l) => {
                        v.needs_password = false;
                        v.listing = Some(l);
                        if !v.cwd.is_empty() && !v.listing.as_ref().is_some_and(|l| l.entries.iter().any(|e| e.path.starts_with(&format!("{}/", v.cwd)))) {
                            v.cwd.clear();
                        }
                        v.update_rows();
                    }
                    Err(e @ (Error::PasswordNeeded | Error::WrongPassword)) => {
                        v.needs_password = true;
                        v.listing = None;
                        v.rows.clear();
                        v.load_error = (e == Error::WrongPassword).then(|| err_text(&e));
                    }
                    Err(e) => {
                        v.listing = None;
                        v.rows.clear();
                        v.load_error = Some(err_text(&e));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn update_rows(&mut self) {
        self.rows = self.listing.as_ref().map(|l| children(l, &self.cwd)).unwrap_or_default();
    }

    fn enter(&mut self, path: String, cx: &mut Context<Self>) {
        self.cwd = path;
        self.selected.clear();
        self.update_rows();
        cx.notify();
    }

    fn up(&mut self, cx: &mut Context<Self>) {
        let up = self.cwd.rsplit_once('/').map(|(a, _)| a.to_owned()).unwrap_or_default();
        self.enter(up, cx);
    }

    fn pick_archive(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Open archive").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    let _ = this.update(cx, |v, cx| v.open(p, cx));
                }
            }
        })
        .detach();
    }

    fn pick_dest(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                if let Some(p) = paths.pop() {
                    let _ = this.update(cx, |v, cx| {
                        v.dest = Dest::Custom(p);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    fn extract(&mut self, only_selected: bool, cx: &mut Context<Self>) {
        let (Some(archive), Some(l)) = (self.archive.clone(), self.listing.as_ref()) else { return };
        let selection: Vec<String> = if only_selected {
            if self.selected.is_empty() {
                return;
            }
            self.selected.iter().cloned().collect()
        } else {
            Vec::new()
        };
        let mut req = ExtractRequest::all(archive.clone(), PathBuf::new());
        req.password = Some(self.password.read(cx).text().to_owned()).filter(|s| !s.is_empty());
        req.selection = selection;
        req.base = if only_selected { self.cwd.clone() } else { String::new() };
        req.encoding = self.encoding;
        let own = matches!(self.dest, Dest::OwnFolder);
        req.dest = match &self.dest {
            Dest::OwnFolder => kinora_archive::extract::folder_target(&archive, if only_selected { None } else { Some(l) }),
            Dest::Here => archive.parent().map(Path::to_path_buf).unwrap_or_default(),
            Dest::Custom(p) => p.clone(),
        };
        job::submit(Task::Extract { req, own_folder: own && !only_selected });
        self.msg = None;
        cx.notify();
    }

    fn show_preview(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(archive) = self.archive.clone() else { return };
        let Some(kind) = preview::kind_of(&path) else { return };
        let pw = Some(self.password.read(cx).text().to_owned()).filter(|s| !s.is_empty());
        let enc = self.encoding;
        self.preview = Some((path.clone(), PreviewData::Loading));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let p2 = path.clone();
            let max = if kind == PreviewKind::Text { 1 << 20 } else { preview::MAX_PREVIEW };
            let data = cx
                .background_executor()
                .spawn(async move {
                    kinora_archive::low_priority(|| {
                        let bytes = preview::read_entry(&archive, &p2, pw.as_deref(), enc, max)?;
                        Ok::<PreviewData, Error>(match kind {
                            PreviewKind::Text => PreviewData::Text(preview::decode_text(&bytes, 20_000)),
                            PreviewKind::Image => match image::load_from_memory(&bytes) {
                                Ok(img) => {
                                    let mut rgba = img.thumbnail(1200, 1200).to_rgba8();
                                    // GPUI wants BGRA.
                                    for px in rgba.pixels_mut() {
                                        px.0.swap(0, 2);
                                    }
                                    PreviewData::Image(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
                                }
                                Err(e) => PreviewData::Failed(e.to_string()),
                            },
                        })
                    })
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                if v.preview.as_ref().is_some_and(|(p, _)| *p == path) {
                    v.preview = Some((path, data.unwrap_or_else(|e| PreviewData::Failed(err_text(&e)))));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ---- create ----------------------------------------------------------------------------------

    fn add_inputs(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        for p in paths {
            if p.exists() && !self.inputs.iter().any(|x| kinora_files::fsx::same_path(x, &p)) {
                self.inputs.push(p);
            }
        }
        self.suggest_name(cx);
        cx.notify();
    }

    fn suggest_name(&mut self, cx: &mut Context<Self>) {
        if self.cname_edited && !self.cname.read(cx).text().trim().is_empty() {
            return;
        }
        let name = if self.inputs.is_empty() {
            String::new()
        } else {
            let d = kinora_archive::create::default_dest(&self.inputs, self.format);
            let n = file_name(&d);
            n.strip_suffix(self.format.ext()).unwrap_or(&n).to_owned()
        };
        self.cname.update(cx, |f, cx| f.set_text(name, cx));
        self.cname_edited = false;
    }

    fn pick_inputs(&mut self, folders: bool, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: !folders, directories: folders, multiple: true, prompt: Some(if folders { tr("Add folder") } else { tr("Add files") }.into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |v, cx| v.add_inputs(paths, cx));
            }
        })
        .detach();
    }

    fn pick_cdir(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    v.cdir = paths.pop();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.inputs.is_empty() {
            return;
        }
        let name = self.cname.read(cx).text().trim().to_owned();
        let name = if name.is_empty() { "Archive".to_owned() } else { name };
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            self.msg = Some((tr("The archive name cannot contain \\ / : * ? \" < > |"), true));
            cx.notify();
            return;
        }
        let dir = self.cdir.clone().or_else(|| self.inputs[0].parent().map(Path::to_path_buf)).unwrap_or_default();
        let dest = dir.join(kinora_archive::create::with_ext(&name, self.format));
        let pw = Some(self.cpassword.read(cx).text().to_owned()).filter(|s| !s.is_empty() && self.format.password());
        job::submit(Task::Create(kinora_archive::create::CreateRequest {
            inputs: self.inputs.clone(),
            dest,
            format: self.format,
            level: self.level,
            password: pw,
            encrypt_names: self.encrypt_names,
        }));
        self.msg = None;
        cx.notify();
    }

    // ---- questions -------------------------------------------------------------------------------

    fn answer_password(&mut self, ok: bool, cx: &mut Context<Self>) {
        let pw = self.answer_pw.read(cx).text().to_owned();
        self.answer_pw.update(cx, |f, cx| f.set_text("", cx));
        job::answer(Answer::Password(if ok && !pw.is_empty() { Some(pw) } else { None }));
    }

    fn conflict(&mut self, r: Resolution) {
        job::answer(Answer::Conflict(ConflictChoice { resolution: r, all: self.apply_all }));
        self.apply_all = false;
    }

    // ---- rendering -------------------------------------------------------------------------------

    fn browse(&self, cx: &mut Context<Self>) -> Div {
        let mut col = div().flex().flex_col().gap(px(14.));
        let open_btn = button("arc-open", t("Open archive…")).child(icon("package", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick_archive(cx)));
        let Some(archive) = self.archive.clone() else {
            return col
                .child(hrow().gap(px(6.)).child(open_btn))
                .child(drop_zone("arc-drop", "package", "Drop an archive here").on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| {
                    if let Some(p) = paths.paths().first() {
                        v.open(p.clone(), cx);
                    }
                })))
                .child(note(tr("ZIP, 7z, RAR, TAR, TAR.GZ, TAR.XZ, TAR.BZ2, TAR.ZST, GZ, XZ, BZ2 and ZST.")));
        };
        // Header: name, facts, reload / close.
        let facts = match &self.listing {
            Some(l) => {
                let mut f = vec![
                    l.format.map(|f| f.label().to_owned()).unwrap_or_default(),
                    trf!("%d files", l.file_count() as i32),
                    if l.sizes_known() { trf!("%ls unpacked", fmt_size(l.total_size())) } else { tr("unpacked size unknown") },
                    trf!("%ls packed", fmt_size(l.archive_size)),
                ];
                if l.solid {
                    f.push(tr("solid"));
                }
                if l.encrypted_names {
                    f.push(tr("encrypted names"));
                } else if l.any_encrypted() {
                    f.push(tr("password protected"));
                }
                if l.multi_volume {
                    f.push(tr("multi-volume"));
                }
                f.join(" · ")
            }
            None if self.loading => tr("Reading…"),
            None => String::new(),
        };
        let a2 = archive.clone();
        col = col.child(
            panel(v(file_name(&archive)))
                .child(
                    hrow()
                        .gap(px(6.))
                        .child(div().flex_1().min_w_0().child(small(facts)))
                        .child(icon_button("arc-reveal", "folder", 11.).on_click(move |_, _, _| kinora_files::fsx::reveal(&a2)))
                        .child(icon_button("arc-reload", "refresh", 11.).on_click(cx.listener(|v, _, _, cx| v.reload(cx))))
                        .child(open_btn)
                        .child(icon_button("arc-close", "x", 10.).on_click(cx.listener(|v, _, _, cx| {
                            v.archive = None;
                            v.listing = None;
                            v.rows.clear();
                            v.preview = None;
                            cx.notify();
                        }))),
                )
                .when_some(self.load_error.clone(), |d, e| d.child(status_line(&(e, true))))
                .when(self.needs_password || self.listing.as_ref().is_some_and(|l| l.any_encrypted()), |d| {
                    d.child(
                        hrow()
                            .gap(px(8.))
                            .child(icon("lock", 13., MUTED))
                            .child(div().w(px(240.)).flex_none().child(self.password.clone()))
                            .when(self.needs_password, |d| d.child(primary_button("arc-unlock", t("Unlock")).on_click(cx.listener(|v, _, _, cx| v.reload(cx)))))
                            .child(div().flex_1().min_w_0().child(small(if self.needs_password { tr("The file names are encrypted: enter the password to see them.") } else { tr("Used to extract and preview protected files.") }))),
                    )
                })
                .when(self.listing.as_ref().is_some_and(|l| l.legacy_names.is_some()), |d| {
                    let mut chips = hrow().gap(px(4.)).child(caption("File names"));
                    for e in NameEncoding::ALL {
                        chips = chips.child(chip(SharedString::from(format!("arc-enc-{}", e.label())), t(e.label()), self.encoding == e).on_click(cx.listener(move |v, _, _, cx| {
                            v.encoding = e;
                            v.reload(cx);
                        })));
                    }
                    d.child(chips).child(small(tr("Old ZIP files store names in the language of the PC that made them. If names look wrong, try another setting.")))
                }),
        );
        let Some(listing) = &self.listing else { return col };
        // Breadcrumb + rows.
        let crumb = if self.cwd.is_empty() { file_name(&archive) } else { format!("{} / {}", file_name(&archive), self.cwd.replace('/', " / ")) };
        let all_sel = !self.rows.is_empty() && self.rows.iter().all(|r| self.selected.contains(&r.path));
        let mut list = div().flex().flex_col();
        for (i, c) in self.rows.iter().take(MAX_ROWS).enumerate() {
            let on = self.selected.contains(&c.path);
            let path = c.path.clone();
            let path2 = c.path.clone();
            let path3 = c.path.clone();
            let is_dir = c.is_dir;
            let detail = {
                let mut parts = Vec::new();
                if c.size_known {
                    parts.push(fmt_size(c.size));
                } else {
                    parts.push(tr("size unknown"));
                }
                if let Some(p) = c.packed {
                    parts.push(trf!("%ls packed", fmt_size(p)));
                }
                if let Some(m) = c.modified {
                    parts.push(fmt_date(m));
                }
                if c.link {
                    parts.push(tr("link (not extracted)"));
                }
                parts.join(" · ")
            };
            let can_preview = !is_dir && !c.link && preview::kind_of(&c.name).is_some();
            list = list.child(
                row_shell(("arc-row", i))
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(RAISE)))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if is_dir {
                            v.enter(path.clone(), cx);
                        } else {
                            if !v.selected.remove(&path) {
                                v.selected.insert(path.clone());
                            }
                            cx.notify();
                        }
                    }))
                    .child(div().id(("arc-check", i)).child(checkbox(on)).on_press(cx.listener(move |v, _, _, cx| {
                        if !v.selected.remove(&path2) {
                            v.selected.insert(path2.clone());
                        }
                        cx.notify();
                    })))
                    .child(icon(if is_dir { "folder" } else { "file" }, 14., if is_dir { ZOOM } else { MUTED }))
                    .child(text_col(c.name.clone(), detail))
                    .when(c.encrypted, |d| d.child(icon("lock", 12., MUTED)))
                    .when(can_preview, |d| d.child(icon_button(("arc-prev", i), "eye", 11.).on_press(cx.listener(move |v, _, _, cx| v.show_preview(path3.clone(), cx)))))
                    .when(is_dir, |d| d.child(icon("chevron-right", 11., FAINT))),
            );
        }
        let more = self.rows.len().saturating_sub(MAX_ROWS);
        let sel_n = self.selected.len();
        let dest_text = match &self.dest {
            Dest::OwnFolder => kinora_archive::extract::folder_target(&archive, Some(listing)).display().to_string(),
            Dest::Here => archive.parent().map(|p| p.display().to_string()).unwrap_or_default(),
            Dest::Custom(p) => p.display().to_string(),
        };
        let busy_here = self.snap.running.as_ref().is_some_and(|r| r.task.is_extract() && r.task.archive() == archive.as_path());
        col = col.child(
            panel(v(crumb))
                .child(
                    hrow()
                        .gap(px(6.))
                        .when(!self.cwd.is_empty(), |d| d.child(button("arc-up", t("Up")).child(icon("chevron-left", 11., FG)).on_click(cx.listener(|v, _, _, cx| v.up(cx)))))
                        .child(div().id("arc-all").flex().items_center().gap(px(6.)).cursor_pointer().child(checkbox(all_sel)).child(small(tr("Select all"))).on_click(cx.listener(move |v, _, _, cx| {
                            if all_sel {
                                v.selected.clear();
                            } else {
                                let paths: Vec<String> = v.rows.iter().map(|r| r.path.clone()).collect();
                                v.selected.extend(paths);
                            }
                            cx.notify();
                        })))
                        .child(div().flex_1())
                        .child(small(tf!("%d items", self.rows.len() as i32))),
                )
                .when(self.rows.is_empty(), |d| d.child(note(tr("This folder is empty."))))
                .child(list)
                .when(more > 0, |d| d.child(small(trf!("%d more items are not shown. Extract the folder to see them all.", more as i32)))),
        );
        // Preview.
        if let Some((p, data)) = &self.preview {
            let body: AnyElement = match data {
                PreviewData::Loading => small(tr("Reading…")).into_any_element(),
                PreviewData::Failed(e) => status_line(&(trf!("No preview: %ls", e.clone()), true)).into_any_element(),
                PreviewData::Text(s) => div()
                    .id("arc-prev-text")
                    .max_h(px(360.))
                    .overflow_y_scroll()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(rgb(BG))
                    .text_size(px(12.))
                    .font_family("Consolas")
                    .text_color(rgb(FG))
                    .child(crate::rtl_text::para_auto(s.clone()))
                    .into_any_element(),
                PreviewData::Image(img_src) => div().flex().justify_center().child(img(ImageSource::Render(img_src.clone())).max_w_full().max_h(px(420.))).into_any_element(),
            };
            col = col.child(
                panel(tf!("Preview: %ls", p.rsplit('/').next().unwrap_or(p).to_owned()))
                    .child(hrow().child(div().flex_1()).child(icon_button("arc-prev-close", "x", 10.).on_click(cx.listener(|v, _, _, cx| {
                        v.preview = None;
                        cx.notify();
                    }))))
                    .child(body),
            );
        }
        // Extract.
        col.child(
            panel(t("Extract"))
                .child(
                    hrow()
                        .gap(px(6.))
                        .flex_wrap()
                        .child(chip("arc-dest-own", tf!("To folder “%ls”", kinora_archive::format::base_name(&archive)), self.dest == Dest::OwnFolder).on_click(cx.listener(|v, _, _, cx| {
                            v.dest = Dest::OwnFolder;
                            cx.notify();
                        })))
                        .child(chip("arc-dest-here", t("Here, next to the archive"), self.dest == Dest::Here).on_click(cx.listener(|v, _, _, cx| {
                            v.dest = Dest::Here;
                            cx.notify();
                        })))
                        .child(chip("arc-dest-pick", t("Choose folder…"), matches!(self.dest, Dest::Custom(_))).on_click(cx.listener(|v, _, _, cx| v.pick_dest(cx)))),
                )
                .child(div().overflow_hidden().whitespace_nowrap().text_ellipsis().child(small(dest_text)))
                .child(
                    hrow()
                        .gap(px(8.))
                        .child(div().flex_1().child(small(tr("Existing files are never replaced without asking. Unsafe paths and links in the archive are skipped."))))
                        .child(button("arc-ex-sel", tf!("Extract selected (%d)", sel_n as i32)).when(sel_n == 0, |d| d.opacity(0.4).cursor_default()).on_click(cx.listener(|v, _, _, cx| v.extract(true, cx))))
                        .child(primary_button("arc-ex-all", if busy_here { t("Working…") } else { t("Extract all") }).on_click(cx.listener(|v, _, _, cx| v.extract(false, cx)))),
                ),
        )
    }

    fn create_tab(&self, cx: &mut Context<Self>) -> Div {
        let mut inputs = div().flex().flex_col();
        for (i, p) in self.inputs.iter().enumerate() {
            let detail = p.parent().map(|d| d.display().to_string()).unwrap_or_default();
            inputs = inputs.child(
                row_shell(("arc-in", i))
                    .child(icon(if p.is_dir() { "folder" } else { "file" }, 14., MUTED))
                    .child(text_col(file_name(p), detail))
                    .child(icon_button(("arc-in-x", i), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                        if i < v.inputs.len() {
                            v.inputs.remove(i);
                        }
                        v.suggest_name(cx);
                        cx.notify();
                    }))),
            );
        }
        let mut formats = hrow().gap(px(4.)).flex_wrap();
        for f in CreateFormat::ALL {
            formats = formats.child(chip(SharedString::from(format!("arc-fmt-{}", f.label())), f.label(), self.format == f).on_click(cx.listener(move |v, _, _, cx| {
                v.format = f;
                v.suggest_name(cx);
                cx.notify();
            })));
        }
        formats = formats.child(chip("arc-fmt-rar", "RAR", false).opacity(0.45).on_click(cx.listener(|v, _, _, cx| {
            v.msg = Some((tr("RAR archives cannot be created: RAR is a proprietary format. Kinora opens and extracts them. Use 7z (smaller) or ZIP (opens everywhere) instead."), true));
            cx.notify();
        })));
        let mut levels = hrow().gap(px(4.));
        for (lv, label) in [(0u32, "Store"), (1, "Fast"), (5, "Normal"), (9, "Maximum")] {
            levels = levels.child(chip(("arc-lv", lv as usize), t(label), self.level == lv).on_click(cx.listener(move |v, _, _, cx| {
                v.level = lv;
                cx.notify();
            })));
        }
        let fmt = self.format;
        let has_pw = !self.cpassword.read(cx).text().is_empty();
        let dir_text = match &self.cdir {
            Some(d) => d.display().to_string(),
            None => tr("Next to the first item"),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                panel(tf!("Files and folders (%d)", self.inputs.len() as i32))
                    .child(
                        hrow()
                            .gap(px(6.))
                            .child(button("arc-add-files", t("Add files…")).child(icon("file", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick_inputs(false, cx))))
                            .child(button("arc-add-dir", t("Add folder…")).child(icon("folder", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick_inputs(true, cx)))),
                    )
                    .child(inputs)
                    .when(self.inputs.is_empty(), |d| {
                        d.child(drop_zone("arc-in-drop", "package", "Drop files and folders here").on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| v.add_inputs(paths.paths().to_vec(), cx))))
                    }),
            )
            .child(
                panel(t("Options"))
                    .child(hrow().gap(px(8.)).child(div().w(px(110.)).flex_none().child(caption("Format"))).child(formats))
                    .child(small(match fmt {
                        CreateFormat::Zip => tr("ZIP opens everywhere, also without Kinora."),
                        CreateFormat::SevenZ => tr("7z makes smaller files; it can also hide the file names."),
                        CreateFormat::TarGz => tr("TAR.GZ is common on Linux and macOS. No password."),
                        CreateFormat::TarZst => tr("TAR.ZST is fast and small. No password."),
                    }))
                    .child(hrow().gap(px(8.)).child(div().w(px(110.)).flex_none().child(caption("Compression"))).child(levels))
                    .when(fmt.password(), |d| {
                        d.child(hrow().gap(px(8.)).child(div().w(px(110.)).flex_none().child(caption("Password"))).child(div().w(px(240.)).flex_none().child(self.cpassword.clone())).child(div().flex_1().min_w_0().child(small(tr("AES-256. Keep it safe: it cannot be recovered.")))))
                    })
                    .when(fmt == CreateFormat::SevenZ && has_pw, |d| {
                        d.child(toggle_row("arc-enc-names", tr("Encrypt file names too"), self.encrypt_names).on_click(cx.listener(|v, _, _, cx| {
                            v.encrypt_names = !v.encrypt_names;
                            cx.notify();
                        })))
                    })
                    .when(fmt == CreateFormat::Zip && has_pw, |d| d.child(small(tr("In a ZIP file the names of the files stay visible. Use 7z to hide them.")))),
            )
            .child(
                panel(t("Save"))
                    .child(hrow().gap(px(8.)).child(div().w(px(110.)).flex_none().child(caption("Name"))).child(div().flex_1().child(self.cname.clone())).child(small(fmt.ext().to_owned())))
                    .child(
                        hrow()
                            .gap(px(6.))
                            .flex_wrap()
                            .child(chip("arc-cdir-next", t("Next to the first item"), self.cdir.is_none()).on_click(cx.listener(|v, _, _, cx| {
                                v.cdir = None;
                                cx.notify();
                            })))
                            .child(chip("arc-cdir-pick", t("In a folder…"), self.cdir.is_some()).on_click(cx.listener(|v, _, _, cx| v.pick_cdir(cx))))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(small(dir_text))),
                    )
                    .child(
                        hrow()
                            .gap(px(8.))
                            .child(div().flex_1().child(small(tr("An existing archive is never replaced: a new name is used."))))
                            .child(primary_button("arc-create", t("Create archive")).when(self.inputs.is_empty(), |d| d.opacity(0.4).cursor_default()).on_click(cx.listener(|v, _, _, cx| v.create(cx)))),
                    ),
            )
    }

    fn jobs(&self, cx: &mut Context<Self>) -> Option<Div> {
        let s = &self.snap;
        if s.running.is_none() && s.queued.is_empty() && s.finished.is_empty() {
            return None;
        }
        let mut p = panel(t("Jobs"));
        if let Some(r) = &s.running {
            let title = if r.task.is_extract() { tf!("Extracting %ls", r.task.archive_name()) } else { tf!("Creating %ls", r.task.archive_name()) };
            let frac = r.progress.fraction();
            let amount = match r.progress.total {
                Some(t) => trf!("%ls of %ls", fmt_size(r.progress.done), fmt_size(t)),
                None => fmt_size(r.progress.done),
            };
            let id = r.id;
            p = p
                .child(hrow().gap(px(8.)).child(icon("package", 14., ZOOM)).child(text_col(title, r.progress.current.clone())).child(small(amount)).child(button("arc-job-cancel", t("Cancel")).on_click(move |_, _, _| job::cancel(id))))
                .child(
                    div().relative().h(px(4.)).w_full().rounded_full().bg(rgb(LINE)).child(
                        div().absolute().top_0().when(rtl(), |d| d.right_0()).when(!rtl(), |d| d.left_0()).h_full().rounded_full().bg(rgb(ZOOM)).w(relative(frac.unwrap_or(0.25) as f32)),
                    ),
                );
            if let Some(q) = &r.question {
                p = p.child(self.question(q, cx));
            }
        }
        if !s.queued.is_empty() {
            p = p.child(small(trf!("%d more waiting", s.queued.len() as i32)));
        }
        let mut done = div().flex().flex_col();
        for (i, f) in s.finished.iter().rev().take(6).enumerate() {
            let (ok, text, open): (bool, String, Option<PathBuf>) = match &f.result {
                Ok(Outcome::Extracted(sum)) => {
                    let mut t = trf!("%d files extracted to %ls", sum.files as i32, sum.dest.display().to_string());
                    if sum.kept > 0 {
                        t.push_str(" · ");
                        t.push_str(&trf!("%d kept", sum.kept as i32));
                    }
                    if !sum.skipped.is_empty() {
                        t.push_str(" · ");
                        t.push_str(&trf!("%d skipped", sum.skipped.len() as i32));
                        let first: Vec<String> = sum.skipped.iter().take(3).map(|(n, why)| format!("{n} ({})", tr(why))).collect();
                        t.push_str(": ");
                        t.push_str(&first.join(", "));
                    }
                    (true, t, Some(sum.dest.clone()))
                }
                Ok(Outcome::Created(c)) => {
                    let mut t = trf!("%ls: %d files, %ls", file_name(&c.path), c.files as i32, fmt_size(c.size));
                    if !c.skipped_links.is_empty() {
                        t.push_str(" · ");
                        t.push_str(&trf!("%d links left out", c.skipped_links.len() as i32));
                    }
                    (true, t, Some(c.path.clone()))
                }
                Err(Error::Cancelled) => (false, trf!("%ls: %ls", f.task.archive_name(), tr("Stopped.")), None),
                Err(e) => (false, trf!("%ls: %ls", f.task.archive_name(), err_text(e)), None),
            };
            let is_created = matches!(f.result, Ok(Outcome::Created(_)));
            done = done.child(
                row_shell(("arc-done", i))
                    .child(icon(if ok { "status-ok" } else { "status-fail" }, 13., if ok { OK } else { REC }))
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(if ok { FG } else { REC })).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(text)))
                    .when_some(open, |d, p| {
                        d.child(icon_button(("arc-done-open", i), "folder", 11.).on_click(move |_, _, _| {
                            if is_created {
                                kinora_files::fsx::reveal(&p)
                            } else {
                                kinora_files::fsx::open(&p)
                            }
                        }))
                    }),
            );
        }
        if !s.finished.is_empty() {
            p = p.child(done).child(hrow().child(div().flex_1()).child(button("arc-clear", t("Clear list")).on_click(|_, _, _| job::clear_finished())));
        }
        Some(p)
    }

    fn question(&self, q: &Question, cx: &mut Context<Self>) -> Div {
        let shell = div().flex().flex_col().gap(px(8.)).p(px(12.)).rounded(px(10.)).bg(rgb(RAISE)).border_1().border_color(rgb(ZOOM));
        match q {
            Question::Conflict(c) => {
                let side = |size: Option<u64>, m: Option<std::time::SystemTime>| {
                    let mut s = size.map(fmt_size).unwrap_or_else(|| tr("size unknown"));
                    if let Some(m) = m {
                        s.push_str(" · ");
                        s.push_str(&fmt_date(m));
                    }
                    s
                };
                shell
                    .child(div().text_size(px(13.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(trf!("“%ls” already exists.", file_name(&c.target)))))
                    .child(small(trf!("On disk: %ls", side(Some(c.existing_size), c.existing_modified))))
                    .child(small(trf!("In the archive: %ls", side(c.new_size, c.new_modified))))
                    .child(
                        hrow()
                            .gap(px(6.))
                            .flex_wrap()
                            .child(primary_button("arc-q-over", t("Replace")).on_click(cx.listener(|v, _, _, _| v.conflict(Resolution::Overwrite))))
                            .child(button("arc-q-skip", t("Skip")).on_click(cx.listener(|v, _, _, _| v.conflict(Resolution::Skip))))
                            .child(button("arc-q-rename", t("Keep both")).on_click(cx.listener(|v, _, _, _| v.conflict(Resolution::Rename))))
                            .child(div().id("arc-q-all").flex().items_center().gap(px(6.)).cursor_pointer().child(checkbox(self.apply_all)).child(small(tr("Do this for all"))).on_click(cx.listener(|v, _, _, cx| {
                                v.apply_all = !v.apply_all;
                                cx.notify();
                            }))),
                    )
            }
            Question::Bomb(b) => shell
                .child(div().text_size(px(13.)).text_color(rgb(REC)).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(if b.runtime {
                    trf!("This archive has already written %ls, more than it said it holds (%ls archive).", fmt_size(b.expanded), fmt_size(b.archive))
                } else {
                    trf!("This archive expands to %ls (%d entries) from a %ls file.", fmt_size(b.expanded), b.entries as i32, fmt_size(b.archive))
                })))
                .child(small(tr("That can be a \"zip bomb\" made to fill your disk. Go on only if you trust it.")))
                .child(
                    hrow()
                        .gap(px(6.))
                        .child(primary_button("arc-q-stop", t("Stop")).on_click(|_, _, _| job::answer(Answer::Bomb(false))))
                        .child(button("arc-q-go", t("Extract anyway")).on_click(|_, _, _| job::answer(Answer::Bomb(true)))),
                ),
            Question::Password { archive, wrong } => shell
                .child(div().text_size(px(13.)).text_color(rgb(if *wrong { REC } else { FG })).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(if *wrong {
                    trf!("Wrong password for %ls. Try again:", file_name(archive))
                } else {
                    trf!("%ls needs a password:", file_name(archive))
                })))
                .child(
                    hrow()
                        .gap(px(6.))
                        .child(icon("lock", 13., MUTED))
                        .child(div().w(px(240.)).flex_none().child(self.answer_pw.clone()))
                        .child(primary_button("arc-q-pw", t("OK")).on_click(cx.listener(|v, _, _, cx| v.answer_password(true, cx))))
                        .child(button("arc-q-pw-no", t("Cancel")).on_click(cx.listener(|v, _, _, cx| v.answer_password(false, cx)))),
                ),
        }
    }
}

impl Render for ArchivesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = hrow()
            .gap(px(4.))
            .child(chip("arc-tab-browse", t("Open and extract"), self.tab == Tab::Browse).on_click(cx.listener(|v, _, _, cx| {
                v.tab = Tab::Browse;
                cx.notify();
            })))
            .child(chip("arc-tab-create", t("Create archive"), self.tab == Tab::Create).on_click(cx.listener(|v, _, _, cx| {
                v.tab = Tab::Create;
                cx.notify();
            })));
        let body = match self.tab {
            Tab::Browse => self.browse(cx),
            Tab::Create => self.create_tab(cx),
        };
        let jobs = self.jobs(cx);
        let tab = self.tab;
        div()
            .id("archives-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(SP_PAGE))
            .flex()
            .flex_col()
            .gap(px(14.))
            .font_family(ui_font())
            .on_drop(cx.listener(move |v, paths: &ExternalPaths, _, cx| {
                let paths = paths.paths().to_vec();
                // One archive dropped on the browser opens it; anything else goes to "Create".
                if tab == Tab::Browse && paths.len() == 1 && kinora_archive::is_archive(&paths[0].to_string_lossy()) {
                    v.open(paths[0].clone(), cx);
                } else {
                    v.tab = Tab::Create;
                    v.add_inputs(paths, cx);
                }
            }))
            .child(page_head("Archives", "Open, extract and create ZIP, 7z, RAR and TAR files. Extraction never writes outside the folder you choose."))
            .child(tabs)
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .when_some(jobs, |d, j| d.child(j))
            .child(body)
    }
}
