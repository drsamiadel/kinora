//! Global hotkeys: Ctrl+Shift+R (start/stop), Ctrl+Shift+P (pause/resume).

use crate::HotkeyAction;
use crossbeam_channel::{unbounded, Receiver};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

pub fn spawn_hotkeys() -> Receiver<HotkeyAction> {
    let (tx, rx) = unbounded();
    std::thread::Builder::new()
        .name("kinora-hotkeys".into())
        .spawn(move || unsafe {
            let m = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
            if RegisterHotKey(None, 1, m, 'R' as u32).is_err() {
                log::warn!("Ctrl+Shift+R is taken by another app");
            }
            if RegisterHotKey(None, 2, m, 'P' as u32).is_err() {
                log::warn!("Ctrl+Shift+P is taken by another app");
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_HOTKEY {
                    let a = match msg.wParam.0 {
                        1 => HotkeyAction::ToggleRecording,
                        _ => HotkeyAction::TogglePause,
                    };
                    if tx.send(a).is_err() {
                        break;
                    }
                }
            }
        })
        .ok();
    rx
}
