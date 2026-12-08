//! soprano-accounts: read-only usage tracking for the single default login of
//! Claude Code, the Codex CLI, and the Antigravity CLI (`agy`).
//!
//! - `AccountsController`: reads each tool's default login and polls its usage
//!   in the background, publishing `AccountsSnapshot`s to observers.
//! - `presentation`: the status bar's usage segment and the usage card popover,
//!   as plain data.

mod agy;
mod claude;
mod codex;
mod controller;
pub mod files;
pub mod models;
mod paths;
pub mod presentation;
mod secrets;
#[cfg(test)]
mod test_support;
pub mod usage_api;

pub use agy::{LIVE_ACCOUNT as AGY_LIVE_ACCOUNT, LIVE_SERVICE as AGY_LIVE_SERVICE};
pub use claude::{LIVE_SERVICE, keychain_user};
pub use codex::CodexAuth;
pub use controller::{
    AccountsController, MINIMUM_REFRESH_INTERVAL_SECONDS, POLL_INTERVAL_SECONDS, SnapshotObserver,
};
pub use files::AccountFileError;
pub use models::{
    AccountIdentity, AccountProvider, AccountRow, AccountUsage, AccountsSnapshot, Timestamp, UsageSeverity,
    UsageWindow, usage_format,
};
pub use paths::AccountPaths;
pub use presentation::AccountsSource;
#[cfg(not(target_os = "macos"))]
pub use secrets::KeyringStore;
pub use secrets::{SecretStore, SecretStoreError};
pub use usage_api::{UsageApiError, UsageCredential};

/// `Timestamp` is `chrono::DateTime<chrono::Utc>`; hosts pass `chrono::Utc::now()`.
pub use chrono;
