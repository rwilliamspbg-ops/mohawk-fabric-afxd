//! Mohawk Fabric AF_XDP Phase 2 scaffold.
//!
//! The `afxd-datapath` Cargo feature is off by default. When enabled it exposes
//! pure-Rust building blocks for the eventual AF_XDP transport: length-prefixed
//! framing, a session state machine with constant-time auth and bounded
//! idempotency, chunk reassembly, and counters.
//!
//! This library deliberately contains no AF_XDP sockets, XDP programs, UMEM or
//! ring setup, privileged syscalls, or hardware paths. It is testable
//! unprivileged and makes no datapath or performance claim. The privileged
//! integration plan and lab checklist are separate documents.

#[cfg(feature = "afxd-datapath")]
pub mod afxd;
