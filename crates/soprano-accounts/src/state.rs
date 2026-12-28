//! Where account data lives, and the bookkeeping Soprano persists about it.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use soprano_platform::{AppIdentity, StateStore, paths};

use crate::models::{AccountIdentity, AccountProvider, AccountUsage, Timestamp};

/// Where account data lives on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPaths {
    /// The user's home: Claude Code and the Codex CLI keep their own login under it.
    pub home: PathBuf,
    /// Soprano's account data: managed Codex homes.
    pub support_directory: PathBuf,
}

impl AccountPaths {
    pub fn new(home: impl Into<PathBuf>, support_directory: impl Into<PathBuf>) -> Self {
        Self { home: home.into(), support_directory: support_directory.into() }
    }

    /// The running app's paths. Dev and installed builds have their own data
    /// folders, so neither one touches the other's managed homes.
    pub fn live() -> Self {
        Self::new(paths::home_dir(), paths::data_dir(&AppIdentity::current()))
    }

    pub fn claude_config_directory(&self) -> PathBuf {
        self.home.join(".claude")
    }

    /// Claude Code's global config, which carries the signed-in `oauthAccount`.
    pub fn claude_global_config_file(&self) -> PathBuf {
        self.home.join(".claude.json")
    }

    /// The plaintext login Claude Code keeps where there is no Keychain
    /// (Linux, Windows) and falls back to on a Mac.
    pub fn claude_credentials_file(&self) -> PathBuf {
        self.claude_config_directory().join(".credentials.json")
    }

    pub fn codex_default_home(&self) -> PathBuf {
        self.home.join(".codex")
    }

    pub fn codex_accounts_directory(&self) -> PathBuf {
        self.support_directory.join("codex-accounts")
    }

    /// Marker file `agy` creates while its active login lives in the
    /// `antigravity-unified` keyring slot instead of the legacy `antigravity` slot.
    pub fn agy_unified_session_flag(&self) -> PathBuf {
        self.home.join(".gemini").join("antigravity-unified-session")
    }
}

/// Dates as the Swift app's `JSONEncoder` wrote them: seconds since
/// 2001-01-01 UTC, so existing persisted records keep their dates.
pub(crate) mod reference_date {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    use crate::models::{Timestamp, seconds_since_epoch, timestamp_from_seconds};

    /// 2001-01-01T00:00:00Z in seconds since 1970.
    const REFERENCE_DATE: f64 = 978_307_200.0;

    pub fn serialize<S: Serializer>(date: &Timestamp, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_f64(seconds_since_epoch(date) - REFERENCE_DATE)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Timestamp, D::Error> {
        let seconds = f64::deserialize(deserializer)?;
        timestamp_from_seconds(seconds + REFERENCE_DATE).ok_or_else(|| D::Error::custom("date out of range"))
    }
}

/// A login Soprano manages for Claude Code, Codex CLI, or Antigravity CLI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedAccountRecord {
    pub id: String,
    pub identity: AccountIdentity,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(with = "reference_date")]
    pub created_at: Timestamp,
    #[serde(with = "reference_date")]
    pub last_authenticated_at: Timestamp,
}

/// One provider's managed logins and which of them is active.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ManagedAccountsState {
    pub accounts: Vec<ManagedAccountRecord>,
    /// None: the provider uses its own login ("System default").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_account_id: Option<String>,
    /// Who the provider's own login belonged to when Soprano last switched away
    /// from it, so the System default row can still name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_default: Option<ManagedAccountRecord>,
}

impl ManagedAccountsState {
    pub fn active_account(&self) -> Option<&ManagedAccountRecord> {
        let id = self.active_account_id.as_deref()?;
        self.accounts.iter().find(|record| record.id == id)
    }
}

/// The bookkeeping Soprano keeps for LLM provider logins (never the secrets):
/// Claude Code and Antigravity secrets live in the OS secret store, Codex logins
/// live in their managed homes.
///
/// Every key is optional when decoding, so payloads written by older versions
/// (including removed keys like `ompPreferred`) still load cleanly.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AccountState {
    pub claude_code: ManagedAccountsState,
    #[serde(rename = "codexCLI")]
    pub codex_cli: ManagedAccountsState,
    #[serde(rename = "agyCLI", default)]
    pub agy_cli: ManagedAccountsState,
    /// Last successful usage snapshot per `(provider, identity_key)` so restarts
    /// keep showing recent usage while refreshing or during provider rate-limits.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cached_usage: BTreeMap<String, AccountUsage>,
    /// Active provider rate-limit deadlines per `(provider, identity_key)` so
    /// restarts don't immediately re-hit a rate-limited endpoint.
    #[serde(
        default,
        skip_serializing_if = "BTreeMap::is_empty",
        with = "crate::models::timestamp_serde::map"
    )]
    pub rate_limited_until: BTreeMap<String, Timestamp>,
}

pub(crate) fn persisted_usage_key(provider: AccountProvider, identity_key: &str) -> String {
    format!("{}|{identity_key}", provider.raw_value())
}

pub(crate) fn parse_persisted_usage_key(key: &str) -> Option<(AccountProvider, String)> {
    let (provider_raw, identity_key) = key.split_once('|')?;
    let provider = match provider_raw {
        "claude" => AccountProvider::Claude,
        "codex" => AccountProvider::Codex,
        "antigravity" => AccountProvider::Antigravity,
        _ => return None,
    };
    Some((provider, identity_key.to_owned()))
}

/// Persists `AccountState` in the app's `StateStore` under `soprano-accounts`,
/// like the rest of Soprano's app state. Clones share one state.
#[derive(Clone)]
pub struct AccountStateStore {
    store: StateStore,
    state: Arc<Mutex<AccountState>>,
}

impl AccountStateStore {
    pub const KEY: &'static str = "soprano-accounts";

    /// Loads the saved state; a missing or unreadable payload starts empty.
    pub fn new(store: StateStore) -> Self {
        let state = store.get::<AccountState>(Self::KEY).unwrap_or_default();
        Self { store, state: Arc::new(Mutex::new(state)) }
    }

    pub fn state(&self) -> AccountState {
        self.lock().clone()
    }

    /// Applies `change` and saves the result when it differs.
    pub fn update(&self, change: impl FnOnce(&mut AccountState)) {
        let mut state = self.lock();
        let mut next = state.clone();
        change(&mut next);
        if next == *state {
            return;
        }
        self.store.set(Self::KEY, &next);
        *state = next;
    }

    fn lock(&self) -> MutexGuard<'_, AccountState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_account_state_with_legacy_fields_still_loads() {
        let store = StateStore::in_memory();
        let older: serde_json::Value = serde_json::from_str(
            r#"{"claudeCode":{"accounts":[],"activeAccountId":null,"automatic":true},"codexCLI":{"activeAccountId":"c1"},"ompPreferred":{"anthropic":{"email":"a@b.c"}}}"#,
        )
        .unwrap();
        store.set_raw("soprano-accounts", older);

        let accounts = AccountStateStore::new(store);

        let state = accounts.state();
        assert_eq!(state.codex_cli.active_account_id.as_deref(), Some("c1"));
        assert!(state.codex_cli.accounts.is_empty());
    }

    #[test]
    fn records_keep_reference_date_timestamps() {
        let store = StateStore::in_memory();
        let swift: serde_json::Value = serde_json::from_str(
            r#"{"claudeCode":{"accounts":[{"id":"x","identity":{"email":"x@team.dev","organizationId":"org-x"},
                "createdAt":0,"lastAuthenticatedAt":86400.5}],"activeAccountId":"x"}}"#,
        )
        .unwrap();
        store.set_raw("soprano-accounts", swift);

        let accounts = AccountStateStore::new(store.clone());
        let state = accounts.state();
        let record = &state.claude_code.accounts[0];
        assert_eq!(record.created_at.to_rfc3339(), "2001-01-01T00:00:00+00:00");
        assert_eq!(record.identity, AccountIdentity::new("x@team.dev", Some("org-x".into())));

        accounts.update(|state| state.codex_cli.active_account_id = Some("c".into()));
        let saved = store.get_raw("soprano-accounts").unwrap();
        assert_eq!(saved["claudeCode"]["accounts"][0]["lastAuthenticatedAt"], 86400.5);
        assert_eq!(saved["codexCLI"]["activeAccountId"], "c");
    }

    #[test]
    fn an_unchanged_update_does_not_write() {
        let store = StateStore::in_memory();
        let accounts = AccountStateStore::new(store.clone());
        accounts.update(|_| {});
        assert!(!store.contains("soprano-accounts"));
    }
}
