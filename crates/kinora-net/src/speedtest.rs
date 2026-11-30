//! Speed test against Cloudflare (`speed.cloudflare.com`): latency + jitter (20 tiny requests),
//! download (6 streams, ~4.5 s) and upload (4 streams, ~4 s), about 10 s in all. Results are
//! kept in `<data_dir>/net-speedtest.json` (last 50).

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::sys;
use crate::SIGNAL;

const BASE: &str = "https://speed.cloudflare.com";
const DOWN_STREAMS: usize = 6;
const UP_STREAMS: usize = 4;
const DOWN_SECS: f64 = 4.5;
const UP_SECS: f64 = 4.0;
const PINGS: usize = 20;
const HISTORY_MAX: usize = 50;
/// Measurement ignores the first part of each phase (TCP slow start).
const WARMUP: f64 = 0.8;

static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(20)))
        .max_idle_connections_per_host(8)
        .http_status_as_error(true)
        .user_agent(concat!("Kinora/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
});

/// Small HTTPS GET returning the body as text (≤ 64 KB). Worker threads only.
pub fn get_text(url: &str) -> Result<String, String> {
    let mut r = AGENT.get(url).call().map_err(|e| e.to_string())?;
    r.body_mut().with_config().limit(64 * 1024).read_to_string().map_err(|e| e.to_string())
}

/// One finished test.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SpeedResult {
    /// Unix time (s).
    pub time: i64,
    /// Download, Mbit/s.
    pub down: f64,
    /// Upload, Mbit/s.
    pub up: f64,
    /// Idle latency, ms (median).
    pub latency: f64,
    /// Jitter, ms (mean difference of consecutive samples).
    pub jitter: f64,
    /// Cloudflare data center that answered (IATA code).
    #[serde(default)]
    pub colo: String,
    /// Adapter used ("Wi-Fi").
    #[serde(default)]
    pub adapter: String,
}

/// Test phase.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    /// Not running.
    #[default]
    Idle,
    /// Measuring latency.
    Latency,
    /// Measuring download.
    Download,
    /// Measuring upload.
    Upload,
}

impl Phase {
    /// English label (translate with `tr`).
    pub fn label(self) -> &'static str {
        match self {
            Phase::Idle => "",
            Phase::Latency => "Measuring latency…",
            Phase::Download => "Measuring download…",
            Phase::Upload => "Measuring upload…",
        }
    }
}

/// Snapshot for the view.
#[derive(Clone, Debug, Default)]
pub struct SpeedState {
    /// Current phase.
    pub phase: Phase,
    /// 0..1 over the whole test.
    pub progress: f32,
    /// Live value of the current phase (Mbit/s, or ms while measuring latency).
    pub live: f64,
    /// Partial / final result of the current or last run.
    pub current: Option<SpeedResult>,
    /// English error of the last run.
    pub error: String,
    /// Past results, newest first.
    pub history: Vec<SpeedResult>,
    /// History loaded from disk.
    pub loaded: bool,
}

impl SpeedState {
    /// A test is running.
    pub fn running(&self) -> bool {
        self.phase != Phase::Idle
    }
}

static STATE: LazyLock<Mutex<SpeedState>> = LazyLock::new(|| Mutex::new(SpeedState::default()));
static CANCEL: AtomicBool = AtomicBool::new(false);

fn history_path() -> std::path::PathBuf {
    kinora_shell_core::util::data_dir().join("net-speedtest.json")
}

/// Current snapshot (loads the history the first time).
pub fn snapshot() -> SpeedState {
    let mut s = STATE.lock();
    if !s.loaded {
        s.loaded = true;
        s.history = std::fs::read_to_string(history_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    }
    s.clone()
}

/// Delete the stored history.
pub fn clear_history() {
    let mut s = STATE.lock();
    s.history.clear();
    s.loaded = true;
    let _ = std::fs::remove_file(history_path());
    drop(s);
    SIGNAL.bump();
}

/// Stop a running test.
pub fn cancel() {
    CANCEL.store(true, Ordering::SeqCst);
}

fn set(f: impl FnOnce(&mut SpeedState)) {
    f(&mut STATE.lock());
    SIGNAL.bump();
}

fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

/// Start a test (no-op while one runs). `adapter`: name shown in the history.
pub fn start(adapter: String) {
    {
        let _ = snapshot();
        let mut s = STATE.lock();
        if s.running() {
            return;
        }
        s.phase = Phase::Latency;
        s.progress = 0.0;
        s.live = 0.0;
        s.error.clear();
        s.current = Some(SpeedResult { time: sys::unix_now(), adapter, ..Default::default() });
    }
    CANCEL.store(false, Ordering::SeqCst);
    SIGNAL.bump();
    let ok = std::thread::Builder::new().name("kinora-net-speedtest".into()).spawn(|| {
        if STATE.lock().current.as_ref().map(|c| c.adapter.is_empty()).unwrap_or(false) {
            let l = crate::adapters::list();
            let name = crate::adapters::active(&l).map(|i| l[i].name.clone()).unwrap_or_default();
            if let Some(c) = STATE.lock().current.as_mut() {
                c.adapter = name;
            }
        }
        let r = run();
        set(|s| {
            s.phase = Phase::Idle;
            match r {
                Ok(()) => {
                    s.progress = 1.0;
                    if let Some(c) = s.current.clone() {
                        s.history.insert(0, c);
                        s.history.truncate(HISTORY_MAX);
                        if let Ok(t) = serde_json::to_string_pretty(&s.history) {
                            let _ = kinora_shell_core::util::write_atomic(&history_path(), t.as_bytes());
                        }
                    }
                }
                Err(e) => {
                    s.error = e;
                    s.progress = 0.0;
                }
            }
        });
    });
    if ok.is_err() {
        set(|s| {
            s.phase = Phase::Idle;
            s.error = "Could not start".into();
        });
    }
}

fn run() -> Result<(), String> {
    // ---- latency ------------------------------------------------------------------------------
    let mut samples = Vec::new();
    let mut colo = String::new();
    for i in 0..PINGS {
        if cancelled() {
            return Err("Cancelled".into());
        }
        let t0 = Instant::now();
        let r = AGENT.get(format!("{BASE}/__down?bytes=0")).call();
        let dt = t0.elapsed().as_secs_f64() * 1000.0;
        match r {
            Ok(mut resp) => {
                if colo.is_empty() {
                    colo = resp.headers().get("colo").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                }
                let _ = resp.body_mut().read_to_vec();
                if i > 0 {
                    samples.push(dt); // the first one pays for TCP + TLS setup
                }
            }
            Err(_) if i < 3 => continue,
            Err(_) => {}
        }
        let lat = median(&samples);
        set(|s| {
            s.progress = 0.1 * (i + 1) as f32 / PINGS as f32;
            s.live = lat;
        });
    }
    if samples.len() < 3 {
        return Err("Could not reach the speed test server".into());
    }
    let (lat, jit) = (median(&samples), jitter(&samples));
    set(|s| {
        if let Some(c) = s.current.as_mut() {
            c.latency = lat;
            c.jitter = jit;
            c.colo = colo.clone();
        }
        s.phase = Phase::Download;
        s.live = 0.0;
    });

    // ---- download -----------------------------------------------------------------------------
    let down = measure(DOWN_STREAMS, DOWN_SECS, 0.1, 0.55, false)?;
    set(|s| {
        if let Some(c) = s.current.as_mut() {
            c.down = down;
        }
        s.phase = Phase::Upload;
        s.live = 0.0;
    });

    // ---- upload -------------------------------------------------------------------------------
    let up = measure(UP_STREAMS, UP_SECS, 0.65, 0.35, true)?;
    set(|s| {
        if let Some(c) = s.current.as_mut() {
            c.up = up;
        }
    });
    Ok(())
}

/// Run `streams` parallel transfers for `secs`; returns Mbit/s after the warm-up.
fn measure(streams: usize, secs: f64, p0: f32, span: f32, upload: bool) -> Result<f64, String> {
    let bytes = Arc::new(AtomicU64::new(0));
    let errors = Arc::new(AtomicU64::new(0));
    let t0 = Instant::now();
    let deadline = t0 + Duration::from_secs_f64(secs);
    let mut handles = Vec::new();
    for _ in 0..streams {
        let (b, e) = (bytes.clone(), errors.clone());
        handles.push(std::thread::spawn(move || {
            while Instant::now() < deadline && !cancelled() {
                let ok = if upload { upload_once(&b, deadline) } else { download_once(&b, deadline) };
                if !ok {
                    e.fetch_add(1, Ordering::SeqCst);
                    if e.load(Ordering::SeqCst) > (streams as u64) * 3 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }));
    }
    // sample progress while the streams run
    let mut warm: Option<(Instant, u64)> = None;
    let mut last = (t0, 0u64);
    let mut live = 0.0;
    while Instant::now() < deadline && !cancelled() {
        std::thread::sleep(Duration::from_millis(200));
        let now = Instant::now();
        let n = bytes.load(Ordering::SeqCst);
        let el = now.duration_since(t0).as_secs_f64();
        if warm.is_none() && el >= WARMUP {
            warm = Some((now, n));
        }
        let inst = (n - last.1) as f64 * 8.0 / now.duration_since(last.0).as_secs_f64().max(0.05) / 1e6;
        live = if live == 0.0 { inst } else { live * 0.7 + inst * 0.3 };
        last = (now, n);
        let frac = (el / secs).min(1.0) as f32;
        let shown = live;
        set(|s| {
            s.progress = p0 + span * frac;
            s.live = shown;
        });
    }
    for h in handles {
        let _ = h.join();
    }
    if cancelled() {
        return Err("Cancelled".into());
    }
    let end = (Instant::now(), bytes.load(Ordering::SeqCst));
    let (ws, wn) = warm.unwrap_or((t0, 0));
    let dt = end.0.duration_since(ws).as_secs_f64().max(0.1);
    let mbps = (end.1.saturating_sub(wn)) as f64 * 8.0 / dt / 1e6;
    if end.1 == 0 {
        return Err(if upload { "Upload failed".into() } else { "Download failed".into() });
    }
    Ok(mbps)
}

fn download_once(count: &AtomicU64, deadline: Instant) -> bool {
    let Ok(resp) = AGENT.get(format!("{BASE}/__down?bytes=25000000")).call() else { return false };
    let mut r = resp.into_body().into_reader();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if Instant::now() >= deadline || cancelled() {
            return true; // dropping the reader closes the connection
        }
        match r.read(&mut buf) {
            Ok(0) => return true,
            Ok(n) => {
                count.fetch_add(n as u64, Ordering::SeqCst);
            }
            Err(_) => return false,
        }
    }
}

/// Zero bytes that count themselves as they are handed to the connection and end at the deadline.
struct UpBody {
    left: u64,
    deadline: Instant,
    count: Arc<AtomicU64>,
}

impl Read for UpBody {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.left == 0 || Instant::now() >= self.deadline || cancelled() {
            return Ok(0);
        }
        let n = buf.len().min(self.left as usize).min(64 * 1024);
        buf[..n].fill(0);
        self.left -= n as u64;
        self.count.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }
}

fn upload_once(count: &Arc<AtomicU64>, deadline: Instant) -> bool {
    let body = UpBody { left: 25_000_000, deadline, count: count.clone() };
    match AGENT.post(format!("{BASE}/__up")).header("Content-Type", "application/octet-stream").send(ureq::SendBody::from_owned_reader(body)) {
        Ok(mut r) => {
            let _ = r.body_mut().read_to_vec();
            true
        }
        // A request cut at the deadline may fail; its bytes were still sent.
        Err(_) => Instant::now() >= deadline,
    }
}

/// Median of samples.
pub fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let m = s.len() / 2;
    if s.len().is_multiple_of(2) {
        (s[m - 1] + s[m]) / 2.0
    } else {
        s[m]
    }
}

/// Mean absolute difference of consecutive samples.
pub fn jitter(v: &[f64]) -> f64 {
    if v.len() < 2 {
        return 0.0;
    }
    v.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (v.len() - 1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats() {
        assert_eq!(median(&[3.0, 1.0, 2.0]), 2.0);
        assert_eq!(median(&[4.0, 1.0, 2.0, 3.0]), 2.5);
        assert_eq!(median(&[]), 0.0);
        assert_eq!(jitter(&[10.0, 12.0, 11.0]), 1.5);
        assert_eq!(jitter(&[10.0]), 0.0);
    }

    #[test]
    fn history_json() {
        let r = SpeedResult { time: 1, down: 100.5, up: 20.0, latency: 12.0, jitter: 1.0, colo: "FRA".into(), adapter: "Wi-Fi".into() };
        let t = serde_json::to_string(&vec![r.clone()]).unwrap();
        let back: Vec<SpeedResult> = serde_json::from_str(&t).unwrap();
        assert_eq!(back, vec![r]);
        // older files without the optional fields still load
        let old: Vec<SpeedResult> = serde_json::from_str(r#"[{"time":1,"down":1.0,"up":2.0,"latency":3.0,"jitter":0.5}]"#).unwrap();
        assert_eq!(old[0].colo, "");
    }
}
