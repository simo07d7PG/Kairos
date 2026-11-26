//! The connections screen's API: list, add, change, remove, sign in and out.
//!
//! The config file stays the place for non-secret settings (written through
//! the comment-keeping editor, so `kairos run` sees the same servers). Secret
//! values go to the credential store and are never returned or logged; the API
//! only says whether one is set. Only the user does any of this, through this
//! API: no tool of Claude's can reach it.

use std::{collections::BTreeMap, str::FromStr, sync::Arc};

use axum::{
    Json,
    extract::{Path, State},
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
};
use kairos_core::{
    config::{Config, McpApproval, McpServerConfig},
    config_edit,
    connections::{Connections, LOGIN_TIMEOUT},
    recommended,
};
use kairos_tools::mcp::{
    ConnState, ServerSource, ServerStatus, TransportKind,
    meta::clean_text,
    vault::{self},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AppState,
    config_api::{self, ChangeError},
    error,
    jobs::ConfigState,
};

pub(crate) fn state_name(state: &ConnState) -> &'static str {
    match state {
        ConnState::Connecting => "connecting",
        ConnState::Connected => "connected",
        ConnState::Failed(_) => "failed",
        ConnState::NeedsLogin(_) => "needs_login",
        ConnState::LoggingIn(_) => "logging_in",
        ConnState::Disabled => "disabled",
    }
}

/// An environment variable or header as the screen shows it. A secret's value is never included.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct VarView {
    pub name: String,
    /// The value, for a plain setting.
    pub value: Option<String>,
    pub secret: bool,
    /// A secret has a stored value.
    pub set: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ConnectionView {
    pub name: String,
    /// `config` or `windows`.
    #[cfg_attr(test, ts(type = "\"config\" | \"windows\""))]
    pub source: &'static str,
    /// `stdio` or `http`.
    #[cfg_attr(test, ts(type = "\"stdio\" | \"http\""))]
    pub transport: &'static str,
    /// `connecting`, `connected`, `failed`, `needs_login`, `logging_in` or `disabled`.
    pub state: String,
    /// Why it failed or needs a sign-in.
    pub reason: Option<String>,
    /// While signing in: the address to open if the browser did not.
    pub login_url: Option<String>,
    pub enabled: bool,
    #[cfg_attr(test, ts(type = "number"))]
    pub tools: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub tools_total: usize,
    /// `read_only`, `ask` or `auto`.
    pub approval: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: Option<String>,
    pub env: Vec<VarView>,
    pub headers: Vec<VarView>,
    pub oauth: bool,
    /// His own OAuth client's id, where the server registers none (Google).
    pub oauth_client_id: Option<String>,
    /// Its secret is stored (the value is never sent).
    pub oauth_client_secret_set: bool,
    pub oauth_scopes: Vec<String>,
    pub signed_in: Option<bool>,
    /// Can be edited and removed here (servers of the config file).
    pub editable: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct RegistryView {
    /// This PC can have a Windows registry at all.
    pub available: bool,
    pub enabled: bool,
    pub approval: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ConnectionsView {
    pub servers: Vec<ConnectionView>,
    pub registry: RegistryView,
    /// Secret values can be stored on this PC (Windows Credential Manager).
    pub secrets_supported: bool,
    /// Servers can be added and changed (there is a config file to write).
    pub editable: bool,
    /// The config file the servers are written to.
    pub file: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ToolView {
    pub name: String,
    pub description: String,
    pub read_only: bool,
    pub enabled: bool,
    /// Why the tool cannot be used, when it was refused.
    pub rejected: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct VarBody {
    pub name: String,
    /// The value. For a secret, empty keeps the stored value.
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub secret: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct ConnectionBody {
    pub name: String,
    /// `stdio` or `http`.
    pub kind: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub env: Vec<VarBody>,
    #[serde(default)]
    pub headers: Vec<VarBody>,
    #[serde(default)]
    pub oauth: bool,
    /// His own OAuth client's id; empty for dynamic registration.
    #[serde(default)]
    pub oauth_client_id: String,
    /// Its secret; empty keeps the stored one.
    #[serde(default)]
    pub oauth_client_secret: String,
    #[serde(default)]
    pub oauth_scopes: Vec<String>,
    /// `read_only`, `ask` or `auto`.
    pub approval: String,
}

/// A partial change from the list: any of these.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct ConnectionPatch {
    #[cfg_attr(test, ts(optional = nullable))]
    pub enabled: Option<bool>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub approval: Option<String>,
    /// The tools switched off (their names on the server).
    #[cfg_attr(test, ts(optional = nullable))]
    pub disabled_tools: Option<Vec<String>>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct RecommendedView {
    pub id: String,
    pub title: String,
    pub description: String,
    /// `stdio` or `http`.
    pub kind: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: String,
    pub oauth: bool,
    /// The sign-in needs his own OAuth client (the server registers none).
    pub own_client: bool,
    /// Scopes to fill in for that client.
    pub oauth_scopes: Vec<String>,
    pub approval: String,
    /// What it needs, in words (e.g. `Node.js 20 이상`).
    pub needs: Option<String>,
    /// The PC has what it needs.
    pub ready: bool,
    /// What is missing.
    pub problem: Option<String>,
}

fn approval_name(approval: McpApproval) -> &'static str {
    match approval {
        McpApproval::ReadOnly => "read_only",
        McpApproval::Ask => "ask",
        McpApproval::Auto => "auto",
    }
}

fn parse_approval(text: &str) -> Option<McpApproval> {
    match text {
        "read_only" => Some(McpApproval::ReadOnly),
        "ask" => Some(McpApproval::Ask),
        "auto" => Some(McpApproval::Auto),
        _ => None,
    }
}

fn connections_of(state: &AppState) -> Option<Arc<Connections>> {
    state.tasks().toolbox().mcp.clone()
}

fn plain_var(name: &str, value: &str) -> VarView {
    VarView { name: name.to_owned(), value: Some(value.to_owned()), secret: false, set: true }
}

fn view_of(state: &AppState) -> ConnectionsView {
    let tasks = state.tasks();
    let config = tasks.config_state();
    let saved = config.as_ref().map(|c| c.saved.clone()).unwrap_or_default();
    let Some(connections) = connections_of(state) else {
        return ConnectionsView {
            servers: Vec::new(),
            registry: registry_view(&saved),
            secrets_supported: false,
            editable: false,
            file: None,
        };
    };
    let statuses = connections.hub().status();
    let registry_specs = connections.registry_servers();
    let mut servers = Vec::new();
    for status in &statuses {
        let configured = saved.mcp.servers.iter().find(|s| s.name == status.name);
        match (status.source, configured) {
            (ServerSource::Config, Some(server)) => {
                servers.push(config_server_view(&connections, server, status));
            }
            (ServerSource::WindowsRegistry, _) => {
                let spec = registry_specs.iter().find(|s| s.name == status.name);
                let (command, args) = match spec.map(|s| &s.transport) {
                    Some(kairos_tools::mcp::Transport::Stdio { command, args }) => {
                        (command.clone(), args.clone())
                    }
                    _ => (String::new(), Vec::new()),
                };
                servers.push(ConnectionView {
                    source: "windows",
                    approval: approval_name(saved.mcp.windows_registry_approval).to_owned(),
                    command,
                    args,
                    editable: false,
                    ..base_view(status)
                });
            }
            // A server the hub has but the config does not (the file changed under it).
            (ServerSource::Config, None) => servers.push(base_view(status)),
        }
    }
    ConnectionsView {
        servers,
        registry: registry_view(&saved),
        secrets_supported: connections.vault().supported(),
        editable: config.is_some(),
        file: config.map(|c| c.path.display().to_string()),
    }
}

fn registry_view(config: &Config) -> RegistryView {
    RegistryView {
        available: cfg!(windows),
        enabled: config.mcp.windows_registry,
        approval: approval_name(config.mcp.windows_registry_approval).to_owned(),
    }
}

fn base_view(status: &ServerStatus) -> ConnectionView {
    let (reason, login_url) = match &status.state {
        ConnState::Failed(why) | ConnState::NeedsLogin(why) => (Some(clean_text(why, 400)), None),
        ConnState::LoggingIn(url) => (None, url.clone()),
        _ => (None, None),
    };
    ConnectionView {
        name: status.name.clone(),
        source: "config",
        transport: match status.transport {
            TransportKind::Stdio => "stdio",
            TransportKind::Http => "http",
        },
        state: state_name(&status.state).to_owned(),
        reason,
        login_url,
        enabled: !matches!(status.state, ConnState::Disabled),
        tools: status.tools,
        tools_total: status.tools_total,
        approval: "read_only".to_owned(),
        command: String::new(),
        args: Vec::new(),
        url: None,
        env: Vec::new(),
        headers: Vec::new(),
        oauth: false,
        oauth_client_id: None,
        oauth_client_secret_set: false,
        oauth_scopes: Vec::new(),
        signed_in: status.signed_in,
        editable: false,
    }
}

fn config_server_view(
    connections: &Connections,
    server: &McpServerConfig,
    status: &ServerStatus,
) -> ConnectionView {
    let secrets = connections.secret_state(server);
    let mut env: Vec<VarView> = server.env.iter().map(|(k, v)| plain_var(k, v)).collect();
    env.extend(server.secret_env.iter().map(|name| VarView {
        name: name.clone(),
        value: None,
        secret: true,
        set: secrets.env.get(name).copied().unwrap_or(false),
    }));
    let mut headers: Vec<VarView> = server.headers.iter().map(|(k, v)| plain_var(k, v)).collect();
    headers.extend(server.secret_headers.iter().map(|name| VarView {
        name: name.clone(),
        value: None,
        secret: true,
        set: secrets.headers.get(name).copied().unwrap_or(false),
    }));
    ConnectionView {
        enabled: server.enabled,
        approval: approval_name(server.approval).to_owned(),
        command: server.command.clone(),
        args: server.args.clone(),
        url: server.url.clone(),
        env,
        headers,
        oauth: server.oauth,
        oauth_client_id: server.oauth_client_id.clone(),
        oauth_client_secret_set: server.oauth_client_id.is_some()
            && connections
                .vault()
                .get(&vault::oauth_client_key(&server.name))
                .ok()
                .flatten()
                .is_some(),
        oauth_scopes: server.oauth_scopes.clone(),
        editable: true,
        ..base_view(status)
    }
}

pub(crate) async fn list(State(state): State<AppState>) -> Response {
    Json(view_of(&state)).into_response()
}

pub(crate) async fn tools(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(connections) = connections_of(&state) else {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    };
    if !connections.hub().status().iter().any(|s| s.name == name) {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    }
    let list: Vec<ToolView> = connections
        .hub()
        .server_tools(&name)
        .into_iter()
        .map(|tool| ToolView {
            name: clean_text(&tool.name, 128),
            description: tool.description,
            read_only: tool.read_only,
            enabled: tool.enabled,
            rejected: tool.rejected,
        })
        .collect();
    Json(list).into_response()
}

pub(crate) async fn recommended(State(state): State<AppState>) -> Response {
    let checker = state.checker.clone();
    let list = tokio::task::spawn_blocking(move || {
        recommended::ENTRIES
            .iter()
            .map(|entry| {
                let (needs, check) = match entry.needs {
                    recommended::Needs::Nothing => (None, Ok(())),
                    recommended::Needs::OwnClient => {
                        (Some("Google Cloud의 OAuth 클라이언트(데스크톱 앱)".to_owned()), Ok(()))
                    }
                    recommended::Needs::Node(major) => (
                        Some(format!("Node.js {major} 이상")),
                        recommended::check(entry.needs, checker.as_ref()),
                    ),
                };
                let (kind, command, args, url, oauth) = match &entry.kind {
                    recommended::Kind::Local { command, args } => (
                        "stdio",
                        (*command).to_owned(),
                        args.iter().map(|a| (*a).to_owned()).collect(),
                        String::new(),
                        false,
                    ),
                    recommended::Kind::Remote { url, oauth } => {
                        ("http", String::new(), Vec::new(), (*url).to_owned(), *oauth)
                    }
                };
                RecommendedView {
                    id: entry.id.to_owned(),
                    title: entry.title.to_owned(),
                    description: entry.description.to_owned(),
                    kind: kind.to_owned(),
                    command,
                    args,
                    url,
                    oauth,
                    own_client: entry.needs == recommended::Needs::OwnClient,
                    oauth_scopes: entry.scopes.iter().map(|s| (*s).to_owned()).collect(),
                    approval: entry.approval.to_owned(),
                    needs,
                    ready: check.is_ok(),
                    problem: check.err(),
                }
            })
            .collect::<Vec<_>>()
    })
    .await;
    match list {
        Ok(list) => Json(list).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "추천 목록을 만들지 못했어요."),
    }
}

const NO_SERVER: &str = "그런 연결이 없어요.";
const NO_FILE: &str = "이렇게 실행할 때는 연결을 바꿀 수 없어요.";
const NO_STORE: &str =
    "이 PC에는 비밀 값을 안전하게 보관할 곳(Windows 자격 증명 관리자)이 없어서 저장하지 않아요.";

/// Why a change was refused.
enum Failure {
    Fields { message: String, fields: BTreeMap<String, String> },
    Status(StatusCode, String),
}

impl Failure {
    fn field(key: &str, message: &str) -> Self {
        Self::Fields {
            message: "입력하신 내용을 확인해 주세요.".to_owned(),
            fields: BTreeMap::from([(key.to_owned(), message.to_owned())]),
        }
    }

    fn into_response(self) -> Response {
        match self {
            Self::Fields { message, fields } => {
                (StatusCode::BAD_REQUEST, Json(json!({ "error": message, "fields": fields })))
                    .into_response()
            }
            Self::Status(status, message) => error(status, &message),
        }
    }
}

impl From<ChangeError> for Failure {
    fn from(error: ChangeError) -> Self {
        match error {
            ChangeError::Invalid { message, fields } => Self::Fields { message, fields },
            ChangeError::File(message) => Self::Status(StatusCode::INTERNAL_SERVER_ERROR, message),
        }
    }
}

/// Words in a name that mark a value as a secret.
const SECRET_WORDS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "api-key",
    "authorization",
    "cookie",
    "credential",
    "bearer",
];

fn looks_secret(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|word| lower.contains(word))
}

fn valid_server_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// What a valid add or edit amounts to.
struct Checked {
    server: McpServerConfig,
    /// Secret values to store (key, value).
    store: Vec<(String, String)>,
    /// Stored secrets that are no longer wanted.
    forget: Vec<String>,
}

fn check_url(url: &str) -> Result<(), &'static str> {
    let uri = Uri::from_str(url).map_err(|_| "주소 형식이 올바르지 않아요.")?;
    let scheme = uri.scheme_str().unwrap_or("");
    let authority = uri.authority().ok_or("주소에 서버 이름이 없어요.")?;
    if !(scheme == "https" || scheme == "http") {
        return Err("https:// 로 시작하는 주소를 넣어 주세요.");
    }
    if authority.as_str().contains('@') {
        return Err("주소에 아이디나 비밀번호는 넣지 말아 주세요. 비밀 헤더를 쓰시면 돼요.");
    }
    let host = authority.host();
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    if scheme == "http" && !local {
        return Err(
            "암호화되지 않은 http:// 는 이 PC 안의 서버에만 쓸 수 있어요. https:// 를 써 주세요.",
        );
    }
    if uri.query().is_some_and(looks_secret) {
        return Err("주소에 토큰이나 키는 넣지 말아 주세요. 비밀 헤더를 쓰시면 돼요.");
    }
    Ok(())
}

fn check_vars(prefix: &str, vars: &[VarBody], header: bool, fields: &mut BTreeMap<String, String>) {
    let mut seen = std::collections::HashSet::new();
    for (index, var) in vars.iter().enumerate() {
        let key = format!("{prefix}.{index}");
        let name = var.name.trim();
        let valid = if header {
            axum::http::HeaderName::from_bytes(name.as_bytes()).is_ok() && name.len() <= 100
        } else {
            let mut chars = name.chars();
            chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
                && name.len() <= 100
        };
        if !valid {
            fields.insert(key, "이름이 올바르지 않아요.".to_owned());
        } else if !seen.insert(name.to_ascii_lowercase()) {
            fields.insert(key, "같은 이름이 두 번 있어요.".to_owned());
        } else if var.value.chars().count() > 4000 || var.value.contains('\0') {
            fields.insert(key, "값이 올바르지 않아요.".to_owned());
        } else if !var.secret && looks_secret(name) {
            fields.insert(
                key,
                "비밀 값처럼 보여요. '비밀'을 켜시면 설정 파일 대신 자격 증명 관리자에 저장해요."
                    .to_owned(),
            );
        }
    }
}

/// Checks the form of an add or edit. `existing` is the entry being edited.
fn check_body(
    body: &ConnectionBody,
    existing: Option<&McpServerConfig>,
    secrets_supported: bool,
) -> Result<Checked, Failure> {
    let mut fields = BTreeMap::new();
    let name = body.name.trim();
    if !valid_server_name(name) {
        fields.insert("name".to_owned(), "이름은 영문, 숫자, - _ 로 1~32자여야 해요.".to_owned());
    } else if name.to_ascii_lowercase().starts_with("windows-") && existing.is_none() {
        fields.insert("name".to_owned(), "windows- 로 시작하는 이름은 쓸 수 없어요.".to_owned());
    }
    let approval = match parse_approval(&body.approval) {
        Some(approval) => approval,
        None => {
            fields.insert("approval".to_owned(), "목록에 있는 값을 골라 주세요.".to_owned());
            McpApproval::ReadOnly
        }
    };
    let remote = match body.kind.as_str() {
        "stdio" => false,
        "http" => true,
        _ => {
            fields.insert("kind".to_owned(), "연결 방식을 골라 주세요.".to_owned());
            false
        }
    };
    if remote {
        match check_url(body.url.trim()) {
            Ok(()) => {}
            Err(message) => {
                fields.insert("url".to_owned(), message.to_owned());
            }
        }
        check_vars("headers", &body.headers, true, &mut fields);
    } else {
        let command = body.command.trim();
        if command.is_empty() || command.chars().count() > 500 || command.contains('\0') {
            fields.insert("command".to_owned(), "실행할 프로그램을 넣어 주세요.".to_owned());
        }
        if body.args.len() > 100 || body.args.iter().any(|a| a.chars().count() > 2000) {
            fields.insert("args".to_owned(), "인수가 너무 많거나 길어요.".to_owned());
        }
        check_vars("env", &body.env, false, &mut fields);
    }

    let vars = if remote { &body.headers } else { &body.env };
    let prefix = if remote { "headers" } else { "env" };
    let mut server = if remote {
        McpServerConfig::remote(name, body.url.trim())
    } else {
        McpServerConfig::local(name, body.command.trim())
    };
    server.args = if remote {
        Vec::new()
    } else {
        body.args.iter().map(|a| a.trim_end().to_owned()).filter(|a| !a.is_empty()).collect()
    };
    server.oauth = remote && body.oauth;
    server.approval = approval;
    let client_id = body.oauth_client_id.trim();
    let mut store = Vec::new();
    if server.oauth && !client_id.is_empty() {
        if client_id.chars().count() > 300 || client_id.chars().any(char::is_whitespace) {
            fields.insert(
                "oauth_client_id".to_owned(),
                "클라이언트 ID가 올바르지 않아요.".to_owned(),
            );
        }
        server.oauth_client_id = Some(client_id.to_owned());
        server.oauth_scopes = body
            .oauth_scopes
            .iter()
            .map(|scope| scope.trim().to_owned())
            .filter(|scope| !scope.is_empty())
            .collect();
        let secret = body.oauth_client_secret.trim();
        let kept = existing.is_some_and(|old| old.oauth_client_id.is_some());
        if !secret.is_empty() {
            if !secrets_supported {
                fields.insert("oauth_client_secret".to_owned(), NO_STORE.to_owned());
            } else {
                store.push((vault::oauth_client_key(name), secret.to_owned()));
            }
        } else if !kept {
            fields.insert(
                "oauth_client_secret".to_owned(),
                "클라이언트 보안 비밀을 넣어 주세요.".to_owned(),
            );
        }
    }
    if let Some(old) = existing {
        server.enabled = old.enabled;
        server.disabled_tools = old.disabled_tools.clone();
    }

    let old_secrets: Vec<String> = existing
        .map(|old| if remote { old.secret_headers.clone() } else { old.secret_env.clone() })
        .unwrap_or_default();
    for (index, var) in vars.iter().enumerate() {
        let var_name = var.name.trim().to_owned();
        if var_name.is_empty() {
            continue;
        }
        if var.secret {
            let key = if remote {
                server.secret_headers.push(var_name.clone());
                vault::header_key(name, &var_name)
            } else {
                server.secret_env.push(var_name.clone());
                vault::env_key(name, &var_name)
            };
            if !secrets_supported {
                fields.insert(format!("{prefix}.{index}"), NO_STORE.to_owned());
            } else if var.value.is_empty() {
                let kept = old_secrets.iter().any(|old| old.eq_ignore_ascii_case(&var_name));
                if !kept {
                    fields.insert(format!("{prefix}.{index}"), "값을 넣어 주세요.".to_owned());
                }
            } else {
                store.push((key, var.value.clone()));
            }
        } else if remote {
            server.headers.insert(var_name, var.value.clone());
        } else {
            server.env.insert(var_name, var.value.clone());
        }
    }
    if !fields.is_empty() {
        return Err(Failure::Fields {
            message: "입력하신 내용을 확인해 주세요.".to_owned(),
            fields,
        });
    }
    let new_set: Vec<String> =
        if remote { server.secret_headers.clone() } else { server.secret_env.clone() };
    let mut forget: Vec<String> = existing
        .map(|old| {
            let mut keys = Vec::new();
            for env in &old.secret_env {
                if remote || !new_set.iter().any(|n| n == env) {
                    keys.push(vault::env_key(&old.name, env));
                }
            }
            for header in &old.secret_headers {
                if !remote || !new_set.iter().any(|n| n.eq_ignore_ascii_case(header)) {
                    keys.push(vault::header_key(&old.name, header));
                }
            }
            keys
        })
        .unwrap_or_default();
    // Leaving OAuth (or the remote kind) drops the stored sign-in.
    if existing.is_some_and(|old| old.oauth) && !server.oauth {
        forget.push(vault::oauth_key(name));
    }
    // A sign-in made with another client (or none) is no good with this one.
    if existing.is_some_and(|old| old.oauth_client_id != server.oauth_client_id) {
        forget.push(vault::oauth_key(name));
        if server.oauth_client_id.is_none() {
            forget.push(vault::oauth_client_key(name));
        }
    }
    Ok(Checked { server, store, forget })
}

/// Runs a change of the config file and the stored secrets. The file is the
/// last thing written, so a refused change leaves nothing half done.
fn mutate(
    state: &AppState,
    change: impl FnOnce(&ConfigState, &Arc<Connections>) -> Result<Config, Failure>,
) -> Result<(), Failure> {
    let Some(connections) = connections_of(state) else {
        return Err(Failure::Status(StatusCode::SERVICE_UNAVAILABLE, NO_FILE.to_owned()));
    };
    let result = state.tasks().update_config(|current| change(current, &connections));
    match result {
        None => Err(Failure::Status(StatusCode::SERVICE_UNAVAILABLE, NO_FILE.to_owned())),
        Some(Err(failure)) => Err(failure),
        Some(Ok(_)) => Ok(()),
    }
}

async fn blocking(
    state: AppState,
    work: impl FnOnce(&AppState) -> Result<(), Failure> + Send + 'static,
) -> Response {
    let done = state.clone();
    match tokio::task::spawn_blocking(move || work(&state)).await {
        Ok(Ok(())) => Json(view_of(&done)).into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "연결을 바꾸지 못했어요."),
    }
}

fn store_secrets(connections: &Connections, checked: &Checked) -> Result<(), Failure> {
    let mut written = Vec::new();
    for (key, value) in &checked.store {
        if let Err(why) = connections.store_secret(key, value) {
            for key in written {
                let _ = connections.vault().delete(key);
            }
            tracing::warn!(error = %why, "cannot store a connection secret");
            return Err(Failure::Status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "비밀 값을 자격 증명 관리자에 저장하지 못했어요.".to_owned(),
            ));
        }
        written.push(key.as_str());
    }
    Ok(())
}

pub(crate) async fn add(
    State(state): State<AppState>,
    Json(body): Json<ConnectionBody>,
) -> Response {
    blocking(state, move |state| {
        let supported = connections_of(state).is_some_and(|c| c.vault().supported());
        let checked = check_body(&body, None, supported)?;
        mutate(state, |current, connections| {
            if current
                .saved
                .mcp
                .servers
                .iter()
                .any(|s| s.name.eq_ignore_ascii_case(&checked.server.name))
            {
                return Err(Failure::field("name", "같은 이름의 연결이 이미 있어요."));
            }
            store_secrets(connections, &checked)?;
            let saved = config_api::rewrite(current, |text| {
                config_edit::upsert_mcp_server(text, &checked.server)
            });
            match saved {
                Ok(config) => Ok(config),
                Err(error) => {
                    for (key, _) in &checked.store {
                        let _ = connections.vault().delete(key);
                    }
                    Err(error.into())
                }
            }
        })
    })
    .await
}

pub(crate) async fn edit(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<ConnectionBody>,
) -> Response {
    blocking(state, move |state| {
        mutate(state, |current, connections| {
            let existing = current
                .saved
                .mcp
                .servers
                .iter()
                .find(|s| s.name == name)
                .ok_or_else(|| Failure::Status(StatusCode::NOT_FOUND, NO_SERVER.to_owned()))?;
            if body.name.trim() != name {
                return Err(Failure::field(
                    "name",
                    "이름은 바꿀 수 없어요. 지우고 새로 추가해 주세요.",
                ));
            }
            let checked = check_body(&body, Some(existing), connections.vault().supported())?;
            store_secrets(connections, &checked)?;
            let config = config_api::rewrite(current, |text| {
                config_edit::upsert_mcp_server(text, &checked.server)
            })?;
            for key in &checked.forget {
                let _ = connections.vault().delete(key);
            }
            Ok(config)
        })
    })
    .await
}

pub(crate) async fn patch(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(body): Json<ConnectionPatch>,
) -> Response {
    blocking(state, move |state| {
        mutate(state, |current, _| {
            let mut server = find(current, &name)?;
            if let Some(enabled) = body.enabled {
                server.enabled = enabled;
            }
            if let Some(approval) = &body.approval {
                server.approval = parse_approval(approval)
                    .ok_or_else(|| Failure::field("approval", "목록에 있는 값을 골라 주세요."))?;
            }
            if let Some(list) = &body.disabled_tools {
                if list.len() > 1000 || list.iter().any(|t| t.chars().count() > 128) {
                    return Err(Failure::field("disabled_tools", "도구 목록이 올바르지 않아요."));
                }
                let mut unique: Vec<String> = Vec::new();
                for tool in list {
                    if !unique.contains(tool) {
                        unique.push(tool.clone());
                    }
                }
                server.disabled_tools = unique;
            }
            Ok(config_api::rewrite(current, |text| config_edit::upsert_mcp_server(text, &server))?)
        })
    })
    .await
}

fn find(current: &ConfigState, name: &str) -> Result<McpServerConfig, Failure> {
    current
        .saved
        .mcp
        .servers
        .iter()
        .find(|s| s.name == name)
        .cloned()
        .ok_or_else(|| Failure::Status(StatusCode::NOT_FOUND, NO_SERVER.to_owned()))
}

pub(crate) async fn remove(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    blocking(state, move |state| {
        mutate(state, |current, connections| {
            let server = find(current, &name)?;
            let config =
                config_api::rewrite(current, |text| config_edit::remove_mcp_server(text, &name))?;
            connections.forget_server(&server);
            Ok(config)
        })
    })
    .await
}

pub(crate) async fn reconnect(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(connections) = connections_of(&state) else {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    };
    let config = state.tasks().config_state().map(|c| c.saved).unwrap_or_default();
    if !connections.reconnect(&name, &config) {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    }
    Json(view_of(&state)).into_response()
}

pub(crate) async fn login(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(connections) = connections_of(&state) else {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    };
    if !connections.vault().supported() {
        return error(
            StatusCode::CONFLICT,
            "이 PC에는 로그인 정보를 보관할 곳(Windows 자격 증명 관리자)이 없어서 로그인할 수 없어요.",
        );
    }
    let server = state
        .tasks()
        .config_state()
        .and_then(|c| c.saved.mcp.servers.iter().find(|s| s.name == name).cloned());
    let Some(server) = server else {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    };
    if !server.is_remote() {
        return error(StatusCode::BAD_REQUEST, "원격 서버만 로그인할 수 있어요.");
    }
    if !server.oauth {
        // A server that asked for a sign-in is switched to sign-in mode first.
        let mut changed = server.clone();
        changed.oauth = true;
        let result = blocking_mutate(&state, move |current| {
            Ok(config_api::rewrite(current, |text| config_edit::upsert_mcp_server(text, &changed))?)
        })
        .await;
        if let Err(failure) = result {
            return failure.into_response();
        }
    }
    if let Err(why) = connections.hub().login(&name, state.browser.clone(), LOGIN_TIMEOUT) {
        tracing::warn!(error = %why, "cannot start the sign-in");
        return error(StatusCode::CONFLICT, "로그인을 시작하지 못했어요.");
    }
    Json(view_of(&state)).into_response()
}

async fn blocking_mutate(
    state: &AppState,
    change: impl FnOnce(&ConfigState) -> Result<Config, Failure> + Send + 'static,
) -> Result<(), Failure> {
    let state = state.clone();
    tokio::task::spawn_blocking(move || mutate(&state, |current, _| change(current)))
        .await
        .map_err(|_| {
            Failure::Status(StatusCode::INTERNAL_SERVER_ERROR, "연결을 바꾸지 못했어요.".to_owned())
        })?
}

pub(crate) async fn cancel_login(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> Response {
    let Some(connections) = connections_of(&state) else {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    };
    connections.hub().cancel_login(&name);
    Json(view_of(&state)).into_response()
}

pub(crate) async fn logout(State(state): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(connections) = connections_of(&state) else {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    };
    if !connections.hub().status().iter().any(|s| s.name == name) {
        return error(StatusCode::NOT_FOUND, NO_SERVER);
    }
    if let Err(why) = connections.hub().logout(&name) {
        tracing::warn!(error = %why, "cannot sign out");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "로그아웃하지 못했어요.");
    }
    Json(view_of(&state)).into_response()
}
