//! Antigravity CLI (`agy`) logins: a flat list of accounts stored by Soprano,
//! one active in the OS keyring (`service = "gemini"`).
//!
//! `agy` uses two mutually exclusive keyring slots controlled by the marker file
//! `~/.gemini/antigravity-unified-session`:
//! - unified OAuth (`"unified": true`): `account = "antigravity-unified"` with
//!   the marker file present;
//! - legacy OAuth: `account = "antigravity"` with the marker file absent.
//!
//! Each slot holds a `zalando/go-keyring` `go-keyring-base64:`-encoded JSON
//! document:
//! `{"token": {"access_token": …, "refresh_token": …, "expiry": …}, "auth_method": …, "unified": …, "id_token_email": …}`.
//!
//! Whatever login `agy` already has in the active keyring slot is automatically
//! imported into Soprano's list on first sight. Before every switch, Soprano
//! copies rotated refresh tokens from the live keyring back to the account they
//! belong to, then writes the target account to its matching slot and updates
//! the unified-session marker file so `agy` reads that exact slot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use soprano_launch::command_runner::{
    CancelToken, CommandRunner, LineHandler, RunOptions, StdinChannel, first_url, stripping_terminal_codes,
};

use crate::error::{AccountResult, AgyAccountError};
use crate::files::{self, json_object};
use crate::models::{
    AccountIdentity, AccountList, AccountProvider, AccountRow, PROBLEM_SESSION_EXPIRED, PROBLEM_SIGNED_OUT,
    Timestamp,
};
use crate::secrets::SecretStore;
use crate::state::{AccountPaths, AccountStateStore, ManagedAccountRecord, ManagedAccountsState};
use crate::usage_api::{self, UsageCredential, UsageCredentialsBatch};

/// `agy`'s own keyring service (`zalando/go-keyring`).
pub const LIVE_SERVICE: &str = "gemini";
/// `agy`'s legacy keyring account name (used when `~/.gemini/antigravity-unified-session` is absent).
pub const LIVE_ACCOUNT: &str = "antigravity";
/// `agy`'s unified-OAuth keyring account name (used when `~/.gemini/antigravity-unified-session` exists).
pub const LIVE_UNIFIED_ACCOUNT: &str = "antigravity-unified";
/// Soprano's secret-store service: one item per saved Antigravity account.
pub const MANAGED_SERVICE: &str = "Soprano Antigravity Accounts";
const LEGACY_DEFAULT_SLOT: &str = "system-default";
const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";

/// Decoded metadata from an Antigravity CLI keyring entry, alongside the raw secret string so
/// switching preserves any extra fields `agy` stores.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AgyKeyringLogin {
    pub raw_secret: String,
    pub identity: AccountIdentity,
    pub plan: Option<String>,
    pub unified: bool,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    pub expiry: Option<Timestamp>,
}

/// Complete snapshot of `agy`'s live credential slots and marker file, for restoring on
/// cancelled sign-ins or after temporary inactive-account token refreshes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LiveSnapshot {
    unified_secret: Option<String>,
    legacy_secret: Option<String>,
    unified_flag: bool,
}

impl AgyKeyringLogin {
    /// Decodes either a `go-keyring-base64:<b64>` blob (what `agy` writes) or plain JSON.
    pub fn parse(raw: &str) -> Option<Self> {
        let json_text = if let Some(encoded) = raw.strip_prefix(GO_KEYRING_BASE64_PREFIX) {
            let bytes = BASE64.decode(encoded.trim()).ok()?;
            String::from_utf8(bytes).ok()?
        } else {
            raw.to_owned()
        };
        let object = json_object(&json_text)?;
        let email = files::string(Some(&object), "id_token_email")
            .or_else(|| files::string(Some(&object), "email"))
            .filter(|email| !email.is_empty())?;
        let token = files::object(Some(&object), "token");
        let access_token = files::string(token, "access_token").map(str::to_owned);
        let refresh_token = files::string(token, "refresh_token").map(str::to_owned);
        let expiry = token.and_then(|token| token.get("expiry")).and_then(usage_api::date);
        let plan = files::string(Some(&object), "auth_method").filter(|m| !m.is_empty()).map(str::to_owned);
        let unified = object.get("unified").and_then(serde_json::Value::as_bool).unwrap_or(false);
        Some(Self {
            raw_secret: raw.to_owned(),
            identity: AccountIdentity::new(email, None),
            plan,
            unified,
            access_token,
            refresh_token,
            expiry,
        })
    }

    fn valid_access_token(&self, now: &Timestamp) -> Option<String> {
        let token = self.access_token.as_ref().filter(|t| !t.is_empty())?;
        if self.expiry.is_some_and(|expiry| expiry <= *now) {
            return None;
        }
        Some(token.clone())
    }

    fn is_expired(&self, now: &Timestamp) -> bool {
        self.expiry.is_some_and(|expiry| expiry <= *now)
    }

    fn same_tokens(&self, other: &Self) -> bool {
        self.access_token == other.access_token
            && self.refresh_token == other.refresh_token
            && self.unified == other.unified
    }
}

pub(crate) struct AgyAccountManager {
    store: AccountStateStore,
    /// Where `agy` keeps its live login (`service = "gemini"`, `antigravity` / `antigravity-unified`).
    live_keyring: Arc<dyn SecretStore>,
    /// Soprano's stored Antigravity logins (`MANAGED_SERVICE`).
    managed: Arc<dyn SecretStore>,
    runner: CommandRunner,
    paths: AccountPaths,
    migrated: AtomicBool,
    queue: Mutex<()>,
}

/// Credentials already read during [`AgyAccountManager::list_with_credentials`] so usage
/// resolution reuses them without re-reading the OS keyring.
#[derive(Default)]
pub(crate) struct AgyCredentialsSnapshot {
    live: Option<AgyKeyringLogin>,
    state: ManagedAccountsState,
    stored: HashMap<String, AgyKeyringLogin>,
}

impl AgyAccountManager {
    pub fn new(
        store: AccountStateStore,
        live_keyring: Arc<dyn SecretStore>,
        managed: Arc<dyn SecretStore>,
        runner: CommandRunner,
        paths: AccountPaths,
    ) -> Self {
        Self {
            store,
            live_keyring,
            managed,
            runner,
            paths,
            migrated: AtomicBool::new(false),
            queue: Mutex::new(()),
        }
    }

    fn serial(&self) -> MutexGuard<'_, ()> {
        self.queue.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn state(&self) -> ManagedAccountsState {
        self.store.state().agy_cli
    }

    fn update(&self, change: impl FnOnce(&mut ManagedAccountsState)) {
        self.store.update(|state| change(&mut state.agy_cli));
    }

    // MARK: - Listing

    #[cfg(test)]
    pub fn list(&self) -> AccountList {
        self.list_with_credentials().0
    }

    /// Reads the live keyring and each managed slot at most once, returning both the UI rows
    /// and a credential snapshot for [`Self::resolve_usage_credentials`].
    pub(crate) fn list_with_credentials(&self) -> (AccountList, AgyCredentialsSnapshot) {
        let _serial = self.serial();
        let mut list = AccountList::new(AccountProvider::Antigravity);
        let _ = self.migrate_legacy_default_and_dedupe();
        let mut synced = None;
        let live = match self.read_live() {
            Ok(live) => {
                synced = self.sync_live(live.as_ref()).ok().flatten();
                live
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
                let problem = match &stored {
                    None => Some(PROBLEM_SIGNED_OUT.to_owned()),
                    Some(login)
                        if login.is_expired(&now)
                            && login.refresh_token.as_deref().is_none_or(str::is_empty) =>
                    {
                        Some(PROBLEM_SESSION_EXPIRED.to_owned())
                    }
                    Some(_) => None,
                };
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
        (list, AgyCredentialsSnapshot { live, state, stored: stored_map })
    }

    /// Valid access tokens for usage lookups across EVERY Antigravity account.
    /// If any account's 1-hour Google access token has expired and it has a
    /// refresh token, refreshes it through the official `agy models` command
    /// (restoring the live keyring immediately for inactive accounts).
    #[cfg(test)]
    pub fn usage_credentials(&self) -> UsageCredentialsBatch {
        let (_, snapshot) = self.list_with_credentials();
        self.resolve_usage_credentials(snapshot, None)
    }

    /// Resolves usable access tokens from a snapshot captured by [`Self::list_with_credentials`],
    /// avoiding duplicate keyring reads and refreshing expired tokens only for `only_row_ids`
    /// (or all rows when `None`).
    pub(crate) fn resolve_usage_credentials(
        &self,
        snapshot: AgyCredentialsSnapshot,
        only_row_ids: Option<&HashSet<String>>,
    ) -> UsageCredentialsBatch {
        let _serial = self.serial();
        let mut batch = UsageCredentialsBatch::default();
        let wants = |row_id: &str| only_row_ids.is_none_or(|ids| ids.contains(row_id));

        let AgyCredentialsSnapshot { mut live, state, mut stored } = snapshot;
        let now = Utc::now();
        if let Some(active_id) = state.active_account_id.as_deref()
            && wants(active_id)
        {
            if let Some(current) = live.as_ref()
                && current.is_expired(&now)
                && current.refresh_token.is_some()
            {
                self.refresh_live_token();
                if let Ok(refreshed) = self.read_live() {
                    let _ = self.sync_live(refreshed.as_ref());
                    if let Some(ref login) = refreshed {
                        stored.insert(active_id.to_owned(), login.clone());
                    }
                    live = refreshed;
                }
            }
            let now = Utc::now();
            if let Some(live) = live.as_ref()
                && let Some(token) = live.valid_access_token(&now)
            {
                batch.ready.push(UsageCredential {
                    row_id: active_id.to_owned(),
                    identity: live.identity.clone(),
                    access_token: token,
                    account_id: None,
                    account_track: live.plan.clone(),
                });
            }
        }

        for record in &state.accounts {
            if !wants(&record.id) {
                continue;
            }
            if state.active_account_id.as_deref() == Some(record.id.as_str())
                && batch.ready.iter().any(|c| c.row_id == record.id)
            {
                continue;
            }
            let Some(mut login) = stored.remove(&record.id) else { continue };
            let now = Utc::now();
            if login.is_expired(&now)
                && login.refresh_token.is_some()
                && let Some(refreshed) = self.refresh_inactive_slot(&record.id, &login)
            {
                login = refreshed;
            }
            let now = Utc::now();
            let Some(token) = login.valid_access_token(&now) else {
                if login.is_expired(&now) && login.refresh_token.as_deref().is_none_or(str::is_empty) {
                    batch.auth_rejected.push(record.id.clone());
                }
                continue;
            };
            batch.ready.push(UsageCredential {
                row_id: record.id.clone(),
                identity: record.identity.clone(),
                access_token: token,
                account_id: None,
                account_track: login.plan.clone().or_else(|| record.plan.clone()),
            });
        }
        batch
    }

    /// Temporarily loads `stored` into the live keyring (matching its unified/legacy slot),
    /// runs `agy models` to let the official CLI refresh its expired 1-hour Google access token,
    /// saves the refreshed secret back into `slot`, and unconditionally restores the previous live
    /// keyring and marker file.
    fn refresh_inactive_slot(&self, slot: &str, stored: &AgyKeyringLogin) -> Option<AgyKeyringLogin> {
        struct RestoreGuard<'a> {
            manager: &'a AgyAccountManager,
            previous: LiveSnapshot,
        }
        impl Drop for RestoreGuard<'_> {
            fn drop(&mut self) {
                self.manager.restore_live(&self.previous);
            }
        }

        let previous = self.snapshot_live().ok()?;
        let _guard = RestoreGuard { manager: self, previous };
        self.write_live_login(stored).ok()?;
        self.refresh_live_token();
        let refreshed = self.read_live().ok()??;
        if !refreshed.identity.matches(&stored.identity) {
            return None;
        }
        if refreshed.raw_secret != stored.raw_secret {
            let _ = self.managed.write(MANAGED_SERVICE, slot, &refreshed.raw_secret);
        }
        Some(refreshed)
    }

    /// Nudges `agy` to refresh its expired OAuth access token in the OS keyring.
    fn refresh_live_token(&self) {
        let arguments = ["agy", "models"].map(String::from);
        let options = RunOptions::with_timeout(Duration::from_secs(15));
        let _ = self.runner.run_cli(&arguments, &BTreeMap::new(), options);
    }

    // MARK: - Actions

    pub fn add_account(
        &self,
        on_sign_in_url: LineHandler,
        on_needs_code: Arc<dyn Fn() + Send + Sync>,
        stdin: &StdinChannel,
        cancel: &CancelToken,
    ) -> AccountResult<ManagedAccountRecord> {
        let previous = self.prepare_live_for_sign_in()?;
        let login = match self.run_sign_in(on_sign_in_url, on_needs_code, stdin, cancel) {
            Ok(login) => login,
            Err(error) => {
                self.restore_live(&previous);
                return Err(error);
            }
        };
        let _serial = self.serial();
        match self.commit_new_account(login) {
            Ok(record) => Ok(record),
            Err(error) => {
                self.restore_live(&previous);
                Err(error)
            }
        }
    }

    pub fn reauthenticate(
        &self,
        account_id: &str,
        on_sign_in_url: LineHandler,
        on_needs_code: Arc<dyn Fn() + Send + Sync>,
        stdin: &StdinChannel,
        cancel: &CancelToken,
    ) -> AccountResult<()> {
        if !self.state().accounts.iter().any(|record| record.id == account_id) {
            return Err(AgyAccountError::UnknownAccount.into());
        }
        let previous = self.prepare_live_for_sign_in()?;
        let login = match self.run_sign_in(on_sign_in_url, on_needs_code, stdin, cancel) {
            Ok(login) => login,
            Err(error) => {
                self.restore_live(&previous);
                return Err(error);
            }
        };
        let _serial = self.serial();
        match self.commit_reauthentication(account_id, login, &previous) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.restore_live(&previous);
                Err(error)
            }
        }
    }

    /// Switches `agy`'s live keyring to `account_id`.
    pub fn select(&self, account_id: &str) -> AccountResult<()> {
        let _serial = self.serial();
        self.select_now(account_id)
    }

    pub fn remove(&self, account_id: &str) -> AccountResult<()> {
        let _serial = self.serial();
        if let Ok(live) = self.read_live() {
            let _ = self.sync_live(live.as_ref());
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

    fn prepare_live_for_sign_in(&self) -> AccountResult<LiveSnapshot> {
        let _serial = self.serial();
        let _ = self.migrate_legacy_default_and_dedupe();
        let snapshot = self.snapshot_live()?;
        let live = self.parse_snapshot(&snapshot);
        self.sync_live(live.as_ref())?;
        Ok(snapshot)
    }

    fn snapshot_live(&self) -> AccountResult<LiveSnapshot> {
        let unified_secret = self.live_keyring.read(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT)?;
        let legacy_secret = self.live_keyring.read(LIVE_SERVICE, LIVE_ACCOUNT)?;
        let unified_flag = self.paths.agy_unified_session_flag().exists();
        Ok(LiveSnapshot { unified_secret, legacy_secret, unified_flag })
    }

    fn parse_snapshot(&self, snapshot: &LiveSnapshot) -> Option<AgyKeyringLogin> {
        let parse_unified = || {
            let mut login = AgyKeyringLogin::parse(snapshot.unified_secret.as_deref()?)?;
            login.unified = true;
            Some(login)
        };
        let parse_legacy = || AgyKeyringLogin::parse(snapshot.legacy_secret.as_deref()?);
        if snapshot.unified_flag {
            parse_unified().or_else(parse_legacy)
        } else {
            parse_legacy().or_else(parse_unified)
        }
    }

    fn set_unified_flag(&self, present: bool) -> AccountResult<()> {
        let flag = self.paths.agy_unified_session_flag();
        if present {
            if let Some(parent) = flag.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&flag, b"")?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let _ = fs::set_permissions(&flag, fs::Permissions::from_mode(0o600));
            }
        } else {
            match fs::remove_file(&flag) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
    }

    /// Mirrors `agy`'s `slottedTokenStorage.SaveToken`: writes `login` into the slot
    /// matching `login.unified`, updates `~/.gemini/antigravity-unified-session`, and
    /// clears the opposite slot so `agy` unambiguously loads `login`.
    fn write_live_login(&self, login: &AgyKeyringLogin) -> AccountResult<()> {
        if login.unified {
            self.live_keyring.write(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT, &login.raw_secret)?;
            self.set_unified_flag(true)?;
            let _ = self.live_keyring.delete(LIVE_SERVICE, LIVE_ACCOUNT);
        } else {
            self.live_keyring.write(LIVE_SERVICE, LIVE_ACCOUNT, &login.raw_secret)?;
            self.set_unified_flag(false)?;
            let _ = self.live_keyring.delete(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT);
        }
        Ok(())
    }

    fn restore_live(&self, previous: &LiveSnapshot) {
        match previous.unified_secret.as_deref() {
            Some(secret) => {
                let _ = self.live_keyring.write(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT, secret);
            }
            None => {
                let _ = self.live_keyring.delete(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT);
            }
        }
        match previous.legacy_secret.as_deref() {
            Some(secret) => {
                let _ = self.live_keyring.write(LIVE_SERVICE, LIVE_ACCOUNT, secret);
            }
            None => {
                let _ = self.live_keyring.delete(LIVE_SERVICE, LIVE_ACCOUNT);
            }
        }
        let _ = self.set_unified_flag(previous.unified_flag);
    }

    fn run_sign_in(
        &self,
        on_sign_in_url: LineHandler,
        on_needs_code: Arc<dyn Fn() + Send + Sync>,
        stdin: &StdinChannel,
        cancel: &CancelToken,
    ) -> AccountResult<AgyKeyringLogin> {
        let stdin_for_line = stdin.clone();
        let plan_selection_required = Arc::new(AtomicBool::new(false));
        let plan_flag = Arc::clone(&plan_selection_required);
        let on_line: LineHandler = Arc::new(move |line: &str| {
            if let Some(url) = first_url(line) {
                on_sign_in_url(&url);
            }
            if line_requests_auth_code(line) {
                on_needs_code();
            }
            if line_requests_plan_selection(line) {
                plan_flag.store(true, Ordering::SeqCst);
                stdin_for_line.close();
            }
        });
        let options = RunOptions {
            stdin_channel: Some(stdin.clone()),
            on_output_line: Some(on_line),
            cancel: Some(cancel.clone()),
            ..RunOptions::with_timeout(Duration::from_secs(600))
        };
        // `agy login` supports both unified Google sessions (agy 1.5.32+) and legacy OAuth,
        // opening the browser via loopback by default and falling back to manual code entry
        // when browser sign-in is unavailable.
        let arguments = ["agy", "login"].map(String::from);
        let result = self.runner.run_cli(&arguments, &BTreeMap::new(), options)?;
        if plan_selection_required.load(Ordering::SeqCst) {
            return Err(AgyAccountError::LoginFailed(
                "This Google account has multiple Antigravity plans. Run 'agy login' in a terminal to choose a plan, then refresh Soprano.".into(),
            )
            .into());
        }
        if !result.succeeded() {
            return Err(AgyAccountError::LoginFailed(result.failure_message_running("agy")).into());
        }
        let snapshot = self.snapshot_live()?;
        if snapshot.unified_secret.is_none() && snapshot.legacy_secret.is_none() {
            return Err(AgyAccountError::NoCredentials.into());
        }
        self.parse_snapshot(&snapshot).ok_or_else(|| AgyAccountError::NoIdentity.into())
    }

    fn commit_new_account(&self, login: AgyKeyringLogin) -> AccountResult<ManagedAccountRecord> {
        let state = self.state();
        if state.accounts.iter().any(|record| record.identity.matches(&login.identity)) {
            return Err(AgyAccountError::Duplicate(login.identity.email).into());
        }
        let now = Utc::now();
        let record = ManagedAccountRecord {
            id: uuid::Uuid::new_v4().to_string().to_uppercase(),
            identity: login.identity,
            organization_name: None,
            plan: login.plan,
            created_at: now,
            last_authenticated_at: now,
        };
        self.managed.write(MANAGED_SERVICE, &record.id, &login.raw_secret)?;
        self.update(|state| {
            state.accounts.push(record.clone());
            state.active_account_id = Some(record.id.clone());
        });
        Ok(record)
    }

    fn commit_reauthentication(
        &self,
        account_id: &str,
        login: AgyKeyringLogin,
        previous: &LiveSnapshot,
    ) -> AccountResult<()> {
        let Some(record) = self.state().accounts.into_iter().find(|record| record.id == account_id) else {
            return Err(AgyAccountError::UnknownAccount.into());
        };
        if !login.identity.matches(&record.identity) {
            return Err(AgyAccountError::WrongAccount {
                expected: record.identity.email,
                signed_in: login.identity.email,
            }
            .into());
        }
        self.managed.write(MANAGED_SERVICE, account_id, &login.raw_secret)?;
        self.update(|state| {
            if let Some(record) = state.accounts.iter_mut().find(|record| record.id == account_id) {
                record.last_authenticated_at = Utc::now();
                if login.plan.is_some() {
                    record.plan = login.plan.clone();
                }
            }
        });
        if self.state().active_account_id.as_deref() != Some(account_id) {
            self.restore_live(previous);
        }
        Ok(())
    }

    fn select_now(&self, account_id: &str) -> AccountResult<()> {
        let snapshot = self.snapshot_live()?;
        let live = self.parse_snapshot(&snapshot);
        self.sync_live(live.as_ref())?;
        let state = self.state();
        let Some(record) = state.accounts.iter().find(|record| record.id == account_id) else {
            return Err(AgyAccountError::UnknownAccount.into());
        };
        let live_slot_aligned = live.as_ref().is_some_and(|l| {
            l.identity.matches(&record.identity)
                && l.unified == snapshot.unified_flag
                && if l.unified {
                    snapshot.unified_secret.is_some() && snapshot.legacy_secret.is_none()
                } else {
                    snapshot.legacy_secret.is_some() && snapshot.unified_secret.is_none()
                }
        });
        if state.active_account_id.as_deref() == Some(account_id) && live_slot_aligned {
            return Ok(());
        }
        let Some(stored) = self.read_stored(account_id)? else {
            return Err(AgyAccountError::MissingCredentials(record.identity.email.clone()).into());
        };
        self.write_live_login(&stored)?;
        self.update(|state| state.active_account_id = Some(account_id.to_owned()));
        Ok(())
    }

    // MARK: - Keyring, Migration & Reconciliation

    /// The login `agy` would load. Reads the slot the marker file names, and the other one only
    /// when that holds no login, so a normal refresh costs one keyring read.
    fn read_live(&self) -> AccountResult<Option<AgyKeyringLogin>> {
        let unified_first = self.paths.agy_unified_session_flag().exists();
        for unified in [unified_first, !unified_first] {
            let account = if unified { LIVE_UNIFIED_ACCOUNT } else { LIVE_ACCOUNT };
            let secret = self.live_keyring.read(LIVE_SERVICE, account)?;
            if let Some(mut login) = secret.as_deref().and_then(AgyKeyringLogin::parse) {
                login.unified |= unified;
                return Ok(Some(login));
            }
        }
        Ok(None)
    }

    fn read_stored(&self, slot: &str) -> AccountResult<Option<AgyKeyringLogin>> {
        let Some(secret) = self.managed.read(MANAGED_SERVICE, slot)? else { return Ok(None) };
        Ok(AgyKeyringLogin::parse(&secret))
    }

    /// Migrates any legacy `system-default` Keychain slot into the flat `accounts`
    /// list and removes duplicate entries for the same email. Runs at most once per
    /// manager instance.
    fn migrate_legacy_default_and_dedupe(&self) -> AccountResult<()> {
        if self.migrated.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        if let Ok(Some(legacy)) = self.read_stored(LEGACY_DEFAULT_SLOT) {
            let state = self.state();
            if let Some(existing) = state.accounts.iter().find(|r| r.identity.matches(&legacy.identity)) {
                if self.read_stored(&existing.id).ok().flatten().is_none() {
                    let _ = self.managed.write(MANAGED_SERVICE, &existing.id, &legacy.raw_secret);
                }
            } else {
                let now = Utc::now();
                let record = ManagedAccountRecord {
                    id: uuid::Uuid::new_v4().to_string().to_uppercase(),
                    identity: legacy.identity,
                    organization_name: None,
                    plan: legacy.plan,
                    created_at: now,
                    last_authenticated_at: now,
                };
                if self.managed.write(MANAGED_SERVICE, &record.id, &legacy.raw_secret).is_ok() {
                    self.update(|state| state.accounts.insert(0, record));
                }
            }
            let _ = self.managed.delete(MANAGED_SERVICE, LEGACY_DEFAULT_SLOT);
        }
        if self.state().system_default.is_some() {
            self.update(|state| state.system_default = None);
        }

        // Deduplicate any repeated identities, keeping the entry with stored credentials.
        let state = self.state();
        let mut kept: Vec<ManagedAccountRecord> = Vec::with_capacity(state.accounts.len());
        let mut drop_ids: Vec<String> = Vec::new();
        for record in state.accounts {
            if let Some(pos) = kept.iter().position(|existing| existing.identity.matches(&record.identity)) {
                let existing_ok = self.read_stored(&kept[pos].id).ok().flatten().is_some();
                let candidate_ok = self.read_stored(&record.id).ok().flatten().is_some();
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

    /// Reconciles the live keyring login into `state.accounts`: updates stored tokens
    /// when the account is already known, or auto-imports it if it is a new login.
    /// Returns the synced account's id and login so callers can reuse it without
    /// re-reading that keyring slot.
    fn sync_live(&self, live: Option<&AgyKeyringLogin>) -> AccountResult<Option<(String, AgyKeyringLogin)>> {
        let Some(live) = live else {
            return Ok(None);
        };
        let state = self.state();
        if let Some(existing) = state.accounts.iter().find(|r| r.identity.matches(&live.identity)) {
            let stored = self.read_stored(&existing.id)?;
            if !stored.as_ref().is_some_and(|s| s.same_tokens(live)) {
                self.managed.write(MANAGED_SERVICE, &existing.id, &live.raw_secret)?;
            }
            let existing_id = existing.id.clone();
            self.update(|state| {
                state.active_account_id = Some(existing_id.clone());
                if let Some(record) = state.accounts.iter_mut().find(|r| r.id == existing_id)
                    && live.plan.is_some()
                {
                    record.plan = live.plan.clone();
                }
            });
            Ok(Some((existing_id, live.clone())))
        } else {
            let now = Utc::now();
            let record = ManagedAccountRecord {
                id: uuid::Uuid::new_v4().to_string().to_uppercase(),
                identity: live.identity.clone(),
                organization_name: None,
                plan: live.plan.clone(),
                created_at: now,
                last_authenticated_at: now,
            };
            self.managed.write(MANAGED_SERVICE, &record.id, &live.raw_secret)?;
            let id = record.id.clone();
            self.update(|state| {
                state.accounts.push(record.clone());
                state.active_account_id = Some(record.id.clone());
            });
            Ok(Some((id, live.clone())))
        }
    }
}

/// Whether a line of `agy login` output indicates it switched to manual authorization-code entry
/// (e.g. over SSH or on headless Linux).
fn line_requests_auth_code(line: &str) -> bool {
    let lower = stripping_terminal_codes(line).to_ascii_lowercase();
    lower.contains("manual code entry")
        || lower.contains("paste the authorization code")
        || lower.contains("enter the authorization code")
}

/// Whether a line of `agy login` output is prompting to choose between multiple billing plans.
fn line_requests_plan_selection(line: &str) -> bool {
    let lower = stripping_terminal_codes(line).to_ascii_lowercase();
    lower.contains("select a plan for") || lower.contains("enter plan number")
}

/// Helper for encoding a JSON keyring payload with `go-keyring-base64:` prefix (used in tests).
#[cfg(test)]
pub(crate) fn encode_go_keyring(object: &crate::files::JsonObject) -> String {
    format!("{GO_KEYRING_BASE64_PREFIX}{}", BASE64.encode(files::json_string(object).as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;
    use serde_json::json;
    use soprano_platform::StateStore;

    /// Refreshing an expired token runs `agy models`: with this shell it fails, so tests never
    /// run the installed `agy` against the real keyring.
    const NO_SHELL: &str = "/nonexistent/shell";

    fn keyring_blob(email: &str, access: &str, refresh: &str, expiry: &str) -> String {
        keyring_blob_with_unified(email, access, refresh, expiry, false)
    }

    fn keyring_blob_with_unified(
        email: &str,
        access: &str,
        refresh: &str,
        expiry: &str,
        unified: bool,
    ) -> String {
        let mut obj = json!({
            "token": {
                "access_token": access,
                "token_type": "Bearer",
                "refresh_token": refresh,
                "expiry": expiry,
                "expires_in": 3599
            },
            "auth_method": "consumer",
            "id_token_email": email
        });
        if unified {
            obj.as_object_mut().unwrap().insert("unified".into(), json!(true));
        }
        encode_go_keyring(obj.as_object().unwrap())
    }

    fn test_paths(dir: &tempfile::TempDir) -> AccountPaths {
        AccountPaths::new(dir.path().join("home"), dir.path().join("support"))
    }

    #[test]
    fn parses_go_keyring_base64_and_plain_json_antigravity_logins() {
        let blob = keyring_blob("ada@example.com", "ya29.tok", "1//ref", "2099-01-01T00:00:00Z");
        let parsed = AgyKeyringLogin::parse(&blob).expect("parsed");
        assert_eq!(parsed.identity.email, "ada@example.com");
        assert_eq!(parsed.plan.as_deref(), Some("consumer"));
        assert!(!parsed.unified);
        assert_eq!(parsed.access_token.as_deref(), Some("ya29.tok"));
        assert_eq!(parsed.refresh_token.as_deref(), Some("1//ref"));
        assert!(parsed.valid_access_token(&Utc::now()).is_some());

        let unified_blob =
            keyring_blob_with_unified("ada@example.com", "ya29.uni", "1//ref", "2099-01-01T00:00:00Z", true);
        let parsed_unified = AgyKeyringLogin::parse(&unified_blob).expect("unified");
        assert!(parsed_unified.unified);

        let expired = keyring_blob("ada@example.com", "ya29.old", "1//ref", "2020-01-01T00:00:00Z");
        let parsed_expired = AgyKeyringLogin::parse(&expired).expect("expired");
        assert!(parsed_expired.valid_access_token(&Utc::now()).is_none());
    }

    #[test]
    fn imports_live_login_switches_between_flat_accounts_and_reconciles_rotated_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        let store = AccountStateStore::new(StateStore::in_memory());
        let keyring = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());
        let first_blob = keyring_blob("first@gmail.com", "tok-first", "ref-first", "2099-01-01T00:00:00Z");
        keyring.write(LIVE_SERVICE, LIVE_ACCOUNT, &first_blob).unwrap();

        let manager = AgyAccountManager::new(
            store,
            Arc::clone(&keyring) as Arc<dyn SecretStore>,
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::new(NO_SHELL),
            paths,
        );

        let initial = manager.list();
        assert_eq!(initial.accounts.len(), 1);
        assert_eq!(initial.accounts[0].identity.email, "first@gmail.com");
        let first_id = initial.accounts[0].id.clone();
        assert_eq!(initial.selected_account_id.as_deref(), Some(first_id.as_str()));

        // Commit a second account and verify both appear in one flat list with usage credentials.
        let work_blob = keyring_blob("work@gmail.com", "tok-work", "ref-work", "2099-01-01T00:00:00Z");
        keyring.write(LIVE_SERVICE, LIVE_ACCOUNT, &work_blob).unwrap();
        let second = manager.commit_new_account(AgyKeyringLogin::parse(&work_blob).unwrap()).unwrap();
        assert_eq!(manager.list().accounts.len(), 2);
        assert_eq!(manager.list().selected_account_id.as_deref(), Some(second.id.as_str()));

        let creds = manager.usage_credentials();
        let tokens: Vec<(&str, &str)> =
            creds.ready.iter().map(|c| (c.identity.email.as_str(), c.access_token.as_str())).collect();
        assert!(tokens.contains(&("work@gmail.com", "tok-work")));
        assert!(tokens.contains(&("first@gmail.com", "tok-first")));

        // Switch back to the first account -> restores first_blob into live keyring.
        manager.select(&first_id).unwrap();
        assert_eq!(keyring.read(LIVE_SERVICE, LIVE_ACCOUNT).unwrap().as_deref(), Some(first_blob.as_str()));
        assert_eq!(manager.list().selected_account_id.as_deref(), Some(first_id.as_str()));

        // Simulate `agy` refreshing the live token and reconcile.
        let refreshed_blob =
            keyring_blob("first@gmail.com", "tok-first-2", "ref-first-2", "2099-01-02T00:00:00Z");
        keyring.write(LIVE_SERVICE, LIVE_ACCOUNT, &refreshed_blob).unwrap();
        let _ = manager.list();
        assert_eq!(
            managed.read(MANAGED_SERVICE, &first_id).unwrap().as_deref(),
            Some(refreshed_blob.as_str())
        );

        // Removing the active account switches to the remaining account.
        manager.remove(&first_id).unwrap();
        assert_eq!(keyring.read(LIVE_SERVICE, LIVE_ACCOUNT).unwrap().as_deref(), Some(work_blob.as_str()));
        assert_eq!(manager.list().accounts.len(), 1);
        assert_eq!(manager.list().accounts[0].identity.email, "work@gmail.com");
    }

    #[test]
    fn switches_between_unified_and_legacy_slots_and_updates_the_session_flag() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        let flag = paths.agy_unified_session_flag();
        let store = AccountStateStore::new(StateStore::in_memory());
        let keyring = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());

        // Start with a unified login (what `agy` 1.5.32+ writes): `antigravity-unified` + flag file.
        let unified_blob = keyring_blob_with_unified(
            "furkan@gmail.com",
            "tok-furkan",
            "ref-furkan",
            "2099-01-01T00:00:00Z",
            true,
        );
        keyring.write(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT, &unified_blob).unwrap();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();

        // Pre-existing legacy account in Soprano's managed store.
        let legacy_blob = keyring_blob("qzen@gmail.com", "tok-qzen", "ref-qzen", "2099-01-01T00:00:00Z");
        managed.write(MANAGED_SERVICE, "qzen-id", &legacy_blob).unwrap();
        let now = Utc::now();
        store.update(|state| {
            state.agy_cli.accounts.push(ManagedAccountRecord {
                id: "qzen-id".into(),
                identity: AccountIdentity::new("qzen@gmail.com", None),
                organization_name: None,
                plan: Some("consumer".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let manager = AgyAccountManager::new(
            store,
            Arc::clone(&keyring) as Arc<dyn SecretStore>,
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::new(NO_SHELL),
            paths,
        );

        // Listing imports the unified live account even though `gemini / antigravity` is absent.
        let list = manager.list();
        assert_eq!(list.accounts.len(), 2);
        let furkan_id = list
            .accounts
            .iter()
            .find(|r| r.identity.email == "furkan@gmail.com")
            .expect("unified account imported")
            .id
            .clone();
        assert_eq!(list.selected_account_id.as_deref(), Some(furkan_id.as_str()));

        // Switching to the legacy account writes `antigravity`, removes `antigravity-unified` and the flag.
        manager.select("qzen-id").unwrap();
        assert_eq!(keyring.read(LIVE_SERVICE, LIVE_ACCOUNT).unwrap().as_deref(), Some(legacy_blob.as_str()));
        assert_eq!(keyring.read(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT).unwrap(), None);
        assert!(!flag.exists());
        assert_eq!(manager.list().selected_account_id.as_deref(), Some("qzen-id"));

        // Switching back to the unified account writes `antigravity-unified`, recreates the flag, and clears legacy.
        manager.select(&furkan_id).unwrap();
        assert_eq!(
            keyring.read(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT).unwrap().as_deref(),
            Some(unified_blob.as_str())
        );
        assert_eq!(keyring.read(LIVE_SERVICE, LIVE_ACCOUNT).unwrap(), None);
        assert!(flag.exists());
        assert_eq!(manager.list().selected_account_id.as_deref(), Some(furkan_id.as_str()));
    }

    #[test]
    fn reads_only_the_live_slot_the_session_flag_names_while_it_holds_a_login() {
        struct RecordingStore {
            inner: MemorySecretStore,
            reads: Mutex<Vec<String>>,
        }
        impl SecretStore for RecordingStore {
            fn read(&self, service: &str, account: &str) -> Result<Option<String>, crate::SecretStoreError> {
                self.reads.lock().unwrap().push(account.to_owned());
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

        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        let flag = paths.agy_unified_session_flag();
        let live = Arc::new(RecordingStore { inner: MemorySecretStore::default(), reads: Mutex::default() });
        let expiry = "2099-01-01T00:00:00Z";
        let unified = keyring_blob_with_unified("uni@gmail.com", "tok-u", "ref-u", expiry, true);
        let legacy = keyring_blob("old@gmail.com", "tok-l", "ref-l", expiry);
        live.inner.write(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT, &unified).unwrap();
        live.inner.write(LIVE_SERVICE, LIVE_ACCOUNT, &legacy).unwrap();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();
        let manager = AgyAccountManager::new(
            AccountStateStore::new(StateStore::in_memory()),
            Arc::clone(&live) as Arc<dyn SecretStore>,
            Arc::new(MemorySecretStore::default()),
            CommandRunner::new(NO_SHELL),
            paths,
        );
        let read = || {
            let email = manager.read_live().unwrap().expect("login").identity.email;
            (email, std::mem::take(&mut *live.reads.lock().unwrap()))
        };

        assert_eq!(read(), ("uni@gmail.com".into(), vec![LIVE_UNIFIED_ACCOUNT.into()]));
        fs::remove_file(&flag).unwrap();
        assert_eq!(read(), ("old@gmail.com".into(), vec![LIVE_ACCOUNT.into()]));
        live.inner.delete(LIVE_SERVICE, LIVE_ACCOUNT).unwrap();
        assert_eq!(read(), ("uni@gmail.com".into(), vec![LIVE_ACCOUNT.into(), LIVE_UNIFIED_ACCOUNT.into()]));
    }

    #[test]
    fn upgrades_an_existing_legacy_account_when_agy_replaces_it_with_a_unified_login() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        let flag = paths.agy_unified_session_flag();
        let store = AccountStateStore::new(StateStore::in_memory());
        let keyring = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());

        let old_legacy = keyring_blob("furkan@gmail.com", "tok-same", "ref-same", "2099-01-01T00:00:00Z");
        managed.write(MANAGED_SERVICE, "furkan-id", &old_legacy).unwrap();
        let now = Utc::now();
        store.update(|state| {
            state.agy_cli.accounts.push(ManagedAccountRecord {
                id: "furkan-id".into(),
                identity: AccountIdentity::new("furkan@gmail.com", None),
                organization_name: None,
                plan: Some("consumer".into()),
                created_at: now,
                last_authenticated_at: now,
            });
            state.agy_cli.active_account_id = Some("furkan-id".into());
        });

        let new_unified = keyring_blob_with_unified(
            "furkan@gmail.com",
            "tok-same",
            "ref-same",
            "2099-01-01T00:00:00Z",
            true,
        );
        keyring.write(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT, &new_unified).unwrap();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();

        let manager = AgyAccountManager::new(
            store,
            Arc::clone(&keyring) as Arc<dyn SecretStore>,
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::new(NO_SHELL),
            paths,
        );

        let _ = manager.list();
        assert_eq!(
            managed.read(MANAGED_SERVICE, "furkan-id").unwrap().as_deref(),
            Some(new_unified.as_str())
        );
    }

    #[test]
    fn restores_unified_slot_and_flag_after_refreshing_an_inactive_legacy_account() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        let flag = paths.agy_unified_session_flag();
        let store = AccountStateStore::new(StateStore::in_memory());
        let keyring = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());

        let active_unified = keyring_blob_with_unified(
            "furkan@gmail.com",
            "tok-furkan",
            "ref-furkan",
            "2099-01-01T00:00:00Z",
            true,
        );
        keyring.write(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT, &active_unified).unwrap();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();

        let expired_legacy = keyring_blob("qzen@gmail.com", "tok-old", "ref-qzen", "2020-01-01T00:00:00Z");
        managed.write(MANAGED_SERVICE, "qzen-id", &expired_legacy).unwrap();
        let now = Utc::now();
        store.update(|state| {
            state.agy_cli.accounts.push(ManagedAccountRecord {
                id: "qzen-id".into(),
                identity: AccountIdentity::new("qzen@gmail.com", None),
                organization_name: None,
                plan: Some("consumer".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let manager = AgyAccountManager::new(
            store,
            Arc::clone(&keyring) as Arc<dyn SecretStore>,
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::new(NO_SHELL),
            paths,
        );

        let _ = manager.usage_credentials();
        // After refreshing the inactive legacy account, the active unified slot and flag remain intact.
        assert_eq!(
            keyring.read(LIVE_SERVICE, LIVE_UNIFIED_ACCOUNT).unwrap().as_deref(),
            Some(active_unified.as_str())
        );
        assert_eq!(keyring.read(LIVE_SERVICE, LIVE_ACCOUNT).unwrap(), None);
        assert!(flag.exists());
    }

    #[test]
    fn migrates_legacy_system_default_and_deduplicates_accounts() {
        let dir = tempfile::tempdir().unwrap();
        let paths = test_paths(&dir);
        let store = AccountStateStore::new(StateStore::in_memory());
        let keyring = Arc::new(MemorySecretStore::default());
        let managed = Arc::new(MemorySecretStore::default());
        let a_blob = keyring_blob("a@gmail.com", "tok-a", "ref-a", "2099-01-01T00:00:00Z");
        let b_blob = keyring_blob("b@gmail.com", "tok-b", "ref-b", "2099-01-01T00:00:00Z");
        keyring.write(LIVE_SERVICE, LIVE_ACCOUNT, &b_blob).unwrap();
        managed.write(MANAGED_SERVICE, LEGACY_DEFAULT_SLOT, &a_blob).unwrap();
        managed.write(MANAGED_SERVICE, "b-id", &b_blob).unwrap();
        let now = Utc::now();
        store.update(|state| {
            state.agy_cli.accounts.push(ManagedAccountRecord {
                id: "b-id".into(),
                identity: AccountIdentity::new("b@gmail.com", None),
                organization_name: None,
                plan: Some("consumer".into()),
                created_at: now,
                last_authenticated_at: now,
            });
            state.agy_cli.accounts.push(ManagedAccountRecord {
                id: "b-dup".into(),
                identity: AccountIdentity::new("b@gmail.com", None),
                organization_name: None,
                plan: Some("consumer".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let manager = AgyAccountManager::new(
            store,
            Arc::clone(&keyring) as Arc<dyn SecretStore>,
            Arc::clone(&managed) as Arc<dyn SecretStore>,
            CommandRunner::new(NO_SHELL),
            paths,
        );
        let list = manager.list();
        let emails: Vec<&str> = list.accounts.iter().map(|r| r.identity.email.as_str()).collect();
        assert_eq!(emails, ["a@gmail.com", "b@gmail.com"]);
        assert_eq!(managed.read(MANAGED_SERVICE, LEGACY_DEFAULT_SLOT).unwrap(), None);
    }
}
