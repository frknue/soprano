//! Read-only lookup of live logins in the OS secret store.
//!
//! - macOS: the login Keychain through `/usr/bin/security`, which Claude Code
//!   and `agy` trust without triggering a per-build Keychain prompt.
//! - Linux and Windows: the OS secret store through `keyring` (for `agy`;
//!   Claude Code keeps its login in `~/.claude/.credentials.json` there).

use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretStoreError {
    #[error("Keychain: {0}")]
    CommandFailed(String),
    #[error("Secret store: {0}")]
    Unavailable(String),
}

/// Read-only lookup of generic-password items keyed by service and account.
pub trait SecretStore: Send + Sync {
    /// The item's secret, or None when there is no such item.
    fn read(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError>;
}

/// The secret stores the running app reads from.
pub(crate) struct PlatformStores {
    /// Claude Code's credential store besides its file: the Keychain on macOS;
    /// None where Claude Code keeps only `~/.claude/.credentials.json`.
    pub claude_keychain: Option<Arc<dyn SecretStore>>,
    /// `agy`'s OS keyring (`service = "gemini"`, `account = "antigravity"`).
    pub agy_keyring: Arc<dyn SecretStore>,
}

#[cfg(target_os = "macos")]
pub(crate) fn platform_stores() -> PlatformStores {
    let keychain: Arc<dyn SecretStore> = Arc::new(KeychainCli::default());
    PlatformStores { claude_keychain: Some(Arc::clone(&keychain)), agy_keyring: keychain }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn platform_stores() -> PlatformStores {
    PlatformStores { claude_keychain: None, agy_keyring: Arc::new(KeyringStore) }
}

#[cfg(target_os = "macos")]
pub(crate) use keychain::KeychainCli;

#[cfg(target_os = "macos")]
mod keychain {
    use std::time::Duration;

    use soprano_launch::command_runner::{CommandResult, CommandRunner, RunOptions};

    use super::{SecretStore, SecretStoreError};

    /// Generic-password reads through `/usr/bin/security`.
    #[derive(Debug, Clone)]
    pub(crate) struct KeychainCli {
        pub runner: CommandRunner,
        pub executable: String,
    }

    /// `errSecItemNotFound`, which `security` exits with for a missing item.
    const NOT_FOUND_STATUS: i32 = 44;
    const TIMEOUT: Duration = Duration::from_secs(15);

    impl Default for KeychainCli {
        fn default() -> Self {
            Self { runner: CommandRunner::default(), executable: "/usr/bin/security".into() }
        }
    }

    impl KeychainCli {
        #[cfg(test)]
        pub fn with_executable(executable: impl Into<String>) -> Self {
            Self { runner: CommandRunner::default(), executable: executable.into() }
        }

        fn run(&self, arguments: &[&str]) -> Result<CommandResult, SecretStoreError> {
            let arguments: Vec<String> = arguments.iter().map(|argument| (*argument).to_owned()).collect();
            self.runner
                .run(&self.executable, &arguments, RunOptions::with_timeout(TIMEOUT))
                .map_err(|error| SecretStoreError::CommandFailed(error.to_string()))
        }

        /// `security -w` prints a secret that is not plain printable ASCII — JSON
        /// holding an organization name with an umlaut, say — as hex.
        pub fn decoded_secret(output: &str) -> String {
            if output.is_empty()
                || !output.len().is_multiple_of(2)
                || !output.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return output.to_owned();
            }
            let bytes: Option<Vec<u8>> = (0..output.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&output[index..index + 2], 16).ok())
                .collect();
            match bytes.and_then(|bytes| String::from_utf8(bytes).ok()) {
                Some(text) if text.starts_with('{') || text.starts_with('[') => text,
                _ => output.to_owned(),
            }
        }
    }

    impl SecretStore for KeychainCli {
        fn read(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
            let result = self.run(&["find-generic-password", "-s", service, "-a", account, "-w"])?;
            if result.status == NOT_FOUND_STATUS {
                return Ok(None);
            }
            if !result.succeeded() {
                return Err(SecretStoreError::CommandFailed(result.failure_message()));
            }
            let output = result.stdout.strip_suffix('\n').unwrap_or(&result.stdout);
            Ok(Some(Self::decoded_secret(output)))
        }
    }
}

/// The OS secret store through `keyring`: Credential Manager on Windows, Secret
/// Service on Linux.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyringStore;

#[cfg(not(target_os = "macos"))]
impl SecretStore for KeyringStore {
    fn read(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
        let entry = keyring::Entry::new(service, account)
            .map_err(|e| SecretStoreError::Unavailable(e.to_string()))?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(SecretStoreError::Unavailable(error.to_string())),
        }
    }
}

#[cfg(test)]
pub(crate) struct MemorySecretStore {
    items: std::sync::Mutex<std::collections::HashMap<(String, String), String>>,
}

#[cfg(test)]
impl MemorySecretStore {
    pub fn new() -> Self {
        Self { items: std::sync::Mutex::new(std::collections::HashMap::new()) }
    }

    pub fn insert(&self, service: &str, account: &str, secret: &str) {
        self.items.lock().unwrap().insert((service.to_owned(), account.to_owned()), secret.to_owned());
    }
}

#[cfg(test)]
impl SecretStore for MemorySecretStore {
    fn read(&self, service: &str, account: &str) -> Result<Option<String>, SecretStoreError> {
        Ok(self.items.lock().unwrap().get(&(service.to_owned(), account.to_owned())).cloned())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::test_support::make_executable;

    #[test]
    fn hex_encoded_json_from_security_is_decoded_while_plain_secrets_pass_through() {
        let json = r#"{"org":"Müller"}"#;
        let hex: String = json.bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(KeychainCli::decoded_secret(&hex), json);
        assert_eq!(KeychainCli::decoded_secret("deadbeef"), "deadbeef");
        assert_eq!(KeychainCli::decoded_secret("{\"plain\":true}"), "{\"plain\":true}");
    }

    #[test]
    fn keychain_cli_reads_items_and_treats_exit_44_as_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-security");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$3\" = \"present\" ]; then printf '%s\\n' '{\"ok\":true}'; exit 0; fi\nexit 44\n",
        )
        .unwrap();
        make_executable(&script);

        let cli = KeychainCli::with_executable(script.to_string_lossy());
        assert_eq!(cli.read("present", "user").unwrap().as_deref(), Some("{\"ok\":true}"));
        assert_eq!(cli.read("missing", "user").unwrap(), None);
    }
}
