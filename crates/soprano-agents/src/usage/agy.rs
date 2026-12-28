//! Reading Antigravity (`agy`) usage history from its JSONL transcripts, and combining
//! multiple [`UsageStatisticsService`] backends (omp + Antigravity) into one board feed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveTime, TimeZone};
use serde_json::Value;

use crate::history::{
    discover_agy_transcript_paths, infer_agy_cwd_from_tool_call, read_jsonl_lines, short_model_name,
};
use crate::json::{number_int, objects_at, parse_object, str_at};
use crate::timeline::date_from_value;

use super::cache::{
    CachedFileGroups, CachedUsageGroup, MergedGroupKey, UsageFileCache, can_use_cached_for_since,
    contains_bytes, default_usage_cache_path, file_stamp, finish_merged, merge_cached_groups, tz_cache_key,
};
use super::folder_name;
use super::pricing::PricingCatalog;
use super::statistics::{
    UsageDate, UsageGranularity, UsageGroup, UsageStatisticsError, UsageStatisticsService, UsageTotals,
    hour_start, local_instant,
};

/// Safety margin when skipping transcripts whose file mtime predates `since`.
const MTIME_SKIP_MARGIN: Duration = Duration::from_secs(3600);

/// Antigravity's usage history: each `PLANNER_RESPONSE` step in
/// `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl` records the
/// model and token counts (`input_tokens`, `output_tokens`, `cache_read_tokens`). Costs and
/// prompt cache savings are estimated at API rates via [`PricingCatalog`]; models not in the
/// catalog count as unpriced.
pub struct AgyUsageStatistics {
    home: PathBuf,
    temporary_directory: PathBuf,
    cache_path: Option<PathBuf>,
}

impl AgyUsageStatistics {
    pub fn new(home: PathBuf, temporary_directory: PathBuf) -> Self {
        Self { home, temporary_directory, cache_path: default_usage_cache_path() }
    }

    pub fn with_cache_path(mut self, cache_path: Option<PathBuf>) -> Self {
        self.cache_path = cache_path;
        self
    }
}

impl UsageStatisticsService for AgyUsageStatistics {
    fn sync(&self) -> Result<(), UsageStatisticsError> {
        Ok(())
    }

    fn groups(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        let catalog = PricingCatalog::from_home(&self.home);
        Ok(read_agy_groups_cached(
            &self.home,
            &self.temporary_directory,
            since,
            granularity,
            &Local,
            &catalog,
            self.cache_path.as_deref(),
        ))
    }
}

/// Merges several [`UsageStatisticsService`] sources into one stream for the statistics board.
///
/// `sync` runs every source and surfaces the first sync error (if any); `groups` reads every
/// source, merges matching `(start, provider, model, agent, folder)` buckets, and fails only
/// if every source failed to read.
pub struct CombinedUsageStatistics {
    services: Vec<Arc<dyn UsageStatisticsService>>,
}

impl CombinedUsageStatistics {
    pub fn new(services: Vec<Arc<dyn UsageStatisticsService>>) -> Self {
        Self { services }
    }
}

impl UsageStatisticsService for CombinedUsageStatistics {
    fn sync(&self) -> Result<(), UsageStatisticsError> {
        let mut first_error = None;
        for service in &self.services {
            if let Err(error) = service.sync()
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn groups(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        let results: Vec<Result<Vec<UsageGroup>, UsageStatisticsError>> = if self.services.len() <= 1 {
            self.services.iter().map(|service| service.groups(since, granularity)).collect()
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = self
                    .services
                    .iter()
                    .map(|service| scope.spawn(move || service.groups(since, granularity)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle.join().unwrap_or_else(|_| {
                            Err(UsageStatisticsError::Database("usage reader thread panicked".into()))
                        })
                    })
                    .collect()
            })
        };

        let mut merged: HashMap<GroupKey, UsageTotals> = HashMap::new();
        let mut succeeded = 0usize;
        let mut first_error = None;
        for result in results {
            match result {
                Ok(groups) => {
                    succeeded += 1;
                    for group in groups {
                        let key = GroupKey {
                            start: group.start,
                            provider: group.provider,
                            model: group.model,
                            agent: group.agent,
                            folder: group.folder,
                        };
                        merged.entry(key).or_default().add(&group.totals);
                    }
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if succeeded == 0
            && let Some(error) = first_error
        {
            return Err(error);
        }
        Ok(merged
            .into_iter()
            .map(|(key, totals)| UsageGroup {
                start: key.start,
                provider: key.provider,
                model: key.model,
                agent: key.agent,
                folder: key.folder,
                totals,
            })
            .collect())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct GroupKey {
    start: UsageDate,
    provider: String,
    model: String,
    agent: String,
    folder: String,
}

#[cfg(test)]
fn read_agy_groups<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> Vec<UsageGroup> {
    read_agy_groups_cached(home, temporary_directory, since, granularity, tz, catalog, None)
}

#[allow(clippy::too_many_arguments)]
fn read_agy_groups_cached<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
    cache_path: Option<&Path>,
) -> Vec<UsageGroup> {
    let paths = discover_agy_transcript_paths(home);
    let active_paths: HashSet<PathBuf> = paths.iter().cloned().collect();
    let mut cache =
        UsageFileCache::load(cache_path, "antigravity", tz_cache_key(tz, home, temporary_directory));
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
        let parsed = parse_agy_file_hourly(&path, home, temporary_directory, tz, catalog);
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

fn parse_agy_file_hourly<Tz: TimeZone>(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> CachedFileGroups {
    let (records, folder) = parse_agy_records(path, home, temporary_directory, None, catalog);
    if records.is_empty() {
        return CachedFileGroups::default();
    }
    let mut min_ts_ms: Option<i64> = None;
    let mut max_ts_ms: Option<i64> = None;
    let mut by_key: HashMap<GroupKey, UsageTotals> = HashMap::new();
    for (timestamp, model, totals) in records {
        let ts_ms = timestamp.timestamp_millis();
        min_ts_ms = Some(min_ts_ms.map_or(ts_ms, |m| m.min(ts_ms)));
        max_ts_ms = Some(max_ts_ms.map_or(ts_ms, |m| m.max(ts_ms)));
        let start = bucket_start(timestamp, UsageGranularity::Hour, tz);
        let key = GroupKey {
            start,
            provider: "antigravity".to_owned(),
            model,
            agent: "antigravity".to_owned(),
            folder: folder.clone(),
        };
        by_key.entry(key).or_default().add(&totals);
    }
    let groups = by_key
        .into_iter()
        .map(|(key, totals)| {
            CachedUsageGroup::from_group(&UsageGroup {
                start: key.start,
                provider: key.provider,
                model: key.model,
                agent: key.agent,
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
    let (records, folder) = parse_agy_records(path, home, temporary_directory, since, catalog);
    for (timestamp, model, totals) in records {
        let start = bucket_start(timestamp, granularity, tz);
        let key = (start, "antigravity".to_owned(), model, "antigravity".to_owned(), folder.clone());
        merged.entry(key).or_default().add(&totals);
    }
}

fn parse_agy_records(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    since: Option<UsageDate>,
    catalog: &PricingCatalog,
) -> (Vec<(UsageDate, String, UsageTotals)>, String) {
    let mut explicit_cwd: Option<String> = None;
    let mut inferred_git: Option<(String, Option<String>)> = None;
    let mut inferred_dir: Option<String> = None;
    let mut records: Vec<(UsageDate, String, UsageTotals)> = Vec::new();

    read_jsonl_lines(path, |line| {
        // Fast byte pre-filter before JSON parsing so huge tool-output lines are skipped.
        let is_planner = contains_bytes(line, b"PLANNER_RESPONSE");
        if !is_planner
            && (explicit_cwd.is_some()
                || (!contains_bytes(line, b"\"cwd\"") && !contains_bytes(line, b"\"workspacePaths\"")))
        {
            return;
        }
        let Some(record) = parse_object(line) else { return };
        if let Some(cwd) = str_at(&record, "cwd").filter(|c| !c.is_empty()) {
            explicit_cwd = Some(cwd.to_owned());
        } else if explicit_cwd.is_none()
            && let Some(ws) = record
                .get("workspacePaths")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(Value::as_str))
                .filter(|c| !c.is_empty())
        {
            explicit_cwd = Some(ws.to_owned());
        }

        if str_at(&record, "type") != Some("PLANNER_RESPONSE") {
            return;
        }

        if explicit_cwd.is_none() && inferred_git.is_none() {
            for call in objects_at(&record, "tool_calls") {
                infer_agy_cwd_from_tool_call(call, &mut inferred_git, &mut inferred_dir);
                if inferred_git.is_some() {
                    break;
                }
            }
        }

        let Some(timestamp) = date_from_value(record.get("created_at").or_else(|| record.get("timestamp")))
        else {
            return;
        };
        if since.is_some_and(|cutoff| timestamp < cutoff) {
            return;
        }

        let model = str_at(&record, "model")
            .filter(|m| !m.is_empty())
            .map(short_model_name)
            .unwrap_or_else(|| "antigravity".to_owned());
        let input_tokens = token_count(record.get("input_tokens"));
        let output_tokens = token_count(record.get("output_tokens"));
        let cache_read_tokens = token_count(record.get("cache_read_tokens"));
        let cache_write_tokens = token_count(record.get("cache_write_tokens"));
        let failed = matches!(str_at(&record, "status"), Some("ERROR" | "FAILED"))
            || str_at(&record, "error").is_some_and(|e| !e.trim().is_empty());
        let totals = catalog.build_request_totals(
            &model,
            failed,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            0,
        );
        records.push((timestamp, model, totals));
    });

    let cwd_path = explicit_cwd
        .or_else(|| inferred_git.map(|(root, _)| root))
        .or(inferred_dir)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.to_path_buf());
    let folder = folder_name::encode(&cwd_path, home, temporary_directory);
    (records, folder)
}

pub(super) fn bucket_start<Tz: TimeZone>(
    date: UsageDate,
    granularity: UsageGranularity,
    tz: &Tz,
) -> UsageDate {
    match granularity {
        UsageGranularity::Hour => hour_start(date, tz),
        UsageGranularity::Day => {
            let day = date.with_timezone(tz).date_naive();
            local_instant(day.and_time(NaiveTime::MIN), tz)
        }
    }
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
    fn agy_usage_statistics_aggregates_planner_tokens_by_model_folder_and_day() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let temp = root.path().join("tmp");
        let project = home.join("git/soprano");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(&temp).unwrap();

        let log_dir = home.join(".gemini/antigravity-cli/brain/conv-1/.system_generated/logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let transcript = format!(
            concat!(
                "{{\"type\":\"USER_INPUT\",\"created_at\":\"2026-11-25T10:00:00Z\",\"content\":\"hi\"}}\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"2026-11-25T10:05:00Z\",",
                "\"model\":\"gemini-4-neon-high\",\"input_tokens\":1000,\"cache_read_tokens\":250,\"output_tokens\":200,",
                "\"tool_calls\":[{{\"name\":\"read_file\",\"args\":{{\"Path\":\"{}/Cargo.toml\"}}}}]}}\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"status\":\"ERROR\",\"created_at\":\"2026-11-25T11:15:00Z\",",
                "\"model\":\"gemini-4-neon-high\",\"input_tokens\":500,\"cache_read_tokens\":0,\"output_tokens\":50}}\n"
            ),
            project.display()
        );
        std::fs::write(log_dir.join("transcript.jsonl"), transcript).unwrap();

        let catalog = PricingCatalog::builtin();
        let groups = read_agy_groups(&home, &temp, None, UsageGranularity::Day, &zone(), &catalog);
        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group.provider, "antigravity");
        assert_eq!(group.model, "gemini-4-neon-high");
        assert_eq!(group.agent, "antigravity");
        assert_eq!(group.folder, "-git-soprano");
        assert_eq!(group.totals.requests, 2);
        assert_eq!(group.totals.failed_requests, 1);
        assert_eq!(group.totals.input_tokens, 1_500);
        assert_eq!(group.totals.cache_read_tokens, 250);
        assert_eq!(group.totals.output_tokens, 250);
        assert_eq!(group.totals.unpriced_requests, 0);
        assert_eq!(group.totals.tokens(), 2_000);
        // gemini-4-neon: 1500*$3 + 250*$15 + 250*$0.15 = 0.0045 + 0.00375 + 0.0000375 = 0.0082875
        assert!((group.totals.cost() - 0.0082875).abs() < 1e-9);
        assert!(group.totals.cache_savings() > 0.0);

        let cutoff = DateTime::parse_from_rfc3339("2026-11-25T11:00:00Z").unwrap().to_utc();
        let filtered = read_agy_groups(&home, &temp, Some(cutoff), UsageGranularity::Hour, &zone(), &catalog);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].totals.requests, 1);
        assert_eq!(filtered[0].totals.input_tokens, 500);
    }

    struct StubService {
        sync_result: Result<(), UsageStatisticsError>,
        groups_result: Result<Vec<UsageGroup>, UsageStatisticsError>,
    }

    impl UsageStatisticsService for StubService {
        fn sync(&self) -> Result<(), UsageStatisticsError> {
            self.sync_result.clone()
        }

        fn groups(
            &self,
            _: Option<UsageDate>,
            _: UsageGranularity,
        ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
            self.groups_result.clone()
        }
    }

    #[test]
    fn combined_usage_statistics_merges_sources_and_keeps_working_when_one_source_fails() {
        let start = DateTime::from_timestamp(1_793_000_000, 0).unwrap();
        let group_a = UsageGroup {
            start,
            provider: "antigravity".into(),
            model: "gemini-4-neon-high".into(),
            agent: "antigravity".into(),
            folder: "-git-app".into(),
            totals: UsageTotals { requests: 2, input_tokens: 100, ..UsageTotals::default() },
        };
        let group_b = UsageGroup {
            start,
            provider: "anthropic".into(),
            model: "claude-opus-5-5".into(),
            agent: "main".into(),
            folder: "-git-app".into(),
            totals: UsageTotals { requests: 1, output_cost: 1.5, ..UsageTotals::default() },
        };

        let combined = CombinedUsageStatistics::new(vec![
            Arc::new(StubService {
                sync_result: Err(UsageStatisticsError::Sync("omp unavailable".into())),
                groups_result: Ok(vec![group_b]),
            }),
            Arc::new(StubService { sync_result: Ok(()), groups_result: Ok(vec![group_a.clone()]) }),
        ]);

        assert!(combined.sync().is_err());
        let groups = combined.groups(None, UsageGranularity::Day).unwrap();
        assert_eq!(groups.len(), 2);

        // Even if one reader fails completely, the other source still serves its records.
        let partial = CombinedUsageStatistics::new(vec![
            Arc::new(StubService {
                sync_result: Ok(()),
                groups_result: Err(UsageStatisticsError::Database("missing".into())),
            }),
            Arc::new(StubService { sync_result: Ok(()), groups_result: Ok(vec![group_a]) }),
        ]);
        let groups = partial.groups(None, UsageGranularity::Day).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].provider, "antigravity");
    }

    #[test]
    fn agy_usage_prefilter_skips_huge_tool_output_lines_and_keeps_cwd_and_planner_usage() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let temp = root.path().join("tmp");
        let cache_db = root.path().join("usage-cache.db");
        let project = home.join("git/soprano");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&temp).unwrap();

        let log_dir = home.join(".gemini/antigravity-cli/brain/conv-prefilter/.system_generated/logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let huge_blob = "x".repeat(200_000);
        let transcript = format!(
            concat!(
                "{{\"type\":\"SESSION_META\",\"cwd\":\"{cwd}\"}}\n",
                "{{\"type\":\"TOOL_RESPONSE\",\"output\":\"{blob}\"}}\n",
                "not-json-at-all-no-planner-marker\n",
                "{{\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"2026-11-25T10:05:00Z\",\"model\":\"gemini-4-neon-high\",\"input_tokens\":400,\"output_tokens\":100}}\n"
            ),
            cwd = project.display(),
            blob = huge_blob
        );
        std::fs::write(log_dir.join("transcript.jsonl"), transcript).unwrap();

        let catalog = PricingCatalog::builtin();
        let groups = read_agy_groups_cached(
            &home,
            &temp,
            None,
            UsageGranularity::Day,
            &zone(),
            &catalog,
            Some(&cache_db),
        );
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].folder, "-git-soprano");
        assert_eq!(groups[0].totals.requests, 1);
        assert_eq!(groups[0].totals.input_tokens, 400);
        assert_eq!(groups[0].totals.output_tokens, 100);
    }
}
