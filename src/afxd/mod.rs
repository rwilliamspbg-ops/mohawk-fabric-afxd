//! Pure-Rust AF_XDP datapath scaffold.
//!
//! Everything in this module is ordinary user-space Rust with no Linux
//! privileged interfaces. The modules model the contract pieces that a future
//! privileged datapath would use: framing, session lifecycle, chunk
//! reassembly, and observability. They do not open sockets, load eBPF, or
//! touch UMEM/rings.

pub mod chunk;
pub mod clock;
pub mod error;
pub mod framing;
pub mod idempotency;
pub mod message;
pub mod metrics;
pub mod session;

#[cfg(test)]
mod testutil;

pub use chunk::{
    parse_chunk, Chunk, ChunkReassembler, CompletedMessage, ReassemblyConfig, CHUNK_HEADER_LEN,
    CHUNK_MAGIC, CHUNK_VERSION,
};
pub use clock::{ManualClock, SystemClock};
pub use error::{constant_time_eq, Error};
pub use framing::{decode_frame, encode_frame, FrameDecoder, FRAME_HEADER_LEN};
pub use idempotency::IdempotencyStore;
pub use message::{IncomingMessage, IncomingNotification, IncomingRequest, RequestId, Response};
pub use session::{
    Accepted, CloseReason, Hello, Negotiation, Session, SessionConfig, SessionEvent, State,
};
