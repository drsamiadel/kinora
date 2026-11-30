//! Shell-thread module: the "Files" Settings page and the organizer watchers (started when
//! `files.organizer.watch` is on, restarted when it or a `files.organizer.*` key changes).

use kinora_shell_core::runtime::Module;
use kinora_shell_core::services;
use kinora_shell_core::settings::{self, button, header, note, slider, text, toggle};
use kinora_shell_core::tr;

use crate::{organizer, rename, PAGE};

/// Settings key: open merged / split / converted PDFs in Kinora's reader.
pub const KEY_PDF_OPEN: &str = "files.pdf.openResult";
/// Settings key: default image quality.
pub const KEY_IMG_QUALITY: &str = "files.images.quality";
/// Settings key: default suffix for image results next to the original.
pub const KEY_IMG_SUFFIX: &str = "files.images.suffix";
/// Settings key: keep EXIF by default.
pub const KEY_IMG_EXIF: &str = "files.images.keepExif";
/// Settings key: keep the original when the result is not smaller.
pub const KEY_IMG_SKIP_LARGER: &str = "files.images.skipLarger";

fn register_page() {
    settings::page(
        PAGE,
        "\u{E8F1}",
        64,
        vec![
            header("Downloads organizer"),
            toggle(organizer::KEY_WATCH, "Organize new downloads automatically", false)
                .hint("Watches the folders chosen in the Downloads organizer while Kinora runs. Downloads in progress and open files are left alone."),
            toggle(organizer::KEY_NOTIFY, "Tell me when files were organized", true).visible_if(|| settings::get_bool(organizer::KEY_WATCH, false)),
            slider(organizer::KEY_QUIET, "Wait after the last change", 2.0, 60.0, 1.0, 5.0)
                .unit("s")
                .visible_if(|| settings::get_bool(organizer::KEY_WATCH, false)),
            toggle(organizer::KEY_AUTOCLEAN, "Also move old files to the Recycle Bin while watching", false)
                .hint("Once a day, for folders with \"Clean files older than\" set.")
                .visible_if(|| settings::get_bool(organizer::KEY_WATCH, false)),
            button("Open the Downloads organizer", || services::open_tool("organizer")),
            header("Bulk renamer"),
            note("Every rename can be undone from the renamer (\"Undo last rename\"); the last 20 batches are kept."),
            button("Undo last rename", || {
                let msg = match rename::undo_last(&rename::journal_path()) {
                    Ok(n) => kinora_shell_core::trf!("%d items got their old names back.", n as i32),
                    Err(e) => tr(&e),
                };
                services::notify(&tr("Bulk renamer"), &msg);
                crate::SIGNAL.bump();
            }),
            button("Open the bulk renamer", || services::open_tool("rename")),
            header("Image tools"),
            slider(KEY_IMG_QUALITY, "Default quality", 40.0, 100.0, 1.0, 82.0).unit("%").hint("JPEG, WebP and AVIF"),
            text(KEY_IMG_SUFFIX, "Name suffix next to the original", "-small"),
            toggle(KEY_IMG_EXIF, "Keep photo details (EXIF) by default", false).hint("Camera, date and location. Off removes them, which is safer for sharing."),
            toggle(KEY_IMG_SKIP_LARGER, "Keep the original when the result is not smaller", true),
            header("PDF tools"),
            toggle(KEY_PDF_OPEN, "Open the result in Kinora's PDF reader", true),
        ],
    );
}

/// The module.
#[derive(Default)]
pub struct FilesModule;

impl Module for FilesModule {
    fn id(&self) -> &'static str {
        "files"
    }
    fn order(&self) -> i32 {
        190
    }
    fn start(&mut self) {
        register_page();
        organizer::sync_watchers();
    }
    fn stop(&mut self) {
        organizer::stop_watchers();
    }
    fn on_setting(&mut self, key: &str) {
        if key.starts_with("files.organizer.") || key == settings::ALL {
            organizer::sync_watchers();
        }
    }
}
