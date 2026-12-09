//! Cost estimates from token usage.
//!
//! Prices are US dollars per million tokens, taken from the published
//! price list. They are estimates for budgeting, not billing records.

use serde::{Deserialize, Serialize};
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

/// The step and the higher price of a model that bills a long prompt at a higher rate: a request
/// whose input, cache reads and writes included, is longer than the step pays the higher price
/// for all of its tokens. The step is the model row's `price_step`.
fn long_price_for(model: &str) -> Option<(u64, Price)> {
    match model {
        "claude-haiku-5-5" => Some((100_000, price(0.50, 2.50, 0.625, 0.05))),
        _ => None,
    }
}

/// An estimated cost split by what it paid for, in US dollars.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostParts {
    #[serde(skip_serializing_if = "is_zero")]
    pub input: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub output: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub cache_write: f64,
    #[serde(skip_serializing_if = "is_zero")]
    pub cache_read: f64,
    /// Server tools billed per use (web search).
    #[serde(skip_serializing_if = "is_zero")]
    pub search: f64,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

impl CostParts {
    pub fn total(&self) -> f64 {
        self.input + self.output + self.cache_write + self.cache_read + self.search
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }

    pub fn add(&mut self, other: &Self) {
        self.input += other.input;
        self.output += other.output;
        self.cache_write += other.cache_write;
        self.cache_read += other.cache_read;
        self.search += other.search;
    }
}

fn cost_of(model: &str, usage: &Usage) -> CostParts {
    let input =
        usage.input_tokens + usage.cache_creation_input_tokens + usage.cache_read_input_tokens;
    let price = match long_price_for(model) {
        Some((step, long)) if input > step => long,
        _ => price_for(model).unwrap_or(FALLBACK),
    };
    let per_token = |tokens: u64, per_million: f64| tokens as f64 * per_million / 1_000_000.0;
    CostParts {
        input: per_token(usage.input_tokens, price.input),
        output: per_token(usage.output_tokens, price.output),
        cache_write: per_token(usage.cache_creation_input_tokens, price.cache_write),
        cache_read: per_token(usage.cache_read_input_tokens, price.cache_read),
        search: 0.0,
    }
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
    estimate_parts(model, usage).total()
}

/// [`estimate_cost`], split into input, output, cache and search.
pub fn estimate_parts(model: &str, usage: &Map<String, Value>) -> CostParts {
    let mut parts = token_cost(model, usage);
    parts.search = server_tool_cost(usage);
    parts
}

fn token_cost(model: &str, usage: &Map<String, Value>) -> CostParts {
    if let Some(iterations) =
        usage.get("iterations").and_then(Value::as_array).filter(|i| !i.is_empty())
    {
        let mut parts = CostParts::default();
        for entry in iterations {
            let entry_model = entry.get("model").and_then(Value::as_str).unwrap_or(model);
            parts.add(&cost_of(entry_model, &Usage::from_json(entry)));
        }
        return parts;
    }
    cost_of(model, &Usage::from_json(&Value::Object(usage.clone())))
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
        let parts = estimate_parts("claude-opus-5-5", &usage);
        assert!((parts.input - 4.0).abs() < 1e-9);
        assert!((parts.output - 2.0).abs() < 1e-9);
        assert!((parts.cache_write - 1.0).abs() < 1e-9);
        assert!((parts.cache_read - 0.2).abs() < 1e-9);
        assert_eq!(parts.search, 0.0);
    }

    #[test]
    fn a_haiku_prompt_past_the_step_pays_the_long_price_for_all_its_tokens() {
        let at = |input: u64, cache_read: u64| {
            let usage = map(json!({"input_tokens": input, "cache_read_input_tokens": cache_read,
                                   "output_tokens": 1_000_000}));
            estimate_cost("claude-haiku-5-5", &usage)
        };
        // 100k of input: the standard price. 0.01 + 0.50
        assert!((at(10_000, 90_000) - (0.001 + 0.0009 + 0.50)).abs() < 1e-9);
        // One token more, cache reads included: every token at the long price.
        let long = at(10_001, 90_000);
        assert!((long - (10_001.0 * 0.50 + 90_000.0 * 0.05) / 1e6 - 2.50).abs() < 1e-9, "{long}");
        // The step is the model row's.
        let catalog = crate::models::Catalog::builtin();
        for model in catalog.offered() {
            let step = long_price_for(&model).map(|(step, _)| step);
            assert_eq!(step, catalog.find(&model).price_step.map(u64::from), "{model}");
        }
    }

    #[test]
    fn parts_load_with_missing_fields() {
        let parts: CostParts = serde_json::from_str("{\"input\":0.5}").expect("parts");
        assert_eq!(parts.input, 0.5);
        assert_eq!(parts.total(), 0.5);
        assert!(CostParts::default().is_zero() && !parts.is_zero());
    }

    #[test]
    fn every_listed_model_has_a_price() {
        let catalog = crate::models::Catalog::builtin();
        for model in catalog.offered() {
            assert!(price_for(&model).is_some(), "{model}");
        }
    }

    #[test]
    fn web_searches_are_charged_per_request() {
        let usage = map(json!({"server_tool_use": {"web_search_requests": 3}}));
        assert!((estimate_cost("claude-opus-5-5", &usage) - 0.03).abs() < 1e-9);
        assert!((estimate_parts("claude-opus-5-5", &usage).search - 0.03).abs() < 1e-9);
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
