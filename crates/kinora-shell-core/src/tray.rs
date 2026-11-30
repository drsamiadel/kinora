//! Kinora's notification-area (tray) icon, owned by the shell thread.
//!
//! * Left click → [`services::open_hub`].
//! * Right click → a menu of the items registered with [`add_item`] (labels are English and
//!   translated with `tr` when the menu opens; RTL in Arabic).
//! * Re-added automatically when Explorer restarts (`TaskbarCreated`).
//!
//! Every function is callable from any thread; actions run on the shell thread.
//!
//! ```ignore
//! tray::add_item("Clean now", || services::run_cleaner());
//! tray::add_separator();
//! tray::add_item("Quit Kinora", || app_quit());
//! tray::show("Kinora");
//! ```

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use parking_lot::Mutex;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{i18n, runtime, services, util};

const WM_TRAY: u32 = WM_APP + 20;
const ICON_ID: u32 = 1;
/// `MAKEINTRESOURCE(1)`: an integer resource id smuggled in a pointer (not dereferenced).
#[allow(clippy::manual_dangling_ptr)]
const MAKEINTRESOURCE_1: *const u16 = 1 as *const u16;

/// Id of a menu item from [`add_item`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TrayItemId(pub u32);

type Action = Arc<dyn Fn() + Send + Sync>;

struct Item {
    id: u32,
    label: String, // empty = separator
    action: Option<Action>,
}

static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
static NEXT: Mutex<u32> = Mutex::new(100);

thread_local! {
    static SHOWN: Cell<bool> = const { Cell::new(false) };
    static TIP: RefCell<String> = const { RefCell::new(String::new()) };
}

fn next_id() -> u32 {
    let mut n = NEXT.lock();
    *n += 1;
    *n
}

/// Append a right-click menu item; `action` runs on the shell thread.
pub fn add_item(label: &str, action: impl Fn() + Send + Sync + 'static) -> TrayItemId {
    let id = next_id();
    ITEMS.lock().push(Item { id, label: label.to_owned(), action: Some(Arc::new(action)) });
    TrayItemId(id)
}

/// Append a separator line.
pub fn add_separator() -> TrayItemId {
    let id = next_id();
    ITEMS.lock().push(Item { id, label: String::new(), action: None });
    TrayItemId(id)
}

/// Remove a menu item / separator.
pub fn remove_item(id: TrayItemId) {
    ITEMS.lock().retain(|i| i.id != id.0);
}

fn nid(tip: &str) -> NOTIFYICONDATAW {
    let mut n = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: runtime::host(),
        uID: ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        ..Default::default()
    };
    unsafe {
        let inst = GetModuleHandleW(None).ok();
        // Resource id 1 is the app icon (set by the app's build script); fall back to the
        // generic application icon.
        n.hIcon = inst
            .and_then(|i| LoadIconW(Some(i.into()), PCWSTR(MAKEINTRESOURCE_1)).ok())
            .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
            .unwrap_or_default();
    }
    let w: Vec<u16> = tip.encode_utf16().take(n.szTip.len() - 1).collect();
    n.szTip[..w.len()].copy_from_slice(&w);
    n
}

fn add_now() {
    let tip = TIP.with(|t| t.borrow().clone());
    let n = nid(&tip);
    if unsafe { Shell_NotifyIconW(NIM_ADD, &n) }.as_bool() {
        SHOWN.with(|s| s.set(true));
    } else {
        util::log("tray: Shell_NotifyIcon(NIM_ADD) failed");
    }
}

/// Show the tray icon with this tooltip (or update the tooltip when already shown).
pub fn show(tooltip: &str) {
    let tip = tooltip.to_owned();
    runtime::post(move || {
        TIP.with(|t| *t.borrow_mut() = tip.clone());
        if SHOWN.with(Cell::get) {
            let n = nid(&tip);
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &n);
            }
        } else {
            add_now();
        }
    });
}

/// Remove the tray icon.
pub fn hide() {
    runtime::post(remove_now);
}

fn remove_now() {
    if SHOWN.with(|s| s.replace(false)) {
        let n = nid("");
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &n);
        }
    }
}

/// Explorer restarted: the icon is gone, add it again.
pub(crate) fn taskbar_created() {
    if SHOWN.with(Cell::get) {
        add_now();
    }
}

pub(crate) fn shutdown() {
    let _ = SHOWN.try_with(|_| remove_now());
}

fn popup_menu() {
    let items: Vec<(u32, String, Option<Action>)> = ITEMS.lock().iter().map(|i| (i.id, i.label.clone(), i.action.clone())).collect();
    if items.is_empty() {
        return;
    }
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (id, label, _) in &items {
            if label.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            } else {
                let w = util::wide(&i18n::tr(label));
                let _ = AppendMenuW(menu, MF_STRING, *id as usize, PCWSTR(w.as_ptr()));
            }
        }
        let host = runtime::host();
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(host);
        let mut flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        if i18n::rtl() {
            flags |= TPM_LAYOUTRTL | TPM_RIGHTALIGN;
        }
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y, None, host, None).0 as u32;
        let _ = PostMessageW(Some(host), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        if let Some((_, _, Some(a))) = items.into_iter().find(|(id, _, _)| *id == cmd) {
            a();
        }
    }
}

/// Tray callback messages arriving at the runtime host window.
pub(crate) fn host_message(m: u32, _w: WPARAM, l: LPARAM) -> Option<LRESULT> {
    if m != WM_TRAY {
        return None;
    }
    match l.0 as u32 & 0xFFFF {
        WM_LBUTTONUP => services::open_hub(),
        WM_RBUTTONUP | WM_CONTEXTMENU => popup_menu(),
        _ => {}
    }
    Some(LRESULT(0))
}
