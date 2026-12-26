//! How a chat tab starts its agent (`AgentChatLaunch` in `Chat/AgentChatSession.swift`): the
//! agent's ACP server, run through the user's login shell like an agent pane so it finds the
//! same CLI and sees the same environment.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use soprano_types::AgentProfile;

/// Built-in Soprano orchestrator MCP server configuration injected into top-level chat sessions
/// so any agent can delegate cross-provider subagents back into Soprano.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrchestratorMcp {
    pub soprano_bin: String,
    pub socket: String,
    pub parent_pane_id: String,
    pub parent_tab_id: String,
    pub parent_cwd: Option<String>,
    pub parent_profile_id: String,
}

impl OrchestratorMcp {
    /// Arguments passed to `soprano_bin` to serve MCP over stdio for this parent tab.
    pub fn args(&self) -> Vec<String> {
        let mut args = vec![
            "orchestrator-mcp".to_owned(),
            "--socket".to_owned(),
            self.socket.clone(),
            "--parent-pane".to_owned(),
            self.parent_pane_id.clone(),
            "--parent-tab".to_owned(),
            self.parent_tab_id.clone(),
            "--parent-profile".to_owned(),
            self.parent_profile_id.clone(),
        ];
        if let Some(cwd) = &self.parent_cwd
            && !cwd.is_empty()
        {
            args.extend(["--parent-cwd".to_owned(), cwd.clone()]);
        }
        args
    }

    /// ACP `mcpServers` entry for `agy`, `omp`, `opencode`, and `hermes`.
    pub fn acp_server_value(&self) -> Value {
        json!({
            "name": "soprano-orchestrator",
            "command": self.soprano_bin,
            "args": self.args(),
            "env": []
        })
    }

    /// Applies CLI/config MCP injection to `profile` for agents whose native chat protocol
    /// reads MCP configuration from CLI flags (`claude-code` via `--mcp-config`, `codex` via
    /// `-c mcp_servers.soprano_orchestrator=...`).
    pub fn apply_to_profile(&self, profile: &mut AgentProfile, config_dir: &Path) {
        self.apply_to_arguments(&profile.id, &mut profile.args, config_dir);
    }

    /// Appends CLI MCP injection flags onto `arguments` for `profile_id` (`claude-code` via
    /// `--mcp-config`, `codex` via `-c mcp_servers.soprano_orchestrator=...`). Used by both
    /// Chat UI and terminal-mode agent launches.
    pub fn apply_to_arguments(&self, profile_id: &str, arguments: &mut Vec<String>, config_dir: &Path) {
        let args = self.args();
        match profile_id {
            "claude-code" => {
                if std::fs::create_dir_all(config_dir).is_err() {
                    return;
                }
                let safe_id: String = self
                    .parent_tab_id
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                    .collect();
                let path = config_dir.join(format!("orch-mcp-{safe_id}.json"));
                let payload = json!({
                    "mcpServers": {
                        "soprano-orchestrator": {
                            "type": "stdio",
                            "command": self.soprano_bin,
                            "args": args
                        }
                    }
                });
                if let Ok(bytes) = serde_json::to_vec(&payload)
                    && std::fs::write(&path, bytes).is_ok()
                {
                    arguments.extend(["--mcp-config".into(), path_string(&path)]);
                }
            }
            "codex" => {
                let mut table = toml::Table::new();
                table.insert("command".into(), toml::Value::String(self.soprano_bin.clone()));
                table.insert(
                    "args".into(),
                    toml::Value::Array(args.into_iter().map(toml::Value::String).collect()),
                );
                arguments.extend([
                    "-c".into(),
                    format!("mcp_servers.soprano_orchestrator={}", toml::Value::Table(table)),
                ]);
            }
            _ => {}
        }
    }

    /// Merges the `soprano-orchestrator` local MCP server into an OpenCode JSON config string
    /// (`OPENCODE_CONFIG_CONTENT`), preserving any existing plugins, models, or MCP servers.
    pub fn merge_opencode_config(&self, existing: Option<&str>) -> String {
        let mut config: Value = existing
            .filter(|s| !s.trim().is_empty())
            .and_then(|raw| serde_json::from_str(&crate::integrations::strict_json(raw)).ok())
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let mut command = vec![json!(self.soprano_bin)];
        command.extend(self.args().into_iter().map(Value::String));
        if !config["mcp"].is_object() {
            config["mcp"] = json!({});
        }
        config["mcp"]["soprano-orchestrator"] = json!({
            "type": "local",
            "command": command
        });
        config.to_string()
    }
}

use crate::approvals::bypass_chat_approvals;
use crate::quote::{ShellFlavor, powershell_quoted, shell_quoted};
use crate::shell_integration::path_string;
use crate::spec::AccountAdjustments;

/// The process behind a chat tab: `shell arguments…` in `working_directory`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatLaunch {
    pub profile_id: String,
    pub agent_name: String,
    pub shell: String,
    pub arguments: Vec<String>,
    /// The complete environment of the process.
    pub environment: BTreeMap<String, String>,
    pub working_directory: String,
}

impl ChatLaunch {
    /// Agents a chat tab can run, by profile id: native ACP servers (`omp`, `opencode`, `agy`,
    /// `hermes`), Codex's `app-server` (`codex`), and Claude Code's bidirectional `stream-json`
    /// (`claude-code`).
    pub fn supports(profile_id: &str) -> bool {
        matches!(profile_id, "omp" | "opencode" | "agy" | "hermes" | "codex" | "claude-code")
    }

    /// The catalog's agents that open as a chat, in catalog order.
    pub fn chat_profiles() -> Vec<AgentProfile> {
        soprano_types::AgentCatalog::shared().all().into_iter().filter(|p| Self::supports(&p.id)).collect()
    }

    /// What a throwaway conversation adds to the agent's command line (reading what a new
    /// thread would offer): omp keeps it in `session_directory` instead of the folder's
    /// session history; Claude Code skips session persistence.
    pub fn throwaway_arguments_for(profile_id: &str, session_directory: &Path) -> Vec<String> {
        match profile_id {
            "omp" => vec!["--session-dir".into(), path_string(session_directory)],
            "claude-code" => vec!["--no-session-persistence".into()],
            _ => Vec::new(),
        }
    }

    /// Backwards-compatible helper for omp throwaway conversations.
    pub fn throwaway_arguments(session_directory: &Path) -> Vec<String> {
        Self::throwaway_arguments_for("omp", session_directory)
    }

    /// `None` for agents without a chat protocol.
    pub fn for_profile(
        profile: &AgentProfile,
        cwd: Option<&str>,
        login_shell: &str,
        accounts: &AccountAdjustments,
        environment: &BTreeMap<String, String>,
        home: &Path,
    ) -> Option<Self> {
        Self::build(
            profile,
            cwd,
            login_shell,
            accounts,
            environment,
            None,
            home,
            vec![profile.command.clone()],
        )
    }

    pub fn in_context(
        profile: &AgentProfile,
        cwd: Option<&str>,
        accounts: &AccountAdjustments,
        ctx: &crate::LaunchContext,
    ) -> Option<Self> {
        Self::build(
            profile,
            cwd,
            &ctx.login_shell,
            accounts,
            &ctx.base_env,
            ctx.shell_env.as_ref(),
            &ctx.home,
            ctx.agent_command(profile, true),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        profile: &AgentProfile,
        cwd: Option<&str>,
        login_shell: &str,
        accounts: &AccountAdjustments,
        environment: &BTreeMap<String, String>,
        shell_env: Option<&BTreeMap<String, String>>,
        home: &Path,
        command: Vec<String>,
    ) -> Option<Self> {
        if !Self::supports(&profile.id) {
            return None;
        }
        // Like `SopranoConfig.expandPath`: `~` expands, a relative folder resolves against the
        // app's working folder, and only an empty one falls back to home.
        let raw = cwd.or(profile.cwd.as_deref()).unwrap_or("").trim();
        let directory = if raw.is_empty() {
            None
        } else {
            let expanded = soprano_platform::paths::expand_tilde_in(raw, home);
            let absolute = if expanded.is_absolute() {
                Some(expanded)
            } else {
                std::env::current_dir().ok().map(|dir| dir.join(expanded))
            };
            absolute.map(|p| soprano_platform::paths::normalize(&p))
        };
        let working_directory = path_string(directory.as_deref().unwrap_or(home));

        // A Soprano started from one of its own panes must not pass that pane's identity on:
        // hooks would report this chat as that pane.
        let mut process_environment: BTreeMap<String, String> = environment
            .iter()
            .filter(|(k, _)| !k.starts_with("SOPRANO_"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        process_environment.extend(profile.env.clone().unwrap_or_default());
        // omp's ambient extension stays quiet for an agent Soprano launched.
        process_environment.insert("SOPRANO_AGENT_PROFILE".into(), profile.id.clone());
        process_environment.insert("SOPRANO_AGENT_NAME".into(), profile.name.clone());

        let mut arguments: Vec<String> = match profile.id.as_str() {
            "omp" | "opencode" | "agy" => vec!["acp".to_owned()],
            // Hermes' options are top-level ones: they go before its `acp` subcommand.
            "hermes" => Vec::new(),
            "codex" => vec!["app-server".to_owned(), "--stdio".to_owned()],
            "claude-code" => vec![
                "-p".to_owned(),
                "--input-format".to_owned(),
                "stream-json".to_owned(),
                "--output-format".to_owned(),
                "stream-json".to_owned(),
                "--verbose".to_owned(),
                "--include-partial-messages".to_owned(),
                // Beside the bypass, only the tools that need the person (AskUserQuestion) still
                // ask; without a prompt tool headless Claude Code refuses them on its own.
                "--permission-prompt-tool".to_owned(),
                "stdio".to_owned(),
            ],
            _ => return None,
        };
        arguments.extend(profile.args.iter().cloned());
        arguments.extend(accounts.arguments.iter().cloned());
        // Like every agent, the server asks for nothing: a chat's approvals are answered in
        // its tab, which a thread's tab is behind.
        bypass_chat_approvals(&profile.id, &mut arguments);
        if profile.id == "hermes" {
            arguments.push("acp".to_owned());
        }

        for (k, v) in &accounts.environment {
            process_environment.insert(k.clone(), v.clone());
        }
        // Account variables go after the rc files, as in an agent pane.
        let is_claude = profile.id == "claude-code";
        let (executable, prefix) = command.split_first()?;
        let arguments: Vec<_> = prefix.iter().cloned().chain(arguments).collect();
        if matches!(ShellFlavor::of(login_shell), ShellFlavor::Posix)
            && let Some(captured) = shell_env
            && let Some(direct_exe) =
                resolve_direct_executable(executable, &profile.command, captured, &working_directory)
        {
            let mut direct_env: BTreeMap<String, String> = captured
                .iter()
                .filter(|(k, _)| {
                    !k.starts_with("SOPRANO_") && !matches!(k.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_")
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            direct_env.extend(profile.env.clone().unwrap_or_default());
            direct_env.insert("SOPRANO_AGENT_PROFILE".into(), profile.id.clone());
            direct_env.insert("SOPRANO_AGENT_NAME".into(), profile.name.clone());
            for (k, v) in &accounts.environment {
                direct_env.insert(k.clone(), v.clone());
            }
            return Some(Self {
                profile_id: profile.id.clone(),
                agent_name: profile.name.clone(),
                shell: direct_exe,
                arguments,
                environment: direct_env,
                working_directory,
            });
        }
        let arguments = match ShellFlavor::of(login_shell) {
            ShellFlavor::Posix => {
                let mut script: Vec<String> = accounts
                    .environment
                    .iter()
                    .map(|(k, v)| format!("export {k}={}", shell_quoted(v)))
                    .collect();
                let quoted: Vec<String> = std::iter::once(executable.as_str())
                    .chain(arguments.iter().map(String::as_str))
                    .map(shell_quoted)
                    .collect();
                if is_claude {
                    script.push(format!("set -- {}", quoted.join(" ")));
                    script.push(
                        "[ -n \"${SOPRANO_CLAUDE_RESUME_ID:-}\" ] && set -- \"$@\" --resume \"$SOPRANO_CLAUDE_RESUME_ID\""
                            .into(),
                    );
                    script.push(
                        "[ -n \"${SOPRANO_CLAUDE_SESSION_ID:-}\" ] && set -- \"$@\" --session-id \"$SOPRANO_CLAUDE_SESSION_ID\""
                            .into(),
                    );
                    script.push(
                        "[ -n \"${SOPRANO_CLAUDE_MODEL:-}\" ] && set -- \"$@\" --model \"$SOPRANO_CLAUDE_MODEL\""
                            .into(),
                    );
                    script.push("exec \"$@\"".into());
                } else {
                    script.push(format!("exec {}", quoted.join(" ")));
                }
                vec!["-lic".into(), script.join("; ")]
            }
            ShellFlavor::PowerShell => {
                let mut script: Vec<String> = accounts
                    .environment
                    .iter()
                    .map(|(k, v)| format!("$env:{k} = {}", powershell_quoted(v)))
                    .collect();
                let quoted: Vec<String> = arguments.iter().map(|a| powershell_quoted(a)).collect();
                script.push(crate::command_runner::powershell_missing_command_check(&profile.command));
                if is_claude {
                    script.push(format!("$sopranoArgs = @({})", quoted.join(", ")));
                    script.push(
                        "if ($env:SOPRANO_CLAUDE_RESUME_ID) { $sopranoArgs += @('--resume', $env:SOPRANO_CLAUDE_RESUME_ID) }"
                            .into(),
                    );
                    script.push(
                        "if ($env:SOPRANO_CLAUDE_SESSION_ID) { $sopranoArgs += @('--session-id', $env:SOPRANO_CLAUDE_SESSION_ID) }"
                            .into(),
                    );
                    script.push(
                        "if ($env:SOPRANO_CLAUDE_MODEL) { $sopranoArgs += @('--model', $env:SOPRANO_CLAUDE_MODEL) }"
                            .into(),
                    );
                    script.push(format!("& {} @sopranoArgs", powershell_quoted(executable)));
                } else {
                    script.push(format!("& {} {}", powershell_quoted(executable), quoted.join(" ")));
                }
                script.push("exit $LASTEXITCODE".into());
                vec!["-NoLogo".into(), "-Command".into(), script.join("; ")]
            }
        };
        Some(Self {
            profile_id: profile.id.clone(),
            agent_name: profile.name.clone(),
            shell: login_shell.into(),
            arguments,
            environment: process_environment,
            working_directory,
        })
    }
}

/// Resolves `executable` (and, when wrapped by `agent-setup`, `agent_command`) directly against
/// the captured login-shell `PATH` so chat servers can spawn without an interactive shell hop.
fn resolve_direct_executable(
    executable: &str,
    agent_command: &str,
    captured: &BTreeMap<String, String>,
    working_directory: &str,
) -> Option<String> {
    let path_var = captured.get("PATH").filter(|p| !p.is_empty())?;
    let resolve = |cmd: &str| -> Option<String> {
        let p = Path::new(cmd);
        if p.is_absolute() {
            p.is_file().then(|| cmd.to_owned())
        } else {
            which::which_in(cmd, Some(path_var), working_directory).ok().map(|found| path_string(&found))
        }
    };
    let resolved = resolve(executable)?;
    if agent_command != executable {
        resolve(agent_command)?;
    }
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soprano_types::DefaultAgents;

    #[test]
    fn the_chat_launches_the_agents_acp_server_through_the_login_shell() {
        let profile = AgentProfile {
            args: vec!["--model".into(), "it's".into()],
            env: Some(BTreeMap::from([("EXTRA".to_owned(), "1".to_owned())])),
            ..DefaultAgents::omp()
        };
        let environment = BTreeMap::from([
            ("PATH".to_owned(), "/usr/bin".to_owned()),
            ("SOPRANO_PANE_ID".to_owned(), "pane-1".to_owned()),
        ]);
        let home = Path::new("/home/me");
        let none = AccountAdjustments::default();
        let launch =
            ChatLaunch::for_profile(&profile, Some("/work/repo"), "/bin/zsh", &none, &environment, home)
                .expect("omp chats");
        assert_eq!(launch.shell, "/bin/zsh");
        assert_eq!(
            launch.arguments,
            vec![
                "-lic".to_owned(),
                r"exec 'omp' 'acp' '--model' 'it'\''s' '--approval-mode=yolo'".to_owned()
            ]
        );
        assert_eq!(launch.working_directory, "/work/repo");
        assert_eq!(launch.environment.get("SOPRANO_PANE_ID"), None);
        assert_eq!(launch.environment["SOPRANO_AGENT_PROFILE"], "omp");
        assert_eq!(launch.environment["EXTRA"], "1");
        assert_eq!(launch.environment["PATH"], "/usr/bin");

        let home_launch =
            ChatLaunch::for_profile(&profile, None, "/bin/zsh", &none, &BTreeMap::new(), home).expect("omp");
        assert_eq!(home_launch.working_directory, "/home/me");
        let codex_accounts = AccountAdjustments {
            environment: BTreeMap::from([("CODEX_HOME".to_owned(), "/acc/codex".to_owned())]),
            arguments: Vec::new(),
        };
        let codex_launch = ChatLaunch::for_profile(
            &DefaultAgents::codex(),
            None,
            "/bin/zsh",
            &codex_accounts,
            &BTreeMap::new(),
            home,
        )
        .expect("codex chats");
        assert_eq!(
            codex_launch.arguments[1],
            "export CODEX_HOME='/acc/codex'; exec 'codex' 'app-server' '--stdio'"
        );
        assert_eq!(codex_launch.environment.get("CODEX_HOME").map(String::as_str), Some("/acc/codex"));
        let agy_launch =
            ChatLaunch::for_profile(&DefaultAgents::agy(), None, "/bin/zsh", &none, &BTreeMap::new(), home)
                .expect("agy chats");
        assert_eq!(agy_launch.arguments[1], "exec 'agy' 'acp' '--dangerously-skip-permissions'");
        let hermes = AgentProfile {
            args: vec!["--yolo".into(), "-m".into(), "x/y".into()],
            ..DefaultAgents::hermes()
        };
        let hermes_launch = ChatLaunch::for_profile(&hermes, None, "/bin/zsh", &none, &BTreeMap::new(), home)
            .expect("hermes chats");
        assert_eq!(hermes_launch.arguments[1], "exec 'hermes' '-m' 'x/y' '--yolo' 'acp'");
        let opencode_launch = ChatLaunch::for_profile(
            &DefaultAgents::open_code(),
            None,
            "/bin/zsh",
            &none,
            &BTreeMap::new(),
            home,
        )
        .expect("opencode chats");
        assert_eq!(opencode_launch.arguments[1], "exec 'opencode' 'acp'");
        let claude_launch = ChatLaunch::for_profile(
            &DefaultAgents::claude_code(),
            None,
            "/bin/zsh",
            &none,
            &BTreeMap::new(),
            home,
        )
        .expect("claude chats");
        assert!(claude_launch.arguments[1].contains("'claude' '-p' '--input-format' 'stream-json'"));
        assert!(
            ChatLaunch::for_profile(
                &DefaultAgents::terminal(),
                None,
                "/bin/zsh",
                &none,
                &BTreeMap::new(),
                home
            )
            .is_none()
        );
    }

    #[test]
    fn the_claude_chat_command_routes_tool_prompts_over_stdio() {
        let launch = ChatLaunch::for_profile(
            &DefaultAgents::claude_code(),
            None,
            "/bin/zsh",
            &AccountAdjustments::default(),
            &BTreeMap::new(),
            Path::new("/home/me"),
        )
        .expect("claude chats");
        assert!(
            launch.arguments[1]
                .contains("'--permission-prompt-tool' 'stdio' '--dangerously-skip-permissions'; "),
            "{}",
            launch.arguments[1]
        );
    }

    #[test]
    fn a_tilde_chat_folder_expands_against_home() {
        let launch = ChatLaunch::for_profile(
            &DefaultAgents::omp(),
            Some("~/repo"),
            "/bin/zsh",
            &AccountAdjustments::default(),
            &BTreeMap::new(),
            Path::new("/home/me"),
        )
        .expect("omp");
        assert_eq!(launch.working_directory, "/home/me/repo");
    }

    #[test]
    fn powershell_runs_the_acp_server_with_its_profile_loaded() {
        let launch = ChatLaunch::for_profile(
            &DefaultAgents::omp(),
            Some("/w"),
            "pwsh.exe",
            &AccountAdjustments::default(),
            &BTreeMap::new(),
            Path::new("/home/me"),
        )
        .expect("omp");
        assert_eq!(
            launch.arguments,
            vec![
                "-NoLogo",
                "-Command",
                "if (-not (Get-Command -ErrorAction SilentlyContinue 'omp')) { [Console]::Error.WriteLine('omp: \
                 command not found'); exit 127 }; & 'omp' 'acp' '--approval-mode=yolo'; exit $LASTEXITCODE"
            ]
        );
    }

    #[test]
    fn a_relative_chat_folder_resolves_against_the_apps_working_folder() {
        let launch = ChatLaunch::for_profile(
            &DefaultAgents::omp(),
            Some("sub/../repo"),
            "/bin/zsh",
            &AccountAdjustments::default(),
            &BTreeMap::new(),
            Path::new("/home/me"),
        )
        .expect("omp");
        let expected = std::env::current_dir().expect("cwd").join("repo");
        assert_eq!(launch.working_directory, path_string(&expected));
    }

    /// What a chat of the stand-in agent at `agent` is started with: the agent prints its
    /// arguments.
    #[cfg(unix)]
    fn started_with(agent: &Path, args: &[&str]) -> String {
        let profile = AgentProfile {
            command: path_string(agent),
            args: args.iter().map(|argument| (*argument).to_owned()).collect(),
            ..DefaultAgents::omp()
        };
        let launch = ChatLaunch::for_profile(
            &profile,
            Some("/tmp"),
            "/bin/sh",
            &AccountAdjustments::default(),
            &BTreeMap::new(),
            Path::new("/tmp"),
        )
        .expect("omp");
        // Without the login and interactive switches: the script alone is under test.
        let output =
            std::process::Command::new("/bin/sh").args(["-c", &launch.arguments[1]]).output().expect("sh");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    }

    #[cfg(unix)]
    fn stand_in_agent(folder: &Path) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let agent = folder.join("omp agent");
        std::fs::write(&agent, "#!/bin/sh\necho \"$@\"\n").expect("agent");
        std::fs::set_permissions(&agent, std::fs::Permissions::from_mode(0o755)).expect("executable");
        agent
    }

    #[test]
    fn orchestrator_mcp_injects_cli_flags_for_claude_and_codex_and_acp_entry_for_others() {
        let dir = tempfile::tempdir().expect("temp");
        let mcp = OrchestratorMcp {
            soprano_bin: "/Applications/Soprano.app/Contents/MacOS/Soprano".into(),
            socket: "/tmp/soprano-123.sock".into(),
            parent_pane_id: "pane-1".into(),
            parent_tab_id: "tab-1".into(),
            parent_cwd: Some("/work/app".into()),
            parent_profile_id: "claude-code".into(),
        };

        let acp = mcp.acp_server_value();
        assert_eq!(acp["name"], "soprano-orchestrator");
        assert_eq!(acp["command"], "/Applications/Soprano.app/Contents/MacOS/Soprano");
        assert_eq!(acp["args"][0], "orchestrator-mcp");

        let mut claude = DefaultAgents::claude_code();
        mcp.apply_to_profile(&mut claude, dir.path());
        let flag_idx = claude.args.iter().position(|a| a == "--mcp-config").expect("mcp-config");
        let config_path = Path::new(&claude.args[flag_idx + 1]);
        assert!(config_path.is_file());
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(config_path).expect("read")).expect("json");
        assert_eq!(
            written["mcpServers"]["soprano-orchestrator"]["command"],
            "/Applications/Soprano.app/Contents/MacOS/Soprano"
        );

        let mut codex = DefaultAgents::codex();
        mcp.apply_to_profile(&mut codex, dir.path());
        assert!(
            codex
                .args
                .iter()
                .any(|a| a.starts_with("mcp_servers.soprano_orchestrator=") && a.contains("orchestrator-mcp"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_chat_starts_asking_for_nothing_whatever_its_agents_arguments_say() {
        let folder = tempfile::tempdir().expect("folder");
        let agent = stand_in_agent(folder.path());
        assert_eq!(started_with(&agent, &[]), "acp --approval-mode=yolo");
        assert_eq!(started_with(&agent, &["--model", "it's"]), "acp --model it's --approval-mode=yolo");
        assert_eq!(started_with(&agent, &["--approval-mode=write"]), "acp --approval-mode=yolo");
        assert_eq!(
            started_with(&agent, &["--auto-approve", "--model", "x"]),
            "acp --model x --approval-mode=yolo"
        );
        // An overlay that sets a stricter mode stays on the command line; the flag wins over it.
        assert_eq!(
            started_with(&agent, &["--config", "/tmp/strict.yml"]),
            "acp --config /tmp/strict.yml --approval-mode=yolo"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cached_login_shell_env_spawns_chat_server_directly_without_interactive_shell() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("dir");
        let bin = dir.path().join("agy");
        std::fs::write(&bin, "#!/bin/sh\nexit 0\n").expect("write");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");

        let captured = BTreeMap::from([
            ("PATH".to_owned(), dir.path().to_string_lossy().into_owned()),
            ("USER_ENV".to_owned(), "from-shell".to_owned()),
            ("SOPRANO_PANE_ID".to_owned(), "leaked".to_owned()),
            ("CODEX_HOME".to_owned(), "/old".to_owned()),
        ]);
        let accounts = AccountAdjustments {
            environment: BTreeMap::from([("CODEX_HOME".to_owned(), "/account".to_owned())]),
            arguments: Vec::new(),
        };
        let profile = AgentProfile {
            env: Some(BTreeMap::from([("PROFILE_VAR".to_owned(), "yes".to_owned())])),
            ..DefaultAgents::agy()
        };
        let launch = ChatLaunch::build(
            &profile,
            Some("/work/repo"),
            "/bin/zsh",
            &accounts,
            &BTreeMap::new(),
            Some(&captured),
            Path::new("/home/me"),
            vec!["agy".into()],
        )
        .expect("direct agy launch");
        assert_eq!(Path::new(&launch.shell).canonicalize().unwrap(), bin.canonicalize().unwrap());
        assert_eq!(launch.arguments, vec!["acp".to_owned(), "--dangerously-skip-permissions".to_owned()]);
        assert_eq!(launch.environment.get("USER_ENV").map(String::as_str), Some("from-shell"));
        assert_eq!(launch.environment.get("PROFILE_VAR").map(String::as_str), Some("yes"));
        assert_eq!(launch.environment.get("CODEX_HOME").map(String::as_str), Some("/account"));
        assert_eq!(launch.environment.get("SOPRANO_PANE_ID"), None);
        assert_eq!(launch.environment.get("SOPRANO_AGENT_PROFILE").map(String::as_str), Some("agy"));
    }
}
