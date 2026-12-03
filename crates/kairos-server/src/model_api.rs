//! The conversation's model, picked from the composer: `GET`/`PUT /api/thread/model`.
//!
//! The pick is kept in `thread/model.json` and applies from the desk's next answer and the next
//! job on; a turn or job already running keeps the model it started with. `null` goes back to
//! the settings' model (모델과 예산), and saving another model there clears the pick. Each change
//! draws a line in the thread, so the conversation shows where the model changed.

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AppState,
    config_api::{self, ModelOption},
    error,
    events::TaskEvent,
    jobs::{DeskModelView, TaskManager},
    thread::Speaker,
};

/// The model menu: the model in use and what can be picked.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct ThreadModelView {
    pub current: DeskModelView,
    /// The models offered, described as the settings describe them, in the same order.
    pub options: Vec<ModelOption>,
    /// The desk is answering now: a change applies from its next answer.
    pub busy: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Deserialize)]
pub struct ThreadModelBody {
    /// A model id, or null for the settings' model.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub model: Option<String>,
}

/// Why the model was not changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ModelError {
    /// Not one of the models the app offers.
    NotOffered,
    /// The choice could not be written.
    Save,
}

impl ModelError {
    fn korean(&self) -> &'static str {
        match self {
            Self::NotOffered => "목록에 있는 모델을 골라 주세요.",
            Self::Save => "모델을 바꾸지 못했어요. 잠시 뒤에 다시 해 주세요.",
        }
    }
}

impl TaskManager {
    /// The model menu as it is now.
    pub(crate) fn thread_model_view(&self) -> ThreadModelView {
        ThreadModelView {
            current: self.desk_model_view(),
            options: config_api::model_options(&kairos_llm::models::current()),
            busy: self.desk().busy(),
        }
    }

    /// Makes `model` the conversation's model; `None`, or the settings' model itself, follows
    /// the settings again. A change is drawn in the thread.
    pub(crate) fn choose_thread_model(&self, model: Option<&str>) -> Result<(), ModelError> {
        let default = self.settings().model.clone();
        let chosen = match model.map(str::trim).filter(|model| !model.is_empty()) {
            None => None,
            Some(model) if model == default => None,
            Some(model) => {
                if !kairos_llm::models::current().offered().iter().any(|id| id == model) {
                    return Err(ModelError::NotOffered);
                }
                Some(model)
            }
        };
        let before = self.thread_model();
        let at = self.toolbox().clock.now().to_rfc3339();
        if let Err(error) = self.desk().choose_model(chosen, &at) {
            tracing::warn!(%error, "cannot keep the conversation's model");
            return Err(ModelError::Save);
        }
        let after = self.thread_model();
        if before != after {
            let name = kairos_llm::models::find(&after).name;
            self.thread().append(
                Speaker::Owner,
                None,
                TaskEvent::ModelChanged { before, after, name, chosen: chosen.is_some() },
            );
        }
        self.state_changed();
        Ok(())
    }
}

pub(crate) async fn get(State(state): State<AppState>) -> Json<ThreadModelView> {
    Json(state.tasks().thread_model_view())
}

/// His pick from the composer's menu.
pub(crate) async fn put(
    State(state): State<AppState>,
    Json(body): Json<ThreadModelBody>,
) -> Response {
    let manager = state.tasks();
    match manager.choose_thread_model(body.model.as_deref()) {
        Ok(()) => Json(manager.thread_model_view()).into_response(),
        Err(failure @ ModelError::NotOffered) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": failure.korean(), "fields": { "model": failure.korean() } })),
        )
            .into_response(),
        Err(failure) => error(StatusCode::INTERNAL_SERVER_ERROR, failure.korean()),
    }
}
