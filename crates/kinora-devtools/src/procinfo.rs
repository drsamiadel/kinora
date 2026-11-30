//! Per-process details for the Ports view: command line, current folder and start time
//! (documented user-mode calls only; processes we cannot open just show less).

use std::ffi::c_void;

use windows::core::{s, w};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::*;

type NtQip = unsafe extern "system" fn(HANDLE, u32, *mut c_void, u32, *mut u32) -> i32;

fn nt_query() -> Option<NtQip> {
    unsafe {
        let m = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let f = GetProcAddress(m, s!("NtQueryInformationProcess"))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, NtQip>(f))
    }
}

struct H(HANDLE);
impl Drop for H {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> Option<H> {
    unsafe { OpenProcess(access, false, pid) }.ok().map(H)
}

/// Creation time as FILETIME ticks (the second half of a `ProcId`), 0 when unknown.
pub fn created(pid: u32) -> i64 {
    let Some(h) = open(pid, PROCESS_QUERY_LIMITED_INFORMATION) else { return 0 };
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    if unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return 0;
    }
    ((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64
}

/// FILETIME ticks → Unix seconds.
pub fn filetime_to_unix(ft: i64) -> u64 {
    (ft as u64).saturating_sub(116_444_736_000_000_000) / 10_000_000
}

/// Full command line (Windows 8.1+, `ProcessCommandLineInformation`), empty when not readable.
pub fn command_line(pid: u32) -> String {
    let (Some(f), Some(h)) = (nt_query(), open(pid, PROCESS_QUERY_LIMITED_INFORMATION)) else { return String::new() };
    let mut buf = vec![0u64; 512];
    for _ in 0..3 {
        let mut need = 0u32;
        let st = unsafe { f(h.0, 60, buf.as_mut_ptr() as *mut c_void, (buf.len() * 8) as u32, &mut need) };
        if st >= 0 {
            // UNICODE_STRING { Length: u16, MaximumLength: u16, Buffer: *const u16 } then the text.
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, buf.len() * 8) };
            let len = u16::from_le_bytes([bytes[0], bytes[1]]) as usize / 2;
            let ptr = usize::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) as *const u16;
            let base = buf.as_ptr() as usize;
            let end = base + buf.len() * 8;
            if ptr.is_null() || (ptr as usize) < base || (ptr as usize) + len * 2 > end {
                return String::new();
            }
            let w = unsafe { std::slice::from_raw_parts(ptr, len) };
            return String::from_utf16_lossy(w);
        }
        if need == 0 || need as usize > 1 << 20 {
            return String::new();
        }
        buf = vec![0u64; (need as usize).div_ceil(8) + 1];
    }
    String::new()
}

fn read_mem(h: HANDLE, addr: usize, out: &mut [u8]) -> bool {
    let mut n = 0usize;
    unsafe { ReadProcessMemory(h, addr as *const c_void, out.as_mut_ptr() as *mut c_void, out.len(), Some(&mut n)) }.is_ok() && n == out.len()
}

/// Current folder of a 64-bit process we own (read from its process parameters). None for
/// 32-bit, elevated or protected processes.
pub fn current_dir(pid: u32) -> Option<String> {
    let f = nt_query()?;
    let h = open(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
    unsafe {
        let mut wow = windows::core::BOOL(0);
        if IsWow64Process(h.0, &mut wow).is_err() || wow.as_bool() {
            return None;
        }
    }
    // PROCESS_BASIC_INFORMATION (x64): ExitStatus(4)+pad, PebBaseAddress @ 8.
    let mut pbi = [0u8; 48];
    let mut need = 0u32;
    if unsafe { f(h.0, 0, pbi.as_mut_ptr() as *mut c_void, pbi.len() as u32, &mut need) } < 0 {
        return None;
    }
    let peb = usize::from_le_bytes(pbi[8..16].try_into().ok()?);
    let mut p = [0u8; 8];
    // PEB.ProcessParameters @ 0x20
    if peb == 0 || !read_mem(h.0, peb + 0x20, &mut p) {
        return None;
    }
    let params = usize::from_le_bytes(p);
    // RTL_USER_PROCESS_PARAMETERS.CurrentDirectory.DosPath (UNICODE_STRING) @ 0x38
    let mut us = [0u8; 16];
    if params == 0 || !read_mem(h.0, params + 0x38, &mut us) {
        return None;
    }
    let len = u16::from_le_bytes([us[0], us[1]]) as usize;
    let buf = usize::from_le_bytes(us[8..16].try_into().ok()?);
    if len == 0 || len > 4096 || buf == 0 {
        return None;
    }
    let mut raw = vec![0u8; len];
    if !read_mem(h.0, buf, &mut raw) {
        return None;
    }
    let w: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    Some(String::from_utf16_lossy(&w))
}
