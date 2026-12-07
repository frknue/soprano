use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::servers::Server;
use super::{AgentSetup, entries, put, put_json};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub skills: usize,
    pub servers: usize,
    pub notes: Vec<String>,
}

pub(super) fn populate(
    library: &AgentSetup,
    home: Option<&Path>,
    excluded: &[String],
) -> Result<ImportReport> {
    let mut report = ImportReport::default();
    let mut guidance = String::new();
    let mut servers = BTreeMap::new();
    if let Some(home) = home {
        let omp = home.join(".omp/agent");
        for file in
            [omp.join("AGENTS.md"), omp.join("RULES.md")].into_iter().chain(entries(&omp.join("rules"))?)
        {
            if file.is_file() && file.extension().is_some_and(|s| s == "md") {
                let contents = fs::read_to_string(&file).with_context(|| file.display().to_string())?;
                let body = markdown_body(&contents);
                let front = &contents[..contents.len() - body.len()];
                if front.lines().any(|line| line.starts_with("condition:") || line.starts_with("scope:")) {
                    report.notes.push(format!(
                        "{} uses native hook conditions and stays in its agent configuration.",
                        file.display()
                    ));
                    continue;
                }
                guidance.push_str(body);
                guidance.push_str("\n\n");
            }
        }
        let has_omp = !guidance.trim().is_empty();
        for path in [".codex/AGENTS.md", ".claude/CLAUDE.md", ".gemini/config/AGENTS.md", ".gemini/GEMINI.md"]
        {
            let path = home.join(path);
            if !path.is_file() {
                continue;
            }
            let mut contents = fs::read_to_string(path)?;
            if has_omp {
                while let Some(start) = contents.find("<!-- BEGIN OMP SYNC -->") {
                    let Some(end) = contents[start..].find("<!-- END OMP SYNC -->") else {
                        break;
                    };
                    contents.replace_range(start..start + end + "<!-- END OMP SYNC -->".len(), "");
                }
            }
            let text = contents.trim();
            if !text.is_empty() && !guidance.contains(text) {
                guidance.push_str(text);
                guidance.push_str("\n\n");
            }
        }
        import_skills(library, home, excluded, &mut report)?;
        servers = import_servers(home, &mut report)?;
        for name in excluded {
            report.notes.push(format!("Skill {name} was excluded from the import."));
        }
    }
    put(&library.instructions(), guidance.trim_end().as_bytes())?;
    put_json(&library.tools(), &json!({"mcpServers": servers}))?;
    report.servers = servers.len();
    Ok(report)
}

fn markdown_body(text: &str) -> &str {
    for marker in ["---\n", "---\r\n"] {
        if let Some(front) = text.strip_prefix(marker)
            && let Some((_, body)) = front.split_once(&format!("\n{marker}"))
        {
            return body.trim_start();
        }
    }
    text
}

fn import_skills(
    library: &AgentSetup,
    home: &Path,
    excluded: &[String],
    report: &mut ImportReport,
) -> Result<()> {
    let mut imported: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in [
        ".omp/agent/skills",
        ".agents/skills",
        ".codex/skills",
        ".claude/skills",
        ".gemini/config/skills",
        ".gemini/antigravity-cli/skills",
        ".gemini/skills",
        ".config/opencode/skills",
        ".hermes/skills",
    ] {
        for path in entries(&home.join(root))? {
            let Some(name) = path.file_name().and_then(|s| s.to_str()).filter(|s| !s.starts_with('.')) else {
                continue;
            };
            if excluded.iter().any(|e| e == name) || !path.join("SKILL.md").is_file() {
                continue;
            }
            let source = fs::canonicalize(&path)?;
            if let Some(first) = imported.get(name) {
                if first != &source && fs::read(source.join("SKILL.md"))? != fs::read(first.join("SKILL.md"))?
                {
                    report.notes.push(format!(
                        "Skill {name} has another version at {}. Used {}.",
                        path.display(),
                        first.display()
                    ));
                }
                continue;
            }
            // Stage individual directories too: a broken reference can be reported without
            // leaving an incomplete skill or preventing the rest of the library from importing.
            let stage = tempfile::tempdir_in(&library.root)?;
            if let Err(error) =
                copy_skill(&source, &source, stage.path(), &mut BTreeSet::new(), &mut report.notes)
            {
                report.notes.push(format!("Skipped skill {name}: {error:#}"));
                continue;
            }
            fs::rename(stage.path(), library.skills().join(name))?;
            imported.insert(name.to_owned(), source);
            report.skills += 1;
        }
    }

    // Existing syncs already supply portable versions of many OMP commands. Only convert
    // commands without a matching skill, retaining their original instruction text.
    for path in entries(&home.join(".omp/agent/commands"))? {
        let Some(name) = path.file_stem().and_then(|n| n.to_str()) else { continue };
        if excluded.iter().any(|e| e == name)
            || path.extension().is_none_or(|e| e != "md")
            || library.skills().join(name).exists()
        {
            continue;
        }
        let source = fs::read_to_string(&path)?;
        let dest = match library.new_skill(name) {
            Ok(path) => path,
            Err(error) => {
                report.notes.push(format!("Skipped command {name}: {error}"));
                continue;
            }
        };
        let description = source
            .lines()
            .find_map(|s| s.strip_prefix("description:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        let document =
            format!("---\nname: {name}\ndescription: {description}\n---\n\n{}", markdown_body(&source));
        put(&dest, document.as_bytes())?;
        report.skills += 1;
    }
    Ok(())
}

fn copy_skill(
    root: &Path,
    source: &Path,
    dest: &Path,
    visiting: &mut BTreeSet<PathBuf>,
    notes: &mut Vec<String>,
) -> Result<()> {
    let here = match source.canonicalize() {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && source.is_symlink() => {
            notes.push(format!("Skipped missing skill resource at {}.", source.display()));
            return Ok(());
        }
        Err(error) => return Err(error).with_context(|| format!("Reading {}", source.display())),
    };
    // Dotfile managers commonly link only the entry document. Import that named file
    // without walking the external directory it lives in.
    let entry = source == root.join("SKILL.md") && here.is_file();
    ensure!(
        entry || here.starts_with(root),
        "link points outside the skill directory at {}",
        source.display()
    );
    if here.is_file() {
        fs::copy(here, dest)?;
        return Ok(());
    }
    ensure!(here.is_dir() && visiting.insert(here.clone()), "unusable directory at {}", source.display());
    fs::create_dir_all(dest)?;
    for item in entries(&here)? {
        let name = item.file_name().context("Skill file has no name")?;
        if name != ".git" {
            copy_skill(root, &item, &dest.join(name), visiting, notes)?;
        }
    }
    visiting.remove(&here);
    Ok(())
}

fn named_servers(path: &Path, keys: &[&str]) -> Result<BTreeMap<String, Value>> {
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let contents = fs::read_to_string(path)?;
    let document: Value = if path.extension().is_some_and(|e| e == "toml") {
        let parsed: toml::Value =
            toml::from_str(&contents).with_context(|| format!("Reading {}", path.display()))?;
        serde_json::to_value(parsed)?
    } else if path.extension().is_some_and(|e| e == "yaml") {
        serde_yaml_ng::from_str(&contents)?
    } else {
        serde_json::from_str(&crate::integrations::strict_json(&contents))
            .with_context(|| format!("Reading {}", path.display()))?
    };
    let section = keys.iter().try_fold(&document, |value, key| value.get(key));
    match section {
        None => Ok(BTreeMap::new()),
        Some(value) => serde_json::from_value(value.clone())
            .with_context(|| format!("Reading servers in {}", path.display())),
    }
}

fn import_servers(home: &Path, report: &mut ImportReport) -> Result<BTreeMap<String, Server>> {
    let mut load = |file: &str, keys: &[&str]| {
        named_servers(&home.join(file), keys).unwrap_or_else(|_| {
            report
                .notes
                .push(format!("Could not read MCP definitions in {file}. Other sources were imported."));
            BTreeMap::new()
        })
    };
    let claude = load(".claude.json", &["mcpServers"]);
    let mut opencode = load(".config/opencode/opencode.json", &["mcp"]);
    opencode.extend(load(".config/opencode/opencode.jsonc", &["mcp"]));
    if let Some(servers) = opencode.remove("servers") {
        opencode = serde_json::from_value(servers).unwrap_or_default();
    }
    let sources = [
        ("OMP", load(".omp/agent/mcp.json", &["mcpServers"])),
        ("Claude Code", claude.clone()),
        ("Codex", load(".codex/config.toml", &["mcp_servers"])),
        ("Antigravity", load(".gemini/config/mcp_config.json", &["mcpServers"])),
        ("OpenCode", opencode),
        ("Hermes", load(".hermes/config.yaml", &["mcp_servers"])),
    ];
    let mut merged = BTreeMap::new();
    for (source, entries) in sources {
        for (name, mut value) in entries {
            if merged.contains_key(&name) {
                continue;
            }
            if source == "OMP" && value.get("oauth").is_some() {
                // The existing sync exposes OMP OAuth through a stdio proxy.
                // Keep using it without reading or duplicating the account's credentials.
                if let Some(proxy) = claude.get(&name).filter(|v| {
                    v["args"].as_array().is_some_and(|args| {
                        args.iter().any(|arg| arg.as_str().is_some_and(|s| s.ends_with("/mcp-proxy.ts")))
                    })
                }) {
                    value = proxy.clone();
                }
            }
            let Some(object) = value.as_object_mut() else {
                report.notes.push(format!("Skipped {source} tool {name}: expected an MCP server object."));
                continue;
            };
            if let Some(disabled) = object.remove("disabled").and_then(|v| v.as_bool()) {
                object.insert("enabled".into(), json!(!disabled));
            }
            if source == "Codex"
                && let Some(headers) = object.remove("http_headers")
            {
                object.insert("headers".into(), headers);
            }
            if source == "OpenCode" {
                if let Some(Value::Array(command)) = object.remove("command")
                    && let Some((command, args)) = command.split_first()
                {
                    object.insert("command".into(), command.clone());
                    object.insert("args".into(), json!(args));
                }
                if let Some(env) = object.remove("environment") {
                    object.insert("env".into(), env);
                }
                match object.get("type").and_then(Value::as_str) {
                    Some("local") => {
                        object.insert("type".into(), json!("stdio"));
                    }
                    Some("remote") => {
                        object.insert("type".into(), json!("http"));
                    }
                    _ => {}
                }
            }
            match serde_json::from_value::<Server>(value).ok().filter(|s| s.validate(&name).is_ok()) {
                Some(server) => {
                    merged.insert(name, server);
                }
                None => report
                    .notes
                    .push(format!("Skipped {source} tool {name}: provider-specific configuration.")),
            }
        }
    }
    Ok(merged)
}
