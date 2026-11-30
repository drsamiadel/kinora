//! Laptop batteries: design vs full-charge capacity (wear), cycle count, charge now — via
//! `IOCTL_BATTERY_QUERY_INFORMATION` on the battery device interfaces (no administrator).
//! Desktops (and UPS units) have no system battery: [`read`] returns an empty list and the
//! view hides the section.

use windows::core::PCWSTR;
use windows::Win32::Devices::DeviceAndDriverInstallation::*;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::Power::*;
use windows::Win32::System::IO::DeviceIoControl;

/// One battery.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Battery {
    /// Device name.
    pub name: String,
    /// Capacity when new, mWh.
    pub design: u32,
    /// Capacity when fully charged now, mWh.
    pub full: u32,
    /// Charge cycles (0 = not reported).
    pub cycles: u32,
    /// Charge now, % (None = unknown).
    pub charge: Option<u32>,
    /// On AC power and charging.
    pub charging: bool,
}

impl Battery {
    /// Capacity lost, % (0 when the battery reports more than its design).
    pub fn wear(&self) -> Option<f64> {
        (self.design > 0 && self.full > 0).then(|| (100.0 * (1.0 - self.full as f64 / self.design as f64)).clamp(0.0, 100.0))
    }
}

const BATTERY_SYSTEM_BATTERY: u32 = 0x8000_0000;
const BATTERY_CAPACITY_RELATIVE: u32 = 0x4000_0000;
const BATTERY_POWER_ON_LINE: u32 = 0x1;
const BATTERY_CHARGING: u32 = 0x4;

struct Dev(HANDLE);
impl Drop for Dev {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Read every system battery (empty on desktops).
pub fn read() -> Vec<Battery> {
    let mut out = Vec::new();
    unsafe {
        let Ok(set) = SetupDiGetClassDevsW(Some(&GUID_DEVCLASS_BATTERY), PCWSTR::null(), None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) else { return out };
        for i in 0..8 {
            let mut did = SP_DEVICE_INTERFACE_DATA { cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..Default::default() };
            if SetupDiEnumDeviceInterfaces(set, None, &GUID_DEVCLASS_BATTERY, i, &mut did).is_err() {
                break;
            }
            let mut need = 0u32;
            let _ = SetupDiGetDeviceInterfaceDetailW(set, &did, None, 0, Some(&mut need), None);
            if need == 0 {
                continue;
            }
            let mut buf = vec![0u64; (need as usize).div_ceil(8)];
            let detail = buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
            (*detail).cbSize = std::mem::size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &did, Some(detail), need, None, None).is_err() {
                continue;
            }
            let path = PCWSTR((*detail).DevicePath.as_ptr());
            let Ok(h) = CreateFileW(path, GENERIC_READ.0 | GENERIC_WRITE.0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) else { continue };
            if let Some(b) = query(&Dev(h)) {
                out.push(b);
            }
        }
        let _ = SetupDiDestroyDeviceInfoList(set);
    }
    out
}

unsafe fn query(dev: &Dev) -> Option<Battery> {
    unsafe {
        let wait = 0u32;
        let mut tag = 0u32;
        let mut ret = 0u32;
        DeviceIoControl(dev.0, IOCTL_BATTERY_QUERY_TAG, Some(&wait as *const _ as *const _), 4, Some(&mut tag as *mut _ as *mut _), 4, Some(&mut ret), None).ok()?;
        if tag == 0 {
            return None;
        }
        let mut q = BATTERY_QUERY_INFORMATION { BatteryTag: tag, InformationLevel: BatteryInformation, AtRate: 0 };
        let mut info = BATTERY_INFORMATION::default();
        DeviceIoControl(
            dev.0,
            IOCTL_BATTERY_QUERY_INFORMATION,
            Some(&q as *const _ as *const _),
            std::mem::size_of::<BATTERY_QUERY_INFORMATION>() as u32,
            Some(&mut info as *mut _ as *mut _),
            std::mem::size_of::<BATTERY_INFORMATION>() as u32,
            Some(&mut ret),
            None,
        )
        .ok()?;
        if info.Capabilities & BATTERY_SYSTEM_BATTERY == 0 {
            return None; // UPS
        }
        let relative = info.Capabilities & BATTERY_CAPACITY_RELATIVE != 0;
        let mut b = Battery {
            design: if relative { 0 } else { info.DesignedCapacity },
            full: if relative { 0 } else { info.FullChargedCapacity },
            cycles: info.CycleCount,
            ..Default::default()
        };
        q.InformationLevel = BatteryDeviceName;
        let mut name = [0u16; 128];
        if DeviceIoControl(
            dev.0,
            IOCTL_BATTERY_QUERY_INFORMATION,
            Some(&q as *const _ as *const _),
            std::mem::size_of::<BATTERY_QUERY_INFORMATION>() as u32,
            Some(name.as_mut_ptr() as *mut _),
            (name.len() * 2) as u32,
            Some(&mut ret),
            None,
        )
        .is_ok()
        {
            let n = (ret as usize / 2).min(name.len());
            b.name = String::from_utf16_lossy(&name[..n]).trim_end_matches('\0').trim().to_owned();
        }
        let ws = BATTERY_WAIT_STATUS { BatteryTag: tag, ..Default::default() };
        let mut st = BATTERY_STATUS::default();
        if DeviceIoControl(
            dev.0,
            IOCTL_BATTERY_QUERY_STATUS,
            Some(&ws as *const _ as *const _),
            std::mem::size_of::<BATTERY_WAIT_STATUS>() as u32,
            Some(&mut st as *mut _ as *mut _),
            std::mem::size_of::<BATTERY_STATUS>() as u32,
            Some(&mut ret),
            None,
        )
        .is_ok()
        {
            let full = if relative { 100 } else { info.FullChargedCapacity };
            if full > 0 && st.Capacity != u32::MAX {
                b.charge = Some((100.0 * st.Capacity as f64 / full as f64).round().clamp(0.0, 100.0) as u32);
            }
            b.charging = st.PowerState & BATTERY_POWER_ON_LINE != 0 && st.PowerState & BATTERY_CHARGING != 0;
        }
        Some(b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wear_math() {
        let b = Battery { design: 50_000, full: 40_000, ..Default::default() };
        assert_eq!(b.wear().map(|w| w.round() as i32), Some(20));
        assert_eq!(Battery { design: 50_000, full: 52_000, ..Default::default() }.wear(), Some(0.0));
        assert_eq!(Battery::default().wear(), None);
    }

    #[test]
    fn read_does_not_crash() {
        let _ = read();
    }
}
