//! # kinora-pdf
//!
//! Logic of Kinora's smart PDF reader. The reader window lives in `app/src/pdf/`, the hub page in
//! `app/src/tools/pdf.rs`.
//!
//! | Module | What |
//! |---|---|
//! | [`render`] | `Windows.Data.Pdf` page renderer (WinRT, built into Windows; no extra DLLs), one worker per document |
//! | [`extract`] | lopdf / pdf-extract: page boxes, rotation, outline, title, positioned glyphs (background worker) |
//! | [`repair`] | in-memory fixes before extraction: ToUnicode rebuilt from embedded fonts, form XObjects inlined, images dropped |
//! | [`text`] | lines in logical order (visual→logical fix for Arabic), words, selection rectangles, folded search |
//! | [`geom`] | user space ↔ normalized page coordinates, continuous-scroll layout, zoom steps |
//! | [`store`] | sidecar annotations `data_dir()\pdf\<sha256>.json` (+ clips), filters, tags |
//! | [`hash`] | SHA-256 document identity |
//! | [`rank`] | chunking + TF-IDF/BM25 retrieval for questions about the document |
//! | [`ai`] | smart-help prompts and privacy preview (transport: the `kinora-ai` crate) |
//! | [`cred`] | compatibility shim (keys live in `kinora-ai`) |
//! | [`edit`] | editing model of the reader's text fields (caret, selection, graphemes, IME) |
//! | [`export`] | Markdown / HTML notes export, annotated PDF copy (real PDF annotations) |
//! | [`clipboard`] | clipboard image → PNG (PNG / DIB formats) |
//! | [`recent`] | recent documents with last position |
//!
//! `services::open_tool("pdf:<path>")` opens a document (routed by the app); `"pdf"` shows the
//! hub page.

pub mod ai;
pub mod clipboard;
pub mod cred;
pub mod edit;
pub mod export;
pub mod extract;
pub mod geom;
pub mod hash;
pub mod rank;
pub mod recent;
pub mod render;
pub mod repair;
pub mod store;
pub mod text;

use kinora_shell_core::runtime::Module;
use kinora_shell_core::settings::{self, button, choice, header, note, slider, toggle};

/// Settings keys (`shell.json`). AI provider, model and language are `ai.*` keys of the
/// `kinora-ai` crate; API keys are in Credential Manager.
pub mod keys {
    /// Zoom of a newly opened document: 0 = fit width, 1 = fit page, 2 = 100 %.
    pub const DEFAULT_ZOOM: &str = "pdf.defaultZoom";
    /// Reopen documents at the last position (bool, default on).
    pub const RESTORE: &str = "pdf.restorePosition";
    /// Show the thumbnails sidebar when a document opens (bool, default on).
    pub const THUMBNAILS: &str = "pdf.thumbnails";
    /// Default highlight colour (index into `store::Color::ALL`).
    pub const HIGHLIGHT_COLOR: &str = "pdf.highlightColor";
    /// Page image cache per window, MB (default 384).
    pub const CACHE_MB: &str = "pdf.cacheMb";
}

pub const PAGE: &str = "PDF reader";

/// English name of the answer language (Settings › AI).
pub fn answer_language() -> &'static str {
    kinora_ai::answer_language()
}

/// Lower the current thread to background mode (workers must never lag a game).
pub(crate) fn background_thread() {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN};
        // SAFETY: affects only the calling thread.
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
        }
    }
}

/// Is `path` a PDF file name?
pub fn is_pdf(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

#[derive(Default)]
struct PdfModule;

fn page() {
    settings::page(
        PAGE,
        "\u{EA90}",
        70,
        vec![
            header("Reading"),
            choice(keys::DEFAULT_ZOOM, "Zoom when a document opens", &["Fit width", "Fit page", "100 %"], 0),
            toggle(keys::RESTORE, "Reopen documents where you left off", true),
            toggle(keys::THUMBNAILS, "Show page thumbnails", true),
            choice(keys::HIGHLIGHT_COLOR, "Highlight colour", &["Yellow", "Green", "Blue", "Pink", "Orange"], 0),
            slider(keys::CACHE_MB, "Page image cache", 128.0, 1024.0, 64.0, 384.0).unit("MB"),
            header("Smart help"),
            note("Define, explain, translate, summarize and ask questions with the AI provider you choose (Claude, ChatGPT, Gemini, a local Ollama model and more)."),
            button("AI provider and model…", || kinora_shell_core::services::open_settings(kinora_ai::PAGE)),
            header("Documents"),
            button("Clear recent documents", recent::clear),
            note("Highlights and notes are stored in Kinora's data folder, never inside your PDF files."),
        ],
    );
}

impl Module for PdfModule {
    fn id(&self) -> &'static str {
        "pdf"
    }
    fn start(&mut self) {
        page();
        // The shared "AI" settings page (provider, model, language, per-feature overrides).
        kinora_ai::register_settings(|| kinora_shell_core::services::open_tool("ai"));
    }
    fn stop(&mut self) {}
    fn on_setting(&mut self, _key: &str) {}
}

/// Shell modules of the PDF reader (just the Settings page).
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(PdfModule)]
}
