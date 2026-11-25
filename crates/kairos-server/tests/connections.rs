//! The connections screen's API: list, add, edit, switch, remove, sign in and
//! out, secrets, recommended entries. No real network or credential store.

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::State,
    http::{HeaderValue, Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use http_body_util::BodyExt;
use kairos_core::{
    Config, DataDirs,
    agent::Settings,
    config::{
        ApprovalCategory, DesktopApproval, Effort, McpApproval, MemoryApproval, ShellApproval,
    },
    connections::Connections,
    recommended::Checker,
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{Client, ClientOptions};
use kairos_server::{AppState, ClientFactory, TaskManager, router};
use kairos_tools::mcp::{
    oauth::BrowserOpener,
    vault::{MemoryVault, NoVault, Vault},
};
use serde_json::{Value, json};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

struct Setup {
    temp: tempfile::TempDir,
    app: Router,
    state: AppState,
    vault: Arc<dyn Vault>,
    memory: Option<Arc<MemoryVault>>,
    opened: Arc<Mutex<Vec<String>>>,
}

struct RecordingBrowser(Arc<Mutex<Vec<String>>>);

impl BrowserOpener for RecordingBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        self.0.lock().expect("lock").push(url.to_owned());
        Ok(())
    }
}

struct FakeNode(Option<&'static str>);

impl Checker for FakeNode {
    fn node_version(&self) -> Option<String> {
        self.0.map(str::to_owned)
    }
}

fn settings() -> Settings {
    Settings {
        model: "claude-opus-5-5".to_owned(),
        effort: Effort::High,
        max_tokens: 64_000,
        max_turns: 10,
        refusal_fallback: false,
        shell_timeout: Duration::from_secs(60),
        shell_approval: ShellApproval::Auto,
        require_approval: vec![ApprovalCategory::Delete],
        per_task_usd: 5.0,
        daily_usd: 20.0,
        desktop_approval: DesktopApproval::AskOnce,
        sensitive_windows: Vec::new(),
        mcp_approval: Default::default(),
        mcp_default_approval: McpApproval::ReadOnly,
        mcp_timeout: Duration::from_secs(60),
        compact_at_tokens: 150_000,
        max_images: 20,
        memory_approval: MemoryApproval::Guarded,
        small_model: "claude-haiku-5-5".to_owned(),
        auto_title: false,
        agents: Default::default(),
        security: Default::default(),
    }
}

fn setup_with(
    vault: Option<Arc<MemoryVault>>,
    config_text: &str,
    node: Option<&'static str>,
) -> Setup {
    let temp = tempfile::tempdir().expect("temp dir");
    let file = temp.path().join("cfg").join("config.toml");
    fs::create_dir_all(file.parent().expect("dir")).expect("cfg dir");
    fs::write(&file, config_text).expect("config");
    let mut config = Config::from_toml_str(config_text).expect("config parses");
    config.mcp.windows_registry = false;
    let dyn_vault: Arc<dyn Vault> = match &vault {
        Some(memory) => memory.clone(),
        None => Arc::new(NoVault),
    };
    let connections = Connections::new(&config, dyn_vault.clone());
    let toolbox = Toolbox { mcp: Some(connections), ..testing::toolbox() };
    let dirs = DataDirs::new(temp.path().join("data"));
    dirs.ensure().expect("dirs");
    let factory: ClientFactory = Arc::new(|| {
        Client::new("test-key", ClientOptions::default()).map_err(|error| error.to_string())
    });
    let manager =
        TaskManager::new(settings(), toolbox, dirs, temp.path().join("default"), factory, 5)
            .with_desktop_support(None)
            .with_config(config, file);
    let opened = Arc::new(Mutex::new(Vec::new()));
    let state = AppState::new(manager, TOKEN.to_owned())
        .with_browser(Arc::new(RecordingBrowser(opened.clone())))
        .with_checker(Arc::new(FakeNode(node)));
    Setup { temp, app: router(state.clone()), state, vault: dyn_vault, memory: vault, opened }
}

fn setup() -> Setup {
    setup_with(Some(Arc::new(MemoryVault::new())), "", Some("v22.1.0"))
}

impl Setup {
    fn file(&self) -> PathBuf {
        self.temp.path().join("cfg").join("config.toml")
    }

    fn config_text(&self) -> String {
        fs::read_to_string(self.file()).expect("config file")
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

    async fn list(&self) -> Value {
        self.api("GET", "/api/connections", None).await.1
    }

    /// Waits until the named server is in a state other than `connecting`/`logging_in`.
    async fn settled(&self, name: &str) -> Value {
        for _ in 0..500 {
            let view = self.list().await;
            if let Some(server) =
                view["servers"].as_array().and_then(|s| s.iter().find(|s| s["name"] == name))
                && server["state"] != "connecting"
                && server["state"] != "logging_in"
            {
                return server.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{name} did not settle");
    }
}

/// A small MCP server over HTTP without sign-in.
async fn fake_remote() -> String {
    async fn handler(State(_): State<()>, body: Bytes) -> Response {
        let message: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let Some(id) = message.get("id").cloned() else {
            return StatusCode::ACCEPTED.into_response();
        };
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "remote", "version": "1"},
            }),
            "tools/list" => json!({"tools": [
                {"name": "search", "description": "Searches.", "inputSchema": {"type": "object"}, "annotations": {"readOnlyHint": true}},
                {"name": "create", "description": "Creates.", "inputSchema": {"type": "object"}},
            ]}),
            _ => json!({}),
        };
        let mut response = (
            [(header::CONTENT_TYPE, "application/json")],
            json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
        )
            .into_response();
        response.headers_mut().insert("mcp-session-id", HeaderValue::from_static("s"));
        response
    }
    let app = Router::new().route("/mcp", any(handler)).with_state(());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}/mcp", listener.local_addr().expect("addr"));
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

fn remote_body(name: &str, url: &str) -> Value {
    json!({"name": name, "kind": "http", "url": url, "approval": "read_only", "headers": [], "env": []})
}

fn stdio_body(name: &str) -> Value {
    json!({"name": name, "kind": "stdio", "command": "kairos-no-such-program-xyz", "args": ["--flag"],
           "approval": "ask", "env": [], "headers": []})
}

#[tokio::test]
async fn adds_a_remote_service_and_writes_only_plain_settings_to_the_file() {
    let setup = setup_with(
        Some(Arc::new(MemoryVault::new())),
        "# my settings\n[llm]\n# the model\nmodel = \"claude-sonnet-5-5\" # sonnet\n",
        None,
    );
    let url = fake_remote().await;
    let (status, view) = setup.api("GET", "/api/connections", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["servers"], json!([]));
    assert_eq!(
        (view["editable"].as_bool(), view["secrets_supported"].as_bool()),
        (Some(true), Some(true))
    );

    let mut body = remote_body("notes", &url);
    body["headers"] = json!([
        {"name": "X-Team", "value": "kairos", "secret": false},
        {"name": "Authorization", "value": "Bearer super-secret-token", "secret": true},
    ]);
    let (status, view) = setup.api("POST", "/api/connections", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let server = setup.settled("notes").await;
    assert_eq!(server["state"], "connected", "{server}");
    assert_eq!((server["tools"].as_u64(), server["tools_total"].as_u64()), (Some(2), Some(2)));
    assert_eq!(server["transport"], "http");
    assert_eq!(server["editable"], true);
    assert_eq!(server["source"], "config");

    // The file keeps the user's text and gets names of secrets, never values.
    let text = setup.config_text();
    assert!(text.contains("# my settings") && text.contains("# the model"), "{text}");
    assert!(text.contains("model = \"claude-sonnet-5-5\" # sonnet"), "{text}");
    assert!(text.contains("secret_headers = [\"Authorization\"]"), "{text}");
    assert!(text.contains("X-Team"), "{text}");
    assert!(!text.contains("super-secret-token"), "{text}");
    // The API says set / not set, never the value.
    let listed = setup.list().await.to_string();
    assert!(!listed.contains("super-secret-token"), "{listed}");
    let headers = server["headers"].as_array().expect("headers");
    let secret = headers.iter().find(|h| h["name"] == "Authorization").expect("secret header");
    assert_eq!(
        (secret["secret"].as_bool(), secret["set"].as_bool(), &secret["value"]),
        (Some(true), Some(true), &Value::Null)
    );
    assert!(Config::from_toml_str(&text).is_ok());

    // `info` shows the same state to the home screen.
    let (_, info) = setup.api("GET", "/api/info", None).await;
    assert_eq!(info["mcp"][0]["name"], "notes");
    assert_eq!(info["mcp"][0]["state"], "connected");
    assert_eq!(info["mcp"][0]["tools"], 2);

    // The tools list, with one switched off.
    let (_, tools) = setup.api("GET", "/api/connections/notes/tools", None).await;
    assert_eq!(tools.as_array().expect("tools").len(), 2);
    let (status, view) = setup
        .api("PATCH", "/api/connections/notes", Some(json!({"disabled_tools": ["create"]})))
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (_, tools) = setup.api("GET", "/api/connections/notes/tools", None).await;
    let create = tools
        .as_array()
        .expect("tools")
        .iter()
        .find(|t| t["name"] == "create")
        .expect("tool")
        .clone();
    assert_eq!(create["enabled"], false);
    assert!(setup.config_text().contains("disabled_tools = [\"create\"]"));
    // Switching a tool off does not reconnect: still connected with one tool offered.
    let server = setup.settled("notes").await;
    assert_eq!(
        (server["state"].as_str(), server["tools"].as_u64(), server["tools_total"].as_u64()),
        (Some("connected"), Some(1), Some(2))
    );
    let snapshot = setup.state.tasks().toolbox().mcp.clone().expect("connections").snapshot();
    assert_eq!(snapshot.tools().len(), 1);
}

#[tokio::test]
async fn stores_secret_variables_in_the_credential_store_not_in_the_file() {
    let setup = setup();
    let mut body = stdio_body("files");
    body["env"] = json!([
        {"name": "NOTES_DIR", "value": "D:/notes", "secret": false},
        {"name": "API_TOKEN", "value": "tok-9999", "secret": true},
    ]);
    let (status, view) = setup.api("POST", "/api/connections", Some(body)).await;
    assert_eq!(status, StatusCode::OK, "{view}");

    let text = setup.config_text();
    assert!(text.contains("secret_env = [\"API_TOKEN\"]") && text.contains("D:/notes"), "{text}");
    assert!(!text.contains("tok-9999"), "{text}");
    let memory = setup.memory.clone().expect("memory vault");
    assert_eq!(memory.keys(), ["mcp/files/env/API_TOKEN"]);
    assert_eq!(memory.get("mcp/files/env/API_TOKEN").expect("get").as_deref(), Some("tok-9999"));

    // The program does not exist: the reason is shown, and it is not the secret.
    let server = setup.settled("files").await;
    assert_eq!(server["state"], "failed");
    assert!(server["reason"].as_str().expect("reason").contains("cannot start"));
    assert!(!setup.list().await.to_string().contains("tok-9999"));

    // Editing: an empty secret value keeps the stored one; a new value replaces it.
    let mut edit = stdio_body("files");
    edit["env"] = json!([{"name": "API_TOKEN", "value": "", "secret": true}]);
    let (status, _) = setup.api("PUT", "/api/connections/files", Some(edit.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(memory.get("mcp/files/env/API_TOKEN").expect("get").as_deref(), Some("tok-9999"));
    assert!(!setup.config_text().contains("NOTES_DIR"));
    edit["env"] = json!([{"name": "API_TOKEN", "value": "tok-new", "secret": true}]);
    setup.api("PUT", "/api/connections/files", Some(edit.clone())).await;
    assert_eq!(memory.get("mcp/files/env/API_TOKEN").expect("get").as_deref(), Some("tok-new"));
    // Dropping the variable removes the stored secret.
    edit["env"] = json!([]);
    setup.api("PUT", "/api/connections/files", Some(edit)).await;
    assert!(memory.keys().is_empty());
    assert!(!setup.config_text().contains("secret_env"));
}

#[tokio::test]
async fn refuses_secrets_where_there_is_no_credential_store() {
    let setup = setup_with(None, "", None);
    assert_eq!(setup.list().await["secrets_supported"], false);
    let mut body = stdio_body("files");
    body["env"] = json!([{"name": "API_TOKEN", "value": "tok-1", "secret": true}]);
    let (status, response) = setup.api("POST", "/api/connections", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(response["fields"]["env.0"].as_str().expect("message").contains("자격 증명 관리자"));
    // Nothing was written anywhere.
    assert!(!setup.config_text().contains("files"));
    assert!(!setup.config_text().contains("tok-1"));
    // Without secrets it works, and sign-in is refused with a reason.
    let (status, _) = setup.api("POST", "/api/connections", Some(stdio_body("plain"))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, response) = setup
        .api("POST", "/api/connections", Some(remote_body("r", "https://example.test/mcp")))
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let (status, response) = setup.api("POST", "/api/connections/r/login", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(response["error"].as_str().expect("message").contains("자격 증명 관리자"));
}

#[tokio::test]
async fn refuses_what_would_put_a_secret_in_the_file_and_other_bad_input() {
    let setup = setup();
    let field = |response: &Value, key: &str| response["fields"][key].as_str().map(str::to_owned);

    let mut body = stdio_body("bad name");
    body["command"] = json!("");
    let (status, response) = setup.api("POST", "/api/connections", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        field(&response, "name").is_some() && field(&response, "command").is_some(),
        "{response}"
    );

    // A token-looking name must be marked secret, so the value never reaches the file.
    let mut body = remote_body("a", "https://example.test/mcp");
    body["headers"] = json!([{"name": "Authorization", "value": "Bearer x", "secret": false}]);
    let (_, response) = setup.api("POST", "/api/connections", Some(body)).await;
    assert!(field(&response, "headers.0").expect("refused").contains("비밀"), "{response}");
    let mut body = stdio_body("a");
    body["env"] = json!([{"name": "GITHUB_TOKEN", "value": "x", "secret": false}]);
    let (_, response) = setup.api("POST", "/api/connections", Some(body)).await;
    assert!(field(&response, "env.0").is_some(), "{response}");

    // Addresses: credentials in the address, plain http to another PC, tokens in the query.
    for (url, why) in [
        ("https://user:pass@example.test/mcp", "아이디"),
        ("http://example.test/mcp", "http"),
        ("https://example.test/mcp?api_key=abc", "토큰"),
        ("ftp://example.test/mcp", "https"),
        ("not a url", "형식"),
    ] {
        let (status, response) =
            setup.api("POST", "/api/connections", Some(remote_body("a", url))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}");
        assert!(field(&response, "url").expect("url refused").contains(why), "{url}: {response}");
    }
    // A local server over plain http is fine.
    let (status, _) = setup
        .api("POST", "/api/connections", Some(remote_body("local", "http://127.0.0.1:9/mcp")))
        .await;
    assert_eq!(status, StatusCode::OK);

    // A secret without a value cannot be added; duplicates and renames are refused.
    let mut body = stdio_body("s");
    body["env"] = json!([{"name": "API_KEY", "value": "", "secret": true}]);
    let (_, response) = setup.api("POST", "/api/connections", Some(body)).await;
    assert!(field(&response, "env.0").is_some());
    let (status, _) = setup.api("POST", "/api/connections", Some(stdio_body("dup"))).await;
    assert_eq!(status, StatusCode::OK);
    let (status, response) = setup.api("POST", "/api/connections", Some(stdio_body("DUP"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(field(&response, "name").is_some());
    let (status, response) =
        setup.api("PUT", "/api/connections/dup", Some(stdio_body("other"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    let (status, _) = setup.api("PUT", "/api/connections/nobody", Some(stdio_body("nobody"))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = setup.api("DELETE", "/api/connections/nobody", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) =
        setup.api("PATCH", "/api/connections/dup", Some(json!({"approval": "sometimes"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn switches_edits_and_removes_without_a_restart() {
    let setup = setup();
    let url = fake_remote().await;
    setup.api("POST", "/api/connections", Some(remote_body("notes", &url))).await;
    assert_eq!(setup.settled("notes").await["state"], "connected");
    let connections = setup.state.tasks().toolbox().mcp.clone().expect("connections");
    assert_eq!(connections.snapshot().tools().len(), 2);

    // Approval mode reaches the settings new tasks start with.
    let (status, _) =
        setup.api("PATCH", "/api/connections/notes", Some(json!({"approval": "auto"}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(setup.state.tasks().settings().mcp_approval["notes"], McpApproval::Auto);

    // Off: kept in the list, not connected, no tools for new tasks.
    let (_, view) =
        setup.api("PATCH", "/api/connections/notes", Some(json!({"enabled": false}))).await;
    assert_eq!(view["servers"][0]["state"], "disabled");
    assert_eq!(view["servers"][0]["enabled"], false);
    assert!(connections.snapshot().is_empty());
    assert!(setup.config_text().contains("enabled = false"));
    setup.api("PATCH", "/api/connections/notes", Some(json!({"enabled": true}))).await;
    assert_eq!(setup.settled("notes").await["state"], "connected");

    // Reconnect.
    let (status, _) = setup.api("POST", "/api/connections/notes/reconnect", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(setup.settled("notes").await["state"], "connected");
    let (status, _) = setup.api("POST", "/api/connections/nobody/reconnect", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Remove.
    let (status, view) = setup.api("DELETE", "/api/connections/notes", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["servers"], json!([]));
    assert!(connections.snapshot().is_empty());
    assert!(!setup.config_text().contains("notes"));
    assert!(Config::from_toml_str(&setup.config_text()).is_ok());
}

#[tokio::test]
async fn sign_in_is_started_from_the_window_and_signing_out_clears_it() {
    let setup = setup();
    // A server that asks for a sign-in, but cannot be reached for the metadata.
    setup
        .api("POST", "/api/connections", Some(remote_body("cloud", "http://127.0.0.1:9/mcp")))
        .await;
    let first = setup.settled("cloud").await;
    assert_eq!(first["state"], "failed");

    let (status, response) = setup.api("POST", "/api/connections/cloud/login", None).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    // Signing in switches the server to OAuth in the file.
    assert!(setup.config_text().contains("oauth = true"));
    let server = setup.settled("cloud").await;
    assert_eq!(server["state"], "needs_login", "{server}");
    assert_eq!(server["oauth"], true);
    assert_eq!(server["signed_in"], false);
    assert!(server["reason"].as_str().expect("reason").contains("sign-in failed"));
    assert!(setup.opened.lock().expect("lock").is_empty(), "no address, so no browser");

    let (status, _) = setup.api("POST", "/api/connections/cloud/login/cancel", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, view) = setup.api("POST", "/api/connections/cloud/logout", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["servers"][0]["state"], "needs_login");
    assert!(setup.vault.get("mcp/cloud/oauth").expect("get").is_none());
    let (status, _) = setup.api("POST", "/api/connections/nobody/login", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Local servers cannot sign in.
    setup.api("POST", "/api/connections", Some(stdio_body("local"))).await;
    let (status, _) = setup.api("POST", "/api/connections/local/login", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn recommended_entries_check_their_prerequisites() {
    let missing = setup_with(Some(Arc::new(MemoryVault::new())), "", None);
    let (status, list) = missing.api("GET", "/api/connections/recommended", None).await;
    assert_eq!(status, StatusCode::OK);
    let browser = list
        .as_array()
        .expect("list")
        .iter()
        .find(|e| e["id"] == "browser")
        .expect("browser")
        .clone();
    assert_eq!(browser["ready"], false);
    assert_eq!(browser["needs"], "Node.js 20 이상");
    assert!(browser["problem"].as_str().expect("problem").contains("설치되어 있지 않습니다"));
    assert_eq!(browser["command"], "npx");
    assert_eq!(browser["args"], json!(["-y", "@playwright/mcp@latest"]));
    // Remote entries need nothing.
    let remote = list
        .as_array()
        .expect("list")
        .iter()
        .find(|e| e["id"] == "deepwiki")
        .expect("deepwiki")
        .clone();
    assert_eq!((remote["ready"].as_bool(), &remote["needs"]), (Some(true), &Value::Null));
    assert!(remote["url"].as_str().expect("url").starts_with("https://"));

    let old = setup_with(Some(Arc::new(MemoryVault::new())), "", Some("v18.0.0"));
    let (_, list) = old.api("GET", "/api/connections/recommended", None).await;
    let browser =
        list.as_array().expect("list").iter().find(|e| e["id"] == "browser").expect("browser");
    assert_eq!(browser["ready"], false);
    assert!(browser["problem"].as_str().expect("problem").contains("18"));

    let fine = setup();
    let (_, list) = fine.api("GET", "/api/connections/recommended", None).await;
    let browser =
        list.as_array().expect("list").iter().find(|e| e["id"] == "browser").expect("browser");
    assert_eq!(browser["ready"], true);
    // Choosing an entry installs nothing: the list is only data.
    assert!(!fine.config_text().contains("playwright"));
}

#[tokio::test]
async fn servers_of_an_old_config_file_are_listed_and_editable() {
    let setup = setup_with(
        Some(Arc::new(MemoryVault::new())),
        "[[mcp.servers]]\nname = \"windows-mcp\"\ncommand = \"kairos-no-such-program-xyz\"\nargs = [\"windows-mcp\"]\n\n[mcp.servers.env]\nNOTES_DIR = \"D:/notes\"\n",
        None,
    );
    let server = setup.settled("windows-mcp").await;
    assert_eq!(server["editable"], true);
    assert_eq!(server["approval"], "read_only");
    assert_eq!(server["command"], "kairos-no-such-program-xyz");
    assert_eq!(server["env"][0]["name"], "NOTES_DIR");
    assert_eq!(server["env"][0]["value"], "D:/notes");
    assert_eq!(server["oauth"], false);
    assert_eq!(server["enabled"], true);

    // The Windows registry toggle is a normal setting and applies at once.
    let (status, view) = setup
        .api("PUT", "/api/config", Some(json!({"values": {"mcp.windows_registry": false}})))
        .await;
    assert_eq!(status, StatusCode::OK);
    let field = view["fields"]
        .as_array()
        .expect("fields")
        .iter()
        .find(|f| f["key"] == "mcp.windows_registry")
        .expect("field")
        .clone();
    assert_eq!(field["pending"], false);
    assert_eq!(setup.list().await["registry"]["enabled"], false);
}
