//! JSON-RPC 2.0 message shapes for MCP over stdio (D28). Hand-written: only the tools subset of
//! MCP is needed, so there is no SDK dependency.
//!
//! Messages are newline-delimited: one JSON object per line, UTF-8, no embedded newlines
//! (`serde_json` escapes newlines inside strings, so compact output is always one line).

use serde_json::{Value, json};

/// Protocol revisions this server speaks, newest first.
pub const SUPPORTED_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        RpcError {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    fn to_value(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }
}

/// One line received from the client.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    /// A response to a request we sent. We send none, so these are ignored.
    Response,
    /// Valid JSON that is not a usable JSON-RPC message. `id` is echoed when it could be read.
    Invalid {
        id: Value,
        message: String,
    },
}

/// Parse one line. `Err` is a parse error (the line is not JSON); the reply carries `id: null`.
pub fn parse_line(line: &str) -> Result<Incoming, RpcError> {
    let value: Value =
        serde_json::from_str(line).map_err(|e| RpcError::new(PARSE_ERROR, format!("parse error: {e}")))?;
    let Value::Object(mut obj) = value else {
        let what = if value.is_array() {
            "batch requests are not supported"
        } else {
            "a JSON-RPC message must be an object"
        };
        return Ok(Incoming::Invalid {
            id: Value::Null,
            message: what.into(),
        });
    };
    let id = obj.remove("id");
    let valid_id = |v: &Value| v.is_string() || v.is_number();
    if obj.contains_key("result") || obj.contains_key("error") {
        return Ok(Incoming::Response);
    }
    let Some(method) = obj.remove("method").and_then(|m| m.as_str().map(str::to_string)) else {
        return Ok(Incoming::Invalid {
            id: id.filter(valid_id).unwrap_or(Value::Null),
            message: "missing `method`".into(),
        });
    };
    let params = obj.remove("params").unwrap_or(Value::Null);
    match id {
        None => Ok(Incoming::Notification { method, params }),
        Some(id) if valid_id(&id) => Ok(Incoming::Request { id, method, params }),
        Some(_) => Ok(Incoming::Invalid {
            id: Value::Null,
            message: "`id` must be a string or a number".into(),
        }),
    }
}

pub fn response_ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn response_err(id: &Value, error: &RpcError) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": error.to_value() })
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": method, "params": params })
}

/// The version to answer an `initialize` with: the client's when we speak it, else our newest.
pub fn negotiate_version(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|r| SUPPORTED_VERSIONS.iter().copied().find(|v| *v == r))
        .unwrap_or(SUPPORTED_VERSIONS[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_requests_notifications_and_responses() {
        assert_eq!(
            parse_line(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#).unwrap(),
            Incoming::Request {
                id: json!(1),
                method: "ping".into(),
                params: Value::Null
            }
        );
        assert!(matches!(
            parse_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).unwrap(),
            Incoming::Notification { .. }
        ));
        assert_eq!(
            parse_line(r#"{"jsonrpc":"2.0","id":"a","result":{}}"#).unwrap(),
            Incoming::Response
        );
        assert!(matches!(parse_line("[]").unwrap(), Incoming::Invalid { .. }));
        assert!(matches!(
            parse_line(r#"{"jsonrpc":"2.0","id":true,"method":"x"}"#).unwrap(),
            Incoming::Invalid { .. }
        ));
        assert_eq!(parse_line("{nope").unwrap_err().code, PARSE_ERROR);
    }

    #[test]
    fn negotiation_echoes_known_versions_only() {
        assert_eq!(negotiate_version(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_version(Some("2024-11-05")), "2025-11-25");
        assert_eq!(negotiate_version(None), "2025-11-25");
    }
}
