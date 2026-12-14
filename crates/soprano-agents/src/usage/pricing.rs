//! Model API pricing catalog (USD per million tokens) for estimating API-equivalent cost and
//! prompt cache savings across agents whose transcripts record tokens without precomputed USD
//! totals (Antigravity, Claude Code, Codex, OpenCode, and unpriced Hermes rows).

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

use super::statistics::UsageTotals;

/// Per-million-token USD rates for one context tier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TokenRates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    /// Standard / 5-minute prompt cache write rate.
    pub cache_write_5m: f64,
    /// Extended / 1-hour prompt cache write rate (e.g. Anthropic `ephemeral_1h_input_tokens`).
    pub cache_write_1h: f64,
}

impl TokenRates {
    pub const fn new(
        input: f64,
        output: f64,
        cache_read: f64,
        cache_write_5m: f64,
        cache_write_1h: f64,
    ) -> Self {
        Self { input, output, cache_read, cache_write_5m, cache_write_1h }
    }

    /// Anthropic model with standard 1.25× (5m) and 2× (1h) cache write multipliers.
    const fn anthropic(input: f64, output: f64, cache_read: f64) -> Self {
        Self::new(input, output, cache_read, input * 1.25, input * 2.0)
    }

    /// Model with optional single cache write rate (no separate 1h multiplier).
    const fn standard(input: f64, output: f64, cache_read: f64, cache_write: f64) -> Self {
        Self::new(input, output, cache_read, cache_write, cache_write)
    }
}

/// Pricing for a model, including an optional long-context tier triggered when a request's
/// prompt tokens (`input + cache_read + cache_write`) exceed `threshold`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPricing {
    pub base: TokenRates,
    pub long_context: Option<(u64, TokenRates)>,
}

impl ModelPricing {
    const fn flat(base: TokenRates) -> Self {
        Self { base, long_context: None }
    }

    const fn tiered(base: TokenRates, threshold: u64, over: TokenRates) -> Self {
        Self { base, long_context: Some((threshold, over)) }
    }

    /// Picks the tier for a request with `prompt_tokens`.
    pub fn rates_for_prompt(self, prompt_tokens: u64) -> TokenRates {
        match self.long_context {
            Some((threshold, over)) if prompt_tokens > threshold => over,
            _ => self.base,
        }
    }

    /// Computes a single request's costs and cache-savings baselines.
    pub fn apply(
        self,
        totals: &mut UsageTotals,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_5m_tokens: u64,
        cache_write_1h_tokens: u64,
    ) {
        let prompt_tokens = input_tokens + cache_read_tokens + cache_write_5m_tokens + cache_write_1h_tokens;
        let rates = self.rates_for_prompt(prompt_tokens);
        let input_cost = per_million(input_tokens, rates.input);
        let output_cost = per_million(output_tokens, rates.output);
        let cache_read_cost = per_million(cache_read_tokens, rates.cache_read);
        let cache_write_cost = per_million(cache_write_5m_tokens, rates.cache_write_5m)
            + per_million(cache_write_1h_tokens, rates.cache_write_1h);
        totals.input_cost += input_cost;
        totals.output_cost += output_cost;
        totals.cache_read_cost += cache_read_cost;
        totals.cache_write_cost += cache_write_cost;
        if prompt_tokens > 0 && rates.input > 0.0 {
            totals.cached_prompt_cost += input_cost + cache_read_cost + cache_write_cost;
            totals.uncached_prompt_cost += per_million(prompt_tokens, rates.input);
        }
    }
}

/// Model pricing lookup table backed by built-in API rates and optionally enriched from a local
/// `models.dev` cache (`<home>/.hermes/models_dev_cache.json`) when present.
#[derive(Clone, Debug)]
pub struct PricingCatalog {
    entries: HashMap<String, ModelPricing>,
}

impl Default for PricingCatalog {
    fn default() -> Self {
        Self::builtin()
    }
}

impl PricingCatalog {
    /// Built-in static API rates (zero disk I/O).
    pub fn builtin() -> Self {
        let mut entries = HashMap::with_capacity(BUILTIN_MODELS.len());
        for &(id, pricing) in BUILTIN_MODELS {
            entries.insert(id.to_owned(), pricing);
        }
        Self { entries }
    }

    /// Built-in rates enriched with `<home>/.hermes/models_dev_cache.json` if present and valid.
    pub fn from_home(home: &Path) -> Self {
        let mut catalog = Self::builtin();
        let cache = home.join(".hermes/models_dev_cache.json");
        if let Ok(bytes) = std::fs::read(&cache) {
            catalog.overlay_models_dev_json(&bytes);
        }
        catalog
    }

    /// Merges model costs from a `models.dev` JSON payload into the catalog.
    pub fn overlay_models_dev_json(&mut self, bytes: &[u8]) {
        let Ok(Value::Object(providers)) = serde_json::from_slice::<Value>(bytes) else {
            return;
        };
        // Prefer canonical first-party providers over aggregators when the same short model ID
        // appears under multiple providers.
        let mut ordered: Vec<(&str, &serde_json::Map<String, Value>)> = Vec::new();
        for (provider, value) in &providers {
            if let Some(models) = value.get("models").and_then(Value::as_object) {
                ordered.push((provider.as_str(), models));
            }
        }
        ordered.sort_by_key(|(provider, _)| provider_priority(provider));
        for (provider, models) in ordered {
            for (model_id, entry) in models {
                let Some(cost) = entry.get("cost").and_then(Value::as_object) else { continue };
                let Some(pricing) = parse_models_dev_cost(provider, cost) else { continue };
                let key = normalize_base_id(model_id);
                if key.is_empty() {
                    continue;
                }
                self.entries.insert(key, pricing);
            }
        }
    }

    /// Looks up API pricing for `model`, tolerating provider prefixes (`anthropic/…`), reasoning
    /// effort suffixes (`-high`, `-low`, `-medium`, `-xhigh`, `-max`), date stamps (`-20251001`),
    /// and `.` vs `-` version separators (`5.5` vs `5-5`).
    pub fn lookup(&self, model: &str) -> Option<ModelPricing> {
        let cleaned = normalize_base_id(model);
        if cleaned.is_empty() || cleaned.ends_with(":free") || cleaned.ends_with("-free") {
            return None;
        }
        if let Some(pricing) = self.exact_or_variant(&cleaned) {
            return Some(pricing);
        }

        // Iteratively strip known effort / preview / date suffixes.
        let mut candidate = cleaned.as_str();
        loop {
            let next = strip_known_suffix(candidate);
            if next == candidate || next.is_empty() {
                break;
            }
            if let Some(pricing) = self.exact_or_variant(next) {
                return Some(pricing);
            }
            candidate = next;
        }

        // Longest prefix match on a `-` or `.` boundary (e.g. `gemini-4-neon-custom` → `gemini-4-neon`).
        let mut best: Option<(usize, ModelPricing)> = None;
        for (key, &pricing) in &self.entries {
            if let Some(rest) = candidate.strip_prefix(key.as_str())
                && (rest.is_empty() || rest.starts_with('-') || rest.starts_with('.'))
                && best.is_none_or(|(len, _)| key.len() > len)
            {
                best = Some((key.len(), pricing));
            }
        }
        best.map(|(_, pricing)| pricing)
    }

    fn exact_or_variant(&self, id: &str) -> Option<ModelPricing> {
        if let Some(&pricing) = self.entries.get(id) {
            return Some(pricing);
        }
        // Try swapping `-` and `.` between digits (`claude-opus-5.5` ↔ `claude-opus-5-5`).
        let dashed = swap_digit_separator(id, '.', '-');
        if dashed != id
            && let Some(&pricing) = self.entries.get(&dashed)
        {
            return Some(pricing);
        }
        let dotted = swap_digit_separator(id, '-', '.');
        if dotted != id
            && let Some(&pricing) = self.entries.get(&dotted)
        {
            return Some(pricing);
        }
        None
    }

    /// Estimates `totals` for a single request with known token counts; marks the request as
    /// unpriced when the model is unknown and tokens were consumed.
    #[allow(clippy::too_many_arguments)]
    pub fn build_request_totals(
        &self,
        model: &str,
        failed: bool,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_write_5m_tokens: u64,
        cache_write_1h_tokens: u64,
    ) -> UsageTotals {
        let cache_write_tokens = cache_write_5m_tokens + cache_write_1h_tokens;
        let total_tokens = input_tokens + output_tokens + cache_read_tokens + cache_write_tokens;
        let mut totals = UsageTotals {
            requests: 1,
            failed_requests: u64::from(failed),
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            ..UsageTotals::default()
        };
        if let Some(pricing) = self.lookup(model) {
            pricing.apply(
                &mut totals,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_5m_tokens,
                cache_write_1h_tokens,
            );
        } else if total_tokens > 0 && !is_explicitly_free_model(model) {
            totals.unpriced_requests = 1;
        }
        totals
    }
}

pub fn is_explicitly_free_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    lower.ends_with(":free") || lower.ends_with("-free")
}

fn per_million(tokens: u64, rate: f64) -> f64 {
    tokens as f64 * rate / 1_000_000.0
}

/// Lower prioritization numbers run first so canonical providers overwrite aggregators later.
fn provider_priority(provider: &str) -> u8 {
    match provider {
        "anthropic" | "openai" | "google" | "deepseek" | "xai" => 2,
        "openai-codex" | "google-vertex" | "github-copilot" => 1,
        _ => 0,
    }
}

fn parse_models_dev_cost(provider: &str, cost: &serde_json::Map<String, Value>) -> Option<ModelPricing> {
    let base = parse_models_dev_rates(provider, cost)?;
    let long_context = cost
        .get("tiers")
        .and_then(Value::as_array)
        .and_then(|tiers| {
            tiers.iter().find_map(|tier| {
                let obj = tier.as_object()?;
                let threshold = obj.get("tier")?.get("size")?.as_u64()?;
                let rates = parse_models_dev_rates(provider, obj)?;
                Some((threshold, rates))
            })
        })
        .or_else(|| {
            let over = cost.get("context_over_200k")?.as_object()?;
            let rates = parse_models_dev_rates(provider, over)?;
            Some((200_000, rates))
        });
    Some(ModelPricing { base, long_context })
}

fn parse_models_dev_rates(provider: &str, obj: &serde_json::Map<String, Value>) -> Option<TokenRates> {
    let input = obj.get("input").and_then(Value::as_f64)?;
    let output = obj.get("output").and_then(Value::as_f64)?;
    if input < 0.0 || output < 0.0 || (input == 0.0 && output == 0.0) {
        return None;
    }
    let cache_read = obj.get("cache_read").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
    let cache_write_5m = obj.get("cache_write").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
    let cache_write_1h = if provider == "anthropic" { input * 2.0 } else { cache_write_5m };
    Some(TokenRates::new(input, output, cache_read, cache_write_5m, cache_write_1h))
}

fn normalize_base_id(model: &str) -> String {
    let trimmed = model.trim();
    let without_provider = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let without_at = without_provider.split('@').next().unwrap_or(without_provider);
    without_at.to_ascii_lowercase()
}

fn strip_known_suffix(id: &str) -> &str {
    const SUFFIXES: &[&str] = &[
        "-xhigh",
        "-high",
        "-medium",
        "-med",
        "-low",
        "-minimal",
        "-max",
        "-thinking",
        "-fast",
        "-latest",
        "-preview",
        "-exp",
        "-customtools",
    ];
    for suffix in SUFFIXES {
        if let Some(stripped) = id.strip_suffix(suffix) {
            return stripped;
        }
    }
    // Strip `-YYYYMMDD` (e.g. `-20251001`).
    if let Some((head, tail)) = id.rsplit_once('-')
        && tail.len() == 8
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        return head;
    }
    // Strip `-YYYY-MM-DD` (e.g. `-2024-11-20`).
    if id.len() > 11 {
        let split = id.len() - 11;
        if id.is_char_boundary(split) {
            let (head, tail) = id.split_at(split);
            let bytes = tail.as_bytes();
            if bytes[0] == b'-'
                && bytes[5] == b'-'
                && bytes[8] == b'-'
                && bytes[1..5].iter().all(u8::is_ascii_digit)
                && bytes[6..8].iter().all(u8::is_ascii_digit)
                && bytes[9..11].iter().all(u8::is_ascii_digit)
            {
                return head;
            }
        }
    }
    id
}

fn swap_digit_separator(id: &str, from: char, to: char) -> String {
    let chars: Vec<char> = id.chars().collect();
    let mut out = String::with_capacity(id.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == from
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
        {
            out.push(to);
        } else {
            out.push(c);
        }
    }
    out
}

/// Canonical built-in model prices (USD per million tokens).
const BUILTIN_MODELS: &[(&str, ModelPricing)] = &[
    // Anthropic Claude 5 / Fable / 4 / 3.x
    ("claude-opus-5-5", ModelPricing::flat(TokenRates::anthropic(4.0, 20.0, 0.20))),
    ("claude-opus-5", ModelPricing::flat(TokenRates::anthropic(5.0, 25.0, 0.50))),
    ("claude-fable-5-2", ModelPricing::flat(TokenRates::anthropic(8.0, 40.0, 0.20))),
    ("claude-fable-5-1", ModelPricing::flat(TokenRates::anthropic(10.0, 50.0, 0.25))),
    ("claude-fable-5", ModelPricing::flat(TokenRates::anthropic(10.0, 50.0, 1.00))),
    ("claude-sonnet-5-5", ModelPricing::flat(TokenRates::anthropic(2.0, 10.0, 0.10))),
    ("claude-sonnet-5", ModelPricing::flat(TokenRates::anthropic(2.0, 10.0, 0.20))),
    (
        "claude-haiku-5-5",
        ModelPricing::tiered(
            TokenRates::anthropic(0.10, 0.50, 0.01),
            100_000,
            TokenRates::anthropic(0.50, 2.50, 0.05),
        ),
    ),
    ("claude-opus-4-8", ModelPricing::flat(TokenRates::anthropic(5.0, 25.0, 0.50))),
    ("claude-opus-4-7", ModelPricing::flat(TokenRates::anthropic(5.0, 25.0, 0.50))),
    ("claude-opus-4-6", ModelPricing::flat(TokenRates::anthropic(5.0, 25.0, 0.50))),
    ("claude-opus-4-5", ModelPricing::flat(TokenRates::anthropic(5.0, 25.0, 0.50))),
    ("claude-opus-4-1", ModelPricing::flat(TokenRates::anthropic(15.0, 75.0, 1.50))),
    ("claude-opus-4-0", ModelPricing::flat(TokenRates::anthropic(15.0, 75.0, 1.50))),
    ("claude-opus-4", ModelPricing::flat(TokenRates::anthropic(15.0, 75.0, 1.50))),
    ("claude-sonnet-4-6", ModelPricing::flat(TokenRates::anthropic(3.0, 15.0, 0.30))),
    ("claude-sonnet-4-5", ModelPricing::flat(TokenRates::anthropic(3.0, 15.0, 0.30))),
    ("claude-sonnet-4-0", ModelPricing::flat(TokenRates::anthropic(3.0, 15.0, 0.30))),
    ("claude-sonnet-4", ModelPricing::flat(TokenRates::anthropic(3.0, 15.0, 0.30))),
    ("claude-haiku-4-5", ModelPricing::flat(TokenRates::anthropic(1.0, 5.0, 0.10))),
    ("claude-3-7-sonnet", ModelPricing::flat(TokenRates::anthropic(3.0, 15.0, 0.30))),
    ("claude-3-5-sonnet", ModelPricing::flat(TokenRates::anthropic(3.0, 15.0, 0.30))),
    ("claude-3-5-haiku", ModelPricing::flat(TokenRates::anthropic(0.80, 4.0, 0.08))),
    ("claude-3-opus", ModelPricing::flat(TokenRates::anthropic(15.0, 75.0, 1.50))),
    ("claude-3-haiku", ModelPricing::flat(TokenRates::anthropic(0.25, 1.25, 0.03))),
    // Google Gemini 4 / 3 / 2.5 / 2.0
    ("gemini-4-neon", ModelPricing::flat(TokenRates::standard(3.0, 15.0, 0.15, 0.0))),
    ("gemini-4-argon", ModelPricing::flat(TokenRates::standard(4.0, 20.0, 0.20, 0.0))),
    ("gemini-4-carbon", ModelPricing::flat(TokenRates::standard(4.0, 20.0, 0.20, 0.0))),
    ("gemini-4-hydrogen", ModelPricing::flat(TokenRates::standard(1.5, 7.5, 0.075, 0.0))),
    ("gemini-3.8-flash", ModelPricing::flat(TokenRates::standard(0.75, 3.75, 0.075, 0.0))),
    ("gemini-3.7-flash", ModelPricing::flat(TokenRates::standard(0.75, 3.75, 0.075, 0.0))),
    ("gemini-3.6-flash", ModelPricing::flat(TokenRates::standard(0.75, 3.75, 0.075, 0.0))),
    ("gemini-3.5-flash", ModelPricing::flat(TokenRates::standard(1.5, 9.0, 0.15, 0.0))),
    ("gemini-3.5-flash-lite", ModelPricing::flat(TokenRates::standard(0.30, 2.50, 0.03, 0.0))),
    (
        "gemini-3.1-pro",
        ModelPricing::tiered(
            TokenRates::standard(2.0, 12.0, 0.20, 0.0),
            200_000,
            TokenRates::standard(4.0, 18.0, 0.40, 0.0),
        ),
    ),
    ("gemini-3.1-flash-lite", ModelPricing::flat(TokenRates::standard(0.25, 1.50, 0.025, 0.0))),
    ("gemini-3-pro", ModelPricing::flat(TokenRates::standard(2.0, 12.0, 0.20, 0.0))),
    ("gemini-3-flash", ModelPricing::flat(TokenRates::standard(0.50, 3.0, 0.05, 0.0))),
    ("gemini-2.5-pro", ModelPricing::flat(TokenRates::standard(1.25, 10.0, 0.125, 0.0))),
    ("gemini-2.5-flash", ModelPricing::flat(TokenRates::standard(0.30, 2.50, 0.03, 0.0))),
    ("gemini-2.5-flash-lite", ModelPricing::flat(TokenRates::standard(0.10, 0.40, 0.01, 0.0))),
    ("gemini-2.0-flash", ModelPricing::flat(TokenRates::standard(0.10, 0.40, 0.025, 0.0))),
    // OpenAI GPT-6 / GPT-5 / GPT-4 / o-series
    (
        "gpt-6.3-astra",
        ModelPricing::tiered(
            TokenRates::standard(8.0, 40.0, 0.40, 10.0),
            272_000,
            TokenRates::standard(16.0, 60.0, 0.80, 20.0),
        ),
    ),
    (
        "gpt-6.2-astra",
        ModelPricing::tiered(
            TokenRates::standard(8.0, 40.0, 0.40, 10.0),
            272_000,
            TokenRates::standard(16.0, 60.0, 0.80, 20.0),
        ),
    ),
    (
        "gpt-6.2-sol",
        ModelPricing::tiered(
            TokenRates::standard(2.0, 10.0, 0.10, 2.5),
            272_000,
            TokenRates::standard(4.0, 15.0, 0.20, 5.0),
        ),
    ),
    (
        "gpt-6.1-sol",
        ModelPricing::tiered(
            TokenRates::standard(2.0, 10.0, 0.10, 2.5),
            272_000,
            TokenRates::standard(4.0, 15.0, 0.20, 5.0),
        ),
    ),
    (
        "gpt-6-astra",
        ModelPricing::tiered(
            TokenRates::standard(10.0, 50.0, 1.0, 12.5),
            272_000,
            TokenRates::standard(20.0, 75.0, 2.0, 25.0),
        ),
    ),
    (
        "gpt-6-sol",
        ModelPricing::tiered(
            TokenRates::standard(2.0, 10.0, 0.20, 2.5),
            272_000,
            TokenRates::standard(4.0, 15.0, 0.40, 5.0),
        ),
    ),
    (
        "gpt-6-luna",
        ModelPricing::tiered(
            TokenRates::standard(0.10, 0.50, 0.01, 0.125),
            272_000,
            TokenRates::standard(0.20, 0.75, 0.02, 0.25),
        ),
    ),
    (
        "gpt-5.6",
        ModelPricing::tiered(
            TokenRates::standard(5.0, 30.0, 0.50, 6.25),
            272_000,
            TokenRates::standard(10.0, 45.0, 1.0, 12.5),
        ),
    ),
    (
        "gpt-5.6-sol",
        ModelPricing::tiered(
            TokenRates::standard(5.0, 30.0, 0.50, 6.25),
            272_000,
            TokenRates::standard(10.0, 45.0, 1.0, 12.5),
        ),
    ),
    (
        "gpt-5.6-terra",
        ModelPricing::tiered(
            TokenRates::standard(2.0, 12.0, 0.20, 2.5),
            272_000,
            TokenRates::standard(4.0, 18.0, 0.40, 5.0),
        ),
    ),
    (
        "gpt-5.6-luna",
        ModelPricing::tiered(
            TokenRates::standard(0.20, 1.20, 0.02, 0.25),
            272_000,
            TokenRates::standard(0.40, 1.80, 0.04, 0.50),
        ),
    ),
    (
        "gpt-5.5",
        ModelPricing::tiered(
            TokenRates::standard(5.0, 30.0, 0.50, 0.0),
            272_000,
            TokenRates::standard(10.0, 45.0, 1.0, 0.0),
        ),
    ),
    (
        "gpt-5.5-pro",
        ModelPricing::tiered(
            TokenRates::standard(30.0, 180.0, 0.0, 0.0),
            272_000,
            TokenRates::standard(60.0, 270.0, 0.0, 0.0),
        ),
    ),
    (
        "gpt-5.4",
        ModelPricing::tiered(
            TokenRates::standard(2.5, 15.0, 0.25, 0.0),
            272_000,
            TokenRates::standard(5.0, 22.5, 0.50, 0.0),
        ),
    ),
    ("gpt-5.4-mini", ModelPricing::flat(TokenRates::standard(0.75, 4.5, 0.075, 0.0))),
    ("gpt-5.4-nano", ModelPricing::flat(TokenRates::standard(0.20, 1.25, 0.02, 0.0))),
    ("gpt-5.3-codex", ModelPricing::flat(TokenRates::standard(1.75, 14.0, 0.175, 0.0))),
    ("gpt-5.2", ModelPricing::flat(TokenRates::standard(1.75, 14.0, 0.175, 0.0))),
    ("gpt-5.2-codex", ModelPricing::flat(TokenRates::standard(1.75, 14.0, 0.175, 0.0))),
    ("gpt-5.1", ModelPricing::flat(TokenRates::standard(1.25, 10.0, 0.125, 0.0))),
    ("gpt-5.1-codex", ModelPricing::flat(TokenRates::standard(1.25, 10.0, 0.125, 0.0))),
    ("gpt-5", ModelPricing::flat(TokenRates::standard(1.25, 10.0, 0.125, 0.0))),
    ("gpt-5-mini", ModelPricing::flat(TokenRates::standard(0.25, 2.0, 0.025, 0.0))),
    ("gpt-5-nano", ModelPricing::flat(TokenRates::standard(0.05, 0.40, 0.005, 0.0))),
    ("gpt-4.1", ModelPricing::flat(TokenRates::standard(2.0, 8.0, 0.50, 0.0))),
    ("gpt-4.1-mini", ModelPricing::flat(TokenRates::standard(0.40, 1.60, 0.10, 0.0))),
    ("gpt-4.1-nano", ModelPricing::flat(TokenRates::standard(0.10, 0.40, 0.025, 0.0))),
    ("gpt-4o", ModelPricing::flat(TokenRates::standard(2.50, 10.0, 1.25, 0.0))),
    ("gpt-4o-mini", ModelPricing::flat(TokenRates::standard(0.15, 0.60, 0.075, 0.0))),
    ("o4-mini", ModelPricing::flat(TokenRates::standard(1.10, 4.40, 0.275, 0.0))),
    ("o3", ModelPricing::flat(TokenRates::standard(2.0, 8.0, 0.50, 0.0))),
    ("o3-mini", ModelPricing::flat(TokenRates::standard(1.10, 4.40, 0.55, 0.0))),
    // DeepSeek
    ("deepseek-v4-pro", ModelPricing::flat(TokenRates::standard(0.66, 1.98, 0.022, 0.0))),
    ("deepseek-v4-flash", ModelPricing::flat(TokenRates::standard(0.15, 0.60, 0.003, 0.0))),
    ("deepseek-v4.1-flash-uncensored", ModelPricing::flat(TokenRates::standard(0.225, 0.90, 0.0225, 0.0))),
    ("deepseek-chat", ModelPricing::flat(TokenRates::standard(0.27, 1.10, 0.07, 0.0))),
    ("deepseek-reasoner", ModelPricing::flat(TokenRates::standard(0.55, 2.19, 0.14, 0.0))),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pricing_resolves_effort_date_provider_and_separator_variants() {
        let catalog = PricingCatalog::builtin();
        assert_eq!(catalog.lookup("gemini-4-neon-high"), catalog.lookup("gemini-4-neon"));
        assert_eq!(catalog.lookup("google/gemini-4-neon-low"), catalog.lookup("gemini-4-neon"));
        assert_eq!(catalog.lookup("anthropic/claude-opus-5.5"), catalog.lookup("claude-opus-5-5"));
        assert_eq!(catalog.lookup("claude-haiku-4-5-20251001"), catalog.lookup("claude-haiku-4-5"));
        assert_eq!(catalog.lookup("gpt-4o-2024-11-20"), catalog.lookup("gpt-4o"));
        assert_eq!(catalog.lookup("gpt-6.3-astra"), catalog.lookup("openai/gpt-6.3-astra"));
        assert!(catalog.lookup("unknown-local-model").is_none());
        assert!(catalog.lookup("minimax/minimax-m3.1-flash:free").is_none());
    }

    #[test]
    fn pricing_computes_tiered_cost_and_cache_savings() {
        let catalog = PricingCatalog::builtin();
        let normal = catalog.build_request_totals("gpt-6.3-astra", false, 10_000, 1_000, 90_000, 0, 0);
        // 10k * $8 + 1k * $40 + 90k * $0.40 = 0.08 + 0.04 + 0.036 = 0.156
        assert!((normal.cost() - 0.156).abs() < 1e-9);
        assert_eq!(normal.unpriced_requests, 0);
        // Uncached prompt = 100k * $8 = $0.80; cached prompt = 0.08 + 0.036 = 0.116; savings = 0.684
        assert!((normal.cache_savings() - 0.684).abs() < 1e-9);

        // Over 272k prompt tokens switches to the long-context tier ($16 / $60 / $0.80).
        let long = catalog.build_request_totals("gpt-6.3-astra", false, 10_000, 1_000, 290_000, 0, 0);
        // 10k * $16 + 1k * $60 + 290k * $0.80 = 0.16 + 0.06 + 0.232 = 0.452
        assert!((long.cost() - 0.452).abs() < 1e-9);
    }

    #[test]
    fn pricing_distinguishes_anthropic_5m_and_1h_cache_writes() {
        let catalog = PricingCatalog::builtin();
        // claude-opus-5-5: input $4, output $20, cache_read $0.20, 5m write $5, 1h write $8
        let totals =
            catalog.build_request_totals("claude-opus-5-5", false, 0, 100_000, 1_000_000, 100_000, 100_000);
        // 0.1M * $20 + 1M * $0.20 + 0.1M * $5 + 0.1M * $8 = 2.0 + 0.2 + 0.5 + 0.8 = 3.5
        assert!((totals.cost() - 3.5).abs() < 1e-9);
    }

    #[test]
    fn models_dev_overlay_adds_new_models_and_prefers_first_party_providers() {
        let mut catalog = PricingCatalog::builtin();
        let json = br#"{
            "openrouter": { "models": { "custom-model-9": { "cost": { "input": 99, "output": 99 } } } },
            "openai": { "models": { "custom-model-9": { "cost": { "input": 3, "output": 15, "cache_read": 0.3 } } } }
        }"#;
        catalog.overlay_models_dev_json(json);
        let pricing = catalog.lookup("custom-model-9").expect("overlaid model");
        assert_eq!(pricing.base.input, 3.0);
        assert_eq!(pricing.base.output, 15.0);
        assert_eq!(pricing.base.cache_read, 0.3);
    }
}
