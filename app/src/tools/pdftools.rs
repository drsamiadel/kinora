//! PDF tools view: merge (drag rows to reorder), split by ranges / every N pages, extract pages,
//! rotate pages, images → PDF. Page counts are shown before anything is written; results open
//! in Kinora's PDF reader (`pdf:<path>`). Logic: `kinora_files::pdftools`.

use super::ui_rows::{hrow, note, row_shell, text_col};
use super::rename::{arrow_button, caption, drop_zone, expand_dropped, page_head, panel, rtl, small, status_line, stepper, watch_signal};
use super::{Group, ToolInfo};
use crate::rtl_text::{t, tf, v};
use crate::settings_ui::{TextEvent, TextField};
use crate::theme::*;
use gpui::prelude::*;
use gpui::*;
use kinora_files::fsx::{self, file_name, split_name};
use kinora_files::images::is_image;
use kinora_files::module::KEY_PDF_OPEN;
use kinora_files::pdftools::{self, PageSize, SplitMode};
use kinora_shell_core::{services, settings, tr, trf};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const INFO: ToolInfo = ToolInfo { id: "pdftools", title: "PDF tools", icon: "merge", group: Group::Productivity };

pub fn view(window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| PdfToolsView::new(window, cx)).into()
}

/// `pdfmerge:<paths>` from the Explorer menu (GPUI thread).
pub fn open_request(cx: &mut App, id: &str) {
    if let Some(paths) = kinora_files::route_paths(id, "pdfmerge") {
        pdftools::request(paths);
    }
    crate::hub::open(cx, Some(INFO.id));
}

const TABS: [&str; 4] = ["Merge", "Split and extract", "Rotate", "Images to PDF"];

/// A row being dragged (list, index).
#[derive(Clone, Copy)]
struct DragRow(u8, usize);

struct Ghost(SharedString);
impl Render for Ghost {
    fn render(&mut self, _w: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().px(px(10.)).py(px(6.)).rounded(px(8.)).bg(rgb(RAISE2)).text_size(px(12.5)).text_color(rgb(FG)).shadow_md().child(self.0.clone())
    }
}

pub struct PdfToolsView {
    tab: usize,
    merge: Vec<PathBuf>,
    split_src: Option<PathBuf>,
    split_kind: u8,
    split_every: u32,
    ranges: Entity<TextField>,
    rot_src: Option<PathBuf>,
    rot_pages: Entity<TextField>,
    rot_deg: i32,
    imgs: Vec<PathBuf>,
    page_size: PageSize,
    margin: bool,
    out_dir: Option<PathBuf>,
    counts: HashMap<PathBuf, Result<u32, String>>,
    busy: bool,
    msg: Option<(String, bool)>,
    results: Vec<(PathBuf, u32)>,
    scroll: ScrollHandle,
    _subs: Vec<Subscription>,
}

fn stem(p: &Path) -> String {
    let n = file_name(p);
    split_name(&n, false).0.to_owned()
}

impl PdfToolsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ranges = cx.new(|cx| TextField::new(String::new(), "1-3, 5, 8-", window, cx));
        let rot_pages = cx.new(|cx| TextField::new(String::new(), "All pages", window, cx));
        let subs = vec![
            cx.subscribe(&ranges, |_: &mut PdfToolsView, _, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    cx.notify();
                }
            }),
            cx.subscribe(&rot_pages, |_: &mut PdfToolsView, _, ev: &TextEvent, cx| {
                if *ev == TextEvent::Changed {
                    cx.notify();
                }
            }),
        ];
        watch_signal(cx, |v: &mut PdfToolsView, cx| {
            let req = pdftools::take_requests();
            if !req.is_empty() {
                v.add(req, None, cx);
            }
        });
        let mut v = PdfToolsView {
            tab: 0,
            merge: Vec::new(),
            split_src: None,
            split_kind: 0,
            split_every: 1,
            ranges,
            rot_src: None,
            rot_pages,
            rot_deg: 90,
            imgs: Vec::new(),
            page_size: PageSize::A4,
            margin: true,
            out_dir: None,
            counts: HashMap::new(),
            busy: false,
            msg: None,
            results: Vec::new(),
            scroll: ScrollHandle::new(),
            _subs: subs,
        };
        let req = pdftools::take_requests();
        if !req.is_empty() {
            v.add(req, None, cx);
        }
        v
    }

    /// Add dropped / picked paths to the list of `tab` (or the tab that fits them).
    fn add(&mut self, paths: Vec<PathBuf>, tab: Option<usize>, cx: &mut Context<Self>) {
        let paths = expand_dropped(&paths, false);
        let pdfs: Vec<PathBuf> = paths.iter().filter(|p| pdftools::is_pdf(p)).cloned().collect();
        let images: Vec<PathBuf> = paths.iter().filter(|p| is_image(p)).cloned().collect();
        let tab = tab.unwrap_or(if pdfs.is_empty() && !images.is_empty() { 3 } else if self.tab == 3 { 0 } else { self.tab });
        self.tab = tab;
        self.results.clear();
        self.msg = None;
        match tab {
            0 => {
                for p in pdfs {
                    if !self.merge.iter().any(|m| fsx::same_path(m, &p)) {
                        self.merge.push(p);
                    }
                }
            }
            1 => self.split_src = pdfs.into_iter().next().or(self.split_src.take()),
            2 => self.rot_src = pdfs.into_iter().next().or(self.rot_src.take()),
            _ => {
                for p in images {
                    if !self.imgs.iter().any(|m| fsx::same_path(m, &p)) {
                        self.imgs.push(p);
                    }
                }
            }
        }
        if paths.iter().any(|p| !pdftools::is_pdf(p) && !(tab == 3 && is_image(p))) {
            self.msg = Some((tr("Some files were skipped: only PDF files here (and images in \"Images to PDF\")."), true));
        }
        self.load_counts(cx);
        cx.notify();
    }

    fn load_counts(&mut self, cx: &mut Context<Self>) {
        let mut todo: Vec<PathBuf> = self.merge.clone();
        todo.extend(self.split_src.clone());
        todo.extend(self.rot_src.clone());
        todo.retain(|p| !self.counts.contains_key(p));
        if todo.is_empty() {
            return;
        }
        for p in &todo {
            self.counts.insert(p.clone(), Err(String::new())); // loading
        }
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { todo.into_iter().map(|p| (p.clone(), pdftools::page_count(&p))).collect::<Vec<_>>() }).await;
            let _ = this.update(cx, |v, cx| {
                v.counts.extend(res);
                cx.notify();
            });
        })
        .detach();
    }

    fn count(&self, p: &Path) -> Option<u32> {
        self.counts.get(p).and_then(|r| r.as_ref().ok().copied())
    }

    fn count_text(&self, p: &Path) -> String {
        match self.counts.get(p) {
            Some(Ok(n)) => trf!("%d pages", *n as i32),
            Some(Err(e)) if e.is_empty() => "…".into(),
            Some(Err(e)) => e.clone(),
            None => String::new(),
        }
    }

    fn pick(&mut self, images: bool, cx: &mut Context<Self>) {
        let tab = self.tab;
        let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: tab == 0 || tab == 3, prompt: Some(if images { tr("Add images") } else { tr("Open PDF") }.into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |v, cx| v.add(paths, Some(tab), cx));
            }
        })
        .detach();
    }

    fn pick_out(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some(tr("Choose folder").into()) });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(mut paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    v.out_dir = paths.pop();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn out_dir_for(&self, first: &Path) -> PathBuf {
        self.out_dir.clone().unwrap_or_else(|| first.parent().map(Path::to_path_buf).unwrap_or_default())
    }

    fn split_mode(&self, cx: &App) -> SplitMode {
        let text = self.ranges.read(cx).text().to_owned();
        match self.split_kind {
            0 => SplitMode::Ranges(text),
            1 => SplitMode::Every(self.split_every),
            _ => SplitMode::Extract(text),
        }
    }

    fn run(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        type Job = Box<dyn FnOnce() -> Result<Vec<(PathBuf, u32)>, String> + Send>;
        let job: Job = match self.tab {
            0 => {
                if self.merge.len() < 2 {
                    return;
                }
                let files = self.merge.clone();
                let out = pdftools::output_path(&self.out_dir_for(&files[0]), &format!("{} (merged)", stem(&files[0])));
                Box::new(move || pdftools::merge(&files, &out).map(|n| vec![(out, n)]))
            }
            1 => {
                let Some(src) = self.split_src.clone() else { return };
                let mode = self.split_mode(cx);
                let dir = self.out_dir_for(&src);
                Box::new(move || pdftools::split(&src, &mode, &dir))
            }
            2 => {
                let Some(src) = self.rot_src.clone() else { return };
                let pages = self.rot_pages.read(cx).text().to_owned();
                let deg = self.rot_deg;
                let out = pdftools::output_path(&self.out_dir_for(&src), &format!("{} (rotated)", stem(&src)));
                Box::new(move || pdftools::rotate(&src, &pages, deg, &out).map(|_| vec![(out.clone(), pdftools::page_count(&out).unwrap_or(0))]))
            }
            _ => {
                if self.imgs.is_empty() {
                    return;
                }
                let imgs = self.imgs.clone();
                let out = pdftools::output_path(&self.out_dir_for(&imgs[0]), &stem(&imgs[0]));
                let (size, margin) = (self.page_size, if self.margin { 28.0 } else { 0.0 });
                Box::new(move || pdftools::images_to_pdf(&imgs, size, margin, &out).map(|n| vec![(out, n)]))
            }
        };
        self.busy = true;
        self.msg = None;
        self.results.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { job() }).await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok(files) => {
                        v.msg = Some((trf!("Done: %d files written.", files.len() as i32), false));
                        if settings::get_bool(KEY_PDF_OPEN, true) {
                            if let Some((p, _)) = files.first() {
                                services::open_tool(&format!("pdf:{}", p.display()));
                            }
                        }
                        v.results = files;
                    }
                    Err(e) => v.msg = Some((trf!("Nothing was written: %ls", tr(&e)), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn reorder(&mut self, list: u8, from: usize, to: usize) {
        let l = if list == 0 { &mut self.merge } else { &mut self.imgs };
        if from < l.len() && to < l.len() && from != to {
            let x = l.remove(from);
            l.insert(to, x);
        }
    }

    /// Reorderable list (drag a row onto another, or use the arrows).
    fn ordered(&self, list: u8, cx: &mut Context<Self>) -> Div {
        let items = if list == 0 { &self.merge } else { &self.imgs };
        let n = items.len();
        let mut col = div().flex().flex_col();
        for (i, p) in items.iter().enumerate() {
            let name: SharedString = v(file_name(p));
            let detail = if list == 0 { self.count_text(p) } else { p.parent().map(|d| d.display().to_string()).unwrap_or_default() };
            col = col.child(
                row_shell(("pdf-row", (list as usize) * 100_000 + i))
                    .cursor_grab()
                    .on_drag(DragRow(list, i), move |_, _, _, cx| {
                        let name = name.clone();
                        cx.new(|_| Ghost(name))
                    })
                    .drag_over::<DragRow>(|s, _, _, _| s.bg(rgb(RAISE2)))
                    .on_drop(cx.listener(move |v, d: &DragRow, _, cx| {
                        if d.0 == list {
                            v.reorder(list, d.1, i);
                            cx.notify();
                        }
                    }))
                    .child(div().flex_none().w(px(22.)).text_size(px(11.)).text_color(rgb(FAINT)).child(format!("{}", i + 1)))
                    .child(icon(if list == 0 { "pdf" } else { "image" }, 14., MUTED))
                    .child(text_col(file_name(p), detail))
                    .when(i > 0, |d| {
                        d.child(arrow_button(("pdf-up", (list as usize) * 100_000 + i), true).on_click(cx.listener(move |v, _, _, cx| {
                            v.reorder(list, i, i - 1);
                            cx.notify();
                        })))
                    })
                    .when(i + 1 < n, |d| {
                        d.child(arrow_button(("pdf-down", (list as usize) * 100_000 + i), false).on_click(cx.listener(move |v, _, _, cx| {
                            v.reorder(list, i, i + 1);
                            cx.notify();
                        })))
                    })
                    .child(icon_button(("pdf-x", (list as usize) * 100_000 + i), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                        let l = if list == 0 { &mut v.merge } else { &mut v.imgs };
                        if i < l.len() {
                            l.remove(i);
                        }
                        cx.notify();
                    }))),
            );
        }
        col
    }

    fn single(&self, src: &Option<PathBuf>, slot: u8, cx: &mut Context<Self>) -> Div {
        match src {
            Some(p) => div().child(
                row_shell(("pdf-single", slot as usize)).child(icon("pdf", 14., MUTED)).child(text_col(file_name(p), self.count_text(p))).child(icon_button(("pdf-single-x", slot as usize), "x", 10.).on_click(cx.listener(move |v, _, _, cx| {
                    if slot == 1 {
                        v.split_src = None
                    } else {
                        v.rot_src = None
                    }
                    cx.notify();
                }))),
            ),
            None => div(),
        }
    }

    fn body(&self, cx: &mut Context<Self>) -> (Div, bool) {
        match self.tab {
            0 => {
                let total: u32 = self.merge.iter().filter_map(|p| self.count(p)).sum();
                let ok = self.merge.len() >= 2;
                let p = panel(tf!("PDF files (%d)", self.merge.len() as i32))
                    .child(hrow().gap(px(6.)).child(button("pdf-add", t("Add PDF files…")).child(icon("pdf", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(false, cx)))))
                    .when(self.merge.is_empty(), |d| d.child(note(tr("Add two or more PDF files, then drag them into the order you want."))))
                    .child(self.ordered(0, cx))
                    .when(ok, |d| d.child(small(trf!("Result: one file with %d pages.", total as i32))));
                (p, ok)
            }
            1 => {
                let total = self.split_src.as_ref().and_then(|p| self.count(p));
                let plan = total.map(|t| pdftools::split_plan(t, &self.split_mode(cx)));
                let kind = self.split_kind;
                let mut kinds = hrow().gap(px(4.));
                for (k, label) in [(0u8, "One file per range"), (1, "Every N pages"), (2, "Extract pages into one file")] {
                    kinds = kinds.child(chip(("pdf-split-kind", k as usize), t(label), kind == k).on_click(cx.listener(move |v, _, _, cx| {
                        v.split_kind = k;
                        cx.notify();
                    })));
                }
                let preview = match &plan {
                    Some(Ok(files)) => {
                        let parts: Vec<String> = files.iter().take(12).map(|f| trf!("%ls (%d pages)", pdftools::pages_label(f), f.len() as i32)).collect();
                        let more = if files.len() > 12 { trf!(" and %d more", (files.len() - 12) as i32) } else { String::new() };
                        Some((trf!("%d files: %ls%ls", files.len() as i32, parts.join(" · "), more), false))
                    }
                    Some(Err(e)) => Some((tr(e), true)),
                    None => None,
                };
                let ok = matches!(plan, Some(Ok(_)));
                let p = panel(t("Split and extract"))
                    .child(hrow().gap(px(6.)).child(button("pdf-open-split", t("Choose PDF…")).child(icon("pdf", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(false, cx)))))
                    .child(self.single(&self.split_src, 1, cx))
                    .child(kinds)
                    .when(kind != 1, |d| d.child(hrow().gap(px(8.)).child(div().w(px(110.)).flex_none().child(caption("Pages"))).child(div().flex_1().child(self.ranges.clone()))).child(small(tr("For example 1-3, 5, 8- (8- means page 8 to the end)."))))
                    .when(kind == 1, |d| {
                        d.child(hrow().gap(px(8.)).child(caption("Pages per file")).child(stepper("pdf-every", self.split_every as i64, 1, 10_000, 1, cx, |v: &mut PdfToolsView, n, cx| {
                            v.split_every = n as u32;
                            cx.notify();
                        })))
                    })
                    .when_some(preview, |d, (text, bad)| d.child(div().text_size(px(12.)).text_color(rgb(if bad { REC } else { MUTED })).when(rtl(), |d| d.text_right()).child(crate::rtl_text::para(text))));
                (p, ok)
            }
            2 => {
                let deg = self.rot_deg;
                let mut degs = hrow().gap(px(4.));
                for (d, label) in [(90, "90° right"), (180, "180°"), (270, "90° left")] {
                    degs = degs.child(chip(("pdf-rot", d as usize), t(label), deg == d).on_click(cx.listener(move |v, _, _, cx| {
                        v.rot_deg = d;
                        cx.notify();
                    })));
                }
                let total = self.rot_src.as_ref().and_then(|p| self.count(p));
                let pages = self.rot_pages.read(cx).text().trim().to_owned();
                let check = total.map(|t| if pages.is_empty() { Ok(t) } else { pdftools::parse_pages(&pages, t).map(|r| r.into_iter().map(|r| r.count() as u32).sum()) });
                let ok = matches!(check, Some(Ok(_)));
                let p = panel(t("Rotate pages"))
                    .child(hrow().gap(px(6.)).child(button("pdf-open-rot", t("Choose PDF…")).child(icon("pdf", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(false, cx)))))
                    .child(self.single(&self.rot_src, 2, cx))
                    .child(degs)
                    .child(hrow().gap(px(8.)).child(div().w(px(110.)).flex_none().child(caption("Pages"))).child(div().flex_1().child(self.rot_pages.clone())))
                    .when_some(check, |d, c| {
                        d.child(match c {
                            Ok(n) => small(trf!("%d pages will turn.", n as i32)),
                            Err(e) => div().text_size(px(12.)).text_color(rgb(REC)).child(v(tr(&e))),
                        })
                    });
                (p, ok)
            }
            _ => {
                let size = self.page_size;
                let mut sizes = hrow().gap(px(4.));
                for (s, label) in [(PageSize::A4, "A4"), (PageSize::Letter, "Letter"), (PageSize::Fit, "Same as the image")] {
                    sizes = sizes.child(chip(SharedString::from(format!("pdf-size-{label}")), t(label), size == s).on_click(cx.listener(move |v, _, _, cx| {
                        v.page_size = s;
                        cx.notify();
                    })));
                }
                let margin = self.margin;
                let ok = !self.imgs.is_empty();
                let p = panel(tf!("Images (%d)", self.imgs.len() as i32))
                    .child(hrow().gap(px(6.)).child(button("pdf-add-img", t("Add images…")).child(icon("image", 12., FG)).on_click(cx.listener(|v, _, _, cx| v.pick(true, cx)))))
                    .child(self.ordered(1, cx))
                    .child(hrow().gap(px(8.)).child(caption("Page size")).child(sizes))
                    .child(toggle_row("pdf-margin", tr("White margin around each image"), margin).on_click(cx.listener(|v, _, _, cx| {
                        v.margin = !v.margin;
                        cx.notify();
                    })))
                    .when(ok, |d| d.child(small(trf!("Result: one file with %d pages.", self.imgs.len() as i32))));
                (p, ok)
            }
        }
    }
}

impl Render for PdfToolsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = hrow().gap(px(4.));
        for (i, label) in TABS.iter().enumerate() {
            tabs = tabs.child(chip(("pdf-tab", i), t(label), self.tab == i).on_click(cx.listener(move |v, _, _, cx| {
                v.tab = i;
                v.results.clear();
                v.msg = None;
                cx.notify();
            })));
        }
        let (body, ok) = self.body(cx);
        let can = ok && !self.busy;
        let action = match self.tab {
            0 => "Merge",
            1 => "Split",
            2 => "Rotate",
            _ => "Make PDF",
        };
        let out = match &self.out_dir {
            Some(d) => d.display().to_string(),
            None => tr("Next to the original"),
        };
        let mut results = div().flex().flex_col();
        for (i, (p, pages)) in self.results.iter().enumerate() {
            let (p1, p2) = (p.clone(), p.clone());
            results = results.child(
                row_shell(("pdf-res", i))
                    .child(icon("check", 13., OK))
                    .child(text_col(file_name(p), trf!("%d pages", *pages as i32)))
                    .child(button(("pdf-res-open", i), t("Open")).on_click(move |_, _, _| services::open_tool(&format!("pdf:{}", p1.display()))))
                    .child(icon_button(("pdf-res-dir", i), "folder", 11.).on_click(move |_, _, _| fsx::reveal(&p2))),
            );
        }
        let tab = self.tab;
        div()
            .id("pdftools-tool")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(SP_PAGE))
            .flex()
            .flex_col()
            .gap(px(14.))
            .font_family(ui_font())
            .on_drop(cx.listener(|v, paths: &ExternalPaths, _, cx| v.add(paths.paths().to_vec(), None, cx)))
            .child(page_head("PDF tools", "Merge, split, extract and rotate pages, or turn images into a PDF. Your files are not changed: results are new files."))
            .child(tabs)
            .when_some(self.msg.clone(), |d, m| d.child(status_line(&m)))
            .child(body)
            .when((tab == 0 && self.merge.is_empty()) || (tab == 3 && self.imgs.is_empty()) || (tab == 1 && self.split_src.is_none()) || (tab == 2 && self.rot_src.is_none()), |d| {
                d.child(drop_zone("pdf-tools-drop", if tab == 3 { "image" } else { "pdf" }, if tab == 3 { "Drop images here" } else { "Drop PDF files here" }).on_drop(cx.listener(move |v, paths: &ExternalPaths, _, cx| {
                    v.add(paths.paths().to_vec(), Some(tab), cx)
                })))
            })
            .child(
                panel(t("Save"))
                    .child(
                        hrow()
                            .gap(px(6.))
                            .flex_wrap()
                            .child(chip("pdf-out-here", t("Next to the original"), self.out_dir.is_none()).on_click(cx.listener(|v, _, _, cx| {
                                v.out_dir = None;
                                cx.notify();
                            })))
                            .child(chip("pdf-out-dir", t("In a folder…"), self.out_dir.is_some()).on_click(cx.listener(|v, _, _, cx| v.pick_out(cx))))
                            .child(div().flex_1().min_w_0().overflow_hidden().whitespace_nowrap().text_ellipsis().child(small(out))),
                    )
                    .child(
                        hrow()
                            .gap(px(8.))
                            .child(div().flex_1())
                            .child(primary_button("pdf-run", if self.busy { t("Working…") } else { t(action) }).when(!can, |d| d.opacity(0.4).cursor_default()).on_click(cx.listener(|v, _, _, cx| v.run(cx)))),
                    ),
            )
            .when(!self.results.is_empty(), |d| d.child(panel(t("Results")).child(results)))
    }
}
