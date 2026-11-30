//! Shell-thread module: the "Window tools" settings page, the hotkeys (snap layouts picker,
//! minimize all / bring back, move to the other monitor, always on top) and putting windows
//! back (un-pin) when Kinora stops or crashes.

use std::sync::OnceLock;

use kinora_shell_core::hotkeys::{self, HotkeyId};
use kinora_shell_core::settings::{self, button, header, hotkey, note, slider, toggle};
use kinora_shell_core::windows::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
use kinora_shell_core::{services, shell, tr, util, watchdog, Module};

use crate::{picker, win};

/// Settings page title (also the page id for `services::open_settings`).
pub const PAGE: &str = "Window tools";
/// Settings key: Kinora's snap layouts picker on (replaces Windows' Win+Z while on).
pub const KEY_LAYOUTS_ON: &str = "wintools.layoutsOn";
/// Settings key: picker hotkey.
pub const KEY_LAYOUTS: &str = "wintools.layoutsHotkey";
/// Settings key: minimize all / bring back hotkey (default none).
pub const KEY_MIN_ALL: &str = "wintools.minimizeAll";
/// Settings key: move the active window to the other monitor (default none).
pub const KEY_MOVE: &str = "wintools.moveMonitor";
/// Settings key: always-on-top toggle for the active window (default none).
pub const KEY_PIN: &str = "wintools.pin";
/// Settings key: gap between snapped windows (DIPs).
pub const KEY_GAP: &str = "wintools.gap";
/// Watchdog entry that un-pins windows if Kinora dies.
pub const WATCHDOG_ID: &str = "wintools.pins";
/// Command-line switch run by the watchdog: `--wintools-unpin <hwnd,hwnd…>`.
pub const UNPIN_ARG: &str = "--wintools-unpin";

/// Does Windows have its own snap layouts on Win+Z (Windows 11 with the flyout enabled)?
pub fn windows_has_snap_layouts() -> bool {
    let build: u32 = util::reg_string(HKEY_LOCAL_MACHINE, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber")
        .and_then(|b| b.trim().parse().ok())
        .unwrap_or(0);
    let flyout = util::reg_dword(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced", "EnableSnapAssistFlyout").unwrap_or(1);
    build >= 22000 && flyout != 0
}

/// Default of [`KEY_LAYOUTS_ON`]: off when Windows already has snap layouts.
pub fn layouts_default() -> bool {
    static D: OnceLock<bool> = OnceLock::new();
    *D.get_or_init(|| !windows_has_snap_layouts())
}

/// Is Kinora's picker on?
pub fn layouts_on() -> bool {
    settings::get_bool(KEY_LAYOUTS_ON, layouts_default())
}

/// Keep the watchdog's un-pin command in sync with the pinned windows. Shell thread.
pub fn sync_watchdog() {
    let p = win::pinned();
    if p.is_empty() {
        watchdog::clear_restore(WATCHDOG_ID);
    } else {
        let list: Vec<String> = p.iter().map(|h| h.to_string()).collect();
        let exe = std::env::current_exe().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
        watchdog::set_restore(WATCHDOG_ID, watchdog::Restore::Command { exe, args: format!("{UNPIN_ARG} {}", list.join(",")) });
    }
}

/// `kinora.exe --wintools-unpin <list>` (watchdog after a crash). `None` for other arguments.
pub fn cli(args: &[String]) -> Option<i32> {
    if args.get(1).map(String::as_str) != Some(UNPIN_ARG) {
        return None;
    }
    for h in args.get(2).map(String::as_str).unwrap_or("").split(',').filter_map(|x| x.trim().parse::<isize>().ok()) {
        win::unpin(h);
    }
    Some(0)
}

fn toast(title: &str, text: &str) {
    services::notch_toast("\u{E737}", &tr(title), text, 1600);
}

fn window_title(h: kinora_shell_core::windows::Win32::Foundation::HWND) -> String {
    shell::find(h).map(|w| w.title).unwrap_or_default()
}

/// The module.
#[derive(Default)]
pub struct WinToolsModule {
    keys: Vec<HotkeyId>,
}

impl WinToolsModule {
    fn bind_all(&mut self) {
        for k in self.keys.drain(..) {
            hotkeys::unbind(k);
        }
        let set = |key: &str, def: &str| !settings::get_str(key, def).trim().is_empty();
        if layouts_on() && set(KEY_LAYOUTS, "Win+Z") {
            self.keys.push(hotkeys::bind(KEY_LAYOUTS, "Win+Z", picker::open_for_foreground));
        }
        if set(KEY_MIN_ALL, "") {
            self.keys.push(hotkeys::bind(KEY_MIN_ALL, "", || {
                if services::game_active() {
                    return;
                }
                if win::minimize_all_toggle() {
                    toast("Minimized all windows", &tr("Press the shortcut again to bring them back"));
                }
            }));
        }
        if set(KEY_MOVE, "") {
            self.keys.push(hotkeys::bind(KEY_MOVE, "", || {
                if let Err(why) = win::move_to_next_monitor(shell::foreground()) {
                    toast("Move to the other monitor", &tr(why));
                }
            }));
        }
        if set(KEY_PIN, "") {
            self.keys.push(hotkeys::bind(KEY_PIN, "", || {
                let h = shell::foreground();
                match win::toggle_pin(h) {
                    Ok(on) => toast(if on { "Always on top: on" } else { "Always on top: off" }, &window_title(h)),
                    Err(why) => toast("Always on top", &tr(why)),
                }
            }));
        }
        hotkeys::reload();
    }
}

impl Module for WinToolsModule {
    fn id(&self) -> &'static str {
        "wintools"
    }
    fn start(&mut self) {
        let def = layouts_default();
        settings::page(
            PAGE,
            "\u{E737}",
            78,
            vec![
                button("Open Window tools", || services::open_tool("wintools")),
                header("Snap layouts"),
                toggle(KEY_LAYOUTS_ON, "Use Kinora's snap layouts picker", def).hint(
                    "Windows 11 has its own snap layouts on Win+Z. While this is on, Kinora's picker takes over that shortcut; turn it off to give Win+Z back to Windows.",
                ),
                hotkey(KEY_LAYOUTS, "Picker shortcut", "Win+Z").visible_if(layouts_on),
                slider(KEY_GAP, "Gap between snapped windows", 0.0, 32.0, 2.0, 0.0).unit("px"),
                header("Shortcuts"),
                hotkey(KEY_MIN_ALL, "Minimize all / bring back", ""),
                hotkey(KEY_MOVE, "Move the active window to the other monitor", ""),
                hotkey(KEY_PIN, "Always on top for the active window", ""),
                note("Windows of apps running as administrator, full-screen windows and games are left alone. Kinora takes \"always on top\" off again when it closes."),
            ],
        );
        self.bind_all();
    }
    fn stop(&mut self) {
        for k in self.keys.drain(..) {
            hotkeys::unbind(k);
        }
        win::unpin_all();
        win::forget_minimized();
        watchdog::clear_restore(WATCHDOG_ID);
    }
    fn on_setting(&mut self, key: &str) {
        if key == settings::ALL || key.starts_with("wintools.") {
            self.bind_all();
        }
    }
}
