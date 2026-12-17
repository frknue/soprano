//! soprano-accounts: multi-account management and rate-limit usage tracking
//! for the three LLM providers (Claude Code, Codex CLI, and Antigravity CLI).
//!
//! - `AccountsController`: manages accounts, sign-ins, switching, removal, and
//!   usage polling on background threads, publishing `AccountsSnapshot`s.
//! - `presentation`: the status bar's usage segment, the one-click switcher
//!   usage popover, and Settings ▸ Accounts as plain data.
//! - `AccountLaunchState`: `CODEX_HOME` for new Codex panes and chats.

mod agy;
mod claude;
mod codex;
mod controller;
mod error;
pub mod files;
mod launch;
pub mod models;
pub mod presentation;
mod secrets;
mod state;
#[cfg(test)]
mod test_support;
pub mod usage_api;

pub use agy::{
    LIVE_ACCOUNT as AGY_LIVE_ACCOUNT, LIVE_SERVICE as AGY_LIVE_SERVICE,
    LIVE_UNIFIED_ACCOUNT as AGY_LIVE_UNIFIED_ACCOUNT, MANAGED_SERVICE as AGY_MANAGED_SERVICE,
};
pub use claude::{LIVE_SERVICE, MANAGED_SERVICE, keychain_user, scoped_service};
pub use codex::{CODEX_HOME_ROW_ID, CodexAuth, CodexHomeLinker};
pub use controller::{
    AccountsController, MINIMUM_REFRESH_INTERVAL_SECONDS, POLL_INTERVAL_SECONDS, SnapshotObserver,
    SwitchObserver,
};
pub use error::{AccountError, AccountResult, AgyAccountError, ClaudeAccountError, CodexAccountError};
pub use files::AccountFileError;
pub use launch::{AccountLaunchState, Adjustments};
pub use models::{
    AccountIdentity, AccountList, AccountProvider, AccountRow, AccountUsage, AccountsSnapshot, PendingLogin,
    Timestamp, UsageSeverity, UsageWindow, usage_format,
};
pub use presentation::AccountsSource;
#[cfg(not(target_os = "macos"))]
pub use secrets::KeyringStore;
pub use secrets::{SecretStore, SecretStoreError};
pub use soprano_launch::command_runner::CommandError;
pub use state::{AccountPaths, AccountState, AccountStateStore, ManagedAccountRecord, ManagedAccountsState};
pub use usage_api::{UsageApiError, UsageCredential};

/// `Timestamp` is `chrono::DateTime<chrono::Utc>`; hosts pass `chrono::Utc::now()`.
pub use chrono;
