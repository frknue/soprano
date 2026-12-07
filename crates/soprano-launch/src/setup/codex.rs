use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::adapters::{NativeLaunch, SetupLaunch, directory_link};
use super::put_json;

pub(super) fn configure(
    launch: &NativeLaunch<'_>,
    root: &Path,
    id: &str,
    instructions: Option<&Path>,
    servers: &BTreeMap<String, Value>,
    overlay: &mut SetupLaunch,
) -> Result<()> {
    let home = launch
        .environment
        .get("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| launch.home.join(".codex"));
    let marketplace = format!("soprano-local-{id}");
    let plugin = home.join("plugins/cache").join(&marketplace).join("shared/1.0.0");
    directory_link(&root.join("skills"), &plugin.join("skills"))?;
    put_json(
        &plugin.join(".codex-plugin/plugin.json"),
        &json!({
            "name":"shared","version":"1.0.0","description":"Soprano shared agent setup",
            "skills":"./skills/","mcpServers":"./.mcp.json"
        }),
    )?;
    put_json(&plugin.join(".mcp.json"), &json!({"mcpServers":servers}))?;
    overlay.arguments.extend(["-c".into(), format!("plugins.shared@{marketplace}.enabled=true")]);

    let path = home.join("config.toml");
    let config: toml::Table = if path.is_file() {
        toml::from_str(&fs::read_to_string(&path)?)
            .map_err(|_| anyhow::anyhow!("Invalid {}", path.display()))?
    } else {
        toml::Table::new()
    };
    if let Some(instructions) = instructions {
        let profile = config
            .get("profile")
            .and_then(toml::Value::as_str)
            .and_then(|name| config.get("profiles")?.get(name));
        let current = profile
            .and_then(|p| p.get("developer_instructions"))
            .or_else(|| config.get("developer_instructions"))
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let message = format!(
            "{current}\nRead {} for current shared user instructions. Follow repository AGENTS.md instructions in their scope.",
            instructions.display()
        );
        overlay
            .arguments
            .extend(["-c".into(), format!("developer_instructions={}", serde_json::to_string(&message)?)]);
    }

    // Codex gives a named user MCP entry precedence over a plugin entry. Replace its transport
    // for this launch and carry forward per-tool policy, timeouts and environment forwarding.
    if let Some(existing) = config.get("mcp_servers").and_then(toml::Value::as_table) {
        for (index, (name, server)) in servers.iter().enumerate() {
            let Some(previous) = existing.get(name).and_then(toml::Value::as_table) else { continue };
            let mut connection = toml::Table::new();
            for key in [
                "enabled_tools",
                "disabled_tools",
                "required",
                "startup_timeout_sec",
                "startup_timeout_ms",
                "tool_timeout_sec",
                "default_tools_approval_mode",
                "tools",
            ] {
                if let Some(value) = previous.get(key) {
                    connection.insert(key.into(), value.clone());
                }
            }
            if server["command"].is_string() {
                for key in ["command", "args"] {
                    connection.insert(key.into(), toml::Value::try_from(&server[key])?);
                }
                if let Some(names) = previous.get("env_vars") {
                    connection.insert("env_vars".into(), names.clone());
                }
            } else {
                connection.insert("url".into(), toml::Value::try_from(&server["url"])?);
                if let Some(token) = previous.get("bearer_token_env_var") {
                    connection.insert("bearer_token_env_var".into(), token.clone());
                }
                let mut fields = toml::Table::new();
                for (i, (key, value)) in server["headers"].as_object().into_iter().flatten().enumerate() {
                    let var = format!("SOPRANO_MCP_HEADER_{index}_{i}");
                    overlay
                        .environment
                        .insert(var.clone(), value.as_str().context("Expected an MCP header string")?.into());
                    fields.insert(key.clone(), toml::Value::String(var));
                }
                connection.insert("env_http_headers".into(), toml::Value::Table(fields));
            }
            overlay
                .arguments
                .extend(["-c".into(), format!("mcp_servers.{name}={}", toml::Value::Table(connection))]);
        }
    }
    Ok(())
}
