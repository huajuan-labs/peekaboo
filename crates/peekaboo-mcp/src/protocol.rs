//! Minimal JSON-RPC 2.0 message types shared by the MCP stdio transport and handlers.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const JSONRPC_VERSION: &str = "2.0";
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

// Standard JSON-RPC 2.0 error codes.
pub const PARSE_ERROR: i32 = -32700;
pub const INVALID_REQUEST: i32 = -32600;
pub const METHOD_NOT_FOUND: i32 = -32601;
pub const INVALID_PARAMS: i32 = -32602;

#[derive(Debug, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct Response {
    pub jsonrpc: &'static str,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Serialize)]
pub struct RpcError {
    pub code: i32,
    pub message: String,
}

impl Response {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION,
            id,
            result: None,
            error: Some(RpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// MCP `tools/call` result: one text content item carrying JSON, with `isError` for tool failures.
#[derive(Debug, Serialize)]
pub struct ToolResult {
    pub content: Vec<Content>,
    pub is_error: bool,
}

#[derive(Debug, Serialize)]
pub struct Content {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub text: String,
}

impl ToolResult {
    pub fn json(value: Value) -> Self {
        Self {
            content: vec![Content {
                kind: "text",
                text: value.to_string(),
            }],
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![Content {
                kind: "text",
                text: message.into(),
            }],
            is_error: true,
        }
    }

    /// Structured tool failure: JSON `{"error":{"code":...,"message":...},"schema_version":1}`.
    pub fn structured_error(code: &str, message: impl Into<String>) -> Self {
        let payload = serde_json::json!({
            "error": { "code": code, "message": message.into() },
            "schema_version": 1,
        });
        Self {
            content: vec![Content {
                kind: "text",
                text: payload.to_string(),
            }],
            is_error: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_parses_without_optional_fields() {
        let req: Request =
            serde_json::from_str(r#"{"jsonrpc":"2.0","method":"tools/list"}"#).unwrap();
        assert_eq!(req.method, "tools/list");
        assert!(req.id.is_none());
        assert!(req.params.is_none());
    }

    #[test]
    fn response_omits_absent_variant() {
        let ok = Response::ok(serde_json::json!(1), serde_json::json!({"ok": true}));
        let text = serde_json::to_string(&ok).unwrap();
        assert!(!text.contains("\"error\""));
        let err = Response::err(serde_json::json!(1), INVALID_PARAMS, "bad");
        let text = serde_json::to_string(&err).unwrap();
        assert!(!text.contains("\"result\""));
    }

    #[test]
    fn tool_result_carries_json_text_and_error_flag() {
        let ok = ToolResult::json(serde_json::json!({"width": 64}));
        assert!(!ok.is_error);
        assert_eq!(ok.content[0].kind, "text");
        assert_eq!(ok.content[0].text, r#"{"width":64}"#);
        let err = ToolResult::error("nope");
        assert!(err.is_error);
        assert_eq!(err.content[0].text, "nope");
    }
}
