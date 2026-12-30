//! Chunk envelopes and bounded reassembly.
//!
//! A frame payload may carry a chunk for a larger message. The envelope is a
//! fixed binary header (magic, version, final flag, message id, index, total,
//! payload length) followed by the payload bytes. Chunking is an application
//! concern; this module does not implement AF_XDP segmentation or retransmission.
//!
//! Reassembly is bounded by chunk count, total bytes, and an idle timeout from
//! the first chunk. It accepts out-of-order chunks, tolerates exact duplicate
//! chunks (idempotent no-op), and rejects conflicting duplicates. In-memory
//! reassembly is not durable across process restarts.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

use crate::afxd::clock::Clock;
use crate::afxd::error::Error;
use crate::afxd::metrics::Metrics;

pub const CHUNK_MAGIC: [u8; 4] = *b"MXCH";
pub const CHUNK_VERSION: u8 = 1;
pub const CHUNK_FINAL_FLAG: u8 = 0x01;
pub const CHUNK_HEADER_LEN: usize = 26;

/// A single chunk of a larger message. The payload borrows from the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chunk<'a> {
    pub message_id: u64,
    pub index: u32,
    pub total: u32,
    pub is_final: bool,
    pub payload: &'a [u8],
}

impl<'a> Chunk<'a> {
    pub fn new(
        message_id: u64,
        index: u32,
        total: u32,
        is_final: bool,
        payload: &'a [u8],
    ) -> Result<Self, Error> {
        if total == 0 {
            return Err(Error::InvalidRequest(
                "chunk total must be greater than zero",
            ));
        }
        if index >= total {
            return Err(Error::ChunkIndexOutOfRange { index, total });
        }
        if is_final != (index == total - 1) {
            return Err(Error::InvalidRequest(
                "chunk final flag must mark the last index",
            ));
        }
        Ok(Self {
            message_id,
            index,
            total,
            is_final,
            payload,
        })
    }
}

/// Encode a chunk, including its 26-byte header.
pub fn encode_chunk(chunk: &Chunk<'_>) -> Result<Vec<u8>, Error> {
    if chunk.payload.len() > u32::MAX as usize {
        return Err(Error::ChunkTooLong {
            length: chunk.payload.len(),
            max: u32::MAX as usize,
        });
    }
    let mut out = Vec::with_capacity(CHUNK_HEADER_LEN + chunk.payload.len());
    out.extend_from_slice(&CHUNK_MAGIC);
    out.push(CHUNK_VERSION);
    out.push(if chunk.is_final { CHUNK_FINAL_FLAG } else { 0 });
    out.extend_from_slice(&chunk.message_id.to_be_bytes());
    out.extend_from_slice(&chunk.index.to_be_bytes());
    out.extend_from_slice(&chunk.total.to_be_bytes());
    out.extend_from_slice(&(chunk.payload.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk.payload);
    Ok(out)
}

/// Parse and validate a chunk from a frame payload.
pub fn parse_chunk(bytes: &[u8]) -> Result<Chunk<'_>, Error> {
    if bytes.len() < CHUNK_HEADER_LEN {
        return Err(Error::ChunkHeaderInvalid);
    }
    if bytes[..4] != CHUNK_MAGIC {
        return Err(Error::ChunkHeaderInvalid);
    }
    if bytes[4] != CHUNK_VERSION {
        return Err(Error::ChunkHeaderInvalid);
    }
    let flags = bytes[5];
    if flags & !CHUNK_FINAL_FLAG != 0 {
        return Err(Error::ChunkHeaderInvalid);
    }
    let is_final = flags & CHUNK_FINAL_FLAG != 0;
    let message_id = u64::from_be_bytes(
        bytes[6..14]
            .try_into()
            .map_err(|_| Error::ChunkHeaderInvalid)?,
    );
    let index = u32::from_be_bytes(
        bytes[14..18]
            .try_into()
            .map_err(|_| Error::ChunkHeaderInvalid)?,
    );
    let total = u32::from_be_bytes(
        bytes[18..22]
            .try_into()
            .map_err(|_| Error::ChunkHeaderInvalid)?,
    );
    let payload_len = u32::from_be_bytes(
        bytes[22..26]
            .try_into()
            .map_err(|_| Error::ChunkHeaderInvalid)?,
    ) as usize;
    let actual = bytes.len() - CHUNK_HEADER_LEN;
    if payload_len != actual {
        return Err(Error::ChunkLengthMismatch {
            expected: payload_len,
            actual,
        });
    }
    Chunk::new(
        message_id,
        index,
        total,
        is_final,
        &bytes[CHUNK_HEADER_LEN..],
    )
}

/// Bounds for one reassembly operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReassemblyConfig {
    pub max_message_bytes: usize,
    pub max_chunks: u32,
    pub timeout: Duration,
}

impl ReassemblyConfig {
    pub fn new(
        max_message_bytes: usize,
        max_chunks: u32,
        timeout: Duration,
    ) -> Result<Self, Error> {
        if max_message_bytes == 0 {
            return Err(Error::InvalidRequest(
                "reassembly max_message_bytes must be greater than zero",
            ));
        }
        if max_chunks == 0 {
            return Err(Error::InvalidRequest(
                "reassembly max_chunks must be greater than zero",
            ));
        }
        if timeout.is_zero() {
            return Err(Error::InvalidRequest(
                "reassembly timeout must be greater than zero",
            ));
        }
        Ok(Self {
            max_message_bytes,
            max_chunks,
            timeout,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedMessage {
    pub message_id: u64,
    pub data: Vec<u8>,
}

struct Assembly {
    total: u32,
    parts: BTreeMap<u32, Vec<u8>>,
    received_bytes: usize,
    first: Instant,
}

/// Bounded, timeout-aware reassembler. Keep one instance per session/message
/// domain; call `push` for chunks and `poll_timeouts` from the session clock
/// loop (or periodically) to expire incomplete messages.
pub struct ChunkReassembler<C: Clock> {
    config: ReassemblyConfig,
    clock: C,
    active: HashMap<u64, Assembly>,
    metrics: Metrics,
}

impl<C: Clock> ChunkReassembler<C> {
    pub fn new(config: ReassemblyConfig, clock: C) -> Self {
        Self {
            config,
            clock,
            active: HashMap::new(),
            metrics: Metrics::default(),
        }
    }

    pub fn push(&mut self, chunk: Chunk<'_>) -> Result<Option<CompletedMessage>, Error> {
        let now = self.clock.now();

        if let Some(assembly) = self.active.get_mut(&chunk.message_id) {
            if assembly.total != chunk.total {
                return Err(Error::ChunkTotalMismatch {
                    expected: assembly.total,
                    actual: chunk.total,
                });
            }
            if let Some(existing) = assembly.parts.get(&chunk.index) {
                if existing.as_slice() == chunk.payload {
                    self.metrics.chunks_duplicate += 1;
                    return Ok(None);
                }
                self.metrics.reassembly_errors += 1;
                return Err(Error::DuplicateChunkIndex { index: chunk.index });
            }
            if assembly.received_bytes + chunk.payload.len() > self.config.max_message_bytes {
                self.metrics.reassembly_errors += 1;
                return Err(Error::ReassemblyLimitExceeded {
                    message_id: chunk.message_id,
                    limit: self.config.max_message_bytes,
                });
            }

            assembly.parts.insert(chunk.index, chunk.payload.to_vec());
            assembly.received_bytes += chunk.payload.len();
            self.metrics.chunks_accepted += 1;

            let completed_data = {
                if assembly.parts.len() as u32 != chunk.total {
                    None
                } else {
                    let mut data = Vec::with_capacity(assembly.received_bytes);
                    for part in assembly.parts.values() {
                        data.extend_from_slice(part);
                    }
                    Some(data)
                }
            };
            if let Some(data) = completed_data {
                self.active.remove(&chunk.message_id);
                self.metrics.reassembly_completed += 1;
                return Ok(Some(CompletedMessage {
                    message_id: chunk.message_id,
                    data,
                }));
            }
            return Ok(None);
        }

        if chunk.total > self.config.max_chunks {
            self.metrics.reassembly_errors += 1;
            return Err(Error::ReassemblyLimitExceeded {
                message_id: chunk.message_id,
                limit: self.config.max_chunks as usize,
            });
        }
        if chunk.payload.len() > self.config.max_message_bytes {
            self.metrics.reassembly_errors += 1;
            return Err(Error::ReassemblyLimitExceeded {
                message_id: chunk.message_id,
                limit: self.config.max_message_bytes,
            });
        }

        self.metrics.chunks_accepted += 1;

        if chunk.total == 1 {
            return Ok(Some(CompletedMessage {
                message_id: chunk.message_id,
                data: chunk.payload.to_vec(),
            }));
        }

        let mut parts = BTreeMap::new();
        parts.insert(chunk.index, chunk.payload.to_vec());
        self.active.insert(
            chunk.message_id,
            Assembly {
                total: chunk.total,
                parts,
                received_bytes: chunk.payload.len(),
                first: now,
            },
        );
        Ok(None)
    }

    /// Expire assemblies idle for at least the configured timeout. Returns the
    /// expired message ids and errors; the caller should surface them as
    /// session/protocol errors and drop any partial state.
    pub fn poll_timeouts(&mut self, now: Instant) -> Vec<(u64, Error)> {
        let expired: Vec<u64> = self
            .active
            .iter()
            .filter(|(_, assembly)| {
                now.saturating_duration_since(assembly.first) >= self.config.timeout
            })
            .map(|(message_id, _)| *message_id)
            .collect();

        let mut out = Vec::new();
        for message_id in expired {
            self.active.remove(&message_id);
            self.metrics.reassembly_timeouts += 1;
            out.push((message_id, Error::ReassemblyTimeout { message_id }));
        }
        out
    }

    pub fn pending(&self) -> usize {
        self.active.len()
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::afxd::clock::ManualClock;
    use crate::afxd::error::Error;
    use crate::afxd::testutil::Prng;

    fn encoded_chunk(message_id: u64, index: u32, total: u32, payload: &[u8]) -> Vec<u8> {
        let chunk =
            Chunk::new(message_id, index, total, index == total - 1, payload).expect("valid chunk");
        encode_chunk(&chunk).expect("encode chunk")
    }

    fn split_even(data: &[u8], parts: usize) -> Vec<Vec<u8>> {
        if data.is_empty() {
            return vec![Vec::new()];
        }
        let base = data.len() / parts;
        let remainder = data.len() % parts;
        let mut out = Vec::new();
        let mut start = 0;
        for index in 0..parts {
            let len = base + usize::from(index < remainder);
            out.push(data[start..start + len].to_vec());
            start += len;
        }
        out
    }

    #[test]
    fn chunk_header_roundtrip() {
        let payload = b"chunk-payload";
        let encoded = encoded_chunk(7, 1, 3, payload);
        assert_eq!(encoded.len(), CHUNK_HEADER_LEN + payload.len());
        let parsed = parse_chunk(&encoded).expect("parse");
        assert_eq!(parsed.message_id, 7);
        assert_eq!(parsed.index, 1);
        assert_eq!(parsed.total, 3);
        assert!(!parsed.is_final);
        assert_eq!(parsed.payload, payload);
    }

    #[test]
    fn chunk_final_and_single_chunk_roundtrip() {
        let encoded = encoded_chunk(9, 0, 1, b"done");
        let parsed = parse_chunk(&encoded).expect("parse");
        assert!(parsed.is_final);
        assert_eq!(parsed.payload, b"done");
    }

    #[test]
    fn parse_rejects_bad_headers() {
        let good = encoded_chunk(1, 0, 2, b"ab");
        let mut bad_magic = good.clone();
        bad_magic[0] = b'X';
        assert!(matches!(
            parse_chunk(&bad_magic),
            Err(Error::ChunkHeaderInvalid)
        ));

        let mut bad_version = good.clone();
        bad_version[4] = 99;
        assert!(matches!(
            parse_chunk(&bad_version),
            Err(Error::ChunkHeaderInvalid)
        ));

        let mut bad_flags = good.clone();
        bad_flags[5] = 0x80;
        assert!(matches!(
            parse_chunk(&bad_flags),
            Err(Error::ChunkHeaderInvalid)
        ));

        let mut bad_length = good.clone();
        let payload_len = (good.len() - CHUNK_HEADER_LEN) as u32;
        bad_length[22..26].copy_from_slice(&(payload_len + 1).to_be_bytes());
        assert!(matches!(
            parse_chunk(&bad_length),
            Err(Error::ChunkLengthMismatch { .. })
        ));

        assert!(matches!(
            parse_chunk(&good[..CHUNK_HEADER_LEN - 1]),
            Err(Error::ChunkHeaderInvalid)
        ));
    }

    #[test]
    fn reassembly_accepts_out_of_order_and_exact_duplicates() {
        let data = b"0123456789";
        let parts = split_even(data, 4);
        let clock = ManualClock::new();
        let config = ReassemblyConfig::new(64, 8, Duration::from_secs(1)).unwrap();
        let mut reassembler = ChunkReassembler::new(config, clock.clone());

        let order = [3usize, 0, 2];
        for index in order {
            let encoded = encoded_chunk(42, index as u32, 4, &parts[index]);
            let result = reassembler
                .push(parse_chunk(&encoded).expect("parse"))
                .unwrap();
            assert!(result.is_none());
        }

        // Repeating a non-final chunk must be an idempotent no-op.
        let duplicate = encoded_chunk(42, 2, 4, &parts[2]);
        assert!(reassembler
            .push(parse_chunk(&duplicate).expect("parse"))
            .unwrap()
            .is_none());
        assert_eq!(reassembler.metrics().chunks_duplicate, 1);

        let final_chunk = encoded_chunk(42, 1, 4, &parts[1]);
        let completed = reassembler
            .push(parse_chunk(&final_chunk).expect("parse"))
            .unwrap()
            .expect("completed");

        assert_eq!(completed.data, data);
        assert_eq!(reassembler.pending(), 0);
        assert_eq!(reassembler.metrics().reassembly_completed, 1);
    }

    #[test]
    fn reassembly_rejects_conflicting_duplicate_and_gaps_are_tolerated() {
        let clock = ManualClock::new();
        let config = ReassemblyConfig::new(64, 8, Duration::from_secs(1)).unwrap();
        let mut reassembler = ChunkReassembler::new(config, clock.clone());

        let first = encoded_chunk(5, 0, 3, b"aa");
        reassembler.push(parse_chunk(&first).unwrap()).unwrap();

        let conflict = encoded_chunk(5, 0, 3, b"bb");
        assert!(matches!(
            reassembler.push(parse_chunk(&conflict).unwrap()),
            Err(Error::DuplicateChunkIndex { index: 0 })
        ));

        // Out-of-order middle chunk completes only after the final chunk.
        let middle = encoded_chunk(5, 1, 3, b"cc");
        assert!(reassembler
            .push(parse_chunk(&middle).unwrap())
            .unwrap()
            .is_none());
        let final_chunk = encoded_chunk(5, 2, 3, b"dd");
        let completed = reassembler
            .push(parse_chunk(&final_chunk).unwrap())
            .unwrap()
            .expect("completed");
        assert_eq!(completed.data, b"aaccdd");
        assert_eq!(reassembler.pending(), 0);
    }

    #[test]
    fn reassembly_enforces_bounds() {
        let clock = ManualClock::new();
        let config = ReassemblyConfig::new(8, 2, Duration::from_secs(1)).unwrap();
        let mut reassembler = ChunkReassembler::new(config, clock.clone());

        assert!(matches!(
            reassembler.push(parse_chunk(&encoded_chunk(1, 0, 3, b"aa")).unwrap()),
            Err(Error::ReassemblyLimitExceeded {
                message_id: 1,
                limit: 2
            })
        ));

        let config = ReassemblyConfig::new(4, 8, Duration::from_secs(1)).unwrap();
        let mut reassembler = ChunkReassembler::new(config, clock);
        reassembler
            .push(parse_chunk(&encoded_chunk(2, 0, 2, b"aaa")).unwrap())
            .unwrap();
        assert!(matches!(
            reassembler.push(parse_chunk(&encoded_chunk(2, 1, 2, b"bb")).unwrap()),
            Err(Error::ReassemblyLimitExceeded {
                message_id: 2,
                limit: 4
            })
        ));
    }

    #[test]
    fn chunk_validation_rejects_bad_shape() {
        assert!(matches!(
            Chunk::new(1, 0, 0, true, b""),
            Err(Error::InvalidRequest(_))
        ));
        assert!(matches!(
            Chunk::new(1, 5, 5, true, b""),
            Err(Error::ChunkIndexOutOfRange { index: 5, total: 5 })
        ));
        assert!(matches!(
            Chunk::new(1, 1, 2, false, b"x"),
            Err(Error::InvalidRequest(_))
        ));
    }

    #[test]
    fn reassembly_timeout_expires_partial_message() {
        let mut clock = ManualClock::new();
        let config = ReassemblyConfig::new(128, 4, Duration::from_millis(100)).unwrap();
        let mut reassembler = ChunkReassembler::new(config, clock.clone());

        reassembler
            .push(parse_chunk(&encoded_chunk(8, 0, 2, b"half")).unwrap())
            .unwrap();
        assert_eq!(reassembler.pending(), 1);

        clock.advance(Duration::from_millis(99));
        assert!(reassembler.poll_timeouts(clock.now()).is_empty());
        assert_eq!(reassembler.pending(), 1);

        clock.advance(Duration::from_millis(1));
        let expired = reassembler.poll_timeouts(clock.now());
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, 8);
        assert!(matches!(
            &expired[0].1,
            Error::ReassemblyTimeout { message_id: 8 }
        ));
        assert_eq!(reassembler.pending(), 0);
        assert_eq!(reassembler.metrics().reassembly_timeouts, 1);
    }

    #[test]
    fn property_reassembles_random_out_of_order_splits() {
        let mut prng = Prng::new(0x5245_414d_4255); // REBU
        for _ in 0..200 {
            let data = prng.payload(400);
            let parts_count = 1 + prng.below(8);
            let parts_count_u32 = u32::try_from(parts_count).expect("parts fit in u32");
            let parts = split_even(&data, parts_count);
            let mut order: Vec<usize> = (0..parts_count).collect();
            for index in (1..order.len()).rev() {
                let swap = prng.below(index + 1);
                order.swap(index, swap);
            }

            let clock = ManualClock::new();
            let config = ReassemblyConfig::new(4096, 64, Duration::from_secs(1)).unwrap();
            let mut reassembler = ChunkReassembler::new(config, clock);
            let mut completed = None;
            for index in order {
                let encoded = encoded_chunk(123, index as u32, parts_count_u32, &parts[index]);
                let result = reassembler
                    .push(parse_chunk(&encoded).expect("parse"))
                    .expect("push");
                if result.is_some() {
                    completed = result;
                }
            }
            assert_eq!(reassembler.pending(), 0);
            assert_eq!(completed.expect("completed").data, data);
        }
    }
}
