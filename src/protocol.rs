//! Strict JSON-RPC 2.0 dispatch.
//!
//! The wire format is newline-delimited JSON. This module is intentionally
//! independent of the transport so it can be unit-tested without sockets and so
//! the core/plugin contract stays stable.

use crate::stats::Stats;
use serde_json::{json, Value};

pub const API_VERSION: u32 = 1;
pub const PROTOCOL: &str = "mohawk.afxd";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Unix,
    Tcp,
}

impl Transport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unix => "unix",
            Self::Tcp => "tcp",
        }
    }

    pub fn capability_token(self, loopback: bool) -> &'static str {
        match self {
            Self::Unix => "unix-socket",
            Self::Tcp if loopback => "tcp-loopback",
            Self::Tcp => "tcp-remote",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMode {
    None,
    Token,
}

#[derive(Clone)]
pub struct ApiInfo {
    pub version: String,
    pub transport: Transport,
    pub loopback: bool,
    pub max_frame_bytes: usize,
    pub max_connections: usize,
    pub read_timeout_ms: u64,
    pub write_timeout_ms: u64,
    pub auth: AuthMode,
}

impl ApiInfo {
    pub fn auth_str(&self) -> &'static str {
        match self.auth {
            AuthMode::None => "none",
            AuthMode::Token => "token",
        }
    }
}

pub struct RequestContext<'a> {
    pub api: &'a ApiInfo,
    pub stats: &'a Stats,
    pub token: Option<&'a str>,
}

pub enum Outcome {
    Response(Value),
    Batch(Vec<Value>),
    Notification,
    /// Stop the connection without a response (used for auth failures on
    /// notifications, where replying would itself violate the notification rule).
    Close,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

fn id_for_error(id: Option<&Value>) -> Value {
    match id {
        Some(Value::String(_)) | Some(Value::Number(_)) => id.cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

pub fn error_response(id: Option<&Value>, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id_for_error(id),
        "error": { "code": code, "message": message },
    })
}

fn check_empty_params(
    params: Option<&Value>,
    allow_auth: bool,
    method: &str,
) -> Result<(), (i64, String)> {
    let Some(params) = params else {
        return Ok(());
    };
    let Some(object) = params.as_object() else {
        return Err((-32602, format!("{method}: params must be an object")));
    };
    for key in object.keys() {
        if key == "auth" && allow_auth {
            if !object.get("auth").is_some_and(|value| value.is_string()) {
                return Err((-32602, format!("{method}: auth must be a string")));
            }
            continue;
        }
        return Err((-32602, format!("{method}: unexpected parameter {key}")));
    }
    Ok(())
}

fn handle_hello(params: Option<&Value>, ctx: &RequestContext<'_>) -> Result<Value, (i64, String)> {
    let allow_auth = ctx.api.auth == AuthMode::Token;
    let allowed: &[&str] = if allow_auth {
        &["api_version", "auth"]
    } else {
        &["api_version"]
    };

    if let Some(params) = params {
        let object = params
            .as_object()
            .ok_or_else(|| (-32602, "hello: params must be an object".to_string()))?;
        for key in object.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err((-32602, format!("hello: unexpected parameter {key}")));
            }
        }
    }

    let requested = match params.and_then(|params| params.get("api_version")) {
        None => API_VERSION,
        Some(Value::Number(number)) => {
            let value = number.as_u64().ok_or_else(|| {
                (
                    -32602,
                    "hello: api_version must be an unsigned integer".to_string(),
                )
            })?;
            u32::try_from(value)
                .map_err(|_| (-32602, "hello: api_version is out of range".to_string()))?
        }
        Some(_) => return Err((-32602, "hello: api_version must be a number".to_string())),
    };

    if requested != API_VERSION {
        return Err((
            -32602,
            format!("unsupported api_version: {requested} (supported: {API_VERSION})"),
        ));
    }

    let mut capabilities = vec![
        json!("jsonrpc-2.0"),
        json!("batch"),
        json!("notifications"),
        json!("health"),
        json!("metrics"),
        json!(ctx.api.transport.capability_token(ctx.api.loopback)),
    ];
    if ctx.api.auth == AuthMode::Token {
        capabilities.push(json!("token-auth"));
    }

    Ok(json!({
        "name": "mohawk-fabric-afxd",
        "version": &ctx.api.version,
        "api_version": API_VERSION,
        "negotiated_api_version": requested,
        "protocol": PROTOCOL,
        "active_transport": ctx.api.transport.as_str(),
        "capabilities": capabilities,
        "zero_copy": false,
        "limits": {
            "max_frame_bytes": ctx.api.max_frame_bytes,
            "max_connections": ctx.api.max_connections,
            "read_timeout_ms": ctx.api.read_timeout_ms,
            "write_timeout_ms": ctx.api.write_timeout_ms,
        }
    }))
}

fn handle_capabilities(ctx: &RequestContext<'_>) -> Value {
    let mut features = vec![
        json!("jsonrpc-2.0"),
        json!("batch"),
        json!("notifications"),
        json!("health"),
        json!("metrics"),
        json!(ctx.api.transport.capability_token(ctx.api.loopback)),
    ];
    if ctx.api.auth == AuthMode::Token {
        features.push(json!("token-auth"));
    }

    json!({
        "protocol": PROTOCOL,
        "api_version": API_VERSION,
        "min_api_version": API_VERSION,
        "max_api_version": API_VERSION,
        "transport": ctx.api.transport.as_str(),
        "active_transport": ctx.api.transport.as_str(),
        "capabilities": features,
        "max_frame_bytes": ctx.api.max_frame_bytes,
        "max_connections": ctx.api.max_connections,
        "read_timeout_ms": ctx.api.read_timeout_ms,
        "write_timeout_ms": ctx.api.write_timeout_ms,
        "idle_timeout_ms": ctx.api.read_timeout_ms,
        "zero_copy": false,
        "auth": ctx.api.auth_str(),
        "batch": true,
        "notifications": true,
        "health": true,
        "metrics": true,
    })
}

fn handle_health(ctx: &RequestContext<'_>) -> Value {
    json!({
        "status": "ok",
        "ready": true,
        "version": &ctx.api.version,
        "api_version": API_VERSION,
        "active_transport": ctx.api.transport.as_str(),
    })
}

fn handle_metrics(ctx: &RequestContext<'_>) -> Value {
    let mut metrics = ctx.stats.snapshot(ctx.api);
    if let Value::Object(object) = &mut metrics {
        object.insert("pid".into(), json!(std::process::id()));
    }
    metrics
}

fn handle_single(value: Value, ctx: &RequestContext<'_>) -> Outcome {
    let Some(object) = value.as_object() else {
        ctx.stats.invalid_request();
        return Outcome::Response(error_response(
            None,
            -32600,
            "invalid request: expected a JSON object",
        ));
    };

    ctx.stats.request();

    let id_value = object.get("id");
    let is_notification = matches!(id_value, None | Some(Value::Null));
    let id_for_errors =
        id_value.filter(|value| matches!(value, Value::String(_) | Value::Number(_)));

    if !is_notification && !matches!(id_value, Some(Value::String(_)) | Some(Value::Number(_))) {
        ctx.stats.invalid_request();
        return Outcome::Response(error_response(
            None,
            -32600,
            "invalid request: id must be a string or number",
        ));
    }

    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        ctx.stats.invalid_request();
        return Outcome::Response(error_response(
            id_for_errors,
            -32600,
            "invalid request: jsonrpc must be \"2.0\"",
        ));
    }

    let method = match object.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            ctx.stats.invalid_request();
            return Outcome::Response(error_response(
                id_for_errors,
                -32600,
                "invalid request: method must be a string",
            ));
        }
    };

    let params = match object.get("params") {
        None | Some(Value::Null) => None,
        Some(Value::Object(_)) | Some(Value::Array(_)) => object.get("params"),
        Some(_) => {
            ctx.stats.invalid_request();
            return Outcome::Response(error_response(
                id_for_errors,
                -32602,
                "invalid params: params must be an object or array",
            ));
        }
    };

    // Authentication is checked before dispatch. A failed notification cannot
    // receive a response without violating the notification rules, so close it.
    if ctx.api.auth == AuthMode::Token {
        if let Some(Value::Array(_)) = params {
            ctx.stats.invalid_request();
            return Outcome::Response(error_response(
                id_for_errors,
                -32602,
                "auth requires object params",
            ));
        }
        let provided = params
            .and_then(|params| params.as_object())
            .and_then(|object| object.get("auth"))
            .and_then(Value::as_str);
        let authenticated = provided.is_some_and(|provided| {
            ctx.token
                .is_some_and(|token| constant_time_eq(provided.as_bytes(), token.as_bytes()))
        });
        if !authenticated {
            if is_notification {
                return Outcome::Close;
            }
            ctx.stats.response_error();
            return Outcome::Response(error_response(
                id_for_errors,
                -32001,
                "authentication required",
            ));
        }
    }

    let dispatch: Result<Value, (i64, String)> = (|| match method {
        "hello" => handle_hello(params, ctx),
        "ping" => {
            check_empty_params(params, ctx.api.auth == AuthMode::Token, method)?;
            Ok(json!({ "pong": true }))
        }
        "capabilities" => {
            check_empty_params(params, ctx.api.auth == AuthMode::Token, method)?;
            Ok(handle_capabilities(ctx))
        }
        "health" => {
            check_empty_params(params, ctx.api.auth == AuthMode::Token, method)?;
            Ok(handle_health(ctx))
        }
        "metrics" => {
            check_empty_params(params, ctx.api.auth == AuthMode::Token, method)?;
            Ok(handle_metrics(ctx))
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    })();

    match dispatch {
        Ok(result) => {
            if is_notification {
                ctx.stats.notification();
                Outcome::Notification
            } else {
                ctx.stats.response_ok();
                Outcome::Response(json!({
                    "jsonrpc": "2.0",
                    "id": id_for_errors,
                    "result": result,
                }))
            }
        }
        Err((code, message)) => {
            if is_notification {
                ctx.stats.notification();
                Outcome::Notification
            } else {
                ctx.stats.response_error();
                Outcome::Response(error_response(id_for_errors, code, &message))
            }
        }
    }
}

fn handle_batch(items: &[Value], ctx: &RequestContext<'_>) -> Outcome {
    if items.is_empty() {
        ctx.stats.invalid_request();
        return Outcome::Response(error_response(None, -32600, "invalid batch: empty batch"));
    }

    let mut responses = Vec::with_capacity(items.len());
    for item in items {
        match handle_single(item.clone(), ctx) {
            Outcome::Response(response) => responses.push(response),
            Outcome::Batch(_) => {
                responses.push(error_response(None, -32600, "invalid batch: nested batch"))
            }
            Outcome::Notification => {}
            Outcome::Close => return Outcome::Close,
        }
    }

    if responses.is_empty() {
        Outcome::Notification
    } else {
        Outcome::Batch(responses)
    }
}

pub fn handle_value(value: Value, ctx: &RequestContext<'_>) -> Outcome {
    match value {
        Value::Object(_) => handle_single(value, ctx),
        Value::Array(items) => handle_batch(&items, ctx),
        _ => {
            ctx.stats.invalid_request();
            Outcome::Response(error_response(
                None,
                -32600,
                "invalid request: expected a JSON object or array",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stats::Stats;
    use serde_json::json;

    fn ctx() -> (std::sync::Arc<ApiInfo>, Stats) {
        let api = std::sync::Arc::new(ApiInfo {
            version: "0.2.0".to_string(),
            transport: Transport::Unix,
            loopback: true,
            max_frame_bytes: 1024,
            max_connections: 8,
            read_timeout_ms: 30_000,
            write_timeout_ms: 10_000,
            auth: AuthMode::None,
        });
        let stats = Stats::new();
        (api, stats)
    }

    fn ctx_with_auth() -> (std::sync::Arc<ApiInfo>, Stats) {
        let (mut api, stats) = ctx();
        std::sync::Arc::make_mut(&mut api).auth = AuthMode::Token;
        (api, stats)
    }

    fn handle(value: Value, api: &std::sync::Arc<ApiInfo>, stats: &Stats) -> Outcome {
        let ctx = RequestContext {
            api: api.as_ref(),
            stats,
            token: Some("secret"),
        };
        handle_value(value, &ctx)
    }

    #[test]
    fn hello_negotiates_and_describes_transport() {
        let (api, stats) = ctx();
        let outcome = handle(
            json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {"api_version": 1}}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["result"]["api_version"], 1);
        assert_eq!(response["result"]["negotiated_api_version"], 1);
        assert_eq!(response["result"]["active_transport"], "unix");
        assert!(response["result"]["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("unix-socket")));
    }

    #[test]
    fn unsupported_api_version_is_invalid_params() {
        let (api, stats) = ctx();
        let outcome = handle(
            json!({"jsonrpc": "2.0", "id": 2, "method": "hello", "params": {"api_version": 2}}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32602);
        assert!(response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unsupported api_version"));
    }

    #[test]
    fn missing_api_version_assumes_current() {
        let (api, stats) = ctx();
        let outcome = handle(
            json!({"jsonrpc": "2.0", "id": 3, "method": "hello", "params": {}}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["result"]["negotiated_api_version"], 1);
    }

    #[test]
    fn notification_has_no_response() {
        let (api, stats) = ctx();
        let outcome = handle(json!({"jsonrpc": "2.0", "method": "ping"}), &api, &stats);
        assert!(matches!(outcome, Outcome::Notification));
    }

    #[test]
    fn missing_jsonrpc_is_invalid_request() {
        let (api, stats) = ctx();
        let outcome = handle(json!({"id": 4, "method": "ping"}), &api, &stats);
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32600);
    }

    #[test]
    fn jsonrpc_1_0_is_invalid_request() {
        let (api, stats) = ctx();
        let outcome = handle(
            json!({"jsonrpc": "1.0", "id": 5, "method": "ping"}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32600);
    }

    #[test]
    fn object_id_is_invalid_request() {
        let (api, stats) = ctx();
        let outcome = handle(
            json!({"jsonrpc": "2.0", "id": {"bad": true}, "method": "ping"}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32600);
        assert_eq!(response["id"], serde_json::Value::Null);
    }

    #[test]
    fn batch_returns_responses_in_order_and_skips_notifications() {
        let (api, stats) = ctx();
        let outcome = handle(
            json!([
                {"jsonrpc": "2.0", "id": 1, "method": "ping"},
                {"jsonrpc": "2.0", "method": "ping"},
                {"jsonrpc": "2.0", "id": 2, "method": "nope"}
            ]),
            &api,
            &stats,
        );
        let Outcome::Batch(responses) = outcome else {
            panic!("expected batch");
        };
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(responses[1]["id"], 2);
        assert_eq!(responses[1]["error"]["code"], -32601);
    }

    #[test]
    fn empty_batch_is_invalid_request() {
        let (api, stats) = ctx();
        let outcome = handle(json!([]), &api, &stats);
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32600);
    }

    #[test]
    fn auth_is_required_when_configured() {
        let (api, stats) = ctx_with_auth();
        let outcome = handle(
            json!({"jsonrpc": "2.0", "id": 7, "method": "ping", "params": {}}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32001);
    }

    #[test]
    fn auth_accepts_correct_token() {
        let (api, stats) = ctx_with_auth();
        let outcome = handle(
            json!({"jsonrpc": "2.0", "id": 8, "method": "ping", "params": {"auth": "secret"}}),
            &api,
            &stats,
        );
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["result"]["pong"], true);
    }

    #[test]
    fn invalid_utf8_is_not_valid_json_at_transport_layer() {
        // The transport reads bytes; protocol tests use strings. This test pins
        // the JSON-RPC behavior for an object that is not an object/array.
        let (api, stats) = ctx();
        let outcome = handle(json!(42), &api, &stats);
        let Outcome::Response(response) = outcome else {
            panic!("expected response");
        };
        assert_eq!(response["error"]["code"], -32600);
    }
}
