#![cfg(unix)]

//! Conformance suite for the Mohawk Fabric AF_XDP plugin Phase 1 hardening
//! release (protocol API version 1).
//!
//! The suite drives the real binary as a subprocess over Unix domain sockets
//! and loopback TCP. Every test gets its own temp directory and server process,
//! so tests are independent and parallel-safe. Nothing here is skipped or
//! tolerant of a missing feature: a failure means the build does not match the
//! Phase 1 spec.
//!
//! The AF_XDP datapath is out of scope for Phase 1 and is not tested here.

mod common;

use common::{
    assert_eof, assert_not_pong, assert_silent, assert_silent_or_close, await_eof, expect_error,
    expect_ok, request, run_cli_expect, start_authenticated_tcp, start_authenticated_tcp_on,
    start_authenticated_unix, start_tcp, start_unix, start_unix_path, start_unix_ready,
    start_unix_umask022, TempDir, TOKEN,
};
use serde_json::{json, Value};
use std::fs;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpListener};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Send a ping and require a pong.
fn ping(conn: &mut common::Conn, id: u64) -> Value {
    let response = conn.request(&request(json!(id), "ping", Some(json!({}))));
    assert_eq!(
        expect_ok(&response)["pong"],
        true,
        "ping {id} failed: {response}"
    );
    response
}

/// Attempt a single request on an existing connection without panicking, so
/// capacity-retry loops can treat a rejection/reset as "not yet" instead of
/// aborting the test.
fn try_request_on(
    conn: &mut common::Conn,
    value: Value,
    timeout: Duration,
) -> Result<Value, String> {
    conn.set_read_timeout(Some(timeout));
    let line = value.to_string();
    if let Err(err) = conn.write_line(&line) {
        return Err(format!("write: {err}"));
    }
    match conn.read_line() {
        Ok(line) => {
            serde_json::from_str(&line).map_err(|err| format!("invalid JSON {line:?}: {err}"))
        }
        Err(err) => Err(format!("read: {err}")),
    }
}

/// Attempt a single request on a fresh connection without panicking.
fn try_request(server: &common::Server, value: Value, timeout: Duration) -> Result<Value, String> {
    let mut conn = server.connect();
    try_request_on(&mut conn, value, timeout)
}

/// Attempt one ping and return it only on a pong.
fn try_ping(server: &common::Server, id: u64) -> Result<Value, String> {
    match try_request(
        server,
        request(json!(id), "ping", Some(json!({}))),
        Duration::from_secs(2),
    ) {
        Ok(response)
            if response.get("error").is_none()
                && response
                    .get("result")
                    .and_then(|result| result.get("pong"))
                    .and_then(Value::as_bool)
                    == Some(true) =>
        {
            Ok(response)
        }
        Ok(other) => Err(format!("{other}")),
        Err(err) => Err(err),
    }
}

// ---------------------------------------------------------------------------
// Core methods
// ---------------------------------------------------------------------------

#[test]
fn hello_reports_identity_defaults_and_capabilities() {
    let server = start_unix("hello", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "hello", Some(json!({}))));
    assert_eq!(response["id"], json!(1));
    let hello = expect_ok(&response);

    assert_eq!(hello["name"], "mohawk-fabric-afxd");
    assert_eq!(hello["version"], "0.2.0");
    assert_eq!(hello["api_version"], 1);
    assert_eq!(hello["negotiated_api_version"], 1);
    assert_eq!(hello["protocol"], "mohawk.afxd");
    assert_eq!(hello["active_transport"], "unix");
    assert_eq!(hello["zero_copy"], false);

    let capabilities = hello["capabilities"]
        .as_array()
        .expect("hello.result.capabilities must be an array");
    for token in [
        "jsonrpc-2.0",
        "batch",
        "notifications",
        "health",
        "metrics",
        "unix-socket",
    ] {
        assert!(
            capabilities.contains(&json!(token)),
            "capabilities missing {token}: {capabilities:?}"
        );
    }
    assert!(
        !capabilities.contains(&json!("tcp-loopback")),
        "a Unix-socket hello must not advertise tcp-loopback: {capabilities:?}"
    );

    let limits = &hello["limits"];
    assert_eq!(
        limits["max_frame_bytes"], 1048576,
        "default max_frame_bytes"
    );
    assert_eq!(limits["max_connections"], 256, "default max_connections");
    assert_eq!(limits["read_timeout_ms"], 30000, "default read_timeout_ms");
    assert_eq!(
        limits["write_timeout_ms"], 10000,
        "default write_timeout_ms"
    );
}

#[test]
fn ping_supports_omitted_and_empty_params() {
    let server = start_unix("ping", &[]);
    let mut conn = server.connect();

    let empty = ping(&mut conn, 1);
    assert_eq!(empty["id"], json!(1));

    let omitted = conn.request(&request(json!(2), "ping", None));
    assert_eq!(expect_ok(&omitted)["pong"], true);
    assert_eq!(omitted["id"], json!(2));
}

#[test]
fn capabilities_reports_configuration() {
    let server = start_unix("capabilities", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "capabilities", Some(json!({}))));
    assert_eq!(response["id"], json!(1));
    let caps = expect_ok(&response);

    assert_eq!(caps["api_version"], 1);
    assert_eq!(caps["min_api_version"], 1);
    assert_eq!(caps["max_api_version"], 1);
    assert_eq!(caps["active_transport"], "unix");
    assert_eq!(caps["transport"], "unix");
    assert_eq!(caps["max_frame_bytes"], 1048576);
    assert_eq!(caps["max_connections"], 256);
    assert_eq!(caps["read_timeout_ms"], 30000);
    assert_eq!(caps["write_timeout_ms"], 10000);
    assert_eq!(caps["idle_timeout_ms"], caps["read_timeout_ms"]);
    assert_eq!(caps["zero_copy"], false);
    assert_eq!(caps["auth"], "none");
    for key in ["batch", "notifications", "health", "metrics"] {
        assert_eq!(caps[key], true, "capabilities.{key} must be true");
    }
}

#[test]
fn health_reports_ready() {
    let server = start_unix("health", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "health", Some(json!({}))));
    assert_eq!(response["id"], json!(1));
    let health = expect_ok(&response);
    assert_eq!(health["status"], "ok");
    assert_eq!(health["ready"], true);
    assert_eq!(health["version"], "0.2.0");
    assert_eq!(health["api_version"], 1);
    assert_eq!(health["active_transport"], "unix");
}

#[test]
fn metrics_exposes_counters() {
    let server = start_tcp("metrics", &[]);
    let mut conn = server.connect();

    ping(&mut conn, 1);
    let response = conn.request(&request(json!(2), "metrics", Some(json!({}))));
    let metrics = expect_ok(&response);
    assert_eq!(response["id"], json!(2));

    for key in [
        "version",
        "api_version",
        "active_transport",
        "uptime_secs",
        "connections_accepted",
        "connections_active",
        "connections_closed",
        "requests_total",
        "responses_ok",
        "responses_error",
        "parse_errors",
        "invalid_requests",
        "oversized_frames",
        "timeouts",
        "notifications",
        "bytes_read",
        "bytes_written",
    ] {
        assert!(
            metrics.get(key).is_some(),
            "metrics missing {key}: {metrics}"
        );
    }

    assert_eq!(metrics["api_version"], 1);
    assert_eq!(metrics["active_transport"], "tcp");
    assert_eq!(metrics["version"], "0.2.0");
    assert!(
        metrics["uptime_secs"].is_number(),
        "uptime_secs must be a number"
    );

    let counters = [
        "connections_accepted",
        "connections_active",
        "connections_closed",
        "requests_total",
        "responses_ok",
        "responses_error",
        "parse_errors",
        "invalid_requests",
        "oversized_frames",
        "timeouts",
        "notifications",
        "bytes_read",
        "bytes_written",
    ];
    for key in counters {
        assert!(
            metrics[key].is_number(),
            "metrics.{key} must be a number, got {}",
            metrics[key]
        );
    }

    assert!(
        metrics["responses_ok"].as_u64().unwrap_or(0) >= 1,
        "responses_ok should count the successful ping/metrics: {metrics}"
    );
    assert!(
        metrics["requests_total"].as_u64().unwrap_or(0) >= 1,
        "requests_total should count requests: {metrics}"
    );
    assert_eq!(
        metrics["responses_error"], 0,
        "unexpected errors: {metrics}"
    );
    assert_eq!(
        metrics["parse_errors"], 0,
        "unexpected parse errors: {metrics}"
    );
    assert_eq!(
        metrics["invalid_requests"], 0,
        "unexpected invalid requests: {metrics}"
    );
    assert_eq!(
        metrics["oversized_frames"], 0,
        "unexpected oversized frames: {metrics}"
    );
    assert_eq!(metrics["timeouts"], 0, "unexpected timeouts: {metrics}");
    assert_eq!(
        metrics["notifications"], 0,
        "unexpected notifications: {metrics}"
    );
    assert!(
        metrics["bytes_read"].as_u64().unwrap_or(0) > 0,
        "bytes_read should be positive: {metrics}"
    );
    assert!(
        metrics["bytes_written"].as_u64().unwrap_or(0) > 0,
        "bytes_written should be positive: {metrics}"
    );
}

#[test]
fn hello_echoes_custom_limits() {
    let server = start_unix(
        "custom-limits",
        &[
            "--max-frame-bytes",
            "4096",
            "--max-connections",
            "8",
            "--read-timeout-ms",
            "2500",
            "--write-timeout-ms",
            "3500",
        ],
    );
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "hello", Some(json!({}))));
    let hello = expect_ok(&response);
    assert_eq!(hello["limits"]["max_frame_bytes"], 4096);
    assert_eq!(hello["limits"]["max_connections"], 8);
    assert_eq!(hello["limits"]["read_timeout_ms"], 2500);
    assert_eq!(hello["limits"]["write_timeout_ms"], 3500);
}

// ---------------------------------------------------------------------------
// api_version negotiation
// ---------------------------------------------------------------------------

#[test]
fn api_version_missing_defaults_to_one() {
    let server = start_unix("api-version-missing", &[]);
    let mut conn = server.connect();

    let omitted = conn.request(&request(json!(1), "hello", None));
    let hello = expect_ok(&omitted);
    assert_eq!(hello["api_version"], 1);
    assert_eq!(hello["negotiated_api_version"], 1);

    let empty = conn.request(&request(json!(2), "hello", Some(json!({}))));
    assert_eq!(expect_ok(&empty)["negotiated_api_version"], 1);
}

#[test]
fn api_version_one_accepted() {
    let server = start_unix("api-version-one", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "hello", Some(json!({"api_version": 1}))));
    let hello = expect_ok(&response);
    assert_eq!(hello["negotiated_api_version"], 1);
    assert_eq!(hello["api_version"], 1);
}

#[test]
fn api_version_two_rejected() {
    let server = start_unix("api-version-two", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "hello", Some(json!({"api_version": 2}))));
    expect_error(&response, -32602);
    assert_eq!(response["id"], json!(1));
    let message = response["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("error message missing: {response}"));
    assert!(
        message.contains("api_version"),
        "error message should mention api_version: {message}"
    );
}

// ---------------------------------------------------------------------------
// Strict JSON-RPC 2.0
// ---------------------------------------------------------------------------

#[test]
fn missing_jsonrpc_is_invalid_request() {
    let server = start_unix("missing-jsonrpc", &[]);
    let mut conn = server.connect();

    let response = conn.request(&json!({"id": 1, "method": "ping", "params": {}}));
    expect_error(&response, -32600);
    assert_eq!(
        response["id"],
        json!(1),
        "invalid request should echo a valid id"
    );
}

#[test]
fn jsonrpc_one_zero_is_invalid_request() {
    let server = start_unix("jsonrpc-1", &[]);
    let mut conn = server.connect();

    let response = conn.request(&json!({
        "jsonrpc": "1.0",
        "id": 1,
        "method": "ping",
        "params": {}
    }));
    expect_error(&response, -32600);
    assert_eq!(response["id"], json!(1));
}

#[test]
fn non_object_top_level_is_invalid_request() {
    let server = start_unix("non-object", &[]);
    let mut conn = server.connect();

    for payload in [b"null\n".as_slice(), b"\"x\"\n", b"42\n"] {
        conn.write_raw(payload).expect("write non-object value");
        let response = conn.read_response();
        expect_error(&response, -32600);
        assert_eq!(
            response["id"],
            Value::Null,
            "non-object requests must use id null"
        );
    }
}

#[test]
fn invalid_id_types_are_invalid_request() {
    let server = start_unix("bad-id", &[]);
    let mut conn = server.connect();

    for id in [json!(true), json!({}), json!([])] {
        let response = conn.request(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "ping",
            "params": {}
        }));
        expect_error(&response, -32600);
        assert_eq!(
            response["id"],
            Value::Null,
            "invalid id types must produce id null, got {response}"
        );
    }
}

#[test]
fn malformed_json_is_parse_error_and_server_survives() {
    let server = start_unix("malformed", &[]);
    let mut conn = server.connect();

    conn.write_raw(b"this is not json\n")
        .expect("write malformed JSON");
    let response = conn.read_response();
    expect_error(&response, -32700);
    assert_eq!(response["id"], Value::Null, "parse errors must use id null");

    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(
        expect_ok(&pong)["pong"],
        true,
        "server must survive a parse error: {pong}"
    );
}

#[test]
fn invalid_utf8_is_parse_error_or_close_and_server_survives() {
    let server = start_unix("invalid-utf8", &[]);
    let mut conn = server.connect();

    conn.write_raw(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\",\"x\":\"\xff\"}\n")
        .expect("write invalid UTF-8");

    let still_open = match conn.read_line() {
        Ok(line) => {
            let response: Value = serde_json::from_str(&line)
                .unwrap_or_else(|err| panic!("invalid UTF-8 did not yield JSON ({line:?}): {err}"));
            expect_error(&response, -32700);
            assert_eq!(response["id"], Value::Null);
            true
        }
        Err(err)
            if matches!(
                err.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
            ) =>
        {
            false
        }
        Err(err) => panic!("unexpected error reading invalid UTF-8 response: {err}"),
    };

    let mut ping_conn = if still_open { conn } else { server.connect() };
    let pong = ping_conn.request(&request(json!(2), "ping", Some(json!({}))));
    assert_eq!(
        expect_ok(&pong)["pong"],
        true,
        "server must survive invalid UTF-8: {pong}"
    );
}

#[test]
fn empty_lines_are_ignored() {
    let server = start_unix("empty-lines", &[]);
    let mut conn = server.connect();

    conn.write_raw(b"\n\n").expect("write empty lines");
    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(
        expect_ok(&pong)["pong"],
        true,
        "empty lines must be ignored, got: {pong}"
    );
}

#[test]
fn notification_produces_no_response() {
    let server = start_unix("notification", &[]);
    let mut conn = server.connect();

    conn.send(&json!({"jsonrpc": "2.0", "method": "ping"}));
    assert_silent(&mut conn, 500);

    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(expect_ok(&pong)["pong"], true);
}

#[test]
fn batch_valid_preserves_order() {
    let server = start_unix("batch-valid", &[]);
    let mut conn = server.connect();

    let batch = json!([
        {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}},
        {"jsonrpc": "2.0", "id": 2, "method": "ping"},
        {"jsonrpc": "2.0", "id": 3, "method": "ping", "params": {}}
    ]);
    conn.write_line(&batch.to_string()).expect("write batch");
    let responses = conn.read_batch();

    assert_eq!(responses.len(), 3, "batch response length: {responses:?}");
    for (expected_id, response) in [1, 2, 3].into_iter().zip(responses) {
        assert_eq!(
            response["id"],
            json!(expected_id),
            "out-of-order batch response"
        );
        assert_eq!(expect_ok(&response)["pong"], true);
    }
}

#[test]
fn empty_batch_is_invalid_request() {
    let server = start_unix("empty-batch", &[]);
    let mut conn = server.connect();

    let response = conn.request(&json!([]));
    expect_error(&response, -32600);
    assert_eq!(response["id"], Value::Null);
}

#[test]
fn batch_mixed_notifications_and_requests() {
    let server = start_unix("batch-mixed", &[]);
    let mut conn = server.connect();

    let batch = json!([
        {"jsonrpc": "2.0", "method": "ping"},
        {"jsonrpc": "2.0", "id": 7, "method": "ping", "params": {}}
    ]);
    conn.write_line(&batch.to_string())
        .expect("write mixed batch");
    let responses = conn.read_batch();

    assert_eq!(
        responses.len(),
        1,
        "notifications must be omitted: {responses:?}"
    );
    assert_eq!(responses[0]["id"], json!(7));
    assert_eq!(expect_ok(&responses[0])["pong"], true);
}

#[test]
fn batch_of_only_notifications_is_silent() {
    let server = start_unix("batch-notifications", &[]);
    let mut conn = server.connect();

    let batch = json!([
        {"jsonrpc": "2.0", "method": "ping"},
        {"jsonrpc": "2.0", "method": "ping"}
    ]);
    conn.write_line(&batch.to_string())
        .expect("write notification batch");
    assert_silent(&mut conn, 500);

    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(expect_ok(&pong)["pong"], true);
}

#[test]
fn batch_partial_errors_are_per_entry() {
    let server = start_unix("batch-partial", &[]);
    let mut conn = server.connect();

    let batch = json!([
        {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}},
        {"id": 2, "method": "ping", "params": {}},
        5
    ]);
    conn.write_line(&batch.to_string())
        .expect("write partial batch");
    let responses = conn.read_batch();

    assert_eq!(
        responses.len(),
        3,
        "partial batch must answer every entry: {responses:?}"
    );
    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(expect_ok(&responses[0])["pong"], true);

    expect_error(&responses[1], -32600);
    assert_eq!(
        responses[1]["id"],
        json!(2),
        "invalid entry should echo its id"
    );

    expect_error(&responses[2], -32600);
    assert_eq!(
        responses[2]["id"],
        Value::Null,
        "non-object entry must use id null"
    );
}

#[test]
fn unknown_method_returns_method_not_found() {
    let server = start_unix("unknown-method", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "no-such-method", Some(json!({}))));
    expect_error(&response, -32601);
    assert_eq!(response["id"], json!(1));
    assert!(
        response["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "unknown method error needs a message: {response}"
    );
}

#[test]
fn invalid_params_shape_returns_invalid_params() {
    let server = start_unix("invalid-params", &[]);
    let mut conn = server.connect();

    let bad_string = conn.request(&request(json!(1), "ping", Some(json!("not-an-object"))));
    expect_error(&bad_string, -32602);
    assert_eq!(bad_string["id"], json!(1));

    let bad_number = conn.request(&request(json!(2), "hello", Some(json!(7))));
    expect_error(&bad_number, -32602);
    assert_eq!(bad_number["id"], json!(2));
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

#[test]
fn auth_missing_wrong_and_correct() {
    let server = start_authenticated_unix("auth-basic");
    let mut conn = server.connect();

    let missing = conn.request(&request(json!(1), "ping", Some(json!({}))));
    expect_error(&missing, -32001);
    assert_eq!(missing["id"], json!(1), "auth failure should echo the id");

    let wrong = conn.request(&request(
        json!(2),
        "ping",
        Some(json!({"auth": "wrong-token"})),
    ));
    expect_error(&wrong, -32001);
    assert_eq!(wrong["id"], json!(2));
    assert!(
        !wrong.to_string().contains(TOKEN),
        "auth error leaked the token: {wrong}"
    );

    let hello_missing = conn.request(&request(json!(3), "hello", None));
    expect_error(&hello_missing, -32001);

    let ok = conn.request(&request(json!(4), "ping", Some(json!({"auth": TOKEN}))));
    assert_eq!(expect_ok(&ok)["pong"], true);

    let hello = conn.request(&request(json!(5), "hello", Some(json!({"auth": TOKEN}))));
    let hello = expect_ok(&hello);
    assert_eq!(hello["api_version"], 1);
    assert!(
        !hello.to_string().contains(TOKEN),
        "hello response leaked the token"
    );

    let caps = conn.request(&request(
        json!(6),
        "capabilities",
        Some(json!({"auth": TOKEN})),
    ));
    assert_eq!(expect_ok(&caps)["auth"], "token");
}

#[test]
fn auth_required_per_batch_entry() {
    let server = start_authenticated_unix("auth-batch");
    let mut conn = server.connect();

    let batch = json!([
        {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}},
        {"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {"auth": TOKEN}}
    ]);
    conn.write_line(&batch.to_string())
        .expect("write auth batch");
    let responses = conn.read_batch();

    assert_eq!(
        responses.len(),
        2,
        "batch must answer every entry: {responses:?}"
    );
    expect_error(&responses[0], -32001);
    assert_eq!(responses[0]["id"], json!(1));
    assert_eq!(expect_ok(&responses[1])["pong"], true);
    assert_eq!(responses[1]["id"], json!(2));
}

#[test]
fn auth_required_over_tcp_loopback() {
    let server = start_authenticated_tcp("auth-tcp");
    let mut conn = server.connect();

    let missing = conn.request(&request(json!(1), "ping", Some(json!({}))));
    expect_error(&missing, -32001);

    let ok = conn.request(&request(json!(2), "ping", Some(json!({"auth": TOKEN}))));
    assert_eq!(expect_ok(&ok)["pong"], true);
}

#[test]
fn unauthenticated_notification_is_dropped() {
    let server = start_authenticated_unix("auth-notification");
    let mut conn = server.connect();

    conn.send(&json!({"jsonrpc": "2.0", "method": "ping"}));
    assert_silent_or_close(&mut conn, 500);

    let mut authed = server.connect();
    let pong = authed.request(&request(json!(1), "ping", Some(json!({"auth": TOKEN}))));
    assert_eq!(expect_ok(&pong)["pong"], true);
}

#[test]
fn authenticated_notification_is_dropped() {
    let server = start_authenticated_unix("auth-notification-ok");
    let mut conn = server.connect();

    conn.send(&json!({"jsonrpc": "2.0", "method": "ping", "params": {"auth": TOKEN}}));
    assert_silent(&mut conn, 500);

    let pong = conn.request(&request(json!(1), "ping", Some(json!({"auth": TOKEN}))));
    assert_eq!(expect_ok(&pong)["pong"], true);
}

// ---------------------------------------------------------------------------
// Frame and connection limits
// ---------------------------------------------------------------------------

/// Build a ping request whose JSON line is exactly `id_len` bytes longer than
/// the same request with an empty-string id (ids are plain ASCII, so lengths
/// are exact).
fn frame_with_id_len(id_len: usize, method: &str) -> String {
    let id = "x".repeat(id_len);
    serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {}}).to_string()
}

fn frame_exactly(max: usize, method: &str) -> String {
    let base = frame_with_id_len(0, method).len();
    let id_len = max.checked_sub(base).unwrap_or_else(|| {
        panic!("max frame {max} is too small for a {method} request (base {base})")
    });
    let frame = frame_with_id_len(id_len, method);
    assert_eq!(frame.len(), max, "frame length {} != {max}", frame.len());
    frame
}

#[test]
fn max_frame_boundary_and_over_limit() {
    let server = start_unix("max-frame", &["--max-frame-bytes", "512"]);
    let mut conn = server.connect();
    let response = conn.request(&request(json!(1), "hello", Some(json!({}))));
    let hello = expect_ok(&response);
    assert_eq!(hello["limits"]["max_frame_bytes"], 512);

    let boundary = frame_exactly(512, "ping");
    conn.write_line(&boundary).expect("write boundary frame");
    let response: Value = serde_json::from_str(&conn.read_line().expect("read boundary response"))
        .expect("parse boundary response");
    assert_eq!(
        expect_ok(&response)["pong"],
        true,
        "a frame exactly max-frame-bytes must be accepted"
    );

    let over = frame_exactly(513, "ping");
    assert_eq!(over.len(), 513);
    let mut oversized = server.connect();
    oversized.write_line(&over).expect("write oversized frame");
    let response: Value =
        serde_json::from_str(&oversized.read_line().expect("read oversized response"))
            .expect("parse oversized response");
    expect_error(&response, -32600);
    assert_eq!(
        response["id"],
        Value::Null,
        "oversized frame errors must use id null"
    );
    assert_eof(&mut oversized);
}

#[test]
fn max_connections_rejects_extra_and_frees_capacity() {
    let server = start_unix_ready("max-connections", &["--max-connections", "2"]);
    let mut first = server.connect();
    let mut second = server.connect();

    assert_eq!(
        expect_ok(&first.request(&request(json!(1), "ping", Some(json!({})))))["pong"],
        true
    );
    assert_eq!(
        expect_ok(&second.request(&request(json!(2), "ping", Some(json!({})))))["pong"],
        true
    );

    let mut third = server.connect();
    assert_not_pong(&mut third, "third connection");

    drop(third);
    drop(first);

    // Closing idle connections may take a moment to be reclaimed. Retry the
    // fourth connection for up to ~2s instead of relying on a fixed sleep; if
    // the server leaks capacity, the failure includes metrics so the leak is
    // visible rather than looking like a timing flake.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut last_error = String::new();
    let mut pong = None;
    while Instant::now() < deadline {
        match try_ping(&server, 3) {
            Ok(response) => {
                pong = Some(response);
                break;
            }
            Err(err) => {
                last_error = err;
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    let pong = pong.unwrap_or_else(|| {
        let metrics = try_request_on(
            &mut second,
            request(json!(99), "metrics", Some(json!({}))),
            Duration::from_secs(2),
        );
        panic!(
            "capacity was not released after closing idle connections \
             (last attempt: {last_error}); metrics on surviving connection: {metrics:?}"
        );
    });
    assert_eq!(expect_ok(&pong)["pong"], true);
}

#[test]
fn read_timeout_closes_partial_line_and_counts() {
    let server = start_tcp("read-timeout", &["--read-timeout-ms", "300"]);
    let mut conn = server.connect();
    conn.write_raw(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"pi")
        .expect("write partial line");

    assert!(
        await_eof(&mut conn, Duration::from_secs(5)),
        "server did not close a partial line within the read timeout"
    );

    let mut metrics_conn = server.connect();
    let response = metrics_conn.request(&request(json!(2), "metrics", Some(json!({}))));
    let metrics = expect_ok(&response);
    let timeouts = metrics["timeouts"]
        .as_u64()
        .unwrap_or_else(|| panic!("metrics.timeouts missing or not unsigned: {metrics}"));
    assert!(
        timeouts >= 1,
        "expected timeouts >= 1 after a partial read, got {timeouts} in {metrics}"
    );
}

#[test]
fn tcp_nodelay_low_latency_regression() {
    let server = start_tcp("latency", &[]);
    let mut conn = server.connect();

    let samples = 25;
    let mut durations: Vec<Duration> = Vec::with_capacity(samples);
    for id in 1..=samples {
        let request = request(json!(id), "ping", Some(json!({})));
        let start = Instant::now();
        conn.write_line(&request.to_string()).expect("write ping");
        let line = conn.read_line().expect("read ping");
        durations.push(start.elapsed());
        let response: Value = serde_json::from_str(&line).expect("parse ping response");
        assert_eq!(expect_ok(&response)["pong"], true, "ping {id} failed");
    }

    let avg = durations.iter().map(Duration::as_secs_f64).sum::<f64>() / samples as f64;
    let max = durations
        .iter()
        .map(|duration| duration.as_secs_f64())
        .fold(0.0_f64, |acc, value| acc.max(value));

    // Regression guard for the old ~41 ms loopback round trip (Nagle/delayed
    // ACK without TCP_NODELAY). Loopback with NODELAY should be sub-millisecond;
    // 15 ms is a generous ceiling that still fails the old baseline by a wide
    // margin. CI note: a heavily loaded runner can produce scheduling spikes,
    // so a single rerun is the first diagnostic before calling this a
    // regression; the average threshold is the meaningful signal.
    assert!(
        avg < 15.0,
        "average ping {avg:.3} ms exceeds 15 ms (max {max:.3} ms); is TCP_NODELAY set?"
    );
    assert!(
        max < 15.0,
        "max ping {max:.3} ms exceeds 15 ms (avg {avg:.3} ms)"
    );
}

// ---------------------------------------------------------------------------
// Socket lifecycle and transport selection
// ---------------------------------------------------------------------------

#[test]
fn socket_mode_is_0660_under_umask022() {
    use std::os::unix::fs::PermissionsExt;

    let server = start_unix_umask022("socket-mode");
    let mode = fs::metadata(server.socket())
        .expect("stat socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o660,
        "socket mode should be 0660 under umask 022, got {mode:o}"
    );

    let mut conn = server.connect();
    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(expect_ok(&pong)["pong"], true);
}

#[test]
fn socket_and_tcp_together_exit_2() {
    let dir = TempDir::new("both-flags");
    let socket = dir.path().join("both.sock");
    let socket = socket.to_str().expect("socket path is UTF-8");
    let output = run_cli_expect(&["--socket", socket, "--tcp", "127.0.0.1:0"], 2);
    assert!(
        !output.stdout.contains("listening"),
        "plugin must not listen when --socket and --tcp are both given"
    );
}

#[test]
fn version_prints_package_version() {
    let output = run_cli_expect(&["--version"], 0);
    assert_eq!(
        output.stdout.trim(),
        "mohawk-fabric-afxd 0.2.0",
        "unexpected --version output: {:?}",
        output.stdout
    );
}

#[test]
fn help_exits_zero_and_documents_options() {
    let output = run_cli_expect(&["--help"], 0);
    for flag in [
        "--socket",
        "--tcp",
        "--version",
        "--help",
        "--max-frame-bytes",
        "--max-connections",
        "--read-timeout-ms",
        "--write-timeout-ms",
        "--graceful-timeout-ms",
        "--auth-token-file",
        "--auth-token-env",
        "--log-level",
        "--log-format",
        "--ready-file",
        "--socket-mode",
    ] {
        assert!(
            output.stdout.contains(flag),
            "help is missing {flag}\n{}",
            output.stdout
        );
    }
}

#[test]
fn unknown_and_missing_arguments_exit_2() {
    for args in [
        &["--definitely-unknown"][..],
        &["--socket"][..],
        &["--max-frame-bytes"][..],
    ] {
        let output = run_cli_expect(args, 2);
        assert!(
            !output.stderr.trim().is_empty(),
            "expected a stderr message for {args:?}"
        );
    }
}

#[test]
fn runtime_bind_failure_exits_1() {
    let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker port");
    let addr = blocker.local_addr().expect("blocker address").to_string();
    let output = run_cli_expect(&["--tcp", &addr], 1);
    assert!(
        !output.stderr.trim().is_empty(),
        "expected a stderr bind error, got stdout: {}",
        output.stdout
    );
}

#[test]
fn non_loopback_without_token_exits_2() {
    // Fail closed: a non-loopback TCP bind without a token must refuse to run.
    let output = run_cli_expect(&["--tcp", "0.0.0.0:0"], 2);
    assert_eq!(output.code, Some(2));
}

// ---------------------------------------------------------------------------
// Signals, stale sockets, ready files
// ---------------------------------------------------------------------------

#[test]
fn sigterm_exits_zero_and_removes_socket() {
    let mut server = start_unix("sigterm", &[]);
    let socket = server.socket().to_path_buf();

    let status = server.terminate();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGTERM should exit 0, got {status:?}\nserver stderr:\n{}",
        server.stderr()
    );
    assert!(
        !socket.exists(),
        "Unix socket should be removed after clean shutdown: {}",
        socket.display()
    );
}

#[test]
fn sigterm_drains_active_connection() {
    let mut server = start_unix("sigterm-drain", &["--graceful-timeout-ms", "1000"]);
    let _active = server.connect();
    let socket = server.socket().to_path_buf();

    let status = server.terminate();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGTERM with an active connection should exit 0, got {status:?}\nserver stderr:\n{}",
        server.stderr()
    );
    assert!(
        !socket.exists(),
        "Unix socket should be removed after draining: {}",
        socket.display()
    );
}

#[test]
fn stale_socket_is_replaced() {
    let dir = TempDir::new("stale-socket");
    let socket = dir.path().join("stale.sock");
    {
        let listener = UnixListener::bind(&socket).expect("bind stale socket");
        drop(listener);
    }
    assert!(
        socket.exists(),
        "stale socket setup failed: {} still exists",
        socket.display()
    );

    let server = start_unix_path("stale-server", &socket, &[]);
    let mut conn = server.connect();
    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(
        expect_ok(&pong)["pong"],
        true,
        "stale socket was not replaced: {pong}"
    );
}

fn socket_identity(path: &Path) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;

    let metadata = fs::metadata(path).expect("stat socket");
    (metadata.dev(), metadata.ino())
}

#[test]
fn live_socket_is_not_stolen() {
    let first = start_unix("live-a", &[]);
    let socket = first.socket().to_path_buf();
    let identity = socket_identity(&socket);

    let mut second = start_unix_path("live-b", &socket, &[]);
    let status = second.wait_exit(Duration::from_secs(5));
    assert!(
        !status.success(),
        "second server should refuse a live socket, got {status:?}"
    );
    assert_eq!(
        socket_identity(&socket),
        identity,
        "second server replaced the live socket"
    );

    drop(second);
    let mut conn = first.connect();
    let pong = conn.request(&request(json!(1), "ping", Some(json!({}))));
    assert_eq!(
        expect_ok(&pong)["pong"],
        true,
        "original server stopped working after a refused second server: {pong}"
    );
}

#[test]
fn ready_file_reports_actual_tcp_port() {
    let server = start_tcp("ready", &[]);
    let ready = server
        .ready_path()
        .expect("TCP server should have a ready file")
        .to_path_buf();
    let content = fs::read_to_string(&ready).expect("read ready file");
    let line = content.lines().next().unwrap_or("").trim();
    assert!(
        line.starts_with("tcp "),
        "ready file should start with 'tcp ': {content:?}"
    );
    let addr: SocketAddr = line["tcp ".len()..]
        .parse()
        .unwrap_or_else(|err| panic!("invalid ready file address: {err}"));
    assert_ne!(
        addr.port(),
        0,
        "ready file must report the actual bound port"
    );
    assert_eq!(addr, server.addr());
    assert_eq!(addr.ip().to_string(), "127.0.0.1");

    let mut conn = server.connect();
    let response = conn.request(&request(json!(1), "hello", Some(json!({}))));
    let hello = expect_ok(&response);
    assert_eq!(hello["active_transport"], "tcp");
    let capabilities = hello["capabilities"]
        .as_array()
        .expect("capabilities array");
    assert!(
        capabilities.contains(&json!("tcp-loopback")),
        "TCP hello must advertise tcp-loopback: {capabilities:?}"
    );
    assert!(
        !capabilities.contains(&json!("unix-socket")),
        "TCP hello must not advertise unix-socket: {capabilities:?}"
    );

    // Pipelined request on the ready-file connection.
    conn.write_line(&json!({"jsonrpc": "2.0", "id": 2, "method": "ping"}).to_string())
        .expect("write pipelined ping");
    let line = conn.read_line().expect("read pipelined pong");
    let response: Value = serde_json::from_str(&line).expect("parse pipelined pong");
    assert_eq!(expect_ok(&response)["pong"], true);
}

#[test]
fn non_loopback_with_token_starts() {
    let server = start_authenticated_tcp_on("nonloopback-token", "0.0.0.0:0");
    let mut conn = server.connect_loopback();

    let response = conn.request(&request(
        json!(1),
        "hello",
        Some(json!({"api_version": 1, "auth": TOKEN})),
    ));
    let hello = expect_ok(&response);
    assert_eq!(hello["active_transport"], "tcp");

    let no_auth = conn.request(&request(json!(2), "ping", Some(json!({}))));
    expect_error(&no_auth, -32001);
}

// ---------------------------------------------------------------------------
// Pipelining and cleanup
// ---------------------------------------------------------------------------

#[test]
fn pipelining_serves_multiple_requests() {
    let server = start_unix("pipelining", &[]);
    let mut conn = server.connect();

    let payload = format!(
        "{}\n{}\n{}\n",
        request(json!(1), "ping", Some(json!({}))),
        request(json!(2), "ping", Some(json!({}))),
        request(json!(3), "ping", Some(json!({})))
    );
    conn.write_raw(payload.as_bytes())
        .expect("write pipelined requests");

    for expected_id in 1..=3 {
        let line = conn.read_line().expect("read pipelined response");
        let response: Value = serde_json::from_str(&line).expect("parse pipelined response");
        assert_eq!(
            response["id"],
            json!(expected_id),
            "out-of-order pipelined response"
        );
        assert_eq!(expect_ok(&response)["pong"], true);
    }
}

#[test]
fn drop_removes_temp_dir_and_reaps_child() {
    let server = start_unix("cleanup-normal", &[]);
    let dir = server.temp_dir().to_path_buf();
    let pid = server.child_id();

    drop(server);

    assert!(!dir.exists(), "temp dir was not removed: {dir:?}");
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "child {pid} was not reaped after Drop"
    );
}

#[test]
fn drop_cleans_up_after_panic() {
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let server = start_unix("cleanup-panic", &[]);
        let dir = server.temp_dir().to_path_buf();
        let pid = server.child_id();
        tx.send((dir, pid)).expect("report server path");
        panic!("intentional panic to exercise Server::drop");
    });

    let (dir, pid) = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("server did not start");
    assert!(handle.join().is_err(), "worker thread should have panicked");

    assert!(
        !dir.exists(),
        "temp dir was not cleaned up after panic: {dir:?}"
    );
    #[cfg(target_os = "linux")]
    assert!(
        !Path::new(&format!("/proc/{pid}")).exists(),
        "child {pid} was not reaped after panic cleanup"
    );
}
