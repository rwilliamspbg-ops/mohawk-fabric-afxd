//! Process-wide counters exposed by the `metrics` RPC method.
//!
//! Counters are lock-free atomics. They are intentionally small and coarse: the
//! plugin is a transport, not a full observability stack.

use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::protocol::ApiInfo;

pub struct Stats {
    started_at: Instant,
    connections_accepted: AtomicU64,
    connections_active: AtomicU64,
    connections_closed: AtomicU64,
    connections_rejected: AtomicU64,
    requests_total: AtomicU64,
    responses_ok: AtomicU64,
    responses_error: AtomicU64,
    parse_errors: AtomicU64,
    invalid_requests: AtomicU64,
    oversized_frames: AtomicU64,
    timeouts: AtomicU64,
    notifications: AtomicU64,
    bytes_read: AtomicU64,
    bytes_written: AtomicU64,
}

impl Stats {
    pub fn new() -> Self {
        Self {
            started_at: Instant::now(),
            connections_accepted: AtomicU64::new(0),
            connections_active: AtomicU64::new(0),
            connections_closed: AtomicU64::new(0),
            connections_rejected: AtomicU64::new(0),
            requests_total: AtomicU64::new(0),
            responses_ok: AtomicU64::new(0),
            responses_error: AtomicU64::new(0),
            parse_errors: AtomicU64::new(0),
            invalid_requests: AtomicU64::new(0),
            oversized_frames: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            notifications: AtomicU64::new(0),
            bytes_read: AtomicU64::new(0),
            bytes_written: AtomicU64::new(0),
        }
    }

    pub fn connection_accepted(&self) {
        self.connections_accepted.fetch_add(1, Ordering::Relaxed);
    }

    pub fn connection_active(&self) {
        self.connections_active.fetch_add(1, Ordering::Relaxed);
    }

    pub fn connection_closed(&self) {
        self.connections_active.fetch_sub(1, Ordering::Relaxed);
        self.connections_closed.fetch_add(1, Ordering::Relaxed);
    }

    pub fn connection_rejected(&self) {
        self.connections_rejected.fetch_add(1, Ordering::Relaxed);
    }

    pub fn request(&self) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn response_ok(&self) {
        self.responses_ok.fetch_add(1, Ordering::Relaxed);
    }

    pub fn response_error(&self) {
        self.responses_error.fetch_add(1, Ordering::Relaxed);
    }

    pub fn parse_error(&self) {
        self.parse_errors.fetch_add(1, Ordering::Relaxed);
    }

    pub fn invalid_request(&self) {
        self.invalid_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn oversized(&self) {
        self.oversized_frames.fetch_add(1, Ordering::Relaxed);
    }

    pub fn timeout(&self) {
        self.timeouts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn notification(&self) {
        self.notifications.fetch_add(1, Ordering::Relaxed);
    }

    pub fn bytes_read(&self, n: usize) {
        self.bytes_read.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub fn bytes_written(&self, n: usize) {
        self.bytes_written.fetch_add(n as u64, Ordering::Relaxed);
    }

    pub fn snapshot(&self, api: &ApiInfo) -> Value {
        json!({
            "version": &api.version,
            "api_version": crate::protocol::API_VERSION,
            "active_transport": api.transport.as_str(),
            "auth": api.auth_str(),
            "uptime_secs": self.started_at.elapsed().as_secs(),
            "connections_accepted": self.connections_accepted.load(Ordering::Relaxed),
            "connections_active": self.connections_active.load(Ordering::Relaxed),
            "connections_closed": self.connections_closed.load(Ordering::Relaxed),
            "connections_rejected": self.connections_rejected.load(Ordering::Relaxed),
            "requests_total": self.requests_total.load(Ordering::Relaxed),
            "responses_ok": self.responses_ok.load(Ordering::Relaxed),
            "responses_error": self.responses_error.load(Ordering::Relaxed),
            "parse_errors": self.parse_errors.load(Ordering::Relaxed),
            "invalid_requests": self.invalid_requests.load(Ordering::Relaxed),
            "oversized_frames": self.oversized_frames.load(Ordering::Relaxed),
            "timeouts": self.timeouts.load(Ordering::Relaxed),
            "notifications": self.notifications.load(Ordering::Relaxed),
            "bytes_read": self.bytes_read.load(Ordering::Relaxed),
            "bytes_written": self.bytes_written.load(Ordering::Relaxed),
        })
    }
}

impl Default for Stats {
    fn default() -> Self {
        Self::new()
    }
}
