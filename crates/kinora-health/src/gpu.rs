//! Graphics adapters: DXGI for the list (name, vendor, video memory, LUID), NVML for NVIDIA
//! sensors, PDH "GPU Engine" / "GPU Adapter Memory" counters for every vendor's load and
//! video memory use. AMD / Intel expose no temperature to user mode without their own SDKs.

use serde::{Deserialize, Serialize};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};

/// GPU maker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Vendor {
    /// NVIDIA (0x10DE).
    Nvidia,
    /// AMD (0x1002).
    Amd,
    /// Intel (0x8086).
    Intel,
    /// Anything else.
    Other,
}

impl Vendor {
    fn from_id(id: u32) -> Vendor {
        match id {
            0x10DE => Vendor::Nvidia,
            0x1002 | 0x1022 => Vendor::Amd,
            0x8086 => Vendor::Intel,
            _ => Vendor::Other,
        }
    }
}

/// A hardware adapter from DXGI.
#[derive(Clone, Debug)]
pub struct Adapter {
    /// Adapter name.
    pub name: String,
    /// Maker.
    pub vendor: Vendor,
    /// Dedicated video memory, bytes.
    pub vram: u64,
    /// Shared system memory it may use, bytes.
    pub shared: u64,
    /// `luid_0x........_0x........` (lower case) as used in PDH instance names.
    pub luid: String,
}

/// List hardware adapters (software renderers skipped, duplicates by LUID removed).
pub fn adapters() -> Vec<Adapter> {
    let mut out: Vec<Adapter> = Vec::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        let mut i = 0;
        while let Ok(a) = f.EnumAdapters1(i) {
            i += 1;
            let Ok(d) = a.GetDesc1() else { continue };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || d.VendorId == 0x1414 {
                continue;
            }
            let end = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
            let luid = format!("luid_0x{:08x}_0x{:08x}", d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart);
            if out.iter().any(|x| x.luid == luid) {
                continue;
            }
            out.push(Adapter {
                name: String::from_utf16_lossy(&d.Description[..end]).trim().to_owned(),
                vendor: Vendor::from_id(d.VendorId),
                vram: d.DedicatedVideoMemory as u64,
                shared: d.SharedSystemMemory as u64,
                luid,
            });
        }
    }
    out
}

/// Live state of one GPU.
#[derive(Clone, Debug, Default)]
pub struct GpuLive {
    /// Name.
    pub name: String,
    /// Maker (None = unknown).
    pub vendor: Option<Vendor>,
    /// Integrated GPU (no dedicated memory to speak of).
    pub integrated: bool,
    /// Load, %.
    pub util: Option<f64>,
    /// Video memory in use, bytes.
    pub vram_used: Option<u64>,
    /// Video memory size, bytes.
    pub vram_total: u64,
    /// Temperature, °C (NVIDIA only).
    pub temp: Option<u32>,
    /// Slow-down temperature, °C.
    pub slowdown: Option<u32>,
    /// Fan, %.
    pub fan: Option<u32>,
    /// Core clock, MHz.
    pub clock: Option<u32>,
    /// Memory clock, MHz.
    pub mem_clock: Option<u32>,
    /// Power draw, W.
    pub power: Option<f64>,
    /// Power limit, W.
    pub power_limit: Option<f64>,
    /// Sensors came from NVML.
    pub nvml: bool,
}

/// Per-adapter load from "GPU Engine(*)\Utilization Percentage" instances: Task Manager's
/// definition, i.e. the busiest engine (summed over processes). Keys are lower-case LUIDs.
pub fn engine_load(items: &[(String, f64)]) -> std::collections::HashMap<String, f64> {
    use std::collections::HashMap;
    let mut per_engine: HashMap<(String, String), f64> = HashMap::new();
    for (name, v) in items {
        let n = name.to_ascii_lowercase();
        let Some(l) = n.find("luid_") else { continue };
        let luid: String = n[l..].chars().take(26).collect(); // luid_0x........_0x........
        let eng = n.find("_eng_").map(|e| n[e..].split("_engtype").next().unwrap_or("").to_owned()).unwrap_or_default();
        let phys = n.find("_phys_").map(|p| n[p..p + 8.min(n.len() - p)].to_owned()).unwrap_or_default();
        *per_engine.entry((luid, format!("{phys}{eng}"))).or_default() += *v;
    }
    let mut out: HashMap<String, f64> = HashMap::new();
    for ((luid, _), v) in per_engine {
        let e = out.entry(luid).or_default();
        *e = e.max(v.clamp(0.0, 100.0));
    }
    out
}

/// Per-adapter sum of "GPU Adapter Memory(*)\Dedicated Usage" (bytes), keyed by LUID.
pub fn adapter_memory(items: &[(String, f64)]) -> std::collections::HashMap<String, u64> {
    let mut out = std::collections::HashMap::new();
    for (name, v) in items {
        let n = name.to_ascii_lowercase();
        if let Some(l) = n.find("luid_") {
            *out.entry(n[l..].chars().take(26).collect::<String>()).or_insert(0u64) += v.max(0.0) as u64;
        }
    }
    out
}

/// Match NVML devices to DXGI adapters: by name first, then in order among NVIDIA adapters.
/// Returns for each adapter the NVML index (None for non-NVIDIA / unmatched).
pub fn match_nvml(adapters: &[Adapter], nvml_names: &[String]) -> Vec<Option<usize>> {
    let mut used = vec![false; nvml_names.len()];
    let mut out = vec![None; adapters.len()];
    for (i, a) in adapters.iter().enumerate() {
        if a.vendor != Vendor::Nvidia {
            continue;
        }
        if let Some(j) = nvml_names.iter().enumerate().position(|(j, n)| !used[j] && n.eq_ignore_ascii_case(&a.name)) {
            used[j] = true;
            out[i] = Some(j);
        }
    }
    for (i, a) in adapters.iter().enumerate() {
        if a.vendor == Vendor::Nvidia && out[i].is_none() {
            if let Some(j) = used.iter().position(|u| !u) {
                used[j] = true;
                out[i] = Some(j);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_load_takes_busiest_engine() {
        let items = vec![
            ("pid_10_luid_0x00000000_0x0000C5E2_phys_0_eng_0_engtype_3D".to_string(), 30.0),
            ("pid_11_luid_0x00000000_0x0000C5E2_phys_0_eng_0_engtype_3D".to_string(), 25.0),
            ("pid_11_luid_0x00000000_0x0000C5E2_phys_0_eng_3_engtype_VideoDecode".to_string(), 40.0),
            ("pid_12_luid_0x00000000_0x0000D111_phys_0_eng_0_engtype_3D".to_string(), 5.0),
        ];
        let m = engine_load(&items);
        assert_eq!(m.get("luid_0x00000000_0x0000c5e2").copied(), Some(55.0));
        assert_eq!(m.get("luid_0x00000000_0x0000d111").copied(), Some(5.0));
        let mem = adapter_memory(&[("luid_0x00000000_0x0000C5E2_phys_0".into(), 1024.0), ("luid_0x00000000_0x0000C5E2_phys_1".into(), 1024.0)]);
        assert_eq!(mem.get("luid_0x00000000_0x0000c5e2").copied(), Some(2048));
    }

    #[test]
    fn nvml_matching() {
        let a = |n: &str, v| Adapter { name: n.into(), vendor: v, vram: 0, shared: 0, luid: String::new() };
        let ads = vec![a("Intel(R) UHD Graphics 630", Vendor::Intel), a("NVIDIA GeForce RTX 2060", Vendor::Nvidia)];
        assert_eq!(match_nvml(&ads, &["NVIDIA GeForce RTX 2060".into()]), vec![None, Some(0)]);
        assert_eq!(match_nvml(&ads, &["Something else".into()]), vec![None, Some(0)]);
        assert_eq!(match_nvml(&ads, &[]), vec![None, None]);
    }
}
