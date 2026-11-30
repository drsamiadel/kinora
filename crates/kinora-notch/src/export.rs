//! Export the task list (`tasks.json`): "Export tasks…" (Save dialog: Markdown checklist, CSV for
//! Excel with a UTF-8 BOM, or JSON) and "Copy tasks as text" (clipboard). Used by the tasks card
//! in the notch and the Settings → Notch page.
//!
//! The list is read from `tasks.json` (the notch saves it on every change), so both entry points
//! work even while the notch is hidden or turned off. The Save dialog runs on its own STA thread
//! so the shell thread (hotkeys, the notch's animation) never waits on it.

use kinora_shell_core::{runtime, services, tr, util};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{FileSaveDialog, IFileSaveDialog, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, SIGDN_FILESYSPATH};
use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE};

use crate::logic::{self, ExportLabels, Task, TaskFormat};
use crate::{island, sys};

const CF_UNICODETEXT: u32 = 13;

/// The saved list (`<data dir>\tasks.json`).
fn load() -> Vec<Task> {
    util::read_text(&util::data_dir().join("tasks.json")).map(|s| logic::tasks_from_json(&s)).unwrap_or_default()
}

fn labels() -> ExportLabels {
    ExportLabels { title: tr("Tasks"), due: tr("Due"), task: tr("Task"), done: tr("Done") }
}

/// Render the saved list (`None` when it is empty).
fn render(fmt: TaskFormat) -> Option<Vec<u8>> {
    let tasks = load();
    if tasks.is_empty() {
        return None;
    }
    Some(logic::export_tasks(&tasks, fmt, &labels(), &sys::fmt_stamp))
}

/// A short notice: in the notch when it runs, else a normal notification. Any thread.
fn notice(ok: bool, title: String, text: String) {
    runtime::post(move || {
        if island::running() {
            services::notch_toast(if ok { "\u{E73E}" } else { "\u{E783}" }, &title, &text, 2600);
        } else {
            services::notify(&title, &text);
        }
    });
}

/// "Copy tasks as text": `☐ task — 2026-11-27 17:30` lines on the clipboard. Shell thread.
pub fn copy_text() {
    let Some(bytes) = render(TaskFormat::Text) else {
        notice(false, tr("No tasks to export"), String::new());
        return;
    };
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let n = text.lines().count();
    if set_clipboard(&text) {
        let count = if n == 1 { kinora_shell_core::trf!("%d task", n) } else { kinora_shell_core::trf!("%d tasks", n) };
        notice(true, tr("Tasks copied"), count);
    } else {
        notice(false, tr("Could not copy the tasks"), String::new());
    }
}

/// Put Unicode text on the clipboard (through a temporary message-only window, since
/// `EmptyClipboard` needs an owner window for `SetClipboardData` to succeed).
pub(crate) fn set_clipboard(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let Ok(owner) = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None) else {
            return false;
        };
        let mut ok = false;
        // Another app may hold the clipboard for a moment: retry briefly.
        for _ in 0..10 {
            if OpenClipboard(Some(owner)).is_ok() {
                ok = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if ok {
            ok = false;
            if EmptyClipboard().is_ok() {
                if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
                    let p = GlobalLock(h) as *mut u16;
                    if !p.is_null() {
                        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                        let _ = GlobalUnlock(h);
                        // On success the clipboard owns the memory.
                        ok = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0))).is_ok();
                    }
                    if !ok {
                        let _ = GlobalFree(Some(HGLOBAL(h.0)));
                    }
                }
            }
            let _ = CloseClipboard();
        }
        let _ = DestroyWindow(owner);
        ok
    }
}

/// "Export tasks…": Save dialog with Markdown / CSV / JSON, then write the file. Returns at
/// once (the dialog has its own thread). Any thread.
pub fn save_dialog() {
    if load().is_empty() {
        notice(false, tr("No tasks to export"), String::new());
        return;
    }
    let _ = std::thread::Builder::new().name("kinora-notch-export".into()).spawn(|| {
        let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
        match pick_path() {
            Ok(Some((path, fmt))) => match render(fmt).map(|b| std::fs::write(&path, b)) {
                Some(Ok(())) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    notice(true, tr("Tasks exported"), name);
                }
                Some(Err(e)) => {
                    util::log(format!("notch: export tasks to {}: {e}", path.display()));
                    notice(false, tr("Could not export tasks"), e.to_string());
                }
                None => notice(false, tr("No tasks to export"), String::new()),
            },
            Ok(None) => {} // cancelled
            Err(e) => {
                util::log(format!("notch: export dialog: {e}"));
                notice(false, tr("Could not export tasks"), e.to_string());
            }
        }
        if com {
            unsafe { CoUninitialize() };
        }
    });
}

/// Run the Save dialog: `Ok(None)` when cancelled. STA thread.
fn pick_path() -> windows::core::Result<Option<(std::path::PathBuf, TaskFormat)>> {
    const TYPES: [TaskFormat; 3] = [TaskFormat::Markdown, TaskFormat::Csv, TaskFormat::Json];
    let names = [HSTRING::from(tr("Markdown checklist")), HSTRING::from(tr("CSV for Excel")), HSTRING::from("JSON")];
    let specs = [w!("*.md"), w!("*.csv"), w!("*.json")];
    let filters: Vec<COMDLG_FILTERSPEC> = names.iter().zip(specs).map(|(n, s)| COMDLG_FILTERSPEC { pszName: PCWSTR(n.as_ptr()), pszSpec: s }).collect();
    unsafe {
        let d: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
        d.SetFileTypes(&filters)?;
        d.SetFileTypeIndex(1)?;
        // With a default extension set, the dialog appends the extension of the chosen type.
        d.SetDefaultExtension(w!("md"))?;
        d.SetFileName(&HSTRING::from(tr("Tasks")))?;
        d.SetTitle(&HSTRING::from(tr("Export tasks")))?;
        d.SetOptions(d.GetOptions()? | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM)?;
        if d.Show(None::<HWND>).is_err() {
            return Ok(None); // cancelled (or could not show)
        }
        let item = d.GetResult()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = std::path::PathBuf::from(p.to_string().unwrap_or_default());
        CoTaskMemFree(Some(p.0 as *const _));
        let by_ext = path.extension().and_then(|e| e.to_str()).and_then(TaskFormat::from_ext);
        let by_type = d.GetFileTypeIndex().ok().and_then(|i| TYPES.get((i as usize).wrapping_sub(1)).copied());
        let fmt = by_ext.or(by_type).unwrap_or(TaskFormat::Markdown);
        Ok(Some((path, fmt)))
    }
}
