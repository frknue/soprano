//! Persisted per-file `(size, mtime_ms)` hourly bucket cache for JSONL-backed usage statistics
//! (`ClaudeCodeUsageStatistics`, `CodexUsageStatistics`, `AgyUsageStatistics`).
//!
//! Mirrors `AgentSessionIndex`'s SQLite cache pattern: each transcript file is parsed once at
//! hourly granularity and stored keyed by `(provider, path, size, modified_ms, tz_key)`. Reopening
//! Statistics or switching between 24h / 7d / 30d / 90d / All reuses cached hourly buckets (rolling
//! them up to daily buckets when `UsageGranularity::Day` is requested) and only parses newly
//! created or modified `.jsonl` files.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use chrono::{DateTime, NaiveDate, Offset, TimeZone};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};

use super::agy::bucket_start;
use super::statistics::{UsageDate, UsageGranularity, UsageGroup, UsageTotals, hour_start};

const CACHE_SCHEMA_VERSION: i64 = 1;

/// Returns the default persisted usage cache path in Soprano's data directory.
/// Disabled by default under `cfg!(test)` so unit tests never touch the user's real data dir.
pub(super) fn default_usage_cache_path() -> Option<PathBuf> {
    if cfg!(test) {
        return None;
    }
    Some(
        soprano_platform::paths::data_dir(&soprano_platform::AppIdentity::current())
            .join("usage-statistics-cache.db"),
    )
}

/// Returns `(size, modified_ms)` for a regular file.
pub(super) fn file_stamp(path: &Path) -> Option<(u64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let modified_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    Some((meta.len(), modified_ms))
}

/// Fast substring search in a byte slice.
pub(super) fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let Some((&first, rest)) = needle.split_first() else {
        return true;
    };
    if needle.len() > haystack.len() {
        return false;
    }
    let limit = haystack.len() - needle.len();
    let mut i = 0;
    while i <= limit {
        if haystack[i] == first && &haystack[i + 1..i + needle.len()] == rest {
            return true;
        }
        i += 1;
    }
    false
}

/// Computes a cache key capturing timezone offset rules + folder-encoding roots so cached buckets
/// are never reused across different timezones or home directories.
pub(super) fn tz_cache_key<Tz: TimeZone>(tz: &Tz, home: &Path, temporary_directory: &Path) -> String {
    let winter = NaiveDate::from_ymd_opt(2026, 1, 15).unwrap().and_hms_opt(12, 0, 0).unwrap();
    let summer = NaiveDate::from_ymd_opt(2026, 7, 15).unwrap().and_hms_opt(12, 0, 0).unwrap();
    let w_off = tz.offset_from_utc_datetime(&winter).fix().local_minus_utc();
    let s_off = tz.offset_from_utc_datetime(&summer).fix().local_minus_utc();
    format!("{w_off}:{s_off}|{}|{}", home.display(), temporary_directory.display())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CachedUsageGroup {
    pub start_ms: i64,
    pub provider: String,
    pub model: String,
    pub agent: String,
    pub folder: String,
    pub requests: u64,
    pub failed_requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub input_cost: f64,
    pub output_cost: f64,
    pub cache_read_cost: f64,
    pub cache_write_cost: f64,
    pub unpriced_requests: u64,
    pub cached_prompt_cost: f64,
    pub uncached_prompt_cost: f64,
}

impl CachedUsageGroup {
    pub(super) fn from_group(group: &UsageGroup) -> Self {
        let t = &group.totals;
        Self {
            start_ms: group.start.timestamp_millis(),
            provider: group.provider.clone(),
            model: group.model.clone(),
            agent: group.agent.clone(),
            folder: group.folder.clone(),
            requests: t.requests,
            failed_requests: t.failed_requests,
            input_tokens: t.input_tokens,
            output_tokens: t.output_tokens,
            cache_read_tokens: t.cache_read_tokens,
            cache_write_tokens: t.cache_write_tokens,
            input_cost: t.input_cost,
            output_cost: t.output_cost,
            cache_read_cost: t.cache_read_cost,
            cache_write_cost: t.cache_write_cost,
            unpriced_requests: t.unpriced_requests,
            cached_prompt_cost: t.cached_prompt_cost,
            uncached_prompt_cost: t.uncached_prompt_cost,
        }
    }

    pub(super) fn totals(&self) -> UsageTotals {
        UsageTotals {
            requests: self.requests,
            failed_requests: self.failed_requests,
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_tokens,
            cache_write_tokens: self.cache_write_tokens,
            input_cost: self.input_cost,
            output_cost: self.output_cost,
            cache_read_cost: self.cache_read_cost,
            cache_write_cost: self.cache_write_cost,
            unpriced_requests: self.unpriced_requests,
            cached_prompt_cost: self.cached_prompt_cost,
            uncached_prompt_cost: self.uncached_prompt_cost,
        }
    }
}

/// Pre-aggregated hourly buckets for a single transcript file.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct CachedFileGroups {
    pub min_ts_ms: Option<i64>,
    pub max_ts_ms: Option<i64>,
    pub groups: Vec<CachedUsageGroup>,
}

/// Whether cached hourly buckets produce exact results for `since` without re-parsing the file.
/// Returns `false` only for the rare file whose buckets straddle a non-hour-aligned `since` cutoff.
pub(super) fn can_use_cached_for_since<Tz: TimeZone>(
    cached: &CachedFileGroups,
    since: Option<UsageDate>,
    tz: &Tz,
) -> bool {
    let Some(cutoff) = since else {
        return true;
    };
    if cached.max_ts_ms.is_none_or(|max| max < cutoff.timestamp_millis()) {
        return true;
    }
    let cutoff_hour = hour_start(cutoff, tz);
    if cutoff == cutoff_hour {
        return true;
    }
    let boundary_ms = cutoff_hour.timestamp_millis();
    !cached.groups.iter().any(|g| g.start_ms == boundary_ms)
}

pub(super) type MergedGroupKey = (UsageDate, String, String, String, String);

/// Merges a cached file's hourly buckets into `merged`, rolling up to `UsageGranularity::Day`
/// when requested.
pub(super) fn merge_cached_groups<Tz: TimeZone>(
    cached: &CachedFileGroups,
    since: Option<UsageDate>,
    granularity: UsageGranularity,
    tz: &Tz,
    merged: &mut HashMap<MergedGroupKey, UsageTotals>,
) {
    if let Some(cutoff) = since
        && cached.max_ts_ms.is_none_or(|max| max < cutoff.timestamp_millis())
    {
        return;
    }
    for group in &cached.groups {
        let Some(hour) = DateTime::from_timestamp_millis(group.start_ms) else { continue };
        if since.is_some_and(|cutoff| hour < cutoff) {
            continue;
        }
        let start = match granularity {
            UsageGranularity::Hour => hour,
            UsageGranularity::Day => bucket_start(hour, UsageGranularity::Day, tz),
        };
        let key =
            (start, group.provider.clone(), group.model.clone(), group.agent.clone(), group.folder.clone());
        merged.entry(key).or_default().add(&group.totals());
    }
}

pub(super) fn finish_merged(merged: HashMap<MergedGroupKey, UsageTotals>) -> Vec<UsageGroup> {
    merged
        .into_iter()
        .map(|((start, provider, model, agent, folder), totals)| UsageGroup {
            start,
            provider,
            model,
            agent,
            folder,
            totals,
        })
        .collect()
}

struct CachedEntry {
    size: u64,
    modified_ms: i64,
    data: CachedFileGroups,
}

/// SQLite-backed per-file usage cache for one provider read pass.
pub(super) struct UsageFileCache {
    cache_path: Option<PathBuf>,
    provider: String,
    tz_key: String,
    entries: HashMap<PathBuf, CachedEntry>,
    dirty: HashSet<PathBuf>,
}

impl UsageFileCache {
    pub(super) fn load(cache_path: Option<&Path>, provider: &str, tz_key: String) -> Self {
        let mut cache = Self {
            cache_path: cache_path.map(Path::to_path_buf),
            provider: provider.to_owned(),
            tz_key,
            entries: HashMap::new(),
            dirty: HashSet::new(),
        };
        cache.load_from_disk();
        cache
    }

    pub(super) fn get(&self, path: &Path, size: u64, modified_ms: i64) -> Option<&CachedFileGroups> {
        let entry = self.entries.get(path)?;
        (entry.size == size && entry.modified_ms == modified_ms).then_some(&entry.data)
    }

    pub(super) fn insert(&mut self, path: PathBuf, size: u64, modified_ms: i64, data: CachedFileGroups) {
        self.dirty.insert(path.clone());
        self.entries.insert(path, CachedEntry { size, modified_ms, data });
    }

    pub(super) fn save(&mut self, active_paths: &HashSet<PathBuf>) {
        if self.cache_path.is_none() {
            return;
        }
        let mut removed = Vec::new();
        self.entries.retain(|path, _| {
            if active_paths.contains(path) {
                true
            } else {
                removed.push(path.clone());
                false
            }
        });
        if self.dirty.is_empty() && removed.is_empty() {
            return;
        }
        let Some(mut db) = self.open_db() else { return };
        let Ok(tx) = db.transaction() else { return };
        {
            if let Ok(mut del) = tx.prepare("DELETE FROM usage_file_cache WHERE provider = ?1 AND path = ?2")
            {
                for path in &removed {
                    let _ = del.execute(params![&self.provider, path.to_string_lossy().as_ref()]);
                }
            }
            if let Ok(mut upsert) = tx.prepare(
                "INSERT INTO usage_file_cache (provider, path, schema_version, size, modified_ms, tz_key, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(provider, path) DO UPDATE SET
                     schema_version = excluded.schema_version,
                     size = excluded.size,
                     modified_ms = excluded.modified_ms,
                     tz_key = excluded.tz_key,
                     payload = excluded.payload",
            ) {
                for path in &self.dirty {
                    let Some(entry) = self.entries.get(path) else { continue };
                    let Ok(payload) = serde_json::to_string(&entry.data) else { continue };
                    let _ = upsert.execute(params![
                        &self.provider,
                        path.to_string_lossy().as_ref(),
                        CACHE_SCHEMA_VERSION,
                        entry.size as i64,
                        entry.modified_ms,
                        &self.tz_key,
                        payload,
                    ]);
                }
            }
        }
        let _ = tx.commit();
        self.dirty.clear();
    }

    fn open_db(&self) -> Option<Connection> {
        let path = self.cache_path.as_ref()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let _ = db.busy_timeout(Duration::from_millis(2_000));
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS usage_file_cache (
                 provider TEXT NOT NULL,
                 path TEXT NOT NULL,
                 schema_version INTEGER NOT NULL,
                 size INTEGER NOT NULL,
                 modified_ms INTEGER NOT NULL,
                 tz_key TEXT NOT NULL,
                 payload TEXT NOT NULL,
                 PRIMARY KEY (provider, path)
             );",
        )
        .ok()?;
        Some(db)
    }

    fn load_from_disk(&mut self) {
        let Some(db) = self.open_db() else { return };
        let Ok(mut stmt) = db.prepare(
            "SELECT path, size, modified_ms, payload FROM usage_file_cache
             WHERE provider = ?1 AND schema_version = ?2 AND tz_key = ?3",
        ) else {
            return;
        };
        let Ok(rows) = stmt.query_map(params![&self.provider, CACHE_SCHEMA_VERSION, &self.tz_key], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        }) else {
            return;
        };
        for (path, size, modified_ms, payload) in rows.flatten() {
            let Ok(size) = u64::try_from(size) else { continue };
            let Ok(data) = serde_json::from_str::<CachedFileGroups>(&payload) else { continue };
            self.entries.insert(PathBuf::from(path), CachedEntry { size, modified_ms, data });
        }
    }
}
