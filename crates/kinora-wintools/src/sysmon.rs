//! Compact system monitor for the Window tools view: CPU, memory, GPU and network now.
//! Samples once a second on a background-mode worker that runs only while the view keeps
//! renewing its lease ([`keep`], called from render) and stops by itself 3 s after the view is
//! hidden. Reuses `kinora-health` (PDH wrapper, GPU engine parsing, memory) and `kinora-net`
//! (adapters, interface counters).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use kinora_health::{gpu, memory, pdh};
use kinora_net::adapters;
use kinora_net::sys::Lease;
use parking_lot::Mutex;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Threading::GetSystemTimes;

/// One sample.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// Processor use, % (None until two samples exist).
    pub cpu: Option<f64>,
    /// Memory in use, bytes.
    pub ram_used: u64,
    /// Memory, bytes.
    pub ram_total: u64,
    /// Busiest graphics adapter, % (None when Windows has no GPU counters).
    pub gpu: Option<f64>,
    /// Download, bytes/s (active adapter).
    pub down: Option<f64>,
    /// Upload, bytes/s.
    pub up: Option<f64>,
}

static LAST: Mutex<Sample> = Mutex::new(Sample { cpu: None, ram_used: 0, ram_total: 0, gpu: None, down: None, up: None });
static GEN: AtomicU64 = AtomicU64::new(0);
static LEASE: Lease = Lease::new();

/// Latest sample.
pub fn sample() -> Sample {
    *LAST.lock()
}

/// Changes on every new sample.
pub fn generation() -> u64 {
    GEN.load(Ordering::SeqCst)
}

/// Keep sampling (call while the card is drawn).
pub fn keep() {
    LEASE.keep(
        "kinora-wintools-sysmon",
        Duration::from_millis(1000),
        || {
            // The PDH query lives in the worker thread's own state (dropped when it exits).
            WORKER.with(|s| s.borrow_mut().get_or_insert_with(State::default).tick());
            true
        },
        || {},
    );
}

thread_local! {
    static WORKER: std::cell::RefCell<Option<State>> = const { std::cell::RefCell::new(None) };
}

fn ft(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// CPU % from two (idle, kernel, user) readings (kernel includes idle).
pub fn cpu_percent(prev: (u64, u64, u64), now: (u64, u64, u64)) -> Option<f64> {
    let idle = now.0.checked_sub(prev.0)?;
    let total = now.1.checked_sub(prev.1)? + now.2.checked_sub(prev.2)?;
    (total > 0).then(|| (100.0 * (total.saturating_sub(idle)) as f64 / total as f64).clamp(0.0, 100.0))
}

#[derive(Default)]
struct State {
    times: Option<(u64, u64, u64)>,
    query: Option<pdh::Query>,
    gpu_counter: Option<pdh::Counter>,
    pdh_tried: bool,
    adapter: Option<u32>,
    adapter_at: Option<Instant>,
    net: Option<(u64, u64, Instant)>,
}

impl State {
    fn tick(&mut self) {
        let mut s = Sample::default();
        // CPU
        let (mut i, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(Some(&mut i), Some(&mut k), Some(&mut u)) }.is_ok() {
            let now = (ft(i), ft(k), ft(u));
            s.cpu = self.times.and_then(|p| cpu_percent(p, now));
            self.times = Some(now);
        }
        // Memory
        let m = memory::usage();
        s.ram_used = m.used;
        s.ram_total = m.total;
        // GPU (PDH, opened once per sampling run)
        if !self.pdh_tried {
            self.pdh_tried = true;
            if let Some(q) = pdh::Query::open() {
                self.gpu_counter = q.add(r"\GPU Engine(*)\Utilization Percentage");
                self.query = Some(q);
            }
        }
        if let (Some(q), Some(c)) = (&self.query, &self.gpu_counter) {
            if q.collect() {
                let loads = gpu::engine_load(&c.each());
                s.gpu = loads.values().copied().fold(None, |a: Option<f64>, v| Some(a.map_or(v, |a| a.max(v))));
            }
        }
        // Network (active adapter, re-picked every 30 s)
        if self.adapter_at.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
            let list = adapters::list();
            self.adapter = adapters::active(&list).map(|i| list[i].index);
            self.adapter_at = Some(Instant::now());
        }
        if let Some((rx, tx)) = self.adapter.and_then(adapters::counters) {
            let now = Instant::now();
            if let Some((prx, ptx, t)) = self.net {
                let dt = now.duration_since(t).as_secs_f64().max(0.001);
                s.down = Some(rx.saturating_sub(prx) as f64 / dt);
                s.up = Some(tx.saturating_sub(ptx) as f64 / dt);
            }
            self.net = Some((rx, tx, now));
        }
        *LAST.lock() = s;
        GEN.fetch_add(1, Ordering::SeqCst);
    }
}

/// Human rate (`1.2 MB/s`).
pub fn fmt_rate(bps: f64) -> String {
    const U: [&str; 4] = ["B/s", "KB/s", "MB/s", "GB/s"];
    let mut v = bps.max(0.0);
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{v:.0} {}", U[i])
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Human size (`7.8 GB`).
pub fn fmt_gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_math() {
        // 1000 ticks total (kernel 600 incl. idle 300, user 400): busy 700 → 70 %
        assert_eq!(cpu_percent((0, 0, 0), (300, 600, 400)), Some(70.0));
        assert_eq!(cpu_percent((5, 5, 5), (5, 5, 5)), None);
        assert_eq!(cpu_percent((10, 0, 0), (5, 0, 0)), None);
    }

    #[test]
    fn rates() {
        assert_eq!(fmt_rate(500.0), "500 B/s");
        assert_eq!(fmt_rate(1536.0), "1.5 KB/s");
        assert_eq!(fmt_rate(150.0 * 1048576.0), "150 MB/s");
        assert_eq!(fmt_gb(8 << 30), "8.0 GB");
    }
}
