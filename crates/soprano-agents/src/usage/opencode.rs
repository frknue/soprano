//! Reading OpenCode's usage history from `~/.local/share/opencode/opencode*.db` (and
//! `$XDG_DATA_HOME/opencode/opencode*.db`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

use crate::hermes::{int, open_read_only, table_columns, text};
use crate::history::short_model_name;
use crate::json::{number_int, obj_at, parse_object, str_at};

use super::agy::bucket_start;
use super::folder_name;
use super::pricing::{PricingCatalog, is_explicitly_free_model};
use super::statistics::{
    UsageDate, UsageGranularity, UsageGroup, UsageStatisticsError, UsageStatisticsService, UsageTotals,
};

const AGENT: &str = "opencode";
/// Relative per-token weights when splitting OpenCode's recorded total cost without a catalog rate.
const COST_WEIGHTS: [f64; 4] = [1.0, 5.0, 0.1, 1.25];

/// OpenCode's usage history from its SQLite databases (`message` joined with `session`).
pub struct OpenCodeUsageStatistics {
    home: PathBuf,
    temporary_directory: PathBuf,
    xdg_data_home: Option<PathBuf>,
}

impl OpenCodeUsageStatistics {
    pub fn new(home: PathBuf, temporary_directory: PathBuf) -> Self {
        let xdg_data_home = std::env::var("XDG_DATA_HOME").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
        Self { home, temporary_directory, xdg_data_home }
    }

    pub fn with_data_home(
        home: PathBuf,
        temporary_directory: PathBuf,
        xdg_data_home: Option<PathBuf>,
    ) -> Self {
        Self { home, temporary_directory, xdg_data_home }
    }
}

impl UsageStatisticsService for OpenCodeUsageStatistics {
    fn sync(&self) -> Result<(), UsageStatisticsError> {
        Ok(())
    }

    fn groups(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        let catalog = PricingCatalog::from_home(&self.home);
        Ok(read_opencode_groups(
            &self.home,
            &self.temporary_directory,
            self.xdg_data_home.as_deref(),
            since,
            granularity,
            &Local,
            &catalog,
        ))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GroupKey {
    start: UsageDate,
    provider: String,
    model: String,
    folder: String,
}

fn read_opencode_groups<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    xdg_data_home: Option<&Path>,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> Vec<UsageGroup> {
    let mut merged: HashMap<GroupKey, UsageTotals> = HashMap::new();
    for path in discover_opencode_databases(home, xdg_data_home) {
        collect_database(&path, home, temporary_directory, since, granularity, tz, catalog, &mut merged);
    }
    merged
        .into_iter()
        .map(|(key, totals)| UsageGroup {
            start: key.start,
            provider: key.provider,
            model: key.model,
            agent: AGENT.to_owned(),
            folder: key.folder,
            totals,
        })
        .collect()
}

fn discover_opencode_databases(home: &Path, xdg_data_home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![home.join(".local/share/opencode")];
    if let Some(custom) = xdg_data_home {
        let dir = custom.join("opencode");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !name.starts_with("opencode") || !name.ends_with(".db") {
                continue;
            }
            let path = entry.path();
            if path.is_file() && seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    paths
}

#[allow(clippy::too_many_arguments)]
fn collect_database<Tz: TimeZone>(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
    merged: &mut HashMap<GroupKey, UsageTotals>,
) {
    let database = match Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(db) => {
            let _ = db.busy_timeout(Duration::from_secs(5));
            db
        }
        Err(_) => match open_read_only(path) {
            Some(db) => db,
            None => return,
        },
    };
    let msg_cols = table_columns(&database, "message");
    if !msg_cols.contains("data") || !msg_cols.contains("time_created") {
        return;
    }
    let has_session = table_columns(&database, "session").contains("directory");
    let sql = if has_session && msg_cols.contains("session_id") {
        "SELECT m.time_created, m.data, s.directory
         FROM message m
         LEFT JOIN session s ON s.id = m.session_id
         WHERE m.time_created >= ?1"
    } else {
        "SELECT time_created, data, NULL FROM message WHERE time_created >= ?1"
    };
    let Ok(mut statement) = database.prepare(sql) else { return };
    let since_ms = since.map_or(i64::MIN, |cutoff| cutoff.timestamp_millis());
    let Ok(mut rows) = statement.query([since_ms]) else { return };

    while let Ok(Some(row)) = rows.next() {
        let created_ms = int(row, 0);
        let Some(data_raw) = text(row, 1) else { continue };
        let session_dir = text(row, 2).filter(|d| !d.is_empty());
        let Some(data) = parse_object(data_raw.as_bytes()) else { continue };
        if str_at(&data, "role") != Some("assistant") {
            continue;
        }
        let Some(tokens_obj) = obj_at(&data, "tokens") else { continue };
        let input_tokens = token_count(tokens_obj.get("input"));
        let output_tokens =
            token_count(tokens_obj.get("output")).saturating_add(token_count(tokens_obj.get("reasoning")));
        let (cache_read_tokens, cache_write_tokens) = match obj_at(tokens_obj, "cache") {
            Some(cache) => (token_count(cache.get("read")), token_count(cache.get("write"))),
            None => (0, 0),
        };
        let total_tokens = input_tokens + output_tokens + cache_read_tokens + cache_write_tokens;
        if total_tokens == 0 {
            continue;
        }

        let Some(timestamp) = DateTime::from_timestamp_millis(created_ms) else { continue };
        if since.is_some_and(|cutoff| timestamp < cutoff) {
            continue;
        }

        let provider = str_at(&data, "providerID").filter(|p| !p.is_empty()).unwrap_or(AGENT).to_owned();
        let model = str_at(&data, "modelID")
            .filter(|m| !m.is_empty())
            .map(short_model_name)
            .unwrap_or_else(|| AGENT.to_owned());
        let cwd = obj_at(&data, "path")
            .and_then(|p| str_at(p, "cwd").or_else(|| str_at(p, "root")))
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned)
            .or(session_dir)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.to_path_buf());
        let folder = folder_name::encode(&cwd, home, temporary_directory);

        let recorded_cost = data.get("cost").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let totals = if recorded_cost > 0.0 {
            let mut totals = UsageTotals {
                requests: 1,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                ..UsageTotals::default()
            };
            let [ic, oc, crc, cwc] = split_recorded_cost(
                recorded_cost,
                [input_tokens, output_tokens, cache_read_tokens, cache_write_tokens],
            );
            totals.input_cost = ic;
            totals.output_cost = oc;
            totals.cache_read_cost = crc;
            totals.cache_write_cost = cwc;
            if let Some(pricing) = catalog.lookup(&model) {
                let prompt = input_tokens + cache_read_tokens + cache_write_tokens;
                if prompt > 0 {
                    let rates = pricing.rates_for_prompt(prompt);
                    if rates.input > 0.0 {
                        totals.cached_prompt_cost = ic + crc + cwc;
                        totals.uncached_prompt_cost = prompt as f64 * rates.input / 1_000_000.0;
                    }
                }
            }
            totals
        } else if is_explicitly_free_model(&model) {
            UsageTotals {
                requests: 1,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                ..UsageTotals::default()
            }
        } else {
            catalog.build_request_totals(
                &model,
                false,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                0,
            )
        };

        let start = bucket_start(timestamp, granularity, tz);
        let key = GroupKey { start, provider, model, folder };
        merged.entry(key).or_default().add(&totals);
    }
}

fn split_recorded_cost(cost: f64, tokens: [u64; 4]) -> [f64; 4] {
    let weighted: [f64; 4] = [0, 1, 2, 3].map(|i| tokens[i] as f64 * COST_WEIGHTS[i]);
    let total: f64 = weighted.iter().sum();
    if total <= 0.0 {
        return [cost, 0.0, 0.0, 0.0];
    }
    [0, 1, 2, 3].map(|i| cost * weighted[i] / total)
}

fn token_count(value: Option<&Value>) -> u64 {
    number_int(value).and_then(|n| u64::try_from(n).ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use rusqlite::params;

    use super::*;

    fn zone() -> FixedOffset {
        FixedOffset::east_opt(3600).expect("offset")
    }

    #[test]
    fn opencode_usage_reads_messages_adds_reasoning_and_prices_unpriced_models() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let temp = root.path().join("tmp");
        let project = home.join("git/soprano");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&temp).unwrap();

        let dir = home.join(".local/share/opencode");
        std::fs::create_dir_all(&dir).unwrap();
        let db = Connection::open(dir.join("opencode.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT NOT NULL);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, time_created INTEGER NOT NULL, data TEXT NOT NULL);",
        )
        .unwrap();
        db.execute("INSERT INTO session VALUES ('s1', ?1)", [project.to_string_lossy().as_ref()]).unwrap();
        let ts = DateTime::parse_from_rfc3339("2026-12-12T10:00:00Z").unwrap().timestamp_millis();
        let data = serde_json::json!({
            "role": "assistant",
            "providerID": "openai",
            "modelID": "gpt-5.6-sol",
            "tokens": { "input": 10000, "output": 1000, "reasoning": 500, "cache": { "read": 50000, "write": 0 } },
            "cost": 0
        })
        .to_string();
        db.execute("INSERT INTO message VALUES ('m1', 's1', ?1, ?2)", params![ts, data]).unwrap();

        let catalog = PricingCatalog::builtin();
        let groups = read_opencode_groups(&home, &temp, None, None, UsageGranularity::Day, &zone(), &catalog);
        assert_eq!(groups.len(), 1);
        let g = &groups[0];
        assert_eq!(
            (g.provider.as_str(), g.model.as_str(), g.agent.as_str(), g.folder.as_str()),
            ("openai", "gpt-5.6-sol", "opencode", "-git-soprano")
        );
        assert_eq!(g.totals.input_tokens, 10_000);
        assert_eq!(g.totals.output_tokens, 1_500);
        assert_eq!(g.totals.cache_read_tokens, 50_000);
        assert_eq!(g.totals.unpriced_requests, 0);
        // gpt-5.6-sol: 10k*$5 + 1.5k*$30 + 50k*$0.50 = 0.05 + 0.045 + 0.025 = 0.12
        assert!((g.totals.cost() - 0.12).abs() < 1e-9);
    }
}
