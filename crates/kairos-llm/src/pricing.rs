//! Cost estimates from token usage.
//!
//! Prices are US dollars per million tokens, taken from the published
//! price list. They are estimates for budgeting, not billing records.

use serde_json::{Map, Value};

use crate::types::Usage;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Five-minute cache write.
    pub cache_write: f64,
    pub cache_read: f64,
}

const fn price(input: f64, output: f64, cache_write: f64, cache_read: f64) -> Price {
    Price { input, output, cache_write, cache_read }
}

/// Used for models missing from the table, so budgets err on the safe side.
const FALLBACK: Price = price(10.0, 50.0, 12.5, 1.0);

/// Model IDs with a known price, newest first. The UI offers these.
pub const KNOWN_MODELS: &[&str] = &[
    "claude-fable-5-2",
    "claude-mythos-5-2",
    "claude-opus-5-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-fable-5-1",
    "claude-mythos-5-1",
    "claude-opus-5",
    "claude-sonnet-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-4-6",
    "claude-haiku-4-5",
];

/// Price for a model ID, if known.
pub fn price_for(model: &str) -> Option<Price> {
    Some(match model {
        "claude-fable-5-2" | "claude-mythos-5-2" => price(8.0, 40.0, 10.0, 0.20),
        "claude-fable-5-1" | "claude-mythos-5-1" | "claude-fable-5" | "claude-mythos-5" => {
            price(10.0, 50.0, 12.5, 1.0)
        }
        "claude-opus-5-5" => price(4.0, 20.0, 5.0, 0.20),
        "claude-opus-5" | "claude-opus-4-8" | "claude-opus-4-7" | "claude-opus-4-6" => {
            price(5.0, 25.0, 6.25, 0.50)
        }
        "claude-sonnet-5-5" => price(2.0, 10.0, 2.5, 0.10),
        "claude-sonnet-5" => price(2.0, 10.0, 2.5, 0.20),
        "claude-sonnet-4-6" => price(3.0, 15.0, 3.75, 0.30),
        "claude-haiku-5-5" => price(0.10, 0.50, 0.125, 0.01),
        "claude-haiku-4-5" => price(1.0, 5.0, 1.25, 0.10),
        _ => return None,
    })
}

fn cost_of(price: Price, usage: &Usage) -> f64 {
    let per_token = |tokens: u64, per_million: f64| tokens as f64 * per_million / 1_000_000.0;
    per_token(usage.input_tokens, price.input)
        + per_token(usage.output_tokens, price.output)
        + per_token(usage.cache_creation_input_tokens, price.cache_write)
        + per_token(usage.cache_read_input_tokens, price.cache_read)
}

/// Web search is billed per search on top of tokens.
const WEB_SEARCH_USD: f64 = 0.01;

fn server_tool_cost(usage: &Map<String, Value>) -> f64 {
    let searches = usage
        .get("server_tool_use")
        .and_then(|tools| tools.get("web_search_requests"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    searches as f64 * WEB_SEARCH_USD
}

/// Estimated cost of one response.
///
/// When the response carries `usage.iterations` (one entry per model that
/// ran, e.g. after a server-side fallback), every attempt is counted.
pub fn estimate_cost(model: &str, usage: &Map<String, Value>) -> f64 {
    server_tool_cost(usage) + token_cost(model, usage)
}

fn token_cost(model: &str, usage: &Map<String, Value>) -> f64 {
    let price_or_fallback = |model: &str| price_for(model).unwrap_or(FALLBACK);

    if let Some(iterations) =
        usage.get("iterations").and_then(Value::as_array).filter(|i| !i.is_empty())
    {
        return iterations
            .iter()
            .map(|entry| {
                let entry_model = entry.get("model").and_then(Value::as_str).unwrap_or(model);
                cost_of(price_or_fallback(entry_model), &Usage::from_json(entry))
            })
            .sum();
    }
    cost_of(price_or_fallback(model), &Usage::from_json(&Value::Object(usage.clone())))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("object")
    }

    #[test]
    fn opus_cost_counts_every_token_kind() {
        let usage = map(json!({
            "input_tokens": 1_000_000,
            "output_tokens": 100_000,
            "cache_creation_input_tokens": 200_000,
            "cache_read_input_tokens": 1_000_000,
        }));
        let cost = estimate_cost("claude-opus-5-5", &usage);
        // 4.00 + 2.00 + 1.00 + 0.20
        assert!((cost - 7.2).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn every_listed_model_has_a_price() {
        for model in KNOWN_MODELS {
            assert!(price_for(model).is_some(), "{model}");
        }
    }

    #[test]
    fn web_searches_are_charged_per_request() {
        let usage = map(json!({"server_tool_use": {"web_search_requests": 3}}));
        assert!((estimate_cost("claude-opus-5-5", &usage) - 0.03).abs() < 1e-9);
    }

    #[test]
    fn unknown_models_use_the_conservative_price() {
        let usage = map(json!({"input_tokens": 1_000_000}));
        assert_eq!(estimate_cost("claude-future-9", &usage), 10.0);
        assert!(price_for("claude-future-9").is_none());
    }

    #[test]
    fn iterations_are_summed_per_model() {
        let usage = map(json!({
            "input_tokens": 10,
            "iterations": [
                {"type": "message", "model": "claude-opus-5-5", "input_tokens": 1_000_000},
                {"type": "fallback_message", "model": "claude-opus-4-8", "output_tokens": 1_000_000},
            ],
        }));
        let cost = estimate_cost("claude-opus-5-5", &usage);
        assert!((cost - 29.0).abs() < 1e-9, "{cost}");
    }
}
