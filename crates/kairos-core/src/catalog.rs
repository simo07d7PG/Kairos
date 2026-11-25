//! Keeps the model catalog current: the built-in table at once, and what the Models API
//! says (features, effort levels, new models) once it has been asked.
//!
//! The answer is cached on disk for a day, so starting the app does not ask every time, and
//! the table stands in whenever the API cannot be reached or there is no API key.

use std::time::{Duration, SystemTime};

use kairos_llm::{
    Client, ClientOptions,
    models::{self, Catalog, Origin},
};

use crate::{Config, probes, secrets};

/// How long a cached answer of the Models API is used as it is.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// How long to wait for the Models API before going on with the table.
const TIMEOUT: Duration = Duration::from_secs(8);
const CACHE_FILE: &str = "models-cache.json";

/// What a refresh found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refreshed {
    pub origin: Origin,
    /// Models the settings screens offer now.
    pub offered: usize,
}

/// Looks the catalog up (cache first, then the Models API) and makes it the one in use.
/// `Err` says why the table stays: no API key, or no answer in time.
pub async fn refresh(config: &Config) -> Result<Refreshed, String> {
    let probes_file = probes::path(&config.data_dirs().root);
    let Some((key, _)) = secrets::api_key() else {
        // The table still takes what earlier probes found out.
        models::install(probes::apply(&Catalog::builtin(), &probes_file));
        return Err("no API key; using the built-in model table".to_owned());
    };
    let client = Client::new(
        key,
        ClientOptions { base_url: config.llm.base_url.clone(), ..ClientOptions::default() },
    )
    .map_err(|error| error.to_string())?;
    refresh_with(&client, config.data_dirs().root.join(CACHE_FILE).as_path(), SystemTime::now())
        .await
}

/// [`refresh`] with a client and cache file chosen by the caller.
pub async fn refresh_with(
    client: &Client,
    cache: &std::path::Path,
    now: SystemTime,
) -> Result<Refreshed, String> {
    let (catalog, origin): (Catalog, Origin) =
        tokio::time::timeout(TIMEOUT, models::refresh_cached(client, cache, MAX_AGE, now))
            .await
            .map_err(|_| "the Models API did not answer in time; using the built-in table")?;
    let catalog = probes::apply(&catalog, &cache.with_file_name(probes::FILE));
    let offered = catalog.offered().len();
    models::install(catalog);
    Ok(Refreshed { origin, offered })
}

/// Does [`refresh`] in the background and logs the outcome. Needs a running async runtime.
pub fn spawn_refresh(config: &Config) {
    let config = config.clone();
    tokio::spawn(async move {
        match refresh(&config).await {
            Ok(done) => {
                tracing::info!(source = %done.origin.describe(), models = done.offered, "model catalog");
            }
            Err(reason) => tracing::info!(%reason, "model catalog: using the built-in table"),
        }
    });
}

#[cfg(test)]
mod tests {
    use kairos_llm::testing::MockServer;
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_refresh_installs_what_the_api_reports_and_survives_without_it() {
        let server = MockServer::start(Vec::new()).await;
        server.set_models(json!({"data": [
            {"id": "claude-opus-5-5", "display_name": "Opus", "max_tokens": 128000,
             "capabilities": {"effort": {"supported": true, "low": {"supported": true},
                "medium": {"supported": true}, "high": {"supported": false}}}},
        ], "has_more": false}));
        let client = Client::new(
            "test-key",
            ClientOptions {
                base_url: server.base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            },
        )
        .expect("client");
        let temp = tempfile::tempdir().expect("temp dir");
        let cache = temp.path().join(CACHE_FILE);

        let done = refresh_with(&client, &cache, SystemTime::now()).await.expect("refreshed");
        assert_eq!((done.origin.clone(), done.offered), (Origin::Live, 1));
        assert!(cache.exists());
        let model = models::find("claude-opus-5-5");
        assert_eq!(model.effort_for("max"), Some("medium"));

        // The table is back for everything else that runs in this process.
        models::install(Catalog::builtin());
        assert_eq!(models::find("claude-opus-5-5").effort_for("max"), Some("max"));
    }
}
