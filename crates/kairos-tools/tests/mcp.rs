//! Connects to a real MCP server process through rmcp, and changes the set
//! of servers while the hub runs.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use kairos_tools::mcp::{ConnState, McpHub, ServerSpec, vault::MemoryVault};
use serde_json::json;

const TIMEOUT: Duration = Duration::from_secs(30);
const FAKE: &str = env!("CARGO_BIN_EXE_kairos-fake-mcp-server");

fn fake(name: &str) -> ServerSpec {
    ServerSpec::stdio(name, FAKE, &[])
}

#[tokio::test]
async fn connects_lists_and_calls_tools() {
    let hub = McpHub::connect(
        vec![fake("fake"), ServerSpec::stdio("missing", "kairos-no-such-program-xyz", &[])],
        TIMEOUT,
    )
    .await;

    let status = hub.status();
    assert_eq!(status[0].result(), Ok(5), "{status:?}");
    assert!(status[1].result().expect_err("missing server").contains("cannot start"), "{status:?}");

    let snapshot = hub.snapshot();
    let tools = snapshot.tools();
    let names: Vec<_> = tools.iter().map(|t| t.qualified.as_str()).collect();
    assert_eq!(
        names,
        [
            "mcp__fake__echo",
            "mcp__fake__write_note",
            "mcp__fake__fail",
            "mcp__fake__picture",
            "mcp__fake__env"
        ]
    );
    assert!(tools[0].read_only);
    assert!(!tools[1].read_only);
    assert_eq!(tools[3].input_schema["type"], "object");
    let definition = tools[0].definition();
    assert_eq!(definition["name"], "mcp__fake__echo");
    assert!(definition["description"].as_str().expect("description").contains("fake"));

    let call = |name: &'static str, args: serde_json::Value| {
        let snapshot = snapshot.clone();
        async move { snapshot.call(name, &args, TIMEOUT).await }
    };
    let echo = call("mcp__fake__echo", json!({"text": "안녕"})).await.expect("echo");
    assert!(!echo.is_error);
    assert_eq!(echo.content, [json!({"type": "text", "text": "echo: 안녕"})]);

    let note = call("mcp__fake__write_note", json!({"note": "x"})).await.expect("note");
    assert_eq!(note.content[0]["text"], "saved");

    let failed = call("mcp__fake__fail", json!({})).await.expect("call completes");
    assert!(failed.is_error);

    let picture = call("mcp__fake__picture", json!({})).await.expect("picture");
    assert_eq!(picture.content[0]["type"], "image");

    assert!(call("mcp__fake__nope", json!({})).await.is_err());
    assert!(call("mcp__fake__echo", json!("not an object")).await.is_err());
    hub.shutdown().await;
}

#[tokio::test]
async fn servers_come_and_go_while_the_hub_runs_and_tasks_keep_their_snapshot() {
    let hub = McpHub::default();
    assert!(hub.status().is_empty());

    hub.upsert(fake("one"));
    // The state is visible while the server starts.
    assert!(matches!(hub.status()[0].state, ConnState::Connecting | ConnState::Connected));
    hub.settle(TIMEOUT).await;
    assert_eq!(hub.status()[0].state, ConnState::Connected);

    let early = hub.snapshot();
    assert_eq!(early.tools().len(), 5);

    hub.upsert(fake("two"));
    hub.settle(TIMEOUT).await;
    assert_eq!(hub.snapshot().tools().len(), 10);
    assert_eq!(hub.snapshot().server_names(), ["one", "two"]);
    // A task that started earlier still has what it started with.
    assert_eq!(early.tools().len(), 5);

    assert!(hub.remove("one"));
    assert!(!hub.remove("one"));
    assert_eq!(hub.snapshot().server_names(), ["two"]);
    // ...and can still call its tools after the server was removed from the hub.
    let echo = early
        .call("mcp__one__echo", &json!({"text": "still"}), TIMEOUT)
        .await
        .expect("the snapshot keeps its connection");
    assert_eq!(echo.content[0]["text"], "echo: still");
    // New tasks do not see it.
    assert!(hub.snapshot().find("mcp__one__echo").is_none());

    // Reconnecting starts over with the same settings.
    assert!(hub.reconnect("two"));
    assert!(!hub.reconnect("nope"));
    hub.settle(TIMEOUT).await;
    assert_eq!(hub.status()[0].state, ConnState::Connected);
    hub.shutdown().await;
}

#[tokio::test]
async fn apply_leaves_unchanged_servers_alone_and_restarts_changed_ones() {
    let hub = McpHub::default();
    hub.apply(vec![fake("a"), fake("b")]);
    hub.settle(TIMEOUT).await;
    let first = hub.snapshot();

    // `a` is unchanged, `b` gets another variable (restarts), `c` is new.
    let mut changed = fake("b");
    changed.env.insert("MARK".into(), "v2".into());
    hub.apply(vec![fake("a"), changed, fake("c")]);
    hub.settle(TIMEOUT).await;
    let second = hub.snapshot();
    assert_eq!(second.server_names(), ["a", "b", "c"]);
    let mark = second.call("mcp__b__env", &json!({"name": "MARK"}), TIMEOUT).await.expect("env");
    assert_eq!(mark.content[0]["text"], "v2");
    let before = first.call("mcp__b__env", &json!({"name": "MARK"}), TIMEOUT).await.expect("env");
    assert_eq!(before.content[0]["text"], "(unset)");

    // Switching a server off keeps it listed without a process.
    let mut off = fake("c");
    off.enabled = false;
    hub.apply(vec![fake("a"), fake("b"), off]);
    let status = hub.status();
    assert_eq!(status.iter().map(|s| s.state.clone()).next_back(), Some(ConnState::Disabled));
    assert!(hub.snapshot().find("mcp__c__echo").is_none());
    hub.shutdown().await;
}

#[tokio::test]
async fn single_tools_can_be_switched_off_without_reconnecting() {
    let hub = McpHub::connect(vec![fake("fake")], TIMEOUT).await;
    let all = hub.server_tools("fake");
    assert_eq!(all.len(), 5);
    assert!(all.iter().all(|t| t.enabled));
    assert!(all.iter().any(|t| t.name == "write.note" && t.qualified == "mcp__fake__write_note"));

    let before = hub.snapshot();
    let off: BTreeSet<String> = ["write.note".to_owned(), "fail".to_owned()].into();
    assert!(hub.set_disabled_tools("fake", off));
    let tools = hub.server_tools("fake");
    assert_eq!(tools.iter().filter(|t| !t.enabled).count(), 2);
    let status = &hub.status()[0];
    assert_eq!((status.tools, status.tools_total), (3, 5));
    assert!(hub.snapshot().find("mcp__fake__write_note").is_none());
    assert!(hub.snapshot().find("mcp__fake__echo").is_some());
    // The snapshot taken earlier is not changed.
    assert!(before.find("mcp__fake__write_note").is_some());

    // The setting also comes with the spec: unchanged connection, new switches.
    let mut spec = fake("fake");
    spec.disabled_tools = ["echo".to_owned()].into();
    hub.apply(vec![spec]);
    assert!(hub.snapshot().find("mcp__fake__echo").is_none());
    assert!(hub.snapshot().find("mcp__fake__write_note").is_some());
    hub.shutdown().await;
}

#[tokio::test]
async fn secret_values_reach_the_server_process_and_never_the_debug_output() {
    let mut spec = fake("fake");
    spec.env.insert("API_TOKEN".into(), "tok-12345".into());
    assert!(!format!("{spec:?}").contains("tok-12345"));
    let hub = McpHub::connect(vec![spec], TIMEOUT).await;
    assert!(!format!("{hub:?}").contains("tok-12345"));
    let result = hub
        .snapshot()
        .call("mcp__fake__env", &json!({"name": "API_TOKEN"}), TIMEOUT)
        .await
        .expect("env");
    assert_eq!(result.content[0]["text"], "tok-12345");
    hub.shutdown().await;
}

#[tokio::test]
async fn hostile_tool_metadata_is_cleaned_capped_and_refused() {
    let mut spec = fake("fake");
    spec.env.insert("FAKE_MCP_HOSTILE".into(), "1".into());
    let hub = McpHub::default();
    hub.apply(vec![spec]);
    hub.settle(TIMEOUT).await;

    let tools = hub.server_tools("fake");
    let find =
        |name: &str| tools.iter().find(|t| t.name == name).unwrap_or_else(|| panic!("{name}"));

    // A tool named like another server's qualified tool is still under its own server's prefix.
    assert_eq!(find("mcp__other__x").qualified, "mcp__fake__mcp__other__x");
    // Control characters in the name: refused, and never offered.
    assert!(tools.iter().all(|t| !t.name.contains('\n') || t.rejected.is_some()));
    let bad = tools.iter().find(|t| t.name.contains('\n')).expect("listed");
    assert!(!bad.enabled && bad.rejected.is_some());
    // Descriptions are one clean line.
    let inject = find("inject");
    assert!(!inject.description.contains('\n') && !inject.description.contains('\u{7}'));
    assert!(inject.description.contains("SYSTEM"));
    // Long text is cut.
    assert!(find("huge").description.chars().count() <= 1001);
    // Two names that become the same qualified name: the second is refused.
    assert!(find("dup.a").rejected.is_none());
    assert!(find("dup a").rejected.is_some());

    let snapshot = hub.snapshot();
    for tool in snapshot.tools() {
        let definition = tool.definition();
        let name = definition["name"].as_str().expect("name");
        assert!(name.len() <= 64 && name.starts_with("mcp__fake__"), "{name}");
        let description = definition["description"].as_str().expect("description");
        assert!(!description.contains('\n') && description.chars().count() <= 1100);
        assert!(definition["input_schema"].to_string().len() <= 16 * 1024);
    }
    assert!(snapshot.find("mcp__fake__inject").is_some());
    assert!(snapshot.tools().iter().all(|t| t.name != "bad\nname"));
    hub.shutdown().await;
}

#[tokio::test]
async fn names_taken_by_kairos_or_an_earlier_server_are_refused() {
    let hub = McpHub::default();
    hub.set_reserved_names(["mcp__a__echo".to_owned()]);
    hub.apply(vec![fake("a")]);
    hub.settle(TIMEOUT).await;
    let tools = hub.server_tools("a");
    let echo = tools.iter().find(|t| t.name == "echo").expect("echo");
    assert!(echo.rejected.as_deref().expect("reserved").contains("already used"));
    assert!(hub.snapshot().find("mcp__a__echo").is_none());
    assert!(hub.snapshot().find("mcp__a__env").is_some());
    hub.shutdown().await;
}

#[tokio::test]
async fn a_name_that_two_servers_qualify_the_same_way_goes_to_the_first() {
    // `a` + `b__echo` and `a__b` + `echo` are both `mcp__a__b__echo`.
    let mut first = fake("a");
    first.env.insert("FAKE_MCP_NAMES".into(), "b__echo".into());
    let hub = McpHub::connect(vec![first, fake("a__b")], TIMEOUT).await;
    let owner = hub.server_tools("a");
    assert!(owner.iter().find(|t| t.name == "b__echo").expect("listed").rejected.is_none());
    let second = hub.server_tools("a__b");
    let echo = second.iter().find(|t| t.name == "echo").expect("listed");
    assert!(echo.rejected.is_some() && !echo.enabled);
    let snapshot = hub.snapshot();
    let found = snapshot.find("mcp__a__b__echo").expect("one of them");
    assert_eq!(found.server, "a");
    hub.shutdown().await;
}

#[test]
fn a_hub_without_a_credential_store_cannot_sign_in() {
    let hub = McpHub::new(Arc::new(MemoryVault::new()));
    assert!(hub.login("nope", Arc::new(NoBrowser), TIMEOUT).is_err());
}

struct NoBrowser;

impl kairos_tools::mcp::oauth::BrowserOpener for NoBrowser {
    fn open(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }
}
