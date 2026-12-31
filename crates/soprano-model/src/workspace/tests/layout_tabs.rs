//! `LayoutTabTests`.

use super::*;
use crate::pane::PaneType;
use crate::session::WorkspaceSession;
use crate::split_node::SplitNode;
use soprano_types::SplitDirection;

#[test]
fn a_new_tab_opens_a_fresh_terminal_in_the_active_directory_and_switching_back_restores_the_layout() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let root_tab = active_tab_id(&workspace, &root);
    workspace.update_working_directory(&root, &root_tab, "/tmp/tab-project");
    let sibling = workspace.split_pane(SplitDirection::Horizontal, &root).expect("split");
    workspace.focus_pane(&root);
    let first_layout = workspace.layout().cloned();

    let layout_tab_id = workspace.create_layout_tab(None, None).expect("tab");
    let new_pane = workspace.active_pane_id().to_owned();

    let window = workspace.active_window().expect("window");
    assert_eq!(window.tabs().last().map(|t| t.id.as_str()), Some(layout_tab_id.as_str()));
    assert_eq!(window.active_tab().id, layout_tab_id);
    assert_eq!(workspace.layout(), Some(&SplitNode::leaf(&new_pane)));
    let tab = workspace.pane(&new_pane).and_then(|p| p.active_tab()).expect("tab");
    assert_eq!(tab.pane_type, PaneType::Terminal);
    assert_eq!(tab.cwd.as_deref(), Some("/tmp/tab-project"));

    workspace.activate_previous_layout_tab();
    assert_eq!(workspace.layout().cloned(), first_layout);
    assert_eq!(workspace.active_pane_id(), root);
    assert!(workspace.pane(&sibling).is_some());

    workspace.activate_next_layout_tab();
    assert_eq!(workspace.active_pane_id(), new_pane);
    assert_eq!(workspace.pane_count(), 3);
}

#[test]
fn next_and_previous_tab_wrap_around_the_row_and_do_nothing_with_one_tab() {
    let mut workspace = Workspace::new();
    let first = workspace.active_pane_id().to_owned();
    workspace.take_changes();
    workspace.activate_next_layout_tab();
    workspace.activate_previous_layout_tab();
    assert!(workspace.take_changes().is_empty());
    assert_eq!(workspace.active_pane_id(), first);

    workspace.create_layout_tab(None, None).expect("tab");
    let second = workspace.active_pane_id().to_owned();
    workspace.create_layout_tab(None, None).expect("tab");
    let third = workspace.active_pane_id().to_owned();

    workspace.activate_next_layout_tab();
    assert_eq!(workspace.active_pane_id(), first);
    workspace.activate_previous_layout_tab();
    assert_eq!(workspace.active_pane_id(), third);
    workspace.activate_previous_layout_tab();
    assert_eq!(workspace.active_pane_id(), second);
}

#[test]
fn splits_and_closes_stay_inside_their_tab() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    workspace.create_layout_tab(None, None).expect("tab");
    let tab_pane = workspace.active_pane_id().to_owned();
    let split = workspace.split_pane(SplitDirection::Vertical, &tab_pane).expect("split");

    assert_eq!(
        workspace.layout().map(SplitNode::ordered_leaf_ids),
        Some(vec![tab_pane.clone(), split.clone()])
    );
    assert_eq!(
        workspace.active_window().map(|w| w.tabs()[0].layout.clone()),
        Some(Some(SplitNode::leaf(&root)))
    );

    workspace.close_pane(&split);
    assert_eq!(workspace.layout(), Some(&SplitNode::leaf(&tab_pane)));
    assert_eq!(workspace.active_window().map(|w| w.tabs().len()), Some(2));
}

#[test]
fn focusing_a_pane_or_pane_tab_in_a_background_tab_brings_that_tab_to_the_front() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let other_window = workspace.create_window(None, None).expect("window");
    let other_pane = workspace.active_pane_id().to_owned();
    workspace.create_layout_tab(None, None).expect("tab");
    let generation = workspace.layout_generation();

    workspace.focus_pane(&other_pane);
    assert_eq!(workspace.active_window_id(), other_window);
    assert_eq!(workspace.window(&other_window).map(|w| w.active_tab_index()), Some(0));
    assert_eq!(workspace.layout(), Some(&SplitNode::leaf(&other_pane)));
    assert!(workspace.layout_generation() > generation);

    let root_tab = active_tab_id(&workspace, &root);
    workspace.focus_tab(&root, &root_tab, false);
    assert_eq!(workspace.active_pane_id(), root);
    assert_eq!(workspace.layout(), Some(&SplitNode::leaf(&root)));
}

#[test]
fn closing_a_tabs_last_pane_shows_its_right_neighbor_and_the_last_tab_takes_the_window() {
    let mut workspace = Workspace::new();
    let first_window = workspace.active_window_id().to_owned();
    let window_id = workspace.create_window(None, None).expect("window");
    let first_pane = workspace.active_pane_id().to_owned();
    workspace.create_layout_tab(None, None).expect("tab");
    let middle = workspace.active_pane_id().to_owned();
    workspace.create_layout_tab(None, None).expect("tab");
    let last = workspace.active_pane_id().to_owned();
    workspace.focus_pane(&middle);

    workspace.close_pane(&middle);
    assert_eq!(workspace.window(&window_id).map(|w| w.tabs().len()), Some(2));
    assert_eq!(workspace.active_pane_id(), last);

    workspace.close_pane(&last);
    assert_eq!(workspace.window(&window_id).map(|w| w.tabs().len()), Some(1));
    assert_eq!(workspace.active_pane_id(), first_pane);

    workspace.close_active_layout_tab();
    assert!(workspace.window(&window_id).is_none());
    assert_eq!(workspace.active_window_id(), first_window);
}

#[test]
fn closing_a_pane_in_a_background_tab_leaves_the_visible_tab_on_screen() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let background = workspace.split_pane(SplitDirection::Horizontal, &root).expect("split");
    workspace.create_layout_tab(None, None).expect("tab");
    let visible = workspace.active_pane_id().to_owned();
    let generation = workspace.layout_generation();

    workspace.close_pane(&background);

    let window = workspace.active_window().expect("window");
    assert_eq!(window.active_tab_index(), 1);
    assert_eq!(workspace.active_pane_id(), visible);
    assert_eq!(window.tabs()[0].layout, Some(SplitNode::leaf(&root)));
    assert!(workspace.layout_generation() > generation);
}

#[test]
fn closing_a_tab_asks_about_every_tab_in_its_panes_and_cancelling_keeps_it() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let layout_tab_id = workspace.create_layout_tab(None, None).expect("tab");
    let first = workspace.active_pane_id().to_owned();
    let second = workspace.split_pane(SplitDirection::Horizontal, &first).expect("split");
    let pane_tab = workspace.add_tab_to_pane(&second, PaneType::Terminal, None, None).expect("tab");
    let expected = targets(&workspace, &[&first, &second]);
    assert!(expected.contains(&TerminalTarget::new(&second, &pane_tab)));
    always_ask(&mut workspace);

    let outcome = workspace.close_layout_tab(&layout_tab_id);
    assert_eq!(asked_about(&outcome), expected);
    assert_eq!(workspace.active_window().map(|w| w.tabs().len()), Some(2));
    assert!(workspace.pane(&first).is_some());

    let CloseOutcome::NeedsConfirmation { request, .. } = outcome else { unreachable!() };
    assert_eq!(workspace.force_close(request), CloseOutcome::Closed);
    assert_eq!(workspace.active_window().map(|w| w.tabs().len()), Some(1));
    assert!(workspace.pane(&first).is_none());
    assert!(workspace.pane(&second).is_none());
    assert_eq!(workspace.active_pane_id(), root);
}

#[test]
fn each_layout_tab_remembers_its_own_maximized_pane_across_switches_and_restore() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let second = workspace.split_pane(SplitDirection::Horizontal, &root).expect("split");
    workspace.toggle_maximize();
    assert_eq!(workspace.maximized_pane_id(), Some(second.as_str()));

    workspace.create_layout_tab(None, None).expect("tab");
    assert!(workspace.maximized_pane_id().is_none());

    workspace.activate_previous_layout_tab();
    assert_eq!(workspace.maximized_pane_id(), Some(second.as_str()));

    let mut restored = Workspace::new();
    restored.restore_workspace(workspace.snapshot_workspace());
    assert_eq!(restored.maximized_pane_id(), Some(second.as_str()));
}

#[test]
fn toggle_room_terminal_unfolds_below_tucks_back_to_agent_and_tracks_command_outcomes() {
    let mut workspace = Workspace::new();
    let agent = workspace.open_thread("omp", "/tmp/shop", None).expect("thread");
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    assert_eq!(workspace.active_pane_id(), agent.pane_id);

    // First ⌘J creates a plain terminal below at 65/35% in the thread's cwd.
    let term_pane = workspace.toggle_room_terminal().expect("terminal");
    assert_ne!(term_pane, agent.pane_id);
    assert_eq!(workspace.active_pane_id(), term_pane);
    assert!(workspace.is_plain_terminal_pane(&term_pane));
    assert_eq!(
        workspace.pane(&term_pane).and_then(|p| p.active_tab()).and_then(|t| t.cwd.as_deref()),
        Some("/tmp/shop")
    );
    let SplitNode::Split(branch) = workspace.layout().expect("layout") else { panic!("expected split") };
    assert_eq!(branch.direction, SplitDirection::Vertical);
    assert_eq!(branch.split_percentage, 65.0);

    // Second ⌘J from the terminal tucks it by maximizing the agent pane.
    let returned = workspace.toggle_room_terminal().expect("tucked");
    assert_eq!(returned, agent.pane_id);
    assert_eq!(workspace.maximized_pane_id(), Some(agent.pane_id.as_str()));

    // A command finishing while tucked records its outcome on the room's pill.
    let term_tab = workspace.pane(&term_pane).unwrap().active_tab().unwrap().id.clone();
    let term_target = soprano_types::TerminalTarget::new(&term_pane, &term_tab);
    let layout_tab_id = workspace.layout_tab_id_of_pane(&agent.pane_id).unwrap().to_owned();
    workspace.record_terminal_command_finished(&term_target, Some(0));
    let info = workspace.room_terminal_info(&layout_tab_id).expect("info");
    assert_eq!(info.terminal_count, 1);
    assert!(info.is_tucked);
    assert_eq!(info.outcome, Some(crate::CommandOutcome::Succeeded));

    // Clicking the card keeps terminals tucked; clicking the pill unfolds and clears outcome.
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    assert_eq!(workspace.maximized_pane_id(), Some(agent.pane_id.as_str()));
    let unfolded = workspace.unfold_room_terminals(&agent.pane_id).expect("unfold");
    assert_eq!(unfolded, term_pane);
    assert!(workspace.maximized_pane_id().is_none());
    let info = workspace.room_terminal_info(&layout_tab_id).expect("info");
    assert_eq!(info.outcome, None);
}

#[test]
fn standalone_terminal_rooms_include_agentless_tabs_and_stopped_agent_rooms_with_running_commands() {
    let mut workspace = Workspace::new();
    // Initial pane is an agentless terminal room.
    assert_eq!(workspace.standalone_terminal_rooms().len(), 1);

    let agent = workspace.open_thread("omp", "/tmp/shop", None).expect("thread");
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    let term_pane = workspace.toggle_room_terminal().expect("term");
    let term_tab = workspace.pane(&term_pane).unwrap().active_tab().unwrap().id.clone();

    // Live agent room with terminal is not standalone.
    assert_eq!(workspace.standalone_terminal_rooms().len(), 1);

    // Once the agent stops while the terminal runs a dev server, the room surfaces under Terminals.
    workspace.stop_agent(&agent);
    workspace.set_running_command_targets(std::collections::HashSet::from([
        soprano_types::TerminalTarget::new(&term_pane, &term_tab),
    ]));
    let rooms = workspace.standalone_terminal_rooms();
    assert_eq!(rooms.len(), 2);
    assert!(rooms.iter().any(|room| room.has_stopped_agents && room.running_commands == 1));
}

#[test]
fn paste_prefers_idle_terminal_and_splits_fresh_one_when_all_terminals_are_busy() {
    let mut workspace = Workspace::new();
    let agent = workspace.open_thread("omp", "/tmp/shop", None).expect("thread");
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    let busy_pane = workspace.toggle_room_terminal().expect("first term");
    let busy_tab = workspace.pane(&busy_pane).unwrap().active_tab().unwrap().id.clone();
    let busy_target = soprano_types::TerminalTarget::new(&busy_pane, &busy_tab);
    workspace.set_running_command_targets(std::collections::HashSet::from([busy_target.clone()]));

    // With only a busy terminal in the room, paste splits a fresh idle terminal instead of
    // writing into the running program.
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    let (chosen, created) = workspace.ensure_idle_room_terminal_for_paste().expect("idle term");
    assert!(created);
    assert_ne!(chosen, busy_target);

    // Next paste reuses the idle terminal rather than spawning another one.
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    let (reused, created_again) = workspace.ensure_idle_room_terminal_for_paste().expect("reused");
    assert!(!created_again);
    assert_eq!(reused, chosen);
}

#[test]
fn multi_agent_room_remembers_last_focused_agent_for_tucking_and_quotes() {
    let mut workspace = Workspace::new();
    let a = workspace.open_thread("omp", "/tmp/shop", None).expect("agent a");
    workspace.focus_agent_card(&a.pane_id, &a.tab_id);
    let b_pane = workspace.split_pane(SplitDirection::Horizontal, &a.pane_id).expect("agent b");
    let b_tab = workspace.pane(&b_pane).unwrap().active_tab().unwrap().id.clone();
    let b = soprano_types::TerminalTarget::new(&b_pane, &b_tab);
    workspace.focus_agent_card(&b.pane_id, &b.tab_id);

    let lt = workspace.layout_tab_id_of_pane(&b.pane_id).unwrap().to_owned();
    assert_eq!(workspace.primary_agent_in_room(&lt), Some(b.clone()));

    // Opening and tucking a terminal returns to agent B (not A).
    let term = workspace.toggle_room_terminal().expect("term");
    assert_eq!(workspace.active_pane_id(), term);
    let tucked_to = workspace.toggle_room_terminal().expect("tuck");
    assert_eq!(tucked_to, b.pane_id);
    assert_eq!(workspace.maximized_pane_id(), Some(b.pane_id.as_str()));
}

#[test]
fn moving_a_pane_into_a_tucked_room_and_closing_a_background_pane_keep_visibility_and_maximize_sound() {
    let mut workspace = Workspace::new();
    let bg_pane = workspace.active_pane_id().to_owned();
    let agent = workspace.open_thread("omp", "/tmp/shop", None).expect("agent");
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    let _term = workspace.toggle_room_terminal().expect("term");
    workspace.toggle_room_terminal().expect("tuck");
    assert_eq!(workspace.maximized_pane_id(), Some(agent.pane_id.as_str()));

    // Closing an unrelated background pane must NOT unmaximize the active room.
    workspace.create_layout_tab(None, None).expect("extra tab");
    let extra_pane = workspace.active_pane_id().to_owned();
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    assert_eq!(workspace.maximized_pane_id(), Some(agent.pane_id.as_str()));
    assert_eq!(workspace.close_pane(&extra_pane), CloseOutcome::Closed);
    assert_eq!(workspace.maximized_pane_id(), Some(agent.pane_id.as_str()));

    // Moving a pane into a maximized room clears incompatible maximize so active pane is visible.
    assert!(workspace.move_pane_beside(&bg_pane, &agent.pane_id, crate::PaneEdge::Right));
    assert_eq!(workspace.active_pane_id(), bg_pane);
    assert!(workspace.is_pane_visible(&bg_pane));
}

#[test]
fn background_tab_failures_record_outcomes_and_visiting_standalone_room_focuses_running_terminal() {
    let mut workspace = Workspace::new();
    let agent = workspace.open_thread("omp", "/tmp/shop", None).expect("agent");
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    let term_pane = workspace.toggle_room_terminal().expect("term");
    let tab1 = workspace.pane(&term_pane).unwrap().active_tab().unwrap().id.clone();
    let tab2 =
        workspace.add_tab_to_pane(&term_pane, crate::PaneType::Terminal, None, None).expect("second tab");
    // tab2 is now active; tab1 is hidden in the same visible pane -> failure on tab1 must record.
    let target1 = soprano_types::TerminalTarget::new(&term_pane, &tab1);
    let lt = workspace.layout_tab_id_of_pane(&agent.pane_id).unwrap().to_owned();
    workspace.record_terminal_command_finished(&target1, Some(1));
    assert_eq!(
        workspace.room_terminal_info(&lt).and_then(|i| i.outcome),
        Some(crate::CommandOutcome::Failed)
    );

    // Tuck behind stopped agent while tab2 runs a dev server -> focusing the standalone room
    // must show the running terminal (not the stopped agent).
    workspace.set_running_command_targets(std::collections::HashSet::from([
        soprano_types::TerminalTarget::new(&term_pane, &tab2),
    ]));
    workspace.focus_agent_card(&agent.pane_id, &agent.tab_id);
    workspace.set_room_maximized_pane(Some(&agent.pane_id));
    workspace.stop_agent(&agent);
    workspace.focus_standalone_terminal_room(&lt);
    assert_eq!(workspace.active_pane_id(), term_pane);
    assert!(workspace.is_pane_visible(&term_pane));
}

#[test]
fn navigating_panes_and_switching_tabs_update_last_agent_and_clear_visible_command_outcomes() {
    let mut workspace = Workspace::new();
    let agent_a = workspace.open_thread("omp", "/tmp/shop", None).expect("agent a");
    workspace.focus_agent_card(&agent_a.pane_id, &agent_a.tab_id);
    let agent_b_pane = workspace.spawn_agent("claude-code", None, true).expect("agent b");
    let agent_b_tab = active_tab_id(&workspace, &agent_b_pane);
    let lt = workspace.layout_tab_id_of_pane(&agent_a.pane_id).unwrap().to_owned();
    assert_eq!(
        workspace.primary_agent_in_room(&lt),
        Some(soprano_types::TerminalTarget::new(&agent_b_pane, &agent_b_tab))
    );

    // Navigating left back to agent_a must update the room's last-focused agent.
    workspace.navigate_to_pane(soprano_types::NavigationDirection::Left);
    assert_eq!(workspace.active_pane_id(), agent_a.pane_id);
    assert_eq!(workspace.primary_agent_in_room(&lt), Some(agent_a.clone()));

    // A failed command in a background tab clears as soon as `select_tab` makes that tab visible.
    let term_pane = workspace.toggle_room_terminal().expect("term");
    let tab1 = active_tab_id(&workspace, &term_pane);
    let _tab2 = workspace.add_tab_to_pane(&term_pane, PaneType::Terminal, None, None).expect("tab2");
    let target1 = soprano_types::TerminalTarget::new(&term_pane, &tab1);
    workspace.record_terminal_command_finished(&target1, Some(1));
    assert_eq!(
        workspace.room_terminal_info(&lt).and_then(|i| i.outcome),
        Some(crate::CommandOutcome::Failed)
    );
    workspace.prev_tab(&term_pane);
    assert_eq!(workspace.room_terminal_info(&lt).and_then(|i| i.outcome), None);
}

#[test]
fn stopped_cli_agent_is_not_a_live_terminal_surface_and_paste_skips_alt_screen_terminals() {
    let mut workspace = Workspace::new();
    let cli_agent = workspace.open_thread_with_mode("omp", "/tmp/shop", None, false).expect("cli agent");
    workspace.focus_agent_card(&cli_agent.pane_id, &cli_agent.tab_id);
    assert!(workspace.is_terminal_surface_pane(&cli_agent.pane_id));
    workspace.stop_agent(&cli_agent);
    assert!(!workspace.is_terminal_surface_pane(&cli_agent.pane_id));

    // When the only plain terminal in the room is in alternate screen (e.g. nvim without OSC 133),
    // paste must skip it and open a fresh idle terminal instead.
    let chat_agent = workspace.open_thread("omp", "/tmp/shop", None).expect("chat agent");
    workspace.focus_agent_card(&chat_agent.pane_id, &chat_agent.tab_id);
    let alt_pane = workspace.toggle_room_terminal().expect("alt term");
    let alt_tab = active_tab_id(&workspace, &alt_pane);
    let alt_target = soprano_types::TerminalTarget::new(&alt_pane, &alt_tab);
    workspace.focus_agent_card(&chat_agent.pane_id, &chat_agent.tab_id);

    let (paste_target, created) = workspace
        .ensure_idle_room_terminal_for_paste_where(|t| *t == alt_target)
        .expect("fresh idle terminal");
    assert!(created);
    assert_ne!(paste_target, alt_target);
}

#[test]
fn workspace_round_trip_restores_every_tab_and_the_active_one() {
    let mut source = Workspace::new();
    let root = source.active_pane_id().to_owned();
    source.create_layout_tab(None, None).expect("tab");
    let first = source.active_pane_id().to_owned();
    let second = source.split_pane(SplitDirection::Vertical, &first).expect("split");
    source.focus_pane(&first);
    source.create_layout_tab(None, None).expect("tab");
    let last = source.active_pane_id().to_owned();
    source.activate_previous_layout_tab();

    let mut restored = Workspace::new();
    restored.restore_workspace(source.snapshot_workspace());

    let window = restored.active_window().expect("window");
    assert_eq!(
        window.tabs().iter().map(|t| t.layout.clone()).collect::<Vec<_>>(),
        [Some(SplitNode::leaf(&root)), source.layout().cloned(), Some(SplitNode::leaf(&last))]
    );
    assert_eq!(window.active_tab_index(), 1);
    assert_eq!(restored.active_pane_id(), first);
    assert_eq!(restored.layout().map(SplitNode::ordered_leaf_ids), Some(vec![first.clone(), second.clone()]));
    let ids: HashSet<String> = window.tabs().iter().map(|t| t.id.clone()).collect();
    assert_eq!(ids.len(), 3);

    let new_tab = restored.create_layout_tab(None, None).expect("tab");
    assert!(!ids.contains(&new_tab));
}

#[test]
fn workspaces_saved_with_window_depth_reopen_each_layer_as_a_tab() {
    let json = r#"
    {
      "id": "last", "name": "Last Session", "savedAt": 0, "activePaneId": "pane-5",
      "panes": [
        {"id": "pane-1", "activeTabIndex": 0, "tabs": [{"id": "tab-2", "type": "terminal", "cwd": "/tmp/root"}]},
        {"id": "pane-3", "activeTabIndex": 0, "tabs": [{"id": "tab-4", "type": "terminal"}]},
        {"id": "pane-5", "activeTabIndex": 0, "tabs": [{"id": "tab-6", "type": "terminal"}]},
        {"id": "pane-7", "activeTabIndex": 0, "tabs": [{"id": "tab-8", "type": "terminal"}]}
      ],
      "windows": [{
        "id": "window-9", "title": "Soprano", "isTitleCustom": true,
        "layout": {"leaf": {"_0": "pane-1"}}, "activePaneId": "pane-5",
        "depthLayers": [
          {"layout": {"leaf": {"_0": "pane-1"}}, "activePaneId": "pane-1", "isExpanded": true},
          {"parentPaneId": "pane-1", "isExpanded": true, "activePaneId": "pane-5",
           "layout": {"split": {"_0": {"direction": "horizontal", "splitPercentage": 40,
             "first": {"leaf": {"_0": "pane-3"}}, "second": {"leaf": {"_0": "pane-5"}}}}}},
          {"parentPaneId": "pane-5", "isExpanded": false, "activePaneId": "pane-7",
           "layout": {"leaf": {"_0": "pane-7"}}}
        ],
        "activeDepthLayerIndex": 1,
        "activeDepth": 1
      }],
      "activeWindowId": "window-9"
    }
    "#;
    let session: WorkspaceSession = serde_json::from_str(json).expect("decodes");
    let mut workspace = Workspace::new();

    workspace.restore_workspace(session);

    let window = workspace.window("window-9").expect("window");
    assert_eq!(window.title, "Soprano");
    assert_eq!(
        window
            .tabs()
            .iter()
            .map(|t| t.layout.as_ref().map(SplitNode::ordered_leaf_ids).unwrap_or_default())
            .collect::<Vec<_>>(),
        [vec!["pane-1".to_owned()], vec!["pane-3".into(), "pane-5".into()], vec!["pane-7".into()]]
    );
    assert_eq!(
        window.tabs().iter().map(|t| t.active_pane_id.as_str()).collect::<Vec<_>>(),
        ["pane-1", "pane-5", "pane-7"]
    );
    assert_eq!(window.active_tab_index(), 1);
    assert_eq!(workspace.active_pane_id(), "pane-5");
    assert_eq!(workspace.pane_count(), 4);

    let resaved = serde_json::to_string(&workspace.snapshot_workspace()).expect("encodes");
    assert!(!resaved.contains("depthLayers"));
    let decoded: WorkspaceSession = serde_json::from_str(&resaved).expect("decodes");
    let resaved_window = decoded.windows.and_then(|w| w.into_iter().next()).expect("window");
    assert!(resaved_window.depth_layers.is_none());
    assert_eq!(resaved_window.tabs.map(|t| t.len()), Some(3));
    assert_eq!(resaved_window.active_tab_index, Some(1));
}

#[test]
fn a_new_tab_can_hold_a_browser_or_a_markdown_reader_instead_of_a_terminal() {
    let mut workspace = Workspace::new();
    let root = workspace.active_pane_id().to_owned();
    let root_tab = active_tab_id(&workspace, &root);
    workspace.update_working_directory(&root, &root_tab, "/tmp/tab-project");

    let browser_tab = workspace.create_layout_tab_with(PaneType::Browser, None, None).expect("tab");
    let window = workspace.active_window().expect("window");
    assert_eq!(window.active_tab().id, browser_tab);
    assert_eq!(window.tabs().len(), 2);
    let pane = workspace.active_pane_id().to_owned();
    let tab = workspace.pane(&pane).and_then(|p| p.active_tab()).expect("tab");
    assert_eq!(tab.pane_type, PaneType::Browser);
    assert_eq!(tab.cwd.as_deref(), Some("/tmp/tab-project"));

    workspace
        .open_markdown_in_new_layout_tab(std::path::Path::new("/tmp/tab-project/README.md"))
        .expect("tab");
    assert_eq!(workspace.active_window().expect("window").tabs().len(), 3);
    let pane = workspace.active_pane_id().to_owned();
    assert!(workspace.pane(&pane).and_then(|p| p.active_tab()).expect("tab").is_markdown());
    assert_eq!(workspace.layout(), Some(&SplitNode::leaf(&pane)));
}
