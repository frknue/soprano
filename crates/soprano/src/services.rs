//! The app-lifetime services the views share: persisted state, settings.json, accounts, git
//! branches, saved workspaces, agents' subagents and the IPC endpoint exported to panes.

use std::sync::Arc;

use gpui::Entity;
use soprano_accounts::AccountsController;
use soprano_config::ConfigStore;
use soprano_git::branch::GitBranchMonitor;
use soprano_mobile::MobileController;
use soprano_model::SessionManager;
use soprano_platform::StateStore;

use crate::orchestrator::Orchestrator;
use crate::subagents::SubagentFeed;

#[derive(Clone)]
pub struct Services {
    pub state: StateStore,
    pub config: ConfigStore,
    pub accounts: AccountsController,
    pub mobile: MobileController,
    pub branches: Arc<GitBranchMonitor>,
    /// Saved named workspaces (`SessionManager`).
    pub sessions: Entity<SessionManager>,
    /// What the agents' subagents are doing (`SubagentMonitor` + `Orchestrator`), by tab id.
    pub subagents: Entity<SubagentFeed>,
    /// Live cross-provider subagent orchestrator (`soprano orchestrator-mcp` + UI drawer).
    pub orchestrator: Entity<Orchestrator>,
}
