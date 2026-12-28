use serde_json::{json, Value};
use std::io::{self, Write};

const PROTOCOL: &str = "mohawk.afxd";
const PLUGIN_VERSION: &str = "0.1.0";

pub fn handle_line(line: &str, out: &mut impl Write) -> io::Result<()> {
    let request: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => {
            let response = json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": {
                    "code": -32700,
                    "message": format!("parse error: {err}")
                }
            });
            writeln!(out, "{response}")?;
            return Ok(());
        }
    };

    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request.get("method").and_then(Value::as_str).unwrap_or("");

    let result = match method {
        "hello" => json!({
            "name": "mohawk-fabric-afxd",
            "version": PLUGIN_VERSION,
            "protocol": PROTOCOL,
            "capabilities": ["unix-socket", "tcp-loopback"],
            "zero_copy": false
        }),
        "ping" => json!({ "pong": true }),
        "capabilities" => json!({
            "transport": "afxd",
            "version": PLUGIN_VERSION,
            "unix_socket_default": true,
            "max_frame_bytes": 1048576,
            "zero_copy": false
        }),
        _ => {
            let response = json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("method not found: {method}")
                }
            });
            writeln!(out, "{response}")?;
            return Ok(());
        }
    };

    let response = json!({ "jsonrpc": "2.0", "id": id, "result": result });
    writeln!(out, "{response}")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::handle_line;
    use serde_json::{json, Value};

    #[test]
    fn responds_to_hello() {
        let mut out = Vec::new();
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": "hello", "params": {}});
        handle_line(&request.to_string(), &mut out).unwrap();
        let response: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(response["result"]["protocol"], "mohawk.afxd");
        assert_eq!(response["result"]["version"], "0.1.0");
    }

    #[test]
    fn responds_to_ping() {
        let mut out = Vec::new();
        let request = json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}});
        handle_line(&request.to_string(), &mut out).unwrap();
        let response: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(response["result"]["pong"], true);
    }

    #[test]
    fn rejects_unknown_method() {
        let mut out = Vec::new();
        let request = json!({"jsonrpc": "2.0", "id": 3, "method": "nope", "params": {}});
        handle_line(&request.to_string(), &mut out).unwrap();
        let response: Value = serde_json::from_slice(&out).unwrap();
        assert!(response["error"].is_object());
    }
}
