use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use soprano_launch::setup::{AgentSetup, NativeLaunch, prepare};
use tempfile::tempdir;

fn write(path: impl AsRef<Path>, content: &str) {
    let path = path.as_ref();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn document(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn import_keeps_one_editable_copy_of_each_skill_and_reports_native_only_settings() {
    let temp = tempdir().unwrap();
    let home = temp.path();
    let library = AgentSetup::beside(&home.join("soprano/settings.json"));
    write(home.join(".omp/agent/AGENTS.md"), "Use the shared project tool.");
    write(
        home.join(".omp/agent/rules/conditional.md"),
        "---\nscope: text\ncondition: hello\n---\nOnly on a match.",
    );
    write(
        home.join(".codex/AGENTS.md"),
        "<!-- BEGIN OMP SYNC -->\nGenerated copy\n<!-- END OMP SYNC -->\nWrite short replies.",
    );
    write(home.join(".omp/agent/skills/check/SKILL.md"), "Canonical check");
    write(home.join(".omp/agent/skills/check/reference/example.txt"), "reference");
    write(home.join(".agents/skills/check/SKILL.md"), "Old copy");
    write(home.join(".agents/skills/optional/SKILL.md"), "Optional skill");
    write(home.join(".omp/agent/commands/note.md"), "---\ndescription: Write a note\n---\nKeep it short.");
    write(
        home.join(".omp/agent/mcp.json"),
        r#"{"mcpServers":{"project-info":{"command":"project-cwd"},"connected":{"url":"https://example.test/mcp","oauth":true}}}"#,
    );
    write(
        home.join(".claude.json"),
        r#"{"mcpServers":{"connected":{"command":"node","args":["/tools/mcp-proxy.ts","connected"]},"project-info":{"command":"old"}}}"#,
    );
    write(home.join(".codex/config.toml"), "[invalid");
    write(home.join(".hermes/config.yaml"), "mcp_servers:\n  calendar:\n    url: https://example.test/mcp\n");
    let report = library.create_with_exclusions(Some(home), &["optional".into()]).unwrap();
    assert_eq!((report.skills, report.servers), (2, 3));
    assert!(report.notes.iter().any(|message| message.contains("another version")));
    assert!(report.notes.iter().any(|message| message.contains("native hook")));
    assert!(report.notes.iter().any(|message| message.contains("config.toml")));
    let instructions = fs::read_to_string(library.instructions()).unwrap();
    assert!(instructions.contains("shared project tool"));
    assert!(instructions.contains("Write short replies"));
    assert!(!instructions.contains("Generated copy") && !instructions.contains("Only on a match"));
    assert_eq!(library.inventory().unwrap().skills, ["check", "note"]);
    assert_eq!(
        fs::read_to_string(library.skills().join("check/reference/example.txt")).unwrap(),
        "reference"
    );
    write(home.join(".omp/agent/skills/check/SKILL.md"), "Changed outside Soprano");
    assert_eq!(fs::read_to_string(library.skills().join("check/SKILL.md")).unwrap(), "Canonical check");
    assert!(library.create(Some(home)).is_err());
    assert!(library.new_skill("../escape").is_err());
    assert!(library.new_skill("check").is_err());
    let tools = document(&library.tools());
    assert_eq!(tools["mcpServers"]["project-info"]["command"], "project-cwd");
    assert_eq!(tools["mcpServers"]["connected"]["args"][0], "/tools/mcp-proxy.ts");
}

#[cfg(unix)]
#[test]
fn a_linked_skill_is_imported_with_executable_resources_and_an_escaping_link_is_reported() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempdir().unwrap();
    let home = temp.path();
    let folder = home.join(".agents/skills");
    fs::create_dir_all(&folder).unwrap();
    write(home.join("linked/SKILL.md"), "Read the local example.");
    let script = home.join("linked/scripts/example");
    write(&script, "#!/bin/sh\npwd\n");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
    symlink(home.join("linked"), folder.join("good")).unwrap();
    let standalone = folder.join("standalone");
    fs::create_dir(&standalone).unwrap();
    symlink(home.join("linked/SKILL.md"), standalone.join("SKILL.md")).unwrap();
    symlink(home.join("missing-dependency"), standalone.join("node_modules")).unwrap();
    write(folder.join("broken/SKILL.md"), "Bad reference");
    symlink(&script, folder.join("broken/external")).unwrap();
    let library = AgentSetup::beside(&home.join("soprano/settings.json"));
    let report = library.create(Some(home)).unwrap();
    assert_eq!(library.inventory().unwrap().skills, ["good", "standalone"]);
    assert_eq!(
        fs::read_to_string(library.skills().join("standalone/SKILL.md")).unwrap(),
        "Read the local example."
    );
    assert!(report.notes.iter().any(|s| s.contains("missing skill resource")));
    assert!(report.notes.iter().any(|s| s.contains("outside the skill")));
    assert_ne!(
        fs::metadata(library.skills().join("good/scripts/example")).unwrap().permissions().mode() & 0o100,
        0
    );
}

#[test]
fn native_adapters_share_edits_and_use_the_project_and_selected_account_at_launch() {
    let temp = tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let library = AgentSetup::beside(&home.join("config/settings.json"));
    library.create(None).unwrap();
    let skill = library.new_skill("project-check").unwrap();
    write(&skill, "First revision");
    write(library.instructions(), "Shared instruction.");
    write(
        library.tools(),
        r#"{"mcpServers":{"project":{"command":"example","env":{"LABEL":"private-value"}},"off":{"command":"other"},"remote":{"url":"https://example.test/mcp","headers":{"X-Project":"one"}}}}"#,
    );
    library.set_server_enabled("off", false).unwrap();
    let repo = home.join("folder with spaces");
    fs::create_dir_all(repo.join(".git")).unwrap();
    write(repo.join("AGENTS.md"), "Repository guidance");
    let binary = home.join("Soprano Dev");
    let account = home.join("selected codex home");
    write(
        account.join("config.toml"),
        "developer_instructions = 'Account instructions'\n[mcp_servers.project]\ncommand='old-command'\ndisabled_tools=['hidden']",
    );
    let env = BTreeMap::from([("CODEX_HOME".into(), account.to_string_lossy().to_string())]);
    let mut launch = NativeLaunch {
        profile: "claude-code",
        chat: false,
        cwd: &repo,
        binary: &binary,
        home: &home,
        environment: &env,
        opencode_v2: true,
    };
    let claude = prepare(&library, &launch).unwrap();
    let plugin = PathBuf::from(&claude.arguments[1]);
    let source = plugin.join("skills/project-check/SKILL.md");
    assert_eq!(fs::read_to_string(&source).unwrap(), "First revision");
    write(&skill, "New revision");
    assert_eq!(fs::read_to_string(&source).unwrap(), "New revision");
    let mcp = document(Path::new(&claude.arguments[3]));
    assert_eq!(mcp["mcpServers"]["project"]["args"][3], json!(repo));
    assert!(mcp["mcpServers"]["off"].is_null());
    assert!(!mcp.to_string().contains("private-value"));
    assert!(
        fs::read_to_string(&claude.arguments[5])
            .unwrap()
            .contains(&repo.join("AGENTS.md").display().to_string())
    );
    launch.profile = "codex";
    let codex = prepare(&library, &launch).unwrap();
    assert!(codex.arguments.iter().any(|a| a.contains("Account instructions")));
    let connection = codex.arguments.iter().find_map(|s| s.strip_prefix("mcp_servers.project=")).unwrap();
    let parsed: toml::Table = toml::from_str(&format!("server={connection}")).unwrap();
    assert_eq!(parsed["server"]["command"].as_str(), binary.to_str());
    assert_eq!(parsed["server"]["disabled_tools"][0].as_str(), Some("hidden"));
    let cache = fs::read_dir(account.join("plugins/cache")).unwrap().next().unwrap().unwrap().path();
    assert_eq!(
        fs::read_to_string(cache.join("shared/1.0.0/skills/project-check/SKILL.md")).unwrap(),
        "New revision"
    );
    assert!(!home.join(".codex").exists());
    let another = home.join("other project");
    fs::create_dir(&another).unwrap();
    let other = NativeLaunch { cwd: &another, ..launch };
    prepare(&library, &other).unwrap();
    assert_eq!(fs::read_dir(account.join("plugins/cache")).unwrap().count(), 2);
    launch.profile = "agy";
    let terminal = prepare(&library, &launch).unwrap();
    let workspace = Path::new(&terminal.arguments[1]);
    assert!(workspace.join(".agents/skills/project-check/SKILL.md").is_file());
    assert_eq!(
        document(&workspace.join(".agents/mcp_config.json"))["mcpServers"]["remote"]["serverUrl"],
        "https://example.test/mcp"
    );
    launch.chat = true;
    let chat = prepare(&library, &launch).unwrap();
    assert!(chat.arguments.contains(&"--process-per-session".into()));
    let servers = library.acp_servers(&binary, &repo).unwrap();
    assert_eq!(servers.len(), 2);
    assert_eq!(servers[0]["env"], json!([]));
    assert_eq!(servers[0]["args"][3], json!(repo));
    assert_eq!(servers[1]["headers"], json!([{"name":"X-Project","value":"one"}]));
    launch.profile = "omp";
    let omp = prepare(&library, &launch).unwrap();
    assert!(Path::new(&omp.arguments[1]).join(".mcp.json").is_file());
    launch.profile = "opencode";
    let opencode = prepare(&library, &launch).unwrap();
    let native: Value = serde_json::from_str(&opencode.environment["OPENCODE_CONFIG_CONTENT"]).unwrap();
    assert_eq!(native["skills"][0], json!(library.skills()));
    assert_eq!(native["mcp"]["servers"]["project"]["command"][0], json!(binary));
    let invalid = BTreeMap::from([("OPENCODE_CONFIG_CONTENT".into(), "[]".into())]);
    assert!(prepare(&library, &NativeLaunch { environment: &invalid, ..launch }).is_err());
    launch.profile = "hermes";
    let managed = BTreeMap::from([("HERMES_MANAGED_DIR".into(), "/existing".into())]);
    assert!(
        prepare(&library, &NativeLaunch { environment: &managed, ..launch }).unwrap().environment.is_empty()
    );
}

#[test]
fn sharing_switches_validate_before_writing_and_keep_concurrent_updates() {
    let temp = tempdir().unwrap();
    let library = AgentSetup::beside(&temp.path().join("settings.json"));
    library.create(None).unwrap();
    write(library.tools(), r#"{"mcpServers":{"a":{"command":"a"},"b":{"command":"b"}}}"#);
    std::thread::scope(|threads| {
        for name in ["a", "b"] {
            let library = &library;
            threads.spawn(move || library.set_server_enabled(name, false).unwrap());
        }
    });
    assert!(library.inventory().unwrap().servers.values().all(|enabled| !enabled));
    write(library.tools(), r#"{"mcpServers":{"a":{"url":"https://example.test","command":"a"}}}"#);
    let previous = fs::read(library.tools()).unwrap();
    assert!(library.set_server_enabled("a", true).is_err());
    assert_eq!(fs::read(library.tools()).unwrap(), previous);
}
