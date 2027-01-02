use std::collections::HashSet;

use soprano_types::{AgentConversation, AgentStatus, TerminalTarget};

use super::super::{CloseOutcome, SettleOutcome, TerminalLifecycleAction, Workspace, WorkspaceEvent};

fn conv(id: &str, cwd: &str) -> AgentConversation {
    AgentConversation { id: id.into(), cwd: Some(cwd.into()), transcript_path: None }
}

fn mark_active_conversation(ws: &mut Workspace, target: &TerminalTarget, id: &str, cwd: &str) {
    ws.record_agent_conversation(conv(id, cwd), &target.pane_id, &target.tab_id, None);
    ws.update_agent_status(&target.pane_id, &target.tab_id, AgentStatus::Running, None, None);
    ws.update_agent_status(&target.pane_id, &target.tab_id, AgentStatus::Idle, None, None);
}

#[test]
fn settling_an_agent_with_conversation_records_it_closes_room_and_advances_focus() {
    let mut ws = Workspace::new();
    let first = ws.open_thread_with_mode("omp", "/tmp/project-a", None, true).expect("first");
    mark_active_conversation(&mut ws, &first, "conv-1", "/tmp/project-a");
    ws.record_chat_options(vec![("model".into(), "claude-sonnet".into())], &first.pane_id, &first.tab_id);

    let second = ws.open_thread_with_mode("codex", "/tmp/project-b", None, true).expect("second");
    ws.record_agent_conversation(conv("conv-2", "/tmp/project-b"), &second.pane_id, &second.tab_id, None);
    ws.update_agent_status(&second.pane_id, &second.tab_id, AgentStatus::Waiting, Some(true), None);

    ws.focus_agent_card(&first.pane_id, &first.tab_id);
    ws.take_events();

    let outcome = ws.settle_agent(&first, Some("feat/settle".into()));
    let SettleOutcome::Settled { settled_id, next_focus } = outcome else {
        panic!("expected Settled, got {outcome:?}");
    };
    let settled_id = settled_id.expect("conversation should produce a settled record");
    assert_eq!(next_focus, Some(second.clone()));
    assert!(ws.pane(&first.pane_id).is_none(), "settled room should close");
    assert_eq!(ws.active_pane_id(), second.pane_id, "focus should advance to urgent agent");
    assert!(
        ws.take_events().contains(&WorkspaceEvent::Terminal(TerminalLifecycleAction::Stop(first.clone())))
    );

    let settled = ws.settled_thread(&settled_id).expect("settled thread exists");
    assert_eq!(settled.profile_id, "omp");
    assert_eq!(settled.conversation.id, "conv-1");
    assert_eq!(settled.chat_options, vec![("model".into(), "claude-sonnet".into())]);
    assert!(settled.was_chat);
    assert_eq!(settled.branch.as_deref(), Some("feat/settle"));
}

#[test]
fn settling_an_untouched_initialized_chat_closes_without_adding_empty_settled_row() {
    let mut ws = Workspace::new();
    let blank = ws.open_thread_with_mode("omp", "/tmp/blank", None, true).expect("blank");
    // Simulate ACP `session/new` allocating an id before the user ever sends a message.
    ws.record_agent_conversation(conv("conv-unused", "/tmp/blank"), &blank.pane_id, &blank.tab_id, None);
    ws.update_agent_status(&blank.pane_id, &blank.tab_id, AgentStatus::Idle, None, None);
    ws.focus_agent_card(&blank.pane_id, &blank.tab_id);

    let outcome = ws.settle_agent(&blank, None);
    assert!(matches!(outcome, SettleOutcome::Settled { settled_id: None, .. }));
    assert!(ws.settled_threads().is_empty());
    assert!(ws.pane(&blank.pane_id).is_none());
}

#[test]
fn settling_preserves_room_terminal_with_running_command_but_closes_idle_room_shell() {
    // Case 1: sibling shell is idle AND focused -> whole room closes and focus advances to urgent agent.
    let mut ws = Workspace::new();
    let urgent = ws.open_thread_with_mode("codex", "/tmp/urgent", None, true).expect("urgent");
    ws.update_agent_status(&urgent.pane_id, &urgent.tab_id, AgentStatus::Waiting, Some(true), None);

    let agent = ws.open_thread_with_mode("omp", "/tmp/repo", None, true).expect("agent");
    ws.focus_agent_card(&agent.pane_id, &agent.tab_id);
    mark_active_conversation(&mut ws, &agent, "conv-idle", "/tmp/repo");
    let idle_term = ws.spawn_terminal(Some("/tmp/repo")).expect("idle term");
    // Leave the idle sibling shell focused while settling the room's primary agent.
    ws.focus_pane(&idle_term);

    let outcome = ws.settle_agent(&agent, None);
    assert_eq!(
        match outcome {
            SettleOutcome::Settled { settled_id, next_focus } => (settled_id.is_some(), next_focus),
            other => panic!("expected Settled, got {other:?}"),
        },
        (true, Some(urgent.clone()))
    );
    assert!(ws.pane(&agent.pane_id).is_none());
    assert!(ws.pane(&idle_term).is_none(), "idle sibling shell should close with settled room");
    assert_eq!(ws.active_pane_id(), urgent.pane_id);

    // Case 2: sibling shell has a running command -> only the agent pane closes, terminal stays.
    let mut ws2 = Workspace::new();
    let agent2 = ws2.open_thread_with_mode("omp", "/tmp/repo", None, true).expect("agent2");
    ws2.focus_agent_card(&agent2.pane_id, &agent2.tab_id);
    mark_active_conversation(&mut ws2, &agent2, "conv-busy", "/tmp/repo");
    let busy_term = ws2.spawn_terminal(Some("/tmp/repo")).expect("busy term");
    let busy_tab = ws2.pane(&busy_term).unwrap().active_tab().unwrap().id.clone();
    ws2.set_running_command_targets(HashSet::from([TerminalTarget::new(&busy_term, &busy_tab)]));
    ws2.focus_agent_card(&agent2.pane_id, &agent2.tab_id);

    let outcome2 = ws2.settle_agent(&agent2, None);
    assert!(matches!(outcome2, SettleOutcome::Settled { settled_id: Some(_), .. }));
    assert!(ws2.pane(&agent2.pane_id).is_none());
    assert!(ws2.pane(&busy_term).is_some(), "running terminal should remain alive");
}

#[test]
fn settling_refuses_manual_shell_attached_agent_and_remote_agent() {
    let mut ws = Workspace::new();
    let shell_pane = ws.active_pane_id().to_owned();
    let shell_tab = ws.pane(&shell_pane).unwrap().active_tab().unwrap().id.clone();
    ws.attach_agent_if_needed(&shell_pane, &shell_tab, "claude-code");
    let target = TerminalTarget::new(&shell_pane, &shell_tab);
    ws.record_agent_conversation(conv("conv-shell", "/tmp"), &shell_pane, &shell_tab, None);

    assert_eq!(ws.settle_agent(&target, None), SettleOutcome::NotAnAgent);
    assert!(ws.pane(&shell_pane).is_some(), "user's shell must stay open");
    assert!(ws.settled_threads().is_empty());

    // Remote agent tab refuses settlement rather than silently closing as an empty thread.
    let remote_pane = ws.spawn_terminal_on("vps").expect("remote");
    ws.focus_pane(&remote_pane);
    let remote_agent_pane = ws.spawn_agent("claude-code", None, false).expect("remote agent");
    let remote_agent_tab = ws.pane(&remote_agent_pane).unwrap().active_tab().unwrap().id.clone();
    let remote_target = TerminalTarget::new(&remote_agent_pane, &remote_agent_tab);
    assert_eq!(ws.settle_agent(&remote_target, None), SettleOutcome::UnsupportedRemote);
    assert!(ws.pane(&remote_agent_pane).is_some());
}

#[test]
fn reopening_a_settled_thread_restores_conversation_and_deduplicates_against_live_tabs() {
    let mut ws = Workspace::new();
    let agent = ws.open_thread_with_mode("claude-code", "/tmp/app", None, true).expect("agent");
    mark_active_conversation(&mut ws, &agent, "conv-reopen", "/tmp/app");
    ws.record_chat_options(vec![("thinking".into(), "high".into())], &agent.pane_id, &agent.tab_id);
    ws.focus_agent_card(&agent.pane_id, &agent.tab_id);

    let SettleOutcome::Settled { settled_id: Some(id), .. } = ws.settle_agent(&agent, None) else {
        panic!("expected settled");
    };
    assert_eq!(ws.settled_threads().len(), 1);

    let reopened = ws.reopen_settled_thread(&id, None).expect("reopened");
    assert!(ws.settled_threads().is_empty());
    assert_eq!(ws.active_pane_id(), reopened.pane_id);
    let tab = ws.tab(&reopened.pane_id, &reopened.tab_id).expect("tab");
    assert!(tab.is_chat());
    let restored_agent = tab.agent.as_ref().expect("agent");
    assert_eq!(restored_agent.profile_id, "claude-code");
    assert_eq!(restored_agent.conversation.as_ref().map(|c| c.id.as_str()), Some("conv-reopen"));
    assert_eq!(restored_agent.chat_options, vec![("thinking".into(), "high".into())]);
    assert!(restored_agent.has_conversation_activity);

    // Resuming a settled conversation through Session History clears the shelf entry.
    let SettleOutcome::Settled { settled_id: Some(_), .. } = ws.settle_agent(&reopened, None) else {
        panic!("expected re-settled");
    };
    assert_eq!(ws.settled_threads().len(), 1);
    let resumed_pane =
        ws.resume_agent_session("claude-code", conv("conv-reopen", "/tmp/app"), true, true).expect("resumed");
    assert!(!resumed_pane.is_empty());
    assert!(ws.settled_threads().is_empty(), "resuming from History should clear matching shelf row");
}

#[test]
fn settled_threads_merge_on_workspace_restore_and_preserve_semantics_across_confirmation() {
    let mut ws = Workspace::new();
    let before_snap = ws.snapshot_workspace();

    let agent = ws.open_thread_with_mode("omp", "/tmp/persist", None, true).expect("agent");
    mark_active_conversation(&mut ws, &agent, "conv-dup", "/tmp/persist");

    // Test deferred confirmation preserves full settlement semantics via `force_close`.
    ws.set_close_confirmation(Some(Box::new(|_| true)));
    let outcome = ws.settle_agent(&agent, Some("main-feat".into()));
    let SettleOutcome::NeedsConfirmation { request, .. } = outcome else {
        panic!("expected NeedsConfirmation, got {outcome:?}");
    };
    assert!(ws.pane(&agent.pane_id).is_some());
    assert!(ws.settled_threads().is_empty());
    ws.take_events();

    assert_eq!(ws.force_close(request), CloseOutcome::Closed);
    assert!(ws.pane(&agent.pane_id).is_none());
    assert_eq!(ws.settled_threads().len(), 1);
    assert_eq!(ws.settled_threads()[0].branch.as_deref(), Some("main-feat"));
    assert!(
        ws.take_events().contains(&WorkspaceEvent::Terminal(TerminalLifecycleAction::Stop(agent.clone())))
    );
    ws.set_close_confirmation(None);

    // Loading an older workspace snapshot taken before settlement must NOT wipe the Settled shelf.
    assert_eq!(ws.restore_workspace(before_snap), CloseOutcome::Closed);
    assert_eq!(ws.settled_threads().len(), 1);
    assert_eq!(ws.settled_threads()[0].conversation.id, "conv-dup");

    // Snapshot & restore into a fresh workspace preserves the shelf.
    let snap = ws.snapshot_workspace();
    let mut restored = Workspace::new();
    restored.restore_workspace(snap);
    assert_eq!(restored.settled_threads().len(), 1);
    assert!(restored.remove_settled_thread(&restored.settled_threads()[0].id.clone()));
    assert!(restored.settled_threads().is_empty());
}

#[test]
fn settled_ids_stay_unique_across_merges_and_startup_command_siblings_and_untouched_restores_hold() {
    // Two independent workspaces settle different conversations with the same starting counter.
    let mut ws_a = Workspace::new();
    let a = ws_a.open_thread_with_mode("omp", "/tmp/a", None, true).expect("a");
    mark_active_conversation(&mut ws_a, &a, "conv-a", "/tmp/a");
    assert!(matches!(ws_a.settle_agent(&a, None), SettleOutcome::Settled { settled_id: Some(_), .. }));
    let snap_a = ws_a.snapshot_workspace();

    let mut ws_b = Workspace::new();
    let b = ws_b.open_thread_with_mode("omp", "/tmp/b", None, true).expect("b");
    mark_active_conversation(&mut ws_b, &b, "conv-b", "/tmp/b");
    assert!(matches!(ws_b.settle_agent(&b, None), SettleOutcome::Settled { settled_id: Some(_), .. }));

    ws_b.restore_workspace(snap_a);
    assert_eq!(ws_b.settled_threads().len(), 2);
    assert_ne!(
        ws_b.settled_threads()[0].id,
        ws_b.settled_threads()[1].id,
        "merged settled threads must have distinct ids"
    );

    // Untouched ACP chat saved and restored still closes without creating an empty settled row.
    let mut ws_blank = Workspace::new();
    let blank = ws_blank.open_thread_with_mode("omp", "/tmp/blank", None, true).expect("blank");
    ws_blank.record_agent_conversation(
        conv("conv-untouched", "/tmp/blank"),
        &blank.pane_id,
        &blank.tab_id,
        None,
    );
    ws_blank.update_agent_status(&blank.pane_id, &blank.tab_id, AgentStatus::Idle, None, None);
    let snap_blank = ws_blank.snapshot_workspace();
    let mut restored_blank = Workspace::new();
    restored_blank.restore_workspace(snap_blank);
    assert!(matches!(
        restored_blank.settle_agent(&blank, None),
        SettleOutcome::Settled { settled_id: None, .. }
    ));
    assert!(restored_blank.settled_threads().is_empty());

    // Sibling terminal with a `startup_command` (e.g. `omp web`) is preserved when settling.
    let mut ws_cmd = Workspace::new();
    let agent = ws_cmd.open_thread_with_mode("omp", "/tmp/cmd", None, true).expect("agent");
    ws_cmd.focus_agent_card(&agent.pane_id, &agent.tab_id);
    mark_active_conversation(&mut ws_cmd, &agent, "conv-cmd", "/tmp/cmd");
    let cmd_pane = ws_cmd.spawn_terminal(Some("/tmp/cmd")).expect("cmd pane");
    let cmd_tab_id = ws_cmd.pane(&cmd_pane).unwrap().active_tab().unwrap().id.clone();
    ws_cmd.tab_mut(&cmd_pane, &cmd_tab_id).unwrap().startup_command = Some(vec!["omp".into(), "web".into()]);
    ws_cmd.focus_agent_card(&agent.pane_id, &agent.tab_id);
    assert!(matches!(ws_cmd.settle_agent(&agent, None), SettleOutcome::Settled { settled_id: Some(_), .. }));
    assert!(ws_cmd.pane(&cmd_pane).is_some(), "startup_command sibling must stay alive");
}
