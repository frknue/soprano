//! What new Codex panes need from the user's account selection.
//!
//! `AccountsController` updates this when Codex selection changes, and
//! `soprano-launch` reads it when starting a Codex agent pane or chat tab:
//! - `codex`: `CODEX_HOME=<managed home>`, synced with `~/.codex` first;
//!   nothing for the System default.
//! - Every other agent: untouched (Claude Code and Antigravity switch globally
//!   in their own live credential stores).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use crate::codex::CodexHomeLinker;

/// Environment variables and extra CLI arguments for a new agent pane.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Adjustments {
    pub environment: BTreeMap<String, String>,
    pub arguments: Vec<String>,
}

#[derive(Default)]
struct Choices {
    codex_home: Option<PathBuf>,
    codex_source: Option<PathBuf>,
}

/// Thread-safe bridge from `AccountsController` to pane launch.
pub struct AccountLaunchState {
    choices: Mutex<Choices>,
}

static SHARED: LazyLock<Arc<AccountLaunchState>> = LazyLock::new(|| Arc::new(AccountLaunchState::new()));

impl AccountLaunchState {
    pub fn shared() -> Arc<Self> {
        Arc::clone(&SHARED)
    }

    pub fn new() -> Self {
        Self { choices: Mutex::new(Choices::default()) }
    }

    pub fn update(&self, codex_home: Option<PathBuf>, codex_source: PathBuf) {
        let mut choices = self.choices.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        choices.codex_home = codex_home;
        choices.codex_source = Some(codex_source);
    }

    /// Extra environment and arguments for an agent pane of `profile_id`
    /// (`codex` gets `CODEX_HOME` when a managed account is active; every
    /// other agent starts untouched).
    pub fn adjustments(&self, profile_id: &str) -> Adjustments {
        if profile_id != "codex" {
            return Adjustments::default();
        }
        let (codex_home, codex_source) = {
            let choices = self.choices.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            (choices.codex_home.clone(), choices.codex_source.clone())
        };
        let (Some(codex_home), Some(codex_source)) = (codex_home, codex_source) else {
            return Adjustments::default();
        };
        // Link whatever ~/.codex gained since the account was added, and fold
        // back any shared file Codex replaced while running here.
        let _ = CodexHomeLinker::sync(&codex_home, &codex_source);
        Adjustments {
            environment: BTreeMap::from([(
                "CODEX_HOME".to_owned(),
                codex_home.to_string_lossy().into_owned(),
            )]),
            arguments: Vec::new(),
        }
    }
}

impl Default for AccountLaunchState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    #[test]
    fn a_codex_pane_starts_in_the_chosen_accounts_home() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("dot-codex");
        let home = root.path().join("account/home");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::write(source.join("config.toml"), "model = \"x\"").unwrap();

        let state = AccountLaunchState::new();
        state.update(Some(home.clone()), source);

        let adjustments = state.adjustments("codex");
        assert_eq!(adjustments.environment.get("CODEX_HOME").map(Path::new), Some(home.as_path()));
        assert!(adjustments.arguments.is_empty());
        assert!(home.join("config.toml").exists());
    }

    #[test]
    fn other_agents_start_untouched_by_account_choices() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("dot-codex");
        let home = root.path().join("account/home");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&home).unwrap();

        let state = AccountLaunchState::new();
        state.update(Some(home), source);

        assert_eq!(state.adjustments("claude-code"), Adjustments::default());
        assert_eq!(state.adjustments("agy"), Adjustments::default());
        assert_eq!(state.adjustments("omp"), Adjustments::default());
    }

    #[test]
    fn a_codex_pane_on_the_system_default_gets_no_codex_home() {
        let state = AccountLaunchState::new();
        state.update(None, PathBuf::from("/nonexistent"));
        assert_eq!(state.adjustments("codex"), Adjustments::default());
    }
}
