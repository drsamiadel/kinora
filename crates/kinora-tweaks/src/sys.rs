//! Small Windows helpers: restart File Explorer, apply mouse values live, broadcast a settings
//! change, create a restore point (elevated), GPU scheduling state, known folders, shortcuts.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE};
use windows::Win32::UI::Shell::{IShellLinkW, SHGetKnownFolderPath, ShellLink, KF_FLAG_DONT_VERIFY};
use windows::Win32::UI::WindowsAndMessaging::*;

use kinora_clean::fsutil::windows_dir;
use kinora_clean::proc;
use kinora_shell_core::util::{self, wide};

use crate::reg::{Key, Root};

/// Restart File Explorer gracefully (the taskbar's "Exit Explorer" message, then a fresh
/// `explorer.exe`). Not done from an elevated Kinora (the new shell would run elevated). Call
/// from a worker thread. True when the taskbar is back.
pub fn restart_explorer() -> bool {
    if proc::elevated() {
        return false;
    }
    let tray = || unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).ok().filter(|h| !h.is_invalid()) };
    if let Some(h) = tray() {
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = PostMessageW(Some(h), WM_USER + 436, WPARAM(0), LPARAM(0));
        }
        if pid != 0 {
            if let Ok(p) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) } {
                unsafe {
                    if WaitForSingleObject(p, 8000) == WAIT_TIMEOUT {
                        let _ = TerminateProcess(p, 1);
                        let _ = WaitForSingleObject(p, 4000);
                    }
                    let _ = CloseHandle(p);
                }
            }
        }
    }
    // After a forced end Windows may restart the shell by itself.
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(200));
        if tray().is_some() {
            return true;
        }
    }
    util::open(&windows_dir().join("explorer.exe").to_string_lossy(), "", false);
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(200));
        if tray().is_some() {
            return true;
        }
    }
    false
}

/// Apply the mouse acceleration values from `HKCU\Control Panel\Mouse` now.
pub fn apply_mouse_from_registry() {
    let Some(k) = Key::open(&Root::Hkcu, "Control Panel\\Mouse") else { return };
    let n = |name: &str, d: i32| k.number(name).map(|v| v as i32).unwrap_or(d);
    let mut v = [n("MouseThreshold1", 6), n("MouseThreshold2", 10), n("MouseSpeed", 1)];
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETMOUSE, 0, Some(v.as_mut_ptr() as *mut _), SPIF_SENDCHANGE);
    }
}

/// Tell running apps that policies / settings changed (best effort, never blocks long).
pub fn broadcast_settings() {
    unsafe {
        let _ = SendMessageTimeoutW(HWND(0xffff as _), WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("Policy").as_ptr() as isize), SMTO_ABORTIFHUNG, 800, None);
    }
}

/// Outcome of [`create_restore_point`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestorePoint {
    /// Created.
    Created,
    /// Windows skipped it (one per day, or System Protection is off).
    Skipped,
    /// Failed.
    Failed,
}

/// Create a System Restore point (must run elevated). Takes up to a few minutes.
pub fn create_restore_point() -> RestorePoint {
    let ps = windows_dir().join("System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    let script = "$c={(Get-ComputerRestorePoint -ErrorAction SilentlyContinue | Measure-Object).Count}; $b=& $c; \
        try { Checkpoint-Computer -Description 'Kinora: before Windows tweaks' -RestorePointType MODIFY_SETTINGS -ErrorAction Stop -WarningAction SilentlyContinue } catch { exit 4 }; \
        if ((& $c) -gt $b) { exit 0 } else { exit 3 }";
    let r = proc::run(&ps, &format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"{script}\""), Duration::from_secs(600), None, None, 1 << 16);
    match r.code {
        Some(0) => RestorePoint::Created,
        Some(3) => RestorePoint::Skipped,
        _ => RestorePoint::Failed,
    }
}

/// Hardware-accelerated GPU scheduling: `Some(true)` on, `Some(false)` off, `None` not set
/// (the driver's default) or not supported.
pub fn gpu_scheduling() -> Option<bool> {
    let k = Key::open(&Root::Hklm, "SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers")?;
    match k.number("HwSchMode")? {
        2 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

/// A known folder (`FOLDERID_*`), empty when unavailable.
pub fn known_folder(id: &windows::core::GUID) -> PathBuf {
    unsafe {
        match SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) {
            Ok(p) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                PathBuf::from(s)
            }
            Err(_) => PathBuf::new(),
        }
    }
}

/// Target path of a `.lnk` shortcut (COM must be initialised on this thread).
pub fn shortcut_target(lnk: &Path) -> Option<PathBuf> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        let p = kinora_clean::fsutil::wpath(lnk);
        pf.Load(PCWSTR(p.as_ptr()), STGM_READ).ok()?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0x4 /* SLGP_RAWPATH */).ok()?;
        let s = util::from_wide(&buf);
        let s = expand_env(&s);
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}

/// Expand `%VAR%` references.
pub fn expand_env(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let src = wide(s);
    let mut buf = vec![0u16; 4096];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf)) };
    if n == 0 || n as usize > buf.len() {
        return s.to_string();
    }
    util::from_wide(&buf)
}

/// Open a Windows Settings page / shell folder.
pub fn open(target: &str) {
    util::open(target, "", false);
}
