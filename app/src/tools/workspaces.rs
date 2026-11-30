//! Workspaces tool: save the open apps with their window positions ("Save current layout as…"),
//! edit what a workspace opens (remove windows, launch arguments, title rules, monitor, position,
//! state, delays, websites / folders / VS Code projects), restore with one click, start from a
//! template, export / import, pick the startup workspace, and answer the "close other apps"
//! confirmation. Logic: `kinora_workspaces::api`; restores run on a worker thread and this view
//! only polls their progress while it is open.

use super::game::{card, hrow, muted, rtl, switch_row, Input, InputEvent};
use super::{Group, ToolInfo};
use crate::rtl_text::{self, t, v};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_shell_core::{services, settings, tr, trf};
use kinora_workspaces::api::{self, PendingClose, Progress, RunningApp, Source};
use kinora_workspaces::geom::Preset;
use kinora_workspaces::model::{Item, Kind, WinState, Workspace};
use kinora_workspaces::templates::TEMPLATES;
use std::time::Duration;

pub const INFO: ToolInfo = ToolInfo { id: "workspaces", title: "Workspaces", icon: "layout", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| WorkspacesView::new(window, cx)).into()
}

// Input fields.
const F_SAVE: usize = 0;
const F_NAME: usize = 1;
const F_ARGS: usize = 2;
const F_PATTERN: usize = 3;
const F_TARGET: usize = 4;
const F_URL: usize = 5;
const FIELDS: usize = 6;

const DELAYS: [u32; 5] = [0, 1000, 2000, 5000, 10000];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    None,
    AddApp,
    CloseApps,
}

pub struct WorkspacesView {
    list: Vec<Workspace>,
    ver: u64,
    pver: u64,
    progress: Option<Progress>,
    pending: Option<PendingClose>,
    inputs: Vec<Input>,
    naming: bool,
    busy: Option<&'static str>,
    draft: Option<Workspace>,
    expanded: Option<u64>,
    adding_url: bool,
    running: Option<Vec<RunningApp>>,
    loading_running: bool,
    pick: Pick,
    confirm_delete: Option<u64>,
    message: Option<(String, bool)>,
}

fn kind_icon(k: Kind) -> &'static str {
    match k {
        Kind::App => "window",
        Kind::Url => "globe",
        Kind::Folder => "folder",
        Kind::Project => "file",
    }
}

/// Short name for an app id in the close list.
fn short_app(id: &str) -> String {
    if id.contains('\\') {
        let n = id.rsplit('\\').next().unwrap_or(id);
        n.strip_suffix(".exe").unwrap_or(n).to_owned()
    } else {
        let n = id.split('!').next().unwrap_or(id);
        let n = n.split('_').next().unwrap_or(n);
        n.rsplit('.').next().unwrap_or(n).to_owned()
    }
}

/// Move-up / move-down button (the chevron points down; turned over for up).
fn arrow(id: impl Into<ElementId>, up: bool) -> Stateful<Div> {
    let ic = icon("chevron", 12., FG);
    let ic = if up { ic.with_transformation(Transformation::rotate(radians(std::f32::consts::PI))) } else { ic };
    div().id(id).flex_none().flex().items_center().justify_center().size(px(24.)).rounded(px(8.)).cursor_pointer().hover(|s| s.bg(rgb(RAISE2))).child(ic)
}

fn documents_dir() -> std::path::PathBuf {
    std::env::var_os("USERPROFILE").map(|p| std::path::PathBuf::from(p).join("Documents")).unwrap_or_else(kinora_shell_core::util::data_dir)
}

fn summary(ws: &Workspace) -> String {
    let n = ws.enabled().count();
    let mut parts = vec![if n == 1 { tr("1 app") } else { trf!("%d apps", n) }];
    let mons = ws.items.iter().filter(|i| i.enabled).map(|i| i.monitor).collect::<std::collections::BTreeSet<_>>().len();
    if mons > 1 {
        parts.push(trf!("%d monitors", mons));
    }
    let hk = api::hotkey(ws.id);
    if !hk.trim().is_empty() {
        parts.push(hk);
    }
    if ws.close_others && !ws.close_apps.is_empty() {
        parts.push(tr("Closes other apps"));
    }
    parts.join(" · ")
}

fn item_detail(ws: &Workspace, it: &Item) -> String {
    let mut parts: Vec<String> = Vec::new();
    match it.kind {
        Kind::Url | Kind::Folder | Kind::Project => parts.push(it.target.clone()),
        Kind::App => {
            let e = api::exe_name(it);
            if !e.is_empty() {
                parts.push(e);
            }
        }
    }
    if it.place {
        parts.push(api::monitor_label(ws, it.monitor));
        parts.push(Preset::of(&it.rect).map(|p| tr(p.label())).unwrap_or_else(|| tr("As saved")));
        if it.state != WinState::Normal {
            parts.push(tr(it.state.label()));
        }
    } else {
        parts.push(tr("Only opened"));
    }
    if it.delay_ms > 0 {
        parts.push(trf!("waits %d s", it.delay_ms / 1000));
    }
    if !it.args.trim().is_empty() {
        parts.push(it.args.trim().to_owned());
    }
    parts.join(" · ")
}

impl WorkspacesView {
    fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let me = WorkspacesView {
            list: api::list(),
            ver: api::version(),
            pver: api::progress_version(),
            progress: api::progress(),
            pending: api::pending_close(),
            inputs: (0..FIELDS).map(|_| Input::new(cx)).collect(),
            naming: false,
            busy: None,
            draft: None,
            expanded: None,
            adding_url: false,
            running: None,
            loading_running: false,
            pick: Pick::None,
            confirm_delete: None,
            message: None,
        };
        let rx = settings::subscribe();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let mut changed = false;
            while let Ok(k) = rx.try_recv() {
                changed |= k.starts_with("workspaces.") || k == settings::ALL || k == "general.language";
            }
            let r = this.update(cx, |v, cx| {
                let ver = api::version();
                if ver != v.ver {
                    v.ver = ver;
                    v.list = api::list();
                    changed = true;
                }
                let pver = api::progress_version();
                if pver != v.pver {
                    v.pver = pver;
                    v.progress = api::progress();
                    v.pending = api::pending_close();
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
            });
            if r.is_err() {
                break;
            }
        })
        .detach();
        me
    }

    // ---- inputs ----

    fn input_box(&self, f: usize, placeholder: &str, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        self.inputs[f]
            .render(("ws-in", f), placeholder, window)
            .on_click(cx.listener(move |v, _, window, _| {
                let h = v.inputs[f].focus.clone();
                window.focus(&h);
            }))
            .on_key_down(cx.listener(move |v, ev: &KeyDownEvent, _, cx| {
                match v.inputs[f].key(ev, cx) {
                    InputEvent::Changed => v.input_changed(f),
                    InputEvent::Submit => v.input_submit(f, cx),
                    InputEvent::Cancel => v.input_cancel(f),
                    InputEvent::Moved | InputEvent::None => {}
                }
                cx.stop_propagation();
                cx.notify();
            }))
    }

    fn input_changed(&mut self, f: usize) {
        match f {
            F_NAME => {
                let name = self.inputs[F_NAME].text().to_owned();
                if let Some(d) = self.draft.as_mut() {
                    d.name = name;
                }
            }
            F_ARGS | F_PATTERN | F_TARGET => self.store_expanded(),
            _ => {}
        }
    }

    fn input_submit(&mut self, f: usize, cx: &mut Context<Self>) {
        match f {
            F_SAVE => self.capture(cx),
            F_URL => self.add_url(cx),
            F_NAME => self.save_draft(),
            _ => {}
        }
    }

    fn input_cancel(&mut self, f: usize) {
        match f {
            F_SAVE => self.naming = false,
            F_URL => self.adding_url = false,
            _ => {}
        }
    }

    /// Write the expanded item's text fields back into the draft.
    fn store_expanded(&mut self) {
        let Some(eid) = self.expanded else { return };
        let (a, p, tg) = (self.inputs[F_ARGS].text().to_owned(), self.inputs[F_PATTERN].text().to_owned(), self.inputs[F_TARGET].text().to_owned());
        if let Some(it) = self.draft.as_mut().and_then(|d| d.items.iter_mut().find(|i| i.id == eid)) {
            it.args = a;
            it.title_pattern = p;
            if it.kind != Kind::App {
                it.target = tg;
            }
        }
    }

    fn expand(&mut self, id: Option<u64>) {
        self.store_expanded();
        self.expanded = id;
        if let Some(it) = id.and_then(|id| self.draft.as_ref().and_then(|d| d.items.iter().find(|i| i.id == id))) {
            self.inputs[F_ARGS].set_text(&it.args);
            self.inputs[F_PATTERN].set_text(&it.title_pattern);
            self.inputs[F_TARGET].set_text(&it.target);
        }
    }

    fn edit_item(&mut self, id: u64, f: impl FnOnce(&mut Item)) {
        if let Some(it) = self.draft.as_mut().and_then(|d| d.items.iter_mut().find(|i| i.id == id)) {
            f(it);
        }
    }

    // ---- actions ----

    fn open_editor(&mut self, ws: Workspace) {
        self.inputs[F_NAME].set_text(&ws.name);
        self.expanded = None;
        self.adding_url = false;
        self.pick = Pick::None;
        self.draft = Some(ws);
    }

    fn save_draft(&mut self) {
        self.store_expanded();
        let Some(mut d) = self.draft.take() else { return };
        d.name = d.name.trim().to_owned();
        if d.name.is_empty() {
            self.message = Some((tr("Give the workspace a name"), true));
            self.draft = Some(d);
            return;
        }
        if d.focus.is_some_and(|f| !d.items.iter().any(|i| i.id == f)) {
            d.focus = None;
        }
        let name = d.name.clone();
        api::save(d);
        self.expanded = None;
        self.message = Some((trf!("%ls saved", name), false));
    }

    fn capture(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let typed = self.inputs[F_SAVE].text().trim().to_owned();
        let name = if typed.is_empty() { api::unique_name(&tr("Workspace")) } else { typed };
        self.busy = Some("Reading the open windows…");
        cx.spawn(async move |this, cx| {
            let ws = cx.background_executor().spawn(async move { api::capture(&name) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = None;
                v.naming = false;
                v.inputs[F_SAVE].clear();
                let n = ws.items.len();
                v.message = Some((trf!("%d windows found. Untick or remove what you don't need, then save.", n), false));
                v.open_editor(ws);
                cx.notify();
            });
        })
        .detach();
    }

    fn restore(&mut self, id: u64) {
        self.message = None;
        if !api::restore(id, Source::View) {
            self.message = Some((tr("A workspace is already being restored"), true));
        }
    }

    fn from_template(&mut self, key: &'static str, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some("Looking for the apps…");
        cx.spawn(async move |this, cx| {
            let r = cx.background_executor().spawn(async move { api::create_from_template(key) }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = None;
                if let Some((id, missing)) = r {
                    v.list = api::list();
                    v.message = Some(if missing.is_empty() {
                        (tr("Added. Check the apps and positions, then save."), false)
                    } else {
                        let names: Vec<String> = missing.iter().map(|m| tr(m)).collect();
                        (format!("{} {}", tr("Not installed, left out:"), names.join(", ")), false)
                    });
                    if let Some(ws) = api::get(id) {
                        v.open_editor(ws);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn export(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ws) = self.list.iter().find(|w| w.id == id) else { return };
        let safe: String = ws.name.chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
        let file = format!("{safe}.kinora-workspace.json");
        let rx = cx.prompt_for_new_path(&documents_dir(), Some(file.as_str()));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = rx.await else { return };
            let r = api::export_to(id, &path);
            let _ = this.update(cx, |v, cx| {
                v.message = Some(match r {
                    Ok(()) => (format!("{} {}", tr("Exported to"), path.display()), false),
                    Err(e) => (format!("{} {e}", tr("Export failed:")), true),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn import(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Import a workspace").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let r = api::import_from(&p);
            let _ = this.update(cx, |v, cx| {
                v.list = api::list();
                v.message = Some(match r {
                    Ok(id) => (trf!("%ls imported", api::get(id).map(|w| w.name).unwrap_or_default()), false),
                    Err(e) => (format!("{} {e}", tr("Import failed:")), true),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn load_running(&mut self, pick: Pick, cx: &mut Context<Self>) {
        self.pick = pick;
        if self.loading_running {
            return;
        }
        self.loading_running = true;
        cx.spawn(async move |this, cx| {
            let apps = cx.background_executor().spawn(async move { api::running_apps() }).await;
            let _ = this.update(cx, |v, cx| {
                v.loading_running = false;
                v.running = Some(apps);
                cx.notify();
            });
        })
        .detach();
    }

    fn push_item(&mut self, it: Item) {
        if let Some(d) = self.draft.as_mut() {
            let id = d.add(it);
            self.expand(Some(id));
        }
    }

    /// Run a blocking item builder in the background and add its result.
    fn add_built(&mut self, cx: &mut Context<Self>, build: impl FnOnce() -> Option<Item> + Send + 'static, fail: &'static str) {
        cx.spawn(async move |this, cx| {
            let it = cx.background_executor().spawn(async move { build() }).await;
            let _ = this.update(cx, |v, cx| {
                match it {
                    Some(it) => v.push_item(it),
                    None => v.message = Some((tr(fail), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_url(&mut self, cx: &mut Context<Self>) {
        let url = self.inputs[F_URL].text().trim().to_owned();
        if url.is_empty() {
            return;
        }
        self.inputs[F_URL].clear();
        self.adding_url = false;
        self.add_built(cx, move || Some(api::url_item(&url)), "");
    }

    fn pick_folder(&mut self, project: bool, cx: &mut Context<Self>) {
        let prompt = tr(if project { "Choose the project folder" } else { "Choose a folder" });
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(prompt.into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let p = p.to_string_lossy().to_string();
            let _ = this.update(cx, |v, cx| {
                if project {
                    v.add_built(cx, move || api::project_item(&p), "VS Code is not installed");
                } else {
                    v.add_built(cx, move || Some(api::folder_item(&p)), "");
                }
            });
        })
        .detach();
    }

    fn pick_exe(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Choose an app").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let p = p.to_string_lossy().to_string();
            let _ = this.update(cx, |v, cx| v.add_built(cx, move || Some(api::exe_item(&p)), ""));
        })
        .detach();
    }

    fn update_positions(&mut self, cx: &mut Context<Self>) {
        self.store_expanded();
        let Some(mut d) = self.draft.clone() else { return };
        self.busy = Some("Reading the open windows…");
        cx.spawn(async move |this, cx| {
            let (d, n) = cx
                .background_executor()
                .spawn(async move {
                    let n = api::update_positions(&mut d);
                    (d, n)
                })
                .await;
            let _ = this.update(cx, |v, cx| {
                v.busy = None;
                if v.draft.as_ref().map(|x| x.id) == Some(d.id) {
                    v.draft = Some(d);
                }
                v.message = Some((trf!("Positions of %d windows updated. Save to keep them.", n), false));
                cx.notify();
            });
        })
        .detach();
    }

    // ---- sections ----

    fn header(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let editing = self.draft.is_some();
        let mut d = div().flex().flex_col().gap(px(10.)).child(
            hrow()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .when(rtl(), |d| d.items_end())
                        .child(div().text_size(px(20.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t("Workspaces")))
                        .child(muted(tr("Save the apps you use together with their places on every monitor, and bring them back with one click"))),
                )
                .when(!editing && !self.naming, |r| {
                    r.child(button("ws-import", tr("Import…")).child(icon("file-in", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.import(cx)))).child(
                        primary_button("ws-save-as", tr("Save current layout as…")).child(icon("plus", 12., BG)).on_click(cx.listener(|v, _, window, cx| {
                            v.naming = true;
                            v.message = None;
                            let h = v.inputs[F_SAVE].focus.clone();
                            window.focus(&h);
                            cx.notify();
                        })),
                    )
                }),
        );
        if self.naming {
            d = d.child(
                card("Save current layout as…")
                    .child(hrow().gap(px(6.)).child(self.input_box(F_SAVE, "Name, for example Clinic morning", window, cx)))
                    .child(muted(tr("Every app window on every monitor is recorded: app, position, size, maximized or minimized, and how it was opened when Kinora can tell (browser profile, VS Code project, File Explorer folder, document).")))
                    .child(
                        hrow()
                            .gap(px(8.))
                            .child(primary_button("ws-cap", tr("Save")).on_click(cx.listener(|v, _, _, cx| {
                                v.capture(cx);
                                cx.notify();
                            })))
                            .child(button("ws-cap-x", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                                v.naming = false;
                                cx.notify();
                            }))),
                    ),
            );
        }
        if let Some(b) = self.busy {
            d = d.child(hrow().gap(px(8.)).child(icon("refresh", 13., MUTED)).child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(t(b))));
        }
        if let Some((m, err)) = &self.message {
            let err = *err;
            d = d.child(
                hrow()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(9.))
                    .bg(rgb(if err { 0x3a1a1a } else { RAISE }))
                    .child(icon(if err { "x" } else { "check" }, 12., if err { REC } else { OK }))
                    .child(div().flex_1().min_w_0().text_size(px(12.5)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::para(m.clone())))
                    .child(icon_button("ws-msg-x", "x", 11.).on_click(cx.listener(|v, _, _, cx| {
                        v.message = None;
                        cx.notify();
                    }))),
            );
        }
        d
    }

    fn progress_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.progress.as_ref()?;
        let title = if p.running { trf!("Restoring %ls…", p.name) } else { trf!("%ls ready", p.name) };
        let mut c = card("").child(
            hrow()
                .gap(px(10.))
                .child(icon(if p.running { "refresh" } else { "check" }, 15., if p.running { ZOOM } else { OK }))
                .child(div().flex_1().min_w_0().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(v(title)))
                .when(p.running, |r| r.child(button("ws-stop", tr("Stop waiting")).on_click(|_, _, _| api::cancel())))
                .when(!p.running, |r| {
                    r.child(icon_button("ws-prog-x", "x", 11.).on_click(cx.listener(|v, _, _, cx| {
                        api::clear_progress();
                        v.progress = None;
                        cx.notify();
                    })))
                }),
        );
        c = c.child(muted(trf!("%d of %d ready", p.ready, p.total)));
        if p.running && !p.waiting.is_empty() {
            c = c.child(muted(format!("{} {}", tr("Waiting for:"), p.waiting.join(", "))));
        }
        if p.remapped {
            c = c.child(muted(tr("Your monitors changed since it was saved, so its windows were fitted to the monitors connected now.")));
        }
        for (i, pr) in p.problems.iter().enumerate() {
            let admin = pr.kind == api::ProblemKind::Elevated;
            c = c.child(
                hrow()
                    .id(("ws-prob", i))
                    .gap(px(8.))
                    .child(icon(if admin { "lock" } else { "x" }, 12., if admin { MUTED } else { REC }))
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(rtl_text::para(format!("{} — {}", pr.name, tr(pr.kind.label()))))),
            );
        }
        Some(c)
    }

    fn pending_card(&self, cx: &mut Context<Self>) -> Option<Div> {
        let p = self.pending.as_ref()?;
        let mut c = card("").child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).when(rtl(), |d| d.text_right()).child(v(trf!("Close these apps for %ls?", p.name))));
        c = c.child(muted(tr("They are asked to close like with the close button, so they can still ask to save your work.")));
        for (i, a) in p.apps.iter().enumerate() {
            c = c.child(
                hrow()
                    .id(("ws-pc", i))
                    .gap(px(8.))
                    .child(icon(if a.elevated { "lock" } else { "window" }, 12., MUTED))
                    .child(div().text_size(px(12.5)).text_color(rgb(FG)).child(v(a.name.clone())))
                    .when(a.hwnds.len() > 1, |r| r.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(v(trf!("%d windows", a.hwnds.len())))))
                    .when(a.elevated, |r| r.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(t("runs as administrator, left open")))),
            );
        }
        Some(
            c.child(
                hrow()
                    .gap(px(8.))
                    .pt(px(4.))
                    .child(primary_button("ws-pc-yes", tr("Close them")).on_click(cx.listener(|v, _, _, cx| {
                        api::confirm_close(true);
                        v.pending = None;
                        cx.notify();
                    })))
                    .child(button("ws-pc-no", tr("Keep them open")).on_click(cx.listener(|v, _, _, cx| {
                        api::confirm_close(false);
                        v.pending = None;
                        cx.notify();
                    }))),
            ),
        )
    }

    fn ws_card(&self, ws: &Workspace, idx: usize, count: usize, cx: &mut Context<Self>) -> Div {
        let id = ws.id;
        let startup = api::startup_id() == id;
        let restoring = self.progress.as_ref().is_some_and(|p| p.running && p.ws_id == id);
        let deleting = self.confirm_delete == Some(id);
        let has_hotkey = !api::hotkey(id).trim().is_empty();
        card("").child(
            hrow()
                .gap(px(10.))
                .child(
                    div()
                        .id(("ws-star", id as usize))
                        .flex_none()
                        .cursor_pointer()
                        .rounded(px(6.))
                        .p(px(4.))
                        .hover(|s| s.bg(rgb(RAISE2)))
                        .child(icon("star", 15., if startup { ZOOM } else { FAINT }))
                        .on_click(move |_, _, _| api::set_startup(if startup { 0 } else { id })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when(rtl(), |d| d.items_end())
                        .child(
                            hrow()
                                .gap(px(6.))
                                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(v(ws.name.clone())))
                                .when(startup, |d| {
                                    d.child(div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(RAISE)).text_size(px(10.5)).text_color(rgb(MUTED)).child(t("At startup")))
                                }),
                        )
                        .child(muted(summary(ws))),
                )
                .when(deleting, |r| {
                    r.child(button(("ws-del-yes", id as usize), tr("Delete")).text_color(rgb(REC)).on_click(cx.listener(move |v, _, _, cx| {
                        api::delete(id);
                        v.confirm_delete = None;
                        v.list = api::list();
                        cx.notify();
                    })))
                    .child(button(("ws-del-no", id as usize), tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.confirm_delete = None;
                        cx.notify();
                    })))
                })
                .when(!deleting, |r| {
                    r.child(
                        primary_button(("ws-restore", id as usize), tr(if restoring { "Restoring…" } else { "Restore" }))
                            .child(icon("play", 11., BG))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                v.restore(id);
                                cx.notify();
                            })),
                    )
                    .when(idx > 0, |r| r.child(arrow(("ws-up", id as usize), true).on_click(move |_, _, _| api::shift(id, -1))))
                    .when(idx + 1 < count, |r| r.child(arrow(("ws-down", id as usize), false).on_click(move |_, _, _| api::shift(id, 1))))
                    .child(icon_button(("ws-key", id as usize), "keyboard", 13.).on_click(|_, _, _| services::open_settings(api::PAGE)))
                    .child(icon_button(("ws-edit", id as usize), "sliders", 13.).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(ws) = api::get(id) {
                            v.message = None;
                            v.open_editor(ws);
                        }
                        cx.notify();
                    })))
                    .child(icon_button(("ws-export", id as usize), "export", 13.).on_click(cx.listener(move |v, _, _, cx| v.export(id, cx))))
                    .child(icon_button(("ws-del", id as usize), "trash", 13.).on_click(cx.listener(move |v, _, _, cx| {
                        v.confirm_delete = Some(id);
                        cx.notify();
                    })))
                }),
        )
        .when(!has_hotkey && idx == 0, |c| c.child(muted(tr("Tip: the keyboard button gives a workspace a shortcut; the star restores it when Kinora starts with Windows."))))
    }

    fn templates_card(&self, cx: &mut Context<Self>) -> Div {
        let mut c = card("Start from a template");
        for (i, tp) in TEMPLATES.iter().enumerate() {
            let key = tp.key;
            c = c.child(
                hrow()
                    .id(("ws-tpl", i))
                    .gap(px(10.))
                    .py(px(3.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .when(rtl(), |d| d.items_end())
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).child(t(tp.name)))
                            .child(muted(tr(tp.description))),
                    )
                    .child(button(("ws-tpl-use", i), tr("Use")).on_click(cx.listener(move |v, _, _, cx| {
                        v.from_template(key, cx);
                        cx.notify();
                    }))),
            );
        }
        c
    }

    fn item_row(&self, d: &Workspace, it: &Item, i: usize, window: &Window, cx: &mut Context<Self>) -> Div {
        let id = it.id;
        let open = self.expanded == Some(id);
        let focused = d.focus == Some(id);
        let n = d.items.len();
        let mut row = div().flex().flex_col().gap(px(6.)).p(px(8.)).rounded(px(9.)).bg(rgb(if open { RAISE } else { PANEL })).child(
            hrow()
                .gap(px(8.))
                .child(div().id(("wi-en", id as usize)).flex_none().cursor_pointer().child(toggle(it.enabled)).on_click(cx.listener(move |v, _, _, cx| {
                    v.edit_item(id, |it| it.enabled = !it.enabled);
                    cx.notify();
                })))
                .child(icon(kind_icon(it.kind), 14., if it.enabled { FG } else { FAINT }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .when(rtl(), |d| d.items_end())
                        .child(
                            hrow()
                                .gap(px(6.))
                                .child(div().text_size(px(13.)).text_color(rgb(if it.enabled { FG } else { MUTED })).child(v(if it.name.is_empty() { tr(it.kind.label()) } else { it.name.clone() })))
                                .when(focused, |r| r.child(div().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(rgb(0x2a2246)).text_size(px(10.5)).text_color(rgb(ZOOM)).child(t("Focused")))),
                        )
                        .child(div().w_full().overflow_hidden().whitespace_nowrap().text_size(px(11.)).text_color(rgb(FAINT)).when(rtl(), |d| d.text_right()).child(v(item_detail(d, it)))),
                )
                .when(i > 0, |r| {
                    r.child(arrow(("wi-up", id as usize), true).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(d) = v.draft.as_mut() {
                            if let Some(p) = d.items.iter().position(|x| x.id == id) {
                                if p > 0 {
                                    d.items.swap(p, p - 1);
                                }
                            }
                        }
                        cx.notify();
                    })))
                })
                .when(i + 1 < n, |r| {
                    r.child(arrow(("wi-down", id as usize), false).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(d) = v.draft.as_mut() {
                            if let Some(p) = d.items.iter().position(|x| x.id == id) {
                                if p + 1 < d.items.len() {
                                    d.items.swap(p, p + 1);
                                }
                            }
                        }
                        cx.notify();
                    })))
                })
                .child(icon_button(("wi-open", id as usize), "sliders", 12.).on_click(cx.listener(move |v, _, _, cx| {
                    v.expand(if open { None } else { Some(id) });
                    cx.notify();
                })))
                .child(icon_button(("wi-del", id as usize), "trash", 12.).on_click(cx.listener(move |v, _, _, cx| {
                    if v.expanded == Some(id) {
                        v.expanded = None;
                    }
                    if let Some(d) = v.draft.as_mut() {
                        d.items.retain(|x| x.id != id);
                    }
                    cx.notify();
                }))),
        );
        if open {
            row = row.child(self.item_editor(d, it, window, cx));
        }
        row
    }

    fn item_editor(&self, d: &Workspace, it: &Item, window: &Window, cx: &mut Context<Self>) -> Div {
        let id = it.id;
        let mut c = div().flex().flex_col().gap(px(6.)).pt(px(4.));
        if !it.title.is_empty() {
            c = c.child(muted(format!("{} {}", tr("Saved from the window:"), it.title)));
        }
        if it.kind != Kind::App {
            let (lbl, ph) = match it.kind {
                Kind::Url => ("Website address", "https://…"),
                Kind::Folder => ("Folder", "C:\\Users\\…"),
                _ => ("Project folder", "D:\\Projects\\…"),
            };
            c = c.child(label(tr(lbl))).child(hrow().child(self.input_box(F_TARGET, ph, window, cx)));
        }
        if it.kind != Kind::Folder {
            c = c
                .child(label(tr("Launch arguments")))
                .child(hrow().child(self.input_box(F_ARGS, "Optional, for example --profile-directory=\"Profile 1\"", window, cx)));
        }
        c = c
            .child(label(tr("Window title")))
            .child(hrow().child(self.input_box(F_PATTERN, "Any window of the app", window, cx)))
            .child(muted(tr("Tells windows of the same app apart. * stands for any text; leave it empty to take any window of the app.")));
        if api::item_is_browser(it) && it.kind == Kind::App && it.args.trim().is_empty() {
            c = c.child(muted(tr("Browser profiles are kept apart automatically when the browser shows them as separate apps.")));
        }
        // Monitor.
        let mons = d.monitors.len().max(1);
        c = c.child(label(tr("Monitor"))).child(hrow().gap(px(6.)).flex_wrap().children((0..mons).map(|m| {
            chip(("wi-mon", m), api::monitor_label(d, m), it.monitor == m).on_click(cx.listener(move |v, _, _, cx| {
                v.edit_item(id, |it| it.monitor = m);
                cx.notify();
            }))
        })));
        // Position.
        let cur = Preset::of(&it.rect);
        c = c.child(label(tr("Position"))).child(
            hrow()
                .gap(px(6.))
                .flex_wrap()
                .when(cur.is_none(), |r| r.child(chip("wi-pos-saved", tr("As saved"), true)))
                .children(Preset::ALL.iter().enumerate().map(|(k, p)| {
                    let p = *p;
                    chip(("wi-pos", k), tr(p.label()), cur == Some(p)).on_click(cx.listener(move |v, _, _, cx| {
                        v.edit_item(id, |it| it.rect = p.rect());
                        cx.notify();
                    }))
                })),
        );
        // State.
        c = c.child(label(tr("Window"))).child(hrow().gap(px(6.)).children(WinState::ALL.iter().enumerate().map(|(k, s)| {
            let s = *s;
            chip(("wi-st", k), tr(s.label()), it.state == s).on_click(cx.listener(move |v, _, _, cx| {
                v.edit_item(id, |it| it.state = s);
                cx.notify();
            }))
        })));
        // Delay.
        c = c.child(label(tr("Wait before opening it"))).child(hrow().gap(px(6.)).flex_wrap().children(DELAYS.iter().enumerate().map(|(k, ms)| {
            let ms = *ms;
            let text = if ms == 0 { tr("No wait") } else { trf!("%d s", ms / 1000) };
            chip(("wi-delay", k), text, it.delay_ms == ms).on_click(cx.listener(move |v, _, _, cx| {
                v.edit_item(id, |it| it.delay_ms = ms);
                cx.notify();
            }))
        })));
        let focused = d.focus == Some(id);
        c.child(switch_row(("wi-launch", id as usize), "Open it when it is not running", "", it.launch).on_click(cx.listener(move |v, _, _, cx| {
            v.edit_item(id, |it| it.launch = !it.launch);
            cx.notify();
        })))
        .child(switch_row(("wi-place", id as usize), "Move its window into place", "", it.place).on_click(cx.listener(move |v, _, _, cx| {
            v.edit_item(id, |it| it.place = !it.place);
            cx.notify();
        })))
        .child(switch_row(("wi-focus", id as usize), "Bring it to the front at the end", "", focused).on_click(cx.listener(move |v, _, _, cx| {
            if let Some(d) = v.draft.as_mut() {
                d.focus = if focused { None } else { Some(id) };
            }
            cx.notify();
        })))
    }

    fn running_list(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if self.pick == Pick::None {
            return None;
        }
        let d = self.draft.as_ref()?;
        let mut list = div().id("ws-running").max_h(px(240.)).overflow_y_scroll().flex().flex_col().rounded(px(8.)).bg(rgb(RAISE)).p(px(4.));
        let Some(apps) = &self.running else {
            return Some(list.child(muted(tr("Loading…"))));
        };
        if apps.is_empty() {
            list = list.child(muted(tr("No apps with a window are running")));
        }
        let pick = self.pick;
        for (i, a) in apps.iter().enumerate() {
            let a2 = a.clone();
            let ticked = d.close_apps.iter().any(|x| x.eq_ignore_ascii_case(&a.app_id));
            let in_ws = d.items.iter().any(|it| it.app_id.eq_ignore_ascii_case(&a.app_id));
            let mut r = hrow()
                .id(("ws-ra", i))
                .gap(px(8.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(RAISE2)))
                .when(pick == Pick::CloseApps, |r| r.child(toggle(ticked)))
                .child(div().text_size(px(12.5)).text_color(rgb(if pick == Pick::CloseApps && in_ws { FAINT } else { FG })).child(v(a.name.clone())))
                .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_size(px(11.)).text_color(rgb(FAINT)).child(v(a.title.clone())));
            if a.elevated {
                r = r.child(icon("lock", 11., FAINT));
            }
            if pick == Pick::CloseApps && in_ws {
                r = r.child(div().text_size(px(11.)).text_color(rgb(FAINT)).child(t("In this workspace")));
            } else {
                r = r.on_click(cx.listener(move |v, _, _, cx| {
                    match v.pick {
                        Pick::AddApp => {
                            v.pick = Pick::None;
                            v.push_item(api::app_item(&a2));
                        }
                        Pick::CloseApps => {
                            if let Some(d) = v.draft.as_mut() {
                                if let Some(p) = d.close_apps.iter().position(|x| x.eq_ignore_ascii_case(&a2.app_id)) {
                                    d.close_apps.remove(p);
                                } else {
                                    d.close_apps.push(a2.app_id.clone());
                                }
                            }
                        }
                        Pick::None => {}
                    }
                    cx.notify();
                }));
            }
            list = list.child(r);
        }
        Some(list)
    }

    fn editor(&self, window: &Window, cx: &mut Context<Self>) -> Option<Div> {
        let d = self.draft.as_ref()?;
        let is_new = d.id == 0 || !self.list.iter().any(|w| w.id == d.id);
        let mut c = card(if is_new { "New workspace" } else { "Edit workspace" })
            .child(label(tr("Name")))
            .child(hrow().child(self.input_box(F_NAME, "Name", window, cx)));
        if !d.monitors.is_empty() {
            let mons: Vec<String> = (0..d.monitors.len()).map(|m| api::monitor_label(d, m)).collect();
            c = c.child(muted(format!("{} {}", tr("Saved on:"), mons.join(" — "))));
        }
        c = c.child(label(tr("Apps and windows")).pt(px(6.)));
        if d.items.is_empty() {
            c = c.child(muted(tr("Nothing yet. Add apps, websites or folders below.")));
        }
        for (i, it) in d.items.iter().enumerate() {
            c = c.child(self.item_row(d, it, i, window, cx));
        }
        c = c.child(
            hrow()
                .gap(px(6.))
                .flex_wrap()
                .pt(px(4.))
                .child(button("ws-add-run", tr(if self.loading_running && self.pick == Pick::AddApp { "Loading…" } else { "Add a running app" })).child(icon("window", 12., FG)).on_click(
                    cx.listener(|v, _, _, cx| {
                        if v.pick == Pick::AddApp {
                            v.pick = Pick::None;
                        } else {
                            v.load_running(Pick::AddApp, cx);
                        }
                        cx.notify();
                    }),
                ))
                .child(button("ws-add-exe", tr("Add an app…")).child(icon("plus", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick_exe(cx))))
                .child(button("ws-add-url", tr("Add a website")).child(icon("globe", 12., FG)).on_click(cx.listener(|v, _, window, cx| {
                    v.adding_url = !v.adding_url;
                    let h = v.inputs[F_URL].focus.clone();
                    window.focus(&h);
                    cx.notify();
                })))
                .child(button("ws-add-folder", tr("Add a folder…")).child(icon("folder", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick_folder(false, cx))))
                .child(button("ws-add-proj", tr("Add a VS Code project…")).child(icon("file", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick_folder(true, cx)))),
        );
        if self.adding_url {
            c = c.child(
                hrow().gap(px(6.)).child(self.input_box(F_URL, "Website address, for example clinic.example.com", window, cx)).child(
                    icon_button("ws-url-ok", "check", 13.).on_click(cx.listener(|v, _, _, cx| {
                        v.add_url(cx);
                        cx.notify();
                    })),
                ),
            );
        }
        if self.pick == Pick::AddApp {
            if let Some(l) = self.running_list(cx) {
                c = c.child(l);
            }
        }
        // Close other apps.
        c = c.child(label(tr("Other apps")).pt(px(6.))).child(
            switch_row("ws-close", "Close other apps when restoring", "Only the apps you tick, and only after you confirm. Apps that run as administrator are left open.", d.close_others).on_click(cx.listener(
                |v, _, _, cx| {
                    if let Some(d) = v.draft.as_mut() {
                        d.close_others = !d.close_others;
                    }
                    cx.notify();
                },
            )),
        );
        if d.close_others {
            c = c.child(div().flex().flex_wrap().gap(px(6.)).when(rtl(), |d| d.flex_row_reverse()).children(d.close_apps.iter().enumerate().map(|(j, a)| {
                hrow()
                    .gap(px(4.))
                    .pl(px(9.))
                    .pr(px(4.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .bg(rgb(RAISE))
                    .text_size(px(12.))
                    .text_color(rgb(FG))
                    .child(v(short_app(a)))
                    .child(div().id(("ws-cx", j)).cursor_pointer().rounded(px(5.)).hover(|s| s.bg(rgb(RAISE2))).child(icon("x", 11., MUTED)).on_click(cx.listener(move |v, _, _, cx| {
                        if let Some(d) = v.draft.as_mut() {
                            if j < d.close_apps.len() {
                                d.close_apps.remove(j);
                            }
                        }
                        cx.notify();
                    })))
            })));
            c = c.child(hrow().child(button("ws-close-pick", tr(if self.pick == Pick::CloseApps { "Done" } else { "Choose apps to close" })).on_click(cx.listener(|v, _, _, cx| {
                if v.pick == Pick::CloseApps {
                    v.pick = Pick::None;
                } else {
                    v.load_running(Pick::CloseApps, cx);
                }
                cx.notify();
            }))));
            if self.pick == Pick::CloseApps {
                if let Some(l) = self.running_list(cx) {
                    c = c.child(l);
                }
            }
        }
        Some(
            c.child(
                hrow()
                    .gap(px(8.))
                    .pt(px(8.))
                    .child(primary_button("ws-save", tr("Save")).on_click(cx.listener(|v, _, _, cx| {
                        v.save_draft();
                        cx.notify();
                    })))
                    .child(button("ws-cancel", tr("Cancel")).on_click(cx.listener(|v, _, _, cx| {
                        v.draft = None;
                        v.expanded = None;
                        v.pick = Pick::None;
                        cx.notify();
                    })))
                    .child(div().flex_1())
                    .when(!d.items.is_empty(), |r| {
                        r.child(button("ws-update-pos", tr("Update positions from the screen")).child(icon("refresh", 12., FG)).on_click(cx.listener(|v, _, _, cx| {
                            v.update_positions(cx);
                            cx.notify();
                        })))
                    }),
            ),
        )
    }
}

impl Render for WorkspacesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.header(window, cx);
        let progress = self.progress_card(cx);
        let pending = self.pending_card(cx);
        let editor = self.editor(window, cx);
        let editing = editor.is_some();
        let list = self.list.clone();
        let count = list.len();
        let cards: Vec<AnyElement> = if editing { Vec::new() } else { list.iter().enumerate().map(|(i, w)| self.ws_card(w, i, count, cx).into_any_element()).collect() };
        let templates = (!editing).then(|| self.templates_card(cx));
        div().size_full().bg(rgb(BG)).font_family(ui_font()).child(
            div()
                .id("workspaces-scroll")
                .size_full()
                .overflow_y_scroll()
                .p(px(20.))
                .flex()
                .flex_col()
                .gap(px(12.))
                .child(header)
                .children(pending)
                .children(progress)
                .children(editor)
                .when(!editing && list.is_empty(), |d| d.child(muted(tr("No workspaces yet. Arrange your apps the way you like them and choose \"Save current layout as…\", or start from a template."))))
                .children(cards)
                .children(templates),
        )
    }
}
