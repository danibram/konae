use anyhow::Result;
use axum::{
    Json,
    body::Bytes,
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::error;

pub const VERSION: &str = "2025-11-25";

pub const MCP_BODY_BYTES: usize = 200_000;
pub const MCP_BODY_REFUSED: &str = "MCP request exceeds 200 KB.";

pub async fn read_call(request: Request) -> Result<Value, Response> {
    read_call_up_to(request, MCP_BODY_BYTES, MCP_BODY_REFUSED)
        .await
        .map(|(call, _)| call)
}

pub async fn read_call_up_to(
    request: Request,
    limit: usize,
    refused: &str,
) -> Result<(Value, usize), Response> {
    let bytes = read_body_up_to(request, limit, refused).await?;
    Ok((parse_call(&bytes)?, bytes.len()))
}

pub async fn read_body_up_to(
    request: Request,
    limit: usize,
    refused: &str,
) -> Result<Bytes, Response> {
    axum::body::to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| error(StatusCode::PAYLOAD_TOO_LARGE, refused))
}

pub fn parse_call(bytes: &[u8]) -> Result<Value, Response> {
    let call: Value = match serde_json::from_slice(bytes) { Ok(v) => v, Err(_) => return Err(rpc_error(Value::Null, -32700, "Invalid JSON.")) };
    if !call.is_object()
        || call["jsonrpc"] != "2.0"
        || !call["method"].is_string()
        || call
            .get("id")
            .is_some_and(|id| !id.is_null() && !id.is_string() && !id.is_number())
    {
        return Err(rpc_error(Value::Null, -32600, "Invalid JSON-RPC request."));
    }
    Ok(call)
}

pub fn without_id(method: &str) -> Response {
    if method.starts_with("notifications/") {
        StatusCode::ACCEPTED.into_response()
    } else {
        rpc_error(Value::Null, -32600, "A request ID is required.")
    }
}

pub enum McpDispatch<'a> {
    Tool { id: Value, name: &'a str },
    Reply(Response),
}

pub fn dispatch<'a, Tools: serde::Serialize>(
    call: &'a Value,
    version: &str,
    instructions: &str,
    tools: impl FnOnce() -> Tools,
) -> McpDispatch<'a> {
    let method = call["method"].as_str().unwrap();
    let Some(id) = call.get("id").cloned() else {
        return McpDispatch::Reply(without_id(method));
    };
    let result = match method {
        "initialize" => initialize(version, instructions),
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools()}),
        "tools/call" => return match call["params"]["name"].as_str() {
            Some(name) => McpDispatch::Tool { id, name },
            None => McpDispatch::Reply(rpc_error(id, -32602, "Tool name is required.")),
        },
        _ => return McpDispatch::Reply(rpc_error(id, -32601, "Method not found.")),
    };
    McpDispatch::Reply(answer(id, Ok(result)))
}

pub fn initialize(server_version: &str, instructions: &str) -> Value {
    json!({"protocolVersion":VERSION,"capabilities":{"tools":{}},"serverInfo":{"name":"konae","version":server_version},"instructions":instructions})
}

pub fn tool_arguments(call: &Value, definition: &Value) -> Result<Value> {
    let arguments = call["params"].get("arguments").cloned().unwrap_or(json!({}));
    validate_arguments(&arguments, &definition["inputSchema"])?;
    Ok(arguments)
}

pub fn tool_result(result: Result<Value>) -> Value {
    match result {
        Ok(value) => {
            json!({"content":[{"type":"text","text":serde_json::to_string(&value).unwrap()}],"structuredContent":{"result":value},"isError":false})
        }
        Err(e) => tool_error(&e),
    }
}

pub fn answer(id: Value, result: Result<Value>) -> Response {
    let response = match result {
        Ok(result) => Json(json!({"jsonrpc":"2.0","id":id,"result":result})).into_response(),
        Err(e) => rpc_error(id, -32603, &e.to_string()),
    };
    crate::security::no_store(response)
}

pub fn tool(
    name: &str,
    description: &str,
    properties: Value,
    required: &[&str],
    read_only: bool,
) -> Value {
    json!({"name":name,"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false},
        "annotations":{"readOnlyHint":read_only,"destructiveHint":!read_only,"openWorldHint":false}})
}

pub fn rpc_error(id: Value, code: i64, message: &str) -> Response {
    Json(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})).into_response()
}

pub fn validate_arguments(value: &Value, schema: &Value) -> Result<()> {
    match schema["type"].as_str() {
        Some("object") => {
            let object = value.as_object().ok_or_else(|| anyhow::anyhow!("Arguments must be an object."))?;
            if let Some(required) = schema["required"].as_array() {
                for key in required {
                    anyhow::ensure!(object.contains_key(key.as_str().unwrap()), "Missing argument {}.", key);
                }
            }
            if let Some(properties) = schema["properties"].as_object() {
                for (key, value) in object {
                    if let Some(property) = properties.get(key) {
                        validate_arguments(value, property)?;
                    } else {
                        anyhow::ensure!(schema["additionalProperties"] != false, "Unknown argument {key}.");
                    }
                }
            }
        }
        Some("string") => {
            let s = value.as_str().ok_or_else(|| anyhow::anyhow!("Expected a string."))?;
            let length = s.encode_utf16().count();
            anyhow::ensure!(
                length >= schema["minLength"].as_u64().unwrap_or(0) as usize
                    && length <= schema["maxLength"].as_u64().unwrap_or(120_000) as usize,
                "String length is outside the allowed range.");
        }
        Some("integer") => {
            let n = value.as_u64().ok_or_else(|| anyhow::anyhow!("Expected a nonnegative integer."))?;
            anyhow::ensure!(
                n >= schema["minimum"].as_u64().unwrap_or(0)
                    && n <= schema["maximum"].as_u64().unwrap_or(u64::MAX),
                "Integer is outside the allowed range.");
        }
        Some("array") => {
            let a = value.as_array().ok_or_else(|| anyhow::anyhow!("Expected an array."))?;
            anyhow::ensure!(
                a.len() >= schema["minItems"].as_u64().unwrap_or(0) as usize && a.len() <= 100,
                "Invalid array length.");
            for v in a {
                validate_arguments(v, &schema["items"])?;
            }
        }
        _ => {}
    }
    if let Some(allowed) = schema["enum"].as_array() {
        anyhow::ensure!(allowed.contains(value), "Value is outside the allowed choices.");
    }
    Ok(())
}

pub fn tool_error(error: &anyhow::Error) -> Value {
    let text = json!([{"type": "text", "text": error.to_string()}]);
    match crate::refusal::of(error) {
        Some(refused) => {
            json!({"content": text, "structuredContent": {"error": refused.to_json()}, "isError": true})
        }
        None => json!({"content": text, "isError": true}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_limits_count_characters_as_the_browser_does() {
        let schema = json!({"type":"object","properties":{"title":{"type":"string","maxLength":4}},"required":["title"]});
        validate_arguments(&json!({"title":"ñañá"}), &schema).unwrap();
        assert!(validate_arguments(&json!({"title":"ñañáñ"}), &schema).is_err());
        assert!(validate_arguments(&json!({"title":"😀😀😀"}), &schema).is_err());
    }
}
