//! Physical disks and their health, from driverless sources:
//!
//! - WMI `root\Microsoft\Windows\Storage`: `MSFT_PhysicalDisk` (model, type, size,
//!   `HealthStatus`, `OperationalStatus`), `MSFT_Partition` (drive letters) and
//!   `MSFT_StorageReliabilityCounter` (temperature, wear, read errors, power-on hours,
//!   start/stop cycles — **administrator only** on most PCs).
//! - NVMe health log through `IOCTL_STORAGE_QUERY_PROPERTY` /
//!   `StorageDeviceProtocolSpecificProperty` on a handle opened with no access rights (works
//!   without administrator on the inbox `stornvme` driver).
//! - ATA SMART attributes (`SMART_RCV_DRIVE_DATA`) — administrator only, so they are read by the
//!   one-shot elevated helper ([`crate::admin`]) when the user asks for "detailed health".
//!
//! [`judge`] turns the numbers into a plain verdict (Good / Watch / Replace soon) with reasons.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use windows::core::HSTRING;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Ioctl::{IOCTL_STORAGE_QUERY_PROPERTY, SMART_RCV_DRIVE_DATA};
use windows::Win32::System::IO::DeviceIoControl;

use crate::wmi::{RowExt, Val, Wmi};

/// Verdict, ordered by severity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Level {
    /// Windows told us nothing.
    #[default]
    Unknown,
    /// Healthy.
    Good,
    /// Keep an eye on it / keep a backup.
    Watch,
    /// Back up now and plan a replacement.
    Replace,
}

impl Level {
    /// English label (translate at render time).
    pub fn label(self) -> &'static str {
        match self {
            Level::Unknown => "Unknown",
            Level::Good => "Good",
            Level::Watch => "Watch",
            Level::Replace => "Replace soon",
        }
    }
    /// Stable short code (settings).
    pub fn code(self) -> &'static str {
        match self {
            Level::Unknown => "u",
            Level::Good => "g",
            Level::Watch => "w",
            Level::Replace => "r",
        }
    }
    /// Parse a [`Level::code`].
    pub fn from_code(s: &str) -> Level {
        match s {
            "g" => Level::Good,
            "w" => Level::Watch,
            "r" => Level::Replace,
            _ => Level::Unknown,
        }
    }
}

/// Disk technology.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Spinning disk.
    Hdd,
    /// SATA / other SSD.
    Ssd,
    /// NVMe SSD.
    Nvme,
    /// Not reported.
    #[default]
    Unknown,
}

impl Kind {
    /// English label.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Hdd => "HDD",
            Kind::Ssd => "SSD",
            Kind::Nvme => "NVMe SSD",
            Kind::Unknown => "Disk",
        }
    }
}

/// One reason behind a verdict: an English format string (one `%ls` at most) + its argument.
/// Translated when shown, so a language switch needs no re-read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reason {
    /// English text / format.
    pub en: String,
    /// Argument for `%ls` (empty = none).
    pub arg: String,
}

impl Reason {
    fn new(en: &str, arg: impl ToString) -> Reason {
        Reason { en: en.to_owned(), arg: arg.to_string() }
    }
    /// Translated text.
    pub fn text(&self) -> String {
        if self.arg.is_empty() {
            kinora_shell_core::tr(&self.en)
        } else {
            kinora_shell_core::trf!(&self.en, self.arg)
        }
    }
}

/// NVMe SMART / health information log (page 02h).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvmeLog {
    /// Critical warning bits (0 spare, 1 temperature, 2 reliability, 3 read-only, 4 backup).
    pub critical: u8,
    /// Composite temperature, °C.
    pub temp_c: Option<i32>,
    /// Available spare, %.
    pub spare: u8,
    /// Spare threshold, %.
    pub spare_threshold: u8,
    /// Percentage of rated endurance used (may exceed 100).
    pub used: u8,
    /// Bytes read.
    pub read_bytes: u64,
    /// Bytes written.
    pub written_bytes: u64,
    /// Power cycles.
    pub power_cycles: u64,
    /// Power-on hours.
    pub power_on_hours: u64,
    /// Unsafe shutdowns.
    pub unsafe_shutdowns: u64,
    /// Unrecovered data-integrity errors.
    pub media_errors: u64,
}

/// Parse the 512-byte NVMe health log.
pub fn parse_nvme_log(b: &[u8]) -> Option<NvmeLog> {
    if b.len() < 192 {
        return None;
    }
    let u128le = |o: usize| -> u64 {
        let mut x = [0u8; 16];
        x.copy_from_slice(&b[o..o + 16]);
        u128::from_le_bytes(x).min(u64::MAX as u128) as u64
    };
    let kelvin = u16::from_le_bytes([b[1], b[2]]) as i32;
    Some(NvmeLog {
        critical: b[0],
        temp_c: (kelvin > 200 && kelvin < 450).then_some(kelvin - 273),
        spare: b[3],
        spare_threshold: b[4],
        used: b[5],
        // data units are thousands of 512-byte blocks
        read_bytes: u128le(32).saturating_mul(512_000),
        written_bytes: u128le(48).saturating_mul(512_000),
        power_cycles: u128le(112),
        power_on_hours: u128le(128),
        unsafe_shutdowns: u128le(144),
        media_errors: u128le(160),
    })
}

/// ATA SMART attributes we judge by (raw values).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AtaSmart {
    /// 5: reallocated sectors.
    pub reallocated: Option<u64>,
    /// 197: sectors waiting to be reallocated.
    pub pending: Option<u64>,
    /// 198: offline uncorrectable sectors.
    pub uncorrectable: Option<u64>,
    /// 187: reported uncorrectable errors.
    pub reported_uncorrect: Option<u64>,
    /// 199: interface CRC errors (cable).
    pub crc_errors: Option<u64>,
    /// 194 / 190: temperature, °C.
    pub temp_c: Option<i32>,
    /// 9: power-on hours.
    pub power_on_hours: Option<u64>,
    /// 12: power cycles.
    pub power_cycles: Option<u64>,
    /// An attribute is below its failure threshold according to the drive.
    pub below_threshold: bool,
}

/// Parse the 512-byte SMART attribute table (30 entries of 12 bytes from offset 2).
pub fn parse_ata(b: &[u8]) -> Option<AtaSmart> {
    if b.len() < 362 {
        return None;
    }
    let mut s = AtaSmart::default();
    let mut any = false;
    for i in 0..30 {
        let e = &b[2 + i * 12..2 + (i + 1) * 12];
        let id = e[0];
        if id == 0 {
            continue;
        }
        any = true;
        let raw = u64::from_le_bytes([e[5], e[6], e[7], e[8], e[9], e[10], 0, 0]);
        let low32 = raw & 0xFFFF_FFFF;
        match id {
            5 => s.reallocated = Some(low32),
            9 => s.power_on_hours = Some(low32),
            12 => s.power_cycles = Some(low32),
            187 => s.reported_uncorrect = Some(raw & 0xFFFF),
            190 if s.temp_c.is_none() => s.temp_c = Some(e[5] as i32).filter(|t| *t > 0 && *t < 100),
            194 => s.temp_c = Some(e[5] as i32).filter(|t| *t > 0 && *t < 100).or(s.temp_c),
            197 => s.pending = Some(low32),
            198 => s.uncorrectable = Some(low32),
            199 => s.crc_errors = Some(low32),
            _ => {}
        }
    }
    any.then_some(s)
}

/// One physical disk with everything we could read about it and the verdict.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    /// Disk number (`\\.\PhysicalDriveN`).
    pub number: u32,
    /// Model / friendly name.
    pub model: String,
    /// Serial number (may be empty).
    pub serial: String,
    /// Technology.
    pub kind: Kind,
    /// Bus ("NVMe", "SATA", "USB", …).
    pub bus: String,
    /// Size, bytes.
    pub size: u64,
    /// Drive letters on it ("C:", "I:").
    pub letters: Vec<String>,
    /// `HealthStatus`: 0 healthy, 1 warning, 2 unhealthy, 5 unknown.
    pub health: Option<u16>,
    /// `OperationalStatus` values.
    pub op: Vec<u16>,
    /// Reliability counter: temperature, °C.
    pub temp_c: Option<i32>,
    /// Reliability counter: wear, % of rated endurance used.
    pub wear: Option<u32>,
    /// Reliability counter: uncorrected read errors.
    pub read_errors: Option<u64>,
    /// Reliability counter: power-on hours.
    pub power_on_hours: Option<u64>,
    /// Reliability counter: start/stop cycles.
    pub start_stop: Option<u64>,
    /// NVMe health log.
    pub nvme: Option<NvmeLog>,
    /// ATA SMART attributes.
    pub ata: Option<AtaSmart>,
    /// Read with administrator rights (reliability counters / SMART available).
    pub detailed: bool,
    /// Verdict.
    pub level: Level,
    /// Why (most important first).
    pub reasons: Vec<Reason>,
}

impl Disk {
    /// Best temperature reading, °C.
    pub fn temperature(&self) -> Option<i32> {
        self.temp_c.or(self.nvme.as_ref().and_then(|n| n.temp_c)).or(self.ata.as_ref().and_then(|a| a.temp_c))
    }
    /// Best power-on-hours reading.
    pub fn hours(&self) -> Option<u64> {
        self.power_on_hours.or(self.nvme.as_ref().map(|n| n.power_on_hours)).or(self.ata.as_ref().and_then(|a| a.power_on_hours)).filter(|h| *h > 0)
    }
    /// Endurance used, % (SSDs).
    pub fn wear_used(&self) -> Option<u32> {
        if self.kind == Kind::Hdd {
            return None;
        }
        self.nvme.as_ref().map(|n| n.used as u32).or(self.wear)
    }
    /// Stable id for remembering verdicts across runs.
    pub fn key(&self) -> String {
        let s = if self.serial.trim().is_empty() { format!("{}#{}", self.model, self.size) } else { format!("{}#{}", self.model, self.serial.trim()) };
        s.replace(['|', '='], "_")
    }
    /// Is SMART-level detail only available with administrator rights for this disk?
    pub fn needs_admin_for_details(&self) -> bool {
        !self.detailed && self.nvme.is_none()
    }
}

fn bus_name(b: u64) -> &'static str {
    match b {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        4 => "1394",
        6 => "Fibre Channel",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 | 15 => "Virtual",
        16 => "Storage Spaces",
        17 => "NVMe",
        18 => "SCM",
        19 => "UFS",
        _ => "",
    }
}

/// Read every physical disk and judge it. `detailed`: also read ATA SMART (needs
/// administrator; the reliability counters are tried either way). COM worker thread.
pub fn read_all(detailed: bool) -> Result<Vec<Disk>, String> {
    let w = Wmi::connect("root\\Microsoft\\Windows\\Storage").ok_or_else(|| "WMI storage namespace unavailable".to_string())?;
    let props = ["DeviceId", "FriendlyName", "Model", "SerialNumber", "MediaType", "BusType", "Size", "HealthStatus", "OperationalStatus", "SpindleSpeed"];
    let rows = w.query("SELECT DeviceId, FriendlyName, Model, SerialNumber, MediaType, BusType, Size, HealthStatus, OperationalStatus, SpindleSpeed FROM MSFT_PhysicalDisk", &props)?;

    let mut letters: HashMap<u32, Vec<String>> = HashMap::new();
    if let Ok(parts) = w.query("SELECT DiskNumber, DriveLetter FROM MSFT_Partition", &["DiskNumber", "DriveLetter"]) {
        for p in parts {
            let (Some(n), Some(c)) = (p.u64("DiskNumber"), p.get("DriveLetter")) else { continue };
            let ch = match c {
                Val::Int(i) if *i > 0 => char::from_u32(*i as u32),
                Val::Str(s) => s.chars().next(),
                _ => None,
            };
            if let Some(ch) = ch.filter(|c| c.is_ascii_alphabetic()) {
                letters.entry(n as u32).or_default().push(format!("{}:", ch.to_ascii_uppercase()));
            }
        }
    }

    let mut rel: HashMap<String, crate::wmi::Row> = HashMap::new();
    let rel_props = ["DeviceId", "Temperature", "Wear", "ReadErrorsUncorrected", "PowerOnHours", "StartStopCycleCount"];
    if let Ok(rs) = w.query("SELECT DeviceId, Temperature, Wear, ReadErrorsUncorrected, PowerOnHours, StartStopCycleCount FROM MSFT_StorageReliabilityCounter", &rel_props) {
        for r in rs {
            if let Some(id) = r.str("DeviceId") {
                rel.insert(id, r);
            }
        }
    }
    let have_rel = !rel.is_empty();

    let mut out = Vec::new();
    for r in &rows {
        let id = r.str("DeviceId").unwrap_or_default();
        let Ok(number) = id.parse::<u32>() else { continue };
        let bus = r.u64("BusType").unwrap_or(0);
        let media = r.u64("MediaType").unwrap_or(0);
        let kind = if bus == 17 {
            Kind::Nvme
        } else if media == 3 || r.u64("SpindleSpeed").map(|s| s > 0 && s < u32::MAX as u64).unwrap_or(false) {
            Kind::Hdd
        } else if media == 4 || media == 5 {
            Kind::Ssd
        } else {
            Kind::Unknown
        };
        let model = r.str("FriendlyName").or_else(|| r.str("Model")).unwrap_or_else(|| format!("Disk {number}"));
        let mut d = Disk {
            number,
            model,
            serial: r.str("SerialNumber").unwrap_or_default(),
            kind,
            bus: bus_name(bus).to_owned(),
            size: r.u64("Size").unwrap_or(0),
            letters: {
                let mut l = letters.remove(&number).unwrap_or_default();
                l.sort();
                l
            },
            health: r.u64("HealthStatus").map(|h| h as u16),
            op: r.get("OperationalStatus").map(|v| v.ints().into_iter().map(|x| x as u16).collect()).unwrap_or_default(),
            detailed: have_rel || detailed,
            ..Default::default()
        };
        if let Some(c) = rel.get(&id) {
            d.temp_c = c.i64("Temperature").filter(|t| *t > 0 && *t < 120).map(|t| t as i32);
            d.wear = c.u64("Wear").filter(|_| kind != Kind::Hdd).map(|w| w as u32);
            d.read_errors = c.u64("ReadErrorsUncorrected");
            d.power_on_hours = c.u64("PowerOnHours").filter(|h| *h > 0);
            d.start_stop = c.u64("StartStopCycleCount").filter(|h| *h > 0);
        }
        if kind == Kind::Nvme || bus == 17 {
            d.nvme = nvme_health(number);
        }
        if detailed && matches!(bus, 3 | 11) {
            d.ata = ata_smart(number);
        }
        judge(&mut d);
        out.push(d);
    }
    out.sort_by_key(|d| d.number);
    Ok(out)
}

struct Dev(HANDLE);
impl Drop for Dev {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn open_disk(number: u32, access: u32) -> Option<Dev> {
    let path = HSTRING::from(format!("\\\\.\\PhysicalDrive{number}"));
    unsafe { CreateFileW(&path, access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None).ok().map(Dev) }
}

/// NVMe health log via `IOCTL_STORAGE_QUERY_PROPERTY` (handle with no access rights).
pub fn nvme_health(number: u32) -> Option<NvmeLog> {
    let dev = open_disk(number, 0)?;
    // STORAGE_PROPERTY_QUERY header (PropertyId, QueryType) + STORAGE_PROTOCOL_SPECIFIC_DATA
    // (10 x u32) + 512 bytes of log.
    const HDR: usize = 8;
    const PSD: usize = 40;
    const LOG: usize = 512;
    let mut buf = vec![0u8; HDR + PSD + LOG];
    let put = |b: &mut [u8], off: usize, v: u32| b[off..off + 4].copy_from_slice(&v.to_le_bytes());
    put(&mut buf, 0, 50); // StorageDeviceProtocolSpecificProperty
    put(&mut buf, 4, 0); // PropertyStandardQuery
    put(&mut buf, HDR, 3); // ProtocolTypeNvme
    put(&mut buf, HDR + 4, 2); // NVMeDataTypeLogPage
    put(&mut buf, HDR + 8, 2); // NVME_LOG_PAGE_HEALTH_INFO
    // HDR + 12..: sub-values (log page offset, …) stay 0
    put(&mut buf, HDR + 16, PSD as u32); // ProtocolDataOffset
    put(&mut buf, HDR + 20, LOG as u32); // ProtocolDataLength
    let mut ret = 0u32;
    let len = buf.len() as u32;
    let ok = unsafe {
        DeviceIoControl(dev.0, IOCTL_STORAGE_QUERY_PROPERTY, Some(buf.as_ptr() as *const _), len, Some(buf.as_mut_ptr() as *mut _), len, Some(&mut ret), None).is_ok()
    };
    if !ok || (ret as usize) < HDR + PSD {
        return None;
    }
    // Output: STORAGE_PROTOCOL_DATA_DESCRIPTOR { Version, Size, ProtocolSpecificData }.
    let off = u32::from_le_bytes(buf[HDR + 16..HDR + 20].try_into().ok()?) as usize;
    let n = u32::from_le_bytes(buf[HDR + 20..HDR + 24].try_into().ok()?) as usize;
    let start = HDR + off;
    if off < PSD || n < 192 || start + n.min(LOG) > buf.len() {
        return None;
    }
    parse_nvme_log(&buf[start..start + n.min(LOG)])
}

/// ATA SMART attribute table via `SMART_RCV_DRIVE_DATA` (administrator only).
pub fn ata_smart(number: u32) -> Option<AtaSmart> {
    let dev = open_disk(number, GENERIC_READ.0 | GENERIC_WRITE.0)?;
    // SENDCMDINPARAMS (packed): cBufferSize u32, IDEREGS[8], bDriveNumber u8, reserved[3],
    // dwReserved[4], bBuffer[1] → 32 bytes without the buffer byte.
    let mut inp = [0u8; 33];
    inp[0..4].copy_from_slice(&512u32.to_le_bytes());
    inp[4] = 0xD0; // features: READ ATTRIBUTES
    inp[5] = 1; // sector count
    inp[6] = 1; // sector number
    inp[7] = 0x4F; // cyl low
    inp[8] = 0xC2; // cyl high
    inp[9] = 0xA0; // drive / head
    inp[10] = 0xB0; // command: SMART
    inp[12] = 0; // drive number
    // SENDCMDOUTPARAMS: cBufferSize u32, DRIVERSTATUS (12), bBuffer[512].
    let mut out = vec![0u8; 16 + 512];
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(dev.0, SMART_RCV_DRIVE_DATA, Some(inp.as_ptr() as *const _), 32, Some(out.as_mut_ptr() as *mut _), out.len() as u32, Some(&mut ret), None).is_ok()
    };
    if !ok || (ret as usize) < 16 + 362 {
        return None;
    }
    parse_ata(&out[16..])
}

/// Decide the verdict and reasons from what was read.
pub fn judge(d: &mut Disk) {
    let mut replace: Vec<Reason> = Vec::new();
    let mut watch: Vec<Reason> = Vec::new();
    let mut good: Vec<Reason> = Vec::new();
    let mut known = false;

    match d.health {
        Some(0) => {
            known = true;
            good.push(Reason::new("Windows reports it healthy", ""));
        }
        Some(1) => {
            known = true;
            watch.push(Reason::new("Windows reports a warning for this disk", ""));
        }
        Some(2) => {
            known = true;
            replace.push(Reason::new("Windows reports this disk as unhealthy", ""));
        }
        _ => {}
    }
    if d.op.contains(&5) {
        replace.push(Reason::new("Windows predicts this disk will fail soon", ""));
    } else if d.op.iter().any(|o| matches!(o, 3 | 6 | 7 | 12 | 13)) {
        watch.push(Reason::new("Windows reports the disk as degraded", ""));
    }

    if let Some(n) = &d.nvme {
        known = true;
        if n.critical & 0x01 != 0 || (n.spare_threshold > 0 && n.spare < n.spare_threshold) {
            replace.push(Reason::new("Spare blocks are almost used up (%ls%% left)", n.spare));
        }
        if n.critical & 0x04 != 0 {
            replace.push(Reason::new("The SSD reports that its reliability is degraded", ""));
        }
        if n.critical & 0x08 != 0 {
            replace.push(Reason::new("The SSD switched itself to read-only", ""));
        }
        if n.critical & 0x02 != 0 {
            watch.push(Reason::new("The SSD reported overheating", ""));
        }
        if n.media_errors > 0 {
            watch.push(Reason::new("%ls data errors could not be corrected", n.media_errors));
        }
    }
    if let Some(a) = &d.ata {
        known = true;
        let realloc = a.reallocated.unwrap_or(0);
        let pending = a.pending.unwrap_or(0);
        let unc = a.uncorrectable.unwrap_or(0).max(a.reported_uncorrect.unwrap_or(0));
        if a.below_threshold {
            replace.push(Reason::new("The disk's own self-check (SMART) reports a failing value", ""));
        }
        if realloc >= 100 {
            replace.push(Reason::new("%ls bad sectors were replaced: the surface is wearing out", realloc));
        } else if realloc > 0 {
            watch.push(Reason::new("%ls bad sectors were replaced", realloc));
        }
        if pending >= 10 {
            replace.push(Reason::new("%ls sectors cannot be read reliably", pending));
        } else if pending > 0 {
            watch.push(Reason::new("%ls sectors are waiting to be checked", pending));
        }
        if unc >= 10 {
            replace.push(Reason::new("%ls read errors could not be corrected", unc));
        } else if unc > 0 {
            watch.push(Reason::new("%ls read errors could not be corrected", unc));
        }
        if a.crc_errors.unwrap_or(0) > 50 {
            watch.push(Reason::new("Many cable errors (%ls): check or replace the SATA cable", a.crc_errors.unwrap_or(0)));
        }
        if realloc == 0 && pending == 0 && unc == 0 {
            good.push(Reason::new("No bad sectors", ""));
        }
    }
    if let Some(e) = d.read_errors.filter(|e| *e > 0) {
        if d.ata.is_none() {
            watch.push(Reason::new("%ls read errors could not be corrected", e));
        }
    }

    if let Some(w) = d.wear_used() {
        known = true;
        if w >= 100 {
            replace.push(Reason::new("The SSD has used up its rated write endurance (%ls%%)", w));
        } else if w >= 80 {
            watch.push(Reason::new("%ls%% of the rated write endurance is used", w));
        } else {
            good.push(Reason::new("%ls%% of the rated write endurance is used", w));
        }
    }
    if let Some(t) = d.temperature() {
        let hot = if d.kind == Kind::Hdd { 55 } else { 70 };
        if t >= hot {
            watch.push(Reason::new("Running hot (%ls °C): improve the airflow around it", t));
        }
    }
    if d.kind == Kind::Hdd {
        if let Some(h) = d.hours().filter(|h| *h >= 50_000) {
            watch.push(Reason::new("Old disk: powered on for %ls years", h / 8766));
        }
    }

    d.level = if !replace.is_empty() {
        Level::Replace
    } else if !watch.is_empty() {
        Level::Watch
    } else if known {
        Level::Good
    } else {
        Level::Unknown
    };
    d.reasons = match d.level {
        Level::Replace => replace.into_iter().chain(watch).collect(),
        Level::Watch => watch,
        Level::Good => good,
        Level::Unknown => vec![Reason::new("Windows did not report the health of this disk", "")],
    };
}

/// Advice line for a verdict (English).
pub fn advice(level: Level) -> &'static str {
    match level {
        Level::Replace => "Back up your files now and plan to replace this disk.",
        Level::Watch => "Keep a backup of important files and check again later.",
        Level::Good => "",
        Level::Unknown => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(kind: Kind) -> Disk {
        Disk { number: 0, model: "X".into(), kind, health: Some(0), op: vec![2], ..Default::default() }
    }

    #[test]
    fn healthy_and_unknown() {
        let mut d = disk(Kind::Hdd);
        judge(&mut d);
        assert_eq!(d.level, Level::Good);
        let mut d = Disk { health: None, ..disk(Kind::Hdd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Unknown);
    }

    #[test]
    fn windows_statuses() {
        let mut d = Disk { health: Some(1), ..disk(Kind::Ssd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Watch);
        let mut d = Disk { op: vec![2, 5], ..disk(Kind::Ssd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Replace);
        let mut d = Disk { health: Some(2), ..disk(Kind::Ssd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Replace);
    }

    #[test]
    fn nvme_rules() {
        let log = NvmeLog { spare: 100, spare_threshold: 10, used: 3, temp_c: Some(40), ..Default::default() };
        let mut d = Disk { nvme: Some(log.clone()), ..disk(Kind::Nvme) };
        judge(&mut d);
        assert_eq!(d.level, Level::Good);
        assert!(d.reasons.iter().any(|r| r.arg == "3"));
        let mut d = Disk { nvme: Some(NvmeLog { used: 85, ..log.clone() }), ..disk(Kind::Nvme) };
        judge(&mut d);
        assert_eq!(d.level, Level::Watch);
        let mut d = Disk { nvme: Some(NvmeLog { critical: 0x04, ..log.clone() }), ..disk(Kind::Nvme) };
        judge(&mut d);
        assert_eq!(d.level, Level::Replace);
        let mut d = Disk { nvme: Some(NvmeLog { spare: 5, ..log.clone() }), ..disk(Kind::Nvme) };
        judge(&mut d);
        assert_eq!(d.level, Level::Replace);
        let mut d = Disk { nvme: Some(NvmeLog { temp_c: Some(75), ..log }), ..disk(Kind::Nvme) };
        judge(&mut d);
        assert_eq!(d.level, Level::Watch);
    }

    #[test]
    fn ata_rules() {
        let mut d = Disk { ata: Some(AtaSmart { reallocated: Some(0), pending: Some(0), uncorrectable: Some(0), ..Default::default() }), ..disk(Kind::Hdd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Good);
        let mut d = Disk { ata: Some(AtaSmart { reallocated: Some(8), ..Default::default() }), ..disk(Kind::Hdd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Watch);
        let mut d = Disk { ata: Some(AtaSmart { reallocated: Some(500), ..Default::default() }), ..disk(Kind::Hdd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Replace);
        let mut d = Disk { ata: Some(AtaSmart { pending: Some(20), ..Default::default() }), ..disk(Kind::Hdd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Replace);
        let mut d = Disk { power_on_hours: Some(60_000), ..disk(Kind::Hdd) };
        judge(&mut d);
        assert_eq!(d.level, Level::Watch);
        assert_eq!(d.reasons[0].arg, "6");
    }

    #[test]
    fn parse_logs() {
        let mut b = vec![0u8; 512];
        b[0] = 0;
        b[1..3].copy_from_slice(&(313u16).to_le_bytes());
        b[3] = 100;
        b[4] = 10;
        b[5] = 7;
        b[32] = 2; // 2 data units read
        b[128] = 0x10; // 16 power-on hours
        b[160] = 1; // 1 media error
        let l = parse_nvme_log(&b).unwrap();
        assert_eq!((l.temp_c, l.spare, l.used, l.read_bytes, l.power_on_hours, l.media_errors), (Some(40), 100, 7, 1_024_000, 16, 1));

        let mut a = vec![0u8; 512];
        let put = |a: &mut Vec<u8>, slot: usize, id: u8, raw: u32| {
            let o = 2 + slot * 12;
            a[o] = id;
            a[o + 5..o + 9].copy_from_slice(&raw.to_le_bytes());
        };
        put(&mut a, 0, 5, 3);
        put(&mut a, 1, 9, 12000);
        put(&mut a, 2, 194, 0x0014_0026); // 38 °C with min/max packed above
        put(&mut a, 3, 197, 0);
        let s = parse_ata(&a).unwrap();
        assert_eq!((s.reallocated, s.power_on_hours, s.temp_c, s.pending), (Some(3), Some(12000), Some(38), Some(0)));
    }

    #[test]
    fn level_codes_roundtrip() {
        for l in [Level::Unknown, Level::Good, Level::Watch, Level::Replace] {
            assert_eq!(Level::from_code(l.code()), l);
        }
        assert!(Level::Replace > Level::Watch && Level::Watch > Level::Good);
    }

    /// Reads this PC's disks (read-only). `cargo test -p kinora-health -- --nocapture disks_here`
    #[test]
    fn disks_here() {
        let _w = crate::util::Worker::enter(false);
        if let Ok(v) = read_all(false) {
            for d in v {
                eprintln!("{} {:?} {} {:?} nvme={:?} level={:?} {:?}", d.number, d.kind, d.model, d.letters, d.nvme.as_ref().map(|n| (n.temp_c, n.used, n.power_on_hours)), d.level, d.reasons);
            }
        }
    }
}
