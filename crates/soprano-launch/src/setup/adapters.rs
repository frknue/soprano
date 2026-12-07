use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{AgentSetup, put, put_json, servers};

pub const PROFILES: [&str; 6] = ["claude-code", "codex", "agy", "omp", "opencode", "hermes"];

/// Extra options are inserted before any prompt, and after the chat server subcommand.
#[derive(Debug, Default)]
pub struct SetupLaunch {
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
}

pub struct NativeLaunch<'a> {
    pub profile: &'a str,
    pub chat: bool,
    pub cwd: &'a Path,
    pub binary: &'a Path,
    pub home: &'a Path,
    pub environment: &'a BTreeMap<String, String>,
    pub opencode_v2: bool,
}

impl AgentSetup {
    /// Called by the child process, after the login shell and the selected account's environment.
    pub fn run(&self, profile: &str, chat: bool, command: &[OsString]) -> Result<i32> {
        let (program, original) = command.split_first().context("Missing agent executable")?;
        let (executable, process) = self.installed_program(program)?;
        self.run_native(profile, chat, &executable, original, process)
    }

    pub(super) fn run_native(
        &self,
        profile: &str,
        chat: bool,
        program: &Path,
        original: &[OsString],
        mut process: Command,
    ) -> Result<i32> {
        ensure!(PROFILES.contains(&profile), "Unknown agent profile {profile}");
        let env: BTreeMap<_, _> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
            .collect();
        let cwd = std::env::current_dir()?;
        let binary = std::env::current_exe()?;
        let home = soprano_platform::paths::home_dir();
        let mut version = Command::new(program);
        if let Some((_, Some(path))) = process.get_envs().find(|(k, _)| *k == OsStr::new("PATH")) {
            version.env("PATH", path);
        }
        let v2 = profile == "opencode"
            && version.arg("--version").output().is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split_whitespace()
                    .any(|s| s.trim_start_matches('v').starts_with("2."))
            });
        let launch = NativeLaunch {
            profile,
            chat,
            cwd: &cwd,
            binary: &binary,
            home: &home,
            environment: &env,
            opencode_v2: v2,
        };
        let mut overlay = prepare(self, &launch)?;
        if profile == "opencode"
            && original.iter().any(|a| {
                a == "--standalone" || a == "--server" || a.to_string_lossy().starts_with("--server=")
            })
        {
            overlay.arguments.retain(|a| a != "--standalone");
        }
        // ACP options belong to the subcommand. Hermes puts its options before 'acp'.
        let subcommand = usize::from(chat && matches!(profile, "omp" | "agy" | "codex" | "opencode"));
        ensure!(original.len() >= subcommand, "Missing chat server subcommand");
        process.args(&original[..subcommand]).args(&overlay.arguments).args(&original[subcommand..]);
        process.envs(overlay.environment);
        execute(process, profile)
    }
}

pub(super) fn execute(mut process: Command, profile: &str) -> Result<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(process.exec()).with_context(|| format!("Starting {profile}"))
    }
    #[cfg(not(unix))]
    Ok(process.status().with_context(|| format!("Starting {profile}"))?.code().unwrap_or(1))
}

pub fn prepare(library: &AgentSetup, launch: &NativeLaunch<'_>) -> Result<SetupLaunch> {
    let root = library.root.canonicalize().with_context(|| format!("Opening {}", library.root.display()))?;
    let servers = servers::read(&library.tools())?;
    let instructions = fs::read_to_string(library.instructions())?;
    let mut revision = Sha256::new();
    for path in [&root, launch.cwd, launch.binary] {
        revision.update(path.as_os_str().as_encoded_bytes());
        revision.update([0]);
    }
    let id = format!("{:x}", revision.finalize());
    let runtime = root.join(".runtime").join(&id[..24]).join(launch.profile);
    let native: BTreeMap<_, _> = servers
        .iter()
        .filter(|(_, s)| s.enabled != Some(false))
        .map(|(name, s)| (name.clone(), s.native(name, &root, launch.binary, launch.cwd)))
        .collect();
    let mcp = json!({"mcpServers":native});
    let mut overlay = SetupLaunch::default();
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let mut shared = instructions.trim_end().to_owned();
    shared.push_str("\n\nFollow repository instructions in the directories they cover.");
    let repo = launch.cwd.ancestors().find(|dir| dir.join(".git").exists()).unwrap_or(launch.cwd);
    let mut directories = launch.cwd.ancestors().take_while(|dir| dir.starts_with(repo)).collect::<Vec<_>>();
    directories.reverse();
    for dir in directories {
        let file = dir.join("AGENTS.md");
        if file.is_file() {
            shared.push_str(&format!("\nRead {} for work in {}.", file.display(), dir.display()));
        }
    }
    shared.push('\n');
    let instructions_path = runtime.join("AGENTS.md");
    put(&instructions_path, shared.as_bytes())?;
    match launch.profile {
        "claude-code" | "omp" => {
            directory_link(&root.join("skills"), &runtime.join("skills"))?;
            put_json(
                &runtime.join(".claude-plugin/plugin.json"),
                &json!({"name":"soprano","description":"Soprano shared skills"}),
            )?;
            overlay.arguments.extend(["--plugin-dir".into(), path(&runtime)]);
            if launch.profile == "claude-code" {
                let tools = runtime.join("tools.json");
                put_json(&tools, &mcp)?;
                overlay.arguments.extend([
                    "--mcp-config".into(),
                    path(&tools),
                    "--append-system-prompt-file".into(),
                    path(&instructions_path),
                ]);
            } else {
                // omp discovers MCP alongside the skills in the local plugin.
                put_json(&runtime.join(".mcp.json"), &mcp)?;
                overlay.arguments.extend(["--append-system-prompt".into(), path(&instructions_path)]);
            }
        }
        "codex" => super::codex::configure(
            launch,
            &root,
            &id[..24],
            (!instructions.trim().is_empty()).then_some(instructions_path.as_path()),
            &native,
            &mut overlay,
        )?,
        "agy" => {
            let extra = runtime.join(if launch.chat { "acp-workspace" } else { "workspace" });
            put(&extra.join("AGENTS.md"), shared.as_bytes())?;
            directory_link(&root.join("skills"), &extra.join(".agents/skills"))?;
            let mut agy = Map::new();
            for (name, mut server) in native {
                let fields = server.as_object_mut().expect("native server is an object");
                let transport = fields.remove("type");
                if transport == Some(json!("http"))
                    && let Some(url) = fields.remove("url")
                {
                    fields.insert("serverUrl".into(), url);
                }
                agy.insert(name, server);
            }
            if launch.chat {
                overlay.arguments.push("--process-per-session".into());
            } else {
                put_json(&extra.join(".agents/mcp_config.json"), &json!({"mcpServers":agy}))?;
            }
            overlay.arguments.extend(["--add-dir".into(), path(&extra)]);
        }
        "opencode" => {
            let mut config: Value =
                match launch.environment.get("OPENCODE_CONFIG_CONTENT").filter(|s| !s.is_empty()) {
                    Some(raw) => serde_json::from_str(&crate::integrations::strict_json(raw))
                        .context("Invalid OPENCODE_CONFIG_CONTENT")?,
                    None => json!({}),
                };
            let mut servers = Map::new();
            for (name, server) in native {
                let entry = if let Some(command) = server["command"].as_str() {
                    let mut argv = vec![json!(command)];
                    argv.extend(server["args"].as_array().into_iter().flatten().cloned());
                    let mut entry = json!({"type":"local","command":argv});
                    if !server["env"].is_null() {
                        entry["environment"] = server["env"].clone();
                    }
                    entry
                } else {
                    json!({"type":"remote","url":server["url"],"headers":server["headers"]})
                };
                servers.insert(name, entry);
            }
            ensure!(config.is_object(), "OpenCode configuration must be an object");
            append_path(&mut config["instructions"], &instructions_path)?;
            let target = if launch.opencode_v2 {
                append_path(&mut config["skills"], &library.skills())?;
                if !launch.chat {
                    overlay.arguments.push("--standalone".into());
                }
                ensure!(
                    config["mcp"].is_null() || config["mcp"].is_object(),
                    "OpenCode mcp must be an object"
                );
                &mut config["mcp"]["servers"]
            } else {
                ensure!(
                    config["skills"].is_null() || config["skills"].is_object(),
                    "OpenCode skills must be an object"
                );
                append_path(&mut config["skills"]["paths"], &library.skills())?;
                &mut config["mcp"]
            };
            if target.is_null() {
                *target = json!({});
            }
            target.as_object_mut().context("OpenCode's MCP configuration must be an object")?.extend(servers);
            overlay.environment.insert("OPENCODE_CONFIG_CONTENT".into(), config.to_string());
        }
        "hermes" => {
            // A Soprano overlay is a local profile default. An existing fleet policy always wins.
            if launch.environment.get("HERMES_MANAGED_DIR").is_some_and(|s| !s.is_empty())
                || Path::new("/etc/hermes").is_dir()
                || launch.environment.get("HERMES_CONFIG_BACKEND").is_some_and(|s| s == "remote")
            {
                eprintln!("Soprano: Hermes uses its existing managed configuration.");
                return Ok(overlay);
            }
            let directory = runtime.join("hermes");
            let mut entries = Map::new();
            for (name, mut server) in native {
                let fields = server.as_object_mut().expect("native server is an object");
                fields.remove("type");
                entries.insert(name, server);
            }
            let mut config = json!({"skills":{"external_dirs":[library.skills()]},"mcp_servers":entries});
            let mut prompt =
                launch.environment.get("HERMES_EPHEMERAL_SYSTEM_PROMPT").cloned().unwrap_or_default();
            if !prompt.is_empty() {
                prompt.push_str("\n\n");
            }
            prompt.push_str(&shared);
            // Some Hermes versions read external skill paths only from their user config.
            // Provide file references as well, so these versions can load skills on demand.
            for skill in super::entries(&library.skills())? {
                let document = skill.join("SKILL.md");
                if document.is_file() {
                    prompt.push_str(&format!("\nShared skill: {}", document.display()));
                }
            }
            config["agent"]["system_prompt"] = json!(prompt);
            overlay.environment.insert("HERMES_EPHEMERAL_SYSTEM_PROMPT".into(), prompt);
            // JSON is a YAML document. Hermes merges these keys on top of the selected profile.
            put_json(&directory.join("config.yaml"), &config)?;
            overlay.environment.insert("HERMES_MANAGED_DIR".into(), path(&directory));
        }
        other => bail!("Unknown agent profile {other}"),
    }
    Ok(overlay)
}

fn append_path(list: &mut Value, path: &Path) -> Result<()> {
    if list.is_null() {
        *list = json!([]);
    }
    let items = list.as_array_mut().context("OpenCode's instructions and skills must be lists")?;
    let value = json!(path);
    if !items.contains(&value) {
        items.push(value);
    }
    Ok(())
}

pub(super) fn directory_link(source: &Path, link: &Path) -> Result<()> {
    let source = source.canonicalize()?;
    let source = source.as_path();
    fs::create_dir_all(link.parent().context("Missing plugin directory")?)?;
    if fs::canonicalize(link).ok().as_deref() == Some(source) {
        return Ok(());
    }
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(source, link);
    #[cfg(windows)]
    let result = junction::create(source, link);
    if let Err(error) = result
        && fs::canonicalize(link).ok().as_deref() != Some(source)
    {
        return Err(error).with_context(|| format!("Linking the shared skills at {}", link.display()));
    }
    Ok(())
}
