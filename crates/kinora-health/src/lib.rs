//! # kinora-health
//!
//! "Temperatures & health": GPU, CPU, memory, disk health and battery wear — using only
//! documented user-mode sources (no kernel driver of any kind: the user runs Riot Vanguard).
//!
//! | Module | What |
//! |---|---|
//! | [`gpu`] / [`nvml`] | DXGI adapters, NVML (NVIDIA sensors, `nvml.dll` loaded dynamically), PDH GPU load / VRAM |
//! | [`cpu`] | name, cores, load / clock (PDH), ACPI thermal zone only (honest "not available" otherwise) |
//! | [`memory`] | modules (WMI `Win32_PhysicalMemory`), usage, XMP hint |
//! | [`disks`] | WMI storage health, NVMe health log (no admin), SMART (admin helper), verdicts |
//! | [`battery`] | design vs full-charge capacity, cycles (`IOCTL_BATTERY_QUERY_INFORMATION`) |
//! | [`live`] | the view's state: sampling every 2 s only while the view is shown |
//! | [`admin`] | `--health-admin disks <out>` elevated read-only helper ([`cli`]) |
//! | [`module`] | shell-thread module: Health settings page, daily disk check, in-game GPU watch |
//! | [`wmi`] / [`pdh`] / [`util`] | small COM WMI client, PDH wrapper, background workers |
#![cfg(windows)]
#![warn(missing_docs)]

pub mod admin;
pub mod battery;
pub mod cpu;
pub mod disks;
pub mod gpu;
pub mod live;
pub mod memory;
pub mod module;
pub mod nvml;
pub mod pdh;
pub mod util;
pub mod wmi;

pub use admin::cli;

use kinora_shell_core::Module;

/// Shell-thread modules of this crate, started by the app inside `runtime::spawn_with`.
pub fn modules() -> Vec<Box<dyn Module>> {
    vec![Box::new(module::HealthModule::default())]
}
