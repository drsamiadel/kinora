//! Overview tab: adapters, the active one, public IP (fetched only when asked) and a live
//! throughput graph (interface byte-counter deltas, sampled once a second while the view is open).

use std::collections::VecDeque;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::adapters::{self, Adapter};
use crate::sys::{self, Lease};
use crate::SIGNAL;

/// Seconds of throughput history kept for the graph.
pub const HISTORY: usize = 90;

/// Public IP lookup state.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum PublicIp {
    /// Not fetched (privacy: only on demand).
    #[default]
    Idle,
    /// Request running.
    Loading,
    /// Done.
    Ok {
        /// Public IP address.
        ip: String,
        /// Country code (Cloudflare's guess).
        loc: String,
        /// Cloudflare data center (IATA code).
        colo: String,
    },
    /// Failed (English message).
    Failed(String),
}

/// Snapshot for the view.
#[derive(Clone, Debug, Default)]
pub struct Overview {
    /// All adapters.
    pub adapters: Vec<Adapter>,
    /// Index of the active one in `adapters`.
    pub active: Option<usize>,
    /// Public IP.
    pub public_ip: PublicIp,
    /// Download rate history, bits/s (oldest first).
    pub down: VecDeque<f64>,
    /// Upload rate history, bits/s.
    pub up: VecDeque<f64>,
    /// Bytes received / sent since the view opened.
    pub session: (u64, u64),
}

impl Overview {
    /// The active adapter.
    pub fn active_adapter(&self) -> Option<&Adapter> {
        self.active.and_then(|i| self.adapters.get(i))
    }
}

struct Inner {
    ov: Overview,
    last: Option<(u32, u64, u64, Instant)>,
    ticks: u32,
}

static STATE: LazyLock<Mutex<Inner>> = LazyLock::new(|| Mutex::new(Inner { ov: Overview::default(), last: None, ticks: 0 }));
static LEASE: Lease = Lease::new();

/// Current snapshot.
pub fn snapshot() -> Overview {
    STATE.lock().ov.clone()
}

/// Keep the sampler running (call while the Overview tab is drawn).
pub fn keep() {
    LEASE.keep("kinora-net-overview", Duration::from_secs(1), tick, || {
        let mut s = STATE.lock();
        s.last = None;
        s.ticks = 0;
    });
}

fn tick() -> bool {
    let refresh = {
        let s = STATE.lock();
        s.ticks.is_multiple_of(10) || s.ov.adapters.is_empty()
    };
    if refresh {
        let list = adapters::list();
        let active = adapters::active(&list);
        let mut s = STATE.lock();
        s.ov.adapters = list;
        s.ov.active = active;
    }
    let idx = {
        let s = STATE.lock();
        s.ov.active_adapter().map(|a| a.index)
    };
    let counters = idx.and_then(|i| adapters::counters(i).map(|c| (i, c)));
    let now = Instant::now();
    let mut s = STATE.lock();
    s.ticks = s.ticks.wrapping_add(1);
    match counters {
        Some((i, (rx, tx))) => {
            if let Some((li, lrx, ltx, lt)) = s.last {
                if li == i {
                    let dt = now.duration_since(lt).as_secs_f64().max(0.2);
                    let (drx, dtx) = (rx.saturating_sub(lrx), tx.saturating_sub(ltx));
                    push(&mut s.ov.down, drx as f64 * 8.0 / dt);
                    push(&mut s.ov.up, dtx as f64 * 8.0 / dt);
                    s.ov.session.0 += drx;
                    s.ov.session.1 += dtx;
                }
            }
            s.last = Some((i, rx, tx, now));
        }
        None => s.last = None,
    }
    drop(s);
    SIGNAL.bump();
    true
}

fn push(q: &mut VecDeque<f64>, v: f64) {
    if q.len() >= HISTORY {
        q.pop_front();
    }
    q.push_back(v);
}

/// Refresh the adapter list at the next tick.
pub fn refresh() {
    STATE.lock().ticks = 0;
}

/// Look up the public IP (one HTTPS request to Cloudflare's `/cdn-cgi/trace`). Any thread.
pub fn fetch_public_ip() {
    {
        let mut s = STATE.lock();
        if s.ov.public_ip == PublicIp::Loading {
            return;
        }
        s.ov.public_ip = PublicIp::Loading;
    }
    SIGNAL.bump();
    sys::worker("kinora-net-publicip", || {
        let r = match crate::speedtest::get_text("https://www.cloudflare.com/cdn-cgi/trace") {
            Ok(body) => parse_trace(&body).unwrap_or_else(|| PublicIp::Failed("Unexpected answer".into())),
            Err(_) => PublicIp::Failed("Could not reach the internet".into()),
        };
        STATE.lock().ov.public_ip = r;
        SIGNAL.bump();
    });
}

/// Parse a `/cdn-cgi/trace` body (`key=value` lines).
pub fn parse_trace(body: &str) -> Option<PublicIp> {
    let get = |k: &str| body.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).map(|s| s.trim().to_owned());
    let ip = get("ip").filter(|s| s.parse::<std::net::IpAddr>().is_ok())?;
    Some(PublicIp::Ok { ip, loc: get("loc").unwrap_or_default(), colo: get("colo").unwrap_or_default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace() {
        let b = "fl=1\nh=www.cloudflare.com\nip=203.0.113.9\nts=1\ncolo=FRA\nloc=DE\n";
        assert_eq!(parse_trace(b), Some(PublicIp::Ok { ip: "203.0.113.9".into(), loc: "DE".into(), colo: "FRA".into() }));
        assert_eq!(parse_trace("ip=nonsense\n"), None);
    }
}
