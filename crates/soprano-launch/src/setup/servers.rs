use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AgentSetup;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Server {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default, alias = "serverUrl", skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

#[derive(Deserialize)]
struct Catalog {
    #[serde(rename = "mcpServers")]
    servers: BTreeMap<String, Server>,
}

pub(super) fn read(path: &Path) -> Result<BTreeMap<String, Server>> {
    let catalog: Catalog =
        serde_json::from_slice(&fs::read(path).with_context(|| format!("Reading {}", path.display()))?)
            .with_context(|| format!("Invalid {}", path.display()))?;
    for (name, server) in &catalog.servers {
        server.validate(name)?;
    }
    Ok(catalog.servers)
}

impl Server {
    pub fn validate(&self, name: &str) -> Result<()> {
        ensure!(
            !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
            "Invalid MCP server name {name:?}"
        );
        match (self.command.as_deref(), self.url.as_deref()) {
            (Some(command), None)
                if !command.trim().is_empty()
                    && matches!(self.transport.as_deref(), None | Some("stdio"))
                    && self.headers.is_empty() =>
            {
                Ok(())
            }
            (None, Some(url))
                if (url.starts_with("https://") || url.starts_with("http://"))
                    && matches!(
                        self.transport.as_deref(),
                        None | Some("streamable-http" | "http" | "sse")
                    )
                    && self.cwd.is_none()
                    && self.args.is_empty()
                    && self.env.is_empty() =>
            {
                Ok(())
            }
            _ => bail!("MCP server {name} needs a stdio command or an HTTP URL with matching options"),
        }
    }

    /// The helper starts in the session's project even if the host launched its MCP child from
    /// a plugin or background service directory. Arguments, environment and credentials are
    /// looked up when the child starts, rather than distributed in generated command lines.
    pub fn native(&self, name: &str, library: &Path, binary: &Path, cwd: &Path) -> Value {
        if let Some(url) = &self.url {
            let transport = if self.transport.as_deref() == Some("sse") { "sse" } else { "http" };
            return json!({"type":transport, "url":url, "headers":self.headers});
        }
        json!({"type":"stdio", "command":binary, "args":["agent-setup", "stdio", library, cwd, name]})
    }
}

fn expand_env(input: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String> {
    let mut output = String::new();
    let mut rest = input;
    while let Some((before, after)) = rest.split_once("${") {
        output.push_str(before);
        let Some((name, tail)) = after.split_once('}') else {
            output.push_str("${");
            rest = after;
            break;
        };
        if !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            output.push_str(&lookup(name).with_context(|| format!("Missing environment variable {name}"))?);
        } else {
            output.push_str("${");
            output.push_str(name);
            output.push('}');
        }
        rest = tail;
    }
    output.push_str(rest);
    Ok(output)
}

impl AgentSetup {
    /// Editor-provided servers for Antigravity's ACP session/new and session/load.
    pub fn acp_servers(&self, binary: &Path, cwd: &Path) -> Result<Vec<Value>> {
        let root = self.root.canonicalize()?;
        let mut entries = Vec::new();
        for (name, server) in read(&self.tools())? {
            if server.enabled == Some(false) {
                continue;
            }
            let native = server.native(&name, &root, binary, cwd);
            if server.command.is_some() {
                entries.push(json!({"name":name,"command":native["command"],"args":native["args"],"env":[]}));
            } else {
                let headers: Vec<_> =
                    server.headers.iter().map(|(key, value)| json!({"name":key,"value":value})).collect();
                entries
                    .push(json!({"name":name,"type":native["type"],"url":native["url"],"headers":headers}));
            }
        }
        Ok(entries)
    }
}

/// Internal stdio transport for launch adapters. The MCP stream is inherited unmodified.
pub fn run_stdio(root: &Path, cwd: &Path, name: &str) -> Result<i32> {
    ensure!(root.is_absolute() && cwd.is_absolute(), "The library and project paths must be absolute");
    let server = read(&AgentSetup { root: root.into() }.tools())?
        .remove(name)
        .with_context(|| format!("Unknown shared MCP server {name}"))?;
    ensure!(server.enabled != Some(false), "Shared MCP server {name} is disabled");
    let executable = server.command.context("Expected a stdio MCP server")?;
    let directory =
        server.cwd.as_ref().map(|directory| cwd.join(directory)).unwrap_or_else(|| cwd.to_owned());
    let mut command = Command::new(executable);
    command.args(server.args).current_dir(directory);
    for (key, value) in server.env {
        let value = expand_env(&value, |variable| std::env::var(variable).ok())
            .with_context(|| format!("Resolving environment for shared MCP server {name}"))?;
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let cache_dir = root.join(".runtime").join("npx-cache");
        if let Some(mut direct) = super::npx::direct(&command, Some(&cache_dir)) {
            // Fall back to the configured npx invocation if exec itself fails.
            let _ = direct.exec();
        }
        Err(command.exec()).with_context(|| format!("Starting shared MCP server {name}"))
    }
    #[cfg(not(unix))]
    Ok(command.status().with_context(|| format!("Starting shared MCP server {name}"))?.code().unwrap_or(1))
}
