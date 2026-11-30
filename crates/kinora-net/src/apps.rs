//! Apps tab: which programs use the network now (connections per process) and, on request,
//! traffic per app (see [`crate::traffic`] for how and why it needs administrator rights).
//! Sampled every 2 s while the tab is drawn ([`keep`]).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::Mutex;

use crate::conns::{self, Conn, Proto, ESTABLISHED, LISTEN};
use crate::sys::{self, Elevated, Helper, Lease};
use crate::traffic::{self, Estats};
use crate::SIGNAL;

/// One program with network activity.
#[derive(Clone, Debug, Default)]
pub struct AppNet {
    /// Process id.
    pub pid: u32,
    /// Friendly name.
    pub name: String,
    /// Exe file name ("chrome.exe").
    pub file: String,
    /// Full exe path (empty when Kinora may not read it).
    pub exe: String,
    /// Its TCP connections and UDP endpoints (listening sockets left out).
    pub conns: Vec<Conn>,
    /// Established TCP connections.
    pub tcp: usize,
    /// Bound UDP endpoints.
    pub udp: usize,
    /// Current rate (received, sent) in bytes/s when traffic is on.
    pub rate: Option<(f64, f64)>,
    /// Bytes (received, sent) counted since traffic was switched on.
    pub total: (f64, f64),
}

/// Per-app traffic state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Traffic {
    /// Connections only.
    #[default]
    Off,
    /// Waiting for the UAC prompt / first sample.
    Starting,
    /// Counting.
    On,
    /// The user declined the UAC prompt.
    Declined,
    /// Could not start / the helper stopped.
    Failed,
}

/// Snapshot for the view.
#[derive(Clone, Debug, Default)]
pub struct AppsState {
    /// Programs, busiest first.
    pub apps: Vec<AppNet>,
    /// Traffic state.
    pub traffic: Traffic,
    /// At least one sample was taken.
    pub sampled: bool,
}

#[derive(Default)]
struct Inner {
    st: AppsState,
    exe: HashMap<u32, (String, String)>,
    totals: HashMap<u32, (f64, f64)>,
    helper: Option<Helper>,
    estats: Option<Estats>,
    want_traffic: bool,
}

static STATE: LazyLock<Mutex<Inner>> = LazyLock::new(|| Mutex::new(Inner::default()));
static LEASE: Lease = Lease::new();

fn files() -> (PathBuf, PathBuf) {
    let d = kinora_shell_core::util::data_dir();
    (d.join("net-traffic.json"), d.join("net-traffic.keep"))
}

/// Current snapshot.
pub fn snapshot() -> AppsState {
    STATE.lock().st.clone()
}

/// Keep the sampler running (call while the Apps tab is drawn).
pub fn keep() {
    LEASE.keep("kinora-net-apps", Duration::from_secs(2), tick, stop_traffic);
}

/// Switch per-app traffic on: in-process when Kinora is elevated, else through the elevated
/// helper (one UAC prompt). Any thread.
pub fn enable_traffic() {
    {
        let mut s = STATE.lock();
        if matches!(s.st.traffic, Traffic::On | Traffic::Starting) {
            return;
        }
        s.want_traffic = true;
        s.totals.clear();
        s.st.traffic = Traffic::Starting;
        if sys::elevated() {
            s.estats = Some(Estats::new());
            drop(s);
            SIGNAL.bump();
            return;
        }
    }
    SIGNAL.bump();
    sys::worker("kinora-net-traffic-start", || {
        let (out, keep) = files();
        let _ = std::fs::write(&keep, b"1");
        let _ = std::fs::remove_file(&out);
        let args = format!("--net-admin sampler {} {} {}", sys::quote_arg(&out.to_string_lossy()), sys::quote_arg(&keep.to_string_lossy()), std::process::id());
        let r = sys::spawn_elevated_self(&args);
        let mut s = STATE.lock();
        match r {
            Ok(h) if s.want_traffic => s.helper = Some(h),
            Ok(_) => {
                let _ = std::fs::remove_file(&keep);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&keep);
                s.want_traffic = false;
                s.st.traffic = if e == Elevated::Declined { Traffic::Declined } else { Traffic::Failed };
            }
        }
        drop(s);
        SIGNAL.bump();
    });
}

/// Switch per-app traffic off (stops the helper). Any thread.
pub fn disable_traffic() {
    stop_traffic();
    SIGNAL.bump();
}

fn stop_traffic() {
    let (out, keep) = files();
    let _ = std::fs::remove_file(&keep);
    let mut s = STATE.lock();
    s.want_traffic = false;
    s.helper = None; // the helper sees `keep` gone and exits within a second
    s.estats = None; // in-process: switches collection off (Drop)
    if matches!(s.st.traffic, Traffic::On | Traffic::Starting) {
        s.st.traffic = Traffic::Off;
    }
    for a in &mut s.st.apps {
        a.rate = None;
    }
    drop(s);
    let _ = std::fs::remove_file(out);
}

fn tick() -> bool {
    let tcp = conns::tcp();
    let udp = conns::udp();
    let names = conns::process_names();

    // traffic
    let (out, keep) = files();
    let mut rates: Option<HashMap<u32, (f64, f64)>> = None;
    {
        let mut s = STATE.lock();
        if s.want_traffic && s.estats.is_none() {
            let _ = std::fs::write(&keep, b"1"); // keeps the helper alive (also while the UAC prompt is up)
        }
        if s.want_traffic {
            if let Some(es) = s.estats.as_mut() {
                let r = es.sample_with(&tcp);
                if es.denied() {
                    s.estats = None;
                    s.want_traffic = false;
                    s.st.traffic = Traffic::Failed;
                } else {
                    rates = Some(r);
                }
            } else if let Some(h) = &s.helper {
                if !h.running() {
                    s.helper = None;
                    s.want_traffic = false;
                    s.st.traffic = Traffic::Failed;
                } else if let Some(f) = traffic::read_helper_file(&out) {
                    if f.denied {
                        s.st.traffic = Traffic::Failed;
                    } else {
                        rates = Some(f.apps.into_iter().map(|(p, [rx, tx])| (p, (rx, tx))).collect());
                    }
                }
            }
        }
    }

    // group by process
    let mut by_pid: HashMap<u32, AppNet> = HashMap::new();
    for c in tcp.iter().filter(|c| c.state != LISTEN && c.pid != 0).chain(udp.iter().filter(|c| c.pid != 0)) {
        if c.proto == Proto::Tcp && c.remote.map(|r| conns::is_loopback(&r.ip())).unwrap_or(true) {
            continue;
        }
        let a = by_pid.entry(c.pid).or_insert_with(|| AppNet { pid: c.pid, ..Default::default() });
        match c.proto {
            Proto::Tcp if c.state == ESTABLISHED => a.tcp += 1,
            Proto::Udp => a.udp += 1,
            _ => {}
        }
        a.conns.push(c.clone());
    }
    // names (exe path + friendly name are cached per pid; the first lookup needs a shell call)
    let missing: Vec<u32> = {
        let s = STATE.lock();
        by_pid.keys().filter(|p| !s.exe.contains_key(p)).copied().collect()
    };
    let mut found = Vec::new();
    for pid in missing {
        let file = names.get(&pid).cloned().unwrap_or_default();
        let exe = kinora_shell_core::shell::exe_of(pid);
        let name = conns::friendly_name(&exe, &file);
        found.push((pid, (exe, name)));
    }
    let mut s = STATE.lock();
    s.exe.extend(found);
    s.exe.retain(|p, _| by_pid.contains_key(p));
    let traffic_on = rates.is_some();
    if traffic_on && s.st.traffic == Traffic::Starting {
        s.st.traffic = Traffic::On;
    }
    let mut apps: Vec<AppNet> = by_pid
        .into_values()
        .map(|mut a| {
            a.file = names.get(&a.pid).cloned().unwrap_or_default();
            if let Some((exe, name)) = s.exe.get(&a.pid) {
                a.exe = exe.clone();
                a.name = name.clone();
            }
            if a.name.is_empty() {
                a.name = if a.file.is_empty() { format!("PID {}", a.pid) } else { a.file.clone() };
            }
            a.conns.sort_by_key(|c| (c.proto == Proto::Udp, c.state != ESTABLISHED));
            a
        })
        .collect();
    if let Some(r) = &rates {
        for a in &mut apps {
            let v = r.get(&a.pid).copied().unwrap_or((0.0, 0.0));
            a.rate = Some(v);
            let t = s.totals.entry(a.pid).or_default();
            t.0 += v.0 * 2.0;
            t.1 += v.1 * 2.0;
            a.total = *t;
        }
        apps.sort_by(|a, b| {
            let ra = a.rate.map(|r| r.0 + r.1).unwrap_or(0.0);
            let rb = b.rate.map(|r| r.0 + r.1).unwrap_or(0.0);
            rb.partial_cmp(&ra).unwrap_or(std::cmp::Ordering::Equal).then(b.tcp.cmp(&a.tcp))
        });
    } else {
        apps.sort_by(|a, b| b.tcp.cmp(&a.tcp).then(b.udp.cmp(&a.udp)).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    }
    s.st.apps = apps;
    s.st.sampled = true;
    drop(s);
    SIGNAL.bump();
    true
}

/// Processes that currently have network endpoints: (pid, friendly name, exe path), busiest
/// first — for the game-server picker. Uses the last Apps sample when there is one, else
/// reads the tables now (blocking, a few ms).
pub fn processes() -> Vec<(u32, String, String)> {
    let mut by: HashMap<u32, usize> = HashMap::new();
    for c in conns::tcp().iter().filter(|c| c.state == ESTABLISHED).chain(conns::udp().iter()) {
        if c.pid > 4 {
            *by.entry(c.pid).or_default() += 1;
        }
    }
    let names = conns::process_names();
    let mut v: Vec<(u32, usize)> = by.into_iter().collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    v.into_iter()
        .take(40)
        .map(|(pid, _)| {
            let file = names.get(&pid).cloned().unwrap_or_default();
            let exe = kinora_shell_core::shell::exe_of(pid);
            let name = conns::friendly_name(&exe, &file);
            (pid, name, exe)
        })
        .collect()
}

/// Remote TCP endpoints (established, not loopback) and the number of bound UDP endpoints of a
/// process — what can be learnt about the game server it talks to. Blocking, a few ms.
pub fn endpoints_of(pid: u32) -> (Vec<std::net::SocketAddr>, usize) {
    let mut tcp: Vec<std::net::SocketAddr> = conns::tcp()
        .into_iter()
        .filter(|c| c.pid == pid && c.state == ESTABLISHED)
        .filter_map(|c| c.remote)
        .filter(|r| !conns::is_loopback(&r.ip()))
        .collect();
    tcp.sort();
    tcp.dedup();
    let udp = conns::udp().into_iter().filter(|c| c.pid == pid).count();
    (tcp, udp)
}
