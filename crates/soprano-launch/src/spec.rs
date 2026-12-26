//! What a pane starts (`TerminalConfig` in `Terminal/TerminalSurfaceView.swift`, plus the
//! environment Ghostty added when it spawned the surface's process).

use std::collections::BTreeMap;
use std::path::PathBuf;

use soprano_types::{AgentConversation, AgentLaunch, AgentProfile};

use crate::approvals::bypass_approvals;
use crate::integrations::{
    CodexApprovalSignal, claude_integration_settings, codex_integration_arguments, file_url,
    opencode_cli_config_content, opencode_config_content,
};
use crate::quote::{ShellFlavor, powershell_quoted, shell_quoted};
use crate::resources::Resources;
use crate::shell_integration::{
    ShellIntegrationConfig, apply_shell_integration, apply_terminal_environment, path_string,
};

/// Pane identity variables. Inherited values (a Soprano started from one of its own panes)
/// never pass through: every pane sets its own, and a plain shell must not look like an agent.
/// `OSC7577_TOKEN` is the pane's OSC 7577 (Program Resume) secret: a parent pane's would let
/// a child forge resume reports for that pane.
const PANE_IDENTITY_KEYS: [&str; 9] = [
    "SOPRANO_BIN",
    "SOPRANO_PANE_ID",
    "SOPRANO_TAB_ID",
    "SOPRANO_APP_PID",
    "SOPRANO_SOCKET",
    "SOPRANO_AGENT_PROFILE",
    "SOPRANO_AGENT_NAME",
    "SOPRANO_RESUME_SESSION_ID",
    "OSC7577_TOKEN",
];

/// PATH when neither the profile nor the app has one (Unix only; Windows gets no default).
const DEFAULT_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// How the target OS spells environments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Unix,
    /// Variable names are case-insensitive (`Path` is `PATH`) and lists use `;`.
    Windows,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) { Self::Windows } else { Self::Unix }
    }

    fn list_separator(self) -> char {
        match self {
            Self::Unix => ':',
            Self::Windows => ';',
        }
    }

    /// The key `env` already uses for `name` (any case on Windows).
    pub(crate) fn existing_key(self, env: &BTreeMap<String, String>, name: &str) -> Option<String> {
        match self {
            Self::Unix => env.contains_key(name).then(|| name.to_owned()),
            Self::Windows => env.keys().find(|k| k.eq_ignore_ascii_case(name)).cloned(),
        }
    }

    /// Sets `key`, replacing a differently cased spelling of it on Windows.
    pub(crate) fn insert(self, env: &mut BTreeMap<String, String>, key: String, value: String) {
        if let Some(existing) = self.existing_key(env, &key).filter(|k| *k != key) {
            env.remove(&existing);
        }
        env.insert(key, value);
    }
}

/// Everything about the running app a launch needs. [`LaunchContext::current`] reads it from
/// the process; tests build it by hand.
#[derive(Clone, Debug)]
pub struct LaunchContext {
    /// `SOPRANO_BIN`: the app executable, which also serves the CLI.
    pub soprano_bin: String,
    /// `SOPRANO_APP_PID`.
    pub app_pid: u32,
    /// `SOPRANO_SOCKET`: the IPC endpoint the CLI talks to.
    pub socket: Option<String>,
    /// `TERM_PROGRAM_VERSION`.
    pub app_version: String,
    /// The user's login shell (`DefaultAgents.terminal.command`).
    pub login_shell: String,
    pub resources: Resources,
    /// The environment panes inherit (the app's own).
    pub base_env: BTreeMap<String, String>,
    /// Cached login-shell environment captured once at startup so chat servers can spawn
    /// directly without paying interactive shell rc overhead on every new chat.
    pub shell_env: Option<BTreeMap<String, String>>,
    pub home: PathBuf,
    pub agent_setup: Option<crate::setup::AgentSetup>,
    pub platform: Platform,
    /// `shell-integration`, `shell-integration-features` and `cursor-style-blink` from the
    /// terminal settings.
    pub shell_integration: ShellIntegrationConfig,
}

impl LaunchContext {
    /// Reads the running app. Arguments and variables that are not valid UTF-8 are converted
    /// lossily rather than refused.
    pub fn current(socket: Option<String>, shell_integration: ShellIntegrationConfig) -> Self {
        let soprano_bin = std::env::current_exe()
            .ok()
            .and_then(|p| p.canonicalize().ok())
            .map(|p| path_string(&p))
            .or_else(|| std::env::args_os().next().map(|a| a.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "soprano".into());
        Self {
            soprano_bin,
            app_pid: std::process::id(),
            socket,
            app_version: soprano_platform::identity::app_version().into(),
            login_shell: soprano_platform::shell::user_shell(),
            resources: Resources::locate(),
            base_env: lossy_environment(std::env::vars_os()),
            shell_env: None,
            home: soprano_platform::paths::home_dir(),
            agent_setup: None,
            platform: Platform::current(),
            shell_integration,
        }
    }

    pub fn agent_command(&self, profile: &AgentProfile, chat: bool) -> Vec<String> {
        let mut command = Vec::new();
        if let Some(library) = &self.agent_setup
            && crate::setup::PROFILES.contains(&profile.id.as_str())
        {
            command.extend([
                self.soprano_bin.clone(),
                "agent-setup".into(),
                "run".into(),
                path_string(&library.root),
                profile.id.clone(),
                if chat { "chat".into() } else { "cli".into() },
            ]);
        }
        command.push(profile.command.clone());
        command
    }

    fn flavor(&self) -> ShellFlavor {
        ShellFlavor::of(&self.login_shell)
    }
}

/// How to start a pane's process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchSpec {
    /// Program and arguments; `argv[0]` is looked up on `env["PATH"]`.
    pub argv: Vec<String>,
    /// Working directory; `None` lets the terminal pick (the home folder).
    pub cwd: Option<PathBuf>,
    /// The complete environment of the process.
    pub env: BTreeMap<String, String>,
    /// Typed into the shell once it starts (a profile's `launchScript`, plus a newline).
    pub initial_input: Option<String>,
    /// Keep the pane open after the process exits (Ghostty's `wait-after-command`).
    pub wait_after_command: bool,
}

/// Environment variables and extra arguments the user's account selection adds to an agent
/// launch (such as `CODEX_HOME` for a managed Codex account).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountAdjustments {
    pub environment: BTreeMap<String, String>,
    pub arguments: Vec<String>,
}

static NO_ACCOUNT_ADJUSTMENTS: AccountAdjustments =
    AccountAdjustments { environment: BTreeMap::new(), arguments: Vec::new() };

/// One agent pane to start (`TerminalConfig.forAgent`'s arguments).
#[derive(Clone, Debug)]
pub struct AgentRequest<'a> {
    pub profile: &'a AgentProfile,
    pub cwd: Option<&'a str>,
    pub pane_id: &'a str,
    pub tab_id: &'a str,
    /// The agent's own conversation to resume.
    pub conversation: Option<&'a AgentConversation>,
    /// An automation run's prompt, model and autonomy.
    pub launch: Option<&'a AgentLaunch>,
    /// Account-derived environment and arguments (e.g. `CODEX_HOME`).
    pub accounts: &'a AccountAdjustments,
    /// When set (real Soprano terminal panes), injects Soprano's built-in `soprano-orchestrator`
    /// MCP server into terminal-mode agents (`claude-code`, `codex`, `opencode`), writing any
    /// per-tab MCP config files under this directory.
    pub orchestrator_mcp_dir: Option<&'a std::path::Path>,
}

impl<'a> AgentRequest<'a> {
    pub fn new(profile: &'a AgentProfile, pane_id: &'a str, tab_id: &'a str) -> Self {
        Self {
            profile,
            cwd: None,
            pane_id,
            tab_id,
            conversation: None,
            launch: None,
            accounts: &NO_ACCOUNT_ADJUSTMENTS,
            orchestrator_mcp_dir: None,
        }
    }
}

impl LaunchSpec {
    /// A plain terminal pane: the user's login shell (`TerminalConfig.defaultShell`).
    pub fn default_shell(ctx: &LaunchContext, cwd: Option<&str>, pane_id: &str, tab_id: &str) -> Self {
        let raw = RawConfig { cwd: cwd.map(|c| expand(ctx, c)), ..RawConfig::default() };
        raw.finish(ctx, pane_id, tab_id)
    }

    /// A plain login shell that replaces a Chat UI tab after double `Ctrl+C`: on zsh, starts
    /// through `SopranoZsh/.zshenv` (like [`fallback_shell`] after a CLI agent exits) so extra
    /// `Ctrl+C` presses cannot abort `.zshrc`, Powerlevel10k, plugins or aliases before the
    /// first prompt.
    pub fn fallback_default_shell(
        ctx: &LaunchContext,
        cwd: Option<&str>,
        pane_id: &str,
        tab_id: &str,
    ) -> Self {
        let raw =
            RawConfig { cwd: cwd.map(|c| expand(ctx, c)), protect_zsh_startup: true, ..RawConfig::default() };
        raw.finish(ctx, pane_id, tab_id)
    }

    /// Runs `arguments` in the login shell, then leaves the pane in an interactive login shell
    /// (`TerminalConfig.forCommand`).
    pub fn for_command(
        ctx: &LaunchContext,
        arguments: &[String],
        cwd: Option<&str>,
        pane_id: &str,
        tab_id: &str,
    ) -> Self {
        let argv = match ctx.flavor() {
            ShellFlavor::Posix => {
                let script = [
                    "trap true INT".to_owned(),
                    join_quoted(arguments, shell_quoted),
                    fallback_shell(&ctx.login_shell, ctx.resources.zsh_startup_dir().as_deref()),
                ]
                .join("; ");
                vec![ctx.login_shell.clone(), "-lic".into(), script]
            }
            ShellFlavor::PowerShell => {
                powershell_argv(ctx, &format!("& {}", join_quoted(arguments, powershell_quoted)))
            }
        };
        let raw = RawConfig { argv: Some(argv), cwd: cwd.map(|c| expand(ctx, c)), ..RawConfig::default() };
        raw.finish(ctx, pane_id, tab_id)
    }

    /// An agent pane (`TerminalConfig.forAgent`).
    pub fn for_agent(ctx: &LaunchContext, request: &AgentRequest<'_>) -> Self {
        let profile = request.profile;
        let conversation = request
            .conversation
            .filter(|c| AgentConversation::supports(&profile.id) && AgentConversation::valid_id(&c.id));
        let cwd = conversation
            .and_then(|c| c.cwd.as_deref())
            .or(request.cwd)
            .or(profile.cwd.as_deref())
            .map(|c| expand(ctx, c));

        let mut env = profile.env.clone().unwrap_or_default();
        env.insert("SOPRANO_BIN".into(), ctx.soprano_bin.clone());
        env.insert("SOPRANO_PANE_ID".into(), request.pane_id.into());
        env.insert("SOPRANO_TAB_ID".into(), request.tab_id.into());
        env.insert("SOPRANO_AGENT_PROFILE".into(), profile.id.clone());
        env.insert("SOPRANO_AGENT_NAME".into(), profile.name.clone());
        env.insert("TERM_PROGRAM".into(), "Soprano".into());

        let mut arguments = match conversation {
            Some(c) => c.resume_arguments(&profile.id, &profile.args),
            None => profile.args.clone(),
        };
        if let Some(conversation) = conversation {
            // Custom launch scripts can opt into the same exact-session recovery.
            env.insert("SOPRANO_RESUME_SESSION_ID".into(), conversation.id.clone());
        }
        match profile.id.as_str() {
            "codex" => {
                arguments.extend(codex_integration_arguments(&[&ctx.soprano_bin], CodexApprovalSignal::Osc9))
            }
            "claude-code" => arguments.extend(["--settings".to_owned(), claude_integration_settings()]),
            "opencode" => {
                // What the pane starts with: a profile's env wins over Soprano's own.
                let mut pane_env = inherited_env(ctx);
                pane_env.extend(env.clone());
                // OpenCode 1.x loads a server plugin from the pane's inline config.
                if let Some(plugin) = ctx.resources.opencode_plugin() {
                    let launch = request.launch;
                    let content = opencode_config_content(
                        &file_url(&plugin),
                        launch.and_then(|l| l.model.as_deref()),
                        launch.map(|l| l.model_agents.as_slice()).unwrap_or_default(),
                        &pane_env,
                    );
                    if let Some(content) = content {
                        env.insert("OPENCODE_CONFIG_CONTENT".into(), content);
                    }
                }
                // OpenCode 2 runs sessions in one shared background server that never sees
                // this pane's environment, so it reports from the terminal UI.
                if let Some(tui) = ctx.resources.opencode_tui_plugin()
                    && let Some(content) =
                        opencode_cli_config_content(&path_string(&tui), &pane_env, &ctx.home)
                {
                    env.insert("OPENCODE_CLI_CONFIG_CONTENT".into(), content);
                }
            }
            "omp" => {
                if let Some(extension) = ctx.resources.omp_extension() {
                    arguments.extend(["--extension".to_owned(), path_string(&extension)]);
                }
            }
            _ => {}
        }

        if let (Some(mcp_dir), Some(socket)) = (request.orchestrator_mcp_dir, ctx.socket.as_deref()) {
            let mcp = crate::chat::OrchestratorMcp {
                soprano_bin: ctx.soprano_bin.clone(),
                socket: socket.to_owned(),
                parent_pane_id: request.pane_id.to_owned(),
                parent_tab_id: request.tab_id.to_owned(),
                parent_cwd: cwd.as_deref().map(path_string),
                parent_profile_id: profile.id.clone(),
            };
            match profile.id.as_str() {
                "claude-code" | "codex" => mcp.apply_to_arguments(&profile.id, &mut arguments, mcp_dir),
                "opencode" => {
                    let merged =
                        mcp.merge_opencode_config(env.get("OPENCODE_CONFIG_CONTENT").map(String::as_str));
                    env.insert("OPENCODE_CONFIG_CONTENT".into(), merged);
                }
                _ => {}
            }
        }

        // Before the prompt, which follows the end of options.
        arguments.extend(request.accounts.arguments.iter().cloned());
        bypass_approvals(&profile.id, &mut arguments);

        if let Some(launch) = request.launch {
            // A resumed conversation already has its prompt.
            arguments.extend(launch_arguments(&profile.id, launch, conversation.is_none()));
        }

        for (key, value) in &request.accounts.environment {
            ctx.platform.insert(&mut env, key.clone(), value.clone());
        }
        let mut raw = RawConfig { cwd, env, ..RawConfig::default() };
        match profile.launch_script.as_deref().filter(|s| !s.is_empty()) {
            Some(script) => raw.initial_input = Some(format!("{script}\n")),
            None => {
                let mut command = ctx.agent_command(profile, false);
                command.extend(arguments);
                raw.argv = Some(agent_argv(ctx, &command, &request.accounts.environment));
            }
        }
        raw.finish(ctx, request.pane_id, request.tab_id)
    }
}

/// What a launch with a first message adds to its CLI's command line (an automation run, a
/// thread of the Agent Dashboard): the model, then the prompt, after `--` so a prompt that starts
/// with a dash (a Markdown list) is not read as an option. OpenCode takes its prompt by flag.
pub fn launch_arguments(profile_id: &str, launch: &AgentLaunch, including_prompt: bool) -> Vec<String> {
    let prompt = if including_prompt { launch.prompt.trim() } else { "" };
    let mut arguments: Vec<String> = Vec::new();
    match profile_id {
        "claude-code" | "codex" | "omp" => {
            if let Some(model) = &launch.model {
                if profile_id == "omp" {
                    arguments.push(format!("--model={model}"));
                } else {
                    arguments.extend(["--model".to_owned(), model.clone()]);
                }
            }
            if !prompt.is_empty() {
                arguments.extend(["--".to_owned(), prompt.to_owned()]);
            }
        }
        "opencode" => {
            // Its model goes into OPENCODE_CONFIG_CONTENT; there is no flag. Only a private
            // server reads that: OpenCode 2's shared one never sees the pane.
            if launch.starts_private_server {
                arguments.push("--standalone".into());
            }
            if !prompt.is_empty() {
                arguments.push(format!("--prompt={prompt}"));
            }
        }
        "agy" => {
            if let Some(model) = &launch.model {
                arguments.extend(["--model".to_owned(), model.clone()]);
            }
            if !prompt.is_empty() {
                arguments.push(format!("--prompt-interactive={prompt}"));
            }
        }
        "hermes" => {
            if let Some(model) = &launch.model {
                arguments.extend(["--model".to_owned(), model.clone()]);
            }
            // Only `hermes chat` takes a first message; on a terminal it seeds the interactive
            // session instead of answering once and exiting.
            if !prompt.is_empty() {
                arguments.extend(["chat".to_owned(), format!("--query={prompt}")]);
            }
        }
        _ => {}
    }
    arguments
}

/// Replaces the launch script's shell with an interactive login shell once the agent exits.
///
/// Agents are quit with Ctrl+C, often pressed again while they shut down, and a SIGINT that
/// lands while zsh sources its startup files aborts them, leaving a bare prompt without the
/// user's theme or plugins. zsh therefore starts from `SopranoZsh/.zshenv`, which ignores
/// SIGINT until the first prompt and then hands over to the user's own files; only an
/// exported ZDOTDIR is passed on, as plain `exec` would.
pub fn fallback_shell(login_shell: &str, zsh_startup_dir: Option<&std::path::Path>) -> String {
    let exec = format!("exec {} -l", shell_quoted(login_shell));
    match zsh_startup_dir {
        Some(dir) if soprano_platform::shell::shell_name(login_shell) == "zsh" => format!(
            "if [[ ${{(t)ZDOTDIR}} == *export* ]]; then export SOPRANO_ZSH_ZDOTDIR=\"$ZDOTDIR\"; \
             else unset SOPRANO_ZSH_ZDOTDIR; fi; ZDOTDIR={} {exec}",
            shell_quoted(&path_string(dir))
        ),
        _ => exec,
    }
}

/// The login-shell command line that runs an agent.
///
/// Running the agent directly would skip the user's interactive PATH; use the same login
/// shell as regular terminals so agent CLIs installed on it also start after a workspace
/// restore. When the agent exits, report it and continue in an interactive login shell (see
/// [`fallback_shell`]) so the pane stays a usable terminal instead of a dead surface. That
/// shell is no longer the agent: an agent typed into it must report on its own (omp's
/// ambient extension stays quiet under SOPRANO_AGENT_PROFILE, trusting the launcher's
/// --extension), so the launch identity goes first. The INT trap stops an interactive zsh
/// from abandoning the rest of the line when Ctrl+C kills the agent; children still get
/// default SIGINT, except the exit report, which a Ctrl+C pressed again must not kill: the
/// tab would stay an agent at a shell's prompt.
fn agent_argv(
    ctx: &LaunchContext,
    command: &[String],
    account_env: &BTreeMap<String, String>,
) -> Vec<String> {
    match ctx.flavor() {
        ShellFlavor::Posix => {
            let mut script = vec!["trap true INT".to_owned()];
            // Export after login/rc files so a user's profile cannot override a managed CODEX_HOME.
            for (k, v) in account_env {
                script.push(format!("export {k}={}", shell_quoted(v)));
            }
            script.push(join_quoted(command, shell_quoted));
            script.push(
                "test -z \"$SOPRANO_BIN\" || (trap '' INT; \"$SOPRANO_BIN\" agent-event stopped)".into(),
            );
            script.push("unset SOPRANO_AGENT_PROFILE SOPRANO_AGENT_NAME SOPRANO_RESUME_SESSION_ID".into());
            script.push(fallback_shell(&ctx.login_shell, ctx.resources.zsh_startup_dir().as_deref()));
            vec![ctx.login_shell.clone(), "-lic".into(), script.join("; ")]
        }
        ShellFlavor::PowerShell => {
            // PowerShell has no SIGINT trap to set and stays open with -NoExit, so the pane
            // continues in the same shell after the agent exits.
            let mut script: Vec<String> =
                account_env.iter().map(|(k, v)| format!("$env:{k} = {}", powershell_quoted(v))).collect();
            script.push(format!("& {}", join_quoted(command, powershell_quoted)));
            script.push("if ($env:SOPRANO_BIN) { & $env:SOPRANO_BIN agent-event stopped }".into());
            script.push(
                "Remove-Item -ErrorAction SilentlyContinue Env:SOPRANO_AGENT_PROFILE, \
                 Env:SOPRANO_AGENT_NAME, Env:SOPRANO_RESUME_SESSION_ID"
                    .into(),
            );
            powershell_argv(ctx, &script.join("; "))
        }
    }
}

/// `<shell> -NoLogo -NoExit -Command <script>`: the profile loads (PowerShell's "login"),
/// and the shell stays once the script ends.
fn powershell_argv(ctx: &LaunchContext, script: &str) -> Vec<String> {
    vec![ctx.login_shell.clone(), "-NoLogo".into(), "-NoExit".into(), "-Command".into(), script.into()]
}

fn join_quoted(values: &[String], quote: fn(&str) -> String) -> String {
    values.iter().map(|v| quote(v)).collect::<Vec<_>>().join(" ")
}

fn expand(ctx: &LaunchContext, path: &str) -> PathBuf {
    soprano_platform::paths::expand_tilde_in(path, &ctx.home)
}

/// The app's environment without another pane's identity.
fn inherited_env(ctx: &LaunchContext) -> BTreeMap<String, String> {
    let mut env = ctx.base_env.clone();
    for key in PANE_IDENTITY_KEYS {
        if let Some(existing) = ctx.platform.existing_key(&env, key) {
            env.remove(&existing);
        }
    }
    env
}

/// An OS environment as text: names and values that are not valid UTF-8 are converted
/// lossily (one stray Latin-1 variable must not stop a pane from starting).
pub fn lossy_environment(
    env: impl IntoIterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> BTreeMap<String, String> {
    env.into_iter()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .collect()
}

/// `TerminalConfig` before the surface scoped it to its pane.
#[derive(Default)]
pub(crate) struct RawConfig {
    /// `None`: the login shell (Ghostty's default command).
    pub(crate) argv: Option<Vec<String>>,
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) initial_input: Option<String>,
    /// Start zsh through `SopranoZsh/.zshenv` so extra `Ctrl+C` presses cannot abort startup.
    pub(crate) protect_zsh_startup: bool,
}

impl RawConfig {
    /// `TerminalSurfaceView.scopedConfig` plus what Ghostty added when spawning.
    pub(crate) fn finish(mut self, ctx: &LaunchContext, pane_id: &str, tab_id: &str) -> LaunchSpec {
        self.env.insert("SOPRANO_BIN".into(), ctx.soprano_bin.clone());
        self.env.insert("SOPRANO_APP_PID".into(), ctx.app_pid.to_string());
        self.env.insert("SOPRANO_PANE_ID".into(), pane_id.into());
        self.env.insert("SOPRANO_TAB_ID".into(), tab_id.into());
        self.env.insert("TERM_PROGRAM".into(), "Soprano".into());
        // The secret the pane's terminal checks OSC 7577 resume reports against.
        if let Some(token) = osc7577_token() {
            self.env.insert("OSC7577_TOKEN".into(), token);
        }
        if let Some(socket) = &ctx.socket {
            self.env.insert("SOPRANO_SOCKET".into(), socket.clone());
        }
        if let Some(cli_dir) = cli_dir(ctx) {
            let separator = ctx.platform.list_separator();
            let own = ctx.platform.existing_key(&self.env, "PATH");
            let base = ctx.platform.existing_key(&ctx.base_env, "PATH");
            let inherited = own
                .as_ref()
                .and_then(|k| self.env.get(k))
                .or_else(|| base.as_ref().and_then(|k| ctx.base_env.get(k)))
                .cloned()
                .or_else(|| (ctx.platform == Platform::Unix).then(|| DEFAULT_PATH.to_owned()))
                .filter(|p| !p.is_empty());
            let path = match inherited {
                Some(path) if path.split(separator).any(|entry| entry == cli_dir) => path,
                Some(path) => format!("{cli_dir}{separator}{path}"),
                None => cli_dir,
            };
            // Keep the spelling the environment already uses (`Path` on Windows).
            let key = own.or(base).unwrap_or_else(|| "PATH".into());
            ctx.platform.insert(&mut self.env, key, path);
        }

        if self.argv.is_none()
            && !self.env.contains_key("SOPRANO_AGENT_PROFILE")
            && let Some(library) = &ctx.agent_setup
        {
            match library.shell_bin() {
                Ok(bin) => {
                    self.protect_zsh_startup = true;
                    let key = ctx
                        .platform
                        .existing_key(&self.env, "PATH")
                        .or_else(|| ctx.platform.existing_key(&ctx.base_env, "PATH"))
                        .unwrap_or_else(|| "PATH".into());
                    let prior = self
                        .env
                        .get(&key)
                        .or_else(|| ctx.base_env.get(&key))
                        .map(String::as_str)
                        .unwrap_or_default();
                    let separator = ctx.platform.list_separator();
                    let path = format!("{}{separator}{prior}", bin.display());
                    ctx.platform.insert(&mut self.env, key, path);
                    self.env.insert("SOPRANO_AGENT_LIBRARY".into(), path_string(&library.root));
                }
                Err(error) => eprintln!("Soprano agent setup: {error:#}"),
            }
        }

        // Ghostty's order: the inherited environment, its own variables and shell
        // integration (which reads the inherited ZDOTDIR, ENV and HISTFILE), then the pane's
        // variables, which override any of those, then PWD.
        let mut env = inherited_env(ctx);
        apply_terminal_environment(&mut env, &ctx.resources, &ctx.app_version, &ctx.shell_integration);
        // Like Ghostty at launch: a UTF-8 LANG when no locale is set (an app started from the
        // Dock or Finder has none), so programs and ssh (which passes LANG along) use UTF-8.
        if ctx.platform == Platform::Unix
            && ["LC_ALL", "LC_CTYPE", "LANG"].iter().all(|key| env.get(*key).is_none_or(|v| v.is_empty()))
        {
            let utf8 = if cfg!(target_os = "macos") { "en_US.UTF-8" } else { "C.UTF-8" };
            env.insert("LANG".into(), utf8.into());
        }
        let argv = self.argv.unwrap_or_else(|| login_shell_argv(&ctx.login_shell));
        let zsh_startup = (self.protect_zsh_startup
            && soprano_platform::shell::shell_name(&ctx.login_shell) == "zsh")
            .then(|| ctx.resources.zsh_startup_dir())
            .flatten();
        let argv = if let Some(dir) = zsh_startup {
            // `SopranoZsh/.zshenv` restores the user's ZDOTDIR, ignores SIGINT until the first
            // prompt (including across Powerlevel10k), and loads Ghostty's zsh integration.
            match env.get("ZDOTDIR").cloned() {
                Some(previous) => {
                    env.insert("SOPRANO_ZSH_ZDOTDIR".into(), previous);
                }
                None => {
                    env.remove("SOPRANO_ZSH_ZDOTDIR");
                }
            }
            env.insert("ZDOTDIR".into(), path_string(&dir));
            argv
        } else {
            apply_shell_integration(
                argv,
                &mut env,
                ctx.resources.ghostty_resources_dir(),
                &ctx.home,
                ctx.shell_integration.mode,
            )
        };
        for (key, value) in self.env {
            ctx.platform.insert(&mut env, key, value);
        }
        // The shell then shows the folder as reached, not its symlink-resolved path.
        if let Some(cwd) = &self.cwd {
            ctx.platform.insert(&mut env, "PWD".into(), path_string(cwd));
        }
        LaunchSpec { argv, cwd: self.cwd, env, initial_input: self.initial_input, wait_after_command: true }
    }
}

/// A fresh OSC 7577 token: 24 random bytes as 32 URL-safe base64 characters (the protocol
/// allows `[A-Za-z0-9_-]{22,64}`). `None` when the OS has no randomness to give: the pane then
/// has no token and its terminal ignores resume reports.
fn osc7577_token() -> Option<String> {
    use base64::Engine as _;
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).ok()?;
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes))
}

/// Soprano's CLI folder for PATH: the packaged `bin/` holding `soprano`, else (a build run
/// from its target folder) the folder of the `soprano` executable itself.
fn cli_dir(ctx: &LaunchContext) -> Option<String> {
    if let Some(dir) = ctx.resources.cli_dir() {
        return Some(path_string(&dir));
    }
    let bin = std::path::Path::new(&ctx.soprano_bin);
    let stem = bin.file_stem()?.to_string_lossy();
    (stem == "soprano").then(|| bin.parent().map(path_string)).flatten().filter(|d| !d.is_empty())
}

/// The interactive login shell a plain pane runs.
pub fn login_shell_argv(shell: &str) -> Vec<String> {
    match ShellFlavor::of(shell) {
        ShellFlavor::PowerShell => vec![shell.into(), "-NoLogo".into()],
        // elvish has no login mode.
        ShellFlavor::Posix if soprano_platform::shell::shell_name(shell) == "elvish" => vec![shell.into()],
        ShellFlavor::Posix => vec![shell.into(), "-l".into()],
    }
}

/// Captures the user's POSIX login-shell environment once via `<shell> -lic "printf '\036'; env -0"`,
/// ignoring any startup chatter before the `\x1e` sentinel. Returns `None` on PowerShell, failure,
/// or when no `PATH` was reported.
pub fn capture_login_shell_env(login_shell: &str) -> Option<BTreeMap<String, String>> {
    if !matches!(ShellFlavor::of(login_shell), ShellFlavor::Posix) {
        return None;
    }
    let output = std::process::Command::new(login_shell)
        .args(["-lic", "printf '\\036'; env -0"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_login_shell_env(&output.stdout)
}

fn parse_login_shell_env(stdout: &[u8]) -> Option<BTreeMap<String, String>> {
    let sentinel = stdout.iter().rposition(|&b| b == 0x1e)?;
    let tail = &stdout[sentinel + 1..];
    let mut env = BTreeMap::new();
    for entry in tail.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let Some(eq) = entry.iter().position(|&b| b == b'=') else {
            continue;
        };
        if eq == 0 {
            continue;
        }
        let key = String::from_utf8_lossy(&entry[..eq]).into_owned();
        if key.starts_with("SOPRANO_") || matches!(key.as_str(), "PWD" | "OLDPWD" | "SHLVL" | "_") {
            continue;
        }
        let value = String::from_utf8_lossy(&entry[eq + 1..]).into_owned();
        env.insert(key, value);
    }
    env.get("PATH").filter(|p| !p.is_empty())?;
    Some(env)
}

#[cfg(test)]
mod env_capture_tests {
    use super::*;

    #[test]
    fn login_shell_env_parser_ignores_rc_chatter_and_soprano_vars() {
        let payload = b"Welcome to zsh!\n\x1ePATH=/opt/homebrew/bin:/usr/bin\0HOME=/Users/me\0SOPRANO_PANE_ID=p1\0PWD=/old\0SHLVL=2\0MULTI=line1\nline2\0";
        let env = parse_login_shell_env(payload).expect("parsed env");
        assert_eq!(env.get("PATH").map(String::as_str), Some("/opt/homebrew/bin:/usr/bin"));
        assert_eq!(env.get("HOME").map(String::as_str), Some("/Users/me"));
        assert_eq!(env.get("MULTI").map(String::as_str), Some("line1\nline2"));
        assert!(!env.contains_key("SOPRANO_PANE_ID"));
        assert!(!env.contains_key("PWD"));
        assert!(!env.contains_key("SHLVL"));
    }

    #[test]
    fn login_shell_env_parser_rejects_missing_sentinel_or_path() {
        assert!(parse_login_shell_env(b"PATH=/usr/bin\0").is_none());
        assert!(parse_login_shell_env(b"\x1eHOME=/Users/me\0").is_none());
    }
}
