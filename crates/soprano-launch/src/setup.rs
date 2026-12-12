//! The editable agent library beside settings.json. Native configuration is derived at launch.
mod adapters;
mod codex;
mod import;
#[cfg(unix)]
mod npx;
mod servers;
mod shell;

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use tempfile::NamedTempFile;

pub use adapters::{NativeLaunch, PROFILES, SetupLaunch, prepare};
pub use import::ImportReport;
pub use servers::run_stdio;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSetup {
    pub root: PathBuf,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inventory {
    pub skills: Vec<String>,
    pub servers: BTreeMap<String, bool>,
}

impl AgentSetup {
    pub fn beside(settings: &Path) -> Self {
        Self { root: settings.with_file_name("agent-setup") }
    }

    pub fn instructions(&self) -> PathBuf {
        self.root.join("AGENTS.md")
    }

    pub fn tools(&self) -> PathBuf {
        self.root.join("mcp.json")
    }

    pub fn skills(&self) -> PathBuf {
        self.root.join("skills")
    }

    pub fn inventory(&self) -> Result<Inventory> {
        let skills = entries(&self.skills())?
            .into_iter()
            .filter(|p| p.join("SKILL.md").is_file())
            .filter_map(|p| p.file_name()?.to_str().map(str::to_owned))
            .collect();
        Ok(Inventory {
            skills,
            servers: servers::read(&self.tools())?
                .into_iter()
                .map(|(k, s)| (k, s.enabled != Some(false)))
                .collect(),
        })
    }

    pub fn set_server_enabled(&self, name: &str, enabled: bool) -> Result<()> {
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(".mcp.lock"))?;
        lock.lock().context("Locking the shared MCP configuration")?;
        let mut servers = servers::read(&self.tools())?;
        servers.get_mut(name).context("The server no longer exists")?.enabled = Some(enabled);
        put_json(&self.tools(), &serde_json::json!({"mcpServers": servers}))
    }

    /// Build in a sibling directory so a failed import never publishes half a skill or tool list.
    pub fn create(&self, import_from: Option<&Path>) -> Result<ImportReport> {
        self.create_with_exclusions(import_from, &[])
    }

    pub fn create_with_exclusions(
        &self,
        import_from: Option<&Path>,
        excluded_skills: &[String],
    ) -> Result<ImportReport> {
        if self.root.exists() {
            bail!("A library already exists at {}", self.root.display());
        }
        let parent = self.root.parent().context("The library needs a parent directory")?;
        fs::create_dir_all(parent)?;
        let stage = tempfile::Builder::new().prefix(".agent-setup-").tempdir_in(parent)?;
        let staged = Self { root: stage.path().to_owned() };
        fs::create_dir(staged.skills())?;
        let report = import::populate(&staged, import_from, excluded_skills)?;
        if !report.notes.is_empty() {
            put(&staged.root.join("import-notes.txt"), report.notes.join("\n").as_bytes())?;
        }
        staged.inventory()?;
        fs::rename(stage.path(), &self.root).with_context(|| format!("Creating {}", self.root.display()))?;
        Ok(report)
    }

    pub fn new_skill(&self, name: &str) -> Result<PathBuf> {
        if name.is_empty()
            || name.len() > 64
            || name.starts_with('-')
            || name.ends_with('-')
            || name.contains("--")
            || !name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        {
            bail!("Use a skill name of 1–64 lowercase letters, digits and single hyphens.");
        }
        let directory = self.skills().join(name);
        if directory.exists() {
            bail!("A skill named {name} already exists.");
        }
        let stage = tempfile::Builder::new().prefix(".new-skill-").tempdir_in(&self.root)?;
        let template = format!("---\nname: {name}\ndescription: Describe when to use this skill.\n---\n\n");
        fs::write(stage.path().join("SKILL.md"), template)?;
        fs::rename(stage.path(), &directory)?;
        Ok(directory.join("SKILL.md"))
    }
}

fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    let dir = match fs::read_dir(path) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("Reading {}", path.display())),
    };
    let mut paths = dir.map(|item| item.map(|e| e.path())).collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}

/// New files are private and a reader always sees one complete revision.
fn put(path: &Path, contents: &[u8]) -> Result<()> {
    if fs::read(path).is_ok_and(|bytes| bytes == contents) {
        return Ok(());
    }
    let parent = path.parent().context("Missing parent directory")?;
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(contents)?;
    tmp.persist(path).with_context(|| format!("Writing {}", path.display()))?;
    Ok(())
}

fn put_json(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    put(path, &bytes)
}
