//! Commands typed in a Soprano shell share its library. The wrappers exist only on that pane's PATH.
use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{LazyLock, Mutex};

use super::{AgentSetup, put};
use anyhow::{Context, Result, ensure};

/// Roots whose `.runtime/bin` wrapper scripts have already been materialized in this process.
static MATERIALIZED_SHELL_BINS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

const PROGRAMS: [(&str, &str); 6] = [
    ("claude", "claude-code"),
    ("codex", "codex"),
    ("agy", "agy"),
    ("omp", "omp"),
    ("opencode", "opencode"),
    ("hermes", "hermes"),
];

impl AgentSetup {
    pub(crate) fn shell_bin(&self) -> Result<PathBuf> {
        let bin = self.root.join(".runtime").join("bin");
        if MATERIALIZED_SHELL_BINS.lock().unwrap_or_else(|p| p.into_inner()).contains(&self.root)
            && bin.is_dir()
        {
            return Ok(bin);
        }
        ensure!(self.root.is_dir(), "Shared library does not exist");
        for (program, _) in PROGRAMS {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let path = bin.join(program);
                let body = format!(
                    "#!/bin/bash\nset -euo pipefail\nexec \"$SOPRANO_BIN\" agent-setup shell \"$SOPRANO_AGENT_LIBRARY\" {program} \"$@\"\n"
                );
                put(&path, body.as_bytes())?;
                if fs::metadata(&path)?.permissions().mode() & 0o100 == 0 {
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
                }
            }
            #[cfg(windows)]
            {
                let body = format!(
                    "@echo off\r\n\"%SOPRANO_BIN%\" agent-setup shell \"%SOPRANO_AGENT_LIBRARY%\" {program} %*\r\n"
                );
                put(&bin.join(format!("{program}.cmd")), body.as_bytes())?;
            }
        }
        MATERIALIZED_SHELL_BINS.lock().unwrap_or_else(|p| p.into_inner()).insert(self.root.clone());
        Ok(bin)
    }

    pub(super) fn installed_program(&self, program: &OsStr) -> Result<(PathBuf, Command)> {
        let Some(shim) = self.root.join(".runtime/bin").canonicalize().ok() else {
            return Ok((PathBuf::from(program), Command::new(program)));
        };
        let path = std::env::join_paths(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|entry| entry.canonicalize().ok().as_ref() != Some(&shim)),
        )?;
        let executable = which::which_in(program, Some(&path), std::env::current_dir()?)
            .with_context(|| format!("Finding the installed {} CLI", program.to_string_lossy()))?;
        let mut process = Command::new(&executable);
        process.env("PATH", &path);
        Ok((executable, process))
    }

    pub fn run_shell(&self, program: &OsStr, arguments: &[OsString]) -> Result<i32> {
        let (program, profile) =
            PROGRAMS.iter().find(|(name, _)| program == *name).context("Unknown shared agent")?;
        let (executable, mut process) = self.installed_program(OsStr::new(program))?;
        // Management commands, including Soprano's 'omp web', keep the native CLI grammar.
        if arguments.iter().any(|a| matches!(a.to_str(), Some("--version" | "-V" | "--help" | "-h")))
            || arguments.first().and_then(|a| a.to_str()).is_some_and(|a| {
                matches!(
                    a,
                    "acp"
                        | "app-server"
                        | "web"
                        | "login"
                        | "logout"
                        | "auth"
                        | "mcp"
                        | "plugin"
                        | "plugins"
                        | "completion"
                        | "completions"
                        | "update"
                        | "upgrade"
                        | "doctor"
                        | "config"
                        | "skills"
                )
            })
        {
            process.args(arguments);
            return super::adapters::execute(process, profile);
        }
        let argv = std::iter::once(program.to_string())
            .chain(arguments.iter().map(|a| a.to_string_lossy().into_owned()))
            .collect::<Vec<_>>();
        if crate::typed_chat_agent(&argv).is_some() {
            process.env("SOPRANO_TYPED_CHAT", format!("{}:{profile}", std::process::id()));
        }
        self.run_native(profile, false, &executable, arguments, process)
    }
}
