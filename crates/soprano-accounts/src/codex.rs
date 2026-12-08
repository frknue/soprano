//! Read-only lookup of the Codex CLI's default login (`~/.codex/auth.json`).

use std::fs;
use std::path::Path;

use chrono::Utc;
use serde_json::Value;

use crate::files::{self, jwt_claims};
use crate::models::{AccountIdentity, AccountRow, Timestamp, timestamp_from_seconds};
use crate::paths::AccountPaths;
use crate::usage_api::{UsageCredential, number};

/// What a Codex `auth.json` says about its login.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexAuth {
    pub identity: AccountIdentity,
    pub plan: Option<String>,
    pub access_token: Option<String>,
    pub access_token_expiry: Option<Timestamp>,
}

impl CodexAuth {
    pub fn read(home: &Path) -> Option<CodexAuth> {
        Self::parse(&fs::read(home.join("auth.json")).ok()?)
    }

    /// `{"tokens": {"id_token": <JWT>, "access_token": <JWT>, "account_id": …}}`;
    /// the id token's claims carry the email and the ChatGPT account and plan.
    pub fn parse(data: &[u8]) -> Option<CodexAuth> {
        let Ok(Value::Object(object)) = serde_json::from_slice::<Value>(data) else { return None };
        let tokens = object.get("tokens")?.as_object()?;
        let claims = jwt_claims(tokens.get("id_token")?.as_str()?)?;
        let auth = files::object(Some(&claims), "https://api.openai.com/auth");
        let profile = files::object(Some(&claims), "https://api.openai.com/profile");
        let email = files::string(Some(&claims), "email").or_else(|| files::string(profile, "email"))?;
        if email.is_empty() {
            return None;
        }
        let account_id =
            files::string(Some(tokens), "account_id").or_else(|| files::string(auth, "chatgpt_account_id"));
        let access_token = files::string(Some(tokens), "access_token").map(str::to_owned);
        let expiry = access_token
            .as_deref()
            .and_then(jwt_claims)
            .and_then(|claims| claims.get("exp").and_then(number))
            .and_then(timestamp_from_seconds);
        Some(CodexAuth {
            identity: AccountIdentity::new(email, account_id.map(str::to_owned)),
            plan: files::string(auth, "chatgpt_plan_type").map(str::to_owned),
            access_token,
            access_token_expiry: expiry,
        })
    }
}

pub(crate) struct CodexReader {
    paths: AccountPaths,
}

impl CodexReader {
    pub fn new(paths: AccountPaths) -> Self {
        Self { paths }
    }

    /// Reads `~/.codex/auth.json`. Returns `None` when not signed in.
    pub fn read(&self) -> Option<(AccountRow, Option<UsageCredential>)> {
        let auth = CodexAuth::read(&self.paths.codex_default_home())?;
        let now = Utc::now();
        let row = AccountRow {
            identity: auth.identity.clone(),
            organization_name: None,
            plan: auth.plan,
            usage: None,
            problem: None,
        };
        let credential = auth
            .access_token
            .filter(|_| !auth.access_token_expiry.is_some_and(|expiry| expiry <= now))
            .map(|access_token| UsageCredential {
                account_id: auth.identity.organization_id.clone(),
                identity: auth.identity,
                access_token,
            });
        Some((row, credential))
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine;

    use super::*;

    fn jwt(claims: &str) -> String {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.as_bytes());
        format!("eyJhbGciOiJub25lIn0.{payload}.sig")
    }

    #[test]
    fn parses_codex_auth_json_for_identity_plan_and_token_expiry() {
        let id = jwt(
            r#"{"email":"eric@example.com","https://api.openai.com/auth":{"chatgpt_account_id":"acct-1","chatgpt_plan_type":"plus"}}"#,
        );
        let access = jwt(r#"{"exp":4102444800}"#);
        let json = serde_json::json!({
            "tokens": { "id_token": id, "access_token": access, "account_id": "acct-1" }
        });

        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
        fs::create_dir_all(paths.codex_default_home()).unwrap();
        fs::write(paths.codex_default_home().join("auth.json"), json.to_string()).unwrap();

        let (row, cred) = CodexReader::new(paths).read().unwrap();
        assert_eq!(row.identity, AccountIdentity::new("eric@example.com", Some("acct-1".into())));
        assert_eq!(row.plan.as_deref(), Some("plus"));
        let cred = cred.unwrap();
        assert_eq!(cred.account_id.as_deref(), Some("acct-1"));
        assert!(!cred.access_token.is_empty());
    }

    #[test]
    fn returns_none_when_codex_is_not_signed_in() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AccountPaths { home: dir.path().to_path_buf() };
        assert!(CodexReader::new(paths).read().is_none());
    }
}
