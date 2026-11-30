//! A change counter the GPUI view can `await` (same pattern as `kinora_clean::signal`).
//!
//! ```ignore
//! let mut seen = kinora_net::SIGNAL.generation();
//! loop {
//!     seen = kinora_net::SIGNAL.changed(seen).await;
//!     // re-render…
//! }
//! ```

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll, Waker};

use parking_lot::Mutex;

/// Bumped whenever any network state changes (samples, speed test progress, DNS results, …).
pub static SIGNAL: Signal = Signal::new();

/// Change counter + wakers.
pub struct Signal {
    gen: AtomicU64,
    wakers: Mutex<Vec<Waker>>,
}

impl Signal {
    /// New signal (usable in a `static`).
    pub const fn new() -> Signal {
        Signal { gen: AtomicU64::new(0), wakers: Mutex::new(Vec::new()) }
    }
    /// Current generation.
    pub fn generation(&self) -> u64 {
        self.gen.load(Ordering::SeqCst)
    }
    /// Something changed: bump and wake every waiter.
    pub fn bump(&self) {
        self.gen.fetch_add(1, Ordering::SeqCst);
        let w = std::mem::take(&mut *self.wakers.lock());
        for w in w {
            w.wake();
        }
    }
    /// Resolves (with the new generation) once the generation differs from `since`.
    pub fn changed(&'static self, since: u64) -> Changed {
        Changed { sig: self, since }
    }
}

impl Default for Signal {
    fn default() -> Self {
        Signal::new()
    }
}

/// Future returned by [`Signal::changed`].
pub struct Changed {
    sig: &'static Signal,
    since: u64,
}

impl Future for Changed {
    type Output = u64;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u64> {
        let g = self.sig.generation();
        if g != self.since {
            return Poll::Ready(g);
        }
        let mut w = self.sig.wakers.lock();
        let g = self.sig.generation();
        if g != self.since {
            return Poll::Ready(g);
        }
        if !w.iter().any(|x| x.will_wake(cx.waker())) {
            w.push(cx.waker().clone());
        }
        Poll::Pending
    }
}
