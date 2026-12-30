//! Shared error type and constant-time comparison helpers.
//!
//! Errors never carry token material or frame payloads. The session maps them
//! to JSON-RPC error codes through [`Error::code`]; the exact code mapping is a
//! scaffold contract for the eventual dispatcher, not a claim about 0.2.0
//! behaviour.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    FrameTooLong { length: usize, max: usize },
    FrameIncomplete,
    ChunkTooLong { length: usize, max: usize },
    ChunkHeaderInvalid,
    ChunkLengthMismatch { expected: usize, actual: usize },
    ChunkTotalMismatch { expected: u32, actual: u32 },
    ChunkIndexOutOfRange { index: u32, total: u32 },
    DuplicateChunkIndex { index: u32 },
    ReassemblyTimeout { message_id: u64 },
    ReassemblyLimitExceeded { message_id: u64, limit: usize },
    SessionClosed,
    NotReady,
    HandshakeFailed(&'static str),
    AuthFailed,
    LimitNegotiationFailed(&'static str),
    Overloaded { limit: usize },
    UnknownRequest,
    DuplicateInFlight,
    IdMismatch,
    InvalidRequest(&'static str),
    InvalidNotification,
    Closing,
    RequestExpired,
}

impl Error {
    /// JSON-RPC 2.0 error code for this failure.
    ///
    /// The values follow the conventions in the design document for the
    /// scaffold's own errors (-32600 parse/invalid request, -32001 auth,
    /// -32002 overloaded/closed, -32602 invalid params, -32603 internal).
    pub fn code(&self) -> i64 {
        match self {
            Error::AuthFailed => -32001,
            Error::Overloaded { .. } | Error::Closing => -32002,
            Error::HandshakeFailed(_)
            | Error::LimitNegotiationFailed(_)
            | Error::InvalidRequest(_)
            | Error::InvalidNotification => -32600,
            Error::UnknownRequest | Error::IdMismatch | Error::DuplicateInFlight => -32602,
            _ => -32603,
        }
    }

    /// Human-readable message without secrets or raw payloads.
    pub fn message(&self) -> String {
        match self {
            Error::FrameTooLong { length, max } => {
                format!("frame length {length} exceeds limit {max}")
            }
            Error::FrameIncomplete => "incomplete frame".to_owned(),
            Error::ChunkTooLong { length, max } => {
                format!("chunk length {length} exceeds limit {max}")
            }
            Error::ChunkHeaderInvalid => "invalid chunk header".to_owned(),
            Error::ChunkLengthMismatch { expected, actual } => {
                format!("chunk payload length mismatch: header says {expected}, got {actual}")
            }
            Error::ChunkTotalMismatch { expected, actual } => {
                format!("chunk total mismatch: expected {expected}, got {actual}")
            }
            Error::ChunkIndexOutOfRange { index, total } => {
                format!("chunk index {index} out of range for total {total}")
            }
            Error::DuplicateChunkIndex { index } => format!("duplicate chunk index {index}"),
            Error::ReassemblyTimeout { message_id } => {
                format!("reassembly timeout for message {message_id}")
            }
            Error::ReassemblyLimitExceeded { message_id, limit } => {
                format!("message {message_id} exceeds reassembly limit {limit}")
            }
            Error::SessionClosed => "session is closed".to_owned(),
            Error::NotReady => "session is not ready".to_owned(),
            Error::HandshakeFailed(reason) => format!("handshake failed: {reason}"),
            Error::AuthFailed => "authentication failed".to_owned(),
            Error::LimitNegotiationFailed(reason) => format!("limit negotiation failed: {reason}"),
            Error::Overloaded { limit } => format!("in-flight limit reached: {limit}"),
            Error::UnknownRequest => "unknown or completed request".to_owned(),
            Error::DuplicateInFlight => "idempotency key is already in flight".to_owned(),
            Error::IdMismatch => "response id does not match the request".to_owned(),
            Error::InvalidRequest(reason) => format!("invalid request: {reason}"),
            Error::InvalidNotification => {
                "notifications must not carry an idempotency key".to_owned()
            }
            Error::Closing => "session is closing".to_owned(),
            Error::RequestExpired => "request deadline expired".to_owned(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for Error {}

/// Constant-time equality for byte slices.
///
/// The loop runs for `max(a.len(), b.len())` and does not return early on a
/// mismatch or on a length difference. Length is public framing metadata, but
/// token content and length mismatches are still processed without branching
/// on the compared bytes. This is not a substitute for a hardware/software
/// constant-time primitive and is not measured for timing here.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = (a.len() ^ b.len()) as u64;
    for index in 0..max_len {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        diff |= u64::from(left ^ right);
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_eq_matches_equality_for_deterministic_pairs() {
        let mut prng = crate::afxd::testutil::Prng::new(0x6374_735f_6571_5f74); // cts_eq_t
        for _ in 0..400 {
            let a_len = prng.below(17);
            let b_len = prng.below(17);
            let a: Vec<u8> = (0..a_len).map(|_| prng.byte()).collect();
            let b: Vec<u8> = (0..b_len).map(|_| prng.byte()).collect();
            assert_eq!(constant_time_eq(&a, &b), a == b);
        }
    }

    #[test]
    fn constant_time_eq_handles_lengths_and_content() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"same-token", b"same-token"));
        assert!(!constant_time_eq(b"same-token", b"same-toke0"));
        assert!(!constant_time_eq(b"short", b"a-much-longer-token"));
        assert!(!constant_time_eq(b"", b"x"));
    }

    #[test]
    fn error_codes_follow_the_documented_scaffold_mapping() {
        assert_eq!(Error::AuthFailed.code(), -32001);
        assert_eq!(Error::Overloaded { limit: 2 }.code(), -32002);
        assert_eq!(Error::Closing.code(), -32002);
        assert_eq!(Error::InvalidRequest("x").code(), -32600);
        assert_eq!(Error::UnknownRequest.code(), -32602);
        assert_eq!(Error::FrameTooLong { length: 1, max: 2 }.code(), -32603);
    }

    #[test]
    fn messages_do_not_include_raw_payloads() {
        let message = Error::DuplicateChunkIndex { index: 3 }.message();
        assert!(message.contains("3"));
        assert!(!message.contains("payload"));
    }
}
