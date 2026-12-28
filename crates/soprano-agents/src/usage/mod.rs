//! The usage history for the statistics board across Claude Code, Codex, Antigravity, omp,
//! OpenCode, and Hermes: the periods and their chart buckets, the summed totals, the per-model /
//! folder / agent breakdowns, the API pricing catalog, and the per-CLI readers. No formatting and
//! no UI; the board turns a [`UsageSummary`] into numbers and bars.

mod agy;
mod cache;
mod claude;
mod codex;
pub mod folder_name;
mod hermes;
mod omp;
mod opencode;
pub mod pricing;
mod statistics;
mod summary;

pub use agy::{AgyUsageStatistics, CombinedUsageStatistics};
pub use claude::ClaudeCodeUsageStatistics;
pub use codex::CodexUsageStatistics;
pub use hermes::HermesUsageStatistics;
pub use omp::OmpUsageStatistics;
pub use opencode::OpenCodeUsageStatistics;
pub use pricing::{ModelPricing, PricingCatalog, TokenRates};
pub use statistics::{
    UsageBucketUnit, UsageDate, UsageGranularity, UsageGroup, UsageMetric, UsagePart, UsagePeriod,
    UsageStatisticsError, UsageStatisticsService, UsageTotals,
};
pub use summary::{UsageBucket, UsageHistory, UsageModelKey, UsageRow, UsageSummary, usage_history};
