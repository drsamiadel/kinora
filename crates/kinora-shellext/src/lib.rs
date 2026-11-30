//! # kinora-shellext
//!
//! In-process COM server (`kinora_shellext.dll`) that puts a "Kinora" item with the Kinora
//! actions on the **first level** of the Windows 11 File Explorer context menu. Windows only
//! loads such `IExplorerCommand` handlers from a package, so the DLL is declared in a signed
//! sparse package (`packaging/AppxManifest.xml`) whose external location is the folder of
//! `kinora.exe`; `kinora-explorer` builds, signs and registers that package when the user turns
//! the option on.
//!
//! * The DLL lives **next to `kinora.exe`**; build both with
//!   `cargo build --release -p kinora -p kinora-shellext` (both land in `target\release\`).
//! * The actions, their labels and where each shows are the classic menu's
//!   (`kinora_explorer::actions` is compiled in; [`selection`] is shared with `kinora-explorer`).
//! * Settings come from `%APPDATA%\Kinora\shell.json` ([`config`]): `explorer.menu` and
//!   `explorer.modern` must both be on, `explorer.action.<id>` turns actions off,
//!   `general.language` picks English / Arabic / Turkish labels ([`labels`]).
//! * A click starts `kinora.exe --explorer <action> --complete <paths…>` (or `--list <file>`
//!   for long selections) — handled by `kinora_explorer::cli`.
//!
//! Safety inside Explorer: every exported function and COM method catches panics, `GetState`
//! touches no files (settings are cached; one time-stamp check at most every 1.5 s), and the
//! objects are apartment-threaded (`ThreadingModel="STA"`).
#![cfg(windows)]
#![allow(non_snake_case)]

#[allow(dead_code, missing_docs)]
#[path = "../../kinora-explorer/src/actions.rs"]
mod actions;
mod command;
pub mod config;
pub mod ids;
pub mod labels;
pub mod launch;
pub mod selection;

use std::ffi::c_void;
use std::panic::catch_unwind;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{E_UNEXPECTED, HMODULE, S_FALSE, S_OK};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT};

/// Full path of this DLL.
fn dll_path() -> Option<PathBuf> {
    static ANCHOR: u8 = 0;
    let mut h = HMODULE::default();
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(&ANCHOR as *const u8 as *const u16),
            &mut h,
        )
        .ok()?;
    }
    let mut buf = vec![0u16; 1024];
    loop {
        let n = unsafe { GetModuleFileNameW(Some(h), &mut buf) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            let s = String::from_utf16_lossy(&buf[..n]);
            return Some(PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)));
        }
        if buf.len() >= 32 * 1024 {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

/// `kinora.exe` next to this DLL (`None` when it is missing).
pub fn exe_path() -> Option<PathBuf> {
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE.get_or_init(|| dll_path().and_then(|d| d.parent().map(|p| p.join(ids::EXE_NAME))).filter(|p| p.is_file())).clone()
}

/// COM entry point: the class factory for one of our CLSIDs.
///
/// # Safety
/// Called by COM with valid pointers (null pointers are refused).
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    catch_unwind(|| unsafe { command::get_class_object(rclsid, riid, ppv) }).unwrap_or(E_UNEXPECTED)
}

/// COM entry point: may the DLL be unloaded (no live objects, no server locks)?
#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if command::OBJECTS.load(Ordering::SeqCst) <= 0 && command::LOCKS.load(Ordering::SeqCst) <= 0 {
        S_OK
    } else {
        S_FALSE
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ids_format() {
        assert_eq!(crate::ids::clsid_string(crate::ids::CLSID_ITEMS), "{DD196766-B380-4272-9AF7-19D156CC7DDD}");
        assert_ne!(crate::ids::CLSID_ITEMS, crate::ids::CLSID_BACKGROUND);
    }

    #[test]
    fn unload_when_idle() {
        // (other tests may hold objects concurrently; only check the call is sane)
        let hr = super::DllCanUnloadNow();
        assert!(hr == super::S_OK || hr == super::S_FALSE);
    }
}
