//! Regression tests for the panels fixes of the Chat UI audit. Shares the fake agent and chat
//! helpers of `view_tests`.

use std::time::Duration;

use gpui::{
    AppContext as _, Focusable as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, point, px,
};
use serde_json::json;
use soprano_chat::ChatPhase;
use soprano_types::SubagentState;

use crate::ChatViewEvent;
use crate::view_tests::*;

/// Lays the chat out at `width` × 700: the composer takes the painted width on its next render.
fn resize(chat: &Chat, width: f32, cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(px(width), px(700.)));
    settle(cx);
    cx.update(|_, cx| chat.view.update(cx, |_, cx| cx.notify()));
    settle(cx);
}

/// Sends `text` and lets the agent answer and end its turn.
fn exchange(chat: &Chat, text: &str, reply: &str, cx: &mut VisualTestContext) {
    chat.type_text(text, cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    chat.agent.send(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": reply}
    }));
    chat.agent.end_turn();
    settle(cx);
}

fn find_summary(chat: &Chat, cx: &mut VisualTestContext) -> (usize, usize) {
    cx.update(|_, cx| chat.view.read(cx).timeline().read(cx).find_summary())
}

fn find_query(chat: &Chat, cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| chat.view.read(cx).find_input().read(cx).value().to_string())
}

fn is_find_open(chat: &Chat, cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| chat.view.read(cx).is_find_open())
}

/// ⌘ + `key` (⇧⌘ with `shift`) as this platform types it: Ctrl+Shift (+Alt) off the Mac.
fn command_chord(key: &str, shift: bool) -> String {
    match (cfg!(target_os = "macos"), shift) {
        (true, false) => format!("cmd-{key}"),
        (true, true) => format!("cmd-shift-{key}"),
        (false, false) => format!("ctrl-shift-{key}"),
        (false, true) => format!("ctrl-shift-alt-{key}"),
    }
}

fn click_once(position: gpui::Point<gpui::Pixels>, click_count: usize, cx: &mut VisualTestContext) {
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count,
    });
    cx.run_until_parked();
}

#[gpui::test]
fn clicking_the_gutter_beside_the_composer_keeps_typing_in_the_composer(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000., cx);
    chat.type_text("hi", cx);

    let card = cx.debug_bounds("chat-composer-card").expect("composer card");
    assert!(card.left() > px(40.), "a wide pane leaves a gutter beside the composer");
    cx.simulate_click(point(card.left() - px(20.), card.center().y), Modifiers::none());
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| chat.view.read(cx).root_is_focused(window)), "the root never takes it");
    cx.simulate_keystrokes("x");
    assert_eq!(chat.composer_text(cx), "hix");

    // Should the chat itself hold the keyboard, typing still lands in the composer.
    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.focus_root(window, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("y");
    assert_eq!(chat.composer_text(cx), "hixy");
}

#[gpui::test]
fn full_width_chat_expands_composer_to_the_pane_gutters_and_restores_default_cap(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1200., cx);

    let default_card = cx.debug_bounds("chat-composer-card").expect("composer card");
    assert!(
        (f32::from(default_card.size.width) - crate::timeline_view::CHAT_MAX_WIDTH).abs() < 1.0,
        "default width caps at CHAT_MAX_WIDTH: {default_card:?}"
    );

    cx.update(|_, cx| soprano_ui::SopranoTheme::set_chat_full_width(true, cx));
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    let full_card = cx.debug_bounds("chat-composer-card").expect("full-width composer card");
    let expected_full = 1200.0 - crate::timeline_view::GUTTER * 2.0;
    assert!(
        (f32::from(full_card.size.width) - expected_full).abs() < 1.0,
        "full width spans pane minus gutters ({expected_full}): {full_card:?}"
    );

    cx.update(|_, cx| soprano_ui::SopranoTheme::set_chat_full_width(false, cx));
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    let restored_card = cx.debug_bounds("chat-composer-card").expect("restored composer card");
    assert!(
        (f32::from(restored_card.size.width) - crate::timeline_view::CHAT_MAX_WIDTH).abs() < 1.0,
        "turning full width off restores CHAT_MAX_WIDTH: {restored_card:?}"
    );
}

#[gpui::test]
fn escape_on_the_focused_chat_root_stops_the_running_turn(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.type_text("Refactor", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(chat.phase(cx), ChatPhase::Working);

    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.focus_root(window, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    settle(cx);
    let cancels: Vec<String> = chat.agent.state().notifications.iter().map(|n| n.0.clone()).collect();
    assert_eq!(cancels, ["session/cancel"]);
}

#[gpui::test]
fn escape_in_the_composer_closes_the_find_bar_before_it_stops_the_turn(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.type_text("Refactor", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(chat.phase(cx), ChatPhase::Working);

    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.open_find(window, cx)));
    cx.simulate_input("Refactor");
    settle(cx);
    chat.focus_composer(cx);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!is_find_open(&chat, cx), "the first Escape closes find");
    assert!(chat.agent.state().notifications.is_empty(), "the turn keeps running");

    cx.simulate_keystrokes("escape");
    settle(cx);
    let cancels: Vec<String> = chat.agent.state().notifications.iter().map(|n| n.0.clone()).collect();
    assert_eq!(cancels, ["session/cancel"], "the second Escape stops the turn");
}

#[gpui::test]
fn escape_closes_an_open_composer_popover_before_the_find_bar(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.open_find(window, cx)));
    settle(cx);
    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    cx.update(|window, cx| {
        composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Traits, window, cx))
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(composer.read_with(cx, |c, _| c.popover.is_none()), "Escape closes the popover first");
    assert!(is_find_open(&chat, cx), "find stays open under it");
}

#[gpui::test]
fn command_f_g_and_shift_command_g_drive_find_in_chat_on_every_platform(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    exchange(&chat, "needle one", "Looking.", cx);
    exchange(&chat, "needle two", "Done.", cx);

    chat.focus_composer(cx);
    cx.simulate_keystrokes(&command_chord("f", false));
    settle(cx);
    assert!(is_find_open(&chat, cx), "⌘F opens find from the composer");
    cx.simulate_input("needle");
    settle(cx);
    let (first, total) = find_summary(&chat, cx);
    assert_eq!(total, 2);

    cx.simulate_keystrokes(&command_chord("g", false));
    settle(cx);
    let (next, _) = find_summary(&chat, cx);
    assert_eq!(next, first % total + 1, "⌘G steps forward");

    cx.simulate_keystrokes(&command_chord("g", true));
    settle(cx);
    assert_eq!(find_summary(&chat, cx).0, first, "⇧⌘G steps back");
}

#[gpui::test]
fn reopening_find_in_chat_selects_the_previous_query_so_typing_replaces_it(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.open_find(window, cx)));
    cx.simulate_input("redirect");
    settle(cx);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert!(!is_find_open(&chat, cx));

    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.open_find(window, cx)));
    settle(cx);
    assert_eq!(find_query(&chat, cx), "redirect", "the previous query comes back");
    cx.simulate_input("login");
    settle(cx);
    assert_eq!(find_query(&chat, cx), "login");
}

#[gpui::test]
fn the_find_bar_fits_inside_a_narrow_chat_pane(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 300., cx);
    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.open_find(window, cx)));
    settle(cx);
    let bar = cx.debug_bounds("agent-chat-find-bar").expect("find bar");
    assert!(bar.left() >= px(0.) && bar.right() <= px(300.), "find bar {bar:?} spills out of the pane");
    let close = cx.debug_bounds("chat-find-close");
    if let Some(close) = close {
        assert!(close.right() <= px(300.));
    }

    // A wide pane keeps the full 310.
    resize(&chat, 900., cx);
    let bar = cx.debug_bounds("agent-chat-find-bar").expect("find bar");
    assert_eq!(bar.size.width, cx.update(|_, cx| soprano_ui::ActiveSopranoTheme::soprano_theme(cx).z(310.)));
}

#[gpui::test]
fn hovering_a_popover_row_moves_the_single_highlight_so_return_picks_it(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    cx.update(|window, cx| {
        composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Traits, window, cx))
    });
    settle(cx);
    let highlighted = |cx: &mut VisualTestContext| {
        composer.read_with(cx, |c, _| c.popover.as_ref().and_then(|p| p.highlighted))
    };
    assert_eq!(highlighted(cx), Some(0), "the menu starts on the current level, Low");

    let high = cx.debug_bounds("composer-option-value-1").expect("High row");
    cx.simulate_mouse_move(high.center(), None, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(highlighted(cx), Some(1), "the pointer moves the highlight");

    cx.simulate_keystrokes("enter");
    settle(cx);
    let picked = chat.agent.state().requests.iter().any(|(method, params)| {
        method == "session/set_config_option" && params["configId"] == "thinking" && params["value"] == "high"
    });
    assert!(picked, "Return picks the row under the pointer");
}

#[gpui::test]
fn an_option_menu_with_many_values_caps_its_height_and_scrolls_to_the_highlight(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let levels: Vec<_> = (0..30)
        .map(|i| json!({"value": format!("l{i}"), "name": format!("Level {i}"), "description": "A level"}))
        .collect();
    chat.agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": [
        {"id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select",
         "currentValue": "l0", "options": levels},
    ]}));
    settle(cx);
    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    cx.update(|window, cx| {
        composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Traits, window, cx))
    });
    settle(cx);

    let list = cx.debug_bounds("composer-option-list").expect("option list");
    let cap = cx.update(|_, cx| soprano_ui::ActiveSopranoTheme::soprano_theme(cx).cz(400.));
    assert!(list.size.height <= cap, "the list is capped at 400: {list:?}");

    for _ in 0..29 {
        cx.simulate_keystrokes("down");
    }
    settle(cx);
    let last = cx.debug_bounds("composer-option-value-29").expect("last row");
    assert!(
        last.bottom() <= list.bottom() + px(1.) && last.top() >= list.top() - px(1.),
        "↓ keeps it in view"
    );
}

#[gpui::test]
fn a_slow_double_click_on_a_subagent_row_opens_it_without_leaving_its_steps_expanded(
    cx: &mut TestAppContext,
) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.set_subagents(
        vec![
            subagent("a", SubagentState::Running, &["Read a.rs"]),
            subagent("b", SubagentState::Running, &[]),
        ],
        cx,
    );
    let row = cx.debug_bounds("subagent-row-a").expect("row");
    click_once(row.center(), 1, cx);
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    let expanded = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| chat.view.read(cx).subagents().read(cx).is_expanded("a"))
    };
    assert!(expanded(cx), "the first click's toggle already fired");

    let row = cx.debug_bounds("subagent-row-a").expect("row");
    click_once(row.center(), 2, cx);
    settle(cx);
    assert_eq!(cx.update(|_, cx| chat.view.read(cx).open_subagent_id().map(str::to_owned)), Some("a".into()));
    assert!(!expanded(cx), "the double-click undid its first click's toggle");
}

#[gpui::test]
fn a_long_subagent_name_in_a_narrow_chat_truncates_and_keeps_the_chevron_visible(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 420., cx);
    let mut long = subagent("a", SubagentState::Running, &["Read a.rs"]);
    long.name = "Investigate how the redirect handler drops the query string on login".into();
    long.agent_type = Some("general-purpose".into());
    chat.set_subagents(vec![long], cx);

    let row = cx.debug_bounds("subagent-row-a").expect("row");
    let toggle = cx.debug_bounds("subagent-toggle-a").expect("chevron");
    assert!(toggle.right() <= row.right(), "chevron {toggle:?} is pushed out of the row {row:?}");
    assert!(toggle.size.width > px(0.));
}

/// ⌘ as this platform holds it: Ctrl+Shift off the Mac.
fn command_modifiers() -> Modifiers {
    if cfg!(target_os = "macos") {
        Modifiers::command()
    } else {
        Modifiers { control: true, shift: true, ..Modifiers::none() }
    }
}

#[gpui::test]
fn holding_command_while_the_conversation_has_the_keyboard_shows_the_steer_icon(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    cx.update(|window, cx| {
        let conversation = chat.view.read(cx).timeline().focus_handle(cx);
        window.focus(&conversation, cx);
    });
    cx.run_until_parked();

    cx.simulate_modifiers_change(command_modifiers());
    cx.run_until_parked();
    assert!(composer.read_with(cx, |c, _| c.alternate_held()), "⌘ held in the conversation shows steer");

    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
    assert!(!composer.read_with(cx, |c, _| c.alternate_held()), "releasing it shows queue again");
}

#[gpui::test]
fn the_open_find_bar_keeps_the_conversation_below_it_and_closing_it_gives_the_space_back(
    cx: &mut TestAppContext,
) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    exchange(&chat, "needle", "Found.", cx);
    let top_inset =
        |cx: &mut VisualTestContext| cx.update(|_, cx| chat.view.read(cx).timeline().read(cx).top_inset());
    assert_eq!(top_inset(cx), 0.0);

    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.open_find(window, cx)));
    settle(cx);
    let bar = cx.debug_bounds("agent-chat-find-bar").expect("find bar");
    assert!(top_inset(cx) > 0.0, "the conversation starts below the bar");
    assert!(px(top_inset(cx)) >= bar.bottom() - bar.top(), "the inset is at least the bar's height");

    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.close_find(window, cx)));
    settle(cx);
    assert_eq!(top_inset(cx), 0.0, "a closed bar leaves no gap");
}

#[gpui::test]
fn an_open_model_picker_or_menu_tells_the_host_to_leave_the_keys_to_the_chat(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let captures = |cx: &mut VisualTestContext| cx.update(|_, cx| chat.view.read(cx).captures_keys(cx));
    assert!(!captures(cx));

    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    cx.update(|window, cx| {
        composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Model, window, cx))
    });
    cx.run_until_parked();
    assert!(captures(cx), "the model picker keeps ⌘1–⌘9");

    cx.simulate_keystrokes(&command_chord("2", false));
    settle(cx);
    let set_model =
        chat.agent.state().requests.iter().any(|(method, params)| {
            method == "session/set_config_option" && params["value"] == json!("a/two")
        });
    assert!(set_model, "⌘2 picks the second model");
    assert!(captures(cx), "the picker stays open for the model's effort level");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!captures(cx), "Escape closes it");

    chat.focus_composer(cx);
    chat.type_text("/", cx);
    settle(cx);
    assert!(captures(cx), "the slash menu takes the keys too");
}

#[gpui::test]
fn a_running_branch_checkout_keeps_the_switcher_through_escape_the_chip_and_other_popovers(
    cx: &mut TestAppContext,
) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    let switcher = cx.update(|window, cx| {
        let list = soprano_git::BranchList {
            current_branch: Some("main".into()),
            changed_files: 0,
            branches: Vec::new(),
        };
        let switcher = cx.new(|cx| {
            crate::BranchSwitcher::with_branches(
                "/work/repo".into(),
                Default::default(),
                true,
                list,
                window,
                cx,
            )
        });
        let held = switcher.clone();
        composer.update(cx, |c, _| c.branch_switcher = Some((held, gpui::Subscription::new(|| {}))));
        switcher
    });
    switcher.update(cx, |s, _| s.set_switching(Some("feat/a".into())));
    let open = |cx: &mut VisualTestContext| composer.read_with(cx, |c, _| c.branch_switcher.is_some());

    assert!(composer.update_in(cx, |c, window, cx| c.escape(window, cx)), "Escape is taken");
    assert!(open(cx), "Escape keeps a running checkout's switcher");
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_branch_switcher(window, cx)));
    assert!(open(cx), "the branch chip keeps it too");
    cx.update(|window, cx| {
        composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Model, window, cx))
    });
    assert!(open(cx), "and another popover does not replace it");
    assert!(composer.read_with(cx, |c, _| c.popover.is_none()));

    switcher.update(cx, |s, _| s.set_switching(None));
    assert!(composer.update_in(cx, |c, window, cx| c.escape(window, cx)));
    assert!(!open(cx), "once git answered, Escape closes it");
}

/// The bounds `selector` was painted at after a fresh draw.
fn painted(selector: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} not drawn"))
}

/// Asks for an approval with Approve, Decline and a further option behind "⋯".
fn ask_permission(chat: &Chat) -> serde_json::Value {
    chat.agent.ask(
        "session/request_permission",
        json!({
            "sessionId": "new-session",
            "toolCall": {"toolCallId": "t1", "title": "rm -rf build", "kind": "execute", "rawInput": {"command": "rm -rf build"}},
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "allow_always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
            ],
        }),
    )
}

#[gpui::test]
fn chat_zoom_scales_buttons_keycaps_and_status_pills_inside_the_chat(cx: &mut TestAppContext) {
    use soprano_ui::SopranoTheme;
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000., cx);
    chat.set_subagents(vec![subagent("a", SubagentState::Running, &[])], cx);
    chat.type_text("Clean up", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    ask_permission(&chat);
    settle(cx);
    let selectors = ["composer-decline", "composer-approve", "composer-approval-more", "subagent-pill-a"];
    let at_one: Vec<_> = selectors.iter().map(|s| painted(s, cx).size).collect();

    cx.update(|_, cx| SopranoTheme::set_chat_zoom(2.0, cx));
    settle(cx);
    for (selector, before) in selectors.iter().zip(at_one) {
        let after = painted(selector, cx).size;
        assert!(
            after.height >= before.height * 1.9 && after.width > before.width * 1.5,
            "{selector} did not grow with the chat zoom: {before:?} -> {after:?}"
        );
    }

    // So does the model picker's search field.
    let composer = cx.update(|_, cx| chat.view.read(cx).composer().clone());
    let search = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Model, window, cx))
        });
        settle(cx);
        let height = painted("composer-model-search", cx).size.height;
        cx.update(|window, cx| {
            composer.update(cx, |c, cx| c.toggle_popover(crate::PopoverKind::Model, window, cx))
        });
        settle(cx);
        height
    };
    let zoomed = search(cx);
    cx.update(|_, cx| SopranoTheme::set_chat_zoom(1.0, cx));
    settle(cx);
    let normal = search(cx);
    assert!(
        zoomed >= normal * 1.9,
        "the model search did not grow with the chat zoom: {normal:?} -> {zoomed:?}"
    );

    // A question's 1–9 keycaps grow with it too.
    chat.type_text("Do it differently", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    chat.agent.ask(
        "elicitation/create",
        json!({
            "sessionId": "new-session",
            "message": "How should I fix it?",
            "mode": "form",
            "requestedSchema": {"type": "object", "properties": {
                "q0": {"type": "string", "title": "Which approach?",
                       "oneOf": [{"const": "Patch"}, {"const": "Rewrite"}]},
            }},
        }),
    );
    settle(cx);
    let key = painted("composer-question-key-0", cx).size.height;
    cx.update(|_, cx| SopranoTheme::set_chat_zoom(2.0, cx));
    settle(cx);
    let zoomed = painted("composer-question-key-0", cx).size.height;
    assert!(
        zoomed >= key * 1.9,
        "the question keycap did not grow with the chat zoom: {key:?} -> {zoomed:?}"
    );
}

#[gpui::test]
fn a_dashboard_reply_to_a_chat_waiting_on_an_approval_declines_it_and_steers_the_agent(
    cx: &mut TestAppContext,
) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.type_text("Clean up", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    let id = ask_permission(&chat);
    settle(cx);

    // The Agent Dashboard and a phone reply through `submit_prompt`.
    let sent = cx.update(|window, cx| {
        chat.view.update(cx, |view, cx| view.submit_prompt("no, use the other file", window, cx))
    });
    settle(cx);
    assert!(sent);
    assert_eq!(
        chat.agent.answer(&id),
        Some(Ok(json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}})))
    );
    assert!(chat.agent.sent_prompts().contains(&"_session/steering: no, use the other file".to_owned()));
    assert!(chat.queued(cx).is_empty(), "the reply does not wait in the queue");
}

#[gpui::test]
fn double_control_c_shows_a_return_hint_and_requests_return_to_terminal(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.focus_composer(cx);
    cx.run_until_parked();

    let return_count = || {
        chat.events.borrow().iter().filter(|e| matches!(e, ChatViewEvent::ReturnToTerminalRequested)).count()
    };
    let armed = |cx: &mut VisualTestContext| cx.update(|_, cx| chat.view.read(cx).is_return_armed());

    // First Ctrl+C arms and shows the hint without returning yet.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(armed(cx));
    assert!(cx.debug_bounds("agent-chat-return-hint").is_some(), "return hint pill should be painted");
    assert_eq!(return_count(), 0);

    // Key repeat while holding Ctrl+C must not trigger the return.
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: gpui::Keystroke::parse("ctrl-c").expect("ctrl-c"),
        is_held: true,
        prefer_character_input: false,
    });
    cx.run_until_parked();
    assert!(armed(cx));
    assert_eq!(return_count(), 0);

    // Second Ctrl+C within the window disarms and requests returning to a plain terminal.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(!armed(cx));
    assert!(cx.debug_bounds("agent-chat-return-hint").is_none());
    assert_eq!(return_count(), 1);

    // Works when focus is on the chat root (outside the composer) too.
    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.focus_root(window, cx)));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(armed(cx));
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(!armed(cx));
    assert_eq!(return_count(), 2);
}

#[gpui::test]
fn another_key_or_the_timeout_disarms_control_c_return_to_terminal(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.focus_composer(cx);
    cx.run_until_parked();

    let return_count = || {
        chat.events.borrow().iter().filter(|e| matches!(e, ChatViewEvent::ReturnToTerminalRequested)).count()
    };
    let armed = |cx: &mut VisualTestContext| cx.update(|_, cx| chat.view.read(cx).is_return_armed());

    // Typing another key disarms immediately and still reaches the composer.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(armed(cx));
    cx.simulate_keystrokes("a");
    cx.run_until_parked();
    assert!(!armed(cx));
    assert_eq!(chat.composer_text(cx), "a");
    assert_eq!(return_count(), 0);

    // After disarming, a single Ctrl+C only re-arms.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(armed(cx));
    assert_eq!(return_count(), 0);

    // Letting the window expire disarms automatically.
    cx.executor().advance_clock(crate::chat_view::RETURN_TO_TERMINAL_WINDOW + Duration::from_millis(50));
    cx.run_until_parked();
    assert!(!armed(cx));
    assert!(cx.debug_bounds("agent-chat-return-hint").is_none());
    assert_eq!(return_count(), 0);

    // A fresh Ctrl+C after timeout only arms, does not return.
    cx.simulate_keystrokes("ctrl-c");
    cx.run_until_parked();
    assert!(armed(cx));
    assert_eq!(return_count(), 0);
}
