//! Local library commands run before the window, socket, or login shell is started.
use std::ffi::OsString;
use std::path::Path;

use anyhow::{Result, bail, ensure};
use soprano_launch::setup::{AgentSetup, run_stdio};

pub(crate) fn run(args: &[OsString]) -> Result<i32> {
    let library = AgentSetup::beside(&soprano_config::config_file::config_path());
    match args {
        [action] if action == "--help" || action == "-h" || action == "help" => {
            println!("Usage: soprano agent-setup init | import [--skip-skill NAME]… | status");
            Ok(0)
        }
        [action, options @ ..] if action == "init" || action == "import" => {
            let mut excluded = Vec::new();
            for pair in options.chunks(2) {
                ensure!(
                    action == "import" && pair.len() == 2 && pair[0] == "--skip-skill",
                    "Usage: soprano agent-setup import [--skip-skill NAME]…"
                );
                excluded.push(pair[1].to_string_lossy().into_owned());
            }
            let home = soprano_platform::paths::home_dir();
            let report =
                library.create_with_exclusions((action == "import").then_some(home.as_path()), &excluded)?;
            let config = soprano_config::ConfigStore::new(soprano_config::config_file::config_path());
            config.start(false, &Default::default(), &soprano_config::DefaultKeybindings::config());
            ensure!(
                config.write(true, &["sharedAgentSetup"]),
                "Library created. Enable it in Settings → Agent Setup."
            );
            println!(
                "{} skills and {} MCP servers in {}",
                report.skills,
                report.servers,
                library.root.display()
            );
            for note in report.notes {
                eprintln!("{note}");
            }
            Ok(0)
        }
        [action] if action == "status" => {
            let inventory = library.inventory()?;
            println!("{}", library.root.display());
            for name in inventory.skills {
                println!("Skill  {name}");
            }
            for (name, enabled) in inventory.servers {
                println!("MCP    {name} ({})", if enabled { "enabled" } else { "disabled" });
            }
            Ok(0)
        }
        [action, root, program, arguments @ ..] if action == "shell" => {
            AgentSetup { root: root.into() }.run_shell(program, arguments)
        }
        [action, root, cwd, name] if action == "stdio" => {
            run_stdio(Path::new(root), Path::new(cwd), &name.to_string_lossy())
        }
        [action, root, profile, mode, command @ ..]
            if action == "run" && (mode == "chat" || mode == "cli") =>
        {
            AgentSetup { root: root.into() }.run(&profile.to_string_lossy(), mode == "chat", command)
        }
        _ => bail!("Usage: soprano agent-setup <init|import|status>"),
    }
}
