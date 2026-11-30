//! Global download speed limit: one token bucket shared by every connection of every
//! download. A connection takes the bytes it just read; when the bucket is in debt it sleeps
//! until the debt is paid. The bucket holds at most a quarter second of tokens, so the rate
//! stays smooth instead of bursting.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// Token bucket (`rate` bytes per second, 0 = unlimited).
pub struct Limiter {
    rate: AtomicU64,
    state: Mutex<(f64, Instant)>,
}

impl Default for Limiter {
    fn default() -> Self {
        Limiter::new(0)
    }
}

impl Limiter {
    /// New limiter.
    pub fn new(rate: u64) -> Limiter {
        Limiter { rate: AtomicU64::new(rate), state: Mutex::new((0.0, Instant::now())) }
    }

    /// Bytes per second (0 = unlimited).
    pub fn rate(&self) -> u64 {
        self.rate.load(Ordering::Relaxed)
    }

    /// Change the rate (takes effect at once, also for sleeping connections).
    pub fn set_rate(&self, rate: u64) {
        if self.rate.swap(rate, Ordering::Relaxed) != rate {
            *self.state.lock() = (0.0, Instant::now());
        }
    }

    /// Read buffer size that keeps the limited rate smooth (4–64 KiB).
    pub fn chunk(&self) -> usize {
        match self.rate() {
            0 => 64 * 1024,
            r => ((r / 8) as usize).clamp(4 * 1024, 64 * 1024),
        }
    }

    /// Account `n` bytes at time `now`; returns how long the caller must wait.
    pub fn take_at(&self, n: usize, now: Instant) -> Duration {
        let rate = self.rate();
        if rate == 0 {
            return Duration::ZERO;
        }
        let rate = rate as f64;
        let mut st = self.state.lock();
        let dt = now.saturating_duration_since(st.1).as_secs_f64();
        st.1 = now.max(st.1);
        let cap = (rate / 4.0).max(16.0 * 1024.0);
        st.0 = (st.0 + dt * rate).min(cap) - n as f64;
        if st.0 >= 0.0 {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(-st.0 / rate)
        }
    }

    /// Account `n` bytes and sleep while over the limit; returns early when `stop()` says so or
    /// the limit is lifted.
    pub fn take(&self, n: usize, stop: &dyn Fn() -> bool) {
        let wait = self.take_at(n, Instant::now());
        if wait.is_zero() {
            return;
        }
        let until = Instant::now() + wait;
        loop {
            let now = Instant::now();
            if now >= until || stop() || self.rate() == 0 {
                return;
            }
            std::thread::sleep((until - now).min(Duration::from_millis(100)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlimited_never_waits() {
        let l = Limiter::new(0);
        assert_eq!(l.take_at(10_000_000, Instant::now()), Duration::ZERO);
        assert_eq!(l.chunk(), 64 * 1024);
    }

    #[test]
    fn debt_turns_into_wait_and_refills_over_time() {
        let l = Limiter::new(100_000); // 100 KB/s
        let t0 = Instant::now();
        // the bucket starts empty: 50 KB costs half a second
        let w = l.take_at(50_000, t0);
        assert!((w.as_secs_f64() - 0.5).abs() < 0.01, "{w:?}");
        // half a second later the debt is paid; another 25 KB costs 0.25 s
        let w = l.take_at(25_000, t0 + Duration::from_millis(500));
        assert!((w.as_secs_f64() - 0.25).abs() < 0.01, "{w:?}");
        // a long idle time only refills a quarter second (25 KB)
        let w = l.take_at(25_000, t0 + Duration::from_secs(60));
        assert_eq!(w, Duration::ZERO);
        let w = l.take_at(10_000, t0 + Duration::from_secs(60));
        assert!((w.as_secs_f64() - 0.1).abs() < 0.01, "{w:?}");
    }

    #[test]
    fn average_rate_matches_limit() {
        let l = Limiter::new(1_000_000);
        let t0 = Instant::now();
        let mut t = t0;
        for _ in 0..100 {
            t += l.take_at(64 * 1024, t);
        }
        let secs = (t - t0).as_secs_f64();
        let rate = 100.0 * 64.0 * 1024.0 / secs;
        assert!((rate - 1_000_000.0).abs() / 1_000_000.0 < 0.05, "{rate}");
        assert_eq!(l.chunk(), 64 * 1024);
        l.set_rate(40_000);
        assert_eq!(l.chunk(), 5000);
    }
}
