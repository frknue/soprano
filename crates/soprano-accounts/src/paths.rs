//! Filesystem paths where Claude Code and the Codex CLI keep their default login.

use std::path::PathBuf;

/// Home-relative paths for the live CLI logins; tests override `home` with a temp dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountPaths {
    pub home: PathBuf,
}

impl AccountPaths {
    pub fn live() -> Self {
        Self { home: soprano_platform::paths::home_dir() }
    }

    pub fn claude_credentials_file(&self) -> PathBuf {
        self.home.join(".claude").join(".credentials.json")
    }

    pub fn claude_global_config_file(&self) -> PathBuf {
        self.home.join(".claude.json")
    }

    pub fn codex_default_home(&self) -> PathBuf {
        self.home.join(".codex")
    }
}
