#![cfg(unix)]

//! Transport smoke tests.
//!
//! The exhaustive JSON-RPC/transport matrix lives in conformance.rs; these two
//! tests keep a fast smoke check for the Unix and TCP transports.

mod common;

use common::{expect_ok, request, start_tcp, start_unix};
use serde_json::json;

#[test]
fn unix_socket_hello() {
    let server = start_unix("ipc-unix", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(1), "hello", Some(json!({}))));
    assert_eq!(response["id"], json!(1));
    let hello = expect_ok(&response);
    assert_eq!(hello["name"], "mohawk-fabric-afxd");
    assert_eq!(hello["version"], "0.2.0");
    assert_eq!(hello["protocol"], "mohawk.afxd");
    assert_eq!(hello["api_version"], 1);
    assert_eq!(hello["negotiated_api_version"], 1);
    assert_eq!(hello["active_transport"], "unix");
}

#[test]
fn tcp_loopback_ping() {
    let server = start_tcp("ipc-tcp", &[]);
    let mut conn = server.connect();

    let response = conn.request(&request(json!(2), "ping", Some(json!({}))));
    assert_eq!(response["id"], json!(2));
    assert_eq!(expect_ok(&response)["pong"], true);
}
