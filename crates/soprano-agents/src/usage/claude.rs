//! Reading Claude Code's usage history from `~/.claude/projects/**/*.jsonl` (including
//! subagent transcripts under `<session>/subagents/agent-*.jsonl`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;

use crate::history::{read_jsonl_lines, short_model_name};
use crate::json::{bool_true, number_int, obj_at, objects_at, parse_object, str_at};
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

const AGENT: &str = "claude-code";
const PROVIDER: &str = "anthropic";
const MTIME_SKIP_MARGIN: Duration = Duration::from_secs(3600);

/// Claude Code's usage history across `~/.claude/projects/` (and `CLAUDE_CONFIG_DIR` when set).
///
/// Streaming assistant rows share a `message.id` (or `requestId`), so each message is deduplicated
/// by keeping its final line. When `usage.iterations` is present, each iteration (including
/// advisor calls on a different model) is attributed to its own model and cache-write TTL.
pub struct ClaudeCodeUsageStatistics {
    home: PathBuf,
    temporary_directory: PathBuf,
    claude_config_dir: Option<PathBuf>,
    cache_path: Option<PathBuf>,
}

impl ClaudeCodeUsageStatistics {
    pub fn new(home: PathBuf, temporary_directory: PathBuf) -> Self {
        let claude_config_dir =
            std::env::var("CLAUDE_CONFIG_DIR").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
        Self { home, temporary_directory, claude_config_dir, cache_path: default_usage_cache_path() }
    }

    pub fn with_config_dir(
        home: PathBuf,
        temporary_directory: PathBuf,
        claude_config_dir: Option<PathBuf>,
    ) -> Self {
        Self { home, temporary_directory, claude_config_dir, cache_path: default_usage_cache_path() }
    }

    pub fn with_cache_path(mut self, cache_path: Option<PathBuf>) -> Self {
        self.cache_path = cache_path;
        self
    }
}

impl UsageStatisticsService for ClaudeCodeUsageStatistics {
    fn sync(&self) -> Result<(), UsageStatisticsError> {
        Ok(())
    }

    fn groups(
        &self,
        since: Option<UsageDate>,
        granularity: UsageGranularity,
    ) -> Result<Vec<UsageGroup>, UsageStatisticsError> {
        let catalog = PricingCatalog::from_home(&self.home);
        Ok(read_claude_groups_cached(
            &self.home,
            &self.temporary_directory,
            self.claude_config_dir.as_deref(),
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
    model: String,
    folder: String,
}

struct MessageUsage {
    timestamp: UsageDate,
    model: String,
    failed: bool,
    entries: Vec<UsageEntry>,
}

struct UsageEntry {
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_5m_tokens: u64,
    cache_write_1h_tokens: u64,
}

#[cfg(test)]
fn read_claude_groups<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    claude_config_dir: Option<&Path>,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> Vec<UsageGroup> {
    read_claude_groups_cached(
        home,
        temporary_directory,
        claude_config_dir,
        since,
        granularity,
        tz,
        catalog,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn read_claude_groups_cached<Tz: TimeZone>(
    home: &Path,
    temporary_directory: &Path,
    claude_config_dir: Option<&Path>,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    catalog: &PricingCatalog,
    cache_path: Option<&Path>,
) -> Vec<UsageGroup> {
    let paths = discover_claude_transcript_paths(home, claude_config_dir);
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
            // Boundary file straddling a mid-hour `since` cutoff: parse exact slice without evicting cache.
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
        let parsed = parse_claude_file_hourly(&path, home, temporary_directory, tz, catalog);
        let can_use = can_use_cached_for_since(&parsed, since, tz);
        if can_use {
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

/// Discovers every `.jsonl` transcript under `<home>/.claude/projects` (and `CLAUDE_CONFIG_DIR`),
/// including `<session>/subagents/agent-*.jsonl` and top-level `agent-*.jsonl`.
fn discover_claude_transcript_paths(home: &Path, claude_config_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = vec![home.join(".claude/projects")];
    if let Some(custom) = claude_config_dir {
        let dir = custom.join("projects");
        if !roots.contains(&dir) {
            roots.push(dir);
        }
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

fn parse_claude_file_hourly<Tz: TimeZone>(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
    tz: &Tz,
    catalog: &PricingCatalog,
) -> CachedFileGroups {
    let (messages, folder) = parse_claude_messages(path, home, temporary_directory);
    if messages.is_empty() {
        return CachedFileGroups::default();
    }
    let mut min_ts_ms: Option<i64> = None;
    let mut max_ts_ms: Option<i64> = None;
    let mut by_key: HashMap<GroupKey, UsageTotals> = HashMap::new();
    for message in messages {
        let ts_ms = message.timestamp.timestamp_millis();
        min_ts_ms = Some(min_ts_ms.map_or(ts_ms, |m| m.min(ts_ms)));
        max_ts_ms = Some(max_ts_ms.map_or(ts_ms, |m| m.max(ts_ms)));
        let start = bucket_start(message.timestamp, UsageGranularity::Hour, tz);
        for entry in message.entries {
            let model = if entry.model.is_empty() { message.model.clone() } else { entry.model };
            let totals = catalog.build_request_totals(
                &model,
                message.failed,
                entry.input_tokens,
                entry.output_tokens,
                entry.cache_read_tokens,
                entry.cache_write_5m_tokens,
                entry.cache_write_1h_tokens,
            );
            let key = GroupKey { start, model, folder: folder.clone() };
            by_key.entry(key).or_default().add(&totals);
        }
    }
    let groups = by_key
        .into_iter()
        .map(|(key, totals)| {
            CachedUsageGroup::from_group(&UsageGroup {
                start: key.start,
                provider: PROVIDER.to_owned(),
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
    let (messages, folder) = parse_claude_messages(path, home, temporary_directory);
    for message in messages {
        if since.is_some_and(|cutoff| message.timestamp < cutoff) {
            continue;
        }
        let start = bucket_start(message.timestamp, granularity, tz);
        for entry in message.entries {
            let model = if entry.model.is_empty() { message.model.clone() } else { entry.model };
            let totals = catalog.build_request_totals(
                &model,
                message.failed,
                entry.input_tokens,
                entry.output_tokens,
                entry.cache_read_tokens,
                entry.cache_write_5m_tokens,
                entry.cache_write_1h_tokens,
            );
            let key = (start, PROVIDER.to_owned(), model, AGENT.to_owned(), folder.clone());
            merged.entry(key).or_default().add(&totals);
        }
    }
}

fn parse_claude_messages(
    path: &Path,
    home: &Path,
    temporary_directory: &Path,
) -> (Vec<MessageUsage>, String) {
    let mut cwd: Option<String> = None;
    // Deduplicate streaming rows by message id while keeping deterministic order.
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut messages: Vec<MessageUsage> = Vec::new();
    let mut line_index = 0usize;

    read_jsonl_lines(path, |line| {
        line_index += 1;
        if cwd.is_some() && !contains_bytes(line, b"\"usage\"") {
            return;
        }
        let Some(record) = parse_object(line) else { return };
        if cwd.is_none()
            && let Some(found) = str_at(&record, "cwd").filter(|c| !c.is_empty())
        {
            cwd = Some(found.to_owned());
        }
        let Some(message) = obj_at(&record, "message") else { return };
        let Some(usage) = obj_at(message, "usage") else { return };
        let Some(timestamp) = date_from_value(record.get("timestamp")) else { return };

        let raw_model = str_at(message, "model")
            .filter(|m| !m.is_empty())
            .or_else(|| str_at(&record, "requestedModel").filter(|m| !m.is_empty()))
            .unwrap_or("claude");
        if raw_model == "<synthetic>" {
            return;
        }
        let model = short_model_name(raw_model);
        let failed = bool_true(&record, "isApiErrorMessage");
        let entries = extract_usage_entries(usage, &model);
        if entries.is_empty() {
            return;
        }

        let dedup_key = str_at(message, "id")
            .filter(|s| !s.is_empty())
            .or_else(|| str_at(&record, "requestId").filter(|s| !s.is_empty()))
            .or_else(|| str_at(&record, "uuid").filter(|s| !s.is_empty()))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("line-{line_index}"));

        let parsed = MessageUsage { timestamp, model, failed, entries };
        if let Some(&slot) = by_id.get(&dedup_key) {
            messages[slot] = parsed;
        } else {
            let slot = messages.len();
            by_id.insert(dedup_key, slot);
            messages.push(parsed);
        }
    });

    let cwd_path = cwd.map(PathBuf::from).unwrap_or_else(|| home.to_path_buf());
    let folder = folder_name::encode(&cwd_path, home, temporary_directory);
    (messages, folder)
}

fn extract_usage_entries(usage: &crate::json::Object, default_model: &str) -> Vec<UsageEntry> {
    let iterations = objects_at(usage, "iterations");
    if !iterations.is_empty() {
        let mut entries = Vec::with_capacity(iterations.len());
        for iter in iterations {
            let model = str_at(iter, "model")
                .filter(|m| !m.is_empty())
                .map(short_model_name)
                .unwrap_or_else(|| default_model.to_owned());
            if let Some(entry) = parse_single_usage(iter, model) {
                entries.push(entry);
            }
        }
        if !entries.is_empty() {
            return entries;
        }
    }
    parse_single_usage(usage, default_model.to_owned()).into_iter().collect()
}

fn parse_single_usage(obj: &crate::json::Object, model: String) -> Option<UsageEntry> {
    let input_tokens = token_count(obj.get("input_tokens"));
    let output_tokens = token_count(obj.get("output_tokens"));
    let cache_read_tokens = token_count(obj.get("cache_read_input_tokens"));
    let cache_write_total = token_count(obj.get("cache_creation_input_tokens"));
    let (mut cache_write_5m_tokens, cache_write_1h_tokens) = match obj_at(obj, "cache_creation") {
        Some(cc) => (
            token_count(cc.get("ephemeral_5m_input_tokens")),
            token_count(cc.get("ephemeral_1h_input_tokens")),
        ),
        None => (0, 0),
    };
    let itemized = cache_write_5m_tokens.saturating_add(cache_write_1h_tokens);
    if cache_write_total > itemized {
        cache_write_5m_tokens = cache_write_5m_tokens.saturating_add(cache_write_total - itemized);
    }
    if input_tokens == 0
        && output_tokens == 0
        && cache_read_tokens == 0
        && cache_write_5m_tokens == 0
        && cache_write_1h_tokens == 0
    {
        return None;
    }
    Some(UsageEntry {
        model,
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_5m_tokens,
        cache_write_1h_tokens,
    })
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
    fn claude_usage_deduplicates_streaming_rows_and_tracks_advisor_iterations() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let temp = root.path().join("tmp");
        let project = home.join("git/soprano");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&temp).unwrap();

        let session_dir = home.join(".claude/projects/-Users-demo-git-soprano");
        std::fs::create_dir_all(&session_dir).unwrap();
        let transcript = format!(
            concat!(
                // Streaming partial row for msg_1 (must be replaced by final row below)
                "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-10T10:00:00Z\",\"cwd\":\"{cwd}\",",
                "\"message\":{{\"id\":\"msg_1\",\"model\":\"claude-opus-5-5\",",
                "\"usage\":{{\"input_tokens\":2,\"output_tokens\":10,\"cache_read_input_tokens\":1000,\"cache_creation_input_tokens\":0}}}}}}\n",
                // Final row for msg_1 with advisor iteration
                "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-10T10:00:02Z\",\"cwd\":\"{cwd}\",",
                "\"message\":{{\"id\":\"msg_1\",\"model\":\"claude-opus-5-5\",",
                "\"usage\":{{\"input_tokens\":4,\"output_tokens\":500,\"cache_read_input_tokens\":200000,\"cache_creation_input_tokens\":1000,",
                "\"iterations\":[",
                "{{\"type\":\"message\",\"input_tokens\":4,\"output_tokens\":500,\"cache_read_input_tokens\":200000,\"cache_creation_input_tokens\":1000,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":1000}}}},",
                "{{\"type\":\"advisor_message\",\"model\":\"claude-fable-5-2\",\"input_tokens\":100000,\"output_tokens\":10000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0}}",
                "]}}}}}}\n",
                // Synthetic row must be ignored
                "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-10T10:05:00Z\",\"cwd\":\"{cwd}\",",
                "\"message\":{{\"id\":\"msg_syn\",\"model\":\"<synthetic>\",\"usage\":{{\"input_tokens\":999,\"output_tokens\":999}}}}}}\n"
            ),
            cwd = project.display()
        );
        std::fs::write(session_dir.join("sess-1.jsonl"), transcript).unwrap();

        let catalog = PricingCatalog::builtin();
        let groups = read_claude_groups(&home, &temp, None, None, UsageGranularity::Day, &zone(), &catalog);
        assert_eq!(groups.len(), 2);

        let opus = groups.iter().find(|g| g.model == "claude-opus-5-5").expect("opus");
        assert_eq!(
            (opus.provider.as_str(), opus.agent.as_str(), opus.folder.as_str()),
            ("anthropic", "claude-code", "-git-soprano")
        );
        assert_eq!(opus.totals.requests, 1);
        assert_eq!(opus.totals.input_tokens, 4);
        assert_eq!(opus.totals.output_tokens, 500);
        assert_eq!(opus.totals.cache_read_tokens, 200_000);
        assert_eq!(opus.totals.cache_write_tokens, 1_000);
        assert_eq!(opus.totals.unpriced_requests, 0);
        // 4*$4 + 500*$20 + 200k*$0.20 + 1k*$8 (1h) = 0.000016 + 0.01 + 0.04 + 0.008 = 0.058016
        assert!((opus.totals.cost() - 0.058016).abs() < 1e-9);
        assert!(opus.totals.cache_savings() > 0.70);

        let fable = groups.iter().find(|g| g.model == "claude-fable-5-2").expect("advisor");
        assert_eq!(fable.totals.requests, 1);
        assert_eq!(fable.totals.input_tokens, 100_000);
        assert_eq!(fable.totals.output_tokens, 10_000);
        // 100k*$8 + 10k*$40 = 0.8 + 0.4 = 1.2
        assert!((fable.totals.cost() - 1.2).abs() < 1e-9);
    }

    #[test]
    fn claude_usage_persisted_cache_hits_rolls_up_to_daily_and_invalidates_on_change() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let temp = root.path().join("tmp");
        let cache_db = root.path().join("usage-cache.db");
        let project = home.join("git/soprano");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&temp).unwrap();

        let session_dir = home.join(".claude/projects/-Users-demo-git-soprano");
        std::fs::create_dir_all(&session_dir).unwrap();
        let transcript_path = session_dir.join("sess-cache.jsonl");
        let line1 = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-10T10:15:00Z\",\"cwd\":\"{cwd}\",\"message\":{{\"id\":\"m1\",\"model\":\"claude-opus-5-5\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":200}}}}}}\n",
            cwd = project.display()
        );
        let line2 = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-10T11:20:00Z\",\"cwd\":\"{cwd}\",\"message\":{{\"id\":\"m2\",\"model\":\"claude-opus-5-5\",\"usage\":{{\"input_tokens\":2000,\"output_tokens\":300}}}}}}\n",
            cwd = project.display()
        );
        std::fs::write(&transcript_path, format!("{line1}{line2}")).unwrap();

        let catalog = PricingCatalog::builtin();
        // Cold pass populates hourly cache on disk.
        let hourly = read_claude_groups_cached(
            &home,
            &temp,
            None,
            None,
            UsageGranularity::Hour,
            &zone(),
            &catalog,
            Some(&cache_db),
        );
        assert_eq!(hourly.len(), 2);
        assert!(cache_db.is_file());

        // Warm pass with Day granularity rolls up cached hourly buckets into 1 daily group.
        let daily = read_claude_groups_cached(
            &home,
            &temp,
            None,
            None,
            UsageGranularity::Day,
            &zone(),
            &catalog,
            Some(&cache_db),
        );
        assert_eq!(daily.len(), 1);
        assert_eq!(daily[0].totals.requests, 2);
        assert_eq!(daily[0].totals.input_tokens, 3_000);
        assert_eq!(daily[0].totals.output_tokens, 500);

        // Appending a third message changes file size/mtime and invalidates the cached file.
        let line3 = format!(
            "{{\"type\":\"assistant\",\"timestamp\":\"2026-12-10T12:05:00Z\",\"cwd\":\"{cwd}\",\"message\":{{\"id\":\"m3\",\"model\":\"claude-opus-5-5\",\"usage\":{{\"input_tokens\":500,\"output_tokens\":100}}}}}}\n",
            cwd = project.display()
        );
        std::fs::write(&transcript_path, format!("{line1}{line2}{line3}")).unwrap();
        let updated = read_claude_groups_cached(
            &home,
            &temp,
            None,
            None,
            UsageGranularity::Day,
            &zone(),
            &catalog,
            Some(&cache_db),
        );
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].totals.requests, 3);
        assert_eq!(updated[0].totals.input_tokens, 3_500);

        // Removing the file clears its cache row and yields empty groups.
        std::fs::remove_file(&transcript_path).unwrap();
        let empty = read_claude_groups_cached(
            &home,
            &temp,
            None,
            None,
            UsageGranularity::Day,
            &zone(),
            &catalog,
            Some(&cache_db),
        );
        assert!(empty.is_empty());
    }
}
