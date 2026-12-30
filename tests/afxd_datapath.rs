#![cfg(feature = "afxd-datapath")]

//! Public-API smoke tests for the default-off Phase 2 scaffold.
//!
//! These exercise the library surface end to end without sockets, privileges,
//! or hardware: framing, chunk reassembly, a session handshake with token auth,
//! an in-flight window, idempotent dedup, and close.

use std::time::Duration;

use mohawk_fabric_afxd::afxd::{
    decode_frame, encode_frame, parse_chunk, Accepted, Chunk, ChunkReassembler, Hello,
    IncomingMessage, IncomingRequest, ManualClock, ReassemblyConfig, RequestId, Response, Session,
    SessionConfig, State,
};

#[test]
fn public_api_framing_reassembly_and_session_work() {
    let wire = br#"{"jsonrpc":"2.0","method":"ping","id":1}"#;
    let frame = encode_frame(wire, 1024).expect("encode frame");
    let (payload, consumed) = decode_frame(&frame, 1024)
        .expect("decode frame")
        .expect("complete frame");
    assert_eq!(payload, wire);
    assert_eq!(consumed, frame.len());

    let data = b"chunked-message";
    let parts: [&[u8]; 3] = [&data[..4], &data[4..9], &data[9..]];
    let clock = ManualClock::new();
    let config = ReassemblyConfig::new(1024, 8, Duration::from_secs(1)).expect("reassembly config");
    let mut reassembler = ChunkReassembler::new(config, clock.clone());
    let mut completed = None;
    for index in [2u32, 0, 1] {
        let chunk = Chunk::new(123, index, 3, index == 2, parts[index as usize]).expect("chunk");
        completed = reassembler.push(chunk).expect("push chunk").or(completed);
    }
    assert_eq!(completed.expect("completed message").data, data);
    assert_eq!(reassembler.pending(), 0);

    let session_config = SessionConfig::new(
        1,
        1024,
        4096,
        8,
        4,
        8,
        Duration::from_secs(5),
        Duration::from_secs(5),
        Duration::from_secs(5),
    )
    .expect("session config");
    let mut session = Session::new(1, session_config, clock.clone())
        .with_auth_token(Some("test-token".to_owned()));
    let negotiation = session
        .handshake(Hello {
            api_version: 1,
            max_frame_bytes: 512,
            max_message_bytes: 1024,
            max_chunks: 4,
            max_inflight: 4,
            token: Some("test-token".to_owned()),
        })
        .expect("handshake");
    assert_eq!(negotiation.max_inflight, 4);
    assert_eq!(session.state(), State::Ready);

    let request = IncomingMessage::Request(IncomingRequest {
        id: RequestId::Number(1),
        method: "ping".to_owned(),
        params: serde_json::json!({}),
        idempotency_key: Some("idem-1".to_owned()),
    });
    assert!(matches!(
        session.accept(request).expect("accept request"),
        Accepted::Request { .. }
    ));
    session
        .complete(
            &RequestId::Number(1),
            Response::ok(RequestId::Number(1), serde_json::json!("pong")),
        )
        .expect("complete request");
    assert_eq!(session.state(), State::Ready);

    let retry = IncomingMessage::Request(IncomingRequest {
        id: RequestId::Number(2),
        method: "ping".to_owned(),
        params: serde_json::json!({}),
        idempotency_key: Some("idem-1".to_owned()),
    });
    match session.accept(retry).expect("duplicate") {
        Accepted::Duplicate(response) => {
            assert_eq!(response.id, RequestId::Number(2));
            assert_eq!(response.result, Some(serde_json::json!("pong")));
        }
        other => panic!("expected duplicate, got {other:?}"),
    }
    assert_eq!(session.metrics().duplicates_served, 1);

    session.begin_close().expect("begin close");
    assert_eq!(session.state(), State::Closing);
    session.poll_timeouts();
    assert_eq!(session.state(), State::Closed);
}

#[test]
fn public_api_rejects_oversized_frames_and_bad_chunk_headers() {
    assert!(encode_frame(b"too long", 4).is_err());
    let frame = encode_frame(b"ok", 8).expect("frame");
    assert!(decode_frame(&frame, 1).is_err());

    let mut bad = vec![0u8; 26];
    bad[..4].copy_from_slice(b"MXCH");
    bad[4] = 99;
    assert!(parse_chunk(&bad).is_err());
}
