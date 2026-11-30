//! Memory: installed modules (WMI `Win32_PhysicalMemory`) and usage now (`GlobalMemoryStatusEx`).

use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

use crate::wmi::{RowExt, Wmi};

/// One installed memory module.
#[derive(Clone, Debug, Default)]
pub struct Module {
    /// Slot ("DIMM 0", "ChannelA-DIMM0").
    pub slot: String,
    /// Size, bytes.
    pub size: u64,
    /// Speed it runs at now, MT/s.
    pub speed: u32,
    /// Speed it reports as its maximum, MT/s.
    pub rated: u32,
    /// "DDR4", "DDR5", …
    pub kind: String,
    /// Maker.
    pub maker: String,
    /// Part number.
    pub part: String,
}

impl Module {
    /// Rated speed the part number advertises (e.g. "…3200C16" → 3200) when the module runs
    /// slower: XMP / EXPO is probably off in the BIOS.
    pub fn faster_rating(&self) -> Option<u32> {
        let best = part_speed(&self.part).max(self.rated);
        (self.speed > 0 && best > self.speed + 100).then_some(best)
    }
}

const SPEEDS: &[u32] = &[
    2133, 2400, 2666, 2667, 2800, 2933, 3000, 3200, 3333, 3466, 3600, 3733, 3800, 4000, 4133, 4266, 4400, 4600, 4800, 5200, 5600, 6000, 6200, 6400, 6600,
    6800, 7000, 7200, 7600, 8000, 8400,
];

/// Highest known memory speed written in a part number ("CMG16GX4M2E3200C16" → 3200).
pub fn part_speed(part: &str) -> u32 {
    let b = part.as_bytes();
    let mut best = 0;
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_digit() {
            let s = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            // only exact 4-digit runs, so "16G" / "C16" / serial noise do not count
            if i - s == 4 {
                if let Ok(n) = part[s..i].parse::<u32>() {
                    if SPEEDS.contains(&n) {
                        best = best.max(n);
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    best
}

fn kind_name(smbios: u64) -> &'static str {
    match smbios {
        20 => "DDR",
        21 => "DDR2",
        24 => "DDR3",
        26 => "DDR4",
        27 => "LPDDR",
        28 => "LPDDR2",
        29 => "LPDDR3",
        30 => "LPDDR4",
        34 => "DDR5",
        35 => "LPDDR5",
        _ => "",
    }
}

/// Installed modules (WMI; call on a COM worker).
pub fn modules() -> Vec<Module> {
    let Some(w) = Wmi::connect("root\\cimv2") else { return Vec::new() };
    let props = ["Capacity", "Speed", "ConfiguredClockSpeed", "Manufacturer", "PartNumber", "DeviceLocator", "BankLabel", "SMBIOSMemoryType"];
    let rows = w.query("SELECT Capacity, Speed, ConfiguredClockSpeed, Manufacturer, PartNumber, DeviceLocator, BankLabel, SMBIOSMemoryType FROM Win32_PhysicalMemory", &props).unwrap_or_default();
    rows.iter()
        .map(|r| {
            let rated = r.u64("Speed").unwrap_or(0) as u32;
            let conf = r.u64("ConfiguredClockSpeed").unwrap_or(0) as u32;
            let maker = r.str("Manufacturer").unwrap_or_default();
            let bank = r.str("BankLabel").unwrap_or_default();
            let loc = r.str("DeviceLocator").unwrap_or_default();
            let slot = if !bank.is_empty() && !loc.contains(&bank) && !bank.eq_ignore_ascii_case("BANK 0") { format!("{bank} {loc}") } else { loc };
            Module {
                slot: slot.trim().to_owned(),
                size: r.u64("Capacity").unwrap_or(0),
                speed: if conf > 0 { conf } else { rated },
                rated,
                kind: kind_name(r.u64("SMBIOSMemoryType").unwrap_or(0)).to_owned(),
                maker: if maker.eq_ignore_ascii_case("unknown") || maker.chars().all(|c| c == '0') { String::new() } else { maker },
                part: r.str("PartNumber").unwrap_or_default(),
            }
        })
        .collect()
}

/// Memory use now.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemLive {
    /// Physical memory in use, bytes.
    pub used: u64,
    /// Physical memory, bytes.
    pub total: u64,
    /// Committed (RAM + page file promised to programs), bytes.
    pub commit: u64,
    /// Commit limit, bytes.
    pub commit_limit: u64,
}

/// Read memory use now.
pub fn usage() -> MemLive {
    let mut ms = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_err() {
        return MemLive::default();
    }
    MemLive {
        used: ms.ullTotalPhys - ms.ullAvailPhys,
        total: ms.ullTotalPhys,
        commit: ms.ullTotalPageFile.saturating_sub(ms.ullAvailPageFile),
        commit_limit: ms.ullTotalPageFile,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn part_speeds() {
        assert_eq!(part_speed("CMG16GX4M2E3200C16"), 3200);
        assert_eq!(part_speed("DDR4 3200"), 3200);
        assert_eq!(part_speed("F4-3600C16-8GVKC"), 3600);
        assert_eq!(part_speed("M378A1K43CB2-CTD"), 0);
        assert_eq!(part_speed("KF560C36-16"), 0);
        let m = Module { speed: 2133, rated: 2133, part: "CMG16GX4M2E3200C16".into(), ..Default::default() };
        assert_eq!(m.faster_rating(), Some(3200));
        let m = Module { speed: 3200, rated: 3200, part: "CMG16GX4M2E3200C16".into(), ..Default::default() };
        assert_eq!(m.faster_rating(), None);
    }

    #[test]
    fn usage_reads() {
        let u = usage();
        assert!(u.total > 0 && u.used <= u.total);
    }
}
