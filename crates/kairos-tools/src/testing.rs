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

/// An isolation backend for tests: it records what it is asked to run and
/// answers without running anything.
#[derive(Debug)]
pub struct RecordingIsolation {
    exit_code: i32,
    runs: std::sync::Mutex<Vec<RecordedRun>>,
}

/// One command given to [`RecordingIsolation`].
#[derive(Debug, Clone)]
pub struct RecordedRun {
    pub command: String,
    pub workdir: std::path::PathBuf,
    pub writable: Vec<std::path::PathBuf>,
    pub denied: Vec<std::path::PathBuf>,
    pub network: crate::isolation::Network,
}

impl RecordingIsolation {
    /// Available; every command "succeeds" with the output `isolated-ran`.
    pub fn available() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self { exit_code: 0, runs: Default::default() })
    }

    /// Available; every command fails with exit code 1.
    pub fn failing() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self { exit_code: 1, runs: Default::default() })
    }

    pub fn runs(&self) -> Vec<RecordedRun> {
        self.runs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }
}

#[async_trait::async_trait]
impl crate::isolation::Isolation for RecordingIsolation {
    fn status(&self) -> crate::isolation::IsolationStatus {
        crate::isolation::IsolationStatus::Available { detail: "test backend".to_owned() }
    }

    async fn run(
        &self,
        request: crate::isolation::IsolatedRun<'_>,
    ) -> std::io::Result<crate::shell::ShellOutput> {
        self.runs.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(RecordedRun {
            command: request.command.to_owned(),
            workdir: request.workdir.to_path_buf(),
            writable: request.writable,
            denied: request.denied,
            network: request.network,
        });
        Ok(crate::shell::ShellOutput {
            exit_code: Some(self.exit_code),
            stdout: "isolated-ran\n".to_owned(),
            stderr: if self.exit_code == 0 { String::new() } else { "access denied".to_owned() },
            timed_out: false,
        })
    }
}
