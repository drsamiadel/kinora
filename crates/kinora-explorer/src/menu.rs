//! The menu as the user configured it: settings → layout → `HKCU\Software\Classes`.
//!
//! Settings keys: `explorer.menu` (false) — the "Kinora" item is installed;
//! `explorer.action.<id>` (true) — each action (see [`crate::actions::Action::id`]).
//!
//! The menu is persistent by design (it starts Kinora when Kinora is closed), so stopping
//! Kinora does not remove it; turning `explorer.menu` off does, and so does
//! `kinora.exe --explorer-uninstall`. It is rewritten (only when it differs) at every start, so a
//! moved `kinora.exe` keeps working, and when the language changes.

use parking_lot::Mutex;

use crate::actions::Action;
use crate::layout::{self, KeySpec, Store, WinReg};
use crate::openwith;
use kinora_shell_core::{settings, tr, util};

/// Settings key: menu installed.
pub const KEY: &str = "explorer.menu";
/// Windows 11 "classic context menu" switch (the Tweaks tool's `explorer.classic-menu`).
pub const CLASSIC_MENU_KEY: &str = r"Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\InprocServer32";

static LOCK: Mutex<Option<String>> = Mutex::new(None);

/// Does the user want the menu?
pub fn wanted() -> bool {
    settings::get_bool(KEY, false)
}

/// Is this action turned on?
pub fn action_on(a: Action) -> bool {
    settings::get_bool(&a.key(), true)
}

/// Path of the running `kinora.exe` (no `\\?\` prefix).
pub fn exe_path() -> String {
    let p = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "kinora.exe".into());
    p.strip_prefix(r"\\?\").map(str::to_owned).unwrap_or(p)
}

/// The layout for the current settings, exe and language. While the Windows 11 menu entry is
/// active ([`crate::modern::active`]), the contexts it covers keep no classic entry.
pub fn current_layout() -> Vec<KeySpec> {
    let modern = crate::modern::active();
    layout::layout_where(&exe_path(), &action_on, &|s| tr(s), &|c| !(modern && layout::covered_by_modern(c)))
}

/// Make the registry match the settings (any thread). `Ok(true)` = something was written.
pub fn apply() -> Result<bool, String> {
    let mut last = LOCK.lock();
    let mut reg = WinReg::classes();
    let r = if wanted() {
        layout::sync(&mut reg, &current_layout())
    } else if layout::installed_signature(&reg).is_some() || layout::owned_keys().iter().any(|k| reg.exists(k)) {
        layout::uninstall(&mut reg).map(|_| true)
    } else {
        Ok(false)
    };
    match &r {
        Ok(true) => util::log(if wanted() { "explorer: menu written" } else { "explorer: menu removed" }),
        Ok(false) => {}
        Err(e) => util::log(format!("explorer: {e}")),
    }
    // "Open with → Kinora" for PDFs follows the menu switch and its own one.
    let ow = apply_open_with();
    match &ow {
        Ok(true) => util::log(if open_with_wanted() { "explorer: open-with written" } else { "explorer: open-with removed" }),
        Ok(false) => {}
        Err(e) => util::log(format!("explorer: open-with: {e}")),
    }
    let r = match (r, ow) {
        (Err(e), _) | (Ok(_), Err(e)) => Err(e),
        (Ok(a), Ok(b)) => Ok(a || b),
    };
    *last = r.as_ref().err().cloned();
    r
}

/// Should "Open with → Kinora" be registered (menu on and [`openwith::KEY`] for PDFs or
/// [`openwith::ARCHIVE_KEY`] for archives on)?
pub fn open_with_wanted() -> bool {
    wanted() && (open_with_pdf() || open_with_archives())
}

/// "Open with → Kinora" for PDF files (default on).
pub fn open_with_pdf() -> bool {
    settings::get_bool(openwith::KEY, true)
}

/// "Open with → Kinora" for archives (default off: opt-in).
pub fn open_with_archives() -> bool {
    settings::get_bool(openwith::ARCHIVE_KEY, false)
}

fn apply_open_with() -> Result<bool, String> {
    let exe = exe_path();
    let mut classes = WinReg::classes();
    let mut user = WinReg::new("");
    let r = if open_with_wanted() {
        let (pdf, arc) = (open_with_pdf(), open_with_archives());
        let mut changed = false;
        if !pdf {
            changed |= openwith::remove_type(&mut classes, &mut user, &exe, &["pdf"], openwith::PROGID)?;
        }
        if !arc {
            changed |= openwith::remove_type(&mut classes, &mut user, &exe, &crate::layout::ARCHIVE_EXTS, openwith::ARCHIVE_PROGID)?;
        }
        openwith::sync(&mut classes, &mut user, &openwith::layout_for(&exe, &|s| tr(s), pdf, arc)).map(|w| w || changed)
    } else if openwith::present(&classes, &user, &exe) {
        openwith::uninstall(&mut classes, &mut user, &exe).map(|_| true)
    } else {
        Ok(false)
    };
    if matches!(r, Ok(true)) {
        openwith::notify_shell();
    }
    r
}

/// Is "Open with → Kinora" for PDFs in the registry right now?
pub fn open_with_installed() -> bool {
    openwith::installed(&WinReg::classes(), &exe_path())
}

/// Is the menu in the registry right now?
pub fn installed() -> bool {
    layout::installed_signature(&WinReg::classes()).is_some()
}

/// Error of the last [`apply`], if it failed.
pub fn last_error() -> Option<String> {
    LOCK.lock().clone()
}

/// Is the Windows 11 classic context menu switched on (so "Kinora" shows at the top level)?
pub fn classic_menu_on() -> bool {
    WinReg::new("").exists(CLASSIC_MENU_KEY)
}

/// Windows 11 or later (build ≥ 22000), where the classic items sit under "Show more options".
pub fn is_windows_11() -> bool {
    util::reg_string(
        kinora_shell_core::windows::Win32::System::Registry::HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        "CurrentBuildNumber",
    )
    .and_then(|b| b.trim().parse::<u32>().ok())
    .is_some_and(|b| b >= 22000)
}
