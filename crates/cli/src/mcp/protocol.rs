//! JSON-RPC message shapes, JSON-RPC error codes and the tool catalogue.

use serde_json::{Value, json};

/// Latest handshake-based revision we speak; used when the client asks for
/// a version we do not know (see the MCP spec).
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";
/// Handshake-based revisions we answer with the client's own version.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 4] =
    ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
/// Requests are rejected until `initialize` was answered and the client sent
/// `notifications/initialized`.
pub const NOT_INITIALIZED: i64 = -32002;

/// One JSON-RPC message read from stdin.
pub struct Incoming {
    pub id: Option<Value>,
    pub method: Option<String>,
    pub params: Value,
    pub invalid: Option<String>,
}

pub fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()},
    })
}

pub fn rpc_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn parse_incoming(line: &str) -> Result<Incoming, Value> {
    let value: Value = serde_json::from_str(line).map_err(|_| {
        rpc_error(
            Value::Null,
            PARSE_ERROR,
            "Parse error: the line is not valid JSON",
        )
    })?;
    let Some(object) = value.as_object() else {
        return Err(rpc_error(
            Value::Null,
            INVALID_REQUEST,
            "Invalid Request: expected a JSON object",
        ));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        let id = object.get("id").cloned().unwrap_or(Value::Null);
        return Err(rpc_error(
            id,
            INVALID_REQUEST,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    let id = match object.get("id") {
        None => None,
        Some(Value::Null) => Some(Value::Null),
        Some(v @ (Value::String(_) | Value::Number(_))) => Some(v.clone()),
        Some(_) => {
            return Err(rpc_error(
                Value::Null,
                INVALID_REQUEST,
                "Invalid Request: id must be a string or a number",
            ));
        }
    };
    let method = object.get("method").and_then(Value::as_str);
    if method.is_none() && (object.contains_key("result") || object.contains_key("error")) {
        // A response sent to a server that never sends requests: ignore it.
        return Ok(Incoming {
            id: None,
            method: None,
            params: Value::Null,
            invalid: None,
        });
    }
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    let invalid = if method.is_none() {
        Some("Invalid Request: missing method".to_string())
    } else {
        None
    };
    Ok(Incoming {
        id,
        method: method.map(str::to_string),
        params,
        invalid,
    })
}

pub fn tool_text(text: impl Into<String>) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}]})
}

pub fn tool_error(message: impl Into<String>) -> Value {
    json!({
        "content": [{"type": "text", "text": message.into()}],
        "isError": true,
    })
}

/// Tool definitions for `tools/list`.
pub fn tools() -> Value {
    let task_id = || {
        json!({
            "type": "integer",
            "minimum": 1,
            "description": "Task number, as shown by list_downloads."
        })
    };
    json!([
        {
            "name": "add_download",
            "title": "Add download",
            "description": "Add a new HTTP, HTTPS or FTP download to Sluice.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": {"type": "string", "description": "http://, https:// or ftp:// address to download."},
                    "dir": {"type": "string", "description": "Full path of the folder to save the file in: the download folder of Sluice or one below it. Leave out for the usual folder."},
                    "name": {"type": "string", "description": "File name to save as."},
                    "connections": {"type": "integer", "minimum": 1, "maximum": 32, "description": "Number of connections to use."},
                    "speed_limit": {"type": ["integer", "string"], "description": "Speed limit for this task alone: bytes per second, or text such as 500k, 2M or off."},
                    "audio_url": {"type": "string", "description": "Address of a separate audio file whose sound is merged into the video at url. Needs ffmpeg."},
                    "audio_only": {"type": "boolean", "default": false, "description": "Keep only the sound of the file at url. Needs ffmpeg."},
                    "paused": {"type": "boolean", "default": false, "description": "Add to the list without starting."}
                },
                "required": ["url"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true}
        },
        {
            "name": "list_downloads",
            "title": "List downloads",
            "description": "List every download task in Sluice with its state and progress.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "get_download",
            "title": "Get download",
            "description": "Get one download task by its number.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": task_id()},
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "pause_download",
            "title": "Pause download",
            "description": "Pause a download task. It can be resumed later.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": task_id()},
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "resume_download",
            "title": "Resume download",
            "description": "Resume a paused or failed download task.",
            "inputSchema": {
                "type": "object",
                "properties": {"id": task_id()},
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "tune_download",
            "title": "Tune download",
            "description": "Change the speed limit or the number of connections of one task, also while it is downloading.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": task_id(),
                    "connections": {"type": "integer", "minimum": 1, "maximum": 32, "description": "Number of connections to use."},
                    "speed_limit": {"type": ["integer", "string"], "description": "Speed limit for this task alone: bytes per second, or text such as 500k, 2M or off."}
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false}
        },
        {
            "name": "remove_download",
            "title": "Remove download",
            "description": "Remove a download task. Only the record is removed unless delete_file is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": task_id(),
                    "delete_file": {
                        "type": "boolean",
                        "default": false,
                        "description": "Also delete the downloaded file. Defaults to false."
                    }
                },
                "required": ["id"],
                "additionalProperties": false
            },
            "annotations": {"readOnlyHint": false, "destructiveHint": true, "idempotentHint": false, "openWorldHint": false}
        }
    ])
}
