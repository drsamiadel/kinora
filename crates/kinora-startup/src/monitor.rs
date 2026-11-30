//! The sampling worker behind "What's slowing my PC". It exists only while the view does
//! ([`Monitor`] stops it on drop), runs in background mode, samples every 1.5 s, and pauses by
//! itself when the view has not been drawn for a few seconds (hub showing another tool, window
//! hidden): [`Monitor::seen`] — called from `render` — wakes it again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::{Condvar, Mutex};

use crate::procs::{Sampler, Snapshot};
use crate::signal::Signal;
use crate::util::Background;

/// Bumped after every sample.
pub static SIGNAL: Signal = Signal::new();

/// Refresh interval.
pub const INTERVAL: Duration = Duration::from_millis(1500);
const IDLE_AFTER: Duration = Duration::from_secs(4);

struct Shared {
    snap: Mutex<Arc<Snapshot>>,
    seen: Mutex<Instant>,
    wake: Condvar,
    stop: AtomicBool,
}

/// Handle owned by the view.
pub struct Monitor {
    sh: Arc<Shared>,
}

impl Monitor {
    /// Start sampling (`gpu`: per-app GPU figures).
    pub fn start(gpu: bool) -> Monitor {
        let sh = Arc::new(Shared { snap: Mutex::new(Arc::new(Snapshot::default())), seen: Mutex::new(Instant::now()), wake: Condvar::new(), stop: AtomicBool::new(false) });
        let s2 = sh.clone();
        let _ = std::thread::Builder::new().name("kinora-procs".into()).spawn(move || worker(s2, gpu));
        Monitor { sh }
    }

    /// Latest sample.
    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.sh.snap.lock().clone()
    }

    /// The view was drawn: keep (or start again) sampling.
    pub fn seen(&self) {
        let mut s = self.sh.seen.lock();
        let was_idle = s.elapsed() > IDLE_AFTER;
        *s = Instant::now();
        if was_idle {
            self.sh.wake.notify_all();
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::SeqCst);
        let _g = self.sh.seen.lock();
        self.sh.wake.notify_all();
    }
}

fn worker(sh: Arc<Shared>, gpu: bool) {
    let _bg = Background::enter();
    let mut sampler = Sampler::new(gpu);
    let mut first = true;
    while !sh.stop.load(Ordering::SeqCst) {
        {
            let mut seen = sh.seen.lock();
            while seen.elapsed() > IDLE_AFTER && !sh.stop.load(Ordering::SeqCst) {
                sh.wake.wait(&mut seen);
                first = true; // counters are stale after a pause
            }
        }
        if sh.stop.load(Ordering::SeqCst) {
            break;
        }
        if first {
            sampler.sample(); // baseline
            first = false;
            sleep(&sh, Duration::from_millis(400));
        }
        let s = sampler.sample();
        *sh.snap.lock() = Arc::new(s);
        SIGNAL.bump();
        sleep(&sh, INTERVAL);
    }
}

fn sleep(sh: &Shared, d: Duration) {
    let mut g = sh.seen.lock();
    if !sh.stop.load(Ordering::SeqCst) {
        sh.wake.wait_for(&mut g, d);
    }
}
