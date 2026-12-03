//! 권한's API: every kind of act in one of three places, moves that write the settings or take a
//! grant back, what can never move, grants for a picked connected tool, and the history. No
//! network: the connected service is the mail fixture over an in-memory stream.

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use kairos_core::{
    Config, DataDirs,
    agent::Settings,
    config::{ApprovalCategory, DesktopApproval, McpApproval, MemoryApproval, ShellApproval},
    connections::Connections,
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{Client, ClientOptions};
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use kairos_tools::{
    mcp::{ServerSpec, vault::MemoryVault},
    testing::{MailFixture, serve_mail},
};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

/// A service in the settings that is switched off, so nothing tries to start it.
const CONFIG: &str = "\
# kept as written
[[mcp.servers]]
name = \"notes\"
command = \"notes-server-that-does-not-exist\"
enabled = false
";

struct Setup {
    temp: tempfile::TempDir,
    app: Router,
    state: AppState,
}

impl Setup {
    async fn new(config_text: &str) -> Self {
        let temp = tempfile::tempdir().expect("temp dir");
        let file = temp.path().join("cfg").join("config.toml");
        fs::create_dir_all(file.parent().expect("dir")).expect("cfg dir");
        fs::write(&file, config_text).expect("config");
        let mut config = Config::from_toml_str(config_text).expect("config parses");
        config.mcp.windows_registry = false;
        let connections = Connections::new(&config, Arc::new(MemoryVault::new()));
        let (near, far) = tokio::io::duplex(64 * 1024);
        let fixture = MailFixture {
            sent_log: temp.path().join("mail.jsonl"),
            page: String::new(),
            inbox: String::new(),
        };
        tokio::spawn(serve_mail(far, fixture));
        connections.hub().attach_stream(ServerSpec::stdio("mail", "unused", &[]), near);
        connections.settle(Duration::from_secs(20)).await;
        let toolbox = Toolbox { mcp: Some(connections), ..testing::toolbox() };
        let dirs = DataDirs::new(temp.path().join("data"));
        dirs.ensure().expect("dirs");
        let factory: ClientFactory = Arc::new(|| {
            Client::new("test-key", ClientOptions::default()).map_err(|error| error.to_string())
        });
        let manager = TaskManager::new(
            Settings::from_config(&config),
            toolbox,
            dirs,
            temp.path().join("work"),
            factory,
        )
        .with_config(config, file);
        let state = AppState::new(manager, TOKEN.to_owned());
        Self { temp, app: router(state.clone()), state }
    }

    fn file(&self) -> PathBuf {
        self.temp.path().join("cfg").join("config.toml")
    }

    fn saved(&self) -> Config {
        Config::from_toml_str(&fs::read_to_string(self.file()).expect("config file"))
            .expect("valid config")
    }

    async fn api(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
        let body = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        let response =
            self.app.clone().oneshot(request.body(body).expect("request")).await.expect("response");
        let status = response.status();
        let bytes = response.into_body().collect().await.expect("body").to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn view(&self) -> Value {
        let (status, view) = self.api("GET", "/api/permissions", None).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        view
    }

    async fn move_to(&self, flag: &str, to: &str, mode: Option<&str>) -> (StatusCode, Value) {
        self.api(
            "POST",
            "/api/permissions/move",
            Some(json!({"flag": flag, "to": to, "mode": mode})),
        )
        .await
    }
}

fn flag<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["flags"]
        .as_array()
        .and_then(|flags| flags.iter().find(|flag| flag["id"] == id))
        .unwrap_or_else(|| panic!("no flag {id} in {view:#}"))
}

fn blocked<'a>(flag: &'a Value, to: &str) -> &'a Value {
    flag["moves"]
        .as_array()
        .and_then(|moves| moves.iter().find(|m| m["to"] == to))
        .map_or(&Value::Null, |m| &m["blocked"])
}

#[tokio::test]
async fn every_kind_has_a_place_and_what_cannot_be_undone_cannot_move() {
    let setup = Setup::new(CONFIG).await;
    let view = setup.view().await;
    assert_eq!(view["editable"], true);
    assert_eq!(flag(&view, "files")["place"], "allow");
    assert_eq!(flag(&view, "shell")["place"], "allow");
    assert_eq!(flag(&view, "send")["place"], "ask");
    assert_eq!(flag(&view, "desktop")["mode"], "ask_once");
    assert_eq!(flag(&view, "desktop")["modes"], json!(["ask_once", "ask"]));
    assert_eq!(flag(&view, "service:notes")["place"], "ask");
    assert_eq!(flag(&view, "service:notes")["mode"], "read_only");
    let erase = flag(&view, "erase_history");
    assert_eq!(erase["irreversible"], true);
    assert_eq!(blocked(erase, "allow"), "irreversible");
    assert_eq!(blocked(erase, "granted"), "irreversible");
    assert!(blocked(flag(&view, "send"), "allow").is_null());
    assert_eq!(blocked(flag(&view, "send"), "granted"), "on_card");
    assert_eq!(blocked(flag(&view, "service:notes"), "granted"), "pick_tool");
    assert_eq!(blocked(flag(&view, "files"), "ask"), "reversible");
    // Only the mail service's tool that changes things can be granted.
    assert_eq!(
        view["tools"],
        json!([{"server": "mail", "tool": "send_mail", "description": "Send an e-mail.", "granted": false, "allowed": false}])
    );

    for (id, to) in [("payment", "allow"), ("erase_history", "allow"), ("delete", "granted")] {
        let (status, body) = setup.move_to(id, to, None).await;
        assert_eq!(status, StatusCode::CONFLICT, "{id}: {body}");
        assert!(body["error"].as_str().unwrap_or("").contains("되돌릴 수 없는"), "{body}");
    }
    let (status, _) = setup.move_to("files", "ask", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = setup.move_to("nothing", "ask", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = setup.move_to("send", "somewhere", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = setup.move_to("desktop", "ask", Some("sometimes")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Nothing refused was written or logged.
    assert_eq!(fs::read_to_string(setup.file()).expect("config"), CONFIG);
    assert_eq!(setup.view().await["history"], json!([]));
}

#[tokio::test]
async fn moves_write_the_settings_the_agent_reads_and_keep_a_history() {
    let setup = Setup::new(CONFIG).await;
    let (status, view) = setup.move_to("send", "allow", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(flag(&view, "send")["place"], "allow");
    assert!(!setup.saved().policy.require_approval.contains(&ApprovalCategory::Send));
    assert!(setup.saved().policy.require_approval.contains(&ApprovalCategory::Payment));

    let (status, view) = setup.move_to("desktop", "ask", Some("ask")).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(flag(&view, "desktop")["mode"], "ask");
    let (_, _) = setup.move_to("memory", "allow", None).await;
    let (_, _) = setup.move_to("shell", "ask", None).await;
    let (status, view) = setup.move_to("service:notes", "allow", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");

    let saved = setup.saved();
    assert_eq!(saved.policy.desktop, DesktopApproval::Ask);
    assert_eq!(saved.policy.memory, MemoryApproval::Auto);
    assert_eq!(saved.policy.shell, ShellApproval::Ask);
    assert_eq!(saved.mcp.servers[0].approval, McpApproval::Auto);
    assert!(!saved.mcp.servers[0].enabled, "the rest of the entry is kept");
    assert!(fs::read_to_string(setup.file()).expect("text").contains("# kept as written"));
    // The settings in use follow at once.
    let settings = setup.state.tasks().settings();
    assert_eq!(settings.desktop_approval, DesktopApproval::Ask);
    assert!(!settings.require_approval.contains(&ApprovalCategory::Send));
    assert_eq!(settings.mcp_approval.get("notes"), Some(&McpApproval::Auto));

    // Moving back puts it where it was; the same place again changes nothing.
    let (_, view) = setup.move_to("send", "ask", None).await;
    assert_eq!(flag(&view, "send")["place"], "ask");
    let (status, view) = setup.move_to("send", "ask", None).await;
    assert_eq!(status, StatusCode::OK);

    let history = view["history"].as_array().expect("history");
    let moves: Vec<(String, String, String)> = history
        .iter()
        .map(|line| {
            let text = |key: &str| line[key].as_str().unwrap_or("").to_owned();
            (text("flag"), text("from"), text("to"))
        })
        .collect();
    let expected = [
        ("send", "allow", "ask"),
        ("service:notes", "ask", "allow"),
        ("shell", "allow", "ask"),
        ("memory", "ask", "allow"),
        ("desktop", "ask", "ask"),
        ("send", "ask", "allow"),
    ];
    let expected: Vec<(String, String, String)> =
        expected.iter().map(|(a, b, c)| ((*a).into(), (*b).into(), (*c).into())).collect();
    assert_eq!(moves, expected, "newest first, nothing logged for a move that changed nothing");
    assert_eq!(history[4]["mode"], "ask");
}

#[tokio::test]
async fn a_picked_tool_is_granted_and_moving_it_out_revokes_it() {
    let setup = Setup::new(CONFIG).await;
    let grant = |server: &str, tool: &str| {
        setup.api("POST", "/api/permissions/grants", Some(json!({"server": server, "tool": tool})))
    };
    let (status, _) = grant("mail", "list_inbox").await;
    assert_eq!(status, StatusCode::CONFLICT, "a read-only tool needs no grant");
    let (status, _) = grant("mail", "delete_everything").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, view) = grant("mail", "send_mail").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let given = flag(&view, "grant:G-1");
    assert_eq!(given["place"], "granted");
    assert_eq!(
        given["grant"]["rule"],
        json!({"kind": "mcp", "server": "mail", "tool": "send_mail", "recipients": []})
    );
    assert!(given["grant"]["expires_at"].is_string());
    assert_eq!(blocked(given, "allow"), "narrow");
    assert_eq!(view["tools"][0]["granted"], true);
    assert_eq!(view["grant_history"][0]["action"], "granted");
    assert_eq!(view["grant_history"][0]["note"], "settings");
    assert_eq!(view["grant_days"], 30);
    // The grants list of the cards' flow shows it too.
    let (_, grants) = setup.api("GET", "/api/grants", None).await;
    assert_eq!(grants["grants"][0]["id"], "G-1");

    let (status, _) = setup.move_to("grant:G-1", "allow", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, view) = setup.move_to("grant:G-1", "ask", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert!(view["flags"].as_array().expect("flags").iter().all(|f| f["kind"] != "grant"));
    assert_eq!(view["grant_history"][0]["action"], "revoked");
    // A revoke is in the grants' history, not twice.
    assert_eq!(view["history"], json!([]));
    let (status, _) = setup.move_to("grant:G-1", "ask", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_old_config_that_let_payment_through_shows_it_and_can_only_put_it_back() {
    let setup = Setup::new("[policy]\nrequire_approval = [\"send\"]\n").await;
    let view = setup.view().await;
    let payment = flag(&view, "payment");
    assert_eq!(payment["place"], "allow");
    assert!(blocked(payment, "ask").is_null());
    assert_eq!(flag(&view, "publish")["place"], "allow");
    let (status, view) = setup.move_to("payment", "ask", None).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        setup.saved().policy.require_approval,
        [ApprovalCategory::Send, ApprovalCategory::Payment]
    );
    let (status, _) = setup.move_to("payment", "allow", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn spending_is_split_by_kind_and_old_spend_stays_unsplit() {
    let setup = Setup::new("").await;
    let ledger = kairos_core::usage::Ledger::new(setup.state.tasks().dirs().usage.clone());
    // Spend recorded the old way has no split.
    ledger.add_for("claude-opus-5-5", 0.5).expect("old spend");
    let parts = kairos_llm::pricing::CostParts {
        input: 0.25,
        output: 0.5,
        cache_write: 0.125,
        cache_read: 0.0625,
        search: 0.01,
    };
    ledger.add_parts("claude-opus-5-5", &parts).expect("split spend");
    let (status, usage) = setup.api("GET", "/api/usage?days=3", None).await;
    assert_eq!(status, StatusCode::OK, "{usage}");
    let today = &usage["today_parts"];
    assert_eq!(today["input"], 0.25);
    assert_eq!(today["output"], 0.5);
    assert_eq!(today["cache_write"], 0.125);
    assert_eq!(today["cache_read"], 0.0625);
    assert_eq!(today["search"], 0.01);
    assert!((today["unsplit"].as_f64().expect("unsplit") - 0.5).abs() < 1e-9);
    assert_eq!(usage["month_parts"]["output"], 0.5);
    let days = usage["days"].as_array().expect("days");
    assert_eq!(days.len(), 3);
    assert_eq!(days[0]["parts"]["unsplit"], 0.0);
    assert_eq!(days[2]["parts"]["input"], 0.25);
    assert!((usage["today_usd"].as_f64().expect("today") - 1.4475).abs() < 1e-9);
}
