//! Connects to MCP servers (through the official `rmcp` SDK) and exposes
//! their tools to the agent.
//!
//! Servers come from two places: the user's config file, and on Windows the
//! on-device agent registry (`odr.exe`), which lists connectors such as the
//! File Explorer tools that ship with Windows.

use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};

use rmcp::{
    RoleClient, ServiceExt, model::CallToolRequestParams, service::RunningService,
    transport::TokioChildProcess,
};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::output::{DEFAULT_LIMIT, truncate_middle};

/// Prefix of the tool names Kairos gives MCP tools.
pub const TOOL_PREFIX: &str = "mcp__";

const MAX_TOOL_NAME: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerSource {
    /// Listed in the Kairos config file.
    Config,
    /// Registered in the Windows on-device agent registry.
    WindowsRegistry,
}

/// How to start one MCP server over standard input and output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerSpec {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub source: ServerSource,
}

/// A tool offered by a connected server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub server: String,
    /// The tool's own name on its server.
    pub name: String,
    /// Name shown to Claude: `mcp__<server>__<tool>`.
    pub qualified: String,
    pub description: String,
    pub input_schema: Value,
    /// The server marks the tool as not changing anything.
    pub read_only: bool,
}

impl McpTool {
    /// Definition for the request's `tools` array.
    pub fn definition(&self) -> Value {
        let description = if self.description.is_empty() {
            format!("Tool `{}` from the `{}` MCP server.", self.name, self.server)
        } else {
            format!("{} (from the `{}` MCP server)", self.description, self.server)
        };
        json!({ "name": self.qualified, "description": description, "input_schema": self.input_schema })
    }
}

/// Result of a tool call, converted to Claude content blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct CallOutput {
    pub content: Vec<Value>,
    pub is_error: bool,
}

/// Connection state of one server, for status displays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerStatus {
    pub name: String,
    pub source: ServerSource,
    /// Number of tools, or why the server could not be used.
    pub result: Result<usize, String>,
}

struct Connected {
    service: RunningService<RoleClient, ()>,
    tools: Vec<McpTool>,
}

struct Server {
    spec: ServerSpec,
    state: Result<Connected, String>,
}

/// All MCP servers Kairos uses, connected once and shared by tasks.
#[derive(Default)]
pub struct McpHub {
    servers: Vec<Server>,
}

impl std::fmt::Debug for McpHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.status()).finish()
    }
}

impl McpHub {
    /// Starts every server concurrently. A server that fails is recorded
    /// with its error and skipped; the others stay usable.
    pub async fn connect(specs: Vec<ServerSpec>, timeout: Duration) -> Self {
        let attempts = specs.into_iter().map(|spec| async move {
            let state = match tokio::time::timeout(timeout, connect_one(&spec)).await {
                Ok(result) => result,
                Err(_) => Err(format!("did not answer within {} s", timeout.as_secs())),
            };
            if let Err(error) = &state {
                tracing::warn!(server = %spec.name, %error, "MCP server unavailable");
            }
            Server { spec, state }
        });
        let mut servers = futures_util::future::join_all(attempts).await;
        assign_qualified_names(&mut servers);
        Self { servers }
    }

    pub fn status(&self) -> Vec<ServerStatus> {
        self.servers
            .iter()
            .map(|server| ServerStatus {
                name: server.spec.name.clone(),
                source: server.spec.source,
                result: server.state.as_ref().map(|c| c.tools.len()).map_err(Clone::clone),
            })
            .collect()
    }

    /// Tools of every connected server.
    pub fn tools(&self) -> Vec<McpTool> {
        self.servers
            .iter()
            .filter_map(|server| server.state.as_ref().ok())
            .flat_map(|connected| connected.tools.iter().cloned())
            .collect()
    }

    pub fn find(&self, qualified: &str) -> Option<McpTool> {
        self.tools().into_iter().find(|tool| tool.qualified == qualified)
    }

    /// Calls a tool by its qualified name.
    pub async fn call(
        &self,
        qualified: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<CallOutput, String> {
        let (connected, tool) = self
            .servers
            .iter()
            .filter_map(|server| server.state.as_ref().ok())
            .find_map(|connected| {
                connected
                    .tools
                    .iter()
                    .find(|tool| tool.qualified == qualified)
                    .map(|tool| (connected, tool))
            })
            .ok_or_else(|| format!("No connected MCP tool named `{qualified}`."))?;

        let mut params = CallToolRequestParams::new(tool.name.clone());
        match arguments {
            Value::Object(map) => params = params.with_arguments(map.clone()),
            Value::Null => {}
            _ => return Err("Tool arguments must be a JSON object.".to_owned()),
        }
        let result = tokio::time::timeout(timeout, connected.service.call_tool(params))
            .await
            .map_err(|_| format!("`{}` did not finish within {} s.", tool.name, timeout.as_secs()))?
            .map_err(|error| format!("`{}` failed: {error}", tool.name))?;
        let value = serde_json::to_value(&result)
            .map_err(|error| format!("Unreadable tool result: {error}"))?;
        Ok(convert_result(&value))
    }

    /// Stops every server process.
    pub async fn shutdown(self) {
        for server in self.servers {
            if let Ok(connected) = server.state {
                let _ = connected.service.cancel().await;
            }
        }
    }
}

async fn connect_one(spec: &ServerSpec) -> Result<Connected, String> {
    let program = resolve_program(&spec.command);
    let mut command = tokio::process::Command::new(&program);
    command.args(&spec.args).envs(&spec.env).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(CREATE_NO_WINDOW);

    let (transport, stderr) = TokioChildProcess::builder(command)
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start `{}`: {error}", spec.command))?;
    if let Some(stderr) = stderr {
        let name = spec.name.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(server = %name, "{line}");
            }
        });
    }

    let service = ().serve(transport).await.map_err(|error| format!("handshake failed: {error}"))?;
    let listed =
        service.list_all_tools().await.map_err(|error| format!("cannot list tools: {error}"))?;
    let tools = listed
        .into_iter()
        .map(|tool| {
            let read_only =
                tool.annotations.as_ref().and_then(|a| a.read_only_hint).unwrap_or(false);
            let mut schema = Value::Object((*tool.input_schema).clone());
            if schema.get("type").is_none() {
                schema["type"] = json!("object");
            }
            McpTool {
                server: spec.name.clone(),
                name: tool.name.to_string(),
                qualified: String::new(),
                description: tool.description.map(|d| d.to_string()).unwrap_or_default(),
                input_schema: schema,
                read_only,
            }
        })
        .collect();
    tracing::info!(server = %spec.name, "MCP server connected");
    Ok(Connected { service, tools })
}

/// Hides the console window a server would otherwise open on Windows.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Gives every tool a unique name Claude accepts (`^[a-zA-Z0-9_-]{1,64}$`).
fn assign_qualified_names(servers: &mut [Server]) {
    qualify(
        servers
            .iter_mut()
            .filter_map(|server| server.state.as_mut().ok())
            .flat_map(|c| c.tools.iter_mut()),
    );
}

fn qualify<'a>(tools: impl Iterator<Item = &'a mut McpTool>) {
    let mut taken = std::collections::HashSet::new();
    for tool in tools {
        let base: String =
            format!("{TOOL_PREFIX}{}__{}", sanitize(&tool.server), sanitize(&tool.name))
                .chars()
                .take(MAX_TOOL_NAME)
                .collect();
        let mut name = base.clone();
        let mut counter = 2;
        while !taken.insert(name.clone()) {
            let suffix = format!("_{counter}");
            name = format!(
                "{}{suffix}",
                base.chars().take(MAX_TOOL_NAME - suffix.len()).collect::<String>()
            );
            counter += 1;
        }
        tool.qualified = name;
    }
}

fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

/// Converts an MCP `CallToolResult` (as JSON) into Claude content blocks.
pub fn convert_result(result: &Value) -> CallOutput {
    let is_error = result.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let mut content = Vec::new();
    let mut text_budget = DEFAULT_LIMIT;
    let mut push_text = |content: &mut Vec<Value>, text: String| {
        let text = truncate_middle(&text, text_budget.max(200));
        text_budget = text_budget.saturating_sub(text.chars().count());
        content.push(json!({"type": "text", "text": text}));
    };

    for item in result.get("content").and_then(Value::as_array).into_iter().flatten() {
        let field = |name: &str| item.get(name).and_then(Value::as_str).unwrap_or("");
        match field("type") {
            "text" => push_text(&mut content, field("text").to_owned()),
            "image" => {
                let mime = field("mimeType");
                if matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp") {
                    content.push(json!({
                        "type": "image",
                        "source": {"type": "base64", "media_type": mime, "data": field("data")},
                    }));
                } else {
                    push_text(
                        &mut content,
                        format!("[image in unsupported format {mime} omitted]"),
                    );
                }
            }
            "resource" => {
                let resource = item.get("resource").cloned().unwrap_or(Value::Null);
                let uri = resource.get("uri").and_then(Value::as_str).unwrap_or("");
                match resource.get("text").and_then(Value::as_str) {
                    Some(text) => push_text(&mut content, format!("[{uri}]\n{text}")),
                    None => push_text(&mut content, format!("[binary resource {uri} omitted]")),
                }
            }
            "resource_link" => {
                push_text(&mut content, format!("[link: {} {}]", field("name"), field("uri")))
            }
            "audio" => push_text(&mut content, "[audio content omitted]".to_owned()),
            other => {
                push_text(&mut content, format!("[unsupported content type {other:?} omitted]"))
            }
        }
    }
    if content.is_empty() {
        let text = match result.get("structuredContent") {
            Some(structured) if !structured.is_null() => structured.to_string(),
            _ => "(no output)".to_owned(),
        };
        push_text(&mut content, text);
    }
    CallOutput { content, is_error }
}

/// Finds a program on `PATH`, trying Windows executable extensions such as
/// `.cmd` (needed for `npx` and `uvx` launchers on Windows).
fn resolve_program(command: &str) -> PathBuf {
    let path = PathBuf::from(command);
    if !cfg!(windows) || path.extension().is_some() || path.components().count() > 1 {
        return path;
    }
    let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_owned());
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|paths| std::env::split_paths(&paths).collect::<Vec<_>>())
        .flat_map(|dir| {
            extensions
                .split(';')
                .filter(|ext| !ext.is_empty())
                .map(move |ext| dir.join(format!("{command}{}", ext.to_lowercase())))
                .collect::<Vec<_>>()
        })
        .find(|candidate| candidate.is_file())
        .unwrap_or(path)
}

/// MCP servers registered in the Windows on-device agent registry, read
/// with `odr.exe`. Returns nothing where the registry is not available.
pub async fn discover_windows_registry() -> Vec<ServerSpec> {
    if !cfg!(windows) {
        return Vec::new();
    }
    for args in [&["mcp", "list"][..], &["list"][..]] {
        let mut command = tokio::process::Command::new("odr.exe");
        command.args(args).stdin(Stdio::null()).kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let output = match tokio::time::timeout(Duration::from_secs(20), command.output()).await {
            Ok(Ok(output)) if output.status.success() => output,
            Ok(Ok(_)) => continue,
            // Not installed (older Windows) or not answering.
            Ok(Err(_)) | Err(_) => return Vec::new(),
        };
        if let Ok(value) = serde_json::from_slice::<Value>(&output.stdout) {
            return parse_registry_list(&value);
        }
    }
    Vec::new()
}

/// Reads the server list printed by `odr.exe`. Entries without a command
/// to run are skipped.
pub fn parse_registry_list(value: &Value) -> Vec<ServerSpec> {
    let entries = match value {
        Value::Array(items) => items.clone(),
        Value::Object(map) => map
            .get("servers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_else(|| map.values().cloned().collect()),
        _ => Vec::new(),
    };
    entries
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let config = entry.pointer("/manifest/server/mcp_config")?;
            let command = config.get("command")?.as_str()?.to_owned();
            let args = config
                .get("args")
                .and_then(Value::as_array)
                .map(|args| args.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let env = config
                .get("env")
                .and_then(Value::as_object)
                .map(|env| {
                    env.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default();
            let name = ["/name", "/id", "/manifest/name", "/manifest/display_name"]
                .iter()
                .find_map(|pointer| entry.pointer(pointer).and_then(Value::as_str))
                .map(|name| format!("windows-{}", sanitize(name)))
                .unwrap_or_else(|| format!("windows-{}", index + 1));
            Some(ServerSpec { name, command, args, env, source: ServerSource::WindowsRegistry })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_mcp_content_to_claude_blocks() {
        let output = convert_result(&json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image", "data": "AAAA", "mimeType": "image/png"},
                {"type": "image", "data": "AAAA", "mimeType": "image/bmp"},
                {"type": "resource", "resource": {"uri": "file:///a.txt", "text": "body"}},
                {"type": "resource_link", "uri": "file:///b", "name": "b"},
            ],
            "isError": true,
        }));
        assert!(output.is_error);
        assert_eq!(output.content[0], json!({"type": "text", "text": "hello"}));
        assert_eq!(output.content[1]["source"]["media_type"], "image/png");
        assert!(output.content[2]["text"].as_str().expect("text").contains("image/bmp"));
        assert_eq!(output.content[3]["text"], "[file:///a.txt]\nbody");
        assert_eq!(output.content[4]["text"], "[link: b file:///b]");

        let structured = convert_result(&json!({"content": [], "structuredContent": {"n": 1}}));
        assert_eq!(structured.content[0]["text"], "{\"n\":1}");
        assert!(!structured.is_error);
    }

    #[test]
    fn qualified_names_are_valid_and_unique() {
        let tool = |server: &str, name: &str| McpTool {
            server: server.into(),
            name: name.into(),
            qualified: String::new(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            read_only: false,
        };
        let long = "x".repeat(80);
        let mut tools = [
            tool("files", "read.file"),
            tool("files", "read file"),
            tool("files", &long),
            tool("files", &long),
        ];
        qualify(tools.iter_mut());
        let names: Vec<_> = tools.iter().map(|t| t.qualified.as_str()).collect();
        assert_eq!(names[0], "mcp__files__read_file");
        assert_eq!(names[1], "mcp__files__read_file_2");
        assert!(names.iter().all(|n| n.len() <= 64
            && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')));
        assert_ne!(names[2], names[3]);
    }

    #[test]
    fn parses_the_windows_registry_listing() {
        let listing = json!([
            {
                "id": "MicrosoftWindows.FileExplorer",
                "manifest": {"name": "File Explorer", "server": {"mcp_config": {"command": "odr.exe", "args": ["mcp", "run", "--id", "files"]}}},
            },
            {"id": "broken", "manifest": {"server": {}}},
        ]);
        let specs = parse_registry_list(&listing);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].name, "windows-MicrosoftWindows_FileExplorer");
        assert_eq!(specs[0].command, "odr.exe");
        assert_eq!(specs[0].args, ["mcp", "run", "--id", "files"]);
        assert_eq!(specs[0].source, ServerSource::WindowsRegistry);
        assert!(parse_registry_list(&json!({"servers": []})).is_empty());
    }
}
