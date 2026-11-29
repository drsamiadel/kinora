//! The Kinora hub: the main window. Sidebar of tools grouped by area (Media first), the
//! selected tool on the right, Settings at the bottom of the sidebar.
//!
//! The screen recorder keeps its own compact window (`launcher.rs`): its flow depends on owning
//! that window (it minimizes itself when recording starts, comes back when it stops, hides while
//! an editor is open, and must exist even when the hub is closed so the recording hotkeys keep
//! working from the tray). The hub's "Record screen" page opens it and lists recent
//! recordings; "Audio studio" opens it in sound-only mode or imports a file into the audio editor.

use crate::theme::*;
use crate::titlebar::TitleDrag;
use crate::tools::{self, Group, ToolInfo, ViewFn};
use gpui::prelude::*;
use gpui::*;
use kinora_project::ProjectDir;
use crate::hub_search::{self, Hit, Target};
use crate::rtl_text::{t, tpara, v};
use crate::settings_ui::{TextEvent, TextField};
use kinora_shell_core::{i18n, settings, tr};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

/// Built-in hub pages (not in `tools::all()`).
pub const RECORD: &str = "record";
pub const AUDIO_STUDIO: &str = "audio-studio";
const LAST_KEY: &str = "hub.last";

struct HubWindow(WindowHandle<Hub>);
impl Global for HubWindow {}

/// Show (or create) the hub, optionally on a tool id.
pub fn open(cx: &mut App, tool: Option<&str>) {
    if let Some(h) = cx.try_global::<HubWindow>().map(|g| g.0) {
        let t = tool.map(str::to_owned);
        let r = h.update(cx, |hub, window, cx| {
            if let Some(t) = &t {
                hub.select(t, window, cx);
            }
            window.activate_window();
        });
        if r.is_ok() {
            return;
        }
    }
    let sz = size(px(1080.), px(720.));
    let bounds = Bounds::centered(None, sz, cx);
    let t = tool.map(str::to_owned);
    let r = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("Kinora".into()), appears_transparent: true, traffic_light_position: NATIVE_WINDOW_BUTTONS.then(|| point(px(16.), px(16.))) }),
            window_min_size: Some(size(px(820.), px(520.))),
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        |window, cx| {
            let view = cx.new(|cx| Hub::new(t, window, cx));
            window.on_window_should_close(cx, |_, cx| {
                crate::hub_closed(cx);
                true
            });
            view
        },
    );
    match r {
        Ok(h) => {
            let _ = h.update(cx, |_, window, _| window.activate_window());
            cx.set_global(HubWindow(h));
        }
        Err(e) => log::error!("open hub: {e:#}"),
    }
}

/// Is the hub window open?
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<HubWindow>()
        .map(|g| {
            let id = g.0.window_id();
            cx.windows().iter().any(|w| w.window_id() == id)
        })
        .unwrap_or(false)
}

struct RecentItem {
    dir: ProjectDir,
    name: String,
    duration: f64,
    audio: bool,
    thumb: Option<PathBuf>,
}

fn collect_recents(n: usize) -> Vec<RecentItem> {
    kinora_project::list_recordings()
        .into_iter()
        .take(n)
        .filter_map(|d| {
            if d.is_audio() {
                let meta = d.read_audio_meta().ok()?;
                let p = d.read_audio_project().ok();
                let name = p.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| d.name());
                let duration = p.map(|p| kinora_project::output_duration(&p.clips)).unwrap_or(meta.duration);
                return Some(RecentItem { dir: d, name, duration, audio: true, thumb: None });
            }
            let meta = d.read_meta().ok()?;
            let project = d.read_project().ok();
            let name = project.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| d.name());
            let duration = project.map(|p| kinora_project::output_duration(&p.clips)).unwrap_or(meta.duration);
            let thumb = Some(d.file("thumb.jpg")).filter(|t| t.exists());
            Some(RecentItem { dir: d, name, duration, audio: false, thumb })
        })
        .collect()
}

pub(crate) fn group_title(g: Group) -> &'static str {
    match g {
        Group::Media => "Media",
        Group::Performance => "Games & performance",
        Group::Cleaning => "Cleaning & disk",
        Group::Productivity => "Productivity",
        Group::Wellbeing => "Wellbeing",
        Group::Audio => "Audio",
        Group::Developer => "Developer & files",
    }
}

/// Stable id of a group in the `hub.collapsed` setting.
fn group_key(g: Group) -> &'static str {
    match g {
        Group::Media => "media",
        Group::Performance => "performance",
        Group::Cleaning => "cleaning",
        Group::Productivity => "productivity",
        Group::Wellbeing => "wellbeing",
        Group::Audio => "audio",
        Group::Developer => "developer",
    }
}

const GROUP_ORDER: [Group; 7] = [Group::Media, Group::Performance, Group::Cleaning, Group::Productivity, Group::Wellbeing, Group::Audio, Group::Developer];
/// Folded sidebar groups (list of [`group_key`]s).
const COLLAPSED_KEY: &str = "hub.collapsed";

pub struct Hub {
    selected: String,
    tools: Vec<(ToolInfo, ViewFn)>,
    views: HashMap<&'static str, AnyView>,
    recents: Vec<RecentItem>,
    importing: bool,
    error: Option<String>,
    /// Global search (top of the sidebar; Ctrl+K / Ctrl+F).
    search: Entity<TextField>,
    query: String,
    hit_sel: usize,
    hit_scroll: ScrollHandle,
    focus: FocusHandle,
    /// Folded sidebar groups (persisted in `hub.collapsed`).
    collapsed: HashSet<Group>,
    /// Group headers can take the keyboard focus (Enter / Space fold them).
    group_focus: HashMap<Group, FocusHandle>,
    /// Deep-search jump in progress (tool section to scroll to and highlight).
    jump: Option<crate::anchor::Jump>,
    /// The user's notes, tasks, snippets and clipboard texts for the search (loaded when a
    /// search starts).
    user: hub_search::UserIndex,
    user_loading: bool,
    /// Bounds of the page area (for the jump's scroll).
    page_bounds: Rc<Cell<Bounds<Pixels>>>,
    _subs: Vec<Subscription>,
}

impl Hub {
    fn new(tool: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TextField::new_search("Search tools, settings and notes", window, cx));
        let sub = cx.subscribe_in(&search, window, |h: &mut Hub, field, ev: &TextEvent, window, cx| match ev {
            TextEvent::Changed => {
                let was_empty = h.query.trim().is_empty();
                h.query = field.read(cx).text().to_owned();
                if was_empty && !h.query.trim().is_empty() {
                    h.refresh_user(cx);
                }
                h.hit_sel = 0;
                h.hit_scroll.scroll_to_item(0);
                cx.notify();
            }
            TextEvent::Submit => {
                let i = h.hit_sel;
                h.activate_hit(i, window, cx);
            }
            TextEvent::Cancel => h.clear_search(cx),
            TextEvent::Blur => {}
        });
        let focus = cx.focus_handle();
        window.focus(&focus);
        let mut me = Hub {
            selected: RECORD.into(),
            tools: tools::all(),
            views: HashMap::new(),
            recents: vec![],
            importing: false,
            error: None,
            search,
            query: String::new(),
            hit_sel: 0,
            hit_scroll: ScrollHandle::new(),
            focus,
            collapsed: settings::get_list(COLLAPSED_KEY).iter().filter_map(|k| GROUP_ORDER.iter().copied().find(|g| group_key(*g) == k.as_str())).collect(),
            group_focus: GROUP_ORDER.iter().map(|g| (*g, cx.focus_handle().tab_stop(true))).collect(),
            jump: None,
            user: hub_search::UserIndex::default(),
            user_loading: false,
            page_bounds: Rc::new(Cell::new(Bounds::default())),
            _subs: vec![sub],
        };
        let want = tool.unwrap_or_else(|| settings::get_str(LAST_KEY, RECORD));
        let id = me.resolve(&want).unwrap_or_else(|| RECORD.into());
        me.selected = id;
        me.ensure_view(window, cx);
        if me.is_media() {
            me.load_recents(cx);
        }
        me
    }

    fn is_media(&self) -> bool {
        self.selected == RECORD || self.selected == AUDIO_STUDIO
    }

    /// Map a requested id (`"cleaner"`, `"recorder"`, …) to a page id.
    fn resolve(&self, id: &str) -> Option<String> {
        let id = id.trim().to_ascii_lowercase();
        match id.as_str() {
            RECORD | "recorder" | "screen" => return Some(RECORD.into()),
            AUDIO_STUDIO | "audio_studio" | "studio" | "audiostudio" => return Some(AUDIO_STUDIO.into()),
            _ => {}
        }
        if let Some((i, _)) = self.tools.iter().find(|(i, _)| i.id == id) {
            return Some(i.id.into());
        }
        self.tools
            .iter()
            .find(|(i, _)| !id.is_empty() && (id.starts_with(i.id) || i.id.starts_with(id.as_str())))
            .map(|(i, _)| i.id.into())
    }

    fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.jump.take().is_some() {
            crate::anchor::clear();
        }
        let Some(id) = self.resolve(id) else {
            log::warn!("hub: unknown tool '{id}'");
            return;
        };
        if self.selected != id {
            self.selected = id;
            self.error = None;
            settings::set_str(LAST_KEY, &self.selected);
        }
        self.ensure_view(window, cx);
        if self.is_media() {
            self.load_recents(cx);
        }
        cx.notify();
    }

    /// Create the selected tool's view the first time it is shown.
    fn ensure_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((info, make)) = self.tools.iter().find(|(i, _)| i.id == self.selected).copied() else { return };
        if !self.views.contains_key(info.id) {
            let v = make(window, cx);
            self.views.insert(info.id, v);
        }
    }

    fn load_recents(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let items = cx.background_executor().spawn(async move { collect_recents(12) }).await;
            let _ = this.update(cx, |h, cx| {
                h.recents = items;
                cx.notify();
            });
        })
        .detach();
    }

    fn import_audio(&mut self, cx: &mut Context<Self>) {
        if self.importing {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: Some(tr("Open audio or video").into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(src) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |h, cx| {
                h.importing = true;
                cx.notify();
            });
            let res = cx.background_executor().spawn(async move { kinora_media::audio_studio::import_file(&src).map_err(|e| format!("{e:#}")) }).await;
            let _ = this.update(cx, |h, cx| {
                h.importing = false;
                match res {
                    Ok(dir) => {
                        h.load_recents(cx);
                        crate::audio_editor::open_audio_editor(dir, cx);
                    }
                    Err(e) => h.error = Some(format!("{}: {e}", tr("Import failed"))),
                }
                cx.notify();
            });
        })
        .detach();
    }

    // ------------------------------------------------------------ global search

    fn tool_entries(&self) -> Vec<hub_search::ToolEntry> {
        self.entries().into_iter().map(|(g, id, title, ic)| (group_title(g), id, title, ic)).collect()
    }

    fn hits(&self) -> Vec<Hit> {
        hub_search::search(&self.query, &self.tool_entries(), &self.user)
    }

    /// Reload the user's notes / tasks / snippets / clipboard texts in the background (a search
    /// session starts). Results update when it is done.
    fn refresh_user(&mut self, cx: &mut Context<Self>) {
        if self.user_loading {
            return;
        }
        self.user_loading = true;
        cx.spawn(async move |this, cx| {
            let idx = cx.background_executor().spawn(async move { hub_search::load_user() }).await;
            let _ = this.update(cx, |h, cx| {
                h.user = idx;
                h.user_loading = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.query.clear();
        self.hit_sel = 0;
        self.search.update(cx, |f, cx| f.set_text(String::new(), cx));
        cx.notify();
    }

    fn activate_hit(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.hits().into_iter().nth(i) else { return };
        let query = self.query.clone();
        self.clear_search(cx);
        match hit.target {
            Target::Tool(id) => self.select(id, window, cx),
            Target::Page(p) => crate::settings_ui::open(cx, &p),
            Target::Setting { page, item } => crate::settings_ui::open_item(cx, &page, &item),
            Target::Section { tool, text } => {
                self.select(tool, window, cx);
                self.jump = Some(crate::anchor::set_target(&text));
                self.follow_jump(window, cx);
            }
            Target::Note { path } => {
                self.select(tools::notes::INFO.id, window, cx);
                if let Some(v) = self.views.get(tools::notes::INFO.id).and_then(|v| v.clone().downcast::<tools::notes::NotesView>().ok()) {
                    v.update(cx, |n, cx| n.reveal(&path, &query, window, cx));
                }
            }
            #[cfg(windows)]
            Target::Snippet(trigger) => {
                self.select(tools::snippets::INFO.id, window, cx);
                if let Some(v) = self.views.get(tools::snippets::INFO.id).and_then(|v| v.clone().downcast::<tools::snippets::SnippetsView>().ok()) {
                    v.update(cx, |s, cx| s.reveal(&trigger, window, cx));
                }
            }
            #[cfg(windows)]
            Target::Clip => {
                self.select(tools::clipboard::INFO.id, window, cx);
                if let Some(v) = self.views.get(tools::clipboard::INFO.id).and_then(|v| v.clone().downcast::<tools::clipboard::ClipboardTool>().ok()) {
                    v.update(cx, |c, cx| c.reveal(&query, window, cx));
                }
            }
            // Snippets and clipboard history are Windows-only pages: nothing to jump to.
            #[cfg(not(windows))]
            Target::Snippet(_) | Target::Clip => {}
        }
    }

    /// Drive a deep-search jump frame by frame: once the tool has drawn the target, scroll it
    /// into view (wheel steps until it shows); stop highlighting after a moment.
    fn follow_jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(j) = self.jump.as_mut() else { return };
        let age = j.since.elapsed();
        if age > crate::anchor::LOOK_FOR + crate::anchor::SHOW_FOR {
            self.jump = None;
            crate::anchor::clear();
            window.refresh();
            return;
        }
        match crate::anchor::found() {
            Some(b) if j.scrolls < crate::anchor::MAX_SCROLLS => {
                if crate::anchor::scroll_into_view(b, self.page_bounds.get(), window) {
                    j.scrolls += 1;
                } else {
                    j.scrolls = crate::anchor::MAX_SCROLLS;
                }
            }
            None if age > crate::anchor::LOOK_FOR => {
                // The tool does not draw that text with a marked helper: just the tool.
                self.jump = None;
                crate::anchor::clear();
                return;
            }
            _ => {}
        }
        // Poll while looking / scrolling; then one wake-up to end the highlight.
        let since = j.since;
        let total = crate::anchor::LOOK_FOR + crate::anchor::SHOW_FOR;
        let delay = if j.scrolls >= crate::anchor::MAX_SCROLLS { total.saturating_sub(age) + std::time::Duration::from_millis(20) } else { std::time::Duration::from_millis(60) };
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |h, window, cx| {
                if h.jump.as_ref().is_some_and(|j| j.since == since) {
                    h.follow_jump(window, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Ctrl+K / Ctrl+F focus the search box; Up / Down move through the results.
    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let m = &k.modifiers;
        if m.control && !m.alt && !m.shift && (k.key == "k" || k.key == "f") {
            self.search.read(cx).focus(window);
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if self.query.trim().is_empty() || !self.search.read(cx).is_focused(window) {
            return;
        }
        let hits = self.hits();
        let n = hits.len();
        if n == 0 {
            return;
        }
        match k.key.as_str() {
            "down" => self.hit_sel = (self.hit_sel + 1).min(n - 1),
            "up" => self.hit_sel = self.hit_sel.saturating_sub(1),
            _ => return,
        }
        // Child index in the list: the rows plus one header per group before them.
        let groups_before = hits.iter().take(self.hit_sel + 1).map(|h| h.kind).collect::<HashSet<_>>().len();
        self.hit_scroll.scroll_to_item(self.hit_sel + groups_before);
        cx.stop_propagation();
        cx.notify();
    }

    fn results_list(&self, rtl: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let hits = self.hits();
        let sel = self.hit_sel.min(hits.len().saturating_sub(1));
        let list = div().id("hub-hits").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.hit_scroll).flex().flex_col().gap(px(2.)).px(px(10.)).pb(px(10.));
        if hits.is_empty() {
            let msg = if self.user_loading { "Searching…" } else { "No matches" };
            return list.child(div().px(px(10.)).py(px(8.)).text_size(px(12.)).text_color(rgb(FAINT)).when(rtl, |d| d.text_right()).child(t(msg)));
        }
        let mark = HighlightStyle { color: Some(rgb(0xffd479).into()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() };
        let mut children: Vec<AnyElement> = vec![];
        let mut last_kind = None;
        for (i, h) in hits.into_iter().enumerate() {
            if last_kind != Some(h.kind) {
                last_kind = Some(h.kind);
                children.push(div().flex().when(rtl, |d| d.flex_row_reverse()).px(px(8.)).pt(px(10.)).pb(px(2.)).child(label(t(h.kind.title()))).into_any_element());
            }
            let on = i == sel;
            let title = crate::text_edit::highlighted(&h.title, &h.title_hl, mark);
            let crumb = crate::text_edit::highlighted(&h.crumb, &h.crumb_hl, mark);
            children.push(
                div()
                    .id(("hub-hit", i))
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(10.))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(rgb(RAISE2)))
                    .when(!on, |d| d.hover(|s| s.bg(rgb(RAISE))))
                    .child(icon(h.icon, 14., if on { FG } else { MUTED }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .when(rtl, |d| d.items_end())
                            .child(div().max_w_full().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(title))
                            .child(div().max_w_full().text_size(px(11.)).text_color(rgb(MUTED)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(crumb)),
                    )
                    .on_click(cx.listener(move |hub, _, window, cx| hub.activate_hit(i, window, cx)))
                    .into_any_element(),
            );
        }
        list.children(children)
    }

    // ------------------------------------------------------------ sidebar

    fn entries(&self) -> Vec<(Group, &'static str, &'static str, &'static str)> {
        let mut v = vec![
            (Group::Media, RECORD, "Record screen", "record"),
            (Group::Media, AUDIO_STUDIO, "Audio studio", "wave"),
        ];
        for g in GROUP_ORDER {
            for (i, _) in self.tools.iter().filter(|(i, _)| i.group == g) {
                v.push((g, i.id, i.title, i.icon));
            }
        }
        v
    }

    /// Group of the open page (always shown unfolded).
    fn selected_group(&self) -> Option<Group> {
        self.entries().into_iter().find(|e| e.1 == self.selected).map(|e| e.0)
    }

    /// Is the group folded in the sidebar? (Never the one of the open page.)
    fn is_folded(&self, g: Group) -> bool {
        self.collapsed.contains(&g) && self.selected_group() != Some(g)
    }

    fn save_collapsed(&self) {
        let keys: Vec<&str> = GROUP_ORDER.iter().filter(|g| self.collapsed.contains(g)).map(|g| group_key(*g)).collect();
        settings::set_list(COLLAPSED_KEY, &keys);
    }

    fn toggle_group(&mut self, g: Group, cx: &mut Context<Self>) {
        if self.is_folded(g) {
            self.collapsed.remove(&g);
        } else if self.selected_group() != Some(g) {
            self.collapsed.insert(g);
        }
        self.save_collapsed();
        cx.notify();
    }

    /// Fold every group (except the open page's), or unfold all when all are folded.
    fn toggle_all_groups(&mut self, cx: &mut Context<Self>) {
        let cur = self.selected_group();
        let all_folded = GROUP_ORDER.iter().filter(|g| Some(**g) != cur).all(|g| self.collapsed.contains(g));
        if all_folded {
            self.collapsed.clear();
        } else {
            self.collapsed = GROUP_ORDER.iter().copied().filter(|g| Some(*g) != cur).collect();
        }
        self.save_collapsed();
        cx.notify();
    }

    fn group_header(&self, g: Group, count: usize, rtl: bool, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let folded = self.is_folded(g);
        let pinned = self.selected_group() == Some(g) && self.collapsed.contains(&g);
        let focus = self.group_focus.get(&g).cloned();
        let focused = focus.as_ref().is_some_and(|f| f.is_focused(window));
        let chevron = if !folded {
            "chevron"
        } else if rtl {
            "chevron-left"
        } else {
            "chevron-right"
        };
        div()
            .id(SharedString::from(format!("grp-{}", group_key(g))))
            .when_some(focus, |d, f| d.track_focus(&f))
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
            .when(focused, |d| d.bg(rgb(RAISE)))
            .child(icon(chevron, 10., MUTED))
            .child(div().flex_1().min_w_0().flex().when(rtl, |d| d.flex_row_reverse()).child(label(t(group_title(g)))))
            .when(folded, |d| d.child(div().text_size(px(10.5)).text_color(rgb(FAINT)).child(count.to_string())))
            .when(pinned, |d| d.opacity(0.85))
            .on_click(cx.listener(move |h, _, _, cx| h.toggle_group(g, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|h, _, _, cx| h.toggle_all_groups(cx)))
            .on_key_down(cx.listener(move |h, e: &KeyDownEvent, _, cx| {
                let k = &e.keystroke;
                if (k.key == "enter" || k.key == "space") && !k.modifiers.control && !k.modifiers.alt {
                    h.toggle_group(g, cx);
                    cx.stop_propagation();
                }
            }))
    }

    fn sidebar(&self, rtl: bool, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = self.entries();
        let mut list = div().id("hub-nav").flex_1().min_h_0().overflow_y_scroll().flex().flex_col().gap(px(2.)).px(px(10.)).pb(px(10.));
        for g in GROUP_ORDER {
            let items: Vec<_> = entries.iter().filter(|e| e.0 == g).collect();
            if items.is_empty() {
                continue;
            }
            list = list.child(self.group_header(g, items.len(), rtl, window, cx));
            if self.is_folded(g) {
                continue;
            }
            for (_, id, title, ic) in items {
                let sel = self.selected == *id;
                let id_s: &'static str = id;
                list = list.child(
                    nav_row(SharedString::from(format!("nav-{id}")), ic, t(title), sel, rtl).on_click(cx.listener(move |h, _, window, cx| {
                        h.select(id_s, window, cx);
                    })),
                );
            }
        }
        let all_folded = {
            let cur = self.selected_group();
            GROUP_ORDER.iter().filter(|g| Some(**g) != cur && entries.iter().any(|e| e.0 == **g)).all(|g| self.collapsed.contains(g))
        };
        div()
            .w(px(HUB_SIDEBAR_W))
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
                    .when(rtl, |d| d.pl(px(8.)).pr(px(16.)))
                    .when(!rtl, |d| d.pl(px(if NATIVE_WINDOW_BUTTONS { TITLEBAR_PAD_LEFT } else { 16. })).pr(px(8.)))
                    .title_drag()
                    .child(img(logo()).size(px(20.)))
                    .child(div().flex_1().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child("Kinora"))
                    .when(self.query.trim().is_empty(), |d| {
                        // Fold / unfold every group (also: right click on a group title).
                        d.child(
                            icon_button("hub-fold-all", if all_folded { "plus" } else { "minus" }, 11.)
                                .on_click(cx.listener(|h, _, _, cx| h.toggle_all_groups(cx))),
                        )
                    }),
            )
            .child(div().flex_none().px(px(10.)).pb(px(8.)).child(self.search.clone()))
            .child(if self.query.trim().is_empty() { list } else { self.results_list(rtl, cx) })
            .child(
                div().flex_none().p(px(10.)).border_t_1().border_color(rgb(LINE)).child(
                    nav_row("nav-settings", "gear", t("Settings"), false, rtl).on_click(|_, _, cx| crate::settings_ui::open(cx, "")),
                ),
            )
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
                    .title_drag()
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(title)),
            )
            .when(!NATIVE_WINDOW_BUTTONS, |d| {
                d.child(icon_button("hub-min", "minus", 14.).window_control_area(WindowControlArea::Min).on_click(cx.listener(|_, _, window, _| window.minimize_window())))
                    .child(icon_button("hub-close", "x", 14.).window_control_area(WindowControlArea::Close).on_click(cx.listener(|_, _, window, cx| {
                        crate::hub_closed(cx);
                        window.remove_window();
                    })))
            })
    }

    // ------------------------------------------------------------ media pages

    fn intro_card(&self, ic: &'static str, tint: u32, title: &str, text: &str, rtl: bool) -> Div {
        div()
            .flex()
            .when(rtl, |d| d.flex_row_reverse())
            .items_center()
            .gap(px(14.))
            .p(px(16.))
            .rounded(px(14.))
            .bg(rgb(RAISE))
            .child(div().size(px(44.)).flex_none().rounded(px(12.)).bg(rgb(RAISE2)).flex().items_center().justify_center().child(icon(ic, 20., tint)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(rtl, |d| d.items_end().text_right())
                    .gap(px(3.))
                    .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(FG)).child(t(title)))
                    .child(div().text_size(px(12.5)).text_color(rgb(MUTED)).child(tpara(text))),
            )
    }

    fn recents_list(&self, audio: bool, rtl: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let items: Vec<&RecentItem> = self.recents.iter().filter(|r| r.audio == audio).take(6).collect();
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .justify_between()
                    .items_center()
                    .child(label(t(if audio { "Recent audio" } else { "Recent recordings" })))
                    .child(
                        div()
                            .id("hub-open-folder")
                            .flex()
                            .when(rtl, |d| d.flex_row_reverse())
                            .items_center()
                            .gap(px(5.))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(rgb(MUTED))
                            .hover(|s| s.text_color(rgb(FG)))
                            .child(icon("folder", 12., MUTED))
                            .child(t("Open folder"))
                            .on_click(|_, _, _cx| {
                                let root = kinora_project::recordings_root();
                                let _ = std::fs::create_dir_all(&root);
                                { let _ = kinora_shell_core::util::reveal(&root); };
                            }),
                    ),
            )
            .when(items.is_empty(), |d| d.child(div().py(px(6.)).text_size(px(12.)).text_color(rgb(FAINT)).child(t("Your recordings will show up here."))))
            .children(items.into_iter().enumerate().map(|(i, r)| {
                let dir = r.dir.clone();
                div()
                    .id(SharedString::from(format!("hub-recent-{}-{i}", audio as u8)))
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(10.))
                    .p(px(6.))
                    .rounded(px(10.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(RAISE)))
                    .child(
                        div()
                            .w(px(72.))
                            .h(px(44.))
                            .flex_none()
                            .rounded(px(6.))
                            .overflow_hidden()
                            .bg(rgb(BG))
                            .when_some(r.thumb.clone(), |d, t| d.child(img(t).size_full().object_fit(ObjectFit::Cover)))
                            .when(r.audio, |d| d.bg(rgb(0x123b2f)).flex().items_center().justify_center().child(icon("wave", 18., OK))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .when(rtl, |d| d.items_end())
                            .child(div().text_size(px(13.)).text_color(rgb(FG)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(v(r.name.clone())))
                            .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(fmt_clock(r.duration))),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if dir.is_audio() {
                            crate::audio_editor::open_audio_editor(dir.clone(), cx)
                        } else {
                            crate::editor::open_editor(dir.clone(), cx)
                        }
                    }))
            }))
    }

    fn error_box(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let e = self.error.clone()?;
        Some(
            div()
                .id("hub-err")
                .p(px(10.))
                .rounded(px(10.))
                .bg(rgb(0x3a1c17))
                .text_size(px(12.))
                .text_color(rgb(0xffb4a8))
                .cursor_pointer()
                .child(crate::rtl_text::para(e))
                .on_click(cx.listener(|h, _, _, cx| {
                    h.error = None;
                    cx.notify();
                }))
                .into_any_element(),
        )
    }

    fn record_page(&self, rtl: bool, cx: &mut Context<Self>) -> AnyElement {
        page_body("hub-record")
            .child(self.intro_card(
                "record",
                REC,
                "Screen recorder",
                "Record a display, a window or an area with your camera and microphone, then polish it in the studio.",
                rtl,
            ))
            .child(
                div()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(10.))
                    .child(
                        div()
                            .id("hub-open-recorder")
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .px(px(16.))
                            .py(px(10.))
                            .rounded(px(10.))
                            .bg(rgb(REC))
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.92))
                            .child(icon("record", 13., 0xffffff))
                            .child(div().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(0xffffff)).child(t("Open recorder")))
                            .on_click(|_, _, cx| crate::launcher::open_recorder(cx, false)),
                    )
                    .child(shortcut_hint("Ctrl Shift R", "starts or stops a recording from anywhere", rtl)),
            )
            .child(self.recents_list(false, rtl, cx))
            .into_any_element()
    }

    fn audio_page(&self, rtl: bool, cx: &mut Context<Self>) -> AnyElement {
        page_body("hub-audio")
            .child(self.intro_card(
                "wave",
                OK,
                "Audio studio",
                "Record your voice and/or computer sound, or open a file, then clean it up and export it.",
                rtl,
            ))
            .child(
                div()
                    .flex()
                    .when(rtl, |d| d.flex_row_reverse())
                    .items_center()
                    .gap(px(10.))
                    .child(
                        primary_button("hub-record-audio", t("Record audio"))
                            .child(icon("mic", 13., BG))
                            .on_click(|_, _, cx| crate::launcher::open_recorder(cx, true)),
                    )
                    .child(
                        button("hub-import-audio", t(if self.importing { "Opening…" } else { "Open audio or video file…" }))
                            .child(icon("file-in", 13., FG))
                            .when(self.importing, |d| d.opacity(0.6))
                            .on_click(cx.listener(|h, _, _, cx| h.import_audio(cx))),
                    ),
            )
            .children(self.error_box(cx))
            .child(self.recents_list(true, rtl, cx))
            .into_any_element()
    }
}

fn page_body(id: &'static str) -> Stateful<Div> {
    div().id(id).size_full().overflow_y_scroll().px(px(20.)).pb(px(20.)).flex().flex_col().gap(px(16.))
}

fn shortcut_hint(keys: &str, text: &str, rtl: bool) -> impl IntoElement {
    div()
        .flex()
        .when(rtl, |d| d.flex_row_reverse())
        .items_center()
        .gap(px(6.))
        .text_size(px(11.5))
        .text_color(rgb(MUTED))
        .child(div().px(px(6.)).py(px(2.)).rounded(px(5.)).bg(rgb(RAISE2)).text_color(rgb(FG)).child(keys.to_owned()))
        .child(t(text))
}

fn nav_row(id: impl Into<ElementId>, ic: &str, title: SharedString, sel: bool, rtl: bool) -> Stateful<Div> {
    div()
        .id(id)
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
        .child(icon(ic, 15., if sel { FG } else { MUTED }))
        .child(div().flex_1().min_w_0().whitespace_nowrap().overflow_hidden().text_ellipsis().when(rtl, |d| d.text_right()).child(title))
}

impl Render for Hub {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rtl = i18n::rtl();
        // A tool view may be missing if the hub was opened on it before it existed.
        self.ensure_view(window, cx);
        let (title, body): (SharedString, AnyElement) = match self.selected.as_str() {
            RECORD => (t("Record screen"), self.record_page(rtl, cx)),
            AUDIO_STUDIO => (t("Audio studio"), self.audio_page(rtl, cx)),
            id => {
                let title = self.tools.iter().find(|(i, _)| i.id == id).map(|(i, _)| t(i.title)).unwrap_or_default();
                let body = match self.views.get(id) {
                    Some(v) => div().size_full().flex().flex_col().child(v.clone()).into_any_element(),
                    None => div().into_any_element(),
                };
                (title, body)
            }
        };
        // The page area gets a definite pixel width (window minus sidebar): tool pages size their
        // cards with `w_full` and their grids from `content_width`, and must never fall back to
        // shrink-to-content widths.
        let page_w = (f32::from(window.viewport_size().width) - HUB_SIDEBAR_W).max(200.);
        div()
            .id("hub-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .when(rtl, |d| d.flex_row_reverse())
            .bg(rgb(PANEL))
            .text_color(rgb(FG))
            .font_family(ui_font())
            .child(self.sidebar(rtl, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .w(px(page_w))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.header(title, rtl, cx))
                    .child({
                        let pb = self.page_bounds.clone();
                        div()
                            .relative()
                            .w(px(page_w))
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .child(body)
                            // Page area bounds, for the deep search's scroll to a section.
                            .child(canvas(move |b, _, _| pb.set(b), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
                    }),
            )
    }
}
