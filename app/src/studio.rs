//! One studio window at a time.
//!
//! The video editor and the audio editor share a single "studio" slot. Opening a project while a
//! studio window is open:
//! - same project → that window is brought to the front;
//! - the open studio is exporting → it is brought to the front and a toast explains why (closing
//!   it would hide the export's progress);
//! - otherwise the current project is saved, its window closed, and the new studio opens with the
//!   same bounds (and maximized state), so it feels like the window switched project.
//!
//! Closing and reopening (rather than swapping the project inside the window) is used because the
//! two editors are different views with their own window options, players and timers; replacing
//! the window gives both kinds one simple, leak-free path. Every entry point (hub recents, imports,
//! the recorder after a capture, `open_project` / second launches) goes through
//! `editor::open_editor` / `audio_editor::open_audio_editor`, which call [`prepare`] and
//! [`register`], so the rule cannot be bypassed.

use gpui::*;
use kinora_shell_core::tr;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Video,
    Audio,
}

struct Studio {
    window: AnyWindowHandle,
    kind: Kind,
    path: PathBuf,
}

#[derive(Default)]
struct Slot(Option<Studio>);
impl Global for Slot {}

/// What the opener should do.
pub enum Prepare {
    /// The project is already open (its window was activated) or the current studio is busy.
    Stop,
    /// Open the new studio; reuse these bounds if the previous window had some.
    Open(Option<WindowBounds>),
}

fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    norm(a) == norm(b)
}

fn alive(w: AnyWindowHandle, cx: &App) -> bool {
    cx.windows().iter().any(|h| h.window_id() == w.window_id())
}

/// Is `path` the project shown by the open studio window? (Cheap check before loading.)
pub fn is_current(path: &Path, cx: &App) -> bool {
    cx.try_global::<Slot>()
        .and_then(|s| s.0.as_ref())
        .is_some_and(|s| same_path(&s.path, path) && alive(s.window, cx))
}

/// Close the current studio (saving it) unless it already shows `path` or is busy.
/// Must not be called while the studio window itself is being updated (callers defer).
pub fn prepare(path: &Path, cx: &mut App) -> Prepare {
    let Some(cur) = cx.try_global::<Slot>().and_then(|s| s.0.as_ref()).map(|s| (s.window, s.kind, s.path.clone())) else {
        return Prepare::Open(None);
    };
    let (window, kind, cur_path) = cur;
    if !alive(window, cx) {
        cx.set_global(Slot(None));
        return Prepare::Open(None);
    }
    if same_path(&cur_path, path) {
        let _ = window.update(cx, |_, w, _| w.activate_window());
        return Prepare::Stop;
    }
    // Ask the current editor to save and close; `None` = busy (exporting).
    let left: Option<Option<WindowBounds>> = match kind {
        Kind::Video => window.downcast::<crate::editor::Editor>().and_then(|h| h.update(cx, |e, w, cx| e.leave(w, cx)).ok()),
        Kind::Audio => window.downcast::<crate::audio_editor::AudioEditor>().and_then(|h| h.update(cx, |e, w, cx| e.leave(w, cx)).ok()),
    };
    match left {
        Some(Some(bounds)) => {
            cx.set_global(Slot(None));
            Prepare::Open(Some(bounds))
        }
        Some(None) => {
            let _ = window.update(cx, |_, w, _| w.activate_window());
            crate::toast::show(
                cx,
                tr("Export in progress"),
                tr("Kinora opens one studio at a time. Wait for the export to finish or cancel it, then open the other project."),
                false,
            );
            Prepare::Stop
        }
        // The window vanished or could not be updated: forget it and open normally.
        None => {
            cx.set_global(Slot(None));
            Prepare::Open(None)
        }
    }
}

/// Remember the newly opened studio window.
pub fn register(window: AnyWindowHandle, kind: Kind, path: &Path, cx: &mut App) {
    cx.set_global(Slot(Some(Studio { window, kind, path: path.to_path_buf() })));
}

/// Bounds for a new studio window: the previous studio's, else centered at `size`.
pub fn bounds(prev: Option<WindowBounds>, size: Size<Pixels>, cx: &App) -> WindowBounds {
    match prev {
        Some(WindowBounds::Fullscreen(b)) => WindowBounds::Windowed(b),
        Some(b) => b,
        None => WindowBounds::Windowed(Bounds::centered(None, size, cx)),
    }
}

#[cfg(test)]
mod tests {
    use super::same_path;
    use std::path::Path;

    #[test]
    fn paths_compare_loosely() {
        assert!(same_path(Path::new(r"C:\Videos\Kinora\rec 1"), Path::new("c:/videos/kinora/rec 1/")));
        assert!(!same_path(Path::new(r"C:\Videos\a"), Path::new(r"C:\Videos\b")));
    }
}
