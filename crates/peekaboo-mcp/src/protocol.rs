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

/// MCP `tools/call` result: content blocks (`text` and/or `image`), `is_error` on failures.
#[derive(Debug, Serialize)]
pub struct ToolResult {
    pub content: Vec<Content>,
    pub is_error: bool,
}

#[derive(Debug, Serialize)]
pub struct Content {
    #[serde(rename = "type")]
    pub kind: &'static str,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(rename = "mimeType", default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

impl Content {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: "text",
            text: text.into(),
            data: None,
            mime_type: None,
        }
    }

    pub fn image(data: String, mime_type: &str) -> Self {
        Self {
            kind: "image",
            text: String::new(),
            data: Some(data),
            mime_type: Some(mime_type.to_string()),
        }
    }
}

impl ToolResult {
    pub fn json(value: Value) -> Self {
        Self {
            content: vec![Content::text(value.to_string())],
            is_error: false,
        }
    }

    /// JSON text block followed by inline MCP `image` content blocks (AGENT-01).
    pub fn json_with_images(value: Value, images: Vec<Content>) -> Self {
        let mut content = vec![Content::text(value.to_string())];
        content.extend(images);
        Self {
            content,
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![Content::text(message)],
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
            content: vec![Content::text(payload.to_string())],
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

    #[test]
    fn image_content_serialises_per_mcp_spec_without_text_field() {
        let out = ToolResult::json_with_images(
            serde_json::json!({"schema_version": 1}),
            vec![Content::image("AAAA".to_string(), "image/png")],
        );
        let v = serde_json::to_value(out).unwrap();
        assert_eq!(v["content"][0]["type"], "text");
        assert!(v["content"][1].get("text").is_none(), "{v}");
        assert_eq!(v["content"][1]["type"], "image");
        assert_eq!(v["content"][1]["data"], "AAAA");
        assert_eq!(v["content"][1]["mimeType"], "image/png");
    }
}
