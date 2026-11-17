use std::time::Duration;

/// Failure talking to the Claude API.
#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    /// The API answered with an error status.
    #[error("Claude API error {status} ({kind}): {message}")]
    Api {
        status: u16,
        kind: String,
        message: String,
        request_id: Option<String>,
        retry_after: Option<Duration>,
    },

    /// The stream carried an error event, e.g. `overloaded_error`.
    #[error("Claude API stream error ({kind}): {message}")]
    Stream { kind: String, message: String },

    /// The connection failed or the response body broke off.
    #[error("cannot reach the Claude API: {0}")]
    Transport(#[source] reqwest::Error),

    /// The stream ended or contained data this client could not make sense of.
    #[error("malformed response from the Claude API: {0}")]
    Protocol(String),
}

impl LlmError {
    /// Whether sending the same request again may succeed.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Api { status, .. } => matches!(status, 408 | 409 | 429 | 500..=599),
            Self::Stream { kind, .. } => {
                matches!(kind.as_str(), "overloaded_error" | "api_error" | "rate_limit_error")
            }
            Self::Transport(_) => true,
            Self::Protocol(_) => false,
        }
    }

    /// Delay the server asked for before retrying, if any.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Api { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}
