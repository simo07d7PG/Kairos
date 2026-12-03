//! 권한 on the server's side: every kind of act and where it stands (`kairos_core::permissions`),
//! the connected tools a grant can be given for, and moving a kind or granting a tool.
//!
//! `GET /api/permissions`, `POST /api/permissions/move` and `POST /api/permissions/grants`.
//! A move writes the config file (the policy or a service's approval) or revokes a grant; each
//! is kept in a history. Grants given here last as long as those given on a card.

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_core::{
    Config,
    config::McpApproval,
    config_edit, grants,
    permissions::{self, Block, Change, Flag, HistoryLine, MoveError, Place},
    rules::RuleSpec,
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    config_api::{self, ChangeError},
    error,
    hands_api::{GrantChange, GrantView},
    jobs::TaskManager,
};

/// Moves the page lists, newest first.
const HISTORY_SHOWN: usize = 40;

/// Where a kind of act can move, and why not when it cannot.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct MoveView {
    /// `allow`, `ask` or `granted`.
    pub to: String,
    /// Why it cannot go there: `irreversible`, `reversible`, `narrow`, `pick_tool` (a grant
    /// needs a tool picked first), `on_card` or `job_only`. Null when it can.
    pub blocked: Option<String>,
}

/// One kind of act, for 권한.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct FlagView {
    /// `send`, `service:mail` or `grant:G-3`.
    pub id: String,
    /// `category`, `service` or `grant`.
    pub kind: String,
    /// `allow` (묻지 않기), `ask` (묻기) or `granted` (허락한 것).
    pub place: String,
    /// How it asks, for a kind that can ask in more than one way.
    pub mode: Option<String>,
    /// The ways it can ask, the default first; empty when there is one.
    pub modes: Vec<String>,
    /// It cannot be undone, so it always asks.
    pub irreversible: bool,
    /// The other two places.
    pub moves: Vec<MoveView>,
    /// The connected service of a `service` kind.
    pub service: Option<String>,
    /// The grant of a `grant` kind.
    pub grant: Option<GrantView>,
}

impl From<Flag> for FlagView {
    fn from(flag: Flag) -> Self {
        let moves = Place::ALL
            .into_iter()
            .filter(|to| *to != flag.place)
            .map(|to| MoveView {
                to: to.as_str().to_owned(),
                blocked: flag.blocked(to).map(|block| block.as_str().to_owned()),
            })
            .collect();
        Self {
            kind: flag.kind.as_str().to_owned(),
            place: flag.place.as_str().to_owned(),
            mode: flag.mode.map(str::to_owned),
            modes: flag.modes.iter().map(|mode| (*mode).to_owned()).collect(),
            irreversible: flag.irreversible,
            moves,
            service: flag.service,
            grant: flag.grant.map(GrantView::from),
            id: flag.id,
        }
    }
}

/// A connected tool that may change things, which a grant can cover.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ToolChoice {
    pub server: String,
    /// Its name on the server.
    pub tool: String,
    pub description: String,
    /// A grant in force covers it for any recipient.
    pub granted: bool,
    /// Its service never asks already.
    pub allowed: bool,
}

/// One move of a kind of act.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct FlagChange {
    pub at: String,
    pub flag: String,
    pub from: String,
    pub to: String,
    pub mode: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct PermissionsView {
    pub flags: Vec<FlagView>,
    /// Connected tools a grant can be given for, by service.
    pub tools: Vec<ToolChoice>,
    /// How long a grant given here lasts.
    #[cfg_attr(test, ts(type = "number"))]
    pub grant_days: i64,
    /// Moves of the kinds, newest first.
    pub history: Vec<FlagChange>,
    /// Changes of the grants, newest first.
    pub grant_history: Vec<GrantChange>,
    /// The settings can be changed (there is a config file to keep them in).
    pub editable: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct FlagMoveBody {
    pub flag: String,
    /// `allow`, `ask` or `granted`.
    pub to: String,
    /// How it asks after the move, for a kind with more than one way.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub mode: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct ToolGrantBody {
    pub server: String,
    pub tool: String,
}

fn config_of(manager: &TaskManager) -> Config {
    manager.config_state().map(|state| state.saved).unwrap_or_default()
}

fn view(manager: &TaskManager) -> PermissionsView {
    let config = config_of(manager);
    let store = manager.grants();
    let grants = store.list();
    let approval_of = |server: &str| {
        config
            .mcp
            .servers
            .iter()
            .find(|s| s.name == server)
            .map_or(config.mcp.windows_registry_approval, |s| s.approval)
    };
    let tools = manager
        .toolbox()
        .mcp
        .as_ref()
        .map(|connections| connections.hub().tools())
        .unwrap_or_default()
        .into_iter()
        .filter(|tool| !tool.read_only)
        .map(|tool| ToolChoice {
            granted: grants.iter().any(|grant| {
                grant.spec
                    == RuleSpec::Mcp {
                        server: tool.server.clone(),
                        tool: tool.name.clone(),
                        recipients: Vec::new(),
                    }
            }),
            allowed: approval_of(&tool.server) == McpApproval::Auto,
            server: tool.server,
            tool: tool.name,
            description: tool.description,
        })
        .collect();
    let history = permissions::history(manager.data_dir())
        .into_iter()
        .rev()
        .take(HISTORY_SHOWN)
        .map(|line| FlagChange {
            at: line.at,
            flag: line.flag,
            from: line.from.as_str().to_owned(),
            to: line.to.as_str().to_owned(),
            mode: line.mode,
        })
        .collect();
    let grant_history =
        store.history().into_iter().rev().take(HISTORY_SHOWN).map(GrantChange::from).collect();
    PermissionsView {
        flags: permissions::flags(&config, &grants).into_iter().map(FlagView::from).collect(),
        tools,
        grant_days: grants::DAYS,
        history,
        grant_history,
        editable: manager.config_state().is_some(),
    }
}

pub(crate) async fn get(State(state): State<AppState>) -> Json<PermissionsView> {
    Json(view(state.tasks()))
}

fn blocked_message(block: Block) -> &'static str {
    match block {
        Block::Irreversible => {
            "되돌릴 수 없는 일이라 늘 여쭤봐요. 묻지 않기나 허락한 것으로 옮길 수 없어요."
        }
        Block::Reversible => "되돌릴 수 있는 파일 일은 묻지 않고 해요. 옮길 수 없어요.",
        Block::Narrow => {
            "허락은 한 가지 일만 덮어요. 늘 묻지 않게 하려면 그 일 전체를 묻지 않기로 옮겨 주세요."
        }
        Block::PickTool => "허락은 도구 하나씩 해요. 허락할 도구를 골라 주세요.",
        Block::OnCard => "명령은 그 명령을 여쭙는 카드에서 허락해 주실 수 있어요.",
        Block::JobOnly => "이 일은 카드에서 그 일을 하는 동안만 허락하실 수 있어요.",
    }
}

const NO_CONFIG: &str = "이렇게 실행할 때는 설정을 바꿀 수 없어요.";

/// Writes `change`; the message on failure is Korean.
fn apply(manager: &TaskManager, change: &Change) -> Result<(), (StatusCode, String)> {
    let saved = match change {
        Change::Nothing => return Ok(()),
        Change::Revoke(id) => {
            return match manager.grants().revoke(id) {
                Ok(true) => Ok(()),
                Ok(false) => Err((StatusCode::NOT_FOUND, "그런 허락이 없어요.".to_owned())),
                Err(failure) => {
                    tracing::warn!(error = %failure, "cannot revoke a grant");
                    Err((StatusCode::INTERNAL_SERVER_ERROR, "허락을 거두지 못했어요.".to_owned()))
                }
            };
        }
        Change::Settings(edits) => manager.update_config(|state| {
            config_api::rewrite(state, |existing| {
                let borrowed: Vec<config_edit::Edit<'_>> =
                    edits.iter().map(|(key, value)| (*key, Some(value))).collect();
                config_edit::apply(existing, &borrowed)
            })
        }),
        Change::Service { server, approval } => manager.update_config(|state| {
            let Some(mut entry) =
                state.saved.mcp.servers.iter().find(|s| s.name == *server).cloned()
            else {
                return Err(ChangeError::File("그런 연결이 없어요.".to_owned()));
            };
            entry.approval = *approval;
            config_api::rewrite(state, |text| config_edit::upsert_mcp_server(text, &entry))
        }),
    };
    match saved {
        None => Err((StatusCode::SERVICE_UNAVAILABLE, NO_CONFIG.to_owned())),
        Some(Err(ChangeError::Invalid { message, fields })) => {
            Err((StatusCode::BAD_REQUEST, fields.into_values().next().unwrap_or(message)))
        }
        Some(Err(ChangeError::File(message))) => Err((StatusCode::INTERNAL_SERVER_ERROR, message)),
        Some(Ok(_)) => Ok(()),
    }
}

fn move_flag(manager: &TaskManager, body: &FlagMoveBody) -> Result<(), (StatusCode, String)> {
    let bad = |message: &str| (StatusCode::BAD_REQUEST, message.to_owned());
    let to = Place::parse(&body.to).ok_or_else(|| bad("옮길 곳을 목록에서 골라 주세요."))?;
    let config = config_of(manager);
    let grants = manager.grants().list();
    let from = permissions::flags(&config, &grants)
        .into_iter()
        .find(|flag| flag.id == body.flag)
        .map(|flag| flag.place);
    let change = permissions::plan(&config, &grants, &body.flag, to, body.mode.as_deref())
        .map_err(|failure| match failure {
            MoveError::Unknown => (StatusCode::NOT_FOUND, "그런 권한이 없어요.".to_owned()),
            MoveError::Blocked(block) => (StatusCode::CONFLICT, blocked_message(block).to_owned()),
            MoveError::Mode => bad("묻는 방법을 목록에서 골라 주세요."),
        })?;
    apply(manager, &change)?;
    // A revoked grant is in the grants' own history.
    if let (Change::Settings(_) | Change::Service { .. }, Some(from)) = (&change, from) {
        let line = HistoryLine {
            at: manager.toolbox().clock.now().to_rfc3339(),
            flag: body.flag.clone(),
            from,
            to,
            mode: if to == Place::Ask {
                permissions::flags(&config_of(manager), &grants)
                    .into_iter()
                    .find(|flag| flag.id == body.flag)
                    .and_then(|flag| flag.mode.map(str::to_owned))
            } else {
                None
            },
        };
        if let Err(error) = permissions::record(manager.data_dir(), &line) {
            tracing::warn!(%error, "cannot write the permissions history");
        }
    }
    Ok(())
}

/// His move in 권한.
pub(crate) async fn move_to(
    State(state): State<AppState>,
    Json(body): Json<FlagMoveBody>,
) -> Response {
    let moved = tokio::task::spawn_blocking(move || {
        let manager = state.tasks();
        move_flag(manager, &body).map(|()| view(manager))
    })
    .await;
    match moved {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err((status, message))) => error(status, &message),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "권한을 옮기지 못했어요."),
    }
}

fn grant_tool(manager: &TaskManager, body: &ToolGrantBody) -> Result<(), (StatusCode, String)> {
    let offered = manager
        .toolbox()
        .mcp
        .as_ref()
        .map(|connections| connections.hub().tools())
        .unwrap_or_default()
        .into_iter()
        .find(|tool| tool.server == body.server && tool.name == body.tool);
    let Some(tool) = offered else {
        return Err((
            StatusCode::NOT_FOUND,
            "연결된 서비스에 그런 도구가 없어요. 연결이 끊겼는지 확인해 주세요.".to_owned(),
        ));
    };
    if tool.read_only {
        return Err((
            StatusCode::CONFLICT,
            "읽기만 하는 도구는 원래 묻지 않아요. 허락해 두실 필요가 없어요.".to_owned(),
        ));
    }
    let spec = RuleSpec::Mcp { server: tool.server, tool: tool.name, recipients: Vec::new() };
    manager.grants().add_noted(spec, None, grants::DAYS, Some("settings")).map(|_| ()).map_err(
        |failure| {
            tracing::warn!(error = %failure, "cannot store a grant");
            (StatusCode::INTERNAL_SERVER_ERROR, "허락을 저장하지 못했어요.".to_owned())
        },
    )
}

/// His grant for one connected tool, picked in 권한.
pub(crate) async fn grant(
    State(state): State<AppState>,
    Json(body): Json<ToolGrantBody>,
) -> Response {
    let granted = tokio::task::spawn_blocking(move || {
        let manager = state.tasks();
        grant_tool(manager, &body).map(|()| view(manager))
    })
    .await;
    match granted {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err((status, message))) => error(status, &message),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "허락을 저장하지 못했어요."),
    }
}
