//! Length-prefixed framing: big-endian `u32` payload length followed by the
//! payload. The length excludes the four-byte header. This is the proposed v0
//! AF_XDP frame from the design, isolated as a pure-Rust codec.
//!
//! The decoder never trusts a length: a length above the configured limit is a
//! protocol error before buffering, and a truncated frame is reported as
//! incomplete rather than silently accepted.

use crate::afxd::error::Error;
use crate::afxd::metrics::Metrics;

pub const FRAME_HEADER_LEN: usize = 4;

/// Encode one frame. The returned vector includes the four-byte header.
pub fn encode_frame(payload: &[u8], max_frame_bytes: usize) -> Result<Vec<u8>, Error> {
    if payload.len() > max_frame_bytes {
        return Err(Error::FrameTooLong {
            length: payload.len(),
            max: max_frame_bytes,
        });
    }
    if payload.len() > u32::MAX as usize {
        return Err(Error::FrameTooLong {
            length: payload.len(),
            max: max_frame_bytes,
        });
    }
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// Decode one frame from the front of `buf`.
///
/// Returns `Ok(None)` when at least the header is present but the full frame is
/// not buffered yet. A length above `max_frame_bytes` is an error even if the
/// frame is incomplete, because buffering it would be unbounded.
pub fn decode_frame(buf: &[u8], max_frame_bytes: usize) -> Result<Option<(&[u8], usize)>, Error> {
    if buf.len() < FRAME_HEADER_LEN {
        return Ok(None);
    }
    let length = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if length > max_frame_bytes {
        return Err(Error::FrameTooLong {
            length,
            max: max_frame_bytes,
        });
    }
    let total = FRAME_HEADER_LEN + length;
    if buf.len() < total {
        return Ok(None);
    }
    Ok(Some((&buf[FRAME_HEADER_LEN..total], total)))
}

/// Streaming frame decoder. Feed bounded chunks (for example one poll batch or
/// one read) and drain complete frames; call `finish` at end-of-stream to
/// reject a trailing partial frame.
pub struct FrameDecoder {
    max_frame_bytes: usize,
    buffer: Vec<u8>,
    metrics: Metrics,
}

impl FrameDecoder {
    pub fn new(max_frame_bytes: usize) -> Self {
        Self {
            max_frame_bytes,
            buffer: Vec::new(),
            metrics: Metrics::default(),
        }
    }

    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();

        loop {
            match decode_frame(&self.buffer, self.max_frame_bytes)? {
                None => break,
                Some((payload, consumed)) => {
                    self.metrics.frames_decoded += 1;
                    self.metrics.frame_bytes += payload.len() as u64;
                    frames.push(payload.to_vec());
                    self.buffer.drain(..consumed);
                }
            }
        }

        // A single incomplete frame may never exceed the negotiated limit plus
        // the header. If it does, the buffered prefix is malformed.
        if self.buffer.len() > self.max_frame_bytes + FRAME_HEADER_LEN {
            self.metrics.frame_errors += 1;
            return Err(Error::FrameTooLong {
                length: self.buffer.len(),
                max: self.max_frame_bytes,
            });
        }

        Ok(frames)
    }

    pub fn finish(&mut self) -> Result<(), Error> {
        if self.buffer.is_empty() {
            Ok(())
        } else {
            self.metrics.frame_errors += 1;
            Err(Error::FrameIncomplete)
        }
    }

    pub fn metrics(&self) -> &Metrics {
        &self.metrics
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::afxd::error::Error;
    use crate::afxd::testutil::Prng;

    #[test]
    fn frame_roundtrip_boundaries() {
        for len in [0usize, 1, 2, 3, 4, 5, 15, 16, 63, 64] {
            let payload = vec![0xA5u8; len];
            let frame = encode_frame(&payload, 64).expect("valid frame");
            assert_eq!(frame.len(), 4 + len);
            let decoded = decode_frame(&frame, 64).expect("decode").expect("frame");
            assert_eq!(decoded.0, payload.as_slice());
            assert_eq!(decoded.1, frame.len());
        }
    }

    #[test]
    fn decoder_splits_frames_across_reads() {
        let mut frames = Vec::new();
        for len in [0usize, 1, 7, 64] {
            frames.push(encode_frame(&vec![(len % 251) as u8; len], 64).unwrap());
        }
        let mut stream = Vec::new();
        for frame in &frames {
            stream.extend_from_slice(frame);
        }

        let mut decoder = FrameDecoder::new(64);
        let mut decoded = Vec::new();
        let mut start = 0;
        while start < stream.len() {
            let end = (start + 1 + 7).min(stream.len());
            decoded.extend(decoder.feed(&stream[start..end]).unwrap());
            start = end;
        }
        decoder.finish().unwrap();
        assert_eq!(decoded, vec![Vec::new(), vec![1], vec![7; 7], vec![64; 64]]);
        assert_eq!(decoder.metrics().frames_decoded, frames.len() as u64);
        assert_eq!(decoder.metrics().frame_bytes, 72);
    }

    #[test]
    fn decoder_rejects_oversized_length_before_buffering() {
        let mut buf = vec![0u8; 4];
        buf.copy_from_slice(&1_000u32.to_be_bytes());
        assert!(matches!(
            decode_frame(&buf, 64),
            Err(Error::FrameTooLong {
                length: 1000,
                max: 64
            })
        ));
    }

    #[test]
    fn finish_rejects_truncated_frame() {
        let frame = encode_frame(b"truncated", 64).unwrap();
        let mut decoder = FrameDecoder::new(64);
        decoder.feed(&frame[..6]).unwrap();
        assert!(matches!(decoder.finish(), Err(Error::FrameIncomplete)));
        assert_eq!(decoder.metrics().frame_errors, 1);
    }

    #[test]
    fn encode_rejects_oversized_payload() {
        assert!(matches!(
            encode_frame(b"too long", 6),
            Err(Error::FrameTooLong { length: 8, max: 6 })
        ));
    }

    #[test]
    fn property_roundtrip_and_streaming() {
        let mut prng = Prng::new(0x4652_414d_4532); // FRAME2
        for _ in 0..400 {
            let max = 256;
            let payload = prng.payload(max);
            let frame = encode_frame(&payload, max).expect("encode");
            let decoded = decode_frame(&frame, max).expect("decode").expect("frame");
            assert_eq!(decoded.0, payload.as_slice());

            let mut decoder = FrameDecoder::new(max);
            let mut chunks = Vec::new();
            let mut start = 0;
            while start < frame.len() {
                let end = (start + 1 + prng.below(5)).min(frame.len());
                chunks.push(frame[start..end].to_vec());
                start = end;
            }
            let mut decoded_frames = Vec::new();
            for chunk in chunks {
                decoded_frames.extend(decoder.feed(&chunk).unwrap());
            }
            decoder.finish().unwrap();
            assert_eq!(decoded_frames, vec![payload]);
        }
    }
}
