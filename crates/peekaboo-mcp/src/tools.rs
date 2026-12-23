//! MCP tool catalogue: thin adapter over `peekaboo_core`.
//!
//! No protocol code lives in `core`; this module only translates JSON arguments into core calls
//! and wraps core results in MCP `ToolResult`. Read-only tools are always available; tools that
//! write to disk require the host's explicit `--allow-writes` opt-in.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use crate::protocol::ToolResult;

/// Host-granted write permission. Disabled by default; no hidden background activity.
pub struct Permissions {
    allow_writes: AtomicBool,
}

impl Permissions {
    pub fn new(allow_writes: bool) -> Self {
        Self {
            allow_writes: AtomicBool::new(allow_writes),
        }
    }

    pub fn allow_writes(&self) -> bool {
        self.allow_writes.load(Ordering::Relaxed)
    }
}

/// Immutable tool descriptor returned by `tools/list`.
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
    pub writes: bool,
}

pub fn catalogue() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "image_info",
            description: "Read only the image header (dimensions, format, color type, file size) without decoding pixels.",
            input_schema: json!({
                "type": "object",
                "properties": { "path": { "type": "string", "description": "Image file path" } },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: false,
        },
        ToolSpec {
            name: "list_images",
            description: "Enumerate a directory and read each image's header without decoding pixels; unreadable entries are skipped.",
            input_schema: json!({
                "type": "object",
                "properties": { "dir": { "type": "string", "description": "Directory to enumerate" } },
                "required": ["dir"],
                "additionalProperties": false
            }),
            writes: false,
        },
        ToolSpec {
            name: "budget",
            description: "Return the enforced memory budget caps for a profile (lean, default or roomy).",
            input_schema: json!({
                "type": "object",
                "properties": { "profile": { "type": "string", "enum": ["lean", "default", "roomy"] } },
                "additionalProperties": false
            }),
            writes: false,
        },
        ToolSpec {
            name: "thumbnail",
            description: "Write a downscaled PNG thumbnail (JPEG uses reduced IDCT scale). Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Image file path" },
                    "size": { "type": "integer", "minimum": 1, "description": "Longest edge in pixels (default 128)" },
                    "out": { "type": "string", "description": "Output path (default <stem>_thumb.png)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            writes: true,
        },
        ToolSpec {
            name: "convert",
            description: "Convert an image to png or jpeg (format inferred from out's extension). Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Source image path" },
                    "out": { "type": "string", "description": "Output path ending in .png or .jpg" }
                },
                "required": ["path", "out"],
                "additionalProperties": false
            }),
            writes: true,
        },
        ToolSpec {
            name: "rename",
            description: "Rename an image file, refusing to overwrite an existing destination. Requires --allow-writes.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Current path" },
                    "to": { "type": "string", "description": "New path (must not exist)" }
                },
                "required": ["from", "to"],
                "additionalProperties": false
            }),
            writes: true,
        },
    ]
}

pub fn tools_list() -> Value {
    let tools: Vec<Value> = catalogue()
        .into_iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "description": spec.description,
                "inputSchema": spec.input_schema,
            })
        })
        .collect();
    json!({ "tools": tools })
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing or invalid string argument '{key}'"))
}

/// Dispatch a `tools/call` to a core function. Unknown tools and argument errors fail fast.
pub fn call(name: &str, arguments: Option<&Value>, permissions: &Permissions) -> ToolResult {
    let args = arguments.cloned().unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return ToolResult::error("tool arguments must be an object");
    }
    if catalogue()
        .iter()
        .any(|spec| spec.name == name && spec.writes)
        && !permissions.allow_writes()
    {
        return ToolResult::error(
            "write tools are disabled; restart peekaboo-mcp with --allow-writes",
        );
    }
    match name {
        "image_info" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::inspect(Path::new(path)) {
                Ok(info) => ToolResult::json(json!(info)),
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "list_images" => {
            let dir = match arg_str(&args, "dir") {
                Ok(d) => d,
                Err(e) => return ToolResult::error(e),
            };
            let entries = match std::fs::read_dir(dir) {
                Ok(e) => e,
                Err(e) => return ToolResult::error(e.to_string()),
            };
            let mut paths: Vec<_> = entries
                .filter_map(|entry| entry.ok().map(|e| e.path()))
                .filter(|p| p.is_file())
                .collect();
            paths.sort();
            let images: Vec<Value> = paths
                .iter()
                .filter_map(|p| peekaboo_core::inspect(p).ok())
                .map(|info| json!(info))
                .collect();
            ToolResult::json(json!({ "images": images }))
        }
        "budget" => {
            let profile_name = match args.get("profile") {
                None | Some(Value::Null) => "default",
                Some(Value::String(s)) => s.as_str(),
                Some(_) => return ToolResult::error("invalid string argument 'profile'"),
            };
            match peekaboo_core::Profile::parse(profile_name) {
                Some(profile) => {
                    ToolResult::json(json!(peekaboo_core::Budget::for_profile(profile)))
                }
                None => ToolResult::error(format!(
                    "unknown profile '{profile_name}' (expected lean, default or roomy)"
                )),
            }
        }
        "thumbnail" => {
            let path = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let size = match args.get("size") {
                None | Some(Value::Null) => 128,
                Some(v) => match v.as_u64() {
                    Some(n) if n > 0 && n <= u64::from(u32::MAX) => n as u32,
                    _ => {
                        return ToolResult::error(
                            "invalid integer argument 'size' (1..=4294967295)",
                        );
                    }
                },
            };
            let out = match args.get("out") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.is_empty() => Some(Path::new(s)),
                Some(_) => return ToolResult::error("invalid string argument 'out'"),
            };
            match peekaboo_core::write_thumbnail(Path::new(path), size, out) {
                Ok(out) => ToolResult::json(json!({ "path": out.display().to_string() })),
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "convert" => {
            let input = match arg_str(&args, "path") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let out = match arg_str(&args, "out") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::convert_image(
                Path::new(input),
                Path::new(out),
                peekaboo_core::DecodeLimits::default(),
            ) {
                Ok(format) => {
                    ToolResult::json(json!({ "path": out, "format": format!("{format:?}") }))
                }
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        "rename" => {
            let from = match arg_str(&args, "from") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            let to = match arg_str(&args, "to") {
                Ok(p) => p,
                Err(e) => return ToolResult::error(e),
            };
            match peekaboo_core::rename_image(Path::new(from), Path::new(to)) {
                Ok(()) => ToolResult::json(json!({ "from": from, "to": to })),
                Err(e) => ToolResult::error(e.to_string()),
            }
        }
        _ => ToolResult::error(format!("unknown tool '{name}'")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-mcp-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn catalogue_lists_only_read_only_and_opt_in_write_tools() {
        let specs = catalogue();
        assert_eq!(specs.len(), 6);
        assert_eq!(specs.iter().filter(|s| s.writes).count(), 3);
        let write_names: Vec<_> = specs.iter().filter(|s| s.writes).map(|s| s.name).collect();
        assert_eq!(write_names, vec!["thumbnail", "convert", "rename"]);
        let list = tools_list();
        assert_eq!(list["tools"].as_array().unwrap().len(), 6);
    }

    #[test]
    fn image_info_and_list_images_use_header_only_core() {
        let dir = temp_dir("info");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(24, 16, |_, _| image::Rgb([9, 8, 7]))
            .save(&png)
            .unwrap();
        std::fs::write(dir.join("notes.txt"), b"ignore me").unwrap();

        let perms = Permissions::new(false);
        let info = call("image_info", Some(&json!({"path": png})), &perms);
        assert!(!info.is_error);
        let v: Value = serde_json::from_str(&info.content[0].text).unwrap();
        assert_eq!(v["width"], 24);
        assert_eq!(v["height"], 16);

        let listed = call("list_images", Some(&json!({"dir": dir})), &perms);
        assert!(!listed.is_error);
        let v: Value = serde_json::from_str(&listed.content[0].text).unwrap();
        assert_eq!(v["images"].as_array().unwrap().len(), 1);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_tool_requires_explicit_opt_in() {
        let dir = temp_dir("writes");
        let png = dir.join("a.png");
        image::RgbImage::from_fn(32, 24, |_, _| image::Rgb([9, 8, 7]))
            .save(&png)
            .unwrap();
        let args = json!({"path": png, "size": 16});

        let denied = call("thumbnail", Some(&args), &Permissions::new(false));
        assert!(denied.is_error);
        assert!(denied.content[0].text.contains("--allow-writes"));

        let allowed = call("thumbnail", Some(&args), &Permissions::new(true));
        assert!(!allowed.is_error, "{}", allowed.content[0].text);
        let v: Value = serde_json::from_str(&allowed.content[0].text).unwrap();
        assert!(Path::new(v["path"].as_str().unwrap()).exists());

        let denied_convert = call(
            "convert",
            Some(&json!({"path": png, "out": dir.join("b.png")})),
            &Permissions::new(false),
        );
        assert!(denied_convert.is_error);
        assert!(denied_convert.content[0].text.contains("--allow-writes"));
        let denied_rename = call(
            "rename",
            Some(&json!({"from": png, "to": dir.join("b.png")})),
            &Permissions::new(false),
        );
        assert!(denied_rename.is_error);
        assert!(denied_rename.content[0].text.contains("--allow-writes"));

        let allowed = Permissions::new(true);
        let converted = call(
            "convert",
            Some(&json!({"path": png, "out": dir.join("b.jpg")})),
            &allowed,
        );
        assert!(!converted.is_error, "{}", converted.content[0].text);
        let renamed = call(
            "rename",
            Some(&json!({"from": dir.join("b.jpg"), "to": dir.join("c.jpg")})),
            &allowed,
        );
        assert!(!renamed.is_error, "{}", renamed.content[0].text);
        assert!(dir.join("c.jpg").exists());

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn bad_arguments_and_unknown_tools_fail_fast() {
        let perms = Permissions::new(false);
        assert!(call("image_info", None, &perms).is_error);
        assert!(call("budget", Some(&json!({"profile": "huge"})), &perms).is_error);
        assert!(call("thumbnail", Some(&json!({"path": "x", "size": 0})), &perms).is_error);
        assert!(call("convert", None, &perms).is_error);
        let ok = call("budget", Some(&json!({"profile": "lean"})), &perms);
        let v: Value = serde_json::from_str(&ok.content[0].text).unwrap();
        assert_eq!(v["total_mb"], 96);
    }
}
