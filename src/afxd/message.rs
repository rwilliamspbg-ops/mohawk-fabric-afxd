//! Minimal JSON-RPC message shapes used by the session scaffold.
//!
//! These are internal correlation types, not a full JSON-RPC encoder. The
//! eventual dispatcher maps the plugin's existing wire types onto them; the
//! scaffold intentionally does not reimplement 0.2.0 batch/notification
//! semantics or claim protocol compatibility.

use serde_json::Value;

/// Correlation id. JSON-RPC ids may be strings or numbers; the scaffold models
/// the two common shapes and keeps the original value in logs/responses.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RequestId {
    Number(u64),
    String(String),
}

impl RequestId {
    pub fn as_string(&self) -> String {
        match self {
            Self::Number(value) => value.to_string(),
            Self::String(value) => value.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct IncomingRequest {
    pub id: RequestId,
    pub method: String,
    pub params: Value,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug)]
pub struct IncomingNotification {
    pub method: String,
    pub params: Value,
    pub idempotency_key: Option<String>,
}

#[derive(Clone, Debug)]
pub enum IncomingMessage {
    Request(IncomingRequest),
    Notification(IncomingNotification),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub id: RequestId,
    pub result: Option<Value>,
    pub error: Option<Value>,
}

impl Response {
    pub fn ok(id: RequestId, result: Value) -> Self {
        Self {
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn error(id: RequestId, code: i64, message: &str) -> Self {
        Self {
            id,
            result: None,
            error: Some(serde_json::json!({ "code": code, "message": message })),
        }
    }

    /// Whether this response carries an application error.
    pub fn is_error(&self) -> bool {
        self.error.is_some()
    }
}
