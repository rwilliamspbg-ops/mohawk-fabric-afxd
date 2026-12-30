//! Counters for the pure-Rust scaffold.
//!
//! These are application-level counters, not AF_XDP/kernel statistics. They are
//! intentionally plain fields so tests and a future supervisor can aggregate
//! them without a metrics dependency. No counter here claims packet counts,
//! throughput, or zero-copy behaviour.

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Metrics {
    pub frames_decoded: u64,
    pub frame_bytes: u64,
    pub frame_errors: u64,

    pub chunks_accepted: u64,
    pub chunks_duplicate: u64,
    pub reassembly_completed: u64,
    pub reassembly_errors: u64,
    pub reassembly_timeouts: u64,

    pub requests_started: u64,
    pub requests_completed: u64,
    pub requests_failed: u64,
    pub notifications_received: u64,
    pub duplicates_served: u64,
    pub duplicates_in_flight: u64,
    pub dedup_evictions: u64,

    pub sessions_started: u64,
    pub sessions_closed: u64,
    pub handshake_failures: u64,
    pub timeouts: u64,

    pub inflight_peak: usize,
}

impl Metrics {
    pub fn note_inflight_peak(&mut self, inflight: usize) {
        if inflight > self.inflight_peak {
            self.inflight_peak = inflight;
        }
    }
}
