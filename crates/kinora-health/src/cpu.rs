//! Processor: name, cores / threads, base clock (registry + `GetLogicalProcessorInformationEx`),
//! live load and clock (PDH "Processor Information"), and temperature **only from driverless
//! sources**: the ACPI thermal zone (PDH "Thermal Zone Information", or WMI
//! `MSAcpi_ThermalZoneTemperature`, often admin-only). Most desktop boards expose nothing there;
//! the UI then says so honestly — Kinora never installs a sensor driver (anti-cheat).

use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX};

use kinora_shell_core::util::{reg_dword, reg_string};

use crate::wmi::{RowExt, Wmi};

/// Static processor facts.
#[derive(Clone, Debug, Default)]
pub struct CpuInfo {
    /// Marketing name.
    pub name: String,
    /// Physical cores.
    pub cores: u32,
    /// Logical processors (threads).
    pub threads: u32,
    /// Base clock, MHz (registry `~MHz`).
    pub base_mhz: u32,
}

/// Read the static facts (cheap).
pub fn info() -> CpuInfo {
    const KEY: &str = "HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0";
    let name = reg_string(HKEY_LOCAL_MACHINE, KEY, "ProcessorNameString").unwrap_or_default();
    let base_mhz = reg_dword(HKEY_LOCAL_MACHINE, KEY, "~MHz").unwrap_or(0);
    let (cores, threads) = core_counts();
    CpuInfo { name: name.split_whitespace().collect::<Vec<_>>().join(" "), cores, threads, base_mhz }
}

fn core_counts() -> (u32, u32) {
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
        if len == 0 {
            return (0, std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(0));
        }
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        if GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buf.as_mut_ptr() as *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX), &mut len).is_err() {
            return (0, 0);
        }
        let bytes = std::slice::from_raw_parts(buf.as_ptr() as *const u8, len as usize);
        let (mut cores, mut threads, mut off) = (0u32, 0u32, 0usize);
        while off + 8 <= bytes.len() {
            let rel = &*(bytes.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
            let size = rel.Size as usize;
            if size == 0 {
                break;
            }
            if rel.Relationship == RelationProcessorCore {
                cores += 1;
                let p = &rel.Anonymous.Processor;
                for g in 0..p.GroupCount as usize {
                    threads += (*p.GroupMask.as_ptr().add(g)).Mask.count_ones();
                }
            }
            off += size;
        }
        (cores, threads)
    }
}

/// Live processor state.
#[derive(Clone, Debug, Default)]
pub struct CpuLive {
    /// Load, % (Task Manager's "% Processor Utility", capped at 100).
    pub util: Option<f64>,
    /// Current effective clock, MHz.
    pub mhz: Option<f64>,
    /// ACPI thermal zone temperature, °C (None = not exposed).
    pub temp: Option<f64>,
}

/// Convert an ACPI zone reading to °C, rejecting values that cannot be a real reading.
/// `tenths` = WMI unit (tenths of a kelvin); otherwise kelvins (PDH).
pub fn zone_celsius(raw: f64, tenths: bool) -> Option<f64> {
    let k = if tenths { raw / 10.0 } else { raw };
    let c = k - 273.15;
    (c > 5.0 && c < 125.0).then_some((c * 10.0).round() / 10.0)
}

/// Highest valid ACPI thermal zone temperature through WMI (`root\WMI`, often admin-only).
pub fn acpi_zone_wmi() -> Option<f64> {
    let w = Wmi::connect("root\\WMI")?;
    let rows = w.query("SELECT CurrentTemperature FROM MSAcpi_ThermalZoneTemperature", &["CurrentTemperature"]).ok()?;
    rows.iter().filter_map(|r| r.u64("CurrentTemperature")).filter_map(|t| zone_celsius(t as f64, true)).reduce(f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones() {
        assert!((zone_celsius(3232.0, true).unwrap() - 50.0).abs() < 0.2);
        assert!((zone_celsius(323.15, false).unwrap() - 50.0).abs() < 0.2);
        assert_eq!(zone_celsius(0.0, false), None);
        assert_eq!(zone_celsius(2732.0, true), None);
    }

    #[test]
    fn info_reads() {
        let i = info();
        assert!(i.threads >= 1);
        assert!(i.cores >= 1 && i.cores <= i.threads);
    }
}
