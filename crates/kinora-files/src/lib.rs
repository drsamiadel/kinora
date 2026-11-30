//! # kinora-files
//!
//! File tools of the Kinora hub (logic only; the GPUI views live in `app/src/tools/`):
//!
//! | Module | What | Hub route |
//! |---|---|---|
//! | [`rename`] | bulk renamer: rule pipeline, live preview with conflicts, two-phase apply, undo journal, presets | `rename:<paths>` |
//! | [`organizer`] | downloads auto-organizer: classify by type / month, skip partial downloads, preview, undo, `ReadDirectoryChangesW` watcher, old files → Recycle Bin | – |
//! | [`images`] | compress / resize / convert images (JPEG, PNG, WebP lossy + lossless, AVIF), EXIF keep / strip, batch with progress | `images:<paths>` |
//! | [`pdftools`] | merge, split, extract, rotate, images → PDF (`lopdf`) | `pdfmerge:<paths>` |
//! | [`module`] | shell-thread module: the "Files" Settings page, starts / stops the organizer watchers | – |
//!
//! Nothing here deletes a file for good: renames and organizer moves are journaled in
//! `data_dir()` and can be undone, cleaned files go to the Recycle Bin, image / PDF tools always
//! write new files next to (or away from) the originals.
#![cfg(windows)]
#![warn(missing_docs)]

pub mod fsx;
pub mod images;
pub mod module;
pub mod organizer;
pub mod pdftools;
pub mod rename;
pub mod signal;

use kinora_shell_core::Module;

/// Changes of any background job of this crate (organizer runs, image batches, renamer
/// requests). GPUI views wait on it instead of polling.
pub static SIGNAL: signal::Signal = signal::Signal::new();

/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Files";

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::FilesModule)]
}

/// Paths of a hub route like `rename:C:\a.txt|C:\b.txt` (the part after the first `:`; `|`
/// separates paths). `None` when `id` does not start with `prefix:`.
pub fn route_paths(id: &str, prefix: &str) -> Option<Vec<std::path::PathBuf>> {
    let rest = id.strip_prefix(prefix)?.strip_prefix(':')?;
    Some(rest.split('|').map(str::trim).filter(|p| !p.is_empty()).map(std::path::PathBuf::from).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn route_paths_split() {
        let p = super::route_paths(r"rename:C:\a b.txt|D:\صور\x.jpg|", "rename").unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1], std::path::PathBuf::from(r"D:\صور\x.jpg"));
        assert!(super::route_paths(r"images:C:\a", "rename").is_none());
        assert!(super::route_paths(r"renamex:C:\a", "rename").is_none());
    }
}
