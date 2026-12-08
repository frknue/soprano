//! Read-only lookup of the Antigravity CLI (`agy`) default login.
//!
//! `agy` stores its Google OAuth login in the OS keyring (`service = "gemini"`,
//! `account = "antigravity"`), encoded with `zalando/go-keyring`'s `go-keyring-base64:`
//! prefix around a JSON document:
//! `{"token": {"access_token": …, "refresh_token": …, "expiry": …}, "auth_method": …, "id_token_email": …}`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chrono::Utc;
use soprano_launch::command_runner::{CommandRunner, RunOptions};

use crate::files::{self, json_object};
use crate::models::{AccountIdentity, AccountRow, Timestamp};
use crate::secrets::SecretStore;
use crate::usage_api::{self, UsageCredential};

/// `agy`'s own keyring service (`zalando/go-keyring`).
pub const LIVE_SERVICE: &str = "gemini";
/// `agy`'s own keyring account name.
pub const LIVE_ACCOUNT: &str = "antigravity";
const GO_KEYRING_BASE64_PREFIX: &str = "go-keyring-base64:";

#[derive(Debug, Clone, PartialEq)]
struct AgyKeyringLogin {
    identity: AccountIdentity,
    plan: Option<String>,
    access_token: Option<String>,
    refresh_token: Option<String>,
    expiry: Option<Timestamp>,
}

impl AgyKeyringLogin {
    /// Decodes either a `go-keyring-base64:<b64>` blob (what `agy` writes) or plain JSON.
    fn parse(raw: &str) -> Option<Self> {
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
        Some(Self { identity: AccountIdentity::new(email, None), plan, access_token, refresh_token, expiry })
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
}

pub(crate) struct AgyReader {
    live_keyring: Arc<dyn SecretStore>,
    runner: CommandRunner,
}

impl AgyReader {
    pub fn new(live_keyring: Arc<dyn SecretStore>, runner: CommandRunner) -> Self {
        Self { live_keyring, runner }
    }

    /// Reads `agy`'s live keyring login. If its 1-hour Google access token has expired and a
    /// refresh token is present, nudges `agy models` once to let `agy` refresh it.
    pub fn read(&self) -> Option<(AccountRow, Option<UsageCredential>)> {
        let mut login = self.read_live()?;
        let now = Utc::now();
        if login.is_expired(&now) && login.refresh_token.is_some() {
            self.refresh_live_token();
            if let Some(refreshed) = self.read_live() {
                login = refreshed;
            }
        }
        let now = Utc::now();
        let row = AccountRow {
            identity: login.identity.clone(),
            organization_name: None,
            plan: login.plan.clone(),
            usage: None,
            problem: None,
        };
        let credential = login.valid_access_token(&now).map(|access_token| UsageCredential {
            identity: login.identity,
            access_token,
            account_id: None,
        });
        Some((row, credential))
    }

    fn read_live(&self) -> Option<AgyKeyringLogin> {
        let secret = self.live_keyring.read(LIVE_SERVICE, LIVE_ACCOUNT).ok()??;
        AgyKeyringLogin::parse(&secret)
    }

    fn refresh_live_token(&self) {
        let arguments = ["agy", "models"].map(String::from);
        let options = RunOptions::with_timeout(Duration::from_secs(15));
        let _ = self.runner.run_cli(&arguments, &BTreeMap::new(), options);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::MemorySecretStore;

    #[test]
    fn decodes_go_keyring_base64_and_reads_valid_token() {
        let json = r#"{"id_token_email":"dev@gmail.com","auth_method":"oauth","token":{"access_token":"ya29.ok","refresh_token":"1//ref","expiry":"2099-01-01T00:00:00Z"}}"#;
        let encoded = format!("{GO_KEYRING_BASE64_PREFIX}{}", BASE64.encode(json.as_bytes()));
        let store = Arc::new(MemorySecretStore::new());
        store.insert(LIVE_SERVICE, LIVE_ACCOUNT, &encoded);

        let reader = AgyReader::new(store, CommandRunner::default());
        let (row, cred) = reader.read().unwrap();
        assert_eq!(row.identity.email, "dev@gmail.com");
        assert_eq!(row.plan.as_deref(), Some("oauth"));
        assert_eq!(cred.unwrap().access_token, "ya29.ok");
    }

    #[test]
    fn returns_none_when_agy_has_no_keyring_entry() {
        let store = Arc::new(MemorySecretStore::new());
        let reader = AgyReader::new(store, CommandRunner::default());
        assert!(reader.read().is_none());
    }
}
