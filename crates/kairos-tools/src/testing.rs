//! An MCP server that runs inside the test process, for tests in other
//! crates that need connected tools without starting a program.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

/// Answers on `stream` like a small MCP server: an `echo` tool plus `extra`
/// more tools called `tool_<n>`. Returns when the other end closes.
pub async fn serve_fake(stream: DuplexStream, extra: usize) {
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = message.get("id").cloned() else { continue };
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "1.0.0"},
            }),
            "tools/list" => {
                let mut tools = vec![json!({
                    "name": "echo",
                    "description": "Repeats the text.",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                    "annotations": {"readOnlyHint": true},
                })];
                for n in 0..extra {
                    tools.push(json!({
                        "name": format!("tool_{n}"),
                        "description": format!("Tool number {n} of the fake server."),
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": true},
                    }));
                }
                json!({"tools": tools})
            }
            "tools/call" => {
                let name = message["params"]["name"].as_str().unwrap_or("");
                let text = message["params"]["arguments"]["text"].as_str().unwrap_or("");
                json!({"content": [{"type": "text", "text": format!("{name}: {text}")}]})
            }
            _ => json!({}),
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
            break;
        }
    }
}
