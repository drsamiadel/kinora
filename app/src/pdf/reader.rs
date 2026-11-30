//! Reader state and behaviour (see `mod.rs`). Rendering lives in `view.rs` / `panels.rs`.

use super::input::{BoxEvent, TextBox};
use crate::rtl_text::t;
use futures::StreamExt;
use gpui::*;
use kinora_pdf::ai::{self, Action, AiJob};
use kinora_ai::Feature;
use kinora_pdf::extract::{DocText, TextIndex};
use kinora_pdf::geom::{self, Layout, NRect};
use kinora_pdf::render::{Bitmap, DocInfo, RenderReq, Renderer};
use kinora_pdf::store::{AiSource, Annot, AnnotStore, Color, Kind};
use kinora_pdf::{keys, rank, recent, text};
use kinora_shell_core::{settings, tr, trf};
use parking_lot::Mutex;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Render tags.
pub(super) const TAG_PAGE: u64 = 0;
pub(super) const TAG_THUMB: u64 = 1;
pub(super) const TAG_DETAIL: u64 = 2;

/// Widest full-page render (device px). Beyond that (high zoom) the page is drawn from this
/// image and the visible part is rendered again at the exact scale (a "detail" tile on top).
pub(super) const MAX_FULL: u32 = 3072;
pub(super) const TAG_CLIP: u64 = 1 << 32;

pub(super) const THUMB_W: f32 = 112.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fit {
    None,
    Width,
    Page,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LeftTab {
    Thumbs,
    Outline,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RightTab {
    Notes,
    Ai,
}

/// A position in the text: page + glyph index.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord)]
pub struct Pos {
    pub page: usize,
    pub glyph: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Sel {
    pub anchor: Pos,
    pub focus: Pos,
}

impl Sel {
    pub fn ordered(&self) -> (Pos, Pos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Drag {
    Text { anchor: Pos, moved: bool },
    /// Pressed on a page whose text is still being read: the document point of the press; the
    /// drag becomes a [`Drag::Text`] as soon as the text arrives.
    Waiting { at: (f32, f32) },
    Clip { page: usize, start: (f32, f32), end: (f32, f32) },
}

/// Text availability of a page.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TextState {
    /// Still being extracted.
    Reading,
    /// Extracted, has selectable text.
    Ready,
    /// Extracted, no text layer (scanned / image page).
    Image,
}

/// Context menu (viewport-relative position).
#[derive(Clone, Debug)]
pub struct Menu {
    pub at: (f32, f32),
    /// Page and normalized point under the click.
    pub target: Option<(usize, f32, f32)>,
}

pub(super) struct Cached {
    pub img: Arc<RenderImage>,
    pub bytes: usize,
    pub used: u64,
}

/// Smart help panel state.
pub struct AiPanel {
    pub action: Action,
    pub selection: String,
    /// Where an answer saved as a note is attached: page + rects (or point).
    pub anchor: Option<(usize, Vec<NRect>)>,
    pub job: Option<AiJob>,
    /// Waiting for the one-time privacy confirmation.
    pub consent: Option<ai::Request>,
    pub saved: bool,
    /// Scope text for document questions ("Chapter …", "Whole document").
    pub scope: String,
}

/// Note being edited in the notes panel.
pub struct Editing {
    pub id: u64,
}

pub struct PdfReader {
    pub(super) path: PathBuf,
    pub(super) name: String,
    pub(super) focus: FocusHandle,
    pub(super) renderer: Renderer,
    pub(super) index: TextIndex,
    pub(super) info: Option<DocInfo>,
    pub(super) sizes: Vec<(f32, f32)>,
    pub(super) sha: Arc<Mutex<Option<Result<String, String>>>>,
    pub(super) store: Option<AnnotStore>,
    // ---- view ----
    pub(super) zoom: f32,
    pub(super) fit: Fit,
    pub(super) scroll: (f32, f32),
    pub(super) viewport: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Measured size of the floating selection toolbar / right-click menu (last frame), to keep
    /// them inside the page area.
    pub(super) bar_size: Rc<Cell<Option<Size<Pixels>>>>,
    pub(super) menu_size: Rc<Cell<Option<Size<Pixels>>>>,
    pub(super) layout: Layout,
    pub(super) layout_key: (usize, u32, u32),
    pub(super) scale: f32,
    pub(super) cache: HashMap<(u32, u32), Cached>,
    pub(super) thumbs: HashMap<u32, Arc<RenderImage>>,
    /// High-zoom detail tile per page: (region, full-page width it was rendered for, image).
    pub(super) detail: HashMap<u32, (NRect, u32, Arc<RenderImage>)>,
    pub(super) evict: Vec<Arc<RenderImage>>,
    pub(super) frame: u64,
    pub(super) restored: bool,
    pub(super) pending_jump: Option<(usize, f32)>,
    // ---- chrome ----
    pub(super) left: Option<LeftTab>,
    pub(super) right: Option<RightTab>,
    pub(super) thumb_scroll: ScrollHandle,
    pub(super) outline_scroll: ScrollHandle,
    pub(super) notes_scroll: ScrollHandle,
    pub(super) ai_scroll: ScrollHandle,
    pub(super) toast: Option<(String, Instant)>,
    // ---- selection ----
    pub(super) sel: Option<Sel>,
    pub(super) drag: Option<Drag>,
    pub(super) clip_mode: bool,
    pub(super) menu: Option<Menu>,
    pub(super) last_point: Option<(usize, f32, f32)>,
    pub(super) clip_seq: u64,
    pub(super) clip_jobs: HashMap<u64, (usize, NRect)>,
    // ---- search ----
    pub(super) search_open: bool,
    pub(super) search: Entity<TextBox>,
    pub(super) hits: Vec<(usize, usize, usize)>,
    pub(super) hit: usize,
    pub(super) searched: (String, usize),
    pub(super) search_gen: u64,
    // ---- notes ----
    pub(super) notes_query: Entity<TextBox>,
    pub(super) filter_color: Option<Color>,
    pub(super) filter_tag: Option<String>,
    pub(super) editing: Option<Editing>,
    pub(super) note_box: Entity<TextBox>,
    pub(super) tags_box: Entity<TextBox>,
    pub(super) color: Color,
    pub(super) flash: Option<(u64, Instant)>,
    // ---- smart help ----
    pub(super) ai: Option<AiPanel>,
    pub(super) question: Entity<TextBox>,
    pub(super) rank_index: Option<(usize, Rc<rank::Index>)>,
    pub(super) _subs: Vec<Subscription>,
}

fn to_image(b: Bitmap) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

impl PdfReader {
    pub fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus);
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();

        // One channel wakes the view for renders, text progress, hashing and AI streaming.
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let wake = {
            let tx = tx.clone();
            move || {
                let _ = tx.unbounded_send(());
            }
        };
        cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                // Coalesce bursts.
                while rx.try_recv().is_ok() {}
                if this.update(cx, |r: &mut PdfReader, cx| r.on_wake(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let renderer = Renderer::open(path.clone(), Box::new(wake.clone()));
        let index = TextIndex::start(path.clone(), Arc::new(wake.clone()));
        let sha: Arc<Mutex<Option<Result<String, String>>>> = Arc::new(Mutex::new(None));
        {
            let sha = sha.clone();
            let p = path.clone();
            let w = wake.clone();
            let _ = std::thread::Builder::new().name("kinora-pdf-hash".into()).spawn(move || {
                let r = kinora_pdf::hash::file_sha256(&p).map_err(|e| e.to_string());
                *sha.lock() = Some(r);
                w();
            });
        }
        drop((tx, wake));

        let search = cx.new(|cx| TextBox::new("Search in document", false, false, window, cx));
        let notes_query = cx.new(|cx| TextBox::new("Search notes", false, false, window, cx));
        let note_box = cx.new(|cx| TextBox::new("Write a note…", true, false, window, cx));
        let tags_box = cx.new(|cx| TextBox::new("Tags (comma separated)", false, false, window, cx));
        let question = cx.new(|cx| TextBox::new("Ask a question…", false, false, window, cx));
        let subs = vec![
            cx.subscribe_in(&search, window, |r: &mut PdfReader, _, ev: &BoxEvent, window, cx| match ev {
                BoxEvent::Changed => r.schedule_search(cx),
                BoxEvent::Submit => r.next_hit(1, cx),
                BoxEvent::Cancel => {
                    r.close_search(cx);
                    window.focus(&r.focus);
                }
                BoxEvent::Blur => {}
            }),
            cx.subscribe(&notes_query, |_: &mut PdfReader, _, ev: &BoxEvent, cx| {
                if *ev == BoxEvent::Changed {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&note_box, window, |r: &mut PdfReader, _, ev: &BoxEvent, window, cx| match ev {
                BoxEvent::Submit => {
                    r.commit_edit(cx);
                    window.focus(&r.focus);
                }
                BoxEvent::Cancel => {
                    r.editing = None;
                    window.focus(&r.focus);
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&tags_box, window, |r: &mut PdfReader, _, ev: &BoxEvent, window, cx| match ev {
                BoxEvent::Submit => {
                    r.commit_edit(cx);
                    window.focus(&r.focus);
                }
                BoxEvent::Cancel => {
                    r.editing = None;
                    window.focus(&r.focus);
                    cx.notify();
                }
                _ => {}
            }),
            cx.subscribe_in(&question, window, |r: &mut PdfReader, _, ev: &BoxEvent, window, cx| match ev {
                BoxEvent::Submit => r.ask_submit(cx),
                BoxEvent::Cancel => window.focus(&r.focus),
                _ => {}
            }),
        ];
        cx.on_release(|r: &mut PdfReader, _cx| r.remember_position()).detach();

        let left = settings::get_bool(keys::THUMBNAILS, true).then_some(LeftTab::Thumbs);
        let fit = match settings::get_int(keys::DEFAULT_ZOOM, 0) {
            1 => Fit::Page,
            2 => Fit::None,
            _ => Fit::Width,
        };
        PdfReader {
            path,
            name,
            focus,
            renderer,
            index,
            info: None,
            sizes: vec![],
            sha,
            store: None,
            zoom: 1.0,
            fit,
            scroll: (0.0, 0.0),
            viewport: Rc::new(Cell::new(None)),
            bar_size: Rc::new(Cell::new(None)),
            menu_size: Rc::new(Cell::new(None)),
            layout: Layout::default(),
            layout_key: (0, 0, 0),
            scale: window.scale_factor(),
            cache: HashMap::new(),
            thumbs: HashMap::new(),
            detail: HashMap::new(),
            evict: vec![],
            frame: 0,
            restored: false,
            pending_jump: None,
            left,
            right: None,
            thumb_scroll: ScrollHandle::new(),
            outline_scroll: ScrollHandle::new(),
            notes_scroll: ScrollHandle::new(),
            ai_scroll: ScrollHandle::new(),
            toast: None,
            sel: None,
            drag: None,
            clip_mode: false,
            menu: None,
            last_point: None,
            clip_seq: 0,
            clip_jobs: HashMap::new(),
            search_open: false,
            search,
            hits: vec![],
            hit: 0,
            searched: (String::new(), 0),
            search_gen: 0,
            notes_query,
            filter_color: None,
            filter_tag: None,
            editing: None,
            note_box,
            tags_box,
            color: Color::from_index(settings::get_int(keys::HIGHLIGHT_COLOR, 0)),
            flash: None,
            ai: None,
            question,
            rank_index: None,
            _subs: subs,
        }
    }

    // ============================================================================================
    // Background results
    // ============================================================================================

    fn on_wake(&mut self, cx: &mut Context<Self>) {
        if self.info.is_none() {
            if let Some(info) = self.renderer.info() {
                self.sizes = info.sizes.clone();
                self.info = Some(info);
                self.layout_key = (0, 0, 0);
            }
        }
        for (req, res) in self.renderer.take() {
            match res {
                Ok(b) => {
                    if req.tag >= TAG_CLIP {
                        self.clip_done(req.tag, b, cx);
                        continue;
                    }
                    let bytes = (b.width * b.height * 4) as usize;
                    let Some(img) = to_image(b) else { continue };
                    if req.tag == TAG_DETAIL {
                        if let Some(r) = req.region {
                            let page_w = (req.width as f32 / r.w().max(1e-4)).round() as u32;
                            if let Some(old) = self.detail.insert(req.page, (r, page_w, img)) {
                                self.evict.push(old.2);
                            }
                        }
                    } else if req.tag == TAG_THUMB {
                        if let Some(old) = self.thumbs.insert(req.page, img) {
                            self.evict.push(old);
                        }
                    } else if let Some(old) = self.cache.insert((req.page, req.width), Cached { img, bytes, used: self.frame }) {
                        self.evict.push(old.img);
                    }
                }
                Err(e) => {
                    log::warn!("pdf: render page {}: {e}", req.page + 1);
                    if req.tag >= TAG_CLIP {
                        self.clip_jobs.remove(&req.tag);
                        self.show_toast(tr("Could not clip this region."), cx);
                    }
                }
            }
        }
        if self.store.is_none() {
            let r = self.sha.lock().clone();
            match r {
                Some(Ok(sha)) => {
                    let mut s = AnnotStore::open(&sha);
                    let path = self.path.display().to_string();
                    if s.data.last_path != path {
                        s.data.last_path = path;
                        s.data.file_name = self.name.clone();
                        if !s.data.items.is_empty() {
                            let _ = s.save();
                        }
                    }
                    self.store = Some(s);
                }
                Some(Err(e)) => {
                    log::warn!("pdf: hash {}: {e}", self.path.display());
                    *self.sha.lock() = Some(Err(String::new()));
                }
                None => {}
            }
        }
        // More text: re-run an open search over the new pages.
        let done = self.index.doc.read().done;
        if self.search_open && !self.searched.0.is_empty() && self.searched.1 != done {
            self.run_search(cx);
        }
        cx.notify();
    }

    pub(super) fn doc(&self) -> parking_lot::RwLockReadGuard<'_, DocText> {
        self.index.doc.read()
    }

    pub(super) fn page_count(&self) -> usize {
        self.sizes.len()
    }

    pub(super) fn show_toast(&mut self, msg: String, cx: &mut Context<Self>) {
        self.toast = Some((msg, Instant::now()));
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(2600)).await;
            let _ = this.update(cx, |r: &mut PdfReader, cx| {
                if r.toast.as_ref().is_some_and(|t| t.1.elapsed() >= Duration::from_millis(2500)) {
                    r.toast = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // ============================================================================================
    // Layout, zoom, scrolling
    // ============================================================================================

    pub(super) fn vp_size(&self) -> (f32, f32) {
        self.viewport.get().map(|b| (f32::from(b.size.width), f32::from(b.size.height))).unwrap_or((900.0, 700.0))
    }

    /// Recompute the layout when the zoom, the pages or the viewport width changed.
    pub(super) fn update_layout(&mut self) {
        let (vw, vh) = self.vp_size();
        match self.fit {
            Fit::Width if !self.sizes.is_empty() => self.zoom = geom::fit_width_zoom(&self.sizes, vw),
            Fit::Page if !self.sizes.is_empty() => {
                let p = self.current_page().min(self.sizes.len() - 1);
                self.zoom = geom::fit_page_zoom(self.sizes[p], vw, vh);
            }
            _ => {}
        }
        let key = (self.sizes.len(), (self.zoom * 1000.0) as u32, vw as u32);
        if key != self.layout_key {
            // Keep the same spot in view across relayouts.
            let anchor = (!self.layout.pages.is_empty()).then(|| self.view_anchor());
            self.layout = Layout::new(&self.sizes, self.zoom, vw);
            self.layout_key = key;
            if let Some((page, ny)) = anchor {
                self.scroll_to_page(page, ny, 0.0);
            }
            self.clamp_scroll();
        }
    }

    /// Page and normalized y at the top of the viewport.
    fn view_anchor(&self) -> (usize, f32) {
        let p = self.layout.page_at_y(self.scroll.1);
        let (_, py, _, ph) = self.layout.pages[p];
        (p, ((self.scroll.1 - py) / ph).clamp(-0.1, 1.0))
    }

    pub(super) fn current_page(&self) -> usize {
        if self.layout.pages.is_empty() {
            return 0;
        }
        let (_, vh) = self.vp_size();
        self.layout.page_at_y(self.scroll.1 + vh * 0.35)
    }

    pub(super) fn clamp_scroll(&mut self) {
        let (vw, vh) = self.vp_size();
        self.scroll.0 = self.scroll.0.clamp(0.0, (self.layout.width - vw).max(0.0));
        self.scroll.1 = self.scroll.1.clamp(0.0, (self.layout.height - vh).max(0.0));
    }

    /// Scroll so that normalized `ny` of `page` sits `margin` px below the top.
    pub(super) fn scroll_to_page(&mut self, page: usize, ny: f32, margin: f32) {
        if let Some((_, y)) = self.layout.to_doc(page.min(self.layout.pages.len().saturating_sub(1)), 0.0, ny) {
            self.scroll.1 = y - margin;
            self.clamp_scroll();
        }
    }

    pub(super) fn go_to_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.scroll_to_page(page, 0.0, geom::GAP);
        self.index.prioritize(page);
        cx.notify();
    }

    /// Make a normalized rect of `page` visible (search hits, note jumps).
    pub(super) fn reveal(&mut self, page: usize, r: NRect, cx: &mut Context<Self>) {
        let (vw, vh) = self.vp_size();
        if let (Some((x0, y0)), Some((x1, y1))) = (self.layout.to_doc(page, r.x0, r.y0), self.layout.to_doc(page, r.x1, r.y1)) {
            if y0 < self.scroll.1 + 40.0 || y1 > self.scroll.1 + vh - 40.0 {
                self.scroll.1 = y0 - vh * 0.3;
            }
            if x0 < self.scroll.0 || x1 > self.scroll.0 + vw {
                self.scroll.0 = x0 - 40.0;
            }
            self.clamp_scroll();
        }
        cx.notify();
    }

    pub(super) fn set_zoom(&mut self, z: f32, anchor: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let z = z.clamp(geom::MIN_ZOOM, geom::MAX_ZOOM);
        let (vw, vh) = self.vp_size();
        let (ax, ay) = anchor.unwrap_or((vw / 2.0, vh / 2.0));
        let doc_pt = (self.scroll.0 + ax, self.scroll.1 + ay);
        let hit = self.layout.hit_clamped(doc_pt.0, doc_pt.1);
        self.fit = Fit::None;
        self.zoom = z;
        let old_anchor = (!self.layout.pages.is_empty()).then(|| self.view_anchor());
        self.layout = Layout::new(&self.sizes, self.zoom, vw);
        self.layout_key = (self.sizes.len(), (self.zoom * 1000.0) as u32, vw as u32);
        match hit.and_then(|(p, nx, ny)| self.layout.to_doc(p, nx, ny)) {
            Some((dx, dy)) => {
                self.scroll = (dx - ax, dy - ay);
            }
            None => {
                if let Some((p, ny)) = old_anchor {
                    self.scroll_to_page(p, ny, 0.0);
                }
            }
        }
        self.clamp_scroll();
        cx.notify();
    }

    pub(super) fn set_fit(&mut self, fit: Fit, cx: &mut Context<Self>) {
        let page = self.current_page();
        self.fit = fit;
        self.update_layout();
        if fit == Fit::Page {
            self.scroll_to_page(page, 0.0, geom::GAP);
        }
        cx.notify();
    }

    pub(super) fn scroll_by(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        self.scroll.0 += dx;
        self.scroll.1 += dy;
        self.clamp_scroll();
        self.index.prioritize(self.current_page());
        cx.notify();
    }

    /// Restore the last position once the pages are known.
    pub(super) fn restore_position(&mut self) {
        if self.restored || self.layout.pages.is_empty() {
            return;
        }
        self.restored = true;
        if let Some((p, y)) = self.pending_jump.take() {
            self.scroll_to_page(p, y, 0.0);
            return;
        }
        if settings::get_bool(keys::RESTORE, true) {
            if let Some(r) = recent::get(&self.path.display().to_string()) {
                if (r.page as usize) < self.layout.pages.len() {
                    if self.fit == Fit::None && r.zoom > 0.0 {
                        self.zoom = r.zoom;
                        let (vw, _) = self.vp_size();
                        self.layout = Layout::new(&self.sizes, self.zoom, vw);
                        self.layout_key = (self.sizes.len(), (self.zoom * 1000.0) as u32, vw as u32);
                    }
                    self.scroll_to_page(r.page as usize, r.offset, 0.0);
                }
            }
        }
        self.remember_position();
    }

    pub(super) fn remember_position(&mut self) {
        if self.layout.pages.is_empty() {
            return;
        }
        let (page, off) = self.view_anchor();
        recent::touch(recent::Recent {
            path: self.path.display().to_string(),
            name: self.name.clone(),
            pages: self.sizes.len() as u32,
            page: page as u32,
            offset: off.max(0.0),
            zoom: self.zoom,
            opened: 0.0,
        });
    }

    // ============================================================================================
    // Rendering requests and the image cache
    // ============================================================================================

    /// Ask the renderer for what is visible (+ neighbours, + visible thumbnails) and evict
    /// images over the cache budget. Returns the images to drop from the GPU atlas.
    pub(super) fn plan_renders(&mut self, thumb_range: std::ops::Range<usize>) -> Vec<Arc<RenderImage>> {
        self.frame += 1;
        let mut want = Vec::new();
        let (_, vh) = self.vp_size();
        let vis = self.layout.visible(self.scroll.1, self.scroll.1 + vh);
        // Read the text of what is on screen first (also after restoring the last position).
        if let Some(p) = vis.clone().find(|p| self.text_state(*p) == TextState::Reading) {
            self.index.prioritize(p);
        }
        let mut keep: HashSet<(u32, u32)> = HashSet::new();
        let mut order: Vec<usize> = vis.clone().collect();
        if vis.start > 0 {
            order.push(vis.start - 1);
        }
        if vis.end < self.layout.pages.len() {
            order.push(vis.end);
        }
        let (vw, _) = self.vp_size();
        let mut details: Vec<RenderReq> = vec![];
        let mut keep_detail: HashSet<u32> = HashSet::new();
        for (k, &p) in order.iter().enumerate() {
            let Some(&(px_, py, w, h)) = self.layout.pages.get(p) else { continue };
            let full = geom::render_width(w, self.scale);
            let width = full.min(MAX_FULL);
            keep.insert((p as u32, width));
            if let Some(c) = self.cache.get_mut(&(p as u32, width)) {
                c.used = self.frame;
            } else {
                want.push(RenderReq { page: p as u32, width, region: None, tag: TAG_PAGE });
            }
            if full > MAX_FULL && k < vis.len() {
                // Visible part of the page, grown by a quarter screen and snapped to 1/32 steps.
                let (sx, sy) = self.scroll;
                let q = |v: f32, up: bool| if up { (v * 32.0).ceil() / 32.0 } else { (v * 32.0).floor() / 32.0 };
                let x0 = q(((sx - vw * 0.25 - px_) / w).clamp(0.0, 1.0), false);
                let x1 = q(((sx + vw * 1.25 - px_) / w).clamp(0.0, 1.0), true);
                let y0 = q(((sy - vh * 0.25 - py) / h).clamp(0.0, 1.0), false);
                let y1 = q(((sy + vh * 1.25 - py) / h).clamp(0.0, 1.0), true);
                let need = NRect::new(x0, y0, x1, y1);
                if need.w() > 0.0 && need.h() > 0.0 {
                    keep_detail.insert(p as u32);
                    let vis_r = NRect::new(((sx - px_) / w).clamp(0.0, 1.0), ((sy - py) / h).clamp(0.0, 1.0), ((sx + vw - px_) / w).clamp(0.0, 1.0), ((sy + vh - py) / h).clamp(0.0, 1.0));
                    let ok = self.detail.get(&(p as u32)).is_some_and(|(r, pw, _)| (*pw as f32 - full as f32).abs() <= full as f32 * 0.02 && r.x0 <= vis_r.x0 && r.y0 <= vis_r.y0 && r.x1 >= vis_r.x1 && r.y1 >= vis_r.y1);
                    if !ok {
                        let dw = ((need.w() * full as f32).round() as u32).clamp(16, 8192);
                        details.push(RenderReq { page: p as u32, width: dw, region: Some(need), tag: TAG_DETAIL });
                    }
                }
            }
            // Images of visible pages at other widths stay until the sharp one arrives.
            if k < vis.len() {
                for ((pp, _), c) in self.cache.iter_mut() {
                    if *pp == p as u32 {
                        c.used = self.frame;
                    }
                }
            }
        }
        // Detail tiles right after the visible base pages.
        let nvis = want.iter().filter(|r| (r.page as usize) >= vis.start && (r.page as usize) < vis.end).count();
        for (i, d) in details.into_iter().enumerate() {
            want.insert((nvis + i).min(want.len()), d);
        }
        let gone: Vec<u32> = self.detail.keys().filter(|p| !keep_detail.contains(p)).copied().collect();
        for p in gone {
            if let Some(d) = self.detail.remove(&p) {
                self.evict.push(d.2);
            }
        }
        if self.left == Some(LeftTab::Thumbs) {
            let tw = geom::render_width(THUMB_W, self.scale);
            for p in thumb_range {
                if p < self.sizes.len() && !self.thumbs.contains_key(&(p as u32)) {
                    want.push(RenderReq { page: p as u32, width: tw, region: None, tag: TAG_THUMB });
                }
            }
        }
        self.renderer.want(want);
        // Budget.
        let budget = (settings::get_num(keys::CACHE_MB, 384.0).clamp(64.0, 4096.0) * 1024.0 * 1024.0) as usize;
        let mut total: usize = self.cache.values().map(|c| c.bytes).sum();
        let mut out = std::mem::take(&mut self.evict);
        if total > budget {
            let mut items: Vec<((u32, u32), u64)> = self.cache.iter().filter(|(k, c)| !keep.contains(k) && c.used != self.frame).map(|(k, c)| (*k, c.used)).collect();
            items.sort_by_key(|i| i.1);
            for (k, _) in items {
                if total <= budget {
                    break;
                }
                if let Some(c) = self.cache.remove(&k) {
                    total -= c.bytes;
                    out.push(c.img);
                }
            }
        }
        // Old widths of pages that now have their sharp image.
        let sharp: HashSet<u32> = keep.iter().filter(|k| self.cache.contains_key(k)).map(|k| k.0).collect();
        let stale: Vec<(u32, u32)> = self.cache.keys().filter(|k| sharp.contains(&k.0) && !keep.contains(k)).copied().collect();
        for k in stale {
            if let Some(c) = self.cache.remove(&k) {
                out.push(c.img);
            }
        }
        if self.thumbs.len() > 600 {
            let cur = self.current_page() as i64;
            let far: Vec<u32> = self.thumbs.keys().filter(|p| (**p as i64 - cur).abs() > 150).copied().collect();
            for p in far {
                if let Some(i) = self.thumbs.remove(&p) {
                    out.push(i);
                }
            }
        }
        out
    }

    /// Best image to draw for a page right now: the sharp one, else any cached width.
    pub(super) fn page_image(&self, page: usize, width: u32) -> Option<Arc<RenderImage>> {
        if let Some(c) = self.cache.get(&(page as u32, width)) {
            return Some(c.img.clone());
        }
        self.cache.iter().filter(|((p, _), _)| *p == page as u32).max_by_key(|((_, w), _)| *w).map(|(_, c)| c.img.clone()).or_else(|| self.thumbs.get(&(page as u32)).cloned())
    }

    // ============================================================================================
    // Mouse → page positions, selection
    // ============================================================================================

    /// Viewport-relative position of a window point.
    pub(super) fn to_view(&self, p: Point<Pixels>) -> Option<(f32, f32)> {
        let b = self.viewport.get()?;
        Some((f32::from(p.x - b.origin.x), f32::from(p.y - b.origin.y)))
    }

    /// Glyph under / nearest to a viewport point (clamped to the nearest page).
    fn pos_at(&self, vx: f32, vy: f32) -> Option<Pos> {
        self.pos_at_doc(self.scroll.0 + vx, self.scroll.1 + vy)
    }

    /// Glyph under / nearest to a document point (clamped to the nearest page).
    fn pos_at_doc(&self, dx: f32, dy: f32) -> Option<Pos> {
        let (page, nx, ny) = self.layout.hit_clamped(dx, dy)?;
        let d = self.doc();
        let pt = d.page(page)?;
        let g = pt.nearest(nx, ny)?;
        Some(Pos { page, glyph: g })
    }

    /// Drag focus for a selection from `anchor`: like [`Self::pos_at`], but a focus on the
    /// glyph at the visual end of its line (forward selections) becomes the line's logical end,
    /// so dragging across a mixed Arabic / number line selects the whole embedded number.
    fn focus_at(&self, anchor: Pos, vx: f32, vy: f32) -> Option<Pos> {
        let pos = self.pos_at(vx, vy)?;
        if (pos.page, pos.glyph) < (anchor.page, anchor.glyph) {
            return Some(pos);
        }
        let d = self.doc();
        let glyph = d.page(pos.page).map(|pt| pt.snap_line_end(pos.glyph)).unwrap_or(pos.glyph);
        Some(Pos { page: pos.page, glyph })
    }

    /// Is the text of `page` known, and does it have any?
    pub(super) fn text_state(&self, page: usize) -> TextState {
        let d = self.doc();
        match d.page(page) {
            Some(pt) if pt.glyphs.iter().any(|g| !g.synthetic) => TextState::Ready,
            Some(_) => TextState::Image,
            None if d.finished || d.error.is_some() => TextState::Image,
            None => TextState::Reading,
        }
    }

    /// The whole document has no text layer (scanned / image-only PDF).
    pub(super) fn image_only(&self) -> bool {
        let d = self.doc();
        d.finished && !d.pages.is_empty() && d.pages.iter().all(|p| p.as_ref().is_none_or(|pt| pt.glyphs.iter().all(|g| g.synthetic)))
    }

    fn image_notice(&mut self, cx: &mut Context<Self>) {
        self.show_toast(tr("This page is an image — selecting text isn't possible. Use OCR in the screenshot tool to read its text."), cx);
    }

    pub(super) fn mouse_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        self.menu = None;
        let Some((vx, vy)) = self.to_view(ev.position) else { return };
        let hit = self.layout.hit(self.scroll.0 + vx, self.scroll.1 + vy);
        if let Some(h) = hit {
            self.last_point = Some(h);
            self.index.prioritize(h.0);
        }
        if self.clip_mode || ev.modifiers.alt {
            if let Some((page, nx, ny)) = hit {
                self.sel = None;
                self.drag = Some(Drag::Clip { page, start: (nx, ny), end: (nx, ny) });
            }
            cx.notify();
            return;
        }
        let Some(pos) = self.pos_at(vx, vy) else {
            // No glyph to start from: say why instead of silently doing nothing.
            self.sel = None;
            let page = self.layout.hit_clamped(self.scroll.0 + vx, self.scroll.1 + vy).map(|h| h.0);
            match page.map(|p| (p, self.text_state(p))) {
                Some((p, TextState::Reading)) => {
                    self.index.prioritize(p);
                    self.drag = Some(Drag::Waiting { at: (self.scroll.0 + vx, self.scroll.1 + vy) });
                    self.show_toast(tr("Reading the text of this page…"), cx);
                }
                Some((_, TextState::Image)) if hit.is_some() => self.image_notice(cx),
                _ => {}
            }
            cx.notify();
            return;
        };
        // Clicking far from any text (margins, images) clears the selection.
        let near = {
            let d = self.doc();
            match (d.page(pos.page), hit) {
                (Some(pt), Some((_, nx, ny))) => pt.glyphs.get(pos.glyph).is_some_and(|g| g.rect.dist(nx, ny) < 0.03),
                _ => false,
            }
        };
        match ev.click_count {
            2 if near => {
                let range = self.doc().page(pos.page).map(|pt| pt.word_at(pos.glyph));
                if let Some((a, b)) = range {
                    self.sel = Some(Sel { anchor: Pos { page: pos.page, glyph: a }, focus: Pos { page: pos.page, glyph: b } });
                }
                self.drag = None;
            }
            n if n >= 3 && near => {
                let range = self.doc().page(pos.page).map(|pt| pt.line_at(pos.glyph));
                if let Some((a, b)) = range {
                    self.sel = Some(Sel { anchor: Pos { page: pos.page, glyph: a }, focus: Pos { page: pos.page, glyph: b } });
                }
                self.drag = None;
            }
            _ => {
                if ev.modifiers.shift {
                    if let Some(s) = &mut self.sel {
                        s.focus = pos;
                        cx.notify();
                        return;
                    }
                }
                self.sel = None;
                self.drag = Some(Drag::Text { anchor: pos, moved: false });
            }
        }
        cx.notify();
    }

    pub(super) fn mouse_move(&mut self, ev: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.drag else { return };
        if ev.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let Some((vx, vy)) = self.to_view(ev.position) else { return };
        // Auto-scroll when dragging past the edges.
        let (_, vh) = self.vp_size();
        if vy < 0.0 {
            self.scroll_by(0.0, vy * 0.5, cx);
        } else if vy > vh {
            self.scroll_by(0.0, (vy - vh) * 0.5, cx);
        }
        match drag {
            Drag::Waiting { at } => {
                if let Some(anchor) = self.pos_at_doc(at.0, at.1) {
                    let Some(pos) = self.focus_at(anchor, vx, vy) else { return };
                    self.drag = Some(Drag::Text { anchor, moved: true });
                    self.sel = Some(Sel { anchor, focus: pos });
                    cx.notify();
                }
            }
            Drag::Text { anchor, .. } => {
                if let Some(pos) = self.focus_at(anchor, vx, vy) {
                    self.drag = Some(Drag::Text { anchor, moved: true });
                    self.sel = Some(Sel { anchor, focus: pos });
                    cx.notify();
                }
            }
            Drag::Clip { page, start, .. } => {
                if let Some(&(px_, py, pw, ph)) = self.layout.pages.get(page) {
                    let nx = ((self.scroll.0 + vx - px_) / pw).clamp(0.0, 1.0);
                    let ny = ((self.scroll.1 + vy - py) / ph).clamp(0.0, 1.0);
                    self.drag = Some(Drag::Clip { page, start, end: (nx, ny) });
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn mouse_up(&mut self, cx: &mut Context<Self>) {
        match self.drag.take() {
            Some(Drag::Text { moved: false, .. }) => {
                self.sel = None;
                // A click on an annotation shows it in the notes panel.
                if let Some(id) = self.last_point.and_then(|(p, x, y)| self.annot_at(p, x, y)) {
                    self.right = Some(RightTab::Notes);
                    self.flash = Some((id, Instant::now()));
                }
                cx.notify();
            }
            Some(Drag::Clip { page, start, end }) => {
                let r = NRect::new(start.0, start.1, end.0, end.1).clamp();
                if r.w() > 0.01 && r.h() > 0.01 {
                    self.start_clip(page, r, cx);
                }
                cx.notify();
            }
            _ => cx.notify(),
        }
    }

    pub(super) fn right_click(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        let Some((vx, vy)) = self.to_view(ev.position) else { return };
        let target = self.layout.hit(self.scroll.0 + vx, self.scroll.1 + vy);
        if let Some(t) = target {
            self.last_point = Some(t);
        }
        self.menu = Some(Menu { at: (vx, vy), target });
        cx.notify();
    }

    /// Selection split per page: `(page, first glyph, last glyph)`.
    pub(super) fn sel_parts(&self) -> Vec<(usize, usize, usize)> {
        let Some(s) = self.sel else { return vec![] };
        let (a, b) = s.ordered();
        let d = self.doc();
        let mut out = vec![];
        for p in a.page..=b.page {
            let Some(pt) = d.page(p) else { continue };
            if pt.glyphs.is_empty() {
                continue;
            }
            let from = if p == a.page { a.glyph } else { 0 };
            let to = if p == b.page { b.glyph } else { pt.glyphs.len() - 1 };
            out.push((p, from.min(pt.glyphs.len() - 1), to.min(pt.glyphs.len() - 1)));
        }
        out
    }

    pub(super) fn sel_text(&self) -> String {
        let parts = self.sel_parts();
        let d = self.doc();
        let refs: Vec<(&text::PageText, usize, usize)> = parts.iter().filter_map(|&(p, a, b)| d.page(p).map(|pt| (pt.as_ref(), a, b))).collect();
        text::join_selection(&refs).trim().to_owned()
    }

    pub(super) fn sel_rects(&self) -> Vec<(usize, Vec<NRect>)> {
        let parts = self.sel_parts();
        let d = self.doc();
        parts.iter().filter_map(|&(p, a, b)| d.page(p).map(|pt| (p, pt.rects(a, b)))).filter(|(_, r)| !r.is_empty()).collect()
    }

    pub(super) fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let t = self.sel_text();
        if !t.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(t));
            self.show_toast(tr("Copied"), cx);
        }
    }

    pub(super) fn select_page(&mut self, page: usize, cx: &mut Context<Self>) {
        let n = self.doc().page(page).map(|p| p.glyphs.len()).unwrap_or(0);
        if n > 0 {
            self.sel = Some(Sel { anchor: Pos { page, glyph: 0 }, focus: Pos { page, glyph: n - 1 } });
        }
        self.menu = None;
        cx.notify();
    }

    // ============================================================================================
    // Annotations
    // ============================================================================================

    pub(super) fn store_ready(&mut self, cx: &mut Context<Self>) -> bool {
        if self.store.is_some() {
            return true;
        }
        self.show_toast(tr("Still reading the document… try again in a moment."), cx);
        false
    }

    pub(super) fn save_store(&mut self, cx: &mut Context<Self>) {
        if let Some(s) = &self.store {
            if let Err(e) = s.save() {
                log::warn!("pdf: save notes: {e}");
                self.show_toast(trf!("Could not save notes: %s", e), cx);
            }
        }
    }

    fn new_annot(&self, kind: Kind, page: usize, rects: Vec<NRect>, point: Option<[f32; 2]>, text: String) -> Annot {
        Annot {
            id: 0,
            kind,
            page: page as u32,
            rects,
            point,
            color: self.color,
            text,
            note: String::new(),
            tags: vec![],
            images: vec![],
            ai: None,
            created: 0,
            modified: 0,
        }
    }

    /// Highlight / underline / strike the selection (one annotation per page).
    pub(super) fn mark_selection(&mut self, kind: Kind, color: Option<Color>, cx: &mut Context<Self>) {
        if let Some(c) = color {
            self.color = c;
            settings::set_int(keys::HIGHLIGHT_COLOR, c.index() as i32);
        }
        if self.sel.is_none() || !self.store_ready(cx) {
            return;
        }
        let parts = self.sel_parts();
        let texts: Vec<(usize, Vec<NRect>, String)> = {
            let d = self.doc();
            parts.iter().filter_map(|&(p, a, b)| d.page(p).map(|pt| (p, pt.rects(a, b), pt.slice(a, b).trim().to_owned()))).filter(|x| !x.1.is_empty()).collect()
        };
        for (p, rects, txt) in texts {
            let a = self.new_annot(kind, p, rects, None, txt);
            if let Some(s) = &mut self.store {
                s.add(a);
            }
        }
        self.sel = None;
        self.menu = None;
        self.save_store(cx);
        cx.notify();
    }

    /// Sticky note on the selection, or at the last clicked point.
    pub(super) fn add_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.store_ready(cx) {
            return;
        }
        let rects = self.sel_rects();
        let a = if let Some((p, r)) = rects.first() {
            let text = self.sel_text();
            self.new_annot(Kind::Note, *p, r.clone(), None, text)
        } else if let Some((p, x, y)) = self.menu.as_ref().and_then(|m| m.target).or(self.last_point) {
            self.new_annot(Kind::Note, p, vec![], Some([x, y]), String::new())
        } else {
            let p = self.current_page();
            self.new_annot(Kind::Note, p, vec![], Some([0.06, 0.06]), String::new())
        };
        self.add_and_edit(a, window, cx);
    }

    pub(super) fn add_page_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.store_ready(cx) {
            return;
        }
        let p = self.menu.as_ref().and_then(|m| m.target).map(|t| t.0).unwrap_or_else(|| self.current_page());
        let a = self.new_annot(Kind::PageNote, p, vec![], None, String::new());
        self.add_and_edit(a, window, cx);
    }

    fn add_and_edit(&mut self, a: Annot, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = &mut self.store else { return };
        let id = s.add(a);
        self.sel = None;
        self.menu = None;
        self.save_store(cx);
        self.right = Some(RightTab::Notes);
        self.begin_edit(id, window, cx);
    }

    pub(super) fn begin_edit(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(a) = self.store.as_ref().and_then(|s| s.get(id)).cloned() else { return };
        self.note_box.update(cx, |b, cx| b.set_text(a.note.clone(), cx));
        self.tags_box.update(cx, |b, cx| b.set_text(a.tags.join(", "), cx));
        self.editing = Some(Editing { id });
        self.note_box.read(cx).focus(window);
        cx.notify();
    }

    pub(super) fn commit_edit(&mut self, cx: &mut Context<Self>) {
        let Some(e) = self.editing.take() else { return };
        let note = self.note_box.read(cx).text().trim_end().to_owned();
        let tags = kinora_pdf::store::parse_tags(self.tags_box.read(cx).text());
        if let Some(s) = &mut self.store {
            s.update(e.id, |a| {
                a.note = note;
                a.tags = tags;
            });
        }
        self.save_store(cx);
        cx.notify();
    }

    pub(super) fn delete_annot(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.store {
            s.remove(id);
        }
        if self.editing.as_ref().is_some_and(|e| e.id == id) {
            self.editing = None;
        }
        self.save_store(cx);
        cx.notify();
    }

    pub(super) fn recolor(&mut self, id: u64, c: Color, cx: &mut Context<Self>) {
        if let Some(s) = &mut self.store {
            s.update(id, |a| a.color = c);
        }
        self.save_store(cx);
        cx.notify();
    }

    pub(super) fn jump_to_annot(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(a) = self.store.as_ref().and_then(|s| s.get(id)).cloned() else { return };
        let r = a.rects.first().copied().or(a.point.map(|p| NRect::new(p[0], p[1], p[0] + 0.02, p[1] + 0.02))).unwrap_or(NRect::new(0.0, 0.0, 1.0, 0.05));
        self.reveal(a.page as usize, r, cx);
        self.flash = Some((id, Instant::now()));
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1300)).await;
            let _ = this.update(cx, |r: &mut PdfReader, cx| {
                r.flash = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// Annotation under a normalized point of a page (topmost first).
    pub(super) fn annot_at(&self, page: usize, nx: f32, ny: f32) -> Option<u64> {
        let s = self.store.as_ref()?;
        s.on_page(page as u32)
            .filter(|a| a.rects.iter().any(|r| r.contains(nx, ny)) || a.point.is_some_and(|p| (p[0] - nx).abs() < 0.02 && (p[1] - ny).abs() < 0.02))
            .last()
            .map(|a| a.id)
    }

    /// Paste an image from the clipboard into the note being edited.
    pub(super) fn paste_image(&mut self, cx: &mut Context<Self>) {
        let Some(e) = &self.editing else { return };
        let id = e.id;
        let png = cx
            .read_from_clipboard()
            .and_then(|c| {
                c.entries().iter().find_map(|en| match en {
                    ClipboardEntry::Image(i) if i.format == ImageFormat::Png => Some(i.bytes.clone()),
                    _ => None,
                })
            })
            .or_else(kinora_pdf::clipboard::image_png);
        let Some(png) = png else {
            self.show_toast(tr("There is no image on the clipboard."), cx);
            return;
        };
        let Some(s) = &mut self.store else { return };
        match s.save_image(&png) {
            Ok(name) => {
                s.update(id, |a| {
                    if !a.images.contains(&name) {
                        a.images.push(name)
                    }
                });
                self.save_store(cx);
            }
            Err(e) => self.show_toast(trf!("Could not save the image: %s", e), cx),
        }
        cx.notify();
    }

    // ---- clips ----

    pub(super) fn start_clip(&mut self, page: usize, r: NRect, cx: &mut Context<Self>) {
        if !self.store_ready(cx) {
            return;
        }
        let Some(&(w, _)) = self.sizes.get(page) else { return };
        // ~200 dpi of the region, capped.
        let width = ((r.w() * w) * 200.0 / 72.0).clamp(200.0, 3000.0) as u32;
        self.clip_seq += 1;
        let tag = TAG_CLIP + self.clip_seq;
        self.clip_jobs.insert(tag, (page, r));
        self.renderer.urgent(RenderReq { page: page as u32, width, region: Some(r), tag });
        self.clip_mode = false;
        self.show_toast(tr("Clipping…"), cx);
    }

    fn clip_done(&mut self, tag: u64, b: Bitmap, cx: &mut Context<Self>) {
        let Some((page, r)) = self.clip_jobs.remove(&tag) else { return };
        let png = match b.to_png() {
            Ok(p) => p,
            Err(e) => {
                self.show_toast(trf!("Could not save the image: %s", e), cx);
                return;
            }
        };
        let mut a = self.new_annot(Kind::Clip, page, vec![r], None, String::new());
        let Some(s) = &mut self.store else { return };
        match s.save_image(&png) {
            Ok(name) => {
                a.images = vec![name];
                let id = s.add(a);
                self.save_store(cx);
                self.right = Some(RightTab::Notes);
                self.flash = Some((id, Instant::now()));
                // Also on the clipboard, handy for pasting elsewhere.
                cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(ImageFormat::Png, png)));
                self.show_toast(tr("Clip saved to notes and copied"), cx);
            }
            Err(e) => self.show_toast(trf!("Could not save the image: %s", e), cx),
        }
    }

    // ============================================================================================
    // Search
    // ============================================================================================

    pub(super) fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        // Pre-fill with a short selection.
        let s = self.sel_text();
        if !s.is_empty() && s.chars().count() < 60 && !s.contains('\n') {
            self.search.update(cx, |b, cx| b.set_text(s, cx));
            self.run_search(cx);
        }
        self.search.read(cx).focus(window);
        cx.notify();
    }

    pub(super) fn close_search(&mut self, cx: &mut Context<Self>) {
        self.search_open = false;
        self.hits.clear();
        self.searched = (String::new(), 0);
        cx.notify();
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.search_gen += 1;
        let g = self.search_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(180)).await;
            let _ = this.update(cx, |r: &mut PdfReader, cx| {
                if r.search_gen == g {
                    r.run_search(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn run_search(&mut self, cx: &mut Context<Self>) {
        let q = text::fold(self.search.read(cx).text());
        let first_time = q != self.searched.0;
        let d = self.index.doc.read();
        let done = d.done;
        let mut hits = vec![];
        if !q.is_empty() {
            for (i, p) in d.pages.iter().enumerate() {
                if let Some(pt) = p {
                    for (a, b) in pt.find(&q) {
                        hits.push((i, a, b));
                        if hits.len() >= 5000 {
                            break;
                        }
                    }
                }
            }
        }
        drop(d);
        self.searched = (q, done);
        let cur = self.current_page();
        let keep = self.hits.get(self.hit).copied();
        self.hits = hits;
        self.hit = match keep {
            Some(h) if !first_time => self.hits.iter().position(|x| *x == h).unwrap_or(0),
            _ => self.hits.iter().position(|h| h.0 >= cur).unwrap_or(0),
        };
        if first_time {
            self.reveal_hit(cx);
        }
        cx.notify();
    }

    fn reveal_hit(&mut self, cx: &mut Context<Self>) {
        let Some(&(p, a, b)) = self.hits.get(self.hit) else { return };
        let r = self.doc().page(p).and_then(|pt| pt.rects(a, b).first().copied());
        if let Some(r) = r {
            self.reveal(p, r, cx);
        }
    }

    pub(super) fn next_hit(&mut self, dir: i32, cx: &mut Context<Self>) {
        if self.hits.is_empty() {
            self.run_search(cx);
            return;
        }
        let n = self.hits.len() as i32;
        self.hit = ((self.hit as i32 + dir).rem_euclid(n)) as usize;
        self.reveal_hit(cx);
    }

    // ============================================================================================
    // Smart help (Claude)
    // ============================================================================================

    /// Start an AI action on the selection (or the document for document-wide actions).
    pub(super) fn ai_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let selection = self.sel_text();
        let anchor = self.sel_rects().into_iter().next();
        self.right = Some(RightTab::Ai);
        let scope = match action {
            Action::AskDocument | Action::SummarizeChapter => self.scope_label(action),
            _ => String::new(),
        };
        self.ai = Some(AiPanel { action, selection, anchor, job: None, consent: None, saved: false, scope });
        if matches!(action, Action::AskSelection | Action::AskDocument) {
            self.question.update(cx, |b, cx| b.set_text("", cx));
            self.question.read(cx).focus(window);
            cx.notify();
            return;
        }
        self.ai_go(cx);
    }

    fn scope_label(&self, action: Action) -> String {
        let d = self.doc();
        match action {
            Action::SummarizeChapter => match d.chapter_of(self.current_page() as u32) {
                Some((a, b, title)) => trf!("%s (pages %d–%d)", title, a + 1, b + 1),
                None => trf!("Page %d", self.current_page() + 1),
            },
            _ => tr("Whole document"),
        }
    }

    pub(super) fn ask_submit(&mut self, cx: &mut Context<Self>) {
        if self.question.read(cx).text().trim().is_empty() {
            return;
        }
        self.ai_go(cx);
    }

    fn build_request(&mut self, cx: &mut Context<Self>) -> Option<ai::Request> {
        let panel = self.ai.as_ref()?;
        let action = panel.action;
        let question = self.question.read(cx).text().trim().to_owned();
        let selection = panel.selection.clone();
        let mut context = vec![];
        match action {
            Action::AskDocument => {
                let idx = self.rank_index();
                let q = format!("{question} {}", selection.chars().take(300).collect::<String>());
                context = idx.context(&q, 24_000, None);
                if context.is_empty() {
                    // Nothing matched: give the first pages as general context.
                    let d = self.doc();
                    let mut used = 0;
                    for (i, p) in d.pages.iter().enumerate() {
                        let Some(p) = p else { continue };
                        if used > 12_000 {
                            break;
                        }
                        used += p.text.len();
                        context.push((i as u32, i as u32, p.text.clone()));
                    }
                }
            }
            Action::SummarizeChapter => {
                let d = self.doc();
                let cur = self.current_page() as u32;
                let (a, b) = d.chapter_of(cur).map(|c| (c.0, c.1)).unwrap_or((cur, cur));
                for p in a..=b {
                    if let Some(pt) = d.page(p as usize) {
                        context.push((p, p, pt.text.clone()));
                    }
                }
            }
            _ => {}
        }
        let doc_title = {
            let d = self.doc();
            if d.title.is_empty() {
                self.name.clone()
            } else {
                d.title.clone()
            }
        };
        let req = ai::Request { action, selection, question, context, doc_title, answer_lang: kinora_pdf::answer_language().to_owned() };
        if req.sent_chars() == 0 && req.question.is_empty() {
            return None;
        }
        Some(req)
    }

    fn rank_index(&mut self) -> Rc<rank::Index> {
        let done = self.doc().done;
        if let Some((n, idx)) = &self.rank_index {
            if *n == done {
                return idx.clone();
            }
        }
        let pages = self.doc().all_text();
        let refs: Vec<(u32, &str)> = pages.iter().map(|(p, t)| (*p, t.as_str())).collect();
        let idx = Rc::new(rank::Index::new(rank::chunk_pages(&refs)));
        self.rank_index = Some((done, idx.clone()));
        idx
    }

    /// Build and send (after the one-time privacy confirmation).
    pub(super) fn ai_go(&mut self, cx: &mut Context<Self>) {
        if kinora_ai::missing(Feature::Pdf).is_some() {
            // The panel explains what is missing and links to the AI settings.
            cx.notify();
            return;
        }
        let Some(req) = self.build_request(cx) else {
            self.show_toast(tr("Select some text first (or wait until the text is read)."), cx);
            return;
        };
        let consent = self.store.as_ref().map(|s| s.data.ai_consent).unwrap_or(false);
        if !consent {
            if let Some(p) = &mut self.ai {
                p.consent = Some(req);
            }
            cx.notify();
            return;
        }
        self.start_job(req, cx);
    }

    pub(super) fn consent_yes(&mut self, cx: &mut Context<Self>) {
        let Some(req) = self.ai.as_mut().and_then(|p| p.consent.take()) else { return };
        if let Some(s) = &mut self.store {
            s.data.ai_consent = true;
        }
        self.save_store(cx);
        self.start_job(req, cx);
    }

    fn start_job(&mut self, req: ai::Request, cx: &mut Context<Self>) {
        if let Some(old) = self.ai.as_ref().and_then(|p| p.job.clone()) {
            old.cancel();
        }
        // A wake channel for this job.
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.unbounded_send(());
        });
        let job = ai::start(&req, notify);
        cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                while rx.try_recv().is_ok() {}
                if this.update(cx, |_: &mut PdfReader, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        if let Some(p) = &mut self.ai {
            p.job = Some(job);
            p.saved = false;
        }
        cx.notify();
    }

    pub(super) fn ai_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(j) = self.ai.as_ref().and_then(|p| p.job.clone()) {
            j.cancel();
        }
        cx.notify();
    }

    /// Save the finished answer as a note attached to the selection it was about.
    pub(super) fn ai_save_note(&mut self, cx: &mut Context<Self>) {
        if !self.store_ready(cx) {
            return;
        }
        let Some(p) = &self.ai else { return };
        let Some(job) = &p.job else { return };
        let st = job.snapshot();
        if st.text.trim().is_empty() {
            return;
        }
        let q = self.question.read(cx).text().trim().to_owned();
        let label = tr(p.action.label());
        let note = if q.is_empty() { format!("{label}:\n{}", st.text.trim()) } else { format!("{label}: {q}\n{}", st.text.trim()) };
        let (page, rects, point) = match &p.anchor {
            Some((pg, r)) => (*pg, r.clone(), None),
            None => (self.current_page(), vec![], Some([0.06f32, 0.06f32])),
        };
        let mut a = self.new_annot(Kind::Note, page, rects, point, p.selection.chars().take(2000).collect());
        a.note = note;
        a.ai = Some(AiSource { action: p.action.id().into(), model: format!("{} · {}", st.provider, st.model) });
        a.tags = vec!["ai".into()];
        if let Some(s) = &mut self.store {
            s.add(a);
        }
        if let Some(p) = &mut self.ai {
            p.saved = true;
        }
        self.save_store(cx);
        self.show_toast(tr("Saved as a note"), cx);
    }

    // ============================================================================================
    // Export
    // ============================================================================================

    pub(super) fn export(&mut self, kind: &'static str, cx: &mut Context<Self>) {
        if !self.store_ready(cx) {
            return;
        }
        let (suffix, ext) = match kind {
            "md" => (tr("notes"), "md"),
            "html" => (tr("notes"), "html"),
            _ => (tr("annotated"), "pdf"),
        };
        let suggested = kinora_pdf::export::default_name(&self.path, &suffix, ext);
        let dir = suggested.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let name = suggested.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let rx = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(out))) = rx.await else { return };
            let _ = this.update(cx, |r: &mut PdfReader, cx| r.export_to(kind, out, cx));
        })
        .detach();
    }

    fn export_to(&mut self, kind: &str, out: PathBuf, cx: &mut Context<Self>) {
        let Some(store) = &self.store else { return };
        let title = {
            let d = self.doc();
            if d.title.is_empty() {
                self.name.clone()
            } else {
                d.title.clone()
            }
        };
        let result: Result<String, String> = match kind {
            "pdf" => kinora_pdf::export::annotated_copy(&self.path, store, &out).map(|n| trf!("Annotated copy saved (%d annotations)", n)).map_err(|e| tr(&e)),
            _ => {
                let filter = kinora_pdf::store::Filter::default();
                let items = store.list(&filter);
                let labels = kinora_pdf::export::Labels {
                    title,
                    page: tr("Page"),
                    note: tr("Note"),
                    tags: tr("Tags"),
                    exported: trf!("Exported from Kinora · %s", self.name),
                };
                let r = if kind == "md" {
                    kinora_pdf::export::markdown(store, &items, &labels, &out)
                } else {
                    kinora_pdf::export::html(store, &items, &labels, &out, kinora_shell_core::i18n::rtl())
                };
                r.map(|_| tr("Notes exported")).map_err(|e| e.to_string())
            }
        };
        match result {
            Ok(m) => self.show_toast(m, cx),
            Err(e) => self.show_toast(trf!("Export failed: %s", e), cx),
        }
    }

    // ============================================================================================
    // Keyboard
    // ============================================================================================

    pub(super) fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let ctrl = k.modifiers.control || k.modifiers.platform;
        let key = k.key.as_str();
        // While a text field (note, tags, search, question) has focus its keys are its own: no
        // reader shortcut may fire (typing "h" must not highlight, Space must not scroll).
        let text_focused = !self.focus.is_focused(window) && window.focused(cx).is_some();
        if text_focused && key != "f3" {
            return;
        }
        let doc_focused = !text_focused;
        let (_, vh) = self.vp_size();
        match key {
            "f" if ctrl => self.open_search(window, cx),
            "c" if ctrl => self.copy_selection(cx),
            "=" | "+" | "plus" | "add" if ctrl => {
                let z = geom::zoom_in(self.zoom);
                self.set_zoom(z, None, cx)
            }
            "-" | "minus" | "subtract" if ctrl => {
                let z = geom::zoom_out(self.zoom);
                self.set_zoom(z, None, cx)
            }
            "0" if ctrl => self.set_zoom(1.0, None, cx),
            "f3" => self.next_hit(if k.modifiers.shift { -1 } else { 1 }, cx),
            "escape" => {
                if self.menu.take().is_some() || self.drag.take().is_some() {
                } else if self.clip_mode {
                    self.clip_mode = false;
                } else if self.ai.as_ref().is_some_and(|a| a.consent.is_some()) {
                    if let Some(a) = &mut self.ai {
                        a.consent = None;
                    }
                } else if self.sel.is_some() {
                    self.sel = None;
                } else if self.search_open {
                    self.close_search(cx);
                } else if self.editing.is_some() {
                    self.editing = None;
                }
                window.focus(&self.focus);
                cx.notify();
            }
            "pagedown" => self.scroll_by(0.0, vh * 0.9, cx),
            "pageup" => self.scroll_by(0.0, -vh * 0.9, cx),
            "home" if doc_focused || ctrl => {
                self.scroll.1 = 0.0;
                cx.notify();
            }
            "end" if doc_focused || ctrl => {
                self.scroll.1 = self.layout.height;
                self.clamp_scroll();
                cx.notify();
            }
            "down" if doc_focused => self.scroll_by(0.0, 60.0, cx),
            "up" if doc_focused => self.scroll_by(0.0, -60.0, cx),
            "right" if doc_focused => self.scroll_by(60.0, 0.0, cx),
            "left" if doc_focused => self.scroll_by(-60.0, 0.0, cx),
            "space" if doc_focused => self.scroll_by(0.0, if k.modifiers.shift { -vh * 0.9 } else { vh * 0.9 }, cx),
            "h" if doc_focused && !ctrl => self.mark_selection(Kind::Highlight, None, cx),
            "u" if doc_focused && !ctrl => self.mark_selection(Kind::Underline, None, cx),
            "n" if doc_focused && !ctrl => self.add_note(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Text for the "not set up" explanation.
    pub(super) fn no_key_text() -> SharedString {
        t("Smart help uses the AI provider you choose: Claude, ChatGPT, Gemini, OpenRouter, Groq, Mistral, DeepSeek, Grok, a local Ollama model or any OpenAI-compatible server. Keys are stored in Windows Credential Manager. Everything else works without it.")
    }
}
