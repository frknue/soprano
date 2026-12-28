//! These CLI paths exit before the Soprano window or a user's login shell starts.
use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::tempdir;

fn cli(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_soprano"));
    command
        .env_clear()
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("SOPRANO_CONFIG", home.join("settings.json"))
        .current_dir(home);
    #[cfg(windows)]
    if let Some(system) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system);
    }
    command
}

#[test]
fn the_cli_creates_and_enables_the_library_once_and_preserves_existing_settings() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("settings.json"), "{\n  // personal preference\n  \"theme\": \"nord\"\n}\n").unwrap();
    let output = cli(dir).args(["agent-setup", "init"]).output().unwrap();
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let settings = fs::read_to_string(dir.join("settings.json")).unwrap();
    assert!(settings.contains("// personal preference") && settings.contains("\"sharedAgentSetup\": true"));
    let instructions = dir.join("agent-setup/AGENTS.md");
    fs::write(&instructions, "My own setup").unwrap();
    assert!(!cli(dir).args(["agent-setup", "import"]).output().unwrap().status.success());
    assert_eq!(fs::read_to_string(instructions).unwrap(), "My own setup");
    assert!(cli(dir).args(["agent-setup", "status"]).output().unwrap().status.success());
}

#[cfg(unix)]
#[test]
fn the_stdio_transport_preserves_its_project_working_directory_arguments_and_environment() {
    use serde_json::json;
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    assert!(cli(&dir).args(["agent-setup", "init"]).output().unwrap().status.success());
    let library = dir.join("agent-setup");
    let project = dir.join("repo with spaces");
    fs::create_dir_all(project.join("data")).unwrap();
    let file = library.join("mcp.json");
    let config = json!({"mcpServers":{"project-info":{
        "command":"/bin/sh","args":["-c","printf '%s\\n' \"$PWD\" \"$1\" \"$LABEL\"","project-info","$(example)"],
        "cwd":"data","env":{"LABEL":"before-${PROJECT}-after"}}}});
    fs::write(&file, config.to_string()).unwrap();
    let run = || {
        cli(&dir)
            .args(["agent-setup", "stdio"])
            .arg(&library)
            .arg(&project)
            .arg("project-info")
            .env("PROJECT", "example")
            .output()
            .unwrap()
    };
    let result = run();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(
        String::from_utf8_lossy(&result.stdout),
        format!("{}/data\n$(example)\nbefore-example-after\n", project.display())
    );
    let mut disabled = config;
    disabled["mcpServers"]["project-info"]["enabled"] = json!(false);
    fs::write(&file, disabled.to_string()).unwrap();
    let result = run();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn a_typed_agent_uses_its_library_and_leaves_cli_help_native() {
    use soprano_launch::{LaunchContext, LaunchSpec, Platform, Resources, ShellIntegrationConfig};
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    let temp = tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let library = soprano_launch::setup::AgentSetup::beside(&home.join("settings.json"));
    library.create(None).unwrap();
    let actual = home.join("real-bin");
    fs::create_dir_all(&actual).unwrap();
    let agent = actual.join("agy");
    fs::write(&agent, "#!/bin/sh\nprintf '%s\\n' \"$@\"\n").unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o700)).unwrap();
    let paths = std::env::join_paths([actual, "/bin".into(), "/usr/bin".into()]).unwrap();
    let ctx = LaunchContext {
        soprano_bin: env!("CARGO_BIN_EXE_soprano").into(),
        app_pid: 1,
        socket: None,
        app_version: "dev".into(),
        login_shell: "/bin/sh".into(),
        resources: Resources::at(None),
        base_env: BTreeMap::from([("PATH".into(), paths.to_string_lossy().into())]),
        shell_env: None,
        home: home.clone(),
        agent_setup: Some(library.clone()),
        platform: Platform::Unix,
        shell_integration: ShellIntegrationConfig::default(),
    };
    let spec = LaunchSpec::default_shell(&ctx, None, "pane", "tab");
    let run = |arg: &str| {
        Command::new(library.root.join(".runtime/bin/agy"))
            .arg(arg)
            .env_clear()
            .envs(&spec.env)
            .env("HOME", &home)
            .current_dir(&home)
            .output()
            .unwrap()
    };
    let result = run("a prompt with spaces");
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let args = String::from_utf8(result.stdout).unwrap();
    assert!(args.starts_with("--add-dir\n") && args.ends_with("a prompt with spaces\n"));
    assert_eq!(String::from_utf8(run("--version").stdout).unwrap(), "--version\n");
    let nested = cli(&home)
        .envs(&spec.env)
        .args(["agent-setup", "run"])
        .arg(&library.root)
        .args(["agy", "cli", "agy", "some prompt"])
        .output()
        .unwrap();
    assert!(nested.status.success(), "{}", String::from_utf8_lossy(&nested.stderr));
    assert_eq!(String::from_utf8_lossy(&nested.stdout).matches("--add-dir").count(), 1);
}
