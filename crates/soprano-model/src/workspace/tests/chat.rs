//! `AgentChatTabTests` (model parts).

use super::*;
use crate::pane::{PaneContentKind, PaneType};
use crate::session::WorkspaceSession;
use crate::{TerminalLifecycleAction, WorkspaceEvent};
use soprano_types::SplitDirection;
use soprano_types::{AgentConversation, AgentStatus};

fn active_tab(workspace: &Workspace) -> crate::PaneTab {
    workspace.pane(workspace.active_pane_id()).and_then(|p| p.active_tab()).cloned().expect("active tab")
}

#[test]
fn a_chat_opens_in_a_pane_a_tab_of_a_pane_a_layout_tab_and_a_window() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();

    let pane = workspace.spawn_agent("omp", Some("/work/repo"), true).expect("pane");
    let tab = workspace.pane(&pane).and_then(|p| p.active_tab()).expect("tab");
    assert!(tab.is_chat());
    assert_eq!(tab.title, "omp: repo");

    let tab_id = workspace
        .add_tab_to_pane(&root, PaneType::Agent, Some("omp"), Some(PaneContentKind::CHAT))
        .expect("tab");
    assert!(workspace.tab(&root, &tab_id).is_some_and(|t| t.is_chat()));

    workspace.create_layout_tab(None, Some("omp")).expect("tab");
    assert!(active_tab(&workspace).is_chat());

    workspace.create_window(None, Some("omp")).expect("window");
    assert!(active_tab(&workspace).is_chat());

    let active = workspace.active_pane_id().to_owned();
    let split = workspace.split_pane(SplitDirection::Horizontal, &active).expect("split");
    let split_tab = workspace.pane(&split).and_then(|p| p.active_tab()).expect("tab");
    assert!(split_tab.is_chat());
    assert_eq!(split_tab.agent.as_ref().map(|a| a.profile_id.as_str()), Some("omp"));
}

#[test]
fn an_agent_without_a_chat_opens_its_terminal_instead() {
    let mut workspace = Workspace::new();
    let pane = workspace.spawn_agent("terminal", None, true).expect("pane");
    let tab = workspace.pane(&pane).and_then(|p| p.active_tab()).expect("tab");
    assert!(!tab.is_chat());
}

#[test]
fn all_built_in_agents_can_open_in_chat_mode_and_toggle_between_chat_and_cli() {
    for profile_id in ["omp", "opencode", "agy", "hermes", "codex", "claude-code"] {
        let mut workspace = Workspace::new();
        let pane = workspace.spawn_agent(profile_id, Some("/work/repo"), false).expect("pane");
        let tab = active_tab_id(&workspace, &pane);
        let conversation = AgentConversation::new(format!("conv-{profile_id}"));
        workspace.record_agent_conversation(conversation.clone(), &pane, &tab, None);
        assert!(!workspace.tab(&pane, &tab).expect("tab").is_chat());

        assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
        let toggled = workspace.tab(&pane, &tab).expect("tab");
        assert!(toggled.is_chat());
        assert_eq!(toggled.agent.as_ref().and_then(|a| a.conversation.as_ref()), Some(&conversation));

        assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
        let back = workspace.tab(&pane, &tab).expect("tab");
        assert!(!back.is_chat());
        assert_eq!(back.agent.as_ref().and_then(|a| a.conversation.as_ref()), Some(&conversation));
    }
}

#[test]
fn an_agent_typed_into_a_terminal_switches_to_its_chat_on_its_conversation() {
    let mut workspace = Workspace::new();
    let pane = workspace.active_pane_id().to_owned();
    let tab = active_tab_id(&workspace, &pane);
    assert!(!workspace.toggle_tab_chat_mode(&pane, &tab), "a plain shell has no chat");

    workspace.attach_agent_if_needed(&pane, &tab, "omp").expect("agent");
    assert!(
        !workspace.toggle_tab_chat_mode(&pane, &tab),
        "without its conversation the chat could not resume it, and the CLI would be lost"
    );
    assert_eq!(workspace.tab(&pane, &tab).map(|t| t.pane_type), Some(PaneType::Terminal));
    let conversation = AgentConversation::new("conv-omp");
    workspace.record_agent_conversation(conversation.clone(), &pane, &tab, None);

    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    let chat = workspace.tab(&pane, &tab).expect("tab");
    assert!(chat.is_chat());
    assert_eq!(chat.agent.as_ref().and_then(|a| a.conversation.as_ref()), Some(&conversation));

    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    let cli = workspace.tab(&pane, &tab).expect("tab");
    assert_eq!(cli.pane_type, PaneType::Agent, "back to the agent's own CLI, not the old shell");
    assert!(!cli.is_chat());
    assert_eq!(cli.agent.as_ref().and_then(|a| a.conversation.as_ref()), Some(&conversation));
}

#[test]
fn a_restored_chat_reopens_as_a_chat_on_its_conversation() {
    let mut source = Workspace::new();
    let pane = source.spawn_agent("omp", Some("/work/repo"), true).expect("pane");
    let tab = active_tab_id(&source, &pane);
    let conversation = AgentConversation {
        id: "01a1b56e-610b-72eb".into(),
        cwd: Some("/work/repo".into()),
        transcript_path: None,
    };
    source.record_agent_conversation(conversation, &pane, &tab, None);

    let json = serde_json::to_string(&source.snapshot_workspace()).expect("encodes");
    let mut restored = Workspace::new();
    restored.restore_workspace(serde_json::from_str::<WorkspaceSession>(&json).expect("decodes"));
    let restored_tab = restored.tab(&pane, &tab).expect("tab");
    assert!(restored_tab.is_chat());
    assert_eq!(
        restored_tab.agent.as_ref().and_then(|a| a.conversation.as_ref()).map(|c| c.id.as_str()),
        Some("01a1b56e-610b-72eb")
    );
}

#[test]
fn a_restored_chat_keeps_its_model_and_thinking_level() {
    let mut source = Workspace::new();
    let pane = source.spawn_agent("claude-code", Some("/work/repo"), true).expect("pane");
    let tab = active_tab_id(&source, &pane);
    let options = vec![("model".to_owned(), "opus".to_owned()), ("effort".to_owned(), "high".to_owned())];
    source.record_chat_options(options.clone(), &pane, &tab);

    let json = serde_json::to_string(&source.snapshot_workspace()).expect("encodes");
    let mut restored = Workspace::new();
    restored.restore_workspace(serde_json::from_str::<WorkspaceSession>(&json).expect("decodes"));
    assert_eq!(restored.agent(&pane, &tab).map(|a| a.chat_options.clone()), Some(options));

    // Another agent has other models.
    assert!(restored.switch_chat_agent(&pane, &tab, "codex"));
    assert_eq!(restored.agent(&pane, &tab).map(|a| a.chat_options.len()), Some(0));
}

#[test]
fn stopping_a_chat_leaves_it_a_chat_stopped_rather_than_a_terminal() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let tab = workspace
        .add_tab_to_pane(&root, PaneType::Agent, Some("omp"), Some(PaneContentKind::CHAT))
        .expect("tab");
    workspace.update_agent_status(&root, &tab, AgentStatus::Running, None, None);

    workspace.stop_agent(&TerminalTarget::new(&root, &tab));

    assert!(workspace.tab(&root, &tab).is_some_and(|t| t.is_chat()));
    assert_eq!(workspace.agent(&root, &tab).map(|a| a.status), Some(AgentStatus::Stopped));
}

/// Regression: a remote tab's agent runs in a terminal on the machine (the content host never
/// starts a chat there), yet the tab kept the chat kind: chat glyph, raw CLI title, no toggle.
#[test]
fn a_chat_opened_from_a_remote_pane_becomes_a_terminal_agent_tab() {
    let mut workspace = Workspace::new();
    let remote_pane = workspace.spawn_terminal_on("vps").expect("remote pane");

    let pane = workspace.spawn_agent("omp", None, true).expect("pane");
    let tab = active_tab_id(&workspace, &pane);
    let spawned = workspace.tab(&pane, &tab).expect("tab");
    assert_eq!(workspace.machine_of_pane(&pane), Some("vps"));
    assert_eq!(spawned.pane_type, PaneType::Agent);
    assert!(!spawned.is_chat());

    let added = workspace
        .add_tab_to_pane(&remote_pane, PaneType::Agent, Some("omp"), Some(PaneContentKind::CHAT))
        .expect("tab");
    assert!(workspace.tab(&remote_pane, &added).is_some_and(|t| !t.is_chat() && t.remote.is_some()));

    workspace.focus_pane(&remote_pane);
    workspace.create_layout_tab_with(PaneType::Agent, Some("omp"), Some(PaneContentKind::CHAT)).expect("tab");
    assert!(!active_tab(&workspace).is_chat());
}

#[test]
fn an_agent_just_typed_into_a_terminal_becomes_its_new_chat_in_the_shells_folder() {
    let mut workspace = Workspace::new();
    let pane = workspace.active_pane_id().to_owned();
    let tab = active_tab_id(&workspace, &pane);
    // The CLI's own start report may come first; its empty conversation cannot be resumed.
    workspace.attach_agent_if_needed(&pane, &tab, "claude-code").expect("agent");
    workspace.record_agent_conversation(AgentConversation::new("empty"), &pane, &tab, None);

    assert!(workspace.open_typed_agent_as_chat(&pane, &tab, "claude-code", Some("/work/repo")));
    let chat = workspace.tab(&pane, &tab).expect("tab");
    assert!(chat.is_chat());
    assert_eq!(chat.title, "Claude Code: repo");
    assert_eq!(chat.cwd.as_deref(), Some("/work/repo"));
    assert_eq!(chat.agent.as_ref().and_then(|a| a.conversation.as_ref()), None);

    // Switched back, the CLI stays: the tab is the agent's own now, not a terminal.
    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    assert!(!workspace.open_typed_agent_as_chat(&pane, &tab, "claude-code", None));
    assert!(!workspace.tab(&pane, &tab).expect("tab").is_chat());
}

#[test]
fn a_remote_terminal_and_a_program_without_a_chat_stay_terminals() {
    let mut workspace = Workspace::new();
    let pane = workspace.active_pane_id().to_owned();
    let tab = active_tab_id(&workspace, &pane);
    assert!(!workspace.open_typed_agent_as_chat(&pane, &tab, "terminal", None));

    assert!(workspace.move_tab_to_machine(&pane, &tab, "vps"));
    assert!(!workspace.open_typed_agent_as_chat(&pane, &tab, "claude-code", None));
    assert_eq!(workspace.tab(&pane, &tab).map(|t| t.pane_type), Some(PaneType::Terminal));
}

/// Regression: the chat kept the CLI's raw OSC title (`✳ Fix the bug`, `user@host: ~/dir`),
/// which only the terminal's header cleans.
#[test]
fn switching_a_terminal_agent_to_chat_ui_drops_its_spinner_glyphs_from_the_title() {
    let mut workspace = Workspace::new();
    let pane = workspace.spawn_agent("claude-code", Some("/work/repo"), false).expect("pane");
    let tab = active_tab_id(&workspace, &pane);
    workspace.rename_tab(&pane, &tab, "✳ Fix the bug");
    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    assert_eq!(workspace.tab(&pane, &tab).map(|t| t.title.as_str()), Some("Fix the bug"));

    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    workspace.rename_tab(&pane, &tab, "user@host: ~/work/repo");
    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    assert_eq!(workspace.tab(&pane, &tab).map(|t| t.title.as_str()), Some("Claude Code: repo"));
}

/// Regression: a Codex CLI's readiness fallback outlived the switch to Chat UI and marked the
/// chat idle while its session was still starting.
#[test]
fn switching_a_starting_codex_tab_to_chat_ui_cancels_the_cli_readiness_fallback() {
    let mut workspace = Workspace::new();
    let pane = workspace.spawn_agent("codex", Some("/work/repo"), false).expect("pane");
    let tab = active_tab_id(&workspace, &pane);
    let target = TerminalTarget::new(&pane, &tab);
    let generation = workspace.begin_agent_readiness_generation(&target).expect("codex starts");

    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    workspace.mark_agent_ready_if_starting(&generation);

    assert!(workspace.tab(&pane, &tab).is_some_and(|t| t.is_chat()));
    assert_eq!(workspace.agent(&pane, &tab).map(|a| a.status), Some(AgentStatus::Starting));
}

#[test]
fn returning_a_chat_tab_to_terminal_replaces_it_with_a_shell_in_the_same_folder() {
    let mut workspace = Workspace::new();
    let shell_pane = workspace.active_pane_id().to_owned();
    let shell_tab = active_tab_id(&workspace, &shell_pane);
    assert!(!workspace.return_chat_to_terminal(&shell_pane, &shell_tab), "a plain shell is not a chat");

    let cli_pane = workspace.spawn_agent("claude-code", Some("/work/cli"), false).expect("cli pane");
    let cli_tab = active_tab_id(&workspace, &cli_pane);
    assert!(!workspace.return_chat_to_terminal(&cli_pane, &cli_tab), "a CLI agent tab is not a chat");

    let chat_pane = workspace.spawn_agent("claude-code", Some("/work/repo"), true).expect("chat pane");
    let chat_tab = active_tab_id(&workspace, &chat_pane);
    workspace.record_agent_conversation(
        AgentConversation { id: "conv-1".into(), cwd: Some("/work/repo/sub".into()), transcript_path: None },
        &chat_pane,
        &chat_tab,
        None,
    );
    let _ = workspace.take_events();

    assert!(workspace.return_chat_to_terminal(&chat_pane, &chat_tab));
    let tab = workspace.tab(&chat_pane, &chat_tab).expect("tab");
    assert_eq!(tab.pane_type, PaneType::Terminal);
    assert!(!tab.is_chat());
    assert!(tab.agent.is_none());
    assert!(tab.content_kind.is_none());
    assert!(tab.startup_command.is_none());
    assert_eq!(tab.cwd.as_deref(), Some("/work/repo/sub"));
    assert_eq!(tab.title, "sub");
    assert_eq!(
        workspace.take_events(),
        vec![WorkspaceEvent::Terminal(TerminalLifecycleAction::Restart(TerminalTarget::new(
            &chat_pane, &chat_tab
        )))]
    );
}

#[test]
fn switching_a_chat_tab_to_another_agent_updates_profile_and_auto_title_without_restarting() {
    let mut workspace = Workspace::new();
    let chat_pane = workspace.spawn_agent("claude-code", Some("/work/repo"), true).expect("chat pane");
    let chat_tab = active_tab_id(&workspace, &chat_pane);
    workspace.record_agent_conversation(
        AgentConversation {
            id: "conv-claude".into(),
            cwd: Some("/work/repo/sub".into()),
            transcript_path: None,
        },
        &chat_pane,
        &chat_tab,
        None,
    );
    let _ = workspace.take_events();

    assert!(!workspace.switch_chat_agent(&chat_pane, &chat_tab, "claude-code"), "same agent is a no-op");
    assert!(!workspace.switch_chat_agent(&chat_pane, &chat_tab, "terminal"), "terminal has no chat");

    assert!(workspace.switch_chat_agent(&chat_pane, &chat_tab, "codex"));
    let tab = workspace.tab(&chat_pane, &chat_tab).expect("tab");
    assert!(tab.is_chat());
    assert_eq!(tab.cwd.as_deref(), Some("/work/repo/sub"));
    assert_eq!(tab.agent.as_ref().map(|a| a.profile_id.as_str()), Some("codex"));
    assert_eq!(tab.agent.as_ref().and_then(|a| a.conversation.as_ref()), None);
    assert_eq!(tab.title, "Codex: sub");
    assert!(workspace.take_events().is_empty(), "in-place switch does not tear down the ChatView");

    // A custom or conversation title survives switching agents.
    workspace.rename_tab(&chat_pane, &chat_tab, "Fix checkout bug");
    assert!(workspace.switch_chat_agent(&chat_pane, &chat_tab, "agy"));
    assert_eq!(workspace.tab(&chat_pane, &chat_tab).map(|t| t.title.as_str()), Some("Fix checkout bug"));
}

#[test]
fn a_new_chat_in_the_same_tab_leaves_each_agents_previous_conversation_resumable() {
    for profile in ["omp", "opencode", "agy", "hermes", "codex", "claude-code"] {
        let mut workspace = Workspace::new();
        let pane = workspace.spawn_agent(profile, Some("/work/repo"), true).expect("chat");
        let tab = active_tab_id(&workspace, &pane);
        let target = TerminalTarget::new(&pane, &tab);
        let old = AgentConversation {
            id: format!("previous-{profile}"),
            cwd: Some("/work/repo/sub".into()),
            transcript_path: None,
        };
        workspace.record_agent_conversation(old.clone(), &pane, &tab, None);
        workspace.rename_tab(&pane, &tab, "Previous topic");
        workspace.stop_agent(&target);
        let _ = workspace.take_events();

        assert!(workspace.new_chat_in_tab(&target));
        let fresh = active_tab(&workspace);
        assert!(fresh.is_chat());
        assert_eq!(fresh.id, tab);
        assert_eq!(fresh.cwd.as_deref(), Some("/work/repo/sub"));
        assert!(fresh.title.ends_with(": sub"), "{}", fresh.title);
        let agent = fresh.agent.expect("agent");
        assert_eq!(agent.profile_id, profile);
        assert_eq!(agent.status, AgentStatus::Starting);
        assert!(agent.conversation.is_none());
        assert_eq!(
            workspace.take_events(),
            [WorkspaceEvent::Terminal(TerminalLifecycleAction::NewChat(target))]
        );

        workspace.resume_agent_session(profile, old.clone(), true, true).expect("resume from History");
        assert_eq!(active_tab(&workspace).agent.unwrap().conversation, Some(old));
        assert!(workspace.agent(&pane, &tab).unwrap().conversation.is_none());
    }
}

#[test]
fn new_chat_in_tab_ignores_a_tab_that_already_switched_to_cli() {
    let mut workspace = Workspace::new();
    let pane = workspace.spawn_agent("codex", None, true).expect("chat");
    let tab = active_tab_id(&workspace, &pane);
    assert!(workspace.toggle_tab_chat_mode(&pane, &tab));
    let before = active_tab(&workspace);
    let _ = workspace.take_events();
    assert!(!workspace.new_chat_in_tab(&TerminalTarget::new(pane, tab)));
    assert!(workspace.take_events().is_empty());
    assert_eq!(active_tab(&workspace), before);
}
