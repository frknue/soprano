//! The one owner of account state the UI reads: it runs the Claude, Codex, and
//! Antigravity managers, fetches rate-limit usage in parallel, runs sign-ins
//! one at a time, and publishes Codex's active `CODEX_HOME` into
//! `AccountLaunchState`.
//!
//! UI-independent: work runs on background threads and every change is
//! published to observers as a whole `AccountsSnapshot`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use soprano_launch::command_runner::{CancelToken, CommandRunner, LineHandler, StdinChannel};
use soprano_platform::StateStore;

use crate::agy::{AgyAccountManager, AgyCredentialsSnapshot};
use crate::claude::{
    ClaudeCodeAccountManager, ClaudeCredentialsSnapshot, ClaudeTokenRefresher, ProfileLookup,
};
use crate::codex::{CodexAccountManager, CodexCredentialsSnapshot, CodexTokenRefresher};
use crate::error::AccountResult;
use crate::launch::AccountLaunchState;
use crate::models::{
    AccountList, AccountProvider, AccountUsage, AccountsSnapshot, CodexRedemption, PROBLEM_SESSION_EXPIRED,
    PendingLogin, Timestamp, seconds_between,
};
use crate::secrets::{SecretStore, platform_stores};
use crate::state::{
    AccountPaths, AccountState, AccountStateStore, parse_persisted_usage_key, persisted_usage_key,
};
use crate::usage_api::{self, ResetResult, UsageApiError, UsageCredential, UsageCredentialsBatch};

/// Background refresh cadence while Soprano is the active app (5 minutes).
pub const POLL_INTERVAL_SECONDS: f64 = 300.0;
/// Gentler background cadence for inactive Claude accounts (15 minutes) to stay
/// comfortably within Anthropic's `/api/oauth/usage` rate limit.
const INACTIVE_CLAUDE_POLL_INTERVAL_SECONDS: f64 = 900.0;
/// A non-forced refresh within this long of the last one does nothing.
pub const MINIMUM_REFRESH_INTERVAL_SECONDS: f64 = 30.0;
/// Default cooldown after an HTTP 429 rate-limit response without `Retry-After`.
const DEFAULT_RATE_LIMIT_BACKOFF_SECONDS: u64 = 120;
const MIN_RATE_LIMIT_BACKOFF_SECONDS: u64 = 30;
/// Respect provider `Retry-After` headers up to one hour (Anthropic sends up to 3600 s).
const MAX_RATE_LIMIT_BACKOFF_SECONDS: u64 = 3600;
/// Cooldown before background polling re-checks an HTTP 403 permission/billing block
/// so Soprano never escalates a 403 into a 1-hour 429.
const PERMISSION_DENIED_COOLDOWN_SECONDS: i64 = 900;
/// Persisted cached usage older than this is pruned on startup/save.
const MAX_PERSISTED_USAGE_AGE_SECONDS: f64 = 86_400.0;
const NOTICE_RATE_LIMITED: &str = "usage rate-limited";
const NOTICE_UNAVAILABLE: &str = "couldn’t load usage";

/// Receives every new snapshot, on the thread that changed it; a UI host
/// forwards it to its own thread.
pub type SnapshotObserver = Arc<dyn Fn(&AccountsSnapshot) + Send + Sync>;

/// Called after a provider's active credentials have been committed to disk/keyring
/// (never on the optimistic UI update before the switch writes, and never on the
/// initial startup refresh).
pub type SwitchObserver = Arc<dyn Fn(AccountProvider) + Send + Sync>;

/// Asks a provider for one account's usage.
pub(crate) type UsageFetcher =
    Arc<dyn Fn(AccountProvider, &UsageCredential) -> Result<AccountUsage, UsageApiError> + Send + Sync>;

/// One user action (select, remove) run on the serial action queue.
type Action = Box<dyn FnOnce(&Arc<Inner>) + Send>;

/// A cheap handle; clones observe and control the same accounts.
#[derive(Clone)]
pub struct AccountsController {
    inner: Arc<Inner>,
}

struct Inner {
    shared: Mutex<Shared>,
    idle: Condvar,
    observers: Mutex<BTreeMap<String, SnapshotObserver>>,
    switch_observers: Mutex<BTreeMap<String, SwitchObserver>>,
    /// Runs actions one after another in the order requested, so rapid clicks
    /// never apply out of order.
    actions: Mutex<Option<mpsc::Sender<Action>>>,
    store: AccountStateStore,
    paths: AccountPaths,
    launch_state: Arc<AccountLaunchState>,
    claude: ClaudeCodeAccountManager,
    codex: CodexAccountManager,
    agy: AgyAccountManager,
    usage: UsageFetcher,
}

#[derive(Default)]
struct Shared {
    snapshot: AccountsSnapshot,
    is_started: bool,
    is_refreshing: bool,
    /// A forced refresh asked for while one ran.
    refresh_again: bool,
    login_cancel: Option<CancelToken>,
    login_stdin: Option<StdinChannel>,
    /// Usage fetched straight from a provider, keyed by "(provider, identity key)".
    /// Only successful reports are cached so transient failures retry on the next refresh.
    direct_usage: HashMap<(AccountProvider, String), (Timestamp, AccountUsage)>,
    /// Per-account rate-limit cooldowns after HTTP 429 responses so neither
    /// background polls nor manual refreshes hammer an active `Retry-After` window.
    rate_limited_until: HashMap<(AccountProvider, String), Timestamp>,
    /// Consecutive HTTP 429 responses without a `Retry-After` header, for exponential backoff.
    rate_limit_streaks: HashMap<(AccountProvider, String), u32>,
    /// Per-account cooldowns after HTTP 403 permission/billing blocks (bypassed on manual
    /// forced refresh so users can re-check immediately after fixing billing/org settings).
    permission_denied_until: HashMap<(AccountProvider, String), Timestamp>,
    /// Per-account authentication problems detected at runtime (expired/revoked refresh
    /// token or rejected 401), keyed by `(provider, identity key)`.
    auth_problems: HashMap<(AccountProvider, String), String>,
    /// Non-fatal reason why usage is currently unavailable for a connected account.
    usage_notices: HashMap<(AccountProvider, String), String>,
    /// Snapshots changed since observers were last told.
    notify_pending: bool,
    /// A thread is telling observers; others leave the newest snapshot to it.
    is_notifying: bool,
    /// Background jobs still running.
    jobs: usize,
    /// Last active account id observed on disk/keyring per provider, so startup never
    /// spuriously fires switch observers and external switches are detected on refresh.
    committed_active: HashMap<AccountProvider, Option<String>>,
}

impl Shared {
    fn from_persisted(state: &AccountState, now: Timestamp) -> Self {
        let mut shared = Self::default();
        for (raw_key, usage) in &state.cached_usage {
            let Some((provider, identity_key)) = parse_persisted_usage_key(raw_key) else {
                continue;
            };
            if seconds_between(&usage.fetched_at, &now) <= MAX_PERSISTED_USAGE_AGE_SECONDS {
                shared.direct_usage.insert((provider, identity_key), (usage.fetched_at, usage.clone()));
            }
        }
        for (raw_key, until) in &state.rate_limited_until {
            let Some((provider, identity_key)) = parse_persisted_usage_key(raw_key) else {
                continue;
            };
            if *until > now {
                shared.rate_limited_until.insert((provider, identity_key), *until);
            }
        }
        shared
    }
}

#[cfg(test)]
pub(crate) struct ControllerParts {
    pub store: AccountStateStore,
    pub paths: AccountPaths,
    pub runner: CommandRunner,
    pub claude_keychain: Option<Arc<dyn SecretStore>>,
    pub secrets: Arc<dyn SecretStore>,
    pub launch_state: Arc<AccountLaunchState>,
    pub profile: ProfileLookup,
    pub usage: UsageFetcher,
    pub refresh_claude: ClaudeTokenRefresher,
}

impl AccountsController {
    /// The app's accounts controller: persists managed account metadata in
    /// `store` (key `soprano-accounts`), uses the user's real homes and secret
    /// stores, and publishes Codex's active home into `AccountLaunchState::shared()`.
    /// Call `start()` once.
    pub fn new(store: StateStore) -> Self {
        let stores = platform_stores();
        Self::build(
            AccountStateStore::new(store),
            AccountPaths::live(),
            CommandRunner::default(),
            stores.claude_keychain,
            stores.secrets,
            AccountLaunchState::shared(),
            Arc::new(|token: &str| usage_api::claude_profile(token).ok()),
            Arc::new(|provider: AccountProvider, credential: &UsageCredential| match provider {
                AccountProvider::Claude => usage_api::claude_usage(&credential.access_token),
                AccountProvider::Codex => {
                    usage_api::codex_usage(&credential.access_token, credential.account_id.as_deref())
                }
                AccountProvider::Antigravity => usage_api::antigravity_usage_with_track(
                    &credential.access_token,
                    credential.account_track.as_deref(),
                ),
            }),
            Arc::new(|token: &str, scopes: &[String]| {
                usage_api::refresh_claude_token_with_scopes(token, scopes)
            }),
            Arc::new(|token: &str| usage_api::refresh_codex_token(token)),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_parts(parts: ControllerParts) -> Self {
        Self::build(
            parts.store,
            parts.paths,
            parts.runner,
            parts.claude_keychain,
            parts.secrets,
            parts.launch_state,
            parts.profile,
            parts.usage,
            parts.refresh_claude,
            Arc::new(|_| Err(UsageApiError::Unreadable)),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        store: AccountStateStore,
        paths: AccountPaths,
        runner: CommandRunner,
        claude_keychain: Option<Arc<dyn SecretStore>>,
        secrets: Arc<dyn SecretStore>,
        launch_state: Arc<AccountLaunchState>,
        profile: ProfileLookup,
        usage: UsageFetcher,
        refresh_claude: ClaudeTokenRefresher,
        refresh_codex: CodexTokenRefresher,
    ) -> Self {
        let agy_keyring = claude_keychain.clone().unwrap_or_else(|| Arc::clone(&secrets));
        let claude = ClaudeCodeAccountManager::new(
            store.clone(),
            claude_keychain,
            Arc::clone(&secrets),
            runner.clone(),
            paths.clone(),
            profile,
        )
        .with_token_refresher(refresh_claude);
        let codex = CodexAccountManager::new(store.clone(), runner.clone(), paths.clone())
            .with_token_refresher(refresh_codex);
        let agy = AgyAccountManager::new(store.clone(), agy_keyring, secrets, runner, paths.clone());
        let shared = Shared::from_persisted(&store.state(), Utc::now());
        let inner = Arc::new(Inner {
            shared: Mutex::new(shared),
            idle: Condvar::new(),
            observers: Mutex::new(BTreeMap::new()),
            switch_observers: Mutex::new(BTreeMap::new()),
            actions: Mutex::new(None),
            store,
            paths,
            launch_state,
            claude,
            codex,
            agy,
            usage,
        });
        Self { inner }
    }

    /// Called once at launch: publishes the active Codex home and loads all
    /// providers' accounts and usage.
    pub fn start(&self) {
        {
            let mut shared = self.inner.lock();
            if shared.is_started {
                return;
            }
            shared.is_started = true;
        }
        self.inner.publish_launch_state();
        self.refresh(true);
    }

    pub fn snapshot(&self) -> AccountsSnapshot {
        self.inner.lock().snapshot.clone()
    }

    pub fn add_observer(&self, id: &str, handler: SnapshotObserver) {
        lock(&self.inner.observers).insert(id.to_owned(), handler);
    }

    pub fn remove_observer(&self, id: &str) {
        lock(&self.inner.observers).remove(id);
    }

    pub fn add_switch_observer(&self, id: &str, handler: SwitchObserver) {
        lock(&self.inner.switch_observers).insert(id.to_owned(), handler);
    }

    pub fn remove_switch_observer(&self, id: &str) {
        lock(&self.inner.switch_observers).remove(id);
    }

    // MARK: - Refresh

    /// Re-reads every provider's accounts and usage in the background. Without
    /// `force`, a refresh within 30 s of the last one is skipped.
    pub fn refresh(&self, force: bool) {
        Inner::refresh(&self.inner, force);
    }

    /// Refreshes when the last refresh is at least 5 minutes old, or
    /// there was none. Returns whether a refresh started.
    pub fn refresh_due(&self, now: Timestamp) -> bool {
        let due = {
            let shared = self.inner.lock();
            !shared.is_refreshing
                && shared.snapshot.redeeming.is_none()
                && shared
                    .snapshot
                    .last_refresh
                    .is_none_or(|last| seconds_between(&last, &now) >= POLL_INTERVAL_SECONDS)
        };
        if due {
            self.refresh(false);
        }
        due
    }

    // MARK: - Sign-in

    pub fn add_account(&self, provider: AccountProvider) {
        Inner::start_sign_in(&self.inner, provider, None);
    }

    pub fn reauthenticate(&self, provider: AccountProvider, account_id: &str) {
        Inner::start_sign_in(&self.inner, provider, Some(account_id.to_owned()));
    }

    pub fn cancel_login(&self) {
        if let Some(token) = &self.inner.lock().login_cancel {
            token.cancel();
        }
    }

    /// Sends an authorization code or callback URL to a running interactive sign-in
    /// (`agy login` when it falls back to manual code entry).
    pub fn submit_login_code(&self, code: &str) {
        let trimmed = code.trim();
        if trimmed.is_empty() {
            return;
        }
        let stdin = self.inner.mutate_shared(|shared| {
            let stdin = shared.login_stdin.clone()?;
            if let Some(pending) = shared.snapshot.pending_login.as_mut() {
                pending.code_submitted = true;
            }
            Some(stdin)
        });
        if let Some(stdin) = stdin {
            stdin.send(format!("{trimmed}\n").into_bytes());
        }
    }

    // MARK: - Selection and removal

    /// Switches `provider` to `account_id`. Updates the snapshot immediately so
    /// one-click switching feels instantaneous, then runs the real switch on
    /// the serial action queue.
    pub fn select(&self, provider: AccountProvider, account_id: &str) {
        self.inner.mutate(|snapshot| {
            if let Some(entry) = snapshot.lists.get_mut(&provider) {
                entry.selected_account_id = Some(account_id.to_owned());
            }
            snapshot.errors.remove(&provider);
        });
        let account_id = account_id.to_owned();
        Inner::perform(&self.inner, provider, true, move |inner| match provider {
            AccountProvider::Claude => inner.claude.select(&account_id),
            AccountProvider::Codex => inner.codex.select(&account_id),
            AccountProvider::Antigravity => inner.agy.select(&account_id),
        });
    }

    pub fn remove(&self, provider: AccountProvider, account_id: &str) {
        let account_id = account_id.to_owned();
        Inner::perform(&self.inner, provider, false, move |inner| match provider {
            AccountProvider::Claude => inner.claude.remove(&account_id),
            AccountProvider::Codex => inner.codex.remove(&account_id),
            AccountProvider::Antigravity => inner.agy.remove(&account_id),
        });
    }

    /// Only called after the user confirms a specific banked reset.
    pub fn redeem_codex_reset(&self, request: CodexRedemption) {
        self.redeem_with(request, usage_api::redeem_codex_reset);
    }

    fn redeem_with(
        &self,
        request: CodexRedemption,
        redeem: impl FnOnce(&UsageCredential, &str) -> Result<ResetResult, UsageApiError> + Send + 'static,
    ) {
        let provider = AccountProvider::Codex;
        let accepted = self.inner.mutate_shared(|shared| {
            let snapshot = &mut shared.snapshot;
            if snapshot.redeeming.is_some() {
                return false;
            }
            if snapshot.is_refreshing || snapshot.pending_login.is_some() || !request.is_available(snapshot) {
                snapshot.errors.insert(
                    provider,
                    "Check the latest Codex usage and select an available reset again.".into(),
                );
                return false;
            }
            snapshot.errors.remove(&provider);
            snapshot.redeeming = Some(request.clone());
            true
        });
        if !accepted {
            return;
        }
        self.inner.enqueue(Box::new(move |inner| {
            // Resolve the original row again on the action queue. In particular,
            // ~/.codex can have been replaced by a login outside Soprano.
            let credential = inner
                .codex
                .usage_credentials()
                .ready
                .into_iter()
                .find(|c| c.row_id == request.row_id && c.identity.key() == request.identity.key());
            let result = match credential {
                Some(cred) if request.is_available(&inner.lock().snapshot) => {
                    match redeem(&cred, &request.credit_id) {
                        Ok(ResetResult::Reset | ResetResult::AlreadyRedeemed) => Ok(()),
                        Ok(ResetResult::NothingToReset) => {
                            Err("No Codex limit qualifies for a reset right now.")
                        }
                        Ok(ResetResult::NoCredit) => Err("This Codex reset is no longer available."),
                        Err(UsageApiError::Http(401 | 403)) => {
                            Err("Codex denied this reset. Check your login and workspace.")
                        }
                        Err(_) => Err("Couldn’t confirm the reset. Check Codex usage before trying again."),
                    }
                }
                _ => Err("The login or reset changed. Check the account and refresh usage."),
            };
            // Invalidate only this login, including on ambiguous transport errors.
            // Never retry the POST or derive new quotas from the old report.
            inner.lock().direct_usage.remove(&(provider, request.identity.key()));
            inner.persist_usage_state();
            inner.refresh_lists_keeping_cached_usage(None);
            let again = inner.mutate_shared(|shared| {
                shared.snapshot.redeeming = None;
                match result {
                    Ok(()) => shared.snapshot.last_reset = Some(request),
                    Err(message) => {
                        shared
                            .snapshot
                            .errors
                            .insert(provider, format!("{} · {message}", request.identity.email));
                    }
                }
                std::mem::take(&mut shared.refresh_again)
            });
            if again {
                inner.refresh(true);
            }
        }));
    }

    pub fn dismiss_error(&self, provider: AccountProvider) {
        self.inner.mutate(|snapshot| {
            snapshot.errors.remove(&provider);
        });
    }

    /// Waits up to `timeout` for every background refresh and action to end.
    pub fn wait_until_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut shared = self.inner.lock();
        while shared.jobs > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            shared =
                self.inner.idle.wait_timeout(shared, remaining).map_or_else(|e| e.into_inner().0, |r| r.0);
        }
        true
    }
}

impl CodexRedemption {
    fn is_available(&self, snapshot: &AccountsSnapshot) -> bool {
        snapshot.last_reset.as_ref() != Some(self)
            && snapshot
                .lists
                .get(&AccountProvider::Codex)
                .and_then(|list| {
                    list.accounts.iter().find(|row| {
                        row.id == self.row_id
                            && row.identity.key() == self.identity.key()
                            && row.problem.is_none()
                    })
                })
                .and_then(|row| row.usage.as_ref()?.resets.as_ref())
                .is_some_and(|resets| {
                    resets.available > 0
                        && resets.credits.iter().any(|credit| {
                            credit.id == self.credit_id
                                && credit.expires_at.is_none_or(|expiry| expiry > Utc::now())
                        })
                })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared)
    }

    fn mutate(&self, change: impl FnOnce(&mut AccountsSnapshot)) {
        self.mutate_shared(|shared| change(&mut shared.snapshot));
    }

    fn mutate_shared<T>(&self, change: impl FnOnce(&mut Shared) -> T) -> T {
        let (result, changed) = {
            let mut shared = self.lock();
            let before = shared.snapshot.clone();
            let result = change(&mut shared);
            (result, shared.snapshot != before)
        };
        if changed {
            self.notify();
        }
        result
    }

    /// Tells observers about the newest snapshot without holding any lock while
    /// they run, so an observer may call back into the controller safely.
    fn notify(&self) {
        {
            let mut shared = self.lock();
            shared.notify_pending = true;
            if shared.is_notifying {
                return;
            }
            shared.is_notifying = true;
        }
        loop {
            let snapshot = {
                let mut shared = self.lock();
                if !shared.notify_pending {
                    shared.is_notifying = false;
                    return;
                }
                shared.notify_pending = false;
                shared.snapshot.clone()
            };
            let observers: Vec<SnapshotObserver> = lock(&self.observers).values().cloned().collect();
            for observer in observers {
                observer(&snapshot);
            }
        }
    }

    fn notify_switch(&self, providers: &[AccountProvider]) {
        if providers.is_empty() {
            return;
        }
        let observers: Vec<SwitchObserver> = lock(&self.switch_observers).values().cloned().collect();
        for &provider in providers {
            for observer in &observers {
                observer(provider);
            }
        }
    }

    /// Updates `committed_active` from freshly read provider lists and returns every
    /// provider whose active account changed after startup (plus `always_notify` if set).
    fn record_committed_lists(
        &self,
        lists: &BTreeMap<AccountProvider, AccountList>,
        always_notify: Option<AccountProvider>,
    ) -> Vec<AccountProvider> {
        let mut switched = Vec::new();
        let mut shared = self.lock();
        for (&provider, list) in lists {
            let next = list.selected_account_id.clone();
            match shared.committed_active.get(&provider) {
                None => {
                    shared.committed_active.insert(provider, next);
                    if always_notify == Some(provider) {
                        switched.push(provider);
                    }
                }
                Some(previous) => {
                    let changed = *previous != next && next.is_some();
                    if *previous != next {
                        shared.committed_active.insert(provider, next);
                    }
                    if changed || always_notify == Some(provider) {
                        switched.push(provider);
                    }
                }
            }
        }
        switched
    }

    fn spawn(self: &Arc<Self>, job: impl FnOnce(&Arc<Inner>) + Send + 'static) {
        self.lock().jobs += 1;
        let inner = Arc::clone(self);
        thread::spawn(move || {
            job(&inner);
            inner.job_finished();
        });
    }

    /// Queues `action` behind every earlier one.
    fn enqueue(self: &Arc<Self>, action: Action) {
        self.lock().jobs += 1;
        let mut sender = lock(&self.actions);
        let queue = sender.get_or_insert_with(|| {
            let (send, receive) = mpsc::channel::<Action>();
            let weak = Arc::downgrade(self);
            thread::spawn(move || {
                while let Ok(work) = receive.recv() {
                    let Some(inner) = weak.upgrade() else { break };
                    work(&inner);
                    inner.job_finished();
                }
            });
            send
        });
        if queue.send(action).is_err() {
            self.job_finished();
        }
    }

    fn job_finished(&self) {
        let mut shared = self.lock();
        shared.jobs -= 1;
        self.idle.notify_all();
    }

    fn publish_launch_state(&self) {
        self.launch_state.update(self.codex.active_home(), self.paths.codex_default_home());
    }

    fn persist_usage_state(&self) {
        let now = Utc::now();
        let (cached_usage, rate_limited_until) = {
            let shared = self.lock();
            let cached: BTreeMap<String, AccountUsage> = shared
                .direct_usage
                .iter()
                .filter(|(_, (fetched_at, _))| {
                    seconds_between(fetched_at, &now) <= MAX_PERSISTED_USAGE_AGE_SECONDS
                })
                .map(|((provider, identity_key), (_, usage))| {
                    (persisted_usage_key(*provider, identity_key), usage.clone())
                })
                .collect();
            let limited: BTreeMap<String, Timestamp> = shared
                .rate_limited_until
                .iter()
                .filter(|(_, until)| **until > now)
                .map(|((provider, identity_key), until)| {
                    (persisted_usage_key(*provider, identity_key), *until)
                })
                .collect();
            (cached, limited)
        };
        self.store.update(|state| {
            state.cached_usage = cached_usage;
            state.rate_limited_until = rate_limited_until;
        });
    }

    fn refresh(self: &Arc<Self>, force: bool) {
        let start = self.mutate_shared(|shared| {
            if shared.is_refreshing || shared.snapshot.redeeming.is_some() {
                if force {
                    shared.refresh_again = true;
                }
                return false;
            }
            if !force
                && let Some(last) = shared.snapshot.last_refresh
                && seconds_between(&last, &Utc::now()) < MINIMUM_REFRESH_INTERVAL_SECONDS
            {
                return false;
            }
            shared.is_refreshing = true;
            shared.snapshot.is_refreshing = true;
            true
        });
        if start {
            self.spawn(move |inner| inner.perform_refresh(force));
        }
    }

    fn list_all_with_credentials(
        &self,
    ) -> (
        BTreeMap<AccountProvider, AccountList>,
        (ClaudeCredentialsSnapshot, CodexCredentialsSnapshot, AgyCredentialsSnapshot),
    ) {
        let ((claude_list, claude_snap), (codex_list, codex_snap), (agy_list, agy_snap)) =
            thread::scope(|scope| {
                let claude = scope.spawn(|| self.claude.list_with_credentials());
                let codex = scope.spawn(|| self.codex.list_with_credentials());
                let agy = scope.spawn(|| self.agy.list_with_credentials());
                (
                    claude
                        .join()
                        .unwrap_or_else(|_| (AccountList::new(AccountProvider::Claude), Default::default())),
                    codex
                        .join()
                        .unwrap_or_else(|_| (AccountList::new(AccountProvider::Codex), Default::default())),
                    agy.join().unwrap_or_else(|_| {
                        (AccountList::new(AccountProvider::Antigravity), Default::default())
                    }),
                )
            });
        let lists = BTreeMap::from([
            (AccountProvider::Claude, claude_list),
            (AccountProvider::Codex, codex_list),
            (AccountProvider::Antigravity, agy_list),
        ]);
        (lists, (claude_snap, codex_snap, agy_snap))
    }

    fn perform_refresh(self: &Arc<Self>, force: bool) {
        let (mut lists, snapshots) = self.list_all_with_credentials();
        // Compared before the slow usage requests: a switch made while they run must not look
        // undone by this older list.
        let switched = self.record_committed_lists(&lists, None);
        self.attach_usage(&mut lists, snapshots, force);

        let again = self.mutate_shared(|shared| {
            shared.snapshot.lists = lists;
            shared.snapshot.last_refresh = Some(Utc::now());
            shared.snapshot.last_reset = None;
            shared.snapshot.is_refreshing = false;
            shared.is_refreshing = false;
            std::mem::take(&mut shared.refresh_again)
        });
        self.publish_launch_state();
        self.notify_switch(&switched);
        if again {
            self.refresh(true);
        }
    }

    /// Refreshes lists after an action (select/remove), reusing cached usage so
    /// switching stays fast without waiting for provider HTTP calls.
    fn refresh_lists_keeping_cached_usage(self: &Arc<Self>, always_notify: Option<AccountProvider>) {
        let (mut lists, snapshots) = self.list_all_with_credentials();
        let switched = self.record_committed_lists(&lists, always_notify);
        self.attach_usage(&mut lists, snapshots, false);
        self.mutate(|snapshot| {
            snapshot.lists = lists;
        });
        self.publish_launch_state();
        self.notify_switch(&switched);
    }

    /// Queries each provider's usage endpoint in parallel for every row with a
    /// valid access token, reusing cached figures for 5 minutes unless `force`,
    /// retrying Claude 401s after refreshing, surfacing expired/rejected sessions
    /// as row problems, backing off on 429s, and falling back to the last known
    /// usage when a refresh fails transiently.
    fn attach_usage(
        &self,
        lists: &mut BTreeMap<AccountProvider, AccountList>,
        snapshots: (ClaudeCredentialsSnapshot, CodexCredentialsSnapshot, AgyCredentialsSnapshot),
        force: bool,
    ) {
        let now = Utc::now();
        let mut resolved: HashMap<(AccountProvider, String), AccountUsage> = HashMap::new();
        let mut pending_rows: Vec<(AccountProvider, String, String)> = Vec::new();
        let mut pending_claude: HashSet<String> = HashSet::new();
        let mut pending_codex: HashSet<String> = HashSet::new();
        let mut pending_agy: HashSet<String> = HashSet::new();
        let mut persistence_dirty = false;

        {
            let mut shared = self.lock();
            for (&provider, list) in lists.iter() {
                let selected_id = list.selected_row().map(|row| row.id.as_str());
                for row in &list.accounts {
                    if row.identity.email.is_empty() {
                        continue;
                    }
                    let cache_key = (provider, row.identity.key());
                    if row.problem.is_some() {
                        if shared.direct_usage.remove(&cache_key).is_some() {
                            persistence_dirty = true;
                        }
                        if shared.rate_limited_until.remove(&cache_key).is_some() {
                            persistence_dirty = true;
                        }
                        shared.rate_limit_streaks.remove(&cache_key);
                        shared.permission_denied_until.remove(&cache_key);
                        shared.usage_notices.remove(&cache_key);
                        continue;
                    }
                    if force {
                        shared.auth_problems.remove(&cache_key);
                        shared.permission_denied_until.remove(&cache_key);
                    } else if shared.auth_problems.contains_key(&cache_key) {
                        continue;
                    }
                    // Always honor an active server-mandated rate-limit cooldown, even on forced
                    // refreshes, so clicking Refresh or restarting Soprano never extends a 429.
                    if shared.rate_limited_until.get(&cache_key).is_some_and(|until| *until > now) {
                        if let Some((_, usage)) = shared.direct_usage.get(&cache_key) {
                            resolved.insert((provider, row.id.clone()), usage.clone());
                        } else {
                            shared.usage_notices.insert(cache_key, NOTICE_RATE_LIMITED.to_owned());
                        }
                        continue;
                    }
                    if !force
                        && shared.permission_denied_until.get(&cache_key).is_some_and(|until| *until > now)
                    {
                        continue;
                    }
                    let cache_ttl =
                        if provider == AccountProvider::Claude && selected_id != Some(row.id.as_str()) {
                            INACTIVE_CLAUDE_POLL_INTERVAL_SECONDS
                        } else {
                            POLL_INTERVAL_SECONDS
                        };
                    let cached = shared.direct_usage.get(&cache_key);
                    if !force
                        && let Some((fetched_at, usage)) = cached
                        && seconds_between(fetched_at, &now) < cache_ttl
                    {
                        resolved.insert((provider, row.id.clone()), usage.clone());
                        continue;
                    }
                    pending_rows.push((provider, row.id.clone(), row.identity.key()));
                    match provider {
                        AccountProvider::Claude => {
                            pending_claude.insert(row.id.clone());
                        }
                        AccountProvider::Codex => {
                            pending_codex.insert(row.id.clone());
                        }
                        AccountProvider::Antigravity => {
                            pending_agy.insert(row.id.clone());
                        }
                    }
                }
            }
        }

        if !pending_rows.is_empty() {
            let (claude_snap, codex_snap, agy_snap) = snapshots;
            let (claude_batch, codex_batch, agy_batch) = thread::scope(|scope| {
                let claude = (!pending_claude.is_empty()).then(|| {
                    let ids = &pending_claude;
                    scope.spawn(move || self.claude.resolve_usage_credentials(claude_snap, Some(ids)))
                });
                let codex = (!pending_codex.is_empty()).then(|| {
                    let ids = &pending_codex;
                    scope.spawn(move || self.codex.resolve_usage_credentials(codex_snap, Some(ids)))
                });
                let agy = (!pending_agy.is_empty()).then(|| {
                    let ids = &pending_agy;
                    scope.spawn(move || self.agy.resolve_usage_credentials(agy_snap, Some(ids)))
                });
                (
                    claude.and_then(|h| h.join().ok()).unwrap_or_default(),
                    codex.and_then(|h| h.join().ok()).unwrap_or_default(),
                    agy.and_then(|h| h.join().ok()).unwrap_or_default(),
                )
            });

            let mut credentials: HashMap<(AccountProvider, String), UsageCredential> = HashMap::new();
            let mut auth_rejected: HashMap<(AccountProvider, String), ()> = HashMap::new();
            let mut refresh_errors: HashMap<(AccountProvider, String), UsageApiError> = HashMap::new();
            for (provider, batch) in [
                (AccountProvider::Claude, claude_batch),
                (AccountProvider::Codex, codex_batch),
                (AccountProvider::Antigravity, agy_batch),
            ] {
                let UsageCredentialsBatch { ready, auth_rejected: rejected, refresh_errors: errors } = batch;
                for cred in ready {
                    credentials.insert((provider, cred.row_id.clone()), cred);
                }
                for row_id in rejected {
                    auth_rejected.insert((provider, row_id), ());
                }
                for (row_id, error) in errors {
                    refresh_errors.insert((provider, row_id), error);
                }
            }

            let mut by_provider: BTreeMap<
                AccountProvider,
                Vec<(AccountProvider, String, String, UsageCredential)>,
            > = BTreeMap::new();
            let mut pre_failed: Vec<(AccountProvider, String, String, UsageApiError)> = Vec::new();
            let mut missing_creds: Vec<(AccountProvider, String, String)> = Vec::new();
            for (provider, row_id, identity_key) in pending_rows {
                if let Some(cred) = credentials.get(&(provider, row_id.clone()))
                    && (provider != AccountProvider::Codex || cred.identity.key() == identity_key)
                {
                    by_provider.entry(provider).or_default().push((
                        provider,
                        row_id,
                        identity_key,
                        cred.clone(),
                    ));
                } else if auth_rejected.contains_key(&(provider, row_id.clone())) {
                    pre_failed.push((provider, row_id, identity_key, UsageApiError::AuthRejected));
                } else if let Some(error) = refresh_errors.remove(&(provider, row_id.clone())) {
                    pre_failed.push((provider, row_id, identity_key, error));
                } else {
                    missing_creds.push((provider, row_id, identity_key));
                }
            }

            // Run providers in parallel, but serialize multiple accounts of the same provider
            // to avoid simultaneous burst requests from the same IP.
            let mut fetched: Vec<(AccountProvider, String, String, Result<AccountUsage, UsageApiError>)> =
                thread::scope(|scope| {
                    let handles: Vec<_> = by_provider
                        .into_values()
                        .map(|rows| {
                            scope.spawn(move || {
                                rows.into_iter()
                                    .map(|(provider, row_id, identity_key, cred)| {
                                        let mut result = (self.usage)(provider, &cred);
                                        if provider == AccountProvider::Claude
                                            && matches!(result, Err(UsageApiError::Http(401)))
                                        {
                                            result = match self
                                                .claude
                                                .refresh_usage_credential(&row_id, &cred.access_token)
                                            {
                                                Ok(fresh) => (self.usage)(provider, &fresh),
                                                Err(error) => Err(error),
                                            };
                                        }
                                        (provider, row_id, identity_key, result)
                                    })
                                    .collect::<Vec<_>>()
                            })
                        })
                        .collect();
                    handles.into_iter().filter_map(|handle| handle.join().ok()).flatten().collect()
                });
            for (provider, row_id, identity_key, error) in pre_failed {
                fetched.push((provider, row_id, identity_key, Err(error)));
            }

            let fetched_at = Utc::now();
            let mut shared = self.lock();
            for (provider, row_id, identity_key, result) in fetched {
                let cache_key = (provider, identity_key);
                match result {
                    Ok(usage) => {
                        shared.rate_limited_until.remove(&cache_key);
                        shared.rate_limit_streaks.remove(&cache_key);
                        shared.permission_denied_until.remove(&cache_key);
                        shared.auth_problems.remove(&cache_key);
                        shared.usage_notices.remove(&cache_key);
                        shared.direct_usage.insert(cache_key, (fetched_at, usage.clone()));
                        resolved.insert((provider, row_id), usage);
                        persistence_dirty = true;
                    }
                    Err(UsageApiError::AuthRejected | UsageApiError::Http(401)) => {
                        if shared.rate_limited_until.remove(&cache_key).is_some() {
                            persistence_dirty = true;
                        }
                        if shared.direct_usage.remove(&cache_key).is_some() {
                            persistence_dirty = true;
                        }
                        shared.rate_limit_streaks.remove(&cache_key);
                        shared.permission_denied_until.remove(&cache_key);
                        shared.usage_notices.remove(&cache_key);
                        shared.auth_problems.insert(cache_key, PROBLEM_SESSION_EXPIRED.to_owned());
                    }
                    Err(UsageApiError::PermissionDenied(reason)) => {
                        if shared.rate_limited_until.remove(&cache_key).is_some() {
                            persistence_dirty = true;
                        }
                        if shared.direct_usage.remove(&cache_key).is_some() {
                            persistence_dirty = true;
                        }
                        shared.rate_limit_streaks.remove(&cache_key);
                        shared.permission_denied_until.insert(
                            cache_key.clone(),
                            fetched_at + chrono::Duration::seconds(PERMISSION_DENIED_COOLDOWN_SECONDS),
                        );
                        shared.usage_notices.insert(cache_key, reason);
                    }
                    Err(UsageApiError::RateLimited { retry_after_seconds }) => {
                        let backoff = match retry_after_seconds {
                            Some(seconds) => {
                                shared.rate_limit_streaks.remove(&cache_key);
                                seconds.clamp(MIN_RATE_LIMIT_BACKOFF_SECONDS, MAX_RATE_LIMIT_BACKOFF_SECONDS)
                            }
                            None => {
                                let streak = shared.rate_limit_streaks.entry(cache_key.clone()).or_insert(0);
                                *streak = streak.saturating_add(1);
                                let factor = 1u64 << (*streak - 1).min(4);
                                DEFAULT_RATE_LIMIT_BACKOFF_SECONDS
                                    .saturating_mul(factor)
                                    .clamp(MIN_RATE_LIMIT_BACKOFF_SECONDS, MAX_RATE_LIMIT_BACKOFF_SECONDS)
                            }
                        };
                        let until = fetched_at + chrono::Duration::seconds(backoff as i64);
                        shared.rate_limited_until.insert(cache_key.clone(), until);
                        persistence_dirty = true;
                        if let Some((_, cached)) = shared.direct_usage.get(&cache_key) {
                            resolved.insert((provider, row_id), cached.clone());
                        } else {
                            shared.usage_notices.insert(cache_key, NOTICE_RATE_LIMITED.to_owned());
                        }
                    }
                    Err(_) => {
                        if let Some((_, cached)) = shared.direct_usage.get(&cache_key) {
                            resolved.insert((provider, row_id), cached.clone());
                        } else {
                            shared.usage_notices.insert(cache_key, NOTICE_UNAVAILABLE.to_owned());
                        }
                    }
                }
            }
            for (provider, row_id, identity_key) in missing_creds {
                let cache_key = (provider, identity_key);
                if let Some((_, cached)) = shared.direct_usage.get(&cache_key) {
                    resolved.insert((provider, row_id), cached.clone());
                } else {
                    shared.usage_notices.insert(cache_key, NOTICE_UNAVAILABLE.to_owned());
                }
            }
        }

        if persistence_dirty {
            self.persist_usage_state();
        }

        let shared = self.lock();
        for (&provider, list) in lists.iter_mut() {
            for row in &mut list.accounts {
                let cache_key = (provider, row.identity.key());
                if row.problem.is_none()
                    && let Some(problem) = shared.auth_problems.get(&cache_key)
                {
                    row.problem = Some(problem.clone());
                }
                if row.problem.is_some() {
                    row.usage = None;
                    row.usage_notice = None;
                } else {
                    row.usage = resolved.get(&(provider, row.id.clone())).cloned();
                    row.usage_notice = if row.usage.is_none() {
                        shared.usage_notices.get(&cache_key).cloned()
                    } else {
                        None
                    };
                }
            }
        }
    }

    /// One sign-in at a time: the CLIs listen on fixed local callback ports for
    /// the browser redirect.
    fn start_sign_in(self: &Arc<Self>, provider: AccountProvider, account_id: Option<String>) {
        let cancel = CancelToken::default();
        let accepts_stdin = provider == AccountProvider::Antigravity;
        let stdin = accepts_stdin.then(StdinChannel::new);
        let accepted = self.mutate_shared(|shared| {
            if shared.snapshot.pending_login.is_some() {
                return false;
            }
            shared.login_cancel = Some(cancel.clone());
            shared.login_stdin = stdin.clone();
            shared.snapshot.errors.remove(&provider);
            shared.snapshot.pending_login = Some(PendingLogin {
                provider,
                account_id: account_id.clone(),
                sign_in_url: None,
                needs_code: false,
                code_submitted: false,
            });
            true
        });
        if !accepted {
            return;
        }
        let weak = Arc::downgrade(self);
        let on_url: LineHandler = Arc::new(move |url: &str| {
            if let Some(inner) = weak.upgrade() {
                let url = url.to_owned();
                inner.mutate(|snapshot| {
                    if let Some(pending) = snapshot.pending_login.as_mut()
                        && pending.sign_in_url.is_none()
                    {
                        pending.sign_in_url = Some(url.clone());
                    }
                });
            }
        });
        let weak_code = Arc::downgrade(self);
        let on_needs_code: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(inner) = weak_code.upgrade() {
                inner.mutate(|snapshot| {
                    if let Some(pending) = snapshot.pending_login.as_mut() {
                        pending.needs_code = true;
                    }
                });
            }
        });

        self.spawn(move |inner| {
            let result = match (provider, account_id.as_deref()) {
                (AccountProvider::Claude, None) => inner.claude.add_account(on_url, &cancel).map(|_| ()),
                (AccountProvider::Claude, Some(id)) => inner.claude.reauthenticate(id, on_url, &cancel),
                (AccountProvider::Codex, None) => inner.codex.add_account(on_url, &cancel).map(|_| ()),
                (AccountProvider::Codex, Some(id)) => inner.codex.reauthenticate(id, on_url, &cancel),
                (AccountProvider::Antigravity, None) => {
                    let stdin = stdin.as_ref().expect("antigravity stdin channel");
                    inner.agy.add_account(on_url, on_needs_code, stdin, &cancel).map(|_| ())
                }
                (AccountProvider::Antigravity, Some(id)) => {
                    let stdin = stdin.as_ref().expect("antigravity stdin channel");
                    inner.agy.reauthenticate(id, on_url, on_needs_code, stdin, &cancel)
                }
            };
            inner.mutate_shared(|shared| {
                shared.login_cancel = None;
                shared.login_stdin = None;
                shared.snapshot.pending_login = None;
                if result.is_ok() {
                    shared.auth_problems.retain(|(p, _), _| *p != provider);
                    shared.usage_notices.retain(|(p, _), _| *p != provider);
                    shared.rate_limited_until.retain(|(p, _), _| *p != provider);
                    shared.rate_limit_streaks.retain(|(p, _), _| *p != provider);
                    shared.permission_denied_until.retain(|(p, _), _| *p != provider);
                } else if let Err(error) = &result
                    && !error.is_cancelled()
                {
                    shared.snapshot.errors.insert(provider, error.to_string());
                }
            });
            if result.is_ok() {
                inner.persist_usage_state();
            }
            inner.publish_launch_state();
            if result.is_ok() {
                inner.refresh_lists_keeping_cached_usage(Some(provider));
                inner.refresh(true);
            }
        });
    }

    fn perform(
        self: &Arc<Self>,
        provider: AccountProvider,
        notify_on_ok: bool,
        work: impl FnOnce(&Arc<Inner>) -> AccountResult<()> + Send + 'static,
    ) {
        self.enqueue(Box::new(move |inner| {
            let result = work(inner);
            inner.mutate(|snapshot| match &result {
                Ok(()) => {
                    snapshot.errors.remove(&provider);
                }
                Err(error) => {
                    snapshot.errors.insert(provider, error.to_string());
                }
            });
            let always_notify = (notify_on_ok && result.is_ok()).then_some(provider);
            inner.refresh_lists_keeping_cached_usage(always_notify);
        }));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use base64::Engine;

    use super::*;
    use crate::claude::LIVE_SERVICE as CLAUDE_LIVE_SERVICE;
    use crate::codex::CODEX_HOME_ROW_ID;
    use crate::models::{AccountIdentity, UsageWindow};
    use crate::secrets::MemorySecretStore;
    use crate::state::ManagedAccountRecord;

    fn jwt(claims: &str) -> String {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.as_bytes());
        format!("eyJhbGciOiJub25lIn0.{payload}.sig")
    }

    fn write_codex_auth(home: &std::path::Path, email: &str, acct: &str) {
        fs::create_dir_all(home).unwrap();
        let id = jwt(&format!(
            r#"{{"email":"{email}","https://api.openai.com/auth":{{"chatgpt_account_id":"{acct}","chatgpt_plan_type":"plus"}}}}"#
        ));
        let access = jwt(r#"{"exp":4102444800}"#);
        fs::write(
            home.join("auth.json"),
            serde_json::json!({ "tokens": { "id_token": id, "access_token": access, "account_id": acct } })
                .to_string(),
        )
        .unwrap();
    }

    #[test]
    fn refresh_reads_default_and_managed_logins_and_fetches_usage_per_account() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"c-tok","subscriptionType":"max","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();
        write_codex_auth(&paths.codex_default_home(), "eric@example.com", "a1");

        let store = AccountStateStore::new(StateStore::in_memory());
        let now = Utc::now();
        store.update(|state| {
            state.codex_cli.accounts.push(ManagedAccountRecord {
                id: "codex-2".into(),
                identity: AccountIdentity::new("second@example.com", Some("a2".into())),
                organization_name: None,
                plan: Some("plus".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });
        write_codex_auth(&paths.codex_accounts_directory().join("codex-2/home"), "second@example.com", "a2");

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let launch_state = Arc::new(AccountLaunchState::new());
        let controller = AccountsController::with_parts(ControllerParts {
            store,
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::clone(&launch_state),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |provider, cred| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                let frac = match (provider, cred.row_id.as_str()) {
                    (AccountProvider::Claude, _) => 0.25,
                    (AccountProvider::Codex, CODEX_HOME_ROW_ID) => 0.80,
                    (AccountProvider::Codex, "codex-2") => 0.15,
                    _ => 0.1,
                };
                Ok(AccountUsage {
                    windows: vec![UsageWindow { label: "5h".into(), used_fraction: frac, resets_at: None }],
                    resets: None,
                    fetched_at: Utc::now(),
                })
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let snap = controller.snapshot();
        assert_eq!(snap.headline(AccountProvider::Claude).unwrap().0.identity.email, "ada@example.com");
        assert_eq!(snap.headline(AccountProvider::Codex).unwrap().0.identity.email, "eric@example.com");
        assert_eq!(snap.headline(AccountProvider::Codex).unwrap().1.tightest().unwrap().used_fraction, 0.80);
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        // One-click switch Codex to the second account updates headline and launch state.
        controller.select(AccountProvider::Codex, "codex-2");
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        let snap = controller.snapshot();
        assert_eq!(snap.headline(AccountProvider::Codex).unwrap().0.identity.email, "second@example.com");
        assert_eq!(snap.headline(AccountProvider::Codex).unwrap().1.tightest().unwrap().used_fraction, 0.15);
        assert!(launch_state.adjustments("codex").environment.contains_key("CODEX_HOME"));

        // Switch back to ~/.codex account clears CODEX_HOME.
        controller.select(AccountProvider::Codex, CODEX_HOME_ROW_ID);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert!(!launch_state.adjustments("codex").environment.contains_key("CODEX_HOME"));
    }

    #[test]
    fn a_reset_is_bound_to_the_confirmed_workspace_and_refreshes_only_that_login() {
        use crate::models::{BankedReset, BankedResets};
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        let default_home = paths.codex_default_home();
        write_codex_auth(&default_home, "ada@example.com", "personal");
        write_codex_auth(&paths.codex_accounts_directory().join("work/home"), "ada@example.com", "team");
        let store = AccountStateStore::new(StateStore::in_memory());
        let request = CodexRedemption {
            row_id: "work".into(),
            identity: AccountIdentity::new("ada@example.com", Some("team".into())),
            credit_id: "grant".into(),
        };
        store.update(|state| {
            state.codex_cli.accounts.push(ManagedAccountRecord {
                id: request.row_id.clone(),
                identity: request.identity.clone(),
                organization_name: None,
                plan: None,
                created_at: Utc::now(),
                last_authenticated_at: Utc::now(),
            })
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let reads = calls.clone();
        let controller = AccountsController::with_parts(ControllerParts {
            store,
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |_, _| {
                let before = reads.fetch_add(1, Ordering::SeqCst) < 2;
                Ok(AccountUsage {
                    windows: vec![],
                    fetched_at: Utc::now(),
                    resets: Some(BankedResets {
                        available: u64::from(before),
                        credits: if before {
                            vec![BankedReset {
                                id: "grant".into(),
                                title: "Full reset".into(),
                                expires_at: None,
                            }]
                        } else {
                            vec![]
                        },
                    }),
                })
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });
        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        let mut wrong = request.clone();
        wrong.identity.organization_id = Some("personal".into());
        controller.redeem_with(wrong, |_, _| panic!("wrong workspace"));
        assert!(controller.snapshot().errors.contains_key(&AccountProvider::Codex));
        controller.redeem_with(request.clone(), |credential, credit| {
            assert_eq!(credential.account_id.as_deref(), Some("team"));
            assert_eq!(credit, "grant");
            Ok(ResetResult::Reset)
        });
        controller.redeem_with(request.clone(), |_, _| panic!("duplicate redemption"));
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        let snap = controller.snapshot();
        assert_eq!(snap.last_reset, Some(request));
        assert!(snap.redeeming.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let list = snap.list(AccountProvider::Codex);
        assert_eq!(list.selected_row().unwrap().id, CODEX_HOME_ROW_ID);
        assert_eq!(list.accounts[1].usage.as_ref().unwrap().resets.as_ref().unwrap().available, 0);

        // A different login took over ~/.codex after the dialog opened.
        write_codex_auth(&default_home, "ada@example.com", "new");
        let changed = CodexRedemption {
            row_id: CODEX_HOME_ROW_ID.into(),
            identity: AccountIdentity::new("ada@example.com", Some("personal".into())),
            credit_id: "grant".into(),
        };
        controller.redeem_with(changed, |_, _| panic!("replaced login"));
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert!(controller.snapshot().errors[&AccountProvider::Codex].contains("changed"));
    }

    #[test]
    fn forced_refresh_bypasses_usage_cache() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"c-tok","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |_, _| {
                let n = calls_ref.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(AccountUsage {
                    windows: vec![UsageWindow {
                        label: "5h".into(),
                        used_fraction: 0.1 * n as f64,
                        resets_at: None,
                    }],
                    resets: None,
                    fetched_at: Utc::now(),
                })
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Non-forced refresh within 30s is skipped.
        controller.refresh(false);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Forced refresh fetches fresh usage.
        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn switching_claude_accounts_swaps_live_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"first@example.com"}}"#,
        )
        .unwrap();

        let secrets = Arc::new(MemorySecretStore::default());
        let user = crate::claude::keychain_user();
        secrets
            .write(
                CLAUDE_LIVE_SERVICE,
                &user,
                r#"{"claudeAiOauth":{"accessToken":"tok-1","expiresAt":4102444800000}}"#,
            )
            .unwrap();
        secrets
            .write(
                crate::claude::MANAGED_SERVICE,
                "c2",
                r#"{"claudeAiOauth":{"accessToken":"tok-2","expiresAt":4102444800000},"oauthAccount":{"emailAddress":"second@example.com"}}"#,
            )
            .unwrap();

        let store = AccountStateStore::new(StateStore::in_memory());
        let now = Utc::now();
        store.update(|state| {
            state.claude_code.accounts.push(ManagedAccountRecord {
                id: "c2".into(),
                identity: AccountIdentity::new("second@example.com", None),
                organization_name: None,
                plan: Some("max".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let controller = AccountsController::with_parts(ControllerParts {
            store,
            paths,
            runner: CommandRunner::default(),
            claude_keychain: Some(secrets.clone()),
            secrets: secrets.clone(),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        controller.select(AccountProvider::Claude, "c2");
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let live = secrets.read(CLAUDE_LIVE_SERVICE, &user).unwrap().unwrap();
        assert!(live.contains("tok-2"), "expected tok-2 in live keychain: {live}");
        assert_eq!(
            controller.snapshot().list(AccountProvider::Claude).selected_account_id.as_deref(),
            Some("c2")
        );
    }

    #[cfg(unix)]
    struct FileBackedAgyKeyring {
        unified_file: std::path::PathBuf,
        legacy_file: std::path::PathBuf,
        managed: MemorySecretStore,
    }

    #[cfg(unix)]
    impl SecretStore for FileBackedAgyKeyring {
        fn read(&self, service: &str, account: &str) -> Result<Option<String>, crate::SecretStoreError> {
            if service == crate::agy::LIVE_SERVICE {
                if account == crate::agy::LIVE_UNIFIED_ACCOUNT {
                    return Ok(fs::read_to_string(&self.unified_file).ok());
                }
                if account == crate::agy::LIVE_ACCOUNT {
                    return Ok(fs::read_to_string(&self.legacy_file).ok());
                }
            }
            self.managed.read(service, account)
        }
        fn write(&self, service: &str, account: &str, secret: &str) -> Result<(), crate::SecretStoreError> {
            if service == crate::agy::LIVE_SERVICE {
                if account == crate::agy::LIVE_UNIFIED_ACCOUNT {
                    fs::write(&self.unified_file, secret).unwrap();
                    return Ok(());
                }
                if account == crate::agy::LIVE_ACCOUNT {
                    fs::write(&self.legacy_file, secret).unwrap();
                    return Ok(());
                }
            }
            self.managed.write(service, account, secret)
        }
        fn delete(&self, service: &str, account: &str) -> Result<(), crate::SecretStoreError> {
            if service == crate::agy::LIVE_SERVICE {
                if account == crate::agy::LIVE_UNIFIED_ACCOUNT {
                    let _ = fs::remove_file(&self.unified_file);
                    return Ok(());
                }
                if account == crate::agy::LIVE_ACCOUNT {
                    let _ = fs::remove_file(&self.legacy_file);
                    return Ok(());
                }
            }
            self.managed.delete(service, account)
        }
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_sign_in_uses_agy_login_and_completes_browser_loopback_with_unified_session() {
        use crate::agy::encode_go_keyring;
        use crate::test_support::make_executable;

        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        let flag = paths.agy_unified_session_flag();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();

        let unified_file = dir.path().join("agy-unified-keyring");
        let legacy_file = dir.path().join("agy-legacy-keyring");
        let ready_file = dir.path().join("allow-finish");
        let first_blob = encode_go_keyring(
            serde_json::json!({
                "id_token_email": "first@gmail.com",
                "auth_method": "consumer",
                "unified": true,
                "token": { "access_token": "tok-1", "refresh_token": "ref-1", "expiry": "2099-01-01T00:00:00Z" }
            })
            .as_object()
            .unwrap(),
        );
        let second_blob = encode_go_keyring(
            serde_json::json!({
                "id_token_email": "second@gmail.com",
                "auth_method": "consumer",
                "unified": true,
                "token": { "access_token": "tok-2", "refresh_token": "ref-2", "expiry": "2099-01-01T00:00:00Z" }
            })
            .as_object()
            .unwrap(),
        );
        fs::write(&unified_file, &first_blob).unwrap();

        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let fake_agy = bin_dir.join("agy");
        fs::write(
            &fake_agy,
            format!(
                "#!/bin/sh\n\
                 if [ \"$*\" != \"login\" ]; then\n\
                   echo \"unified Google session is active; run 'agy login' to sign in again\" >&2\n\
                   exit 1\n\
                 fi\n\
                 echo 'Opening your browser to sign in with Google...'\n\
                 echo \"If the browser doesn't open automatically, visit:\"\n\
                 echo '  https://accounts.google.com/o/oauth2/auth?state=loopback'\n\
                 echo 'Waiting for sign-in to complete...'\n\
                 while [ ! -f '{}' ]; do sleep 0.02; done\n\
                 printf '%s' '{}' > '{}'\n\
                 exit 0\n",
                ready_file.display(),
                second_blob,
                unified_file.display()
            ),
        )
        .unwrap();
        make_executable(&fake_agy);

        let fake_shell = dir.path().join("fake-sh");
        fs::write(
            &fake_shell,
            format!("#!/bin/sh\nexport PATH='{}:'$PATH\nshift\nexec /bin/sh -c \"$1\"\n", bin_dir.display()),
        )
        .unwrap();
        make_executable(&fake_shell);

        let keyring: Arc<dyn SecretStore> = Arc::new(FileBackedAgyKeyring {
            unified_file: unified_file.clone(),
            legacy_file,
            managed: MemorySecretStore::default(),
        });

        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::new(fake_shell.to_string_lossy()),
            claude_keychain: Some(Arc::clone(&keyring)),
            secrets: Arc::clone(&keyring),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        controller.add_account(AccountProvider::Antigravity);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if controller.snapshot().pending_login.as_ref().and_then(|p| p.sign_in_url.as_ref()).is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let pending = controller.snapshot().pending_login.expect("pending login");
        assert!(!pending.needs_code, "loopback login should not ask for a manual code");
        assert_eq!(
            pending.sign_in_url.as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?state=loopback")
        );

        fs::write(&ready_file, b"ok").unwrap();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let snap = controller.snapshot();
        assert!(snap.pending_login.is_none());
        assert!(snap.errors.is_empty(), "unexpected errors: {:?}", snap.errors);
        let agy = snap.list(AccountProvider::Antigravity);
        let emails: Vec<&str> = agy.accounts.iter().map(|r| r.identity.email.as_str()).collect();
        assert_eq!(emails, ["first@gmail.com", "second@gmail.com"]);
        let second = agy.accounts.iter().find(|r| r.identity.email == "second@gmail.com").unwrap();
        assert_eq!(agy.selected_account_id.as_deref(), Some(second.id.as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_sign_in_falls_back_to_manual_code_entry_when_agy_prompts_for_a_code() {
        use crate::agy::encode_go_keyring;
        use crate::test_support::make_executable;

        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        let flag = paths.agy_unified_session_flag();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();

        let unified_file = dir.path().join("agy-unified-keyring");
        let legacy_file = dir.path().join("agy-legacy-keyring");
        let default_blob = encode_go_keyring(
            serde_json::json!({
                "id_token_email": "default@gmail.com",
                "auth_method": "consumer",
                "unified": true,
                "token": { "access_token": "tok-1", "refresh_token": "ref-1", "expiry": "2099-01-01T00:00:00Z" }
            })
            .as_object()
            .unwrap(),
        );
        let new_blob = encode_go_keyring(
            serde_json::json!({
                "id_token_email": "second@gmail.com",
                "auth_method": "consumer",
                "unified": true,
                "token": { "access_token": "tok-2", "refresh_token": "ref-2", "expiry": "2099-01-01T00:00:00Z" }
            })
            .as_object()
            .unwrap(),
        );
        fs::write(&unified_file, &default_blob).unwrap();

        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let fake_agy = bin_dir.join("agy");
        fs::write(
            &fake_agy,
            format!(
                "#!/bin/sh\n\
                 if [ \"$*\" != \"login\" ]; then exit 2; fi\n\
                 echo \"Browser sign-in isn't available here (headless); switching to manual code entry.\"\n\
                 echo 'Open this URL in a browser to sign in with Google:'\n\
                 echo '  https://accounts.google.com/o/oauth2/auth?state=test123'\n\
                 echo 'Paste the authorization code (or full callback URL) and press Enter:'\n\
                 read code\n\
                 if [ \"$code\" = \"my-oauth-code\" ]; then\n\
                   printf '%s' '{}' > '{}'\n\
                   exit 0\n\
                 fi\n\
                 echo 'invalid code' >&2\n\
                 exit 1\n",
                new_blob,
                unified_file.display()
            ),
        )
        .unwrap();
        make_executable(&fake_agy);

        let fake_shell = dir.path().join("fake-sh");
        fs::write(
            &fake_shell,
            format!("#!/bin/sh\nexport PATH='{}:'$PATH\nshift\nexec /bin/sh -c \"$1\"\n", bin_dir.display()),
        )
        .unwrap();
        make_executable(&fake_shell);

        let keyring: Arc<dyn SecretStore> = Arc::new(FileBackedAgyKeyring {
            unified_file: unified_file.clone(),
            legacy_file,
            managed: MemorySecretStore::default(),
        });

        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::new(fake_shell.to_string_lossy()),
            claude_keychain: Some(Arc::clone(&keyring)),
            secrets: Arc::clone(&keyring),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        controller.add_account(AccountProvider::Antigravity);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Some(pending) = controller.snapshot().pending_login
                && pending.sign_in_url.is_some()
                && pending.needs_code
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let pending = controller.snapshot().pending_login.expect("pending login");
        assert!(pending.needs_code);
        assert_eq!(
            pending.sign_in_url.as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?state=test123")
        );

        controller.submit_login_code("my-oauth-code");
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let snap = controller.snapshot();
        assert!(snap.pending_login.is_none());
        assert!(snap.errors.is_empty(), "unexpected errors: {:?}", snap.errors);
        let agy = snap.list(AccountProvider::Antigravity);
        let emails: Vec<&str> = agy.accounts.iter().map(|r| r.identity.email.as_str()).collect();
        assert_eq!(emails, ["default@gmail.com", "second@gmail.com"]);
        let second = agy.accounts.iter().find(|r| r.identity.email == "second@gmail.com").unwrap();
        assert_eq!(agy.selected_account_id.as_deref(), Some(second.id.as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_sign_in_fails_cleanly_when_agy_prompts_for_plan_selection() {
        use crate::agy::encode_go_keyring;
        use crate::test_support::make_executable;

        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        let flag = paths.agy_unified_session_flag();
        fs::create_dir_all(flag.parent().unwrap()).unwrap();
        fs::write(&flag, b"").unwrap();

        let unified_file = dir.path().join("agy-unified-keyring");
        let legacy_file = dir.path().join("agy-legacy-keyring");
        let first_blob = encode_go_keyring(
            serde_json::json!({
                "id_token_email": "first@gmail.com",
                "auth_method": "consumer",
                "unified": true,
                "token": { "access_token": "tok-1", "refresh_token": "ref-1", "expiry": "2099-01-01T00:00:00Z" }
            })
            .as_object()
            .unwrap(),
        );
        fs::write(&unified_file, &first_blob).unwrap();

        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let fake_agy = bin_dir.join("agy");
        fs::write(
            &fake_agy,
            "#!/bin/sh\n\
             echo 'Select a plan for multi@gmail.com:'\n\
             echo '  1. Personal'\n\
             echo '  2. Workspace'\n\
             read choice || exit 1\n\
             exit 0\n",
        )
        .unwrap();
        make_executable(&fake_agy);

        let fake_shell = dir.path().join("fake-sh");
        fs::write(
            &fake_shell,
            format!("#!/bin/sh\nexport PATH='{}:'$PATH\nshift\nexec /bin/sh -c \"$1\"\n", bin_dir.display()),
        )
        .unwrap();
        make_executable(&fake_shell);

        let keyring: Arc<dyn SecretStore> = Arc::new(FileBackedAgyKeyring {
            unified_file: unified_file.clone(),
            legacy_file,
            managed: MemorySecretStore::default(),
        });

        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::new(fake_shell.to_string_lossy()),
            claude_keychain: Some(Arc::clone(&keyring)),
            secrets: Arc::clone(&keyring),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        controller.add_account(AccountProvider::Antigravity);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let snap = controller.snapshot();
        assert!(snap.pending_login.is_none());
        let err = snap.errors.get(&AccountProvider::Antigravity).expect("expected plan-selection error");
        assert!(err.contains("multiple Antigravity plans"), "unexpected error: {err}");
        assert_eq!(fs::read_to_string(&unified_file).unwrap(), first_blob);
    }

    #[test]
    fn claude_401_refreshes_access_token_and_retries_usage_fetch() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"revoked-tok","refreshToken":"rt-1","scopes":["user:profile","user:inference"],"expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();

        let refreshed_scopes: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let scopes_ref = Arc::clone(&refreshed_scopes);
        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, cred| {
                if cred.access_token == "revoked-tok" {
                    return Err(UsageApiError::Http(401));
                }
                assert_eq!(cred.access_token, "fresh-tok");
                Ok(AccountUsage {
                    windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.32, resets_at: None }],
                    resets: None,
                    fetched_at: Utc::now(),
                })
            }),
            refresh_claude: Arc::new(move |rt, scopes| {
                assert_eq!(rt, "rt-1");
                *scopes_ref.lock().unwrap() = scopes.to_vec();
                Ok(crate::usage_api::RefreshedToken {
                    access_token: "fresh-tok".into(),
                    refresh_token: Some("rt-2".into()),
                    expires_in_seconds: Some(28_800),
                    ..Default::default()
                })
            }),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let snap = controller.snapshot();
        let (row, usage) = snap.headline(AccountProvider::Claude).expect("usage after 401 retry");
        assert_eq!(row.identity.email, "ada@example.com");
        assert_eq!(usage.tightest().unwrap().used_fraction, 0.32);
        assert_eq!(*refreshed_scopes.lock().unwrap(), vec!["user:profile", "user:inference"]);
    }

    #[test]
    fn transient_rate_limit_keeps_last_known_usage_and_backs_off() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"c-tok","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |_, _| {
                let n = calls_ref.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(AccountUsage {
                        windows: vec![UsageWindow {
                            label: "5h".into(),
                            used_fraction: 0.42,
                            resets_at: None,
                        }],
                        resets: None,
                        fetched_at: Utc::now(),
                    })
                } else {
                    Err(UsageApiError::RateLimited { retry_after_seconds: Some(120) })
                }
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(
            controller
                .snapshot()
                .headline(AccountProvider::Claude)
                .unwrap()
                .1
                .tightest()
                .unwrap()
                .used_fraction,
            0.42
        );

        // Forced refresh hits 429: last known usage must stay visible instead of showing "no usage data".
        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            controller
                .snapshot()
                .headline(AccountProvider::Claude)
                .unwrap()
                .1
                .tightest()
                .unwrap()
                .used_fraction,
            0.42
        );

        // Even after cache expiry, non-forced refresh during the 429 cooldown skips hitting the API
        // and still preserves cached usage.
        {
            let mut shared = controller.inner.lock();
            shared.snapshot.last_refresh = Some(Utc::now() - chrono::Duration::seconds(600));
            for (fetched_at, _) in shared.direct_usage.values_mut() {
                *fetched_at = Utc::now() - chrono::Duration::seconds(600);
            }
        }
        controller.refresh(false);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            controller
                .snapshot()
                .headline(AccountProvider::Claude)
                .unwrap()
                .1
                .tightest()
                .unwrap()
                .used_fraction,
            0.42
        );
    }

    #[test]
    fn rejected_refresh_token_marks_inactive_claude_account_expired_and_skips_retrying_until_forced() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"active@example.com"}}"#,
        )
        .unwrap();

        let secrets = Arc::new(MemorySecretStore::default());
        let user = crate::claude::keychain_user();
        secrets
            .write(
                CLAUDE_LIVE_SERVICE,
                &user,
                r#"{"claudeAiOauth":{"accessToken":"live-tok","expiresAt":4102444800000}}"#,
            )
            .unwrap();
        secrets
            .write(
                crate::claude::MANAGED_SERVICE,
                "inactive-id",
                r#"{"claudeAiOauth":{"accessToken":"expired-tok","refreshToken":"revoked-rt","expiresAt":1000},"oauthAccount":{"emailAddress":"backend@datora.de"}}"#,
            )
            .unwrap();

        let store = AccountStateStore::new(StateStore::in_memory());
        let now = Utc::now();
        store.update(|state| {
            state.claude_code.accounts.push(ManagedAccountRecord {
                id: "inactive-id".into(),
                identity: AccountIdentity::new("backend@datora.de", None),
                organization_name: None,
                plan: Some("max".into()),
                created_at: now,
                last_authenticated_at: now,
            });
        });

        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&refresh_calls);
        let controller = AccountsController::with_parts(ControllerParts {
            store,
            paths,
            runner: CommandRunner::default(),
            claude_keychain: Some(secrets.clone()),
            secrets,
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| {
                Ok(AccountUsage {
                    windows: vec![UsageWindow { label: "5h".into(), used_fraction: 0.15, resets_at: None }],
                    resets: None,
                    fetched_at: Utc::now(),
                })
            }),
            refresh_claude: Arc::new(move |_, _| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Err(UsageApiError::AuthRejected)
            }),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

        let snap = controller.snapshot();
        let claude = snap.list(AccountProvider::Claude);
        let inactive = claude.accounts.iter().find(|r| r.id == "inactive-id").expect("inactive row");
        assert_eq!(inactive.problem.as_deref(), Some(PROBLEM_SESSION_EXPIRED));
        assert_eq!(inactive.usage, None);
        assert_eq!(inactive.usage_notice, None);

        // Background poll after cooldown does not spam the OAuth endpoint for a known-expired token.
        {
            let mut shared = controller.inner.lock();
            shared.snapshot.last_refresh = Some(Utc::now() - chrono::Duration::seconds(600));
        }
        controller.refresh(false);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

        // A manual forced refresh re-checks the provider.
        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn rate_limited_usage_without_cache_sets_usage_notice_instead_of_problem() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"c-tok","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();

        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| Err(UsageApiError::RateLimited { retry_after_seconds: Some(60) })),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let row = controller.snapshot().list(AccountProvider::Claude).accounts[0].clone();
        assert_eq!(row.problem, None);
        assert_eq!(row.usage, None);
        assert_eq!(row.usage_notice.as_deref(), Some(NOTICE_RATE_LIMITED));
    }

    #[test]
    fn switch_observers_fire_only_after_live_credentials_are_committed_and_on_external_switches() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        let flag = paths.agy_unified_session_flag();
        let store = AccountStateStore::new(StateStore::in_memory());
        let keyring = Arc::new(MemorySecretStore::default());

        let qzen_blob = crate::agy::encode_go_keyring(
            serde_json::json!({
                "token": { "access_token": "tok-qzen", "refresh_token": "ref-qzen", "expiry": "2099-01-01T00:00:00Z" },
                "auth_method": "consumer",
                "id_token_email": "qzen@gmail.com"
            })
            .as_object()
            .unwrap(),
        );
        let furkan_blob = crate::agy::encode_go_keyring(
            serde_json::json!({
                "token": { "access_token": "tok-furkan", "refresh_token": "ref-furkan", "expiry": "2099-01-01T00:00:00Z" },
                "auth_method": "consumer",
                "unified": true,
                "id_token_email": "furkan@gmail.com"
            })
            .as_object()
            .unwrap(),
        );
        keyring.write(crate::agy::LIVE_SERVICE, crate::agy::LIVE_ACCOUNT, &qzen_blob).unwrap();
        keyring.write(crate::agy::MANAGED_SERVICE, "furkan-id", &furkan_blob).unwrap();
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
        });

        let controller = AccountsController::with_parts(ControllerParts {
            store,
            paths,
            runner: CommandRunner::new("/nonexistent/shell"),
            claude_keychain: Some(Arc::clone(&keyring) as Arc<dyn SecretStore>),
            secrets: Arc::clone(&keyring) as Arc<dyn SecretStore>,
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        type SwitchEvent = (AccountProvider, bool, Option<String>);
        let events: Arc<Mutex<Vec<SwitchEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_ref = Arc::clone(&events);
        let keyring_ref = Arc::clone(&keyring);
        let flag_ref = flag.clone();
        controller.add_switch_observer(
            "test",
            Arc::new(move |provider| {
                let unified =
                    keyring_ref.read(crate::agy::LIVE_SERVICE, crate::agy::LIVE_UNIFIED_ACCOUNT).unwrap();
                events_ref.lock().unwrap().push((provider, flag_ref.exists(), unified));
            }),
        );

        // Startup refresh records initial active accounts without firing a switch event.
        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert!(events.lock().unwrap().is_empty());

        // Selecting the unified account fires strictly after the unified keyring slot + flag are written.
        controller.select(AccountProvider::Antigravity, "furkan-id");
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        {
            let recorded = events.lock().unwrap();
            assert_eq!(recorded.len(), 1);
            assert_eq!(recorded[0].0, AccountProvider::Antigravity);
            assert!(recorded[0].1, "unified session flag must exist before switch observer fires");
            assert_eq!(recorded[0].2.as_deref(), Some(furkan_blob.as_str()));
        }

        // An external switch (`agy login` outside Soprano) also notifies on the next refresh.
        keyring.write(crate::agy::LIVE_SERVICE, crate::agy::LIVE_ACCOUNT, &qzen_blob).unwrap();
        keyring.delete(crate::agy::LIVE_SERVICE, crate::agy::LIVE_UNIFIED_ACCOUNT).unwrap();
        fs::remove_file(&flag).unwrap();
        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        {
            let recorded = events.lock().unwrap();
            assert_eq!(recorded.len(), 2);
            assert_eq!(recorded[1].0, AccountProvider::Antigravity);
            assert!(!recorded[1].1);
            assert_eq!(recorded[1].2, None);
        }
    }

    #[test]
    fn permission_denied_surfaces_reason_and_backs_off_background_polls_until_forced() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"c-tok","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"backend@datora.de"}}"#,
        )
        .unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let controller = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(StateStore::in_memory()),
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |_, _| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                Err(UsageApiError::PermissionDenied("subscription past due".into()))
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let row = controller.snapshot().list(AccountProvider::Claude).accounts[0].clone();
        assert_eq!(row.problem, None);
        assert_eq!(row.usage, None);
        assert_eq!(row.usage_notice.as_deref(), Some("subscription past due"));

        // Non-forced background poll during the 403 cooldown does not re-hit Anthropic.
        {
            let mut shared = controller.inner.lock();
            shared.snapshot.last_refresh = Some(Utc::now() - chrono::Duration::seconds(600));
        }
        controller.refresh(false);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Manual forced refresh re-checks immediately (for example, after paying an overdue invoice).
        controller.refresh(true);
        assert!(controller.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn persisted_usage_and_rate_limit_cooldown_survive_controller_restart_and_block_forced_spam() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths::new(dir.path().join("home"), dir.path().join("support"));
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"c-tok","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();

        let backing = StateStore::in_memory();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let first = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(backing.clone()),
            paths: paths.clone(),
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |_, _| {
                let n = calls_ref.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    Ok(AccountUsage {
                        windows: vec![UsageWindow {
                            label: "7d".into(),
                            used_fraction: 0.52,
                            resets_at: None,
                        }],
                        resets: None,
                        fetched_at: Utc::now(),
                    })
                } else {
                    Err(UsageApiError::RateLimited { retry_after_seconds: Some(1800) })
                }
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        first.refresh(true);
        assert!(first.wait_until_idle(Duration::from_secs(5)));
        first.refresh(true);
        assert!(first.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // A second forced refresh during the active 1800s Retry-After window does not hit the API.
        first.refresh(true);
        assert!(first.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Simulate app restart with a fresh controller reading the same persisted StateStore.
        let calls_after_restart = Arc::new(AtomicUsize::new(0));
        let calls_after_ref = Arc::clone(&calls_after_restart);
        let restarted = AccountsController::with_parts(ControllerParts {
            store: AccountStateStore::new(backing),
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            secrets: Arc::new(MemorySecretStore::default()),
            launch_state: Arc::new(AccountLaunchState::new()),
            profile: Arc::new(|_| None),
            usage: Arc::new(move |_, _| {
                calls_after_ref.fetch_add(1, Ordering::SeqCst);
                Err(UsageApiError::Unreadable)
            }),
            refresh_claude: Arc::new(|_, _| Err(UsageApiError::Unreadable)),
        });

        restarted.start();
        assert!(restarted.wait_until_idle(Duration::from_secs(5)));
        assert_eq!(calls_after_restart.load(Ordering::SeqCst), 0);
        let snap = restarted.snapshot();
        let (_, usage) = snap.headline(AccountProvider::Claude).expect("persisted usage");
        assert_eq!(usage.tightest().unwrap().used_fraction, 0.52);
    }
}
