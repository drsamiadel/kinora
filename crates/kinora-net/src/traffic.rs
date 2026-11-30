//! Per-app traffic from TCP extended statistics (`GetPerTcpConnectionEStats`).
//!
//! Windows keeps no per-process byte counters for normal users. Extended statistics have to be
//! switched on per connection with `SetPerTcpConnectionEStats`, which needs administrator
//! rights; reading them afterwards is cheap. So:
//! * Kinora running elevated: [`Estats`] runs in-process in the Apps sampler.
//! * Otherwise the user clicks "Show traffic per app" and Kinora starts one elevated helper
//!   (`kinora.exe --net-admin sampler <out> <keep> <ppid>`, one UAC prompt) that samples once a
//!   second, writes per-app rates to `<out>` (JSON) and exits as soon as the Apps tab closes
//!   (`<keep>` stops being refreshed or is deleted) or Kinora exits. On exit it switches
//!   collection off again for the connections it switched on.
//!
//! Limits: TCP only — UDP (most game traffic, QUIC) has no per-connection statistics; an ETW
//! kernel-network session could count it but needs admin as well and is much heavier.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::Win32::NetworkManagement::IpHelper::*;
use windows::Win32::Networking::WinSock::{IN6_ADDR, IN6_ADDR_0};

use crate::conns::{self, Conn, ESTABLISHED};

type Key = (SocketAddr, SocketAddr);

enum Row {
    V4(MIB_TCPROW_LH),
    V6(MIB_TCP6ROW),
}

fn row(c: &Conn) -> Option<Row> {
    let remote = c.remote?;
    let port = |p: u16| p.to_be() as u32;
    match (c.local.ip(), remote.ip()) {
        (IpAddr::V4(l), IpAddr::V4(r)) => Some(Row::V4(MIB_TCPROW_LH {
            Anonymous: MIB_TCPROW_LH_0 { dwState: c.state },
            dwLocalAddr: u32::from_ne_bytes(l.octets()),
            dwLocalPort: port(c.local.port()),
            dwRemoteAddr: u32::from_ne_bytes(r.octets()),
            dwRemotePort: port(remote.port()),
        })),
        (IpAddr::V6(l), IpAddr::V6(r)) => Some(Row::V6(MIB_TCP6ROW {
            State: MIB_TCP_STATE(c.state as i32),
            LocalAddr: IN6_ADDR { u: IN6_ADDR_0 { Byte: l.octets() } },
            dwLocalScopeId: 0,
            dwLocalPort: port(c.local.port()),
            RemoteAddr: IN6_ADDR { u: IN6_ADDR_0 { Byte: r.octets() } },
            dwRemoteScopeId: 0,
            dwRemotePort: port(remote.port()),
        })),
        _ => None,
    }
}

fn as_bytes<T>(v: &T) -> &[u8] {
    unsafe { std::slice::from_raw_parts(v as *const T as *const u8, std::mem::size_of::<T>()) }
}

fn as_bytes_mut<T>(v: &mut T) -> &mut [u8] {
    unsafe { std::slice::from_raw_parts_mut(v as *mut T as *mut u8, std::mem::size_of::<T>()) }
}

fn set_collection(r: &Row, on: bool) -> bool {
    let rw = TCP_ESTATS_DATA_RW_v0 { EnableCollection: on };
    let res = unsafe {
        match r {
            Row::V4(x) => SetPerTcpConnectionEStats(x, TcpConnectionEstatsData, as_bytes(&rw), 0, 0),
            Row::V6(x) => SetPerTcp6ConnectionEStats(x, TcpConnectionEstatsData, as_bytes(&rw), 0, 0),
        }
    };
    res == 0
}

fn read(r: &Row) -> Option<(u64, u64)> {
    let mut rod = TCP_ESTATS_DATA_ROD_v0::default();
    let res = unsafe {
        match r {
            Row::V4(x) => GetPerTcpConnectionEStats(x, TcpConnectionEstatsData, None, 0, None, 0, Some(as_bytes_mut(&mut rod)), 0),
            Row::V6(x) => GetPerTcp6ConnectionEStats(x, TcpConnectionEstatsData, None, 0, None, 0, Some(as_bytes_mut(&mut rod)), 0),
        }
    };
    (res == 0).then_some((rod.DataBytesIn, rod.DataBytesOut))
}

/// Per-app rates in bytes/s: pid → (received, sent).
pub type Rates = HashMap<u32, (f64, f64)>;

/// Extended-statistics sampler (needs administrator rights to switch collection on).
#[derive(Default)]
pub struct Estats {
    prev: HashMap<Key, (u64, u64)>,
    enabled: HashSet<Key>,
    last: Option<Instant>,
    denied: bool,
}

impl Estats {
    /// New sampler.
    pub fn new() -> Estats {
        Estats::default()
    }

    /// Collection could not be switched on (not elevated).
    pub fn denied(&self) -> bool {
        self.denied
    }

    /// One sample over the current TCP table: rates since the previous call.
    pub fn sample(&mut self) -> Rates {
        self.sample_with(&conns::tcp())
    }

    /// [`Estats::sample`] over a given TCP table.
    pub fn sample_with(&mut self, tcp: &[Conn]) -> Rates {
        let now = Instant::now();
        let dt = self.last.map(|l| now.duration_since(l).as_secs_f64()).unwrap_or(1.0).max(0.2);
        self.last = Some(now);
        let mut rates: Rates = HashMap::new();
        let mut seen: HashMap<Key, (u64, u64)> = HashMap::new();
        let mut set_fail = 0;
        for c in tcp.iter().filter(|c| c.state == ESTABLISHED && c.pid > 4) {
            let Some(remote) = c.remote else { continue };
            if conns::is_loopback(&remote.ip()) {
                continue;
            }
            let Some(r) = row(c) else { continue };
            let key = (c.local, remote);
            if !self.enabled.contains(&key) {
                if set_collection(&r, true) {
                    self.enabled.insert(key);
                } else {
                    set_fail += 1;
                    continue;
                }
            }
            let Some(cur) = read(&r) else { continue };
            if let Some(p) = self.prev.get(&key) {
                let e = rates.entry(c.pid).or_default();
                e.0 += cur.0.saturating_sub(p.0) as f64 / dt;
                e.1 += cur.1.saturating_sub(p.1) as f64 / dt;
            }
            seen.insert(key, cur);
        }
        self.denied = set_fail > 0 && self.enabled.is_empty();
        self.enabled.retain(|k| seen.contains_key(k));
        self.prev = seen;
        rates
    }

    /// Switch collection off again for every connection this sampler switched on.
    pub fn disable_all(&mut self) {
        let tcp = conns::tcp();
        for c in tcp.iter().filter(|c| c.state == ESTABLISHED) {
            let Some(remote) = c.remote else { continue };
            if self.enabled.contains(&(c.local, remote)) {
                if let Some(r) = row(c) {
                    set_collection(&r, false);
                }
            }
        }
        self.enabled.clear();
        self.prev.clear();
    }
}

impl Drop for Estats {
    fn drop(&mut self) {
        if !self.enabled.is_empty() {
            self.disable_all();
        }
    }
}

/// What the helper writes once a second.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HelperFile {
    /// Unix time (ms) of the sample.
    pub t: u64,
    /// pid → [received, sent] bytes/s.
    pub apps: HashMap<u32, [f64; 2]>,
    /// Collection could not be switched on.
    #[serde(default)]
    pub denied: bool,
}

fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Read a fresh (< 4 s old) helper sample.
pub fn read_helper_file(path: &Path) -> Option<HelperFile> {
    let text = std::fs::read_to_string(path).ok()?;
    let f: HelperFile = serde_json::from_str(&text).ok()?;
    (unix_ms().saturating_sub(f.t) < 4000).then_some(f)
}

fn keep_fresh(keep: &Path) -> bool {
    std::fs::metadata(keep)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|age| age < Duration::from_secs(8))
        .unwrap_or(false)
}

/// The elevated helper's loop (`--net-admin sampler`). Returns the exit code.
pub fn helper_main(out: &Path, keep: &Path, ppid: u32) -> i32 {
    use windows::Win32::Foundation::{CloseHandle, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::*;
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), PROCESS_MODE_BACKGROUND_BEGIN);
    }
    let parent = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, ppid) }.ok();
    let mut es = Estats::new();
    let tmp = out.with_extension("tmp");
    let t_end = Instant::now() + Duration::from_secs(6 * 3600); // hard cap
    let started = Instant::now();
    loop {
        // grace period: the UAC prompt may have taken a while
        let fresh = keep_fresh(keep) || (keep.exists() && started.elapsed() < Duration::from_secs(10));
        if !fresh || Instant::now() > t_end {
            break;
        }
        let rates = es.sample();
        let f = HelperFile { t: unix_ms(), apps: rates.into_iter().map(|(p, (rx, tx))| (p, [rx, tx])).collect(), denied: es.denied() };
        if let Ok(s) = serde_json::to_string(&f) {
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, out);
            }
        }
        // The 1 s pause doubles as the parent watch.
        match parent {
            Some(h) => {
                if unsafe { WaitForSingleObject(h, 1000) } != WAIT_TIMEOUT {
                    break;
                }
            }
            None => std::thread::sleep(Duration::from_secs(1)),
        }
    }
    es.disable_all();
    let _ = std::fs::remove_file(out);
    let _ = std::fs::remove_file(&tmp);
    if let Some(h) = parent {
        unsafe {
            let _ = CloseHandle(h);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_file_roundtrip_and_staleness() {
        let dir = std::env::temp_dir().join(format!("kinora-net-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.json");
        let mut f = HelperFile { t: unix_ms(), ..Default::default() };
        f.apps.insert(42, [100.0, 5.0]);
        std::fs::write(&p, serde_json::to_string(&f).unwrap()).unwrap();
        let r = read_helper_file(&p).unwrap();
        assert_eq!(r.apps[&42], [100.0, 5.0]);
        f.t -= 10_000;
        std::fs::write(&p, serde_json::to_string(&f).unwrap()).unwrap();
        assert!(read_helper_file(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unelevated_sample_is_harmless() {
        if crate::sys::elevated() {
            return; // would switch collection on for real connections
        }
        let mut e = Estats::new();
        let r = e.sample();
        assert!(r.is_empty());
    }
}
