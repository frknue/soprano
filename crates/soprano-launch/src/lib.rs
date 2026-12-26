//! How a pane's process starts: argv, working directory and environment for plain shells,
//! agent CLIs (with their launch-scoped Soprano hooks) and chat ACP servers, plus the
//! login-shell command runner the accounts and automations layers use.
//!
//! Ports `TerminalConfig` (`Terminal/TerminalSurfaceView.swift`), `AgentChatLaunch`
//! (`Chat/AgentChatSession.swift`), `CommandRunner` (`Accounts/CommandRunner.swift`),
//! `SopranoResources`, and the child environment and shell integration Ghostty used to add
//! (`ghostty/src/termio/{Exec,shell_integration}.zig`).

pub mod approvals;
pub mod chat;
pub mod command_runner;
pub mod integrations;
pub mod quote;
pub mod remote;
pub mod resources;
pub mod setup;
pub mod shell_integration;
pub mod spec;
pub mod typed;

pub use approvals::bypass_approvals;
pub use chat::{ChatLaunch, OrchestratorMcp};
pub use command_runner::{
    CancelToken, CommandError, CommandResult, CommandRunner, LineHandler, RunOptions, StdinChannel,
};
pub use quote::{ShellFlavor, shell_quoted};
pub use remote::{
    MachineCheck, RemoteProgram, RemoteTarget, check_machine, remote_kill_command, remote_session_name,
    ssh_arguments,
};
pub use resources::Resources;
pub use shell_integration::{ShellFeatures, ShellIntegrationConfig, ShellIntegrationMode};
pub use spec::{
    AccountAdjustments, AgentRequest, LaunchContext, LaunchSpec, Platform, capture_login_shell_env,
    fallback_shell, launch_arguments,
};
pub use typed::{typed_account_differs, typed_chat_agent};
