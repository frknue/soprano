//! Claude Code logins: several stored by Soprano, one in use for the whole
//! machine.
//!
//! Claude Code reads its login from the Keychain item `Claude Code-credentials`
//! (filed under the user name) on a Mac, and from `~/.claude/.credentials.json`
//! on Linux and Windows (and on a Mac without a usable Keychain); it names the
//! account in `oauthAccount` in `~/.claude.json`. Switching writes the chosen
//! login's `claudeAiOauth` into that store — keeping MCP tokens and anything
//! else stored beside it — and its `oauthAccount` into `~/.claude.json`.
//! Running sessions pick the new login up on their next credential read.
//!
//! The login Claude Code had before Soprano first switched it is saved as the
//! System default and put back when that row is chosen. Claude Code refreshes
//! (and so rotates) tokens on its own; before every switch Soprano copies the
//! live tokens back to the account they belong to, proven by `oauthAccount` or
//! by asking Anthropic whose token it is.
//!
//! Soprano's own copies of the logins live in the OS secret store (service
//! `Soprano Claude Code Accounts`, one item per account plus the System
//! default).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use chrono::Utc;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

use crate::codex::create_private_directory;
use crate::error::{AccountResult, ClaudeAccountError};
use crate::files::{self, JsonObject, json_object, json_object_at, json_string};
use crate::models::{
    AccountIdentity, AccountList, AccountProvider, AccountRow, PROBLEM_SESSION_EXPIRED, PROBLEM_SIGNED_OUT,
    Timestamp, timestamp_from_seconds,
};
use crate::secrets::SecretStore;
use crate::state::{AccountPaths, AccountStateStore, ManagedAccountRecord, ManagedAccountsState};
use crate::usage_api::{RefreshedToken, UsageApiError, UsageCredential, UsageCredentialsBatch, number};
use soprano_launch::command_runner::{CancelToken, CommandRunner, LineHandler, RunOptions, first_url};

/// Soprano's secret-store service: one item per saved Claude account.
pub const MANAGED_SERVICE: &str = "Soprano Claude Code Accounts";
/// Claude Code's own Keychain item (macOS).
pub const LIVE_SERVICE: &str = "Claude Code-credentials";
const LEGACY_DEFAULT_SLOT: &str = "system-default";

/// Asks Anthropic who an access token belongs to.
pub(crate) type ProfileLookup = Arc<dyn Fn(&str) -> Option<AccountIdentity> + Send + Sync>;

/// Exchanges a Claude refresh token (and optional granted scopes) for a fresh access token.
pub(crate) type ClaudeTokenRefresher =
    Arc<dyn Fn(&str, &[String]) -> Result<RefreshedToken, UsageApiError> + Send + Sync>;

pub(crate) struct ClaudeCodeAccountManager {
    store: AccountStateStore,
    /// Where Claude Code keeps its login besides the plaintext file: the
    /// Keychain (macOS); nil where Claude Code only uses the file.
    live_keychain: Option<Arc<dyn SecretStore>>,
    /// Soprano's stored logins.
    managed: Arc<dyn SecretStore>,
    runner: CommandRunner,
    paths: AccountPaths,
    profile: ProfileLookup,
    refresh_token: ClaudeTokenRefresher,
    keychain_user: String,
    /// Legacy slot migration and deduplication runs at most once per manager instance.
    migrated: AtomicBool,
    /// Every read-back and switch runs alone: two interleaved could write one
    /// account's tokens into another's slot.
    queue: Mutex<()>,
}

/// Credentials already read during [`ClaudeCodeAccountManager::list_with_credentials`] so
/// usage resolution reuses them without re-reading the Keychain or credential files.
#[derive(Default)]
pub(crate) struct ClaudeCredentialsSnapshot {
    live: Option<LiveLogin>,
    state: ManagedAccountsState,
    stored: HashMap<String, StoredLogin>,
}

/// What Claude Code is signed in with now. `blob` is the whole credential
/// item, so a switch can keep everything but `claudeAiOauth`;
/// `keychain_secret` is that item as stored, nil when there is none.
struct LiveLogin {
    blob: JsonObject,
    oauth_account: Option<JsonObject>,
    keychain_secret: Option<String>,
}

impl LiveLogin {
    fn oauth(&self) -> Option<&JsonObject> {
        files::object(Some(&self.blob), "claudeAiOauth")
    }
}

struct StoredLogin {
    oauth: Option<JsonObject>,
    oauth_account: Option<JsonObject>,
}

struct CapturedLogin {
    oauth: JsonObject,
    oauth_account: JsonObject,
    identity: AccountIdentity,
    organization_name: Option<String>,
    plan: Option<String>,
}

static VALID_KEYCHAIN_USER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[a-zA-Z0-9._-]+$").expect("valid pattern"));

/// The Keychain account Claude Code files its item under: `$USER`, else the
/// account's name (Swift's `NSUserName()`), or a fixed fallback for names it
/// rejects (SSO user names with "@").
///
/// Without the account-name fallback a session missing `$USER` would look up
/// the wrong item, find no login, take Claude Code for signed out and
/// overwrite the saved System default (review #5).
pub fn keychain_user() -> String {
    keychain_user_from(std::env::var("USER").ok(), account_user_name)
}

fn keychain_user_from(user: Option<String>, account_name: impl FnOnce() -> Option<String>) -> String {
    let user = user.or_else(account_name).unwrap_or_default();
    if VALID_KEYCHAIN_USER.is_match(&user) { user } else { "claude-code-user".into() }
}

/// The login name of the account this process runs as.
#[cfg(unix)]
fn account_user_name() -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: an all-zero `passwd` is a valid out-parameter; `getpwuid_r` writes only into
    // `entry` and `buffer`, whose length it is given, and `pw_name` then points into `buffer`.
    unsafe {
        let mut entry: libc::passwd = std::mem::zeroed();
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        let status =
            libc::getpwuid_r(libc::getuid(), &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found);
        if status != 0 || found.is_null() || entry.pw_name.is_null() {
            return None;
        }
        Some(std::ffi::CStr::from_ptr(entry.pw_name).to_string_lossy().into_owned())
    }
}

#[cfg(not(unix))]
fn account_user_name() -> Option<String> {
    std::env::var("USERNAME").ok()
}

/// The item Claude Code 2.1+ uses when `CLAUDE_CONFIG_DIR` points at
/// `config_directory`: the service suffixed with sha256(NFC(path))[0..<8].
pub fn scoped_service(config_directory: &str) -> String {
    let normalized: String = config_directory.nfc().collect();
    let digest = Sha256::digest(normalized.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{LIVE_SERVICE}-{}", &hex[..8])
}

impl ClaudeCodeAccountManager {
    pub fn new(
        store: AccountStateStore,
        live_keychain: Option<Arc<dyn SecretStore>>,
        managed: Arc<dyn SecretStore>,
        runner: CommandRunner,
        paths: AccountPaths,
        profile: ProfileLookup,
    ) -> Self {
        Self {
            store,
            live_keychain,
            managed,
            runner,
            paths,
            profile,
            refresh_token: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
            keychain_user: keychain_user(),
            migrated: AtomicBool::new(false),
            queue: Mutex::new(()),
        }
    }

    pub fn with_token_refresher(mut self, refresh_token: ClaudeTokenRefresher) -> Self {
        self.refresh_token = refresh_token;
        self
    }

    fn serial(&self) -> MutexGuard<'_, ()> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn state(&self) -> ManagedAccountsState {
        self.store.state().claude_code
    }

    fn update(&self, change: impl FnOnce(&mut ManagedAccountsState)) {
        self.store.update(|state| change(&mut state.claude_code));
    }

    fn credentials_file(&self) -> PathBuf {
        self.paths.claude_credentials_file()
    }

    // MARK: - Listing

    #[cfg(test)]
    pub fn list(&self) -> AccountList {
        self.list_with_credentials().0
    }

    /// Reads the live login and each managed slot at most once, returning both the UI rows
    /// and a credential snapshot for [`Self::resolve_usage_credentials`].
    pub(crate) fn list_with_credentials(&self) -> (AccountList, ClaudeCredentialsSnapshot) {
        let _serial = self.serial();
        let mut list = AccountList::new(AccountProvider::Claude);
        let _ = self.migrate_legacy_default_and_dedupe();
        let mut synced = None;
        let live = match self.read_live() {
            Ok(live) => {
                synced = self.sync_live(&live).ok().flatten();
                Some(live)
            }
            Err(error) => {
                list.unavailable_reason = Some(error.to_string());
                None
            }
        };
        let state = self.state();
        let now = Utc::now();
        let mut stored_map = HashMap::with_capacity(state.accounts.len());
        list.accounts = state
            .accounts
            .iter()
            .map(|record| {
                let stored = if synced.as_ref().is_some_and(|(id, _)| id == &record.id) {
                    synced.take().map(|(_, login)| login)
                } else {
                    self.read_stored(&record.id).ok().flatten()
                };
                let problem = stored_oauth_problem(stored.as_ref().and_then(|s| s.oauth.as_ref()), &now);
                if let Some(login) = stored {
                    stored_map.insert(record.id.clone(), login);
                }
                AccountRow {
                    id: record.id.clone(),
                    identity: record.identity.clone(),
                    organization_name: record.organization_name.clone(),
                    plan: record.plan.clone(),
                    added_at: Some(record.created_at),
                    usage: None,
                    usage_notice: None,
                    problem,
                    removable: true,
                }
            })
            .collect();
        list.selected_account_id = state.active_account_id.clone();
        (list, ClaudeCredentialsSnapshot { live, state, stored: stored_map })
    }

    /// Valid access tokens for usage lookups across EVERY Claude account.
    /// Refreshes expired access tokens in place when a refresh token is present
    /// so inactive accounts still report usage.
    #[cfg(test)]
    pub fn usage_credentials(&self) -> UsageCredentialsBatch {
        let (_, snapshot) = self.list_with_credentials();
        self.resolve_usage_credentials(snapshot, None)
    }

    /// Resolves usable access tokens from a snapshot captured by [`Self::list_with_credentials`],
    /// avoiding duplicate Keychain reads and refreshing expired tokens only for `only_row_ids`
    /// (or all rows when `None`).
    pub(crate) fn resolve_usage_credentials(
        &self,
        snapshot: ClaudeCredentialsSnapshot,
        only_row_ids: Option<&HashSet<String>>,
    ) -> UsageCredentialsBatch {
        let _serial = self.serial();
        let mut batch = UsageCredentialsBatch::default();
        // Refresh slightly ahead of expiry so tokens do not expire mid-request.
        let fresh_after = Utc::now() + chrono::Duration::seconds(60);
        let wants = |row_id: &str| only_row_ids.is_none_or(|ids| ids.contains(row_id));

        let ClaudeCredentialsSnapshot { live, state, stored } = snapshot;
        let mut handled_active = false;
        if let Some(active_id) = state.active_account_id.as_deref()
            && let Some(live) = live.as_ref()
            && let Some(identity) = identity(live.oauth_account.as_ref())
        {
            handled_active = true;
            if wants(active_id) {
                let token_result = match valid_access_token(live.oauth(), &fresh_after) {
                    Some(token) => Ok(token),
                    None => self.refresh_live_oauth(live),
                };
                match token_result {
                    Ok(token) => batch.ready.push(UsageCredential {
                        row_id: active_id.to_owned(),
                        identity,
                        access_token: token,
                        account_id: None,
                        account_track: None,
                    }),
                    Err(UsageApiError::AuthRejected) => batch.auth_rejected.push(active_id.to_owned()),
                    Err(error) => {
                        batch.refresh_errors.insert(active_id.to_owned(), error);
                    }
                }
            }
        }
        for record in &state.accounts {
            if handled_active && state.active_account_id.as_deref() == Some(record.id.as_str()) {
                continue;
            }
            if !wants(&record.id) {
                continue;
            }
            let Some(stored) = stored.get(&record.id) else { continue };
            let fresh_after = Utc::now() + chrono::Duration::seconds(60);
            let token_result = match valid_access_token(stored.oauth.as_ref(), &fresh_after) {
                Some(token) => Ok(token),
                None => self.refresh_stored_oauth(&record.id, stored),
            };
            match token_result {
                Ok(token) => batch.ready.push(UsageCredential {
                    row_id: record.id.clone(),
                    identity: record.identity.clone(),
                    access_token: token,
                    account_id: None,
                    account_track: None,
                }),
                Err(UsageApiError::AuthRejected) => batch.auth_rejected.push(record.id.clone()),
                Err(error) => {
                    batch.refresh_errors.insert(record.id.clone(), error);
                }
            }
        }
        batch
    }

    /// Recovers from an HTTP 401 on `/api/oauth/usage` by re-reading credentials (in case Claude
    /// Code already refreshed the token concurrently) or exchanging the refresh token in place.
    pub fn refresh_usage_credential(
        &self,
        row_id: &str,
        rejected_token: &str,
    ) -> Result<UsageCredential, UsageApiError> {
        let _serial = self.serial();
        let now = Utc::now();
        let live = self.read_live().ok();
        if let Some(live) = live.as_ref() {
            let _ = self.sync_live(live);
        }
        let state = self.state();
        if state.active_account_id.as_deref() == Some(row_id)
            && let Some(live) = live.as_ref()
            && let Some(identity) = identity(live.oauth_account.as_ref())
        {
            let token = match valid_access_token(live.oauth(), &now).filter(|token| token != rejected_token) {
                Some(token) => token,
                None => self.refresh_live_oauth(live)?,
            };
            return Ok(UsageCredential {
                row_id: row_id.to_owned(),
                identity,
                access_token: token,
                account_id: None,
                account_track: None,
            });
        }
        let record =
            state.accounts.iter().find(|record| record.id == row_id).ok_or(UsageApiError::AuthRejected)?;
        let stored = self.read_stored(&record.id).ok().flatten().ok_or(UsageApiError::AuthRejected)?;
        let token =
            match valid_access_token(stored.oauth.as_ref(), &now).filter(|token| token != rejected_token) {
                Some(token) => token,
                None => self.refresh_stored_oauth(&record.id, &stored)?,
            };
        Ok(UsageCredential {
            row_id: record.id.clone(),
            identity: record.identity.clone(),
            access_token: token,
            account_id: None,
            account_track: None,
        })
    }

    fn refresh_live_oauth(&self, live: &LiveLogin) -> Result<String, UsageApiError> {
        let oauth = live.oauth().ok_or(UsageApiError::AuthRejected)?;
        let updated = self.refresh_oauth_object(oauth)?;
        let token = files::string(Some(&updated), "accessToken").ok_or(UsageApiError::Unreadable)?.to_owned();
        if self.write_live(Some(&updated), live.oauth_account.as_ref(), live).is_ok()
            && let Ok(reloaded) = self.read_live()
        {
            let _ = self.sync_live(&reloaded);
        }
        Ok(token)
    }

    fn refresh_stored_oauth(&self, slot: &str, stored: &StoredLogin) -> Result<String, UsageApiError> {
        let oauth = stored.oauth.as_ref().ok_or(UsageApiError::AuthRejected)?;
        let updated = self.refresh_oauth_object(oauth)?;
        let token = files::string(Some(&updated), "accessToken").ok_or(UsageApiError::Unreadable)?.to_owned();
        let _ = self.write_stored(slot, Some(&updated), stored.oauth_account.as_ref());
        Ok(token)
    }

    fn refresh_oauth_object(&self, oauth: &JsonObject) -> Result<JsonObject, UsageApiError> {
        let refresh = files::string(Some(oauth), "refreshToken")
            .filter(|t| !t.is_empty())
            .ok_or(UsageApiError::AuthRejected)?;
        if refresh_token_expired(oauth, &Utc::now()) {
            return Err(UsageApiError::AuthRejected);
        }
        let scopes: Vec<String> = oauth
            .get("scopes")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        let refreshed = (self.refresh_token)(refresh, &scopes)?;
        let now_secs = Utc::now().timestamp();
        let mut updated = oauth.clone();
        updated.insert("accessToken".into(), Value::String(refreshed.access_token));
        if let Some(new_refresh) = refreshed.refresh_token {
            updated.insert("refreshToken".into(), Value::String(new_refresh));
        }
        if let Some(expires_in) = refreshed.expires_in_seconds {
            let expires_at_ms = (now_secs + expires_in as i64) * 1000;
            updated.insert("expiresAt".into(), Value::from(expires_at_ms));
        }
        if let Some(refresh_expires_in) = refreshed.refresh_token_expires_in_seconds {
            let refresh_expires_at_ms = (now_secs + refresh_expires_in as i64) * 1000;
            updated.insert("refreshTokenExpiresAt".into(), Value::from(refresh_expires_at_ms));
        }
        if let Some(new_scopes) = refreshed.scopes {
            updated
                .insert("scopes".into(), Value::Array(new_scopes.into_iter().map(Value::String).collect()));
        }
        Ok(updated)
    }

    // MARK: - Actions

    /// Signs in a new account in the browser and makes it the active one.
    pub fn add_account(
        &self,
        on_sign_in_url: LineHandler,
        cancel: &CancelToken,
    ) -> AccountResult<ManagedAccountRecord> {
        let login = self.sign_in(on_sign_in_url, cancel)?;
        let _serial = self.serial();
        self.commit_new_account(login)
    }

    pub fn reauthenticate(
        &self,
        account_id: &str,
        on_sign_in_url: LineHandler,
        cancel: &CancelToken,
    ) -> AccountResult<()> {
        if !self.state().accounts.iter().any(|record| record.id == account_id) {
            return Err(ClaudeAccountError::UnknownAccount.into());
        }
        let login = self.sign_in(on_sign_in_url, cancel)?;
        let _serial = self.serial();
        self.commit_reauthentication(account_id, login)
    }

    /// Signs Claude Code in with `account_id`.
    pub fn select(&self, account_id: &str) -> AccountResult<()> {
        let _serial = self.serial();
        self.select_now(account_id)
    }

    pub fn remove(&self, account_id: &str) -> AccountResult<()> {
        let _serial = self.serial();
        if let Ok(live) = self.read_live() {
            let _ = self.sync_live(&live);
        }
        let was_active = self.state().active_account_id.as_deref() == Some(account_id);
        let next_id = self
            .state()
            .accounts
            .iter()
            .find(|record| record.id != account_id)
            .map(|record| record.id.clone());
        if was_active {
            if let Some(next_id) = next_id.as_deref() {
                let _ = self.select_now(next_id);
            } else {
                self.update(|state| state.active_account_id = None);
            }
        }
        self.managed.delete(MANAGED_SERVICE, account_id)?;
        self.update(|state| state.accounts.retain(|record| record.id != account_id));
        Ok(())
    }

    fn commit_new_account(&self, login: CapturedLogin) -> AccountResult<ManagedAccountRecord> {
        let _ = self.migrate_legacy_default_and_dedupe();
        if let Ok(live) = self.read_live() {
            let _ = self.sync_live(&live);
        }
        if self.state().accounts.iter().any(|record| record.identity.matches(&login.identity)) {
            return Err(ClaudeAccountError::Duplicate(login.identity.email).into());
        }
        let now = Utc::now();
        let record = ManagedAccountRecord {
            id: uuid::Uuid::new_v4().to_string().to_uppercase(),
            identity: login.identity,
            organization_name: login.organization_name,
            plan: login.plan,
            created_at: now,
            last_authenticated_at: now,
        };
        self.write_stored(&record.id, Some(&login.oauth), Some(&login.oauth_account))?;
        self.update(|state| state.accounts.push(record.clone()));
        self.select_now(&record.id)?;
        Ok(record)
    }

    fn commit_reauthentication(&self, account_id: &str, login: CapturedLogin) -> AccountResult<()> {
        let Some(record) = self.state().accounts.into_iter().find(|record| record.id == account_id) else {
            return Err(ClaudeAccountError::UnknownAccount.into());
        };
        if !login.identity.matches(&record.identity) {
            return Err(ClaudeAccountError::WrongAccount {
                expected: record.identity.email,
                signed_in: login.identity.email,
            }
            .into());
        }
        self.write_stored(account_id, Some(&login.oauth), Some(&login.oauth_account))?;
        self.update(|state| {
            if let Some(record) = state.accounts.iter_mut().find(|record| record.id == account_id) {
                record.last_authenticated_at = Utc::now();
                if login.plan.is_some() {
                    record.plan = login.plan.clone();
                }
                if login.organization_name.is_some() {
                    record.organization_name = login.organization_name.clone();
                }
            }
        });
        if self.state().active_account_id.as_deref() == Some(account_id) {
            let live = self.read_live()?;
            self.write_live(Some(&login.oauth), Some(&login.oauth_account), &live)?;
        }
        Ok(())
    }

    fn select_now(&self, account_id: &str) -> AccountResult<()> {
        let _ = self.migrate_legacy_default_and_dedupe();
        let live = self.read_live()?;
        self.sync_live(&live)?;
        let state = self.state();
        let Some(record) = state.accounts.iter().find(|record| record.id == account_id) else {
            return Err(ClaudeAccountError::UnknownAccount.into());
        };
        if state.active_account_id.as_deref() == Some(account_id)
            && identity(live.oauth_account.as_ref()).is_some_and(|id| id.matches(&record.identity))
        {
            return Ok(());
        }
        let Some(stored) = self.read_stored(account_id)? else {
            return Err(ClaudeAccountError::MissingCredentials(record.identity.email.clone()).into());
        };
        self.write_live(stored.oauth.as_ref(), stored.oauth_account.as_ref(), &live)?;
        self.update(|state| state.active_account_id = Some(account_id.to_owned()));
        Ok(())
    }

    // MARK: - Live login

    fn read_live(&self) -> AccountResult<LiveLogin> {
        let secret = match &self.live_keychain {
            Some(keychain) => keychain.read(LIVE_SERVICE, &self.keychain_user)?,
            None => None,
        };
        let blob = match &secret {
            Some(secret) => json_object(secret).unwrap_or_default(),
            None => json_object_at(&self.credentials_file())?.unwrap_or_default(),
        };
        let config = json_object_at(&self.paths.claude_global_config_file())?;
        let oauth_account = files::object(config.as_ref(), "oauthAccount").cloned();
        Ok(LiveLogin { blob, oauth_account, keychain_secret: secret })
    }

    /// Puts `oauth` (nil: signed out) and `oauth_account` where Claude Code reads them.
    ///
    /// All or nothing: `oauthAccount` is how `reconcile` tells whose tokens
    /// are live, so a failure after the credential store changed puts the old
    /// stores back — else the next read-back would file the new account's
    /// tokens under the old one and lose its refresh token.
    fn write_live(
        &self,
        oauth: Option<&JsonObject>,
        oauth_account: Option<&JsonObject>,
        live: &LiveLogin,
    ) -> AccountResult<()> {
        let user = &self.keychain_user;
        let secret = json_string(&replacing_oauth(&live.blob, oauth));
        // Claude Code reads a config-scoped item instead when CLAUDE_CONFIG_DIR
        // is set; keep the one for ~/.claude current when it exists.
        let scoped = scoped_service(&self.paths.claude_config_directory().to_string_lossy());
        let scoped_secret = match &self.live_keychain {
            Some(keychain) => keychain.read(&scoped, user)?,
            None => None,
        };
        // The plaintext copy Claude Code falls back to without a Keychain — and
        // the only store where there is none.
        let credentials_file = self.credentials_file();
        let file_blob = json_object_at(&credentials_file)?;
        let file_data = match file_blob {
            Some(_) => Some(fs::read(&credentials_file)?),
            None => None,
        };

        let attempt = || -> AccountResult<()> {
            if let Some(keychain) = &self.live_keychain {
                keychain.write(LIVE_SERVICE, user, &secret)?;
                if let Some(scoped_secret) = &scoped_secret {
                    let scoped_blob = json_object(scoped_secret).unwrap_or_default();
                    keychain.write(&scoped, user, &json_string(&replacing_oauth(&scoped_blob, oauth)))?;
                }
            }
            if let Some(file_blob) = &file_blob {
                let data = files::json_data(&replacing_oauth(file_blob, oauth), false);
                files::write(&data, &credentials_file, 0o600)?;
            } else if self.live_keychain.is_none() && oauth.is_some() {
                if let Some(parent) = credentials_file.parent() {
                    create_private_directory(parent)?;
                }
                let data = files::json_data(&replacing_oauth(&live.blob, oauth), false);
                files::write(&data, &credentials_file, 0o600)?;
            }
            self.write_oauth_account(oauth_account)
        };
        let Err(error) = attempt() else { return Ok(()) };

        if let Some(keychain) = &self.live_keychain {
            match &live.keychain_secret {
                Some(previous) => {
                    let _ = keychain.write(LIVE_SERVICE, user, previous);
                }
                None => {
                    let _ = keychain.delete(LIVE_SERVICE, user);
                }
            }
            if let Some(scoped_secret) = &scoped_secret {
                let _ = keychain.write(&scoped, user, scoped_secret);
            }
        }
        match &file_data {
            Some(data) => {
                let _ = files::write(data, &credentials_file, 0o600);
            }
            None if self.live_keychain.is_none() => {
                let _ = fs::remove_file(&credentials_file);
            }
            None => {}
        }
        Err(error)
    }

    fn write_oauth_account(&self, oauth_account: Option<&JsonObject>) -> AccountResult<()> {
        let path = self.paths.claude_global_config_file();
        let mut config = json_object_at(&path)?.unwrap_or_default();
        if config.is_empty() && oauth_account.is_none() {
            return Ok(());
        }
        match oauth_account {
            Some(account) => {
                config.insert("oauthAccount".into(), Value::Object(account.clone()));
            }
            None => {
                config.remove("oauthAccount");
            }
        }
        files::write(&files::json_data(&config, true), &path, 0o600)?;
        Ok(())
    }

    // MARK: - Migration & Reconciliation

    /// Migrates any legacy `system-default` Keychain slot into the flat `accounts`
    /// list and removes duplicate records for the same identity. Runs at most once per
    /// manager instance.
    fn migrate_legacy_default_and_dedupe(&self) -> AccountResult<()> {
        if self.migrated.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        if let Ok(Some(legacy)) = self.read_stored(LEGACY_DEFAULT_SLOT) {
            if let Some(legacy_oauth) = legacy.oauth.as_ref()
                && let Some(legacy_id) = identity(legacy.oauth_account.as_ref())
                    .or_else(|| self.state().system_default.map(|r| r.identity))
            {
                let state = self.state();
                if let Some(existing) = state.accounts.iter().find(|r| r.identity.matches(&legacy_id)) {
                    let has_stored =
                        self.read_stored(&existing.id).ok().flatten().and_then(|s| s.oauth).is_some();
                    if !has_stored {
                        let _ = self.write_stored(
                            &existing.id,
                            Some(legacy_oauth),
                            legacy.oauth_account.as_ref(),
                        );
                    }
                } else {
                    let now = Utc::now();
                    let record = ManagedAccountRecord {
                        id: uuid::Uuid::new_v4().to_string().to_uppercase(),
                        identity: legacy_id,
                        organization_name: files::string(legacy.oauth_account.as_ref(), "organizationName")
                            .map(str::to_owned),
                        plan: files::string(Some(legacy_oauth), "subscriptionType").map(str::to_owned),
                        created_at: now,
                        last_authenticated_at: now,
                    };
                    if self
                        .write_stored(&record.id, Some(legacy_oauth), legacy.oauth_account.as_ref())
                        .is_ok()
                    {
                        self.update(|state| state.accounts.insert(0, record));
                    }
                }
            }
            let _ = self.managed.delete(MANAGED_SERVICE, LEGACY_DEFAULT_SLOT);
        }
        if self.state().system_default.is_some() {
            self.update(|state| state.system_default = None);
        }

        // Deduplicate any repeated identities, keeping the entry with stored oauth tokens.
        let state = self.state();
        let mut kept: Vec<ManagedAccountRecord> = Vec::with_capacity(state.accounts.len());
        let mut drop_ids: Vec<String> = Vec::new();
        for record in state.accounts {
            if let Some(pos) = kept.iter().position(|existing| existing.identity.matches(&record.identity)) {
                let existing_ok =
                    self.read_stored(&kept[pos].id).ok().flatten().and_then(|s| s.oauth).is_some();
                let candidate_ok =
                    self.read_stored(&record.id).ok().flatten().and_then(|s| s.oauth).is_some();
                if !existing_ok && candidate_ok {
                    drop_ids.push(kept[pos].id.clone());
                    kept[pos] = record;
                } else {
                    drop_ids.push(record.id);
                }
            } else {
                kept.push(record);
            }
        }
        if !drop_ids.is_empty() {
            for id in &drop_ids {
                let _ = self.managed.delete(MANAGED_SERVICE, id);
            }
            self.update(|state| {
                state.accounts = kept;
                if let Some(active) = state.active_account_id.as_deref()
                    && !state.accounts.iter().any(|r| r.id == active)
                {
                    state.active_account_id = state.accounts.first().map(|r| r.id.clone());
                }
            });
        }
        Ok(())
    }

    /// Keeps Soprano's flat accounts list in step with Claude Code's live login:
    /// updates rotated tokens for known accounts, or auto-imports a new login.
    /// Returns the synced account's id and stored login so callers can reuse it without
    /// re-reading that Keychain slot.
    fn sync_live(&self, live: &LiveLogin) -> AccountResult<Option<(String, StoredLogin)>> {
        let Some(live_oauth) = live.oauth() else {
            return Ok(None);
        };
        let state = self.state();
        let active = state.active_account().cloned();

        // Fast path: live tokens already match the active account's stored tokens.
        if let Some(active) = active.as_ref() {
            let stored = self.read_stored(&active.id)?;
            if same_tokens(Some(live_oauth), stored.as_ref().and_then(|s| s.oauth.as_ref())) {
                let login = stored.unwrap_or_else(|| StoredLogin {
                    oauth: Some(live_oauth.clone()),
                    oauth_account: live.oauth_account.clone(),
                });
                return Ok(Some((active.id.clone(), login)));
            }
        }

        // Determine who owns the live token. If `oauthAccount` disagrees with `active`,
        // ask Anthropic's profile endpoint when a valid token is available so a rotated
        // token is never filed under the wrong account.
        let mut owner = identity(live.oauth_account.as_ref());
        if let Some(active) = active.as_ref()
            && !owner.as_ref().is_some_and(|claimed| claimed.matches(&active.identity))
            && let Some(token) = valid_access_token(Some(live_oauth), &Utc::now())
            && let Some(verified) = (self.profile)(&token)
        {
            if verified.matches(&active.identity) {
                let stored = self.read_stored(&active.id)?;
                let stored_account = stored.as_ref().and_then(|s| s.oauth_account.as_ref());
                let resolved_account = stored_account.or(live.oauth_account.as_ref()).cloned();
                self.write_stored(&active.id, Some(live_oauth), resolved_account.as_ref())?;
                if let Some(oauth_account) = stored_account {
                    self.write_oauth_account(Some(oauth_account))?;
                }
                return Ok(Some((
                    active.id.clone(),
                    StoredLogin { oauth: Some(live_oauth.clone()), oauth_account: resolved_account },
                )));
            }
            owner = Some(verified);
        }

        let Some(owner) = owner else {
            return Ok(None);
        };

        if let Some(existing) = state.accounts.iter().find(|r| r.identity.matches(&owner)) {
            let stored = self.read_stored(&existing.id)?;
            let synced_login =
                if !same_tokens(Some(live_oauth), stored.as_ref().and_then(|s| s.oauth.as_ref())) {
                    self.write_stored(&existing.id, Some(live_oauth), live.oauth_account.as_ref())?;
                    StoredLogin { oauth: Some(live_oauth.clone()), oauth_account: live.oauth_account.clone() }
                } else {
                    stored.unwrap_or_else(|| StoredLogin {
                        oauth: Some(live_oauth.clone()),
                        oauth_account: live.oauth_account.clone(),
                    })
                };
            let existing_id = existing.id.clone();
            let org_name = files::string(live.oauth_account.as_ref(), "organizationName").map(str::to_owned);
            let plan = files::string(Some(live_oauth), "subscriptionType").map(str::to_owned);
            self.update(|state| {
                state.active_account_id = Some(existing_id.clone());
                if let Some(record) = state.accounts.iter_mut().find(|r| r.id == existing_id) {
                    if org_name.is_some() {
                        record.organization_name = org_name;
                    }
                    if plan.is_some() {
                        record.plan = plan;
                    }
                }
            });
            Ok(Some((existing_id, synced_login)))
        } else {
            let now = Utc::now();
            let record = ManagedAccountRecord {
                id: uuid::Uuid::new_v4().to_string().to_uppercase(),
                identity: owner,
                organization_name: files::string(live.oauth_account.as_ref(), "organizationName")
                    .map(str::to_owned),
                plan: files::string(Some(live_oauth), "subscriptionType").map(str::to_owned),
                created_at: now,
                last_authenticated_at: now,
            };
            self.write_stored(&record.id, Some(live_oauth), live.oauth_account.as_ref())?;
            let id = record.id.clone();
            self.update(|state| {
                state.accounts.push(record.clone());
                state.active_account_id = Some(record.id.clone());
            });
            Ok(Some((
                id,
                StoredLogin { oauth: Some(live_oauth.clone()), oauth_account: live.oauth_account.clone() },
            )))
        }
    }

    fn read_stored(&self, account: &str) -> AccountResult<Option<StoredLogin>> {
        let Some(secret) = self.managed.read(MANAGED_SERVICE, account)? else { return Ok(None) };
        let Some(object) = json_object(&secret) else { return Ok(None) };
        Ok(Some(StoredLogin {
            oauth: files::object(Some(&object), "claudeAiOauth").cloned(),
            oauth_account: files::object(Some(&object), "oauthAccount").cloned(),
        }))
    }

    fn write_stored(
        &self,
        account: &str,
        oauth: Option<&JsonObject>,
        oauth_account: Option<&JsonObject>,
    ) -> AccountResult<()> {
        let mut object = JsonObject::new();
        object.insert("claudeAiOauth".into(), oauth.cloned().map_or(Value::Null, Value::Object));
        object.insert("oauthAccount".into(), oauth_account.cloned().map_or(Value::Null, Value::Object));
        self.managed.write(MANAGED_SERVICE, account, &json_string(&object))?;
        Ok(())
    }

    // MARK: - Sign-in

    /// Runs `claude auth login` against a throwaway config directory, so the
    /// login lands in that directory's own credential store and never touches
    /// the one Claude Code is using; Soprano copies it out and deletes the rest
    /// — also when the sign-in is cancelled or fails.
    fn sign_in(&self, on_sign_in_url: LineHandler, cancel: &CancelToken) -> AccountResult<CapturedLogin> {
        let directory = std::env::temp_dir()
            .join(format!("soprano-claude-login-{}", uuid::Uuid::new_v4().to_string().to_uppercase()));
        create_private_directory(&directory)?;
        // Claude Code hashes the path it is given into the Keychain item name;
        // the temporary directory lives behind the /var → /private/var link on
        // a Mac, so give it the resolved path and look up that same name.
        let config_directory = files::resolving_symlinks(&directory).to_string_lossy().into_owned();
        let scoped = scoped_service(&config_directory);
        let environment = BTreeMap::from([
            ("CLAUDE_CONFIG_DIR".to_owned(), config_directory.clone()),
            ("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_owned(), config_directory),
        ]);

        let result = self.capture_login(&directory, &scoped, &environment, on_sign_in_url, cancel);
        if let Some(keychain) = &self.live_keychain {
            let _ = keychain.delete(&scoped, &self.keychain_user);
        }
        let _ = fs::remove_dir_all(&directory);
        result
    }

    fn capture_login(
        &self,
        directory: &Path,
        scoped: &str,
        environment: &BTreeMap<String, String>,
        on_sign_in_url: LineHandler,
        cancel: &CancelToken,
    ) -> AccountResult<CapturedLogin> {
        let on_line: LineHandler = Arc::new(move |line: &str| {
            if let Some(url) = first_url(line) {
                on_sign_in_url(&url);
            }
        });
        let options = RunOptions {
            keep_stdin_open: true,
            on_output_line: Some(on_line),
            cancel: Some(cancel.clone()),
            ..RunOptions::with_timeout(Duration::from_secs(600))
        };
        let arguments = ["claude", "auth", "login", "--claudeai"].map(String::from);
        let result = self.runner.run_cli(&arguments, environment, options)?;
        if !result.succeeded() {
            return Err(ClaudeAccountError::LoginFailed(result.failure_message_running("claude")).into());
        }

        let mut blob = None;
        if let Some(keychain) = &self.live_keychain
            && let Some(secret) = keychain.read(scoped, &self.keychain_user)?
        {
            blob = json_object(&secret);
        }
        if blob.is_none() {
            blob = json_object_at(&directory.join(".credentials.json")).ok().flatten();
        }
        let oauth = files::object(blob.as_ref(), "claudeAiOauth")
            .filter(|oauth| oauth.get("refreshToken").is_some_and(Value::is_string))
            .cloned()
            .ok_or(ClaudeAccountError::NoCredentials)?;

        let mut oauth_account = None;
        for name in [".claude.json", ".config.json"] {
            if oauth_account.is_some() {
                break;
            }
            let config = json_object_at(&directory.join(name)).ok().flatten();
            oauth_account = files::object(config.as_ref(), "oauthAccount").cloned();
        }
        if oauth_account.is_none() {
            oauth_account = self.status_account(environment, cancel)?;
        }
        let oauth_account = oauth_account.ok_or(ClaudeAccountError::NoIdentity)?;
        let identity = identity(Some(&oauth_account)).ok_or(ClaudeAccountError::NoIdentity)?;
        Ok(CapturedLogin {
            organization_name: files::string(Some(&oauth_account), "organizationName").map(str::to_owned),
            plan: files::string(Some(&oauth), "subscriptionType").map(str::to_owned),
            oauth,
            oauth_account,
            identity,
        })
    }

    /// `claude auth status --json` as an `oauthAccount`, for a login whose
    /// config file did not record one.
    fn status_account(
        &self,
        environment: &BTreeMap<String, String>,
        cancel: &CancelToken,
    ) -> AccountResult<Option<JsonObject>> {
        let options =
            RunOptions { cancel: Some(cancel.clone()), ..RunOptions::with_timeout(Duration::from_secs(60)) };
        let arguments = ["claude", "auth", "status", "--json"].map(String::from);
        let result = self.runner.run_cli(&arguments, environment, options)?;
        if !result.succeeded() {
            return Ok(None);
        }
        let Some(start) = result.stdout.find('{') else { return Ok(None) };
        let Some(status) = json_object(&result.stdout[start..]) else { return Ok(None) };
        let Some(email) = files::string(Some(&status), "email") else { return Ok(None) };
        let mut account = JsonObject::new();
        account.insert("emailAddress".into(), Value::from(email));
        if let Some(org_id) = files::string(Some(&status), "orgId") {
            account.insert("organizationUuid".into(), Value::from(org_id));
        }
        if let Some(org_name) = files::string(Some(&status), "orgName") {
            account.insert("organizationName".into(), Value::from(org_name));
        }
        Ok(Some(account))
    }
}

// MARK: - Helpers

/// `blob` with its Claude login swapped. Every other key — MCP OAuth tokens,
/// plugin secrets — belongs to this machine, not to the account.
pub(crate) fn replacing_oauth(blob: &JsonObject, oauth: Option<&JsonObject>) -> JsonObject {
    let mut updated = blob.clone();
    match oauth {
        Some(oauth) => {
            updated.insert("claudeAiOauth".into(), Value::Object(oauth.clone()));
        }
        None => {
            updated.remove("claudeAiOauth");
        }
    }
    updated
}

pub(crate) fn identity(oauth_account: Option<&JsonObject>) -> Option<AccountIdentity> {
    let email = files::string(oauth_account, "emailAddress").filter(|email| !email.is_empty())?;
    Some(AccountIdentity::new(email, files::string(oauth_account, "organizationUuid").map(str::to_owned)))
}

pub(crate) fn same_tokens(left: Option<&JsonObject>, right: Option<&JsonObject>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => {
            files::string(Some(left), "refreshToken") == files::string(Some(right), "refreshToken")
                && files::string(Some(left), "accessToken") == files::string(Some(right), "accessToken")
        }
        (None, None) => true,
        _ => false,
    }
}

/// The access token, unless `expiresAt` (epoch milliseconds) has passed.
pub(crate) fn valid_access_token(oauth: Option<&JsonObject>, now: &Timestamp) -> Option<String> {
    let token = files::string(oauth, "accessToken").filter(|token| !token.is_empty())?;
    if let Some(expires_at) = oauth.and_then(|oauth| oauth.get("expiresAt")).and_then(number)
        && timestamp_from_seconds(expires_at / 1000.0).is_some_and(|expiry| expiry <= *now)
    {
        return None;
    }
    Some(token.to_owned())
}

/// True when `refreshTokenExpiresAt` (epoch milliseconds) is known and has passed.
pub(crate) fn refresh_token_expired(oauth: &JsonObject, now: &Timestamp) -> bool {
    oauth
        .get("refreshTokenExpiresAt")
        .and_then(number)
        .and_then(|ms| timestamp_from_seconds(ms / 1000.0))
        .is_some_and(|expiry| expiry <= *now)
}

/// Static health check for a stored Claude OAuth blob: missing credentials mean signed out;
/// an expired access token whose refresh token is missing or expired means the session expired.
pub(crate) fn stored_oauth_problem(oauth: Option<&JsonObject>, now: &Timestamp) -> Option<String> {
    let Some(oauth) = oauth else {
        return Some(PROBLEM_SIGNED_OUT.to_owned());
    };
    if valid_access_token(Some(oauth), now).is_some() {
        return None;
    }
    let has_refresh = files::string(Some(oauth), "refreshToken").is_some_and(|t| !t.is_empty());
    if !has_refresh || refresh_token_expired(oauth, now) {
        return Some(PROBLEM_SESSION_EXPIRED.to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use soprano_platform::StateStore;

    use super::*;
    use crate::secrets::MemorySecretStore;

    /// Switching Claude Code logins against in-memory stand-ins for the
    /// Keychain and the OS secret store, so no test touches either.
    struct Fixture {
        manager: ClaudeCodeAccountManager,
        store: AccountStateStore,
        keychain: Arc<MemorySecretStore>,
        managed: Arc<MemorySecretStore>,
        paths: AccountPaths,
        _root: tempfile::TempDir,
    }

    fn make_fixture_with(
        profiles: HashMap<String, AccountIdentity>,
        runner: CommandRunner,
        uses_keychain: bool,
    ) -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(home.join(".claude")).unwrap();
        let keychain = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());
        let paths = AccountPaths::new(home, root.path().join("support"));
        let store = AccountStateStore::new(StateStore::in_memory());
        let manager = ClaudeCodeAccountManager::new(
            store.clone(),
            uses_keychain.then(|| keychain.clone() as Arc<dyn SecretStore>),
            managed.clone(),
            runner,
            paths.clone(),
            Arc::new(move |token: &str| profiles.get(token).cloned()),
        );
        Fixture { manager, store, keychain, managed, paths, _root: root }
    }

    fn make_fixture() -> Fixture {
        make_fixture_with(HashMap::new(), CommandRunner::default(), true)
    }

    fn user() -> String {
        keychain_user()
    }

    fn live_blob(fixture: &Fixture) -> JsonObject {
        if fixture.manager.live_keychain.is_some() {
            json_object(&fixture.keychain.read(LIVE_SERVICE, &user()).unwrap().unwrap()).unwrap()
        } else {
            json_object_at(&fixture.paths.claude_credentials_file()).unwrap().unwrap()
        }
    }

    fn live_email(fixture: &Fixture) -> Option<String> {
        let config = json_object_at(&fixture.paths.claude_global_config_file()).unwrap();
        let account = files::object(config.as_ref(), "oauthAccount");
        files::string(account, "emailAddress").map(str::to_owned)
    }

    fn access_token(blob: Option<&JsonObject>) -> Option<String> {
        files::string(files::object(blob, "claudeAiOauth"), "accessToken").map(str::to_owned)
    }

    fn mcp_token(blob: &JsonObject) -> Option<String> {
        files::string(files::object(Some(blob), "mcpOAuth"), "server").map(str::to_owned)
    }

    fn stored(fixture: &Fixture, account: &str) -> Option<JsonObject> {
        fixture.managed.read(MANAGED_SERVICE, account).unwrap().as_deref().and_then(json_object)
    }

    fn write_live_secret(fixture: &Fixture, secret: &str) {
        if fixture.manager.live_keychain.is_some() {
            fixture.keychain.write(LIVE_SERVICE, &user(), secret).unwrap();
        } else {
            fs::write(fixture.paths.claude_credentials_file(), secret).unwrap();
        }
    }

    fn managed_record(id: &str, email: &str, org: &str) -> ManagedAccountRecord {
        ManagedAccountRecord {
            id: id.into(),
            identity: AccountIdentity::new(email, Some(org.into())),
            organization_name: None,
            plan: None,
            created_at: Utc::now(),
            last_authenticated_at: Utc::now(),
        }
    }

    /// Claude Code signed in as me@own.dev, with an MCP token beside the login,
    /// and one managed account x@team.dev that Soprano already stores.
    fn seed(fixture: &Fixture) {
        write_live_secret(
            fixture,
            r#"{"claudeAiOauth":{"accessToken":"own-a","refreshToken":"own-r"},"mcpOAuth":{"server":"mcp-token"}}"#,
        );
        fs::write(
            fixture.paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"me@own.dev","organizationUuid":"org-own"},"projects":{"/p":{}}}"#,
        )
        .unwrap();
        fixture
            .managed
            .write(
                MANAGED_SERVICE,
                "x",
                r#"{"claudeAiOauth":{"accessToken":"x-a","refreshToken":"x-r"},"oauthAccount":{"emailAddress":"x@team.dev","organizationUuid":"org-x"}}"#,
            )
            .unwrap();
        fixture
            .store
            .update(|state| state.claude_code.accounts = vec![managed_record("x", "x@team.dev", "org-x")]);
    }

    #[test]
    fn choosing_an_account_signs_claude_code_in_with_it_and_keeps_everything_else_in_its_stores() {
        let fixture = make_fixture();
        seed(&fixture);
        let plaintext = fixture.paths.claude_credentials_file();
        fs::write(&plaintext, r#"{"claudeAiOauth":{"accessToken":"own-a"}}"#).unwrap();

        fixture.manager.select("x").unwrap();

        let live = live_blob(&fixture);
        assert_eq!(access_token(Some(&live)).as_deref(), Some("x-a"));
        assert_eq!(mcp_token(&live).as_deref(), Some("mcp-token"));
        assert_eq!(access_token(json_object_at(&plaintext).unwrap().as_ref()).as_deref(), Some("x-a"));
        assert_eq!(live_email(&fixture).as_deref(), Some("x@team.dev"));
        let config = json_object_at(&fixture.paths.claude_global_config_file()).unwrap().unwrap();
        assert!(config.contains_key("projects"));
        let state = fixture.store.state().claude_code;
        assert_eq!(state.active_account_id.as_deref(), Some("x"));
        assert!(state.accounts.iter().any(|r| r.identity.email == "me@own.dev"));
    }

    #[test]
    fn switching_back_to_the_imported_account_puts_its_login_back() {
        let fixture = make_fixture();
        seed(&fixture);

        fixture.manager.select("x").unwrap();
        let own_id = fixture
            .store
            .state()
            .claude_code
            .accounts
            .iter()
            .find(|r| r.identity.email == "me@own.dev")
            .unwrap()
            .id
            .clone();
        fixture.manager.select(&own_id).unwrap();

        let live = live_blob(&fixture);
        assert_eq!(access_token(Some(&live)).as_deref(), Some("own-a"));
        assert_eq!(mcp_token(&live).as_deref(), Some("mcp-token"));
        assert_eq!(live_email(&fixture).as_deref(), Some("me@own.dev"));
        assert_eq!(fixture.store.state().claude_code.active_account_id.as_deref(), Some(own_id.as_str()));
    }

    #[test]
    fn tokens_claude_code_refreshed_under_an_account_stay_with_that_account() {
        let fixture = make_fixture();
        seed(&fixture);
        fixture.manager.select("x").unwrap();
        let own_id = fixture
            .store
            .state()
            .claude_code
            .accounts
            .iter()
            .find(|r| r.identity.email == "me@own.dev")
            .unwrap()
            .id
            .clone();

        // Claude Code refreshes: the stored refresh token "x-r" is now spent.
        let mut live = live_blob(&fixture);
        live.insert(
            "claudeAiOauth".into(),
            serde_json::json!({"accessToken": "x-a2", "refreshToken": "x-r2"}),
        );
        write_live_secret(&fixture, &json_string(&live));
        fixture.manager.select(&own_id).unwrap();
        fixture.manager.select("x").unwrap();

        assert_eq!(access_token(Some(&live_blob(&fixture))).as_deref(), Some("x-a2"));
    }

    #[test]
    fn a_sign_in_made_outside_soprano_is_imported_as_a_normal_account() {
        let profiles =
            HashMap::from([("z-a".to_owned(), AccountIdentity::new("z@else.dev", Some("org-z".into())))]);
        let fixture = make_fixture_with(profiles, CommandRunner::default(), true);
        seed(&fixture);
        fixture.manager.select("x").unwrap();

        // `claude auth login` with another account, in a terminal.
        write_live_secret(&fixture, r#"{"claudeAiOauth":{"accessToken":"z-a","refreshToken":"z-r"}}"#);
        fs::write(
            fixture.paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"z@else.dev","organizationUuid":"org-z"}}"#,
        )
        .unwrap();

        let list = fixture.manager.list();
        let z = list.accounts.iter().find(|row| row.identity.email == "z@else.dev").expect("imported");
        assert_eq!(list.selected_account_id.as_deref(), Some(z.id.as_str()));
        // The previously managed account keeps its own tokens, not the stranger's.
        assert_eq!(access_token(stored(&fixture, "x").as_ref()).as_deref(), Some("x-a"));
    }

    #[test]
    fn removing_the_active_account_switches_to_a_remaining_account_and_forgets_the_login() {
        let fixture = make_fixture();
        seed(&fixture);
        fixture.manager.select("x").unwrap();

        fixture.manager.remove("x").unwrap();

        assert_eq!(access_token(Some(&live_blob(&fixture))).as_deref(), Some("own-a"));
        assert_eq!(fixture.store.state().claude_code.accounts.len(), 1);
        assert_eq!(fixture.store.state().claude_code.accounts[0].identity.email, "me@own.dev");
        assert_eq!(stored(&fixture, "x"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_switch_that_fails_halfway_puts_the_live_login_back_so_no_account_gets_anothers_tokens() {
        use std::os::unix::fs::PermissionsExt;
        let fixture = make_fixture();
        let home = fixture.paths.home.clone();
        seed(&fixture);
        fixture
            .managed
            .write(
                MANAGED_SERVICE,
                "y",
                r#"{"claudeAiOauth":{"accessToken":"y-a","refreshToken":"y-r"},"oauthAccount":{"emailAddress":"y@team.dev","organizationUuid":"org-y"}}"#,
            )
            .unwrap();
        fixture
            .store
            .update(|state| state.claude_code.accounts.push(managed_record("y", "y@team.dev", "org-y")));
        fixture.manager.select("x").unwrap();

        // ~/.claude.json cannot be replaced, so the switch to y fails after
        // the credential store already took y's tokens.
        fs::set_permissions(&home, fs::Permissions::from_mode(0o500)).unwrap();
        let result = fixture.manager.select("y");
        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(result.is_err());

        let live = live_blob(&fixture);
        assert_eq!(access_token(Some(&live)).as_deref(), Some("x-a"));
        assert_eq!(mcp_token(&live).as_deref(), Some("mcp-token"));
        let list = fixture.manager.list();
        assert_eq!(list.selected_account_id.as_deref(), Some("x"));
        assert_eq!(access_token(stored(&fixture, "x").as_ref()).as_deref(), Some("x-a"));
    }

    #[test]
    fn without_a_keychain_claude_codes_credentials_file_is_the_login_that_switches() {
        let fixture = make_fixture_with(HashMap::new(), CommandRunner::default(), false);
        seed(&fixture);

        fixture.manager.select("x").unwrap();
        let live = live_blob(&fixture);
        assert_eq!(access_token(Some(&live)).as_deref(), Some("x-a"));
        assert_eq!(mcp_token(&live).as_deref(), Some("mcp-token"));
        assert_eq!(live_email(&fixture).as_deref(), Some("x@team.dev"));

        let own_id = fixture
            .store
            .state()
            .claude_code
            .accounts
            .iter()
            .find(|r| r.identity.email == "me@own.dev")
            .unwrap()
            .id
            .clone();
        fixture.manager.select(&own_id).unwrap();
        assert_eq!(access_token(Some(&live_blob(&fixture))).as_deref(), Some("own-a"));
        assert_eq!(live_email(&fixture).as_deref(), Some("me@own.dev"));
        assert!(fixture.keychain.items.lock().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn cancelling_a_sign_in_still_deletes_the_login_claude_code_stored_for_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let marker = root.path().join("config-dir");
        // A `claude auth login` that files a new login in its config directory,
        // prints its sign-in URL and then waits for the browser, as the real
        // one does.
        let scripts = [
            (
                "shell",
                format!("#!/bin/bash\nexport PATH=\"{}:$PATH\"\nexec /bin/bash -c \"$2\"\n", bin.display()),
            ),
            (
                "bin/claude",
                format!(
                    "#!/bin/bash\nprintf '%s' \"$CLAUDE_CONFIG_DIR\" > '{}'\n\
                     printf '%s' '{{\"claudeAiOauth\":{{\"accessToken\":\"n-a\",\"refreshToken\":\"n-r\"}}}}' > \"$CLAUDE_CONFIG_DIR/.credentials.json\"\n\
                     echo \"Open https://claude.ai/oauth/authorize?code=true\"\nexec sleep 30\n",
                    marker.display()
                ),
            ),
        ];
        for (name, text) in scripts {
            let path = root.path().join(name);
            fs::write(&path, text).unwrap();
            crate::test_support::make_executable(&path);
        }
        let fixture = make_fixture_with(
            HashMap::new(),
            CommandRunner::new(root.path().join("shell").to_string_lossy()),
            true,
        );
        let opened = Arc::new(AtomicUsize::new(0));
        let cancel = CancelToken::default();

        let result = std::thread::scope(|scope| {
            let counter = Arc::clone(&opened);
            let sign_in = scope.spawn(|| {
                fixture.manager.add_account(
                    Arc::new(move |_: &str| {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }),
                    &cancel,
                )
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while opened.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(opened.load(Ordering::SeqCst), 1);
            let config_directory = fs::read_to_string(&marker).unwrap();
            assert!(Path::new(&config_directory).join(".credentials.json").exists());
            // Where a Mac's Claude Code files the login: the scoped Keychain item.
            fixture.keychain.write(&scoped_service(&config_directory), &user(), "{}").unwrap();

            cancel.cancel();
            let result = sign_in.join().unwrap();
            assert!(!Path::new(&config_directory).exists());
            result
        });

        assert!(result.is_err_and(|error| error.is_cancelled()));
        assert!(fixture.keychain.items.lock().unwrap().is_empty());
        assert!(fixture.store.state().claude_code.accounts.is_empty());
    }

    /// Review #5: without `$USER` the account's own name is used, never the fallback
    /// item, which would make an active login look signed out.
    #[test]
    fn a_missing_user_variable_falls_back_to_the_accounts_name_before_the_fixed_one() {
        assert_eq!(keychain_user_from(Some("ada".into()), || Some("other".into())), "ada");
        assert_eq!(keychain_user_from(None, || Some("ada".into())), "ada");
        assert_eq!(keychain_user_from(None, || None), "claude-code-user");
        assert_eq!(keychain_user_from(Some("ada@corp.example".into()), || None), "claude-code-user");
        #[cfg(unix)]
        assert!(account_user_name().is_some_and(|name| !name.is_empty()));
    }

    #[test]
    fn claude_codes_scoped_keychain_name_hashes_the_config_directory_like_claude_code_does() {
        // Claude Code 2.1: "Claude Code-credentials-" + sha256(NFC(dir)).hex[0..<8].
        assert_eq!(scoped_service("/Users/test/.claude"), "Claude Code-credentials-462977e4");
    }

    #[test]
    fn an_access_token_past_its_expiry_is_not_offered_for_usage() {
        let now = timestamp_from_seconds(1_000.0).unwrap();
        let oauth = json_object(r#"{"accessToken":"a","expiresAt":999000}"#).unwrap();
        assert_eq!(valid_access_token(Some(&oauth), &now), None);
        let fresh = json_object(r#"{"accessToken":"a","expiresAt":1001000}"#).unwrap();
        assert_eq!(valid_access_token(Some(&fresh), &now).as_deref(), Some("a"));
    }

    #[test]
    fn usage_credentials_include_every_account_active_and_inactive() {
        let fixture = make_fixture();
        seed(&fixture);
        fixture.manager.select("x").unwrap();

        let credentials = fixture.manager.usage_credentials();
        let emails: Vec<(&str, &str)> =
            credentials.ready.iter().map(|c| (c.identity.email.as_str(), c.access_token.as_str())).collect();
        assert!(emails.contains(&("x@team.dev", "x-a")), "missing active account: {emails:?}");
        assert!(emails.contains(&("me@own.dev", "own-a")), "missing inactive account: {emails:?}");
    }

    #[test]
    fn expired_inactive_claude_account_refreshes_and_persists_new_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_config_directory()).unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"live@example.com"}}"#,
        )
        .unwrap();
        let live_kc = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());
        live_kc
            .write(
                LIVE_SERVICE,
                &keychain_user(),
                r#"{"claudeAiOauth":{"accessToken":"live-tok","expiresAt":4102444800000}}"#,
            )
            .unwrap();
        managed
            .write(
                MANAGED_SERVICE,
                "inactive",
                r#"{"claudeAiOauth":{"accessToken":"expired-tok","refreshToken":"old-ref","expiresAt":1000},"oauthAccount":{"emailAddress":"inactive@example.com"}}"#,
            )
            .unwrap();

        let store = AccountStateStore::new(StateStore::in_memory());
        let now = Utc::now();
        store.update(|state| {
            state.claude_code.accounts.push(ManagedAccountRecord {
                id: "inactive".into(),
                identity: AccountIdentity::new("inactive@example.com", None),
                organization_name: None,
                plan: Some("max".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let manager = ClaudeCodeAccountManager::new(
            store,
            Some(Arc::clone(&live_kc) as Arc<dyn SecretStore>),
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::default(),
            paths,
            Arc::new(|_| None),
        )
        .with_token_refresher(Arc::new(|refresh, _scopes| {
            assert_eq!(refresh, "old-ref");
            Ok(RefreshedToken {
                access_token: "fresh-tok".into(),
                refresh_token: Some("new-ref".into()),
                id_token: None,
                expires_in_seconds: Some(3600),
                ..RefreshedToken::default()
            })
        }));

        let creds = manager.usage_credentials();
        let rows: Vec<(&str, &str)> =
            creds.ready.iter().map(|c| (c.identity.email.as_str(), c.access_token.as_str())).collect();
        assert!(rows.contains(&("live@example.com", "live-tok")));
        assert!(rows.contains(&("inactive@example.com", "fresh-tok")));

        let persisted = managed.read(MANAGED_SERVICE, "inactive").unwrap().unwrap();
        assert!(persisted.contains("fresh-tok"));
        assert!(persisted.contains("new-ref"));
    }

    #[test]
    fn refresh_usage_credential_reuses_concurrently_refreshed_live_token_before_calling_oauth() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_config_directory()).unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"live@example.com"}}"#,
        )
        .unwrap();
        let live_kc = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());
        live_kc
            .write(
                LIVE_SERVICE,
                &keychain_user(),
                r#"{"claudeAiOauth":{"accessToken":"already-rotated","refreshToken":"r2","expiresAt":4102444800000}}"#,
            )
            .unwrap();

        let store = AccountStateStore::new(StateStore::in_memory());
        let refresh_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&refresh_calls);
        let manager = ClaudeCodeAccountManager::new(
            store,
            Some(Arc::clone(&live_kc) as Arc<dyn SecretStore>),
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::default(),
            paths,
            Arc::new(|_| None),
        )
        .with_token_refresher(Arc::new(move |_, _| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(UsageApiError::Unreadable)
        }));

        let list = manager.list();
        let active_id = list.selected_account_id.unwrap();
        let cred = manager.refresh_usage_credential(&active_id, "stale-tok").unwrap();
        assert_eq!(cred.access_token, "already-rotated");
        assert_eq!(refresh_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[test]
    fn migrates_legacy_system_default_into_missing_duplicate_slot() {
        let fixture = make_fixture();
        write_live_secret(&fixture, r#"{"claudeAiOauth":{"accessToken":"b-a","refreshToken":"b-r"}}"#);
        fs::write(
            fixture.paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"b@team.dev","organizationUuid":"org-b"}}"#,
        )
        .unwrap();
        fixture
            .managed
            .write(
                MANAGED_SERVICE,
                LEGACY_DEFAULT_SLOT,
                r#"{"claudeAiOauth":{"accessToken":"a-a","refreshToken":"a-r"},"oauthAccount":{"emailAddress":"a@team.dev","organizationUuid":"org-a"}}"#,
            )
            .unwrap();
        fixture
            .managed
            .write(
                MANAGED_SERVICE,
                "b-id",
                r#"{"claudeAiOauth":{"accessToken":"b-a","refreshToken":"b-r"},"oauthAccount":{"emailAddress":"b@team.dev","organizationUuid":"org-b"}}"#,
            )
            .unwrap();
        fixture.store.update(|state| {
            state.claude_code.accounts = vec![
                managed_record("b-id", "b@team.dev", "org-b"),
                managed_record("a-stale", "a@team.dev", "org-a"),
            ];
        });

        let list = fixture.manager.list();
        let emails: Vec<&str> = list.accounts.iter().map(|r| r.identity.email.as_str()).collect();
        assert_eq!(emails, ["b@team.dev", "a@team.dev"]);
        assert!(list.accounts.iter().all(|r| r.problem.is_none()));
        assert_eq!(stored(&fixture, LEGACY_DEFAULT_SLOT), None);
        assert_eq!(access_token(stored(&fixture, "a-stale").as_ref()).as_deref(), Some("a-a"));
    }

    #[test]
    fn list_with_credentials_and_resolve_reads_each_keychain_slot_at_most_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingSecretStore {
            inner: MemorySecretStore,
            reads: AtomicUsize,
        }
        impl SecretStore for CountingSecretStore {
            fn read(&self, service: &str, account: &str) -> Result<Option<String>, crate::SecretStoreError> {
                self.reads.fetch_add(1, Ordering::SeqCst);
                self.inner.read(service, account)
            }
            fn write(
                &self,
                service: &str,
                account: &str,
                secret: &str,
            ) -> Result<(), crate::SecretStoreError> {
                self.inner.write(service, account, secret)
            }
            fn delete(&self, service: &str, account: &str) -> Result<(), crate::SecretStoreError> {
                self.inner.delete(service, account)
            }
        }

        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(
            home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"me@own.dev","organizationUuid":"org-own"}}"#,
        )
        .unwrap();

        let live_kc =
            Arc::new(CountingSecretStore { inner: MemorySecretStore::default(), reads: AtomicUsize::new(0) });
        let managed =
            Arc::new(CountingSecretStore { inner: MemorySecretStore::default(), reads: AtomicUsize::new(0) });
        live_kc
            .inner
            .write(
                LIVE_SERVICE,
                &keychain_user(),
                r#"{"claudeAiOauth":{"accessToken":"own-a","refreshToken":"own-r","expiresAt":4102444800000}}"#,
            )
            .unwrap();
        managed
            .inner
            .write(
                MANAGED_SERVICE,
                "active",
                r#"{"claudeAiOauth":{"accessToken":"own-a","refreshToken":"own-r","expiresAt":4102444800000},"oauthAccount":{"emailAddress":"me@own.dev","organizationUuid":"org-own"}}"#,
            )
            .unwrap();
        managed
            .inner
            .write(
                MANAGED_SERVICE,
                "inactive",
                r#"{"claudeAiOauth":{"accessToken":"x-a","refreshToken":"x-r","expiresAt":4102444800000},"oauthAccount":{"emailAddress":"x@team.dev","organizationUuid":"org-x"}}"#,
            )
            .unwrap();

        let store = AccountStateStore::new(StateStore::in_memory());
        store.update(|state| {
            state.claude_code.active_account_id = Some("active".into());
            state.claude_code.accounts = vec![
                managed_record("active", "me@own.dev", "org-own"),
                managed_record("inactive", "x@team.dev", "org-x"),
            ];
        });

        let manager = ClaudeCodeAccountManager::new(
            store,
            Some(Arc::clone(&live_kc) as Arc<dyn SecretStore>),
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::default(),
            AccountPaths::new(home, root.path().join("support")),
            Arc::new(|_| None),
        );

        // Warm once so legacy migration runs on first pass.
        let _ = manager.list_with_credentials();
        live_kc.reads.store(0, Ordering::SeqCst);
        managed.reads.store(0, Ordering::SeqCst);

        // Subsequent refresh: 1 live read + 2 managed reads (active via sync_live, inactive once)
        // and 0 reads during resolve_usage_credentials.
        let (list, snapshot) = manager.list_with_credentials();
        assert_eq!(list.accounts.len(), 2);
        let batch = manager.resolve_usage_credentials(snapshot, None);
        assert_eq!(batch.ready.len(), 2);
        assert_eq!(live_kc.reads.load(Ordering::SeqCst), 1);
        assert_eq!(managed.reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn expired_refresh_token_marks_claude_account_as_session_expired_without_calling_oauth() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_config_directory()).unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"active@example.com"}}"#,
        )
        .unwrap();
        let live_kc = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());
        live_kc
            .write(
                LIVE_SERVICE,
                &keychain_user(),
                r#"{"claudeAiOauth":{"accessToken":"live-tok","expiresAt":4102444800000}}"#,
            )
            .unwrap();
        managed
            .write(
                MANAGED_SERVICE,
                "expired-id",
                r#"{"claudeAiOauth":{"accessToken":"old-tok","refreshToken":"old-ref","expiresAt":1000,"refreshTokenExpiresAt":2000},"oauthAccount":{"emailAddress":"backend@datora.de"}}"#,
            )
            .unwrap();

        let store = AccountStateStore::new(StateStore::in_memory());
        let now = Utc::now();
        store.update(|state| {
            state.claude_code.accounts.push(ManagedAccountRecord {
                id: "expired-id".into(),
                identity: AccountIdentity::new("backend@datora.de", None),
                organization_name: None,
                plan: Some("max".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let refresh_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&refresh_calls);
        let manager = ClaudeCodeAccountManager::new(
            store,
            Some(Arc::clone(&live_kc) as Arc<dyn SecretStore>),
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::default(),
            paths,
            Arc::new(|_| None),
        )
        .with_token_refresher(Arc::new(move |_, _| {
            calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Err(UsageApiError::AuthRejected)
        }));

        let list = manager.list();
        let expired = list.accounts.iter().find(|r| r.id == "expired-id").expect("expired row");
        assert_eq!(expired.problem.as_deref(), Some(PROBLEM_SESSION_EXPIRED));

        let active = list.accounts.iter().find(|r| r.identity.email == "active@example.com").expect("active");
        assert_eq!(active.problem, None);

        let batch = manager.usage_credentials();
        assert_eq!(refresh_calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(batch.auth_rejected.contains(&"expired-id".to_owned()));
        assert!(batch.ready.iter().any(|c| c.identity.email == "active@example.com"));
    }

    #[test]
    fn valid_access_token_with_past_refresh_expiry_stays_connected_until_access_expires() {
        let now = timestamp_from_seconds(2_000.0).unwrap();
        let oauth = json_object(
            r#"{"accessToken":"live","refreshToken":"old","expiresAt":3000000,"refreshTokenExpiresAt":1000000}"#,
        )
        .unwrap();
        assert_eq!(stored_oauth_problem(Some(&oauth), &now), None);
    }
}
