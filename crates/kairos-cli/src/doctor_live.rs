//! The live part of `kairos doctor`: with an API key, asks the real API whether each thing
//! Kairos relies on works, and prints a table of pass, fail and fallback-used. Without a key it
//! says so and does nothing else.

use std::fmt::Write as _;

use kairos_core::{
    Config,
    probes::{self, Counters, Outcome, Prober, Verdict},
    secrets,
    usage::Ledger,
};
use kairos_llm::{Client, ClientOptions, models};

#[derive(Debug, clap::Args)]
pub struct DoctorArgs {
    /// Skip the live probes; check only this computer.
    #[arg(long)]
    pub offline: bool,

    /// Probe every model the list offers, not only the configured one.
    #[arg(long)]
    pub all_models: bool,

    /// Most the probes may spend, in US dollars.
    #[arg(long, value_name = "USD", default_value_t = 1.0)]
    pub max_usd: f64,
}

/// What the probes found.
#[derive(Debug, Default)]
pub struct LiveReport {
    pub outcomes: Vec<Outcome>,
    pub counters: Counters,
    /// Why probing did not happen or stopped early.
    pub note: Option<String>,
}

impl LiveReport {
    /// A probe the API answered with a refusal that has no fallback.
    pub fn has_failures(&self) -> bool {
        self.outcomes.iter().any(|outcome| outcome.verdict == Verdict::Fail)
    }
}

/// Runs the probes with the key in the credential store or environment.
pub async fn run(config: &Config, args: &DoctorArgs) -> LiveReport {
    if args.offline {
        return LiveReport {
            note: Some("skipped (--offline)".to_owned()),
            ..LiveReport::default()
        };
    }
    let Some((key, _)) = secrets::api_key() else {
        let how = if secrets::store_supported() {
            "Set ANTHROPIC_API_KEY or run `kairos auth set`"
        } else {
            "Set ANTHROPIC_API_KEY"
        };
        return LiveReport {
            note: Some(format!(
                "skipped: no API key, so nothing was asked of the API. {how}, then run \
                 `kairos doctor` again."
            )),
            ..LiveReport::default()
        };
    };
    let client = match Client::new(
        key,
        ClientOptions { base_url: config.llm.base_url.clone(), ..ClientOptions::default() },
    ) {
        Ok(client) => client,
        Err(error) => {
            return LiveReport { note: Some(format!("skipped: {error}")), ..LiveReport::default() };
        }
    };
    let ledger = Ledger::new(config.data_dirs().usage);
    let file = probes::path(&config.data_dirs().root);
    probe_models(&client, ledger, &file, &config.llm.model, args).await
}

/// The probing itself, with the client and the places to write chosen by the caller.
pub async fn probe_models(
    client: &Client,
    ledger: Ledger,
    file: &std::path::Path,
    configured: &str,
    args: &DoctorArgs,
) -> LiveReport {
    // What the table and the API say, not what an earlier probe switched off: a feature that
    // failed once is tried again.
    let catalog = models::current().unprobed();
    let offered = catalog.offered();
    let ids: Vec<String> =
        if args.all_models { offered.clone() } else { vec![configured.to_owned()] };
    let delta_on = probes::cheapest_with_compaction(&catalog, &offered);
    let mut prober = Prober::new(client, ledger, args.max_usd);
    let mut outcomes = Vec::new();
    for id in &ids {
        let model = catalog.find(id);
        let delta = delta_on.as_deref() == Some(id.as_str());
        outcomes.extend(prober.run_model(&model, delta).await);
    }
    // The compaction summary is read by Kairos's stream parser, not by one model, so one cheap
    // model is enough.
    if let Some(id) = delta_on.filter(|id| !ids.contains(id)) {
        let outcome = prober.run(&catalog.find(&id), probes::Probe::CompactionDelta).await;
        outcomes.push(outcome);
    }
    let mut stored = probes::load(file);
    stored.merge(&outcomes);
    let note = match probes::save(file, &stored) {
        Ok(()) => None,
        Err(error) => Some(format!("cannot save {}: {error}", file.display())),
    };
    let mut report = LiveReport { outcomes, counters: prober.counters.clone(), note };
    if prober.exhausted() {
        report.note = Some(format!(
            "stopped: the probes reached their budget of ${:.2}; raise it with --max-usd",
            args.max_usd
        ));
    }
    report
}

/// The table, one line per probe.
pub fn render(report: &LiveReport) -> String {
    let mut out =
        String::from("\nLive probes (what the real API does, not what the table expects)\n");
    if report.outcomes.is_empty() {
        let _ = writeln!(out, "  {}", report.note.as_deref().unwrap_or("nothing was probed"));
        return out;
    }
    let _ = writeln!(out, "  {:<18} {:<24} {:<14} detail", "model", "probe", "result");
    for outcome in &report.outcomes {
        let result = outcome.verdict.label();
        let _ = writeln!(
            out,
            "  {:<18} {:<24} {:<14} {}",
            outcome.model,
            outcome.probe.id(),
            result,
            if outcome.verdict == Verdict::Fallback {
                format!("{}; fallback: {}", outcome.detail, outcome.probe.fallback())
            } else {
                outcome.detail.clone()
            }
        );
    }
    let count = |verdict| report.outcomes.iter().filter(|o| o.verdict == verdict).count();
    let _ = writeln!(
        out,
        "\n  {} passed, {} failed, {} fallback-used, {} errors, {} skipped; {} requests ({} HTTP 400), about ${:.4}",
        count(Verdict::Pass),
        count(Verdict::Fail),
        count(Verdict::Fallback),
        count(Verdict::Error),
        count(Verdict::Skipped),
        report.counters.requests,
        report.counters.http_400,
        report.counters.cost_usd
    );
    if let Some(note) = &report.note {
        let _ = writeln!(out, "  {note}");
    }
    out
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use kairos_llm::testing::{MockReply, MockServer, message_stream};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn the_table_lists_pass_and_fallback_and_the_result_is_kept() {
        let temp = tempfile::tempdir().expect("temp");
        let server = MockServer::start_with(|_, _| {
            MockReply::Stream(message_stream(
                vec![json!({"type": "text", "text": "ok"})],
                "end_turn",
            ))
        })
        .await;
        let client = Client::new(
            "k",
            ClientOptions {
                base_url: server.base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            },
        )
        .expect("client");
        let file = temp.path().join(probes::FILE);
        let args = DoctorArgs { offline: false, all_models: false, max_usd: 5.0 };
        let report = probe_models(
            &client,
            Ledger::new(temp.path().join("usage")),
            &file,
            "claude-opus-5-5",
            &args,
        )
        .await;
        let text = render(&report);
        assert!(text.contains("claude-opus-5-5") && text.contains("request"), "{text}");
        assert!(text.contains("pass"), "{text}");
        // The system-message probe gets "ok" instead of the code word: a fallback, and it is kept.
        assert!(
            text.contains("fallback-used")
                && text.contains("clock note goes into the user message"),
            "{text}"
        );
        assert!(file.exists());
        assert!(
            !models::Catalog::builtin()
                .with_findings(&probes::load(&file).to_findings())
                .find("claude-opus-5-5")
                .system_messages
        );
        assert!(report.counters.requests >= 5, "{text}");
        assert!(!report.has_failures() || text.contains("FAIL"));
    }

    #[test]
    fn without_probing_the_table_says_why() {
        let report =
            LiveReport { note: Some("skipped: no API key".into()), ..LiveReport::default() };
        let text = render(&report);
        assert!(text.contains("skipped: no API key"), "{text}");
        assert!(!report.has_failures());
    }
}
