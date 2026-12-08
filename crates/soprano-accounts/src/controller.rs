//! Read-only usage controller: reads each tool's default login (Claude Code,
//! Codex CLI, Antigravity CLI), polls its provider rate-limit endpoint in the
//! background, and publishes `AccountsSnapshot`s to observers.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use chrono::Utc;
use soprano_launch::command_runner::CommandRunner;

use crate::agy::AgyReader;
use crate::claude::ClaudeCodeReader;
use crate::codex::CodexReader;
use crate::models::{
    AccountProvider, AccountRow, AccountUsage, AccountsSnapshot, Timestamp, seconds_between,
};
use crate::paths::AccountPaths;
use crate::secrets::{SecretStore, platform_stores};
use crate::usage_api::{self, UsageCredential};

/// Background refresh cadence while Soprano is the active app (5 minutes).
pub const POLL_INTERVAL_SECONDS: f64 = 300.0;
/// A non-forced refresh within this long of the last one does nothing.
pub const MINIMUM_REFRESH_INTERVAL_SECONDS: f64 = 30.0;

/// Receives every new snapshot, on the thread that changed it; a UI host
/// forwards it to its own thread.
pub type SnapshotObserver = Arc<dyn Fn(&AccountsSnapshot) + Send + Sync>;

/// Asks a provider for one account's usage.
pub(crate) type UsageFetcher =
    Arc<dyn Fn(AccountProvider, &UsageCredential) -> Option<AccountUsage> + Send + Sync>;

/// A cheap handle; clones observe and refresh the same usage controller.
#[derive(Clone)]
pub struct AccountsController {
    inner: Arc<Inner>,
}

struct Inner {
    shared: Mutex<Shared>,
    idle: Condvar,
    observers: Mutex<BTreeMap<String, SnapshotObserver>>,
    claude: ClaudeCodeReader,
    codex: CodexReader,
    agy: AgyReader,
    usage: UsageFetcher,
}

#[derive(Default)]
struct Shared {
    snapshot: AccountsSnapshot,
    is_started: bool,
    is_refreshing: bool,
    /// A forced refresh asked for while one ran.
    refresh_again: bool,
    /// Usage fetched straight from a provider, keyed by "(provider, identity key)".
    direct_usage: HashMap<(AccountProvider, String), (Timestamp, Option<AccountUsage>)>,
    /// Snapshots changed since observers were last told.
    notify_pending: bool,
    /// A thread is telling observers; others leave the newest snapshot to it.
    is_notifying: bool,
    /// Background jobs still running.
    jobs: usize,
}

#[cfg(test)]
pub(crate) struct ControllerParts {
    pub paths: AccountPaths,
    pub runner: CommandRunner,
    pub claude_keychain: Option<Arc<dyn SecretStore>>,
    pub agy_keyring: Arc<dyn SecretStore>,
    pub usage: UsageFetcher,
}

impl Default for AccountsController {
    fn default() -> Self {
        Self::new()
    }
}

impl AccountsController {
    /// The app's read-only usage controller: reads the user's real default logins
    /// and polls each provider's rate-limit endpoint. Call `start()` once.
    pub fn new() -> Self {
        let stores = platform_stores();
        Self::build(
            AccountPaths::live(),
            CommandRunner::default(),
            stores.claude_keychain,
            stores.agy_keyring,
            Arc::new(|provider: AccountProvider, credential: &UsageCredential| match provider {
                AccountProvider::Claude => usage_api::claude_usage(&credential.access_token).ok(),
                AccountProvider::Codex => {
                    usage_api::codex_usage(&credential.access_token, credential.account_id.as_deref()).ok()
                }
                AccountProvider::Antigravity => usage_api::antigravity_usage(&credential.access_token).ok(),
            }),
        )
    }

    #[cfg(test)]
    pub(crate) fn with_parts(parts: ControllerParts) -> Self {
        Self::build(parts.paths, parts.runner, parts.claude_keychain, parts.agy_keyring, parts.usage)
    }

    fn build(
        paths: AccountPaths,
        runner: CommandRunner,
        claude_keychain: Option<Arc<dyn SecretStore>>,
        agy_keyring: Arc<dyn SecretStore>,
        usage: UsageFetcher,
    ) -> Self {
        let claude = ClaudeCodeReader::new(claude_keychain, paths.clone());
        let codex = CodexReader::new(paths);
        let agy = AgyReader::new(agy_keyring, runner);
        let inner = Arc::new(Inner {
            shared: Mutex::new(Shared::default()),
            idle: Condvar::new(),
            observers: Mutex::new(BTreeMap::new()),
            claude,
            codex,
            agy,
            usage,
        });
        Self { inner }
    }

    /// Called once at launch to load default logins and their usage.
    pub fn start(&self) {
        {
            let mut shared = self.inner.lock();
            if shared.is_started {
                return;
            }
            shared.is_started = true;
        }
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

    /// Re-reads each tool's default login and usage in the background. Without
    /// `force`, a refresh within 30 s of the last one is skipped.
    pub fn refresh(&self, force: bool) {
        Inner::refresh(&self.inner, force);
    }

    /// Refreshes (forced) when the last refresh is at least 5 minutes old, or
    /// there was none. Returns whether a refresh started.
    pub fn refresh_due(&self, now: Timestamp) -> bool {
        let due = {
            let shared = self.inner.lock();
            !shared.is_refreshing
                && shared
                    .snapshot
                    .last_refresh
                    .is_none_or(|last| seconds_between(&last, &now) >= POLL_INTERVAL_SECONDS)
        };
        if due {
            self.refresh(true);
        }
        due
    }

    /// Waits up to `timeout` for every background refresh to end.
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

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared)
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

    fn spawn(self: &Arc<Self>, job: impl FnOnce(&Arc<Inner>) + Send + 'static) {
        self.lock().jobs += 1;
        let inner = Arc::clone(self);
        thread::spawn(move || {
            job(&inner);
            inner.job_finished();
        });
    }

    fn job_finished(&self) {
        let mut shared = self.lock();
        shared.jobs -= 1;
        self.idle.notify_all();
    }

    fn refresh(self: &Arc<Self>, force: bool) {
        let start = self.mutate_shared(|shared| {
            if shared.is_refreshing {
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

    fn perform_refresh(self: &Arc<Self>, force: bool) {
        let (claude, codex, agy) = thread::scope(|scope| {
            let claude = scope.spawn(|| self.claude.read());
            let codex = scope.spawn(|| self.codex.read());
            let agy = scope.spawn(|| self.agy.read());
            (claude.join().ok().flatten(), codex.join().ok().flatten(), agy.join().ok().flatten())
        });

        let entries: Vec<(AccountProvider, AccountRow, Option<UsageCredential>)> = [
            claude.map(|(row, cred)| (AccountProvider::Claude, row, cred)),
            codex.map(|(row, cred)| (AccountProvider::Codex, row, cred)),
            agy.map(|(row, cred)| (AccountProvider::Antigravity, row, cred)),
        ]
        .into_iter()
        .flatten()
        .collect();

        let now = Utc::now();
        let results: Vec<(AccountProvider, AccountRow)> = thread::scope(|scope| {
            let handles: Vec<_> = entries
                .into_iter()
                .map(|(provider, mut row, credential)| {
                    scope.spawn(move || {
                        if let Some(credential) = credential {
                            let key = (provider, row.identity.key());
                            let cached = (!force).then(|| {
                                self.lock().direct_usage.get(&key).and_then(|(fetched_at, usage)| {
                                    (seconds_between(fetched_at, &now) < POLL_INTERVAL_SECONDS)
                                        .then(|| usage.clone())
                                })
                            });
                            row.usage = match cached.flatten() {
                                Some(usage) => usage,
                                None => {
                                    let fetched = (self.usage)(provider, &credential);
                                    self.lock().direct_usage.insert(key, (Utc::now(), fetched.clone()));
                                    fetched
                                }
                            };
                        }
                        (provider, row)
                    })
                })
                .collect();
            handles.into_iter().filter_map(|handle| handle.join().ok()).collect()
        });

        let accounts: BTreeMap<AccountProvider, AccountRow> = results.into_iter().collect();

        let again = self.mutate_shared(|shared| {
            shared.snapshot.accounts = accounts;
            shared.snapshot.last_refresh = Some(Utc::now());
            shared.snapshot.is_refreshing = false;
            shared.is_refreshing = false;
            std::mem::take(&mut shared.refresh_again)
        });
        if again {
            self.refresh(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use base64::Engine;

    use super::*;
    use crate::models::UsageWindow;
    use crate::secrets::MemorySecretStore;

    fn jwt(claims: &str) -> String {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.as_bytes());
        format!("eyJhbGciOiJub25lIn0.{payload}.sig")
    }

    #[test]
    fn refresh_reads_default_logins_and_fetches_usage_per_provider() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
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

        fs::create_dir_all(paths.codex_default_home()).unwrap();
        let id =
            jwt(r#"{"email":"eric@example.com","https://api.openai.com/auth":{"chatgpt_account_id":"a1"}}"#);
        let access = jwt(r#"{"exp":4102444800}"#);
        fs::write(
            paths.codex_default_home().join("auth.json"),
            serde_json::json!({ "tokens": { "id_token": id, "access_token": access, "account_id": "a1" } })
                .to_string(),
        )
        .unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let controller = AccountsController::with_parts(ControllerParts {
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            agy_keyring: Arc::new(MemorySecretStore::new()),
            usage: Arc::new(move |provider, _| {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                let frac = match provider {
                    AccountProvider::Claude => 0.25,
                    AccountProvider::Codex => 0.5,
                    AccountProvider::Antigravity => 0.1,
                };
                Some(AccountUsage {
                    windows: vec![UsageWindow { label: "5h".into(), used_fraction: frac, resets_at: None }],
                    fetched_at: Utc::now(),
                })
            }),
        });

        controller.start();
        assert!(controller.wait_until_idle(Duration::from_secs(5)));

        let snap = controller.snapshot();
        assert_eq!(snap.accounts.len(), 2);
        assert_eq!(snap.accounts[&AccountProvider::Claude].identity.email, "ada@example.com");
        assert_eq!(snap.accounts[&AccountProvider::Codex].identity.email, "eric@example.com");
        assert_eq!(snap.headline(AccountProvider::Claude).unwrap().1.tightest().unwrap().used_fraction, 0.25);
        assert_eq!(snap.headline(AccountProvider::Codex).unwrap().1.tightest().unwrap().used_fraction, 0.5);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn forced_refresh_bypasses_usage_cache() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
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
            paths,
            runner: CommandRunner::default(),
            claude_keychain: None,
            agy_keyring: Arc::new(MemorySecretStore::new()),
            usage: Arc::new(move |_, _| {
                let n = calls_ref.fetch_add(1, Ordering::SeqCst) + 1;
                Some(AccountUsage {
                    windows: vec![UsageWindow {
                        label: "5h".into(),
                        used_fraction: 0.1 * n as f64,
                        resets_at: None,
                    }],
                    fetched_at: Utc::now(),
                })
            }),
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
}
