//! Game ping: ICMP echo (`IcmpSendEcho2`, no admin needed) with a TCP-connect fallback for hosts
//! that drop ICMP, built-in targets, live series and statistics.
//!
//! Riot does not publish Valorant game-server addresses. The regional targets are AWS endpoints
//! (`dynamodb.<region>.amazonaws.com`, which resolve in every region) in the cities where Riot
//! runs servers: a good *approximation* of the network path, labelled as such in the UI.

use std::collections::VecDeque;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::Win32::NetworkManagement::IpHelper::{IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho2, ICMP_ECHO_REPLY};

use kinora_shell_core::settings;

use crate::sys::Lease;
use crate::SIGNAL;

/// Target group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Riot / Valorant regions (approximate, via AWS).
    Riot,
    /// Reference hosts (Cloudflare, Google, your router).
    Reference,
    /// Added by the user.
    Custom,
}

/// A ping target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// Stable id (`"aws-eu-central-1"`, `"cf"`, `"gateway"`, `"custom:<host>"`).
    pub id: String,
    /// English label (translate with `tr`; custom: the host itself).
    pub label: String,
    /// Host name or IP.
    pub host: String,
    /// Group.
    pub group: Group,
}

/// Built-in regional targets: (AWS region, English label).
pub const REGIONS: &[(&str, &str)] = &[
    ("eu-central-1", "Frankfurt (Europe)"),
    ("eu-west-3", "Paris (Europe)"),
    ("eu-west-2", "London (Europe)"),
    ("eu-north-1", "Stockholm (Europe)"),
    ("eu-south-2", "Madrid (Europe)"),
    ("me-central-1", "UAE (Middle East)"),
    ("il-central-1", "Tel Aviv (Middle East)"),
    ("ap-south-1", "Mumbai (Asia)"),
    ("ap-southeast-1", "Singapore (Asia)"),
    ("ap-east-1", "Hong Kong (Asia)"),
    ("ap-northeast-1", "Tokyo (Asia)"),
    ("ap-northeast-2", "Seoul (Korea)"),
    ("ap-southeast-2", "Sydney (Oceania)"),
    ("us-east-1", "Virginia (North America East)"),
    ("us-east-2", "Ohio (North America Central)"),
    ("us-west-1", "California (North America West)"),
    ("us-west-2", "Oregon (North America West)"),
    ("sa-east-1", "São Paulo (Brazil)"),
];

/// Settings key: selected target ids (list) for the Game ping tab.
pub const KEY_SELECTED: &str = "net.pingTargets";
/// Settings key: custom hosts (list).
pub const KEY_CUSTOM: &str = "net.pingCustom";

/// Every target: regions, references, custom hosts.
pub fn targets() -> Vec<Target> {
    let mut v: Vec<Target> = REGIONS
        .iter()
        .map(|(r, l)| Target { id: format!("aws-{r}"), label: (*l).into(), host: format!("dynamodb.{r}.amazonaws.com"), group: Group::Riot })
        .collect();
    v.push(Target { id: "cf".into(), label: "Cloudflare (1.1.1.1)".into(), host: "1.1.1.1".into(), group: Group::Reference });
    v.push(Target { id: "google".into(), label: "Google (8.8.8.8)".into(), host: "8.8.8.8".into(), group: Group::Reference });
    v.push(Target { id: "gateway".into(), label: "Your router".into(), host: String::new(), group: Group::Reference });
    for h in settings::get_list(KEY_CUSTOM) {
        v.push(Target { id: format!("custom:{h}"), label: h.clone(), host: h, group: Group::Custom });
    }
    v
}

/// Target by id (`"gateway"` resolves to the active adapter's gateway).
pub fn target(id: &str) -> Option<Target> {
    let mut t = targets().into_iter().find(|t| t.id == id)?;
    if t.id == "gateway" {
        let l = crate::adapters::list();
        t.host = crate::adapters::active(&l).and_then(|i| l[i].gateways.iter().find(|g| !g.contains(':')).or(l[i].gateways.first()).cloned())?;
    }
    Some(t)
}

/// Selected target ids (Game ping tab).
pub fn selected() -> Vec<String> {
    if !settings::has(KEY_SELECTED) {
        return vec!["aws-eu-central-1".into(), "cf".into()];
    }
    settings::get_list(KEY_SELECTED)
}

/// Select / unselect a target (at most 6 at a time).
pub fn toggle(id: &str) {
    let mut s = selected();
    if let Some(i) = s.iter().position(|x| x == id) {
        s.remove(i);
    } else {
        if s.len() >= 6 {
            s.remove(0);
        }
        s.push(id.to_owned());
    }
    settings::set_list(KEY_SELECTED, &s);
    SIGNAL.bump();
}

/// Validate a host typed by the user (name or IP).
pub fn valid_host(h: &str) -> bool {
    let h = h.trim();
    !h.is_empty()
        && h.len() <= 253
        && (h.parse::<IpAddr>().is_ok() || h.split('.').all(|p| !p.is_empty() && p.len() <= 63 && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') && !p.starts_with('-')))
}

/// Add a custom host and select it. False when the host is not valid.
pub fn add_custom(host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    if !valid_host(&h) {
        return false;
    }
    let mut c = settings::get_list(KEY_CUSTOM);
    if !c.contains(&h) {
        c.push(h.clone());
        if c.len() > 12 {
            c.remove(0);
        }
        settings::set_list(KEY_CUSTOM, &c);
    }
    let id = format!("custom:{h}");
    if !selected().contains(&id) {
        toggle(&id);
    }
    true
}

/// Remove a custom host.
pub fn remove_custom(host: &str) {
    let c: Vec<String> = settings::get_list(KEY_CUSTOM).into_iter().filter(|x| x != host).collect();
    settings::set_list(KEY_CUSTOM, &c);
    let id = format!("custom:{host}");
    let s: Vec<String> = selected().into_iter().filter(|x| *x != id).collect();
    settings::set_list(KEY_SELECTED, &s);
    SIGNAL.bump();
}

// ---- probing ------------------------------------------------------------------------------------

/// One ICMP echo to an IPv4 address; round trip in ms.
pub fn icmp(addr: std::net::Ipv4Addr, timeout_ms: u32) -> Option<f32> {
    const DATA: [u8; 32] = *b"Kinora ping abcdefghijklmnopqrst";
    let mut reply = vec![0u64; (std::mem::size_of::<ICMP_ECHO_REPLY>() + DATA.len() + 8 + 64).div_ceil(8)];
    unsafe {
        let h = IcmpCreateFile().ok()?;
        let t0 = Instant::now();
        let n = IcmpSendEcho2(
            h,
            None,
            None,
            None,
            u32::from_ne_bytes(addr.octets()),
            DATA.as_ptr() as *const _,
            DATA.len() as u16,
            None,
            reply.as_mut_ptr() as *mut _,
            (reply.len() * 8) as u32,
            timeout_ms,
        );
        let el = t0.elapsed().as_secs_f32() * 1000.0;
        let _ = IcmpCloseHandle(h);
        if n == 0 {
            return None;
        }
        let r = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
        if r.Status != 0 {
            return None;
        }
        // RoundTripTime is whole ms; below 2 ms the wall clock is more precise.
        Some(if r.RoundTripTime < 2 { el.min(2.0) } else { r.RoundTripTime as f32 })
    }
}

/// TCP connect time to `addr:443` in ms (for hosts that drop ICMP).
pub fn tcp(addr: IpAddr, timeout_ms: u32) -> Option<f32> {
    let t0 = Instant::now();
    let s = TcpStream::connect_timeout(&SocketAddr::new(addr, 443), Duration::from_millis(timeout_ms as u64)).ok()?;
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    drop(s);
    Some(ms)
}

/// Resolve a host (IPv4 preferred).
pub fn resolve(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    let addrs: Vec<SocketAddr> = (host, 443).to_socket_addrs().ok()?.collect();
    addrs.iter().find(|a| a.is_ipv4()).or(addrs.first()).map(|a| a.ip())
}

/// A host being pinged: resolves lazily, falls back to TCP when ICMP never answers.
#[derive(Clone, Debug, Default)]
pub struct Pinger {
    /// Host.
    pub host: String,
    /// Resolved address.
    pub addr: Option<IpAddr>,
    /// Using the TCP fallback.
    pub tcp: bool,
    icmp_ok: bool,
    misses: u32,
    next_resolve: Option<Instant>,
}

impl Pinger {
    /// New pinger for `host`.
    pub fn new(host: &str) -> Pinger {
        Pinger { host: host.to_owned(), ..Default::default() }
    }

    /// One probe (blocking up to ~`timeout_ms`, twice that while probing the fallback).
    /// `Err(())` when the host does not resolve.
    #[allow(clippy::result_unit_err)]
    pub fn once(&mut self, timeout_ms: u32) -> Result<Option<f32>, ()> {
        if self.addr.is_none() {
            if self.next_resolve.map(|t| Instant::now() < t).unwrap_or(false) {
                return Err(());
            }
            self.addr = resolve(&self.host);
            if self.addr.is_none() {
                self.next_resolve = Some(Instant::now() + Duration::from_secs(10));
                return Err(());
            }
            self.tcp = matches!(self.addr, Some(IpAddr::V6(_)));
        }
        let addr = self.addr.ok_or(())?;
        if self.tcp {
            return Ok(tcp(addr, timeout_ms));
        }
        let IpAddr::V4(v4) = addr else { return Ok(None) };
        let r = icmp(v4, timeout_ms);
        if r.is_some() {
            self.icmp_ok = true;
            self.misses = 0;
            return Ok(r);
        }
        self.misses += 1;
        if !self.icmp_ok && self.misses >= 3 {
            if let Some(t) = tcp(addr, timeout_ms) {
                self.tcp = true;
                return Ok(Some(t));
            }
        }
        Ok(None)
    }
}

// ---- statistics -----------------------------------------------------------------------------------

/// Statistics of a series.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    /// Probes sent.
    pub sent: usize,
    /// Answers.
    pub received: usize,
    /// Average ms.
    pub avg: f32,
    /// Minimum ms.
    pub min: f32,
    /// Maximum ms.
    pub max: f32,
    /// Mean difference of consecutive answers, ms.
    pub jitter: f32,
    /// Lost probes, percent.
    pub loss: f32,
    /// Latest answer.
    pub last: Option<f32>,
}

/// Statistics over samples (`None` = lost).
pub fn stats<'a>(samples: impl IntoIterator<Item = &'a Option<f32>>) -> Stats {
    let mut s = Stats { min: f32::MAX, ..Default::default() };
    let mut sum = 0.0f32;
    let mut prev: Option<f32> = None;
    let mut jsum = 0.0f32;
    let mut jn = 0usize;
    for v in samples {
        s.sent += 1;
        s.last = *v;
        if let Some(x) = *v {
            s.received += 1;
            sum += x;
            s.min = s.min.min(x);
            s.max = s.max.max(x);
            if let Some(p) = prev {
                jsum += (x - p).abs();
                jn += 1;
            }
            prev = Some(x);
        }
    }
    if s.received > 0 {
        s.avg = sum / s.received as f32;
    } else {
        s.min = 0.0;
    }
    if jn > 0 {
        s.jitter = jsum / jn as f32;
    }
    if s.sent > 0 {
        s.loss = (s.sent - s.received) as f32 * 100.0 / s.sent as f32;
    }
    s
}

// ---- live series (Game ping tab) ------------------------------------------------------------------

/// Samples kept per series (2 minutes at one per second).
pub const HISTORY: usize = 120;

/// One live series.
#[derive(Clone, Debug)]
pub struct Series {
    /// Target.
    pub target: Target,
    /// Prober (address, method).
    pub pinger: Pinger,
    /// Samples, oldest first (`None` = lost).
    pub samples: VecDeque<Option<f32>>,
    /// The host does not resolve.
    pub unresolved: bool,
}

impl Series {
    /// Statistics.
    pub fn stats(&self) -> Stats {
        stats(&self.samples)
    }
}

static SERIES: LazyLock<Mutex<Vec<Series>>> = LazyLock::new(|| Mutex::new(Vec::new()));
static LEASE: Lease = Lease::new();

/// Current series (selected targets).
pub fn series() -> Vec<Series> {
    SERIES.lock().clone()
}

/// Forget the samples (keeps the targets).
pub fn reset() {
    for s in SERIES.lock().iter_mut() {
        s.samples.clear();
    }
    SIGNAL.bump();
}

/// Keep pinging (call while the Game ping tab is drawn): one probe per selected target per second.
pub fn keep() {
    LEASE.keep("kinora-net-ping", Duration::from_secs(1), tick, || {});
}

fn tick() -> bool {
    // sync the series with the selection
    let sel = selected();
    {
        let mut v = SERIES.lock();
        v.retain(|s| sel.contains(&s.target.id));
        for id in &sel {
            if !v.iter().any(|s| &s.target.id == id) {
                if let Some(t) = target(id) {
                    let p = Pinger::new(&t.host);
                    v.push(Series { target: t, pinger: p, samples: VecDeque::new(), unresolved: false });
                }
            }
        }
        v.sort_by_key(|s| sel.iter().position(|x| *x == s.target.id));
    }
    let mut pingers: Vec<(String, Pinger)> = SERIES.lock().iter().map(|s| (s.target.id.clone(), s.pinger.clone())).collect();
    let results: Vec<(String, Pinger, Result<Option<f32>, ()>)> = std::thread::scope(|sc| {
        let hs: Vec<_> = pingers
            .drain(..)
            .map(|(id, mut p)| {
                sc.spawn(move || {
                    let r = p.once(900);
                    (id, p, r)
                })
            })
            .collect();
        hs.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    {
        let mut v = SERIES.lock();
        for (id, p, r) in results {
            if let Some(s) = v.iter_mut().find(|s| s.target.id == id) {
                s.pinger = p;
                match r {
                    Err(()) => s.unresolved = true,
                    Ok(x) => {
                        s.unresolved = false;
                        if s.samples.len() >= HISTORY {
                            s.samples.pop_front();
                        }
                        s.samples.push_back(x);
                    }
                }
            }
        }
    }
    SIGNAL.bump();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics() {
        let v = [Some(10.0), None, Some(14.0), Some(12.0)];
        let s = stats(&v);
        assert_eq!((s.sent, s.received), (4, 3));
        assert_eq!(s.avg, 12.0);
        assert_eq!((s.min, s.max), (10.0, 14.0));
        assert_eq!(s.jitter, 3.0);
        assert_eq!(s.loss, 25.0);
        assert_eq!(s.last, Some(12.0));
        let e = stats(&[None, None]);
        assert_eq!((e.loss, e.min, e.avg), (100.0, 0.0, 0.0));
    }

    #[test]
    fn hosts() {
        assert!(valid_host("dynamodb.eu-central-1.amazonaws.com"));
        assert!(valid_host("1.1.1.1"));
        assert!(valid_host("2606:4700::1111"));
        assert!(!valid_host(""));
        assert!(!valid_host("bad host"));
        assert!(!valid_host("a..b"));
        assert!(!valid_host("-x.com"));
    }

    #[test]
    fn region_targets() {
        let t: Vec<Target> = REGIONS.iter().map(|(r, l)| Target { id: format!("aws-{r}"), label: (*l).into(), host: format!("dynamodb.{r}.amazonaws.com"), group: Group::Riot }).collect();
        assert!(t.iter().all(|t| t.host.ends_with(".amazonaws.com")));
        assert!(REGIONS.iter().any(|(r, _)| *r == "eu-central-1"));
    }

    #[test]
    fn loopback_icmp() {
        // Loopback echo needs no network and changes nothing.
        let r = icmp(std::net::Ipv4Addr::LOCALHOST, 1000);
        assert!(r.is_some());
    }
}
