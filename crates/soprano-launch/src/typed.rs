//! Which chat a command typed into a terminal stands for. Opening it ends the typed program and
//! its shell, so only a plain interactive start counts: nothing may be lost but options a chat
//! decides for itself.

use std::collections::BTreeMap;

/// The profile whose fresh chat replaces the program running as `argv`. `None` for any other
/// program, and for an agent started with a prompt, a subcommand, a conversation to resume, or
/// an option this does not know.
pub fn typed_chat_agent(argv: &[String]) -> Option<&'static str> {
    let (program, mut rest) = argv.split_first()?;
    let mut name = base_name(program);
    if matches!(name, "node" | "bun") {
        // What a launcher found on PATH passes; a script of the user's own is run by its
        // relative path.
        let (script, arguments) = rest.split_first().filter(|(script, _)| script.starts_with('/'))?;
        name = base_name(script);
        rest = arguments;
    }
    let profile_id = match name {
        "claude" => "claude-code",
        "codex" => "codex",
        "omp" => "omp",
        "opencode" => "opencode",
        "agy" => "agy",
        _ => return None,
    };
    let mut rest = rest.iter().map(String::as_str);
    while let Some(argument) = rest.next() {
        let known = match (profile_id, argument) {
            ("claude-code", "--effort" | "--teammate-mode") => rest.next().is_some(),
            ("claude-code", "--dangerously-skip-permissions" | "--remote-control") => true,
            ("codex", "--yolo" | "--dangerously-bypass-approvals-and-sandbox") => true,
            // How a shell wrapper adds Soprano's own turn reports.
            ("codex", "-c" | "--config") => rest.next().is_some_and(|value| value.starts_with("notify=")),
            ("omp", "--auto-approve" | "--approval-mode=yolo") => true,
            ("opencode", "--auto") => true,
            ("agy", "--dangerously-skip-permissions") => true,
            _ => false,
        };
        if !known {
            return None;
        }
    }
    Some(profile_id)
}

/// Variables that choose the account, provider or configuration an agent runs with.
const ACCOUNT_VARIABLES: [&str; 9] = [
    "CODEX_HOME",
    "CLAUDE_CONFIG_DIR",
    "PI_CODING_AGENT_DIR",
    "PI_CONFIG_DIR",
    "OPENCODE_CONFIG",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "OPENAI_API_KEY",
];

/// Whether a program with this `environment` (`NAME=value`) chose another account than the
/// chat, which starts from `base`, would.
pub fn typed_account_differs(environment: &[String], base: &BTreeMap<String, String>) -> bool {
    ACCOUNT_VARIABLES.iter().any(|name| {
        let typed = environment.iter().find_map(|entry| entry.strip_prefix(name)?.strip_prefix('='));
        typed != base.get(*name).map(String::as_str)
    })
}

fn base_name(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    let name = name.strip_prefix('-').unwrap_or(name);
    name.strip_suffix(".js").unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(argv: &[&str]) -> Option<&'static str> {
        typed_chat_agent(&argv.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn a_plain_start_of_an_agent_is_its_chat() {
        assert_eq!(agent(&["claude"]), Some("claude-code"));
        assert_eq!(agent(&["/opt/bin/codex", "--yolo"]), Some("codex"));
        assert_eq!(agent(&["node", "/usr/lib/codex/bin/codex.js"]), Some("codex"));
        assert_eq!(agent(&["bun", "/home/me/.bun/bin/omp"]), Some("omp"));
        assert_eq!(agent(&["opencode"]), Some("opencode"));
        assert_eq!(agent(&["agy"]), Some("agy"));
    }

    #[test]
    fn options_a_chat_decides_for_itself_do_not_keep_the_terminal() {
        let claude = [
            "claude",
            "--dangerously-skip-permissions",
            "--effort",
            "high",
            "--teammate-mode",
            "in-process",
            "--remote-control",
        ];
        assert_eq!(agent(&claude), Some("claude-code"));
        assert_eq!(agent(&["codex", "-c", "notify=[\"x\"]", "--yolo"]), Some("codex"));
    }

    #[test]
    fn a_prompt_a_headless_run_a_subcommand_or_a_resume_stays_in_the_terminal() {
        for argv in [
            &["claude", "fix the bug"][..],
            &["claude", "--dangerously-skip-permissions", "fix the bug"],
            &["claude", "-p", "hi"],
            &["claude", "--continue"],
            &["claude", "--resume"],
            &["claude", "mcp", "list"],
            &["claude", "--model", "opus"],
            &["claude", "--effort"],
            &["claude", "--version"],
            &["codex", "exec", "hi"],
            &["codex", "resume", "--last"],
            &["codex", "-c", "model=x"],
            &["omp", "acp"],
            &["opencode", "some/folder"],
        ] {
            assert_eq!(agent(argv), None, "{argv:?}");
        }
    }

    #[test]
    fn other_programs_are_no_agent() {
        for argv in [
            &["vim", "claude"][..],
            &["bash", "claude"],
            &["node"],
            &["python3", "codex"],
            &["bun", "omp.js"],
            &["node", "./claude.js"],
            &["hermes"],
            &[],
        ] {
            assert_eq!(agent(argv), None, "{argv:?}");
        }
    }

    #[test]
    fn another_account_than_the_chats_is_noticed() {
        let typed = |entries: &[&str]| entries.iter().map(|e| e.to_string()).collect::<Vec<_>>();
        let base = BTreeMap::from([("CODEX_HOME".to_owned(), "/a".to_owned())]);
        assert!(!typed_account_differs(&typed(&["CODEX_HOME=/a", "PATH=/bin"]), &base));
        assert!(typed_account_differs(&typed(&["CODEX_HOME=/b"]), &base));
        assert!(typed_account_differs(&typed(&["PATH=/bin"]), &base));
        assert!(typed_account_differs(&typed(&["CLAUDE_CONFIG_DIR=/c"]), &BTreeMap::new()));
        assert!(!typed_account_differs(&typed(&["CODEX_HOME_OTHER=/c"]), &BTreeMap::new()));
    }
}
