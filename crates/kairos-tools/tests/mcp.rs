//! Connects to a real MCP server process through rmcp.

use std::{collections::BTreeMap, time::Duration};

use kairos_tools::mcp::{McpHub, ServerSource, ServerSpec};
use serde_json::json;

const TIMEOUT: Duration = Duration::from_secs(30);

fn spec(name: &str, command: &str) -> ServerSpec {
    ServerSpec {
        name: name.to_owned(),
        command: command.to_owned(),
        args: Vec::new(),
        env: BTreeMap::new(),
        source: ServerSource::Config,
    }
}

#[tokio::test]
async fn connects_lists_and_calls_tools() {
    let hub = McpHub::connect(
        vec![
            spec("fake", env!("CARGO_BIN_EXE_kairos-fake-mcp-server")),
            spec("missing", "kairos-no-such-program-xyz"),
        ],
        TIMEOUT,
    )
    .await;

    let status = hub.status();
    assert_eq!(status[0].result, Ok(4), "{status:?}");
    assert!(
        status[1].result.as_ref().expect_err("missing server").contains("cannot start"),
        "{status:?}"
    );

    let tools = hub.tools();
    let names: Vec<_> = tools.iter().map(|t| t.qualified.as_str()).collect();
    assert_eq!(
        names,
        ["mcp__fake__echo", "mcp__fake__write_note", "mcp__fake__fail", "mcp__fake__picture"]
    );
    assert!(tools[0].read_only);
    assert!(!tools[1].read_only);
    assert_eq!(tools[3].input_schema["type"], "object");
    let definition = tools[0].definition();
    assert_eq!(definition["name"], "mcp__fake__echo");
    assert!(definition["description"].as_str().expect("description").contains("fake"));

    let echo = hub.call("mcp__fake__echo", &json!({"text": "안녕"}), TIMEOUT).await.expect("echo");
    assert!(!echo.is_error);
    assert_eq!(echo.content, [json!({"type": "text", "text": "echo: 안녕"})]);

    let note =
        hub.call("mcp__fake__write_note", &json!({"note": "x"}), TIMEOUT).await.expect("note");
    assert_eq!(note.content[0]["text"], "saved");

    let failed = hub.call("mcp__fake__fail", &json!({}), TIMEOUT).await.expect("call completes");
    assert!(failed.is_error);

    let picture = hub.call("mcp__fake__picture", &json!({}), TIMEOUT).await.expect("picture");
    assert_eq!(picture.content[0]["type"], "image");

    assert!(hub.call("mcp__fake__nope", &json!({}), TIMEOUT).await.is_err());
    assert!(hub.call("mcp__fake__echo", &json!("not an object"), TIMEOUT).await.is_err());
    hub.shutdown().await;
}
