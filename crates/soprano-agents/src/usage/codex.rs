//! Reading Codex's usage history from `<CODEX_HOME or ~/.codex>/sessions/**/*.jsonl` and
//! `archived_sessions/**/*.jsonl`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;

use crate::history::{read_jsonl_lines, short_model_name};
use crate::json::{number_int, obj_at, parse_object, str_at};
use crate::timeline::date_from_value;

use super::agy::bucket_start;
use super::cache::{
    CachedFileGroups, CachedUsageGroup, MergedGroupKey, UsageFileCache, can_use_cached_for_since,
    contains_bytes, default_usage_cache_path, file_stamp, finish_merged, merge_cached_groups, tz_cache_key,
};
use super::folder_name;
use super::pricing::PricingCatalog;
use super::statistics::{
    UsageDate, UsageGranularity, UsageGroup, UsageStatisticsError, UsageStatisticsService, UsageTotals,
};

const AGENT: &str = "codex";
const DEFAULT_PROVIDER: &str = "openai";
const MTIME_SKIP_MARGIN: Duration = Duration::from_secs(3600);

/// Codex's usage history across `<CODEX_HOME or ~/.codex>/sessions` and `archived_sessions`.
///
/// Codex emits `event_msg` (`payload.type == "token_count"`) snapshots with cumulative
/// `total_token_usage` and per-call `last_token_usage`. Consecutive identical cumulative totals
/// are deduplicated, and `cached_input_tokens` + `cache_write_input_tokens` are subtracted from
/// OpenAI's inclusive `input_tokens` to yield uncached input tokens.
pub struct CodexUsageStatistics {
    home: PathBuf,
    temporary_directory: PathBuf,
    codex_home: Option<PathBuf>,
    cache_path: Option<PathBuf>,
}

impl CodexUsageStatistics {
    pub fn new(home: PathBuf, temporary_directory: PathBuf) -> Self {
        let codex_home = std::env::var("CODEX_HOME").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
        Self { home, temporary_directory, codex_home, cache_path: default_usage_cache_path() }
    }

    pub fn with_codex_home(home: PathBuf, temporary_directory: PathBuf, codex_home: Option<PathBuf>) -> Self {
        Self { home, temporary_directory, codex_home, cache_path: default_usage_cache_path() }
    }

    pub fn with_cache_path(mut self, cache_path: Option<PathBuf>) -> Self {
        self.cache_path = cache_path;
        self
    }
}

impl UsageStatisticsService for CodexUsageStatistics {
    fn sync(&self) -> Result<(), UsageStatisticsError> {
        Ok(())
    }

    fn groups(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        let catalog = PricingCatalog::from_home(&self.home);
        Ok(read_codex_groups_cached(
            &self.home,
            &self.temporary_directory,
            self.codex_home.as_deref(),
            since,
            granularity,
            &Local,
            &catalog,
            self.cache_path.as_deref(),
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

#[derive(Clone, Copy, PartialEq, Eq)]
struct TokenSnapshot {
    input: u64,
    cached_input: u64,
    cache_write: u64,
    output: u64,
}

impl TokenSnapshot {
    fn is_zero(self) -> bool {
        self.input == 0 && self.cached_input == 0 && self.cache_write == 0 && self.output == 0
    }
}

#[cfg(test)]
fn read_codex_groups<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    codex_home: Option<&Path>,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> Vec<UsageGroup> {
    read_codex_groups_cached(home, temporary_directory, codex_home, since, granularity, tz, catalog, None)
}

#[allow(clippy::too_many_arguments)]
fn read_codex_groups_cached<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    codex_home: Option<&Path>,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
    cache_path: Option<&Path>,
) -> Vec<UsageGroup> {
    let paths = discover_codex_transcript_paths(home, codex_home);
    let active_paths: HashSet<PathBuf> = paths.iter().cloned().collect();
    let mut cache = UsageFileCache::load(cache_path, AGENT, tz_cache_key(tz, home, temporary_directory));
    let mut merged: HashMap<MergedGroupKey, UsageTotals> = HashMap::new();
    let skip_margin = chrono::Duration::from_std(MTIME_SKIP_MARGIN).unwrap_or_default();

    for path in paths {
        let Some((size, modified_ms)) = file_stamp(&path) else { continue };
        if let Some(cutoff) = since
            && let Some(modified) = DateTime::from_timestamp_millis(modified_ms)
            && modified + skip_margin < cutoff
        {
            continue;
        }
        if let Some(cached) = cache.get(&path, size, modified_ms) {
            if can_use_cached_for_since(cached, since, tz) {
                merge_cached_groups(cached, since, granularity, tz, &mut merged);
                continue;
            }
            collect_transcript_filtered(
                &path,
                home,
                temporary_directory,
                since,
                granularity,
                tz,
                catalog,
                &mut merged,
            );
            continue;
        }
        let parsed = parse_codex_file_hourly(&path, home, temporary_directory, tz, catalog);
        if can_use_cached_for_since(&parsed, since, tz) {
            merge_cached_groups(&parsed, since, granularity, tz, &mut merged);
        } else {
            collect_transcript_filtered(
                &path,
                home,
                temporary_directory,
                since,
                granularity,
                tz,
                catalog,
                &mut merged,
            );
        }
        cache.insert(path, size, modified_ms, parsed);
    }
    cache.save(&active_paths);
    finish_merged(merged)
}

fn discover_codex_transcript_paths(home: &Path, codex_home: Option<&Path>) -> Vec<PathBuf> {
    let mut bases = vec![home.join(".codex")];
    if let Some(custom) = codex_home {
        let dir = custom.to_path_buf();
        if !bases.contains(&dir) {
            bases.push(dir);
        }
    }
    let mut roots = Vec::new();
    for base in bases {
        roots.push(base.join("sessions"));
        roots.push(base.join("archived_sessions"));
    }
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for root in roots {
        let mut pending = vec![root];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with('.') {
                    continue;
                }
                let path = entry.path();
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_dir() {
                    pending.push(path);
                } else if name.ends_with(".jsonl") && seen.insert(path.clone()) {
                    paths.push(path);
                }
            }
        }
    }
    paths
}

fn parse_codex_file_hourly<Tz: TimeZone>(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> CachedFileGroups {
    let (records, folder) = parse_codex_records(path, home, temporary_directory, None, catalog);
    if records.is_empty() {
        return CachedFileGroups::default();
    }
    let mut min_ts_ms: Option<i64> = None;
    let mut max_ts_ms: Option<i64> = None;
    let mut by_key: HashMap<GroupKey, UsageTotals> = HashMap::new();
    for (timestamp, provider, model, totals) in records {
        let ts_ms = timestamp.timestamp_millis();
        min_ts_ms = Some(min_ts_ms.map_or(ts_ms, |m| m.min(ts_ms)));
        max_ts_ms = Some(max_ts_ms.map_or(ts_ms, |m| m.max(ts_ms)));
        let start = bucket_start(timestamp, UsageGranularity::Hour, tz);
        let key = GroupKey { start, provider, model, folder: folder.clone() };
        by_key.entry(key).or_default().add(&totals);
    }
    let groups = by_key
        .into_iter()
        .map(|(key, totals)| {
            CachedUsageGroup::from_group(&UsageGroup {
                start: key.start,
                provider: key.provider,
                model: key.model,
                agent: AGENT.to_owned(),
                folder: key.folder,
                totals,
            })
        })
        .collect();
    CachedFileGroups { min_ts_ms, max_ts_ms, groups }
}

#[allow(clippy::too_many_arguments)]
fn collect_transcript_filtered<Tz: TimeZone>(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
    merged: &mut HashMap<MergedGroupKey, UsageTotals>,
) {
    let (records, folder) = parse_codex_records(path, home, temporary_directory, since, catalog);
    for (timestamp, provider, model, totals) in records {
        let start = bucket_start(timestamp, granularity, tz);
        let key = (start, provider, model, AGENT.to_owned(), folder.clone());
        merged.entry(key).or_default().add(&totals);
    }
}

fn parse_codex_records(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    since: Option<UsageDate>,
    catalog: &PricingCatalog,
) -> (Vec<(UsageDate, String, String, UsageTotals)>, String) {
    let mut cwd: Option<String> = None;
    let mut provider = DEFAULT_PROVIDER.to_owned();
    let mut current_model = AGENT.to_owned();
    let mut prev_total: Option<TokenSnapshot> = None;
    let mut records: Vec<(UsageDate, String, String, UsageTotals)> = Vec::new();

    read_jsonl_lines(path, |line| {
        if !contains_bytes(line, b"\"token_count\"")
            && !contains_bytes(line, b"\"turn_context\"")
            && !contains_bytes(line, b"\"session_meta\"")
        {
            return;
        }
        let Some(record) = parse_object(line) else { return };
        let Some(kind) = str_at(&record, "type") else { return };
        let Some(payload) = obj_at(&record, "payload") else { return };

        match kind {
            "session_meta" => {
                if let Some(found) = str_at(payload, "cwd").filter(|c| !c.is_empty()) {
                    cwd = Some(found.to_owned());
                }
                if let Some(p) = str_at(payload, "model_provider").filter(|p| !p.is_empty()) {
                    provider = normalize_provider(p);
                }
                if let Some(m) = str_at(payload, "model").filter(|m| !m.is_empty()) {
                    current_model = short_model_name(m);
                }
            }
            "turn_context" => {
                if cwd.is_none()
                    && let Some(found) = str_at(payload, "cwd").filter(|c| !c.is_empty())
                {
                    cwd = Some(found.to_owned());
                }
                if let Some(m) = str_at(payload, "model").filter(|m| !m.is_empty()) {
                    current_model = short_model_name(m);
                }
            }
            "event_msg" if str_at(payload, "type") == Some("token_count") => {
                let Some(info) = obj_at(payload, "info") else { return };
                let includes_reasoning =
                    info.get("last_usage_includes_reasoning").and_then(Value::as_bool).unwrap_or(true);
                let total = obj_at(info, "total_token_usage").map(|u| parse_snapshot(u, includes_reasoning));
                let last = obj_at(info, "last_token_usage").map(|u| parse_snapshot(u, includes_reasoning));

                let delta = match total {
                    Some(cur) => {
                        if prev_total == Some(cur) {
                            return;
                        }
                        let diff = match prev_total {
                            Some(prev) if cur.input >= prev.input && cur.output >= prev.output => {
                                TokenSnapshot {
                                    input: cur.input - prev.input,
                                    cached_input: cur.cached_input.saturating_sub(prev.cached_input),
                                    cache_write: cur.cache_write.saturating_sub(prev.cache_write),
                                    output: cur.output - prev.output,
                                }
                            }
                            _ => last.filter(|l| !l.is_zero()).unwrap_or(cur),
                        };
                        prev_total = Some(cur);
                        diff
                    }
                    None => match last {
                        Some(l) if !l.is_zero() => l,
                        _ => return,
                    },
                };

                if delta.is_zero() {
                    return;
                }
                let Some(timestamp) = date_from_value(record.get("timestamp")) else { return };
                if since.is_some_and(|cutoff| timestamp < cutoff) {
                    return;
                }

                // OpenAI's input_tokens includes cached_input_tokens and cache_write_input_tokens.
                let uncached_input =
                    delta.input.saturating_sub(delta.cached_input.saturating_add(delta.cache_write));
                let totals = catalog.build_request_totals(
                    &current_model,
                    false,
                    uncached_input,
                    delta.output,
                    delta.cached_input,
                    delta.cache_write,
                    0,
                );
                records.push((timestamp, provider.clone(), current_model.clone(), totals));
            }
            _ => {}
        }
    });

    let cwd_path = cwd.map(PathBuf::from).unwrap_or_else(|| home.to_path_buf());
    let folder = folder_name::encode(&cwd_path, home, temporary_directory);
    (records, folder)
}

fn parse_snapshot(obj: &crate::json::Object, includes_reasoning: bool) -> TokenSnapshot {
    let input = token_count(obj.get("input_tokens"));
    let cached_input = token_count(obj.get("cached_input_tokens"));
    let cache_write = token_count(obj.get("cache_write_input_tokens"));
    let output_raw = token_count(obj.get("output_tokens"));
    let reasoning = token_count(obj.get("reasoning_output_tokens"));
    let output = if includes_reasoning { output_raw } else { output_raw.saturating_add(reasoning) };
    TokenSnapshot { input, cached_input, cache_write, output }
}

fn normalize_provider(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() { DEFAULT_PROVIDER.to_owned() } else { trimmed.to_owned() }
}

fn token_count(value: Option<&Value>) -> u64 {
    number_int(value).and_then(|n| u64::try_from(n).ok()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;

    use super::*;

    fn zone() -> FixedOffset {
        FixedOffset::east_opt(3600).expect("offset")
    }

    #[test]
    fn codex_usage_diffs_cumulative_snapshots_dedups_and_subtracts_cached_input() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let temp = root.path().join("tmp");
        let project = home.join("git/soprano");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&temp).unwrap();

        let dir = home.join(".codex/sessions/2026/12/14");
        std::fs::create_dir_all(&dir).unwrap();
        let transcript = format!(
            concat!(
                "{{\"timestamp\":\"2026-12-14T05:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"{cwd}\",\"model_provider\":\"openai\"}}}}\n",
                "{{\"timestamp\":\"2026-12-14T05:00:01Z\",\"type\":\"turn_context\",\"payload\":{{\"model\":\"gpt-6.3-astra\"}}}}\n",
                // First token_count: 100k input (90k cached -> 10k uncached), 1k output
                "{{\"timestamp\":\"2026-12-14T05:00:10Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":1000}},\"last_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":1000}},\"last_usage_includes_reasoning\":true}}}}}}\n",
                // Duplicate snapshot (must be skipped)
                "{{\"timestamp\":\"2026-12-14T05:00:11Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":1000}},\"last_token_usage\":{{\"input_tokens\":100000,\"cached_input_tokens\":90000,\"output_tokens\":1000}},\"last_usage_includes_reasoning\":true}}}}}}\n",
                // Second call: delta 300k input (290k cached -> 10k uncached, triggers >272k tier!), 2k output
                "{{\"timestamp\":\"2026-12-14T05:01:00Z\",\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"info\":{{\"total_token_usage\":{{\"input_tokens\":400000,\"cached_input_tokens\":380000,\"output_tokens\":3000}},\"last_token_usage\":{{\"input_tokens\":300000,\"cached_input_tokens\":290000,\"output_tokens\":2000}},\"last_usage_includes_reasoning\":true}}}}}}\n"
            ),
            cwd = project.display()
        );
        std::fs::write(dir.join("rollout-2026-12-14T05-00-00-abc.jsonl"), transcript).unwrap();

        let catalog = PricingCatalog::builtin();
        let groups = read_codex_groups(&home, &temp, None, None, UsageGranularity::Day, &zone(), &catalog);
        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(
            (group.provider.as_str(), group.model.as_str(), group.agent.as_str(), group.folder.as_str()),
            ("openai", "gpt-6.3-astra", "codex", "-git-soprano")
        );
        assert_eq!(group.totals.requests, 2);
        assert_eq!(group.totals.input_tokens, 20_000);
        assert_eq!(group.totals.cache_read_tokens, 380_000);
        assert_eq!(group.totals.output_tokens, 3_000);
        assert_eq!(group.totals.tokens(), 403_000);
        assert_eq!(group.totals.unpriced_requests, 0);
        // Call 1 (<=272k): 10k*$8 + 1k*$40 + 90k*$0.40 = 0.08 + 0.04 + 0.036 = 0.156
        // Call 2 (>272k): 10k*$16 + 2k*$60 + 290k*$0.80 = 0.16 + 0.12 + 0.232 = 0.512
        assert!((group.totals.cost() - 0.668).abs() < 1e-9);
        assert!(group.totals.cache_savings() > 5.0);
    }
}
