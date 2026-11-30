//! Windows services that start automatically and are not Microsoft's (read-only listing; the only
//! change offered is "set to Manual", run through the elevated helper and journalled).

use std::path::PathBuf;

use windows::core::PCWSTR;
use windows::Win32::System::Services::*;

use crate::fileinfo;
use crate::util::{expand_env, wide, Hive, Key};

/// One automatic, non-Microsoft service.
#[derive(Clone, Debug, Default)]
pub struct SvcInfo {
    /// Service (key) name.
    pub name: String,
    /// Display name.
    pub display: String,
    /// Image path from the command line (or the ServiceDll for shared hosts).
    pub program: String,
    /// Command line.
    pub command: String,
    /// Publisher of the program.
    pub publisher: String,
    /// Automatic (delayed start).
    pub delayed: bool,
    /// Running now.
    pub running: bool,
}

struct Scm(SC_HANDLE);
impl Drop for Scm {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn open_scm(access: u32) -> Option<Scm> {
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access).ok().map(Scm) }
}

fn open_service(scm: &Scm, name: &str, access: u32) -> Result<Scm, i32> {
    let n = wide(name);
    unsafe { OpenServiceW(scm.0, PCWSTR(n.as_ptr()), access).map(Scm).map_err(|e| e.code().0) }
}

unsafe fn pwstr(p: windows::core::PWSTR) -> String {
    if p.is_null() {
        String::new()
    } else {
        unsafe { p.to_string().unwrap_or_default() }
    }
}

/// (start type, delayed, binary path) of a service.
fn config(s: &Scm) -> Option<(u32, bool, String)> {
    unsafe {
        let mut need = 0u32;
        let _ = QueryServiceConfigW(s.0, None, 0, &mut need);
        if need == 0 {
            return None;
        }
        let mut buf = vec![0u64; need as usize / 8 + 1];
        let cfg = buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW;
        QueryServiceConfigW(s.0, Some(cfg), (buf.len() * 8) as u32, &mut need).ok()?;
        let c = &*cfg;
        let bin = pwstr(c.lpBinaryPathName);
        let mut delayed = false;
        let mut d = [0u8; 16];
        let mut n2 = 0u32;
        if QueryServiceConfig2W(s.0, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, Some(&mut d), &mut n2).is_ok() {
            delayed = u32::from_le_bytes([d[0], d[1], d[2], d[3]]) != 0;
        }
        Some((c.dwStartType.0, delayed, bin))
    }
}

/// Automatic services whose program is not published by Microsoft.
pub fn list() -> Vec<SvcInfo> {
    let mut out = Vec::new();
    let Some(scm) = open_scm(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE) else { return out };
    let mut need = 0u32;
    let mut count = 0u32;
    let mut resume = 0u32;
    let mut buf: Vec<u8> = Vec::new();
    unsafe {
        let _ = EnumServicesStatusExW(scm.0, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, None, &mut need, &mut count, Some(&mut resume), PCWSTR::null());
        if need == 0 {
            return out;
        }
        buf.resize(need as usize + 4096, 0);
        resume = 0;
        if EnumServicesStatusExW(scm.0, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, Some(&mut buf), &mut need, &mut count, Some(&mut resume), PCWSTR::null()).is_err() {
            return out;
        }
        let items = std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
        for it in items {
            let name = pwstr(it.lpServiceName);
            let display = pwstr(it.lpDisplayName);
            let Ok(s) = open_service(&scm, &name, SERVICE_QUERY_CONFIG) else { continue };
            let Some((start, delayed, command)) = config(&s) else { continue };
            if start != SERVICE_AUTO_START.0 {
                continue;
            }
            let program = service_program(&name, &command);
            let (publisher, _) = fileinfo::describe(&program);
            // Shared hosts without a ServiceDll, files that are gone and unlabelled files inside
            // the Windows folder (catalog-signed) count as Windows'.
            if publisher.is_empty() && (!program.is_file() || fileinfo::in_windows_dir(&program)) {
                continue;
            }
            if fileinfo::is_microsoft(&publisher) {
                continue;
            }
            out.push(SvcInfo {
                name,
                display,
                program: program.to_string_lossy().to_string(),
                command,
                publisher,
                delayed,
                running: it.ServiceStatusProcess.dwCurrentState == SERVICE_RUNNING,
            });
        }
    }
    out.sort_by_key(|s| s.display.to_lowercase());
    out
}

/// The file that describes a service: its exe, or the ServiceDll of a `svchost` service.
fn service_program(name: &str, command: &str) -> PathBuf {
    let p = fileinfo::program_of(command);
    let file = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if file == "svchost.exe" {
        let base = format!("SYSTEM\\CurrentControlSet\\Services\\{name}");
        for k in [format!("{base}\\Parameters"), base] {
            if let Some(dll) = Key::open(Hive::Hklm.hkey(), &k, false).and_then(|k| k.string("ServiceDll")) {
                return PathBuf::from(expand_env(&dll));
            }
        }
    }
    p
}

/// Current (start type, delayed) of a service.
pub fn start_type(name: &str) -> Result<(u32, bool), i32> {
    let scm = open_scm(SC_MANAGER_CONNECT).ok_or(-1)?;
    let s = open_service(&scm, name, SERVICE_QUERY_CONFIG)?;
    config(&s).map(|(t, d, _)| (t, d)).ok_or(-1)
}

/// Change a service's start type (`SERVICE_AUTO_START` = 2, `SERVICE_DEMAND_START` = 3) and the
/// delayed flag. Needs administrator rights.
pub fn set_start_type(name: &str, start: u32, delayed: bool) -> Result<(), i32> {
    let scm = open_scm(SC_MANAGER_CONNECT).ok_or(-1)?;
    let s = open_service(&scm, name, SERVICE_CHANGE_CONFIG | SERVICE_QUERY_CONFIG)?;
    unsafe {
        ChangeServiceConfigW(
            s.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            SERVICE_START_TYPE(start),
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
        .map_err(|e| e.code().0)?;
        if start == SERVICE_AUTO_START.0 {
            let info = SERVICE_DELAYED_AUTO_START_INFO { fDelayedAutostart: delayed.into() };
            let _ = ChangeServiceConfig2W(s.0, SERVICE_CONFIG_DELAYED_AUTO_START_INFO, Some(&info as *const _ as *const _));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn listing_skips_microsoft() {
        for s in super::list() {
            assert!(!crate::fileinfo::is_microsoft(&s.publisher), "{} {}", s.name, s.publisher);
        }
    }
}
