//! State behind the "Temperatures & health" view.
//!
//! Sampling runs **only while the view is shown**: the view calls [`keepalive`] every time it
//! renders; the first call starts one background-mode worker that samples every 2 s (PDH, NVML,
//! `GlobalMemoryStatusEx`) and exits on its own ~6 s after the last keepalive (view hidden,
//! window minimised or closed). NVML is initialised by that worker and shut down when it exits.
//!
//! Disk health is read once per opening (worker start, at most once a minute) and on
//! [`refresh_disks`]; [`read_detailed`] asks for one UAC prompt to read SMART / reliability
//! counters through the elevated helper. Readers poll [`generation`] and take a [`snapshot`].

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::battery::{self, Battery};
use crate::cpu::{self, CpuInfo, CpuLive};
use crate::disks::{self, Disk};
use crate::gpu::{self, GpuLive, Vendor};
use crate::memory::{self, MemLive};
use crate::nvml;
use crate::pdh;
use crate::util::{self, Worker};

/// Where the CPU temperature came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CpuTempSource {
    /// Not looked yet.
    #[default]
    Pending,
    /// ACPI thermal zone (PDH or WMI) — a motherboard sensor, not the CPU cores.
    AcpiZone,
    /// Nothing driverless exposes it on this PC.
    None,
}

/// Everything the view shows.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    /// Processor facts.
    pub cpu_info: CpuInfo,
    /// Processor now.
    pub cpu: CpuLive,
    /// CPU temperature source.
    pub cpu_temp_source: CpuTempSource,
    /// Graphics adapters now.
    pub gpus: Vec<GpuLive>,
    /// Memory use now.
    pub mem: MemLive,
    /// Installed memory modules.
    pub modules: Vec<memory::Module>,
    /// System batteries (empty on desktops).
    pub batteries: Vec<Battery>,
    /// Static facts (CPU, modules, batteries) loaded.
    pub statics: bool,
    /// At least one live sample taken.
    pub sampled: bool,
    /// Physical disks with verdicts.
    pub disks: Vec<Disk>,
    /// Disks are being read.
    pub disks_loading: bool,
    /// Disks were read at least once.
    pub disks_loaded: bool,
    /// Last disk read error (English), empty when fine.
    pub disks_error: String,
    /// Status of the detailed (administrator) read, English, empty when idle.
    pub admin_status: String,
}

static STATE: LazyLock<Mutex<Snapshot>> = LazyLock::new(|| Mutex::new(Snapshot::default()));
static GEN: AtomicU64 = AtomicU64::new(1);
static RUNNING: AtomicBool = AtomicBool::new(false);
static DISK_BUSY: AtomicBool = AtomicBool::new(false);
static T0: LazyLock<Instant> = LazyLock::new(Instant::now);
static LAST_KEEPALIVE: AtomicU64 = AtomicU64::new(0);
static LAST_DISK_READ: AtomicU64 = AtomicU64::new(0);
/// Disks read by the elevated helper this session (merged into later plain reads).
static ADMIN_DISKS: Mutex<Option<(Instant, Vec<Disk>)>> = Mutex::new(None);

const STALE_MS: u64 = 6_000;
const SAMPLE_MS: u64 = 2_000;

fn ms() -> u64 {
    T0.elapsed().as_millis() as u64 + 1
}

fn bump() {
    GEN.fetch_add(1, Ordering::SeqCst);
}

fn update(f: impl FnOnce(&mut Snapshot)) {
    f(&mut STATE.lock());
    bump();
}

/// Changes whenever the snapshot changes.
pub fn generation() -> u64 {
    GEN.load(Ordering::SeqCst)
}

/// Copy of the current state.
pub fn snapshot() -> Snapshot {
    STATE.lock().clone()
}

/// Is the sampling worker running?
pub fn running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// The view is visible: keep sampling (starts the worker when needed). Any thread, cheap.
pub fn keepalive() {
    LAST_KEEPALIVE.store(ms(), Ordering::SeqCst);
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new().name("kinora-health-live".into()).spawn(|| {
        sample_loop();
        RUNNING.store(false, Ordering::SeqCst);
        bump();
    });
    if spawned.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Stop sampling now (app exit).
pub fn shutdown() {
    LAST_KEEPALIVE.store(0, Ordering::SeqCst);
}

fn alive() -> bool {
    let last = LAST_KEEPALIVE.load(Ordering::SeqCst);
    last != 0 && ms().saturating_sub(last) < STALE_MS && !util::ABORT.load(Ordering::SeqCst)
}

/// Sleep up to `total` ms in short slices; false when the view went away.
fn nap(total: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(total);
    while Instant::now() < end {
        if !alive() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    alive()
}

struct Sampler {
    q: Option<pdh::Query>,
    util: Option<pdh::Counter>,
    perf: Option<pdh::Counter>,
    engine: Option<pdh::Counter>,
    vram: Option<pdh::Counter>,
    zone: Option<pdh::Counter>,
    wmi_zone: bool,
    n: u64,
    adapters: Vec<gpu::Adapter>,
    nv: Option<nvml::Session>,
    nv_map: Vec<Option<usize>>,
    base_mhz: u32,
}

impl Sampler {
    fn open(base_mhz: u32) -> Sampler {
        let q = pdh::Query::open();
        let add = |p: &str| q.as_ref().and_then(|q| q.add(p));
        let mut util = add("\\Processor Information(_Total)\\% Processor Utility");
        if util.is_none() {
            util = add("\\Processor(_Total)\\% Processor Time");
        }
        let perf = add("\\Processor Information(_Total)\\% Processor Performance");
        let engine = add("\\GPU Engine(*)\\Utilization Percentage");
        let vram = add("\\GPU Adapter Memory(*)\\Dedicated Usage");
        let zone = add("\\Thermal Zone Information(*)\\Temperature");
        if let Some(q) = &q {
            q.collect();
        }
        let adapters = gpu::adapters();
        let nv = if adapters.iter().any(|a| a.vendor == Vendor::Nvidia) || adapters.is_empty() { nvml::Session::open() } else { None };
        let nv_map = gpu::match_nvml(&adapters, &nv.as_ref().map(|s| s.names()).unwrap_or_default());
        Sampler { q, util, perf, engine, vram, zone, wmi_zone: false, n: 0, adapters, nv, nv_map, base_mhz }
    }

    fn cpu_temp(&mut self) -> (Option<f64>, CpuTempSource) {
        if let Some(z) = self.zone {
            let t = z.each().into_iter().filter_map(|(_, k)| cpu::zone_celsius(k, false)).reduce(f64::max);
            if t.is_some() {
                return (t, CpuTempSource::AcpiZone);
            }
        }
        // WMI zone: tried at the first sample, then every 5th sample if it worked.
        if self.n == 1 || (self.wmi_zone && self.n.is_multiple_of(5)) {
            let t = cpu::acpi_zone_wmi();
            self.wmi_zone = t.is_some();
            if t.is_some() {
                return (t, CpuTempSource::AcpiZone);
            }
        } else if self.wmi_zone {
            return (STATE.lock().cpu.temp, CpuTempSource::AcpiZone);
        }
        (None, CpuTempSource::None)
    }

    fn sample(&mut self) {
        self.n += 1;
        let ok = self.q.as_ref().map(|q| q.collect()).unwrap_or(false);
        let mut cpu = CpuLive::default();
        if ok {
            cpu.util = self.util.and_then(|c| c.value()).map(|v| v.clamp(0.0, 100.0));
            if let (Some(p), true) = (self.perf.and_then(|c| c.value()), self.base_mhz > 0) {
                cpu.mhz = Some(p * self.base_mhz as f64 / 100.0);
            }
        }
        let (temp, src) = self.cpu_temp();
        cpu.temp = temp;

        let load = if ok { self.engine.map(|c| gpu::engine_load(&c.each())).unwrap_or_default() } else { Default::default() };
        let mem = if ok { self.vram.map(|c| gpu::adapter_memory(&c.each())).unwrap_or_default() } else { Default::default() };
        let mut gpus = Vec::new();
        for (i, a) in self.adapters.iter().enumerate() {
            let mut g = GpuLive {
                name: a.name.clone(),
                vendor: Some(a.vendor),
                integrated: a.vram < (256 << 20),
                util: load.get(&a.luid).copied(),
                vram_used: mem.get(&a.luid).copied(),
                vram_total: a.vram,
                ..Default::default()
            };
            if let (Some(j), Some(nv)) = (self.nv_map[i], &self.nv) {
                if let Some(r) = nv.read(j) {
                    g.nvml = true;
                    g.temp = r.temp;
                    g.slowdown = r.slowdown;
                    g.fan = r.fan;
                    g.clock = r.clock;
                    g.mem_clock = r.mem_clock;
                    g.power = r.power;
                    g.power_limit = r.power_limit;
                    g.util = r.util.map(|u| u as f64).or(g.util);
                    g.vram_used = r.vram_used.or(g.vram_used);
                    g.vram_total = r.vram_total.unwrap_or(g.vram_total);
                }
            }
            gpus.push(g);
        }
        if self.adapters.is_empty() {
            if let Some(nv) = &self.nv {
                for j in 0..nv.len() {
                    if let Some(r) = nv.read(j) {
                        gpus.push(GpuLive {
                            name: r.name,
                            vendor: Some(Vendor::Nvidia),
                            util: r.util.map(|u| u as f64),
                            vram_used: r.vram_used,
                            vram_total: r.vram_total.unwrap_or(0),
                            temp: r.temp,
                            slowdown: r.slowdown,
                            fan: r.fan,
                            clock: r.clock,
                            mem_clock: r.mem_clock,
                            power: r.power,
                            power_limit: r.power_limit,
                            nvml: true,
                            ..Default::default()
                        });
                    }
                }
            }
        }
        // Discrete GPUs first.
        gpus.sort_by_key(|g| (g.integrated, !g.nvml));
        let m = memory::usage();
        update(|s| {
            s.cpu = cpu;
            s.cpu_temp_source = src;
            s.gpus = gpus;
            s.mem = m;
            s.sampled = true;
        });
    }
}

fn sample_loop() {
    let _w = Worker::enter(true);
    let need_statics = !STATE.lock().statics;
    let info = if need_statics { cpu::info() } else { STATE.lock().cpu_info.clone() };
    if need_statics {
        let i2 = info.clone();
        update(|s| {
            s.cpu_info = i2;
            s.mem = memory::usage();
        });
    }
    // Disk health once per opening (not more than once a minute).
    let last = LAST_DISK_READ.load(Ordering::SeqCst);
    if last == 0 || ms().saturating_sub(last) > 60_000 {
        refresh_disks();
    }
    let mut s = Sampler::open(info.base_mhz);
    if need_statics {
        let (mods, bats) = (memory::modules(), battery::read());
        update(|s| {
            s.modules = mods;
            s.batteries = bats;
            s.statics = true;
        });
    }
    if !nap(1_000) {
        return;
    }
    loop {
        s.sample();
        if !nap(SAMPLE_MS) {
            break;
        }
    }
}

/// Merge fields only the elevated helper can read into a fresh plain read, then re-judge.
fn merge_admin(fresh: &mut [Disk]) {
    let cache = ADMIN_DISKS.lock();
    let Some((at, admin)) = cache.as_ref() else { return };
    if at.elapsed() > Duration::from_secs(3600) {
        return;
    }
    for d in fresh.iter_mut() {
        if d.detailed {
            continue;
        }
        if let Some(a) = admin.iter().find(|a| a.key() == d.key()) {
            d.temp_c = d.temp_c.or(a.temp_c);
            d.wear = d.wear.or(a.wear);
            d.read_errors = d.read_errors.or(a.read_errors);
            d.power_on_hours = d.power_on_hours.or(a.power_on_hours);
            d.start_stop = d.start_stop.or(a.start_stop);
            d.ata = d.ata.clone().or(a.ata.clone());
            d.detailed = true;
            disks::judge(d);
        }
    }
}

/// Re-read disk health in the background (the Refresh button).
pub fn refresh_disks() {
    if DISK_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    update(|s| s.disks_loading = true);
    let spawned = std::thread::Builder::new().name("kinora-health-disks".into()).spawn(|| {
        let r = {
            let _w = Worker::enter(true);
            disks::read_all(false)
        };
        LAST_DISK_READ.store(ms(), Ordering::SeqCst);
        update(|s| {
            match r {
                Ok(mut v) => {
                    merge_admin(&mut v);
                    s.disks = v;
                    s.disks_error.clear();
                }
                Err(e) => s.disks_error = e,
            }
            s.disks_loading = false;
            s.disks_loaded = true;
        });
        DISK_BUSY.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        DISK_BUSY.store(false, Ordering::SeqCst);
        update(|s| s.disks_loading = false);
    }
}

/// Read SMART / reliability counters with administrator rights (one UAC prompt unless Kinora
/// already runs elevated). Read-only; nothing on the disks changes.
pub fn read_detailed() {
    if DISK_BUSY.swap(true, Ordering::SeqCst) {
        return;
    }
    update(|s| {
        s.disks_loading = true;
        s.admin_status = "Reading detailed health…".into();
    });
    let spawned = std::thread::Builder::new().name("kinora-health-admin".into()).spawn(|| {
        let r = {
            let _w = Worker::enter(true);
            if util::elevated() {
                disks::read_all(true).map_err(|_| "Could not read detailed health")
            } else {
                crate::admin::read_disks_elevated()
            }
        };
        LAST_DISK_READ.store(ms(), Ordering::SeqCst);
        update(|s| {
            match r {
                Ok(v) => {
                    *ADMIN_DISKS.lock() = Some((Instant::now(), v.clone()));
                    s.disks = v;
                    s.disks_error.clear();
                    s.admin_status.clear();
                }
                Err(e) => s.admin_status = e.to_owned(),
            }
            s.disks_loading = false;
            s.disks_loaded = true;
        });
        DISK_BUSY.store(false, Ordering::SeqCst);
    });
    if spawned.is_err() {
        DISK_BUSY.store(false, Ordering::SeqCst);
        update(|s| s.disks_loading = false);
    }
}

/// Was detailed health already read this session?
pub fn has_detailed() -> bool {
    ADMIN_DISKS.lock().is_some()
}
