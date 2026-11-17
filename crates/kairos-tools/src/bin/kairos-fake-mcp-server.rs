//! A minimal MCP server over stdio, used by the tests. It answers the
//! legacy `initialize` handshake and offers a few fixed tools.

use std::io::{self, BufRead, Write};

use serde_json::{Value, json};

fn tools() -> Value {
    json!([
        {
            "name": "echo",
            "description": "Repeats the text.",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]},
            "annotations": {"readOnlyHint": true},
        },
        {
            "name": "write.note",
            "description": "Pretends to save a note.",
            "inputSchema": {"type": "object", "properties": {"note": {"type": "string"}}},
            "annotations": {"destructiveHint": true},
        },
        {"name": "fail", "inputSchema": {"type": "object"}},
        {"name": "picture", "inputSchema": {}},
    ])
}

fn call(params: &Value) -> Value {
    let arguments = params.get("arguments").cloned().unwrap_or(Value::Null);
    match params.get("name").and_then(Value::as_str).unwrap_or("") {
        "echo" => {
            json!({"content": [{"type": "text", "text": format!("echo: {}", arguments["text"].as_str().unwrap_or(""))}]})
        }
        "write.note" => json!({"content": [{"type": "text", "text": "saved"}]}),
        "fail" => json!({"content": [{"type": "text", "text": "boom"}], "isError": true}),
        "picture" => {
            json!({"content": [{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}]})
        }
        other => {
            json!({"content": [{"type": "text", "text": format!("unknown tool {other}")}], "isError": true})
        }
    }
}

fn main() {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = message.get("id").cloned() else { continue }; // notification
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let reply = match message.get("method").and_then(Value::as_str).unwrap_or("") {
            "initialize" => {
                let requested = params["protocolVersion"].as_str().unwrap_or("2025-06-18");
                let version = if requested.as_bytes() > b"2025-06-18".as_slice() {
                    "2025-06-18"
                } else {
                    requested
                };
                json!({"jsonrpc": "2.0", "id": id, "result": {
                    "protocolVersion": version,
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fake", "version": "1.0.0"},
                }})
            }
            "tools/list" => json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools()}}),
            "tools/call" => json!({"jsonrpc": "2.0", "id": id, "result": call(&params)}),
            "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
            _ => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "Method not found"}})
            }
        };
        if writeln!(stdout, "{reply}").and_then(|()| stdout.flush()).is_err() {
            break;
        }
    }
}
