//! NVIDIA Management Library, loaded dynamically from the NVIDIA driver (`System32\nvml.dll`,
//! or the older `NVSMI` folder). User-mode only — no extra driver. A [`Session`] wraps
//! `nvmlInit_v2` / `nvmlShutdown`; open one only while something reads (view open, game watch).

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::{s, HSTRING};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

type Device = *mut c_void;
type Ret = i32;

#[repr(C)]
#[derive(Default)]
struct Utilization {
    gpu: u32,
    memory: u32,
}

#[repr(C)]
#[derive(Default)]
struct Memory {
    total: u64,
    free: u64,
    used: u64,
}

struct Api {
    init: unsafe extern "C" fn() -> Ret,
    shutdown: unsafe extern "C" fn() -> Ret,
    count: unsafe extern "C" fn(*mut u32) -> Ret,
    handle: unsafe extern "C" fn(u32, *mut Device) -> Ret,
    name: unsafe extern "C" fn(Device, *mut u8, u32) -> Ret,
    temp: unsafe extern "C" fn(Device, u32, *mut u32) -> Ret,
    temp_threshold: Option<unsafe extern "C" fn(Device, u32, *mut u32) -> Ret>,
    fan: Option<unsafe extern "C" fn(Device, *mut u32) -> Ret>,
    clock: Option<unsafe extern "C" fn(Device, u32, *mut u32) -> Ret>,
    power: Option<unsafe extern "C" fn(Device, *mut u32) -> Ret>,
    power_limit: Option<unsafe extern "C" fn(Device, *mut u32) -> Ret>,
    util: Option<unsafe extern "C" fn(Device, *mut Utilization) -> Ret>,
    mem: Option<unsafe extern "C" fn(Device, *mut Memory) -> Ret>,
}

// SAFETY: plain function pointers into a DLL that is never unloaded.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn candidates() -> Vec<String> {
    let mut v = Vec::new();
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n > 0 && n < buf.len() {
        v.push(format!("{}\\nvml.dll", String::from_utf16_lossy(&buf[..n])));
    }
    for var in ["ProgramW6432", "ProgramFiles"] {
        if let Ok(pf) = std::env::var(var) {
            v.push(format!("{pf}\\NVIDIA Corporation\\NVSMI\\nvml.dll"));
        }
    }
    v
}

fn load() -> Option<Api> {
    let lib: HMODULE = candidates().into_iter().filter(|p| std::path::Path::new(p).is_file()).find_map(|p| unsafe {
        LoadLibraryExW(&HSTRING::from(p), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32).ok()
    })?;
    macro_rules! sym {
        ($name:expr) => {
            unsafe { GetProcAddress(lib, $name).map(|f| std::mem::transmute::<unsafe extern "system" fn() -> isize, _>(f)) }
        };
    }
    Some(Api {
        init: sym!(s!("nvmlInit_v2"))?,
        shutdown: sym!(s!("nvmlShutdown"))?,
        count: sym!(s!("nvmlDeviceGetCount_v2"))?,
        handle: sym!(s!("nvmlDeviceGetHandleByIndex_v2"))?,
        name: sym!(s!("nvmlDeviceGetName"))?,
        temp: sym!(s!("nvmlDeviceGetTemperature"))?,
        temp_threshold: sym!(s!("nvmlDeviceGetTemperatureThreshold")),
        fan: sym!(s!("nvmlDeviceGetFanSpeed")),
        clock: sym!(s!("nvmlDeviceGetClockInfo")),
        power: sym!(s!("nvmlDeviceGetPowerUsage")),
        power_limit: sym!(s!("nvmlDeviceGetEnforcedPowerLimit")),
        util: sym!(s!("nvmlDeviceGetUtilizationRates")),
        mem: sym!(s!("nvmlDeviceGetMemoryInfo")),
    })
}

fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(load).as_ref()
}

/// Is NVML present on this PC (an NVIDIA driver is installed)?
pub fn available() -> bool {
    api().is_some()
}

/// One reading of an NVIDIA GPU. Fields are None when the GPU / driver does not report them.
#[derive(Clone, Debug, Default)]
pub struct Reading {
    /// Marketing name ("NVIDIA GeForce RTX 2060").
    pub name: String,
    /// Core temperature, °C.
    pub temp: Option<u32>,
    /// Temperature where the GPU starts slowing itself down, °C.
    pub slowdown: Option<u32>,
    /// Fan speed, % of maximum.
    pub fan: Option<u32>,
    /// Graphics clock, MHz.
    pub clock: Option<u32>,
    /// Memory clock, MHz.
    pub mem_clock: Option<u32>,
    /// Board power draw, W.
    pub power: Option<f64>,
    /// Enforced power limit, W.
    pub power_limit: Option<f64>,
    /// GPU utilization, %.
    pub util: Option<u32>,
    /// Video memory used / total, bytes.
    pub vram_used: Option<u64>,
    /// Total video memory, bytes.
    pub vram_total: Option<u64>,
}

/// An initialised NVML (`nvmlShutdown` on drop).
pub struct Session {
    api: &'static Api,
    devices: Vec<(Device, String)>,
}

// SAFETY: NVML handles are thread-safe per the NVML docs; the session is used by one worker.
unsafe impl Send for Session {}

impl Session {
    /// Initialise NVML and list the GPUs. None without an NVIDIA driver.
    pub fn open() -> Option<Session> {
        let api = api()?;
        unsafe {
            if (api.init)() != 0 {
                return None;
            }
            let mut n = 0u32;
            let mut devices = Vec::new();
            if (api.count)(&mut n) == 0 {
                for i in 0..n.min(16) {
                    let mut d: Device = std::ptr::null_mut();
                    if (api.handle)(i, &mut d) == 0 && !d.is_null() {
                        let mut buf = [0u8; 96];
                        let name = if (api.name)(d, buf.as_mut_ptr(), buf.len() as u32) == 0 {
                            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                            String::from_utf8_lossy(&buf[..end]).trim().to_owned()
                        } else {
                            String::new()
                        };
                        devices.push((d, name));
                    }
                }
            }
            Some(Session { api, devices })
        }
    }

    /// Number of NVIDIA GPUs.
    pub fn len(&self) -> usize {
        self.devices.len()
    }

    /// No NVIDIA GPU?
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Names of the GPUs, in NVML order.
    pub fn names(&self) -> Vec<String> {
        self.devices.iter().map(|(_, n)| n.clone()).collect()
    }

    /// Core temperature of GPU `i` (cheap; used by the in-game watch).
    pub fn temp(&self, i: usize) -> Option<u32> {
        let (d, _) = *self.devices.get(i)?;
        let mut t = 0u32;
        (unsafe { (self.api.temp)(d, 0, &mut t) } == 0 && t > 0 && t < 150).then_some(t)
    }

    /// Everything we show about GPU `i`.
    pub fn read(&self, i: usize) -> Option<Reading> {
        let (d, ref name) = *self.devices.get(i)?;
        let a = self.api;
        let mut r = Reading { name: name.clone(), temp: self.temp(i), ..Default::default() };
        unsafe {
            let mut x = 0u32;
            if let Some(f) = a.temp_threshold {
                if f(d, 1 /* SLOWDOWN */, &mut x) == 0 && x > 0 && x < 150 {
                    r.slowdown = Some(x);
                }
            }
            if let Some(f) = a.fan {
                if f(d, &mut x) == 0 && x <= 100 {
                    r.fan = Some(x);
                }
            }
            if let Some(f) = a.clock {
                if f(d, 0 /* GRAPHICS */, &mut x) == 0 && x > 0 {
                    r.clock = Some(x);
                }
                if f(d, 2 /* MEM */, &mut x) == 0 && x > 0 {
                    r.mem_clock = Some(x);
                }
            }
            if let Some(f) = a.power {
                if f(d, &mut x) == 0 {
                    r.power = Some(x as f64 / 1000.0);
                }
            }
            if let Some(f) = a.power_limit {
                if f(d, &mut x) == 0 && x > 0 {
                    r.power_limit = Some(x as f64 / 1000.0);
                }
            }
            if let Some(f) = a.util {
                let mut u = Utilization::default();
                if f(d, &mut u) == 0 {
                    r.util = Some(u.gpu.min(100));
                }
            }
            if let Some(f) = a.mem {
                let mut m = Memory::default();
                if f(d, &mut m) == 0 && m.total > 0 {
                    r.vram_used = Some(m.used);
                    r.vram_total = Some(m.total);
                }
            }
        }
        Some(r)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            (self.api.shutdown)();
        }
    }
}

#[cfg(test)]
mod tests {
    /// Reads this PC's NVIDIA GPU (read-only). `cargo test -p kinora-health -- --nocapture nvml_here`
    #[test]
    fn nvml_here() {
        let Some(s) = super::Session::open() else { return };
        for i in 0..s.len() {
            let r = s.read(i).unwrap();
            eprintln!("{} temp={:?} slow={:?} fan={:?} clk={:?}/{:?} power={:?}/{:?} util={:?} vram={:?}/{:?}", r.name, r.temp, r.slowdown, r.fan, r.clock, r.mem_clock, r.power, r.power_limit, r.util, r.vram_used, r.vram_total);
            assert!(r.temp.is_some());
        }
    }
}
