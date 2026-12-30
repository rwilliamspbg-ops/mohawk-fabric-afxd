//! Clock abstraction so session and reassembly deadlines are deterministic in
//! tests. The system clock is the default for production wiring; the scaffold
//! itself never sleeps or polls in the background.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Source of monotonic time.
pub trait Clock: Clone {
    fn now(&self) -> Instant;
}

/// Wall/monotonic system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Manually advanced clock for deterministic tests. Clones share the offset,
/// so a test can advance the same clock a `Session`/`ChunkReassembler` holds.
/// The offset is stored in an atomic so the clock is `Send + Sync` and safe to
/// share with event-loop code; only one test driver advances it.
#[derive(Debug)]
pub struct ManualClock {
    start: Instant,
    offset_ns: Arc<AtomicU64>,
}

impl ManualClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            offset_ns: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Advance the clock without sleeping.
    pub fn advance(&mut self, duration: Duration) {
        let delta = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        let mut current = self.offset_ns.load(Ordering::Relaxed);
        loop {
            let next = current.saturating_add(delta);
            match self.offset_ns.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// Set the clock offset directly (useful for exact-boundary tests).
    pub fn set_offset(&mut self, duration: Duration) {
        let nanos = u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
        self.offset_ns.store(nanos, Ordering::Relaxed);
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for ManualClock {
    fn clone(&self) -> Self {
        Self {
            start: self.start,
            offset_ns: Arc::clone(&self.offset_ns),
        }
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + Duration::from_nanos(self.offset_ns.load(Ordering::Relaxed))
    }
}
