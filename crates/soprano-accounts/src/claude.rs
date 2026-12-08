//! Read-only lookup of Claude Code's default login.
//!
//! Claude Code keeps its credentials in the Keychain item `Claude Code-credentials`
//! (filed under the user name) on macOS, and in `~/.claude/.credentials.json` on
//! Linux and Windows (or on macOS without a Keychain item); it names the signed-in
//! account in `oauthAccount` in `~/.claude.json`.

use std::sync::{Arc, LazyLock};

use chrono::Utc;
use regex::Regex;

use crate::files::{self, JsonObject, json_object, json_object_at};
use crate::models::{AccountIdentity, AccountRow, Timestamp, timestamp_from_seconds};
use crate::paths::AccountPaths;
use crate::secrets::SecretStore;
use crate::usage_api::{UsageCredential, number};

/// Claude Code's own Keychain item (macOS).
pub const LIVE_SERVICE: &str = "Claude Code-credentials";

static VALID_KEYCHAIN_USER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^[a-zA-Z0-9._-]+$").expect("valid pattern"));

/// The Keychain account Claude Code files its item under: `$USER`, else the
/// account's name, or a fixed fallback for names it rejects (SSO names with "@").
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

pub(crate) struct ClaudeCodeReader {
    live_keychain: Option<Arc<dyn SecretStore>>,
    paths: AccountPaths,
    keychain_user: String,
}

impl ClaudeCodeReader {
    pub fn new(live_keychain: Option<Arc<dyn SecretStore>>, paths: AccountPaths) -> Self {
        Self { live_keychain, paths, keychain_user: keychain_user() }
    }

    #[cfg(test)]
    pub fn with_keychain_user(
        live_keychain: Option<Arc<dyn SecretStore>>,
        paths: AccountPaths,
        keychain_user: impl Into<String>,
    ) -> Self {
        Self { live_keychain, paths, keychain_user: keychain_user.into() }
    }

    /// Reads Claude Code's current login and valid access token (if any).
    /// Returns `None` when Claude Code is not signed in.
    pub fn read(&self) -> Option<(AccountRow, Option<UsageCredential>)> {
        let secret =
            self.live_keychain.as_ref().and_then(|kc| kc.read(LIVE_SERVICE, &self.keychain_user).ok()?);
        let blob = match &secret {
            Some(secret) => json_object(secret).unwrap_or_default(),
            None => json_object_at(&self.paths.claude_credentials_file()).ok().flatten().unwrap_or_default(),
        };
        let config = json_object_at(&self.paths.claude_global_config_file()).ok().flatten();
        let oauth_account = files::object(config.as_ref(), "oauthAccount");
        let oauth = files::object(Some(&blob), "claudeAiOauth");

        let identity = identity(oauth_account)?;
        let row = AccountRow {
            identity: identity.clone(),
            organization_name: files::string(oauth_account, "organizationName").map(str::to_owned),
            plan: files::string(oauth, "subscriptionType").map(str::to_owned),
            usage: None,
            problem: None,
        };
        let now = Utc::now();
        let credential = valid_access_token(oauth, &now).map(|access_token| UsageCredential {
            identity,
            access_token,
            account_id: None,
        });
        Some((row, credential))
    }
}

fn identity(oauth_account: Option<&JsonObject>) -> Option<AccountIdentity> {
    let email = files::string(oauth_account, "emailAddress").filter(|email| !email.is_empty())?;
    Some(AccountIdentity::new(email, files::string(oauth_account, "organizationUuid").map(str::to_owned)))
}

/// The access token, unless `expiresAt` (epoch milliseconds) has passed.
fn valid_access_token(oauth: Option<&JsonObject>, now: &Timestamp) -> Option<String> {
    let token = files::string(oauth, "accessToken").filter(|token| !token.is_empty())?;
    if let Some(expires_at) = oauth.and_then(|oauth| oauth.get("expiresAt")).and_then(number)
        && timestamp_from_seconds(expires_at / 1000.0).is_some_and(|expiry| expiry <= *now)
    {
        return None;
    }
    Some(token.to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::secrets::MemorySecretStore;

    #[test]
    fn keychain_user_falls_back_when_env_is_missing_or_rejected() {
        assert_eq!(keychain_user_from(Some("ada".into()), || Some("other".into())), "ada");
        assert_eq!(keychain_user_from(None, || Some("ada".into())), "ada");
        assert_eq!(keychain_user_from(Some("ada@corp.example".into()), || None), "claude-code-user");
    }

    #[test]
    fn reads_claude_login_from_keychain_and_global_config() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com","organizationUuid":"org-1","organizationName":"Acme"}}"#,
        )
        .unwrap();
        let store = Arc::new(MemorySecretStore::new());
        store.insert(
            LIVE_SERVICE,
            "ada",
            r#"{"claudeAiOauth":{"accessToken":"tok-1","subscriptionType":"max","expiresAt":4102444800000}}"#,
        );

        let reader = ClaudeCodeReader::with_keychain_user(Some(store), paths, "ada");
        let (row, cred) = reader.read().unwrap();
        assert_eq!(row.identity, AccountIdentity::new("ada@example.com", Some("org-1".into())));
        assert_eq!(row.organization_name.as_deref(), Some("Acme"));
        assert_eq!(row.plan.as_deref(), Some("max"));
        assert_eq!(cred.unwrap().access_token, "tok-1");
    }

    #[test]
    fn reads_claude_login_from_plaintext_credentials_file_without_keychain() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
        fs::create_dir_all(paths.claude_credentials_file().parent().unwrap()).unwrap();
        fs::write(
            paths.claude_credentials_file(),
            r#"{"claudeAiOauth":{"accessToken":"file-tok","subscriptionType":"pro","expiresAt":4102444800000}}"#,
        )
        .unwrap();
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();

        let reader = ClaudeCodeReader::with_keychain_user(None, paths, "ada");
        let (row, cred) = reader.read().unwrap();
        assert_eq!(row.identity.email, "ada@example.com");
        assert_eq!(cred.unwrap().access_token, "file-tok");
    }

    #[test]
    fn expired_claude_token_keeps_row_without_usage_credential() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
        fs::write(
            paths.claude_global_config_file(),
            r#"{"oauthAccount":{"emailAddress":"ada@example.com"}}"#,
        )
        .unwrap();
        let store = Arc::new(MemorySecretStore::new());
        store.insert(LIVE_SERVICE, "ada", r#"{"claudeAiOauth":{"accessToken":"old-tok","expiresAt":1000}}"#);

        let reader = ClaudeCodeReader::with_keychain_user(Some(store), paths, "ada");
        let (row, cred) = reader.read().unwrap();
        assert_eq!(row.identity.email, "ada@example.com");
        assert!(cred.is_none());
    }

    #[test]
    fn returns_none_when_claude_is_signed_out() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
        let reader = ClaudeCodeReader::with_keychain_user(None, paths, "ada");
        assert!(reader.read().is_none());
    }
}
