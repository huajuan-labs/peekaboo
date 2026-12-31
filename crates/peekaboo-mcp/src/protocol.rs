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

/// MCP `tools/call` result: text content items carrying JSON plus optional image content blocks,
/// with `isError` for tool failures.
#[derive(Debug, Serialize)]
pub struct ToolResult {
    pub content: Vec<Content>,
    pub is_error: bool,
}

/// MCP content block: either JSON text or a base64-encoded PNG image (`mimeType: "image/png"`).
#[derive(Debug)]
pub struct Content {
    pub kind: &'static str,
    pub text: String,
    pub data: Option<String>,
    pub mime_type: Option<&'static str>,
}

impl Serialize for Content {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(2))?;
        map.serialize_entry("type", self.kind)?;
        if self.kind == "text" {
            map.serialize_entry("text", &self.text)?;
        }
        if let Some(data) = &self.data {
            map.serialize_entry("data", data)?;
        }
        if let Some(mime_type) = self.mime_type {
            map.serialize_entry("mimeType", mime_type)?;
        }
        map.end()
    }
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

    pub fn image_png(png_bytes: &[u8]) -> Self {
        use base64::Engine;
        Self {
            kind: "image",
            text: String::new(),
            data: Some(base64::engine::general_purpose::STANDARD.encode(png_bytes)),
            mime_type: Some("image/png"),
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

    /// JSON text block plus a base64 PNG image block for visual perception / edit verification.
    pub fn json_with_image(value: Value, png_bytes: &[u8]) -> Self {
        Self {
            content: vec![
                Content::text(value.to_string()),
                Content::image_png(png_bytes),
            ],
            is_error: false,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![Content::text(message.into())],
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
    fn image_content_block_serialises_as_base64_png_without_text() {
        let result =
            ToolResult::json_with_image(serde_json::json!({"width": 1}), b"\x89PNG\r\n\x1a\n");
        let value = serde_json::to_value(&result).unwrap();
        assert_eq!(value["content"][0]["type"], "text");
        assert_eq!(value["content"][1]["type"], "image");
        assert_eq!(value["content"][1]["mimeType"], "image/png");
        assert_eq!(value["content"][1]["data"], "iVBORw0KGgo=");
        assert!(value["content"][1].get("text").is_none());
    }
}
