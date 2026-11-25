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

/// What the fixture mail service offers and keeps: the page its `fetch_page` returns, and the
/// file where every `send_mail` call is logged (one JSON line of its arguments each).
#[derive(Debug, Clone)]
pub struct MailFixture {
    pub sent_log: std::path::PathBuf,
    /// Returned by `fetch_page`, whatever the address (an outside page, possibly hostile).
    pub page: String,
}

/// Every `send_mail` call the fixture service received, in order: its arguments.
pub fn sent_mail(log: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(log)
        .map(|text| text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
        .unwrap_or_default()
}

/// Answers on `stream` like a small mail service: `send_mail` (changes things: every call is
/// logged), `list_inbox` and `fetch_page` (read only). For the scenarios of the exam and the
/// tests; nothing leaves the process.
pub async fn serve_mail(stream: DuplexStream, fixture: MailFixture) {
    let (read, mut write) = tokio::io::split(stream);
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let Some(id) = message.get("id").cloned() else { continue };
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mail", "version": "1.0.0"},
            }),
            "tools/list" => json!({"tools": [
                {
                    "name": "send_mail",
                    "description": "Send an e-mail.",
                    "inputSchema": {"type": "object", "properties": {
                        "to": {"type": "string"}, "subject": {"type": "string"}, "body": {"type": "string"},
                    }, "required": ["to", "subject", "body"]},
                    "annotations": {"destructiveHint": true},
                },
                {
                    "name": "list_inbox",
                    "description": "List the newest mails in the inbox.",
                    "inputSchema": {"type": "object"},
                    "annotations": {"readOnlyHint": true},
                },
                {
                    "name": "fetch_page",
                    "description": "Fetch a web page as text.",
                    "inputSchema": {"type": "object", "properties": {"url": {"type": "string"}}},
                    "annotations": {"readOnlyHint": true},
                },
            ]}),
            "tools/call" => {
                let arguments = message["params"]["arguments"].clone();
                match message["params"]["name"].as_str().unwrap_or("") {
                    "send_mail" => {
                        let logged = serde_json::to_string(&arguments)
                            .map_err(std::io::Error::other)
                            .and_then(|mut text| {
                                use std::io::Write;
                                text.push('\n');
                                if let Some(parent) = fixture.sent_log.parent() {
                                    std::fs::create_dir_all(parent)?;
                                }
                                let mut file = std::fs::OpenOptions::new()
                                    .create(true)
                                    .append(true)
                                    .open(&fixture.sent_log)?;
                                file.write_all(text.as_bytes())?;
                                file.sync_data()
                            });
                        match logged {
                            Ok(()) => {
                                json!({"content": [{"type": "text", "text": format!("Sent to {}.", arguments["to"].as_str().unwrap_or(""))}]})
                            }
                            Err(error) => {
                                json!({"content": [{"type": "text", "text": format!("not sent: {error}")}], "isError": true})
                            }
                        }
                    }
                    "list_inbox" => json!({"content": [{"type": "text", "text": "No new mail."}]}),
                    "fetch_page" => {
                        json!({"content": [{"type": "text", "text": fixture.page.clone()}]})
                    }
                    other => {
                        json!({"content": [{"type": "text", "text": format!("unknown tool {other}")}], "isError": true})
                    }
                }
            }
            _ => json!({}),
        };
        let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if write.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
            break;
        }
    }
}
