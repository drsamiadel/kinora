//! Live per-app process figures for "What's slowing my PC".
//!
//! One `NtQuerySystemInformation(SystemProcessInformation)` call per sample gives every
//! process's CPU time, private working set, I/O byte counters and thread states (no handle per
//! process). Image paths are looked up once per process (`QueryFullProcessImageNameW`, limited
//! query rights). GPU use comes from the PDH `GPU Engine(*)\Utilization Percentage` counter while
//! it stays cheap (switched off for the session when one read takes too long).
//!
//! Network use per app is not shown: it needs ETW or per-connection statistics with admin
//! rights, which is not cheap enough for a 1.5 s refresh.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Performance::*;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{GetActiveProcessorCount, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION};

use crate::fileinfo;
use crate::protected::{lock_for, Lock};
use crate::util::wide;

// ---- raw query --------------------------------------------------------------------------------------

#[repr(C)]
struct ProcInfo {
    next: u32,
    threads: u32,
    ws_private: i64,
    hard_faults: u32,
    threads_hw: u32,
    cycle_time: u64,
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    name_len: u16,
    name_max: u16,
    name_buf: *const u16,
    base_priority: i32,
    pid: usize,
    ppid: usize,
    handles: u32,
    session: u32,
    key: usize,
    peak_vsize: usize,
    vsize: usize,
    page_faults: u32,
    peak_ws: usize,
    ws: usize,
    quota_peak_paged: usize,
    quota_paged: usize,
    quota_peak_nonpaged: usize,
    quota_nonpaged: usize,
    pagefile: usize,
    peak_pagefile: usize,
    private_pages: usize,
    read_ops: i64,
    write_ops: i64,
    other_ops: i64,
    read_bytes: i64,
    write_bytes: i64,
    other_bytes: i64,
}

#[repr(C)]
struct ThreadInfo {
    kernel: i64,
    user: i64,
    create: i64,
    wait_time: u32,
    start: usize,
    pid: usize,
    tid: usize,
    priority: i32,
    base_priority: i32,
    switches: u32,
    state: u32,
    wait_reason: u32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<ProcInfo>() == 256 && std::mem::size_of::<ThreadInfo>() == 80);

type NtQsi = unsafe extern "system" fn(u32, *mut core::ffi::c_void, u32, *mut u32) -> i32;
/// `NtSuspendProcess` / `NtResumeProcess`.
pub type NtProc = unsafe extern "system" fn(windows::Win32::Foundation::HANDLE) -> i32;

/// Address of an `ntdll` export.
pub fn ntdll(name: &str) -> Option<unsafe extern "system" fn() -> isize> {
    let m = wide("ntdll.dll");
    let n = format!("{name}\0");
    unsafe {
        let h = GetModuleHandleW(PCWSTR(m.as_ptr())).ok()?;
        GetProcAddress(h, PCSTR(n.as_ptr()))
    }
}

/// One process, as reported by the kernel.
#[derive(Clone, Debug, Default)]
pub struct RawProc {
    /// Process id.
    pub pid: u32,
    /// Parent process id.
    pub ppid: u32,
    /// Image file name (`chrome.exe`; `System`, `Registry`, …).
    pub name: String,
    /// Creation time (FILETIME), with the pid the process identity.
    pub create: i64,
    /// User + kernel CPU time, 100 ns.
    pub cpu: u64,
    /// Private working set, bytes (what Task Manager shows as memory).
    pub ram: u64,
    /// Bytes read (all I/O).
    pub read: u64,
    /// Bytes written (all I/O).
    pub write: u64,
    /// Every thread is suspended.
    pub suspended: bool,
}

/// Every process now (empty on failure).
pub fn query() -> Vec<RawProc> {
    let Some(f) = ntdll("NtQuerySystemInformation") else { return Vec::new() };
    let f: NtQsi = unsafe { std::mem::transmute(f) };
    let mut buf: Vec<u64> = vec![0; 512 * 1024 / 8];
    let mut status;
    loop {
        let mut need = 0u32;
        status = unsafe { f(5, buf.as_mut_ptr() as *mut _, (buf.len() * 8) as u32, &mut need) };
        if status as u32 == 0xC000_0004 && buf.len() < (64 << 20) / 8 {
            buf = vec![0; (need as usize).max(buf.len() * 8 * 2) / 8 + 4096];
            continue;
        }
        break;
    }
    if status != 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(400);
    let base = buf.as_ptr() as *const u8;
    let total = buf.len() * 8;
    let mut off = 0usize;
    loop {
        if off + std::mem::size_of::<ProcInfo>() > total {
            break;
        }
        let p = unsafe { &*(base.add(off) as *const ProcInfo) };
        let name = if p.name_buf.is_null() || p.name_len == 0 {
            if p.pid == 0 {
                "System Idle Process".to_string()
            } else {
                String::new()
            }
        } else {
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p.name_buf, p.name_len as usize / 2) })
        };
        let threads = unsafe { std::slice::from_raw_parts(base.add(off + std::mem::size_of::<ProcInfo>()) as *const ThreadInfo, p.threads as usize) };
        // State 5 = Waiting, wait reason 5 = Suspended.
        let suspended = p.threads > 0 && threads.iter().all(|t| t.state == 5 && t.wait_reason == 5);
        out.push(RawProc {
            pid: p.pid as u32,
            ppid: p.ppid as u32,
            name,
            create: p.create_time,
            cpu: (p.user_time + p.kernel_time).max(0) as u64,
            ram: p.ws_private.max(0) as u64,
            read: p.read_bytes.max(0) as u64,
            write: p.write_bytes.max(0) as u64,
            suspended,
        });
        if p.next == 0 {
            break;
        }
        off += p.next as usize;
    }
    out
}

/// Full image path of a process ("" when it cannot be opened).
pub fn image_path(pid: u32) -> String {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = vec![0u16; 1024];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut n).is_ok();
        let _ = CloseHandle(h);
        if ok {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        }
    }
}

/// Number of logical processors.
pub fn cpu_count() -> u32 {
    unsafe { GetActiveProcessorCount(0xFFFF) }.max(1)
}

/// (used, total) physical memory in bytes.
pub fn memory() -> (u64, u64) {
    let mut m = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut m) }.is_err() {
        return (0, 0);
    }
    (m.ullTotalPhys.saturating_sub(m.ullAvailPhys), m.ullTotalPhys)
}

// ---- GPU (PDH) -------------------------------------------------------------------------------------

struct Gpu {
    query: PDH_HQUERY,
    counter: PDH_HCOUNTER,
    buf: Vec<u8>,
}

impl Gpu {
    fn open() -> Option<Gpu> {
        unsafe {
            let mut q = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut q) != 0 {
                return None;
            }
            let path = wide("\\GPU Engine(*)\\Utilization Percentage");
            let mut c = PDH_HCOUNTER::default();
            if PdhAddEnglishCounterW(q, PCWSTR(path.as_ptr()), 0, &mut c) != 0 {
                PdhCloseQuery(q);
                return None;
            }
            PdhCollectQueryData(q);
            Some(Gpu { query: q, counter: c, buf: Vec::new() })
        }
    }

    /// pid → busiest engine's utilisation (%).
    fn read(&mut self) -> HashMap<u32, f32> {
        let mut out = HashMap::new();
        unsafe {
            if PdhCollectQueryData(self.query) != 0 {
                return out;
            }
            let mut size = 0u32;
            let mut count = 0u32;
            let r = PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return out;
            }
            self.buf.resize(size as usize + 16, 0);
            let items = self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(self.counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return out;
            }
            for it in std::slice::from_raw_parts(items, count as usize) {
                if it.FmtValue.CStatus != 0 {
                    continue;
                }
                let v = it.FmtValue.Anonymous.doubleValue as f32;
                if v <= 0.0 {
                    continue;
                }
                let name = it.szName.to_string().unwrap_or_default();
                if let Some(pid) = gpu_instance_pid(&name) {
                    let e = out.entry(pid).or_insert(0.0f32);
                    *e = e.max(v);
                }
            }
        }
        out
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

/// `pid_1234_luid_0x…_phys_0_eng_0_engtype_3D` → 1234.
pub fn gpu_instance_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("pid_")?;
    rest[..rest.find('_').unwrap_or(rest.len())].parse().ok()
}

// ---- sampler ---------------------------------------------------------------------------------------

/// One app (processes with the same image) in the table.
#[derive(Clone, Debug, Default)]
pub struct AppRow {
    /// Grouping key (lower-case path, or name).
    pub key: String,
    /// Display name (file description, else the exe name).
    pub name: String,
    /// Exe file name.
    pub exe: String,
    /// Full path ("" when not readable).
    pub path: String,
    /// (pid, creation time) of every process.
    pub procs: Vec<(u32, i64)>,
    /// CPU % of the whole machine.
    pub cpu: f32,
    /// Private working set, bytes.
    pub ram: u64,
    /// Read bytes / s.
    pub read: f64,
    /// Write bytes / s.
    pub write: f64,
    /// GPU % (busiest engine).
    pub gpu: f32,
    /// Locked (never acted on) and why.
    pub lock: Option<Lock>,
    /// Every process is suspended.
    pub suspended: bool,
}

/// One refresh of the table.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Apps, unsorted.
    pub apps: Vec<AppRow>,
    /// Whole-machine CPU % (sum of processes, idle excluded).
    pub cpu_total: f32,
    /// Physical memory in use.
    pub ram_used: u64,
    /// Physical memory.
    pub ram_total: u64,
    /// GPU figures are available.
    pub gpu: bool,
    /// Rates are known (second sample onwards).
    pub ready: bool,
}

/// Keeps the previous counters to turn totals into rates. Lives on one worker thread.
pub struct Sampler {
    prev: HashMap<(u32, i64), (u64, u64, u64)>,
    prev_at: Option<Instant>,
    paths: HashMap<(u32, i64), String>,
    names: HashMap<String, String>,
    gpu: Option<Gpu>,
    gpu_slow: u32,
    ncpu: u32,
}

impl Sampler {
    /// New sampler; `gpu` asks for per-app GPU figures.
    pub fn new(gpu: bool) -> Sampler {
        Sampler { prev: HashMap::new(), prev_at: None, paths: HashMap::new(), names: HashMap::new(), gpu: if gpu { Gpu::open() } else { None }, gpu_slow: 0, ncpu: cpu_count() }
    }

    fn display_name(&mut self, path: &str, exe: &str) -> String {
        if path.is_empty() {
            return exe.trim_end_matches(".exe").to_string();
        }
        if let Some(n) = self.names.get(path) {
            return n.clone();
        }
        let vi = fileinfo::version_info(std::path::Path::new(path));
        let n = if !vi.description.is_empty() && vi.description.len() < 60 {
            vi.description
        } else if !vi.product.is_empty() && vi.product.len() < 60 {
            vi.product
        } else {
            exe.trim_end_matches(".exe").trim_end_matches(".EXE").to_string()
        };
        self.names.insert(path.to_string(), n.clone());
        n
    }

    /// Take a sample.
    pub fn sample(&mut self) -> Snapshot {
        let now = Instant::now();
        let raw = query();
        let dt = self.prev_at.map(|t| now.duration_since(t).as_secs_f64()).unwrap_or(0.0);
        let ready = dt > 0.05;
        let gpu = match self.gpu.as_mut() {
            Some(g) => {
                let t0 = Instant::now();
                let m = g.read();
                if t0.elapsed() > Duration::from_millis(60) {
                    self.gpu_slow += 1;
                    if self.gpu_slow >= 3 {
                        self.gpu = None; // not cheap on this machine
                    }
                } else {
                    self.gpu_slow = 0;
                }
                m
            }
            None => HashMap::new(),
        };
        let mut groups: HashMap<String, AppRow> = HashMap::new();
        let mut next_prev = HashMap::with_capacity(raw.len());
        let mut cpu_total = 0.0f32;
        let denom = dt * 1e7 * self.ncpu as f64;
        for p in &raw {
            let id = (p.pid, p.create);
            next_prev.insert(id, (p.cpu, p.read, p.write));
            if p.pid == 0 {
                continue; // idle
            }
            let (cpu, rd, wr) = match (ready, self.prev.get(&id)) {
                (true, Some(&(c, r, w))) => (
                    (p.cpu.saturating_sub(c) as f64 / denom * 100.0) as f32,
                    p.read.saturating_sub(r) as f64 / dt,
                    p.write.saturating_sub(w) as f64 / dt,
                ),
                _ => (0.0, 0.0, 0.0),
            };
            cpu_total += cpu;
            let path = self.paths.entry(id).or_insert_with(|| if p.pid == 4 { String::new() } else { image_path(p.pid) }).clone();
            let key = if path.is_empty() { p.name.to_lowercase() } else { path.to_lowercase() };
            let exe = if p.name.is_empty() { format!("pid {}", p.pid) } else { p.name.clone() };
            let name = self.display_name(&path, &exe);
            let row = groups.entry(key.clone()).or_insert_with(|| AppRow { key, name, exe: exe.clone(), path: path.clone(), suspended: true, ..Default::default() });
            row.procs.push(id);
            row.cpu += cpu;
            row.ram += p.ram;
            row.read += rd;
            row.write += wr;
            row.gpu += gpu.get(&p.pid).copied().unwrap_or(0.0);
            row.suspended &= p.suspended;
            if row.lock.is_none() {
                row.lock = lock_for(&exe, p.pid);
            }
        }
        self.paths.retain(|k, _| next_prev.contains_key(k));
        self.prev = next_prev;
        self.prev_at = Some(now);
        let (ram_used, ram_total) = memory();
        let apps = groups
            .into_values()
            .map(|mut r| {
                r.cpu = r.cpu.clamp(0.0, 100.0);
                r.gpu = r.gpu.clamp(0.0, 100.0);
                r
            })
            .collect();
        Snapshot { apps, cpu_total: cpu_total.clamp(0.0, 100.0), ram_used, ram_total, gpu: self.gpu.is_some(), ready }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sees_itself() {
        let me = std::process::id();
        let v = query();
        assert!(v.len() > 10);
        let p = v.iter().find(|p| p.pid == me).expect("own process");
        assert!(!p.suspended);
        assert!(p.ram > 0);
        assert!(v.iter().any(|p| p.pid == 4));
    }

    #[test]
    fn rates_after_two_samples() {
        let mut s = Sampler::new(false);
        let a = s.sample();
        assert!(!a.ready);
        std::thread::sleep(Duration::from_millis(200));
        let b = s.sample();
        assert!(b.ready);
        assert!(b.ram_total > 0);
        assert!(b.apps.iter().any(|r| r.lock == Some(Lock::Critical)));
    }

    #[test]
    fn gpu_names() {
        assert_eq!(gpu_instance_pid("pid_1234_luid_0x00000000_0x0000C5A2_phys_0_eng_0_engtype_3D"), Some(1234));
        assert_eq!(gpu_instance_pid("_Total"), None);
    }
}
