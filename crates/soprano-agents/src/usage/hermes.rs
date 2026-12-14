//! Reading Hermes Agent's usage history from its session databases (`~/.hermes/state.db`,
//! `~/.hermes/profiles/<name>/state.db`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Local, TimeZone};
use rusqlite::Connection;

use crate::hermes::{column_or, hermes_database_paths, int, open_read_only, real, table_columns, text};
use crate::history::short_model_name;

use super::agy::bucket_start;
use super::folder_name;
use super::pricing::{PricingCatalog, is_explicitly_free_model};
use super::statistics::{
    UsageDate, UsageGranularity, UsageGroup, UsageStatisticsError, UsageStatisticsService, UsageTotals,
};

/// The agent every Hermes record is listed under.
const AGENT: &str = "hermes";

/// Relative per-token prices used only to split Hermes' recorded cost of a model's calls across
/// the token kinds (input, output, cache read, cache write): the usual API ratios of 1 : 5 : 0.1 :
/// 1.25. The total stays Hermes' own figure.
const COST_WEIGHTS: [f64; 4] = [1.0, 5.0, 0.1, 1.25];

/// Hermes' usage history. Hermes sums every session's calls per model and billing route in
/// `session_model_usage` (tokens, call count, and its own cost: what the provider reported, else
/// its estimate at the provider's prices), with the first and last time the model was used;
/// older databases without that table keep the totals on the `sessions` row. A record is
/// bucketed at the last time it was used, since Hermes keeps no per-call times. Hermes' cost is
/// used as it is; calls with tokens but no cost count as unpriced. Nothing to sync: Hermes writes
/// the totals as it goes.
pub struct HermesUsageStatistics {
    databases: Box<dyn Fn() -> Vec<PathBuf> + Send + Sync>,
    home: PathBuf,
    temporary_directory: PathBuf,
}

impl HermesUsageStatistics {
    /// Reads every Hermes profile's database under `home` (and the process's `HERMES_HOME`).
    pub fn new(home: PathBuf, temporary_directory: PathBuf) -> Self {
        let environment: HashMap<String, String> = std::env::var("HERMES_HOME")
            .ok()
            .map(|value| HashMap::from([("HERMES_HOME".to_owned(), value)]))
            .unwrap_or_default();
        Self::with_environment(home, temporary_directory, environment)
    }

    /// Reads every Hermes profile's database under `home`, taking `HERMES_HOME` from
    /// `environment` instead of the process.
    pub fn with_environment(
        home: PathBuf,
        temporary_directory: PathBuf,
        environment: HashMap<String, String>,
    ) -> Self {
        let search_home = home.clone();
        Self {
            databases: Box::new(move || hermes_database_paths(&search_home, &environment)),
            home,
            temporary_directory,
        }
    }

    /// Reads exactly `databases`; `home` and `temporary_directory` name the folders.
    pub fn with_databases(databases: Vec<PathBuf>, home: PathBuf, temporary_directory: PathBuf) -> Self {
        Self { databases: Box::new(move || databases.clone()), home, temporary_directory }
    }

    fn read<Tz: TimeZone>(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
        tz: &Tz,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        let catalog = PricingCatalog::from_home(&self.home);
        let mut merged: HashMap<(UsageDate, String, String, String), UsageTotals> = HashMap::new();
        let mut first_error = None;
        let mut succeeded = 0usize;
        for path in (self.databases)() {
            match read_database(&path, &catalog) {
                Ok(records) => {
                    succeeded += 1;
                    for record in records {
                        let Some(seen) =
                            record.seen.filter(|seen| since.is_none_or(|cutoff| *seen >= cutoff))
                        else {
                            continue;
                        };
                        let folder = folder_name::encode(
                            &record.cwd.map(PathBuf::from).unwrap_or_else(|| self.home.clone()),
                            &self.home,
                            &self.temporary_directory,
                        );
                        let key =
                            (bucket_start(seen, granularity, tz), record.provider, record.model, folder);
                        merged.entry(key).or_default().add(&record.totals);
                    }
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        if succeeded == 0
            && let Some(error) = first_error
        {
            return Err(UsageStatisticsError::Database(error));
        }
        Ok(merged
            .into_iter()
            .map(|((start, provider, model, folder), totals)| UsageGroup {
                start,
                provider,
                model,
                agent: AGENT.to_owned(),
                folder,
                totals,
            })
            .collect())
    }
}

impl UsageStatisticsService for HermesUsageStatistics {
    fn sync(&self) -> Result<(), UsageStatisticsError> {
        Ok(())
    }

    fn groups(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        self.read(since, granularity, &Local)
    }
}

/// One model's calls in one session.
struct Record {
    seen: Option<UsageDate>,
    provider: String,
    model: String,
    cwd: Option<String>,
    totals: UsageTotals,
}

fn read_database(path: &Path, catalog: &PricingCatalog) -> Result<Vec<Record>, String> {
    let database = open_read_only(path).ok_or_else(|| format!("cannot open {}", path.display()))?;
    let sessions = table_columns(&database, "sessions");
    if sessions.is_empty() {
        return Ok(Vec::new());
    }
    let usage = table_columns(&database, "session_model_usage");
    if usage.contains("session_id") && usage.contains("model") {
        read_model_usage(&database, &usage, &sessions, catalog)
    } else {
        read_session_totals(&database, &sessions, catalog)
    }
}

fn read_model_usage(
    database: &Connection,
    usage: &std::collections::HashSet<String>,
    sessions: &std::collections::HashSet<String>,
    catalog: &PricingCatalog,
) -> Result<Vec<Record>, String> {
    let u = |column: &'static str, fallback: &'static str| -> String {
        if usage.contains(column) { format!("u.{column}") } else { fallback.to_owned() }
    };
    let s = |column: &'static str| -> String {
        if sessions.contains(column) { format!("s.{column}") } else { "NULL".to_owned() }
    };
    let sql = format!(
        "SELECT coalesce({last_seen}, {first_seen}, {activity}, {started}),
            coalesce(nullif({provider}, ''), {session_provider}), {model}, {cwd},
            {calls}, {input}, {output}, {cache_read}, {cache_write}, {actual}, {estimated}
        FROM session_model_usage u LEFT JOIN sessions s ON s.id = u.session_id",
        last_seen = u("last_seen", "NULL"),
        first_seen = u("first_seen", "NULL"),
        activity = s("last_activity_at"),
        started = s("started_at"),
        provider = u("billing_provider", "NULL"),
        session_provider = s("billing_provider"),
        model = "u.model",
        cwd = s("cwd"),
        calls = u("api_call_count", "0"),
        input = u("input_tokens", "0"),
        output = u("output_tokens", "0"),
        cache_read = u("cache_read_tokens", "0"),
        cache_write = u("cache_write_tokens", "0"),
        actual = u("actual_cost_usd", "0"),
        estimated = u("estimated_cost_usd", "0"),
    );
    records(database, &sql, catalog)
}

/// Hermes versions before `session_model_usage`: each session's totals under its model.
fn read_session_totals(
    database: &Connection,
    sessions: &std::collections::HashSet<String>,
    catalog: &PricingCatalog,
) -> Result<Vec<Record>, String> {
    let s = |column: &'static str, fallback: &'static str| column_or(sessions, column, fallback).to_owned();
    let sql = format!(
        "SELECT coalesce({activity}, {ended}, {started}), {provider}, {model}, {cwd},
            {calls}, {input}, {output}, {cache_read}, {cache_write}, {actual}, {estimated}
        FROM sessions",
        activity = s("last_activity_at", "NULL"),
        ended = s("ended_at", "NULL"),
        started = s("started_at", "NULL"),
        provider = s("billing_provider", "NULL"),
        model = s("model", "NULL"),
        cwd = s("cwd", "NULL"),
        calls = s("api_call_count", "0"),
        input = s("input_tokens", "0"),
        output = s("output_tokens", "0"),
        cache_read = s("cache_read_tokens", "0"),
        cache_write = s("cache_write_tokens", "0"),
        actual = s("actual_cost_usd", "0"),
        estimated = s("estimated_cost_usd", "0"),
    );
    records(database, &sql, catalog)
}

fn records(database: &Connection, sql: &str, catalog: &PricingCatalog) -> Result<Vec<Record>, String> {
    let mut statement = database.prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = statement.query([]).map_err(|e| e.to_string())?;
    let mut records = Vec::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let count = |column: usize| u64::try_from(int(row, column)).unwrap_or(0);
        let tokens = [count(5), count(6), count(7), count(8)];
        let calls = count(4);
        if calls == 0 && tokens.iter().all(|t| *t == 0) {
            continue;
        }
        let model = text(row, 2)
            .filter(|m| !m.is_empty())
            .map(|m| short_model_name(&m))
            .unwrap_or_else(|| AGENT.to_owned());
        let actual = real(row, 9).unwrap_or(0.0).max(0.0);
        let estimated = real(row, 10).unwrap_or(0.0).max(0.0);
        let cost = if actual > 0.0 { actual } else { estimated };
        let requests = calls.max(1);
        let mut totals = UsageTotals {
            requests,
            input_tokens: tokens[0],
            output_tokens: tokens[1],
            cache_read_tokens: tokens[2],
            cache_write_tokens: tokens[3],
            ..UsageTotals::default()
        };
        let prompt_tokens = tokens[0] + tokens[2] + tokens[3];
        let avg_prompt = prompt_tokens.checked_div(requests).unwrap_or(prompt_tokens);
        if cost > 0.0 {
            let [input, output, cache_read, cache_write] = split_cost(cost, tokens);
            totals.input_cost = input;
            totals.output_cost = output;
            totals.cache_read_cost = cache_read;
            totals.cache_write_cost = cache_write;
            if prompt_tokens > 0
                && let Some(pricing) = catalog.lookup(&model)
            {
                let rates = pricing.rates_for_prompt(avg_prompt);
                if rates.input > 0.0 {
                    totals.cached_prompt_cost = input + cache_read + cache_write;
                    totals.uncached_prompt_cost = prompt_tokens as f64 * rates.input / 1_000_000.0;
                }
            }
        } else if tokens.iter().any(|t| *t > 0) {
            if let Some(pricing) = catalog.lookup(&model) {
                let rates = pricing.rates_for_prompt(avg_prompt);
                let input_cost = tokens[0] as f64 * rates.input / 1_000_000.0;
                let output_cost = tokens[1] as f64 * rates.output / 1_000_000.0;
                let cache_read_cost = tokens[2] as f64 * rates.cache_read / 1_000_000.0;
                let cache_write_cost = tokens[3] as f64 * rates.cache_write_5m / 1_000_000.0;
                totals.input_cost = input_cost;
                totals.output_cost = output_cost;
                totals.cache_read_cost = cache_read_cost;
                totals.cache_write_cost = cache_write_cost;
                if prompt_tokens > 0 && rates.input > 0.0 {
                    totals.cached_prompt_cost = input_cost + cache_read_cost + cache_write_cost;
                    totals.uncached_prompt_cost = prompt_tokens as f64 * rates.input / 1_000_000.0;
                }
            } else if !is_explicitly_free_model(&model) {
                totals.unpriced_requests = requests;
            }
        }
        let seen =
            real(row, 0).and_then(|seconds| DateTime::from_timestamp_millis((seconds * 1000.0) as i64));
        records.push(Record {
            seen,
            provider: text(row, 1).filter(|p| !p.is_empty()).unwrap_or_else(|| AGENT.to_owned()),
            model,
            cwd: text(row, 3).filter(|c| !c.is_empty()),
            totals,
        });
    }
    Ok(records)
}

/// `cost` spread over the token kinds by [`COST_WEIGHTS`]; all of it input when no tokens.
fn split_cost(cost: f64, tokens: [u64; 4]) -> [f64; 4] {
    let weighted: Vec<f64> = tokens.iter().zip(COST_WEIGHTS).map(|(t, w)| *t as f64 * w).collect();
    let total: f64 = weighted.iter().sum();
    if cost <= 0.0 {
        return [0.0; 4];
    }
    if total <= 0.0 {
        return [cost, 0.0, 0.0, 0.0];
    }
    [0, 1, 2, 3].map(|i| cost * weighted[i] / total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_cost_is_split_by_token_kind_and_keeps_its_total() {
        let parts = split_cost(2.0, [1_000, 300, 10_000, 0]);
        assert!((parts.iter().sum::<f64>() - 2.0).abs() < 1e-9);
        assert!(parts[1] > parts[0] && parts[3] == 0.0);
        assert_eq!(split_cost(0.5, [0; 4]), [0.5, 0.0, 0.0, 0.0]);
        assert_eq!(split_cost(0.0, [5, 5, 5, 5]), [0.0; 4]);
    }
}
