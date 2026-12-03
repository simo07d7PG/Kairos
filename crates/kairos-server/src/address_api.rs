//! How Kairos addresses the owner, on the server's side: the setting in the config file
//! (`[owner] address`), the history of changes (`kairos_core::address`), the line a change draws
//! in the thread, and `GET`/`PUT /api/address` for the settings page.

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use kairos_core::{
    address::{self, Change, ChangedBy, Problem},
    config_edit,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    AppState,
    config_api::{self, ChangeError},
    error,
    events::TaskEvent,
    jobs::TaskManager,
    thread::Speaker,
    wake::WakeKind,
};

/// Changes the settings page lists, newest first.
const HISTORY_SHOWN: usize = 20;

/// Why the form of address was not changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AddressError {
    Invalid(Problem),
    /// Run without a config file: there is nowhere to keep it.
    NoConfig,
    /// The config file could not be written; the message is Korean.
    Save(String),
}

impl AddressError {
    /// For the settings page.
    fn korean(&self) -> String {
        match self {
            Self::Invalid(Problem::Empty) => "부를 말을 적어 주세요.".to_owned(),
            Self::Invalid(Problem::TooLong) => {
                format!("{}자 안으로 적어 주세요.", address::MAX_CHARS)
            }
            Self::Invalid(Problem::Control) => "한 줄로 적어 주세요.".to_owned(),
            Self::NoConfig => "이렇게 실행할 때는 설정을 바꿀 수 없어요.".to_owned(),
            Self::Save(message) => message.clone(),
        }
    }

    /// For the model's tool result.
    pub(crate) fn english(&self) -> String {
        match self {
            Self::Invalid(problem) => format!("Not changed: {problem}."),
            Self::NoConfig => {
                "Not changed: this Kairos runs without a config file to keep it in.".to_owned()
            }
            Self::Save(_) => "Not changed: the config file could not be written.".to_owned(),
        }
    }
}

impl TaskManager {
    /// How Kairos addresses him now.
    pub fn address(&self) -> String {
        self.config_state()
            .map_or_else(|| address::DEFAULT.to_owned(), |state| state.running.owner.address)
    }

    /// Changes how Kairos addresses him: the config file and the settings in use, the history,
    /// and a line in the thread from `from` (`job`: the job that asked). A change the desk did
    /// not make itself is noted in its session. Returns the form it replaced.
    pub(crate) fn change_address(
        &self,
        text: &str,
        by: ChangedBy,
        from: Speaker,
        job: Option<&str>,
    ) -> Result<String, AddressError> {
        let after = address::normalize(text).map_err(AddressError::Invalid)?;
        let before = self.address();
        if before == after {
            return Ok(before);
        }
        let value = Value::String(after.clone());
        let saved = self.update_config(|state| {
            config_api::rewrite(state, |existing| {
                config_edit::apply(existing, &[("owner.address", Some(&value))])
            })
        });
        match saved {
            None => return Err(AddressError::NoConfig),
            Some(Err(ChangeError::Invalid { message, fields })) => {
                return Err(AddressError::Save(fields.into_values().next().unwrap_or(message)));
            }
            Some(Err(ChangeError::File(message))) => return Err(AddressError::Save(message)),
            Some(Ok(_)) => {}
        }
        let change = Change {
            at: self.toolbox().clock.now().to_rfc3339(),
            before: before.clone(),
            after: after.clone(),
            by,
            job: job.map(str::to_owned),
        };
        if let Err(error) = address::record(&self.dirs().root, &change) {
            tracing::warn!(%error, "cannot write the address history");
        }
        self.thread().append(
            from,
            job,
            TaskEvent::Addressed { before: before.clone(), after: after.clone() },
        );
        if from != Speaker::Desk {
            self.wakes().push(WakeKind::Noted {
                text: format!(
                    "[Kairos event] How the owner is addressed changed: from now on address him as \
                     {after:?} (it was {before:?})."
                ),
            });
        }
        self.state_changed();
        Ok(before)
    }
}

/// The form of address as the settings page shows it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AddressView {
    pub address: String,
    /// What it is when he never set one.
    pub default: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub max_chars: usize,
    /// The latest changes, newest first.
    pub history: Vec<AddressChangeView>,
}

/// One change, for the settings page.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct AddressChangeView {
    pub at: String,
    pub before: String,
    pub after: String,
    /// `owner` or `kairos`.
    pub by: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub job: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct AddressBody {
    pub address: String,
}

fn view(manager: &TaskManager) -> AddressView {
    let history = address::history(&manager.dirs().root)
        .into_iter()
        .rev()
        .take(HISTORY_SHOWN)
        .map(|change| AddressChangeView {
            at: change.at,
            before: change.before,
            after: change.after,
            by: match change.by {
                ChangedBy::Owner => "owner",
                ChangedBy::Kairos => "kairos",
            }
            .to_owned(),
            job: change.job,
        })
        .collect();
    AddressView {
        address: manager.address(),
        default: address::DEFAULT.to_owned(),
        max_chars: address::MAX_CHARS,
        history,
    }
}

pub(crate) async fn get(State(state): State<AppState>) -> Json<AddressView> {
    Json(view(state.tasks()))
}

/// His change, from the settings or an undo button.
pub(crate) async fn put(State(state): State<AppState>, Json(body): Json<AddressBody>) -> Response {
    let changed = tokio::task::spawn_blocking(move || {
        let manager = state.tasks();
        manager
            .change_address(&body.address, ChangedBy::Owner, Speaker::Owner, None)
            .map(|_| view(manager))
    })
    .await;
    match changed {
        Ok(Ok(view)) => Json(view).into_response(),
        Ok(Err(failure @ AddressError::Invalid(_))) => {
            let message = failure.korean();
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": message, "fields": { "address": message } })),
            )
                .into_response()
        }
        Ok(Err(failure @ AddressError::NoConfig)) => {
            error(StatusCode::SERVICE_UNAVAILABLE, &failure.korean())
        }
        Ok(Err(failure)) => error(StatusCode::INTERNAL_SERVER_ERROR, &failure.korean()),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "부르는 말을 바꾸지 못했어요."),
    }
}
