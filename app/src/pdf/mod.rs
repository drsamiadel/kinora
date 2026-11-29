//! The smart PDF reader window (one window per document, like a studio). Logic lives in the
//! `kinora-pdf` crate; this module is the GPUI side:
//!
//! - [`reader`]: state, input handling, rendering requests, selection, annotations, AI jobs,
//! - [`view`]: the document viewport, toolbar, sidebars, floating selection toolbar, menus,
//! - [`panels`]: the notes panel and the smart-help (Claude) panel,
//! - [`input`]: text boxes (multi-line notes, masked API key).
//!
//! Entry points: [`open_reader`] (hub page, `services::open_tool("pdf:<path>")`, command line,
//! second launches with a `.pdf` path, drag & drop) and [`pick_and_open`] (file dialog).

pub mod input;
mod panels;
mod reader;
mod view;

use gpui::*;
use std::path::{Path, PathBuf};

pub use reader::PdfReader;

/// Open windows: (normalized path, window).
#[derive(Default)]
struct Readers(Vec<(String, WindowHandle<PdfReader>)>);
impl Global for Readers {}

fn norm(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

fn absolute(p: &str) -> PathBuf {
    let p = p.trim().trim_matches('"');
    match std::fs::canonicalize(p) {
        Ok(c) => {
            let s = c.display().to_string();
            PathBuf::from(s.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(s))
        }
        Err(_) => PathBuf::from(p),
    }
}

/// Open `path` in a reader window (or bring its window to the front).
pub fn open_reader(path: &str, cx: &mut App) {
    let path = absolute(path);
    if !path.is_file() {
        crate::toast::show(cx, kinora_shell_core::tr("PDF reader"), kinora_shell_core::trf!("File not found: %s", path.display()), false);
        return;
    }
    let key = norm(&path);
    // Existing window?
    let existing = cx.try_global::<Readers>().and_then(|r| r.0.iter().find(|(k, _)| *k == key).map(|(_, h)| *h));
    if let Some(h) = existing {
        if h.update(cx, |_, window, _| window.activate_window()).is_ok() {
            return;
        }
    }
    let title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "PDF".into());
    let sz = size(px(1180.), px(820.));
    let bounds = Bounds::centered(None, sz, cx);
    let p2 = path.clone();
    let r = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some(title.into()), appears_transparent: true, traffic_light_position: crate::theme::NATIVE_WINDOW_BUTTONS.then(|| point(px(16.), px(16.))) }),
            window_min_size: Some(size(px(720.), px(480.))),
            app_id: Some("kinora".into()),
            ..Default::default()
        },
        |window, cx| cx.new(|cx| PdfReader::new(p2, window, cx)),
    );
    match r {
        Ok(h) => {
            let _ = h.update(cx, |_, window, _| window.activate_window());
            let mut list = cx.try_global::<Readers>().map(|r| r.0.clone()).unwrap_or_default();
            // Forget closed windows.
            let alive: Vec<WindowId> = cx.windows().iter().map(|w| w.window_id()).collect();
            list.retain(|(_, w)| alive.contains(&w.window_id()));
            list.push((key, h));
            cx.set_global(Readers(list));
        }
        Err(e) => log::error!("open pdf reader: {e:#}"),
    }
}

/// File dialog → open each chosen PDF.
pub fn pick_and_open(cx: &mut App) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some(kinora_shell_core::tr("Open PDF").into()) });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = rx.await {
            let _ = cx.update(|cx| {
                for p in paths {
                    let s = p.display().to_string();
                    if kinora_pdf::is_pdf(&s) {
                        open_reader(&s, cx);
                    } else {
                        crate::toast::show(cx, kinora_shell_core::tr("PDF reader"), kinora_shell_core::tr("Only PDF files can be opened here."), false);
                    }
                }
            });
        }
    })
    .detach();
}

/// Open PDFs dropped on a window; returns true when at least one was a PDF.
pub fn open_dropped(paths: &ExternalPaths, cx: &mut App) -> bool {
    let mut any = false;
    for p in paths.paths() {
        let s = p.display().to_string();
        if kinora_pdf::is_pdf(&s) {
            any = true;
            open_reader(&s, cx);
        }
    }
    any
}
