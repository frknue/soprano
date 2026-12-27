//! Regression tests for the composer fixes of the Chat UI audit. Shares the fake agent and chat
//! helpers of `view_tests`.

use gpui::{Bounds, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point, px};
use serde_json::{Value, json};
use soprano_chat::{AgentChatConfigOption, ConfigOptionValue, PeerEvent};

use crate::composer::ComposerView;
use crate::composer_logic::ComposerPrimaryAction;
use crate::dictation::{Phase, RecorderEvent, tests::FakeRecorder};
#[allow(unused_imports)]
use crate::view_tests::*;
use crate::{AvailableChatAgent, ChatViewEvent, PopoverKind, TimelineRowContent};

fn composer(chat: &Chat, cx: &mut VisualTestContext) -> Entity<ComposerView> {
    cx.update(|_, cx| chat.view.read(cx).composer().clone())
}

/// Resizes the window and lets the composer take the width it is painted at.
fn resize(chat: &Chat, width: f32, cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(px(width), px(700.)));
    settle(cx);
    cx.update(|_, cx| chat.view.update(cx, |_, cx| cx.notify()));
    settle(cx);
}

/// A long provider-qualified model, a thinking level and a permission mode, as Claude Code
/// reports them.
fn send_long_settings(chat: &Chat, cx: &mut VisualTestContext) {
    chat.agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select",
         "currentValue": "anthropic/claude-opus-extended",
         "options": [{"value": "anthropic/claude-opus-extended", "name": "Claude Opus 5.5 Extended Context"},
                     {"value": "a/two", "name": "Two"}]},
        {"id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select",
         "currentValue": "low", "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
        {"id": "mode", "name": "Permissions", "category": "mode", "type": "select",
         "currentValue": "default", "options": [{"value": "default", "name": "Default"},
                                                {"value": "acceptEdits", "name": "Accept edits"}]},
    ]}));
    settle(cx);
}

/// Starts a turn, then the agent asks `properties` as one question set.
fn ask(chat: &Chat, properties: Value, cx: &mut VisualTestContext) -> Value {
    chat.type_text("Pick", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    let id = chat.agent.ask(
        "elicitation/create",
        json!({
            "sessionId": "new-session",
            "message": "How should I fix it?",
            "mode": "form",
            "requestedSchema": {"type": "object", "properties": properties},
        }),
    );
    settle(cx);
    id
}

fn two_questions() -> Value {
    json!({
        "q0": {"type": "string", "title": "Which approach?", "description": "Fix approach",
               "oneOf": [{"const": "Patch"}, {"const": "Rewrite"}]},
        "q1": {"type": "string", "title": "Run the tests?", "description": "Tests",
               "oneOf": [{"const": "Yes"}, {"const": "No"}]},
    })
}

fn inside(inner: Bounds<Pixels>, outer: Bounds<Pixels>) -> bool {
    inner.left() >= outer.left() && inner.right() <= outer.right()
}

#[gpui::test]
fn a_narrow_composer_keeps_the_answer_button_and_stop_inside_the_card_while_answering_a_question_set(
    cx: &mut TestAppContext,
) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 440.0, cx);
    send_long_settings(&chat, cx);
    ask(&chat, two_questions(), cx);
    chat.focus_composer(cx);
    // The first answer moves on to the second question: Previous, the pill, ring and Stop.
    cx.simulate_keystrokes("1");
    settle(cx);
    settle(cx);
    let index = composer(&chat, cx).read_with(cx, |c, _| c.draft().map(|(_, d)| d.index));
    assert_eq!(index, Some(1));
    let card = cx.debug_bounds("chat-composer-card").expect("card");
    let primary = cx.debug_bounds("composer-primary").expect("the round button is drawn");
    assert!(inside(primary, card), "Stop {primary:?} must stay inside the card {card:?}");
}

#[gpui::test]
fn a_digit_typed_while_the_conversation_has_the_keyboard_picks_the_question_option(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    let id = ask(
        &chat,
        json!({"q0": {"type": "string", "title": "Which approach?",
                      "oneOf": [{"const": "Patch"}, {"const": "Rewrite"}]}}),
        cx,
    );
    // The conversation takes the keyboard.
    cx.simulate_click(point(px(500.), px(200.)), Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("2");
    settle(cx);
    assert_eq!(chat.composer_text(cx), "");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(chat.agent.answer(&id), Some(Ok(json!({"action": "accept", "content": {"q0": "Rewrite"}}))));
}

#[gpui::test]
fn the_composer_forwards_typing_and_digits_from_the_conversation(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.type_forwarded("h", window, cx)));
    cx.run_until_parked();
    assert_eq!(chat.composer_text(cx), "h");
    let focused =
        cx.update(|window, cx| gpui::Focusable::focus_handle(composer.read(cx), cx).is_focused(window));
    assert!(focused, "the editor takes the keyboard");
}

#[gpui::test]
fn the_editor_text_lines_up_with_the_question_panel_text(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    chat.type_text("Check", cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let glyph = cx.update(|window, cx| {
        use gpui::EntityInputHandler as _;
        let editor = chat.view.read(cx).composer().read(cx).editor.clone();
        let input_bounds = editor.read(cx).input_bounds();
        editor.update(cx, |state, cx| state.bounds_for_range(0..1, input_bounds, window, cx))
    });
    let glyph = glyph.expect("the first character is laid out");
    let card = cx.debug_bounds("chat-composer-card").expect("card");
    let inset = f32::from(glyph.left() - card.left());
    // The panels start 16 px in; the card's 1 px border sits outside them.
    assert!((15.0..=18.0).contains(&inset), "typed text starts {inset} px into the card, not 16");
}

#[gpui::test]
fn a_narrow_composer_shows_a_placeholder_that_fits(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let placeholder = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let editor = chat.view.read(cx).composer().read(cx).editor.clone();
            editor.read(cx).presentation().placeholder().to_string()
        })
    };
    resize(&chat, 1000.0, cx);
    assert_eq!(placeholder(cx), "Ask anything, @ to mention files, / for commands");
    resize(&chat, 330.0, cx);
    assert_eq!(placeholder(cx), "Ask, @ files, / commands");
}

#[gpui::test]
fn refreshing_the_composer_does_not_reread_the_checkout_on_every_streamed_update(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let composer = composer(&chat, cx);
    let marked = crate::mentions::ComposerContextInfo {
        host: "Marked".into(),
        folder: "marked".into(),
        checkout_kind: None,
        branch: Some("marked".into()),
    };
    composer.update(cx, |c, _| c.context_info = marked.clone());
    cx.update(|window, cx| composer.update(cx, |c, cx| c.refresh(window, cx)));
    assert_eq!(composer.read_with(cx, |c, _| c.context_info.clone()), marked);
    // A machine change reads it again.
    composer.update(cx, |c, cx| c.set_machine_name(Some("box".into()), cx));
    assert_eq!(composer.read_with(cx, |c, _| c.context_info.host.clone()), "box");
}

#[gpui::test]
fn the_mention_menu_says_it_is_indexing_until_the_file_list_arrives(_cx: &mut TestAppContext) {
    use crate::composer_parts::mention_empty_text;
    assert_eq!(mention_empty_text("", true), "Indexing files…");
    assert_eq!(mention_empty_text("comp", true), "Indexing files…");
    assert_eq!(mention_empty_text("", false), "No files found in this folder.");
    assert_eq!(mention_empty_text("comp", false), "No files match “@comp”");
}

#[gpui::test]
fn option_return_adds_a_newline_instead_of_sending(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.type_text("one", cx);
    cx.simulate_keystrokes("alt-enter");
    cx.run_until_parked();
    chat.type_text("two", cx);
    settle(cx);
    assert_eq!(chat.composer_text(cx), "one\ntwo");
    assert!(chat.agent.sent_prompts().is_empty());
}

#[gpui::test]
fn undo_after_picking_a_mention_restores_the_typed_token_and_keeps_earlier_typing(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    composer(&chat, cx).update(cx, |c, cx| c.set_project_files(vec!["src/composer.rs".into()], cx));
    chat.type_text("Look at", cx);
    chat.type_text(" @comp", cx);
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(chat.composer_text(cx), "Look at @src/composer.rs ");
    cx.dispatch_action(gpui_component::input::Undo);
    cx.run_until_parked();
    assert_eq!(chat.composer_text(cx), "Look at @comp");
    cx.dispatch_action(gpui_component::input::Undo);
    cx.run_until_parked();
    let earlier = chat.composer_text(cx);
    assert!(earlier.len() < "Look at @comp".len(), "earlier typing is still undoable: {earlier:?}");
}

#[gpui::test]
fn a_long_question_header_keeps_the_count_and_dismiss_button_in_the_card(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 360.0, cx);
    let header = "They are only used by the analytics script, which nobody has opened since the spring.";
    ask(
        &chat,
        json!({
            "q0": {"type": "string", "title": "Keep the old exports?", "description": header,
                   "oneOf": [{"const": "Keep them"}, {"const": "Drop them"}]},
            "q1": {"type": "string", "title": "Run the tests?", "description": "Tests",
                   "oneOf": [{"const": "Yes"}, {"const": "No"}]},
        }),
        cx,
    );
    let card = cx.debug_bounds("chat-composer-card").expect("card");
    let end = cx.debug_bounds("composer-question-end").expect("count and dismiss");
    assert!(inside(end, card), "count and ✕ {end:?} must stay inside the card {card:?}");
}

#[gpui::test]
fn releasing_command_elsewhere_or_leaving_the_window_turns_steer_back_into_queue(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    chat.type_text("Build it", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    chat.type_text("and test", cx);
    let composer = composer(&chat, cx);
    let action = |cx: &mut VisualTestContext| cx.update(|_, cx| composer.read(cx).primary_action(cx));
    assert_eq!(action(cx), ComposerPrimaryAction::Queue);
    let command = if cfg!(target_os = "macos") {
        Modifiers::command()
    } else {
        Modifiers { control: true, shift: true, ..Modifiers::default() }
    };
    cx.simulate_modifiers_change(command);
    cx.run_until_parked();
    assert_eq!(action(cx), ComposerPrimaryAction::Steer);
    // ⌘-Tab away: the release happens in another app.
    cx.deactivate_window();
    cx.run_until_parked();
    assert_eq!(action(cx), ComposerPrimaryAction::Queue);
    // The chat around the composer reports ⌘ held while the conversation has the keyboard.
    composer.update(cx, |c, cx| c.set_alternate_held(true, cx));
    assert_eq!(action(cx), ComposerPrimaryAction::Steer);
}

#[gpui::test]
fn the_stop_button_glyph_uses_the_solid_foreground_token(cx: &mut TestAppContext) {
    use soprano_ui::ActiveSopranoTheme as _;
    cx.update(soprano_ui::init_for_tests);
    let theme = cx.update(|cx| cx.soprano_theme().clone());
    for stopping in [false, true] {
        let (_, _, glyph) =
            crate::composer_parts::primary_colors(ComposerPrimaryAction::Stop, stopping, &theme);
        assert_eq!(glyph, theme.solid_foreground);
    }
}

#[gpui::test]
fn the_model_picker_closes_when_the_agent_stops(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    cx.run_until_parked();
    assert!(composer.read_with(cx, |c, _| c.popover.is_some()));
    chat.agent.state().exited = true;
    chat.agent.sink().send(PeerEvent::Exit { status: 1, stderr: String::new() });
    settle(cx);
    assert!(!chat.view.read_with(cx, |v, _| v.session().borrow().is_running()));
    assert!(composer.read_with(cx, |c, _| c.popover.is_none()));
    let focused =
        cx.update(|window, cx| gpui::Focusable::focus_handle(composer.read(cx), cx).is_focused(window));
    assert!(focused, "the editor gets the keyboard back for Return to restart");
}

#[gpui::test]
fn a_very_narrow_composer_still_shows_a_clickable_model_chip(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 330.0, cx);
    let composer = composer(&chat, cx);
    assert_eq!(composer.read_with(cx, |c, _| c.chip_compaction()), 3, "the model chip loses its title");
    let chip = composer.read_with(cx, |c, _| c.anchors.model.get());
    assert!(chip.size.width >= px(28.), "the model chip shows its mark and chevron: {chip:?}");
    cx.simulate_click(chip.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(composer.read_with(cx, |c, _| c.popover.as_ref().map(|p| p.kind)), Some(PopoverKind::Model));
}

#[gpui::test]
fn a_narrow_pane_still_switches_the_permission_mode_from_its_shield(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    send_long_settings(&chat, cx);
    resize(&chat, 380.0, cx);
    let composer = composer(&chat, cx);
    assert_eq!(composer.read_with(cx, |c, _| c.chip_compaction()), 2);
    let shield = cx.debug_bounds("composer-permissions").expect("the shield stays");
    let card = cx.debug_bounds("chat-composer-card").expect("card");
    let primary = cx.debug_bounds("composer-primary").expect("the round button");
    assert!(inside(primary, card), "the round button {primary:?} stays inside the card {card:?}");
    cx.simulate_click(shield.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        composer.read_with(cx, |c, _| c.popover.as_ref().map(|p| p.kind)),
        Some(PopoverKind::Permissions)
    );
}

#[gpui::test]
fn the_slash_menu_empty_state_fits_a_narrow_composer(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 420.0, cx);
    chat.type_text("/", cx);
    cx.run_until_parked();
    let menu = cx.debug_bounds("composer-slash-menu").expect("the / menu");
    let empty = cx.debug_bounds("composer-slash-empty").expect("its empty state");
    assert!(inside(empty, menu), "the empty state {empty:?} must wrap inside the menu {menu:?}");
}

fn sample_available_agents() -> Vec<AvailableChatAgent> {
    vec![
        AvailableChatAgent {
            profile_id: "omp".into(),
            name: "omp".into(),
            model_option_id: Some("model".into()),
            models: vec![ConfigOptionValue {
                value: "anthropic/sonnet".into(),
                name: "Claude Sonnet".into(),
                detail: Some("anthropic".into()),
            }],
        },
        AvailableChatAgent {
            profile_id: "codex".into(),
            name: "Codex".into(),
            model_option_id: Some("model".into()),
            models: vec![ConfigOptionValue {
                value: "gpt-5".into(),
                name: "GPT-5".into(),
                detail: Some("openai".into()),
            }],
        },
        AvailableChatAgent {
            profile_id: "agy".into(),
            name: "Antigravity".into(),
            model_option_id: Some("model".into()),
            models: vec![ConfigOptionValue {
                value: "gemini-2.5-pro".into(),
                name: "Gemini 2.5 Pro".into(),
                detail: Some("google".into()),
            }],
        },
    ]
}

#[gpui::test]
fn a_stopped_chats_one_chip_opens_the_agent_picker_and_emits_switch_agent(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.update(|_, cx| {
        chat.view.update(cx, |v, cx| v.set_available_agents(sample_available_agents(), cx));
    });
    settle(cx);
    // Its settings can't change any more, so the chip offers the other agents.
    chat.agent.state().exited = true;
    chat.agent.sink().send(PeerEvent::Exit { status: 1, stderr: String::new() });
    settle(cx);

    let chip = cx.debug_bounds("composer-model").expect("the one chip");
    cx.simulate_click(chip.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        composer(&chat, cx).read_with(cx, |c, _| c.popover.as_ref().map(|p| p.kind)),
        Some(PopoverKind::Agent)
    );

    // Arrow down from omp (index 0) to Codex (index 1), press Enter.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(
        chat.events
            .borrow()
            .contains(&ChatViewEvent::SwitchAgent { profile_id: "codex".into(), model: None })
    );
}

#[gpui::test]
fn one_chip_stands_for_the_agent_and_its_model_and_switches_both(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    cx.update(|_, cx| {
        chat.view.update(cx, |v, cx| v.set_available_agents(sample_available_agents(), cx));
    });
    settle(cx);
    // Until the agent reports its models, its own chip is the way to another agent.
    assert!(cx.debug_bounds("composer-model").is_none());
    assert!(cx.debug_bounds("composer-agent").is_some());

    chat.start(cx);
    settle(cx);
    assert!(cx.debug_bounds("composer-agent").is_none(), "no second chip beside the model");
    let chip = cx.debug_bounds("composer-model").expect("the one chip");
    cx.simulate_click(chip.center(), Modifiers::none());
    cx.run_until_parked();
    let codex = cx.debug_bounds("composer-model-rail-codex").expect("the other agents are in its picker");
    cx.simulate_click(codex.center(), Modifiers::none());
    cx.run_until_parked();
    let model = cx.debug_bounds("composer-model-0").expect("Codex's models");
    cx.simulate_click(model.center(), Modifiers::none());
    cx.run_until_parked();
    let events = chat.events.borrow();
    assert!(
        events.iter().any(|e| matches!(e, ChatViewEvent::SwitchAgent { profile_id, model: Some(_) } if profile_id == "codex")),
        "{events:?}"
    );
}

#[gpui::test]
fn cross_agent_model_search_finds_other_agents_models_and_switches_in_one_pick(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.update(|_, cx| {
        chat.view.update(cx, |v, cx| v.set_available_agents(sample_available_agents(), cx));
    });
    settle(cx);

    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    cx.run_until_parked();
    let search = model_search(&composer, cx);
    cx.update(|window, cx| search.update(cx, |s, cx| s.set_value("gpt-5", window, cx)));
    cx.run_until_parked();

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(chat.events.borrow().contains(&ChatViewEvent::SwitchAgent {
        profile_id: "codex".into(),
        model: Some(("model".into(), "gpt-5".into())),
    }));
}

#[gpui::test]
fn swapping_session_mid_conversation_keeps_prior_turns_above_a_divider_and_hands_off_context(
    cx: &mut TestAppContext,
) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    chat.type_text("Explain the bug", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    chat.agent.send(json!({
        "sessionUpdate": "agent_message_chunk",
        "messageId": "m1",
        "content": {"type": "text", "text": "The cache missed on resize."},
    }));
    chat.agent.end_turn();
    settle(cx);

    // Draft text typed before switching must survive the swap.
    chat.type_text("Now write a fix", cx);
    let next_agent = FakeAgent::default();
    let next_session = session(&next_agent);
    cx.update(|window, cx| {
        chat.view.update(cx, |view, cx| {
            view.swap_session(next_session, "Codex", None, window, cx);
        });
    });
    settle(cx);

    let rows = cx.update(|_, cx| chat.view.read(cx).timeline().read(cx).rows().to_vec());
    assert!(
        rows.iter().any(
            |r| matches!(&r.content, TimelineRowContent::User(u) if u.message.text == "Explain the bug")
        ),
        "previous user turn stays visible"
    );
    assert!(
        rows.iter().any(
            |r| matches!(&r.content, TimelineRowContent::Notice { text } if text == "Switched to Codex")
        ),
        "handoff divider appears after archived turns: {rows:?}"
    );
    assert_eq!(
        composer(&chat, cx).read_with(cx, |c, cx| c.text(cx)),
        "Now write a fix",
        "composer draft survives agent switch"
    );

    // Sending the drafted message delivers the handoff preamble over the wire while keeping
    // the visible user bubble clean.
    cx.simulate_keystrokes("enter");
    settle(cx);
    let sent = next_agent.sent_prompts();
    assert_eq!(sent.len(), 1);
    let wire = sent[0].as_str();
    assert!(wire.contains("<conversation_handoff>"), "handoff preamble sent: {wire}");
    assert!(wire.contains("Explain the bug"), "prior prompt included: {wire}");
    assert!(wire.contains("The cache missed on resize."), "prior reply included: {wire}");
    assert!(wire.ends_with("Now write a fix"), "user message appended: {wire}");

    let rows_after = cx.update(|_, cx| chat.view.read(cx).timeline().read(cx).rows().to_vec());
    assert!(
        rows_after.iter().any(
            |r| matches!(&r.content, TimelineRowContent::User(u) if u.message.text == "Now write a fix")
        ),
        "visible bubble keeps only the user's message"
    );
}

#[gpui::test]
fn model_and_effort_share_one_chip_and_dropdown_with_effort_pane(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);

    let model_chip = cx.debug_bounds("composer-model").expect("combined model + effort chip");
    assert!(cx.debug_bounds("composer-traits").is_none(), "no separate effort chip when model is present");

    cx.simulate_click(model_chip.center(), Modifiers::none());
    cx.run_until_parked();
    let composer = composer(&chat, cx);
    assert_eq!(composer.read_with(cx, |c, _| c.popover.as_ref().map(|p| p.kind)), Some(PopoverKind::Model));
    assert!(cx.debug_bounds("composer-effort-pane").is_some(), "effort pane renders inside model dropdown");

    let high = cx.debug_bounds("composer-effort-1").expect("High effort row");
    cx.simulate_click(high.center(), Modifiers::none());
    settle(cx);

    let picked = chat.agent.state().requests.iter().any(|(method, params)| {
        method == "session/set_config_option" && params["configId"] == "thinking" && params["value"] == "high"
    });
    assert!(picked, "clicking effort row sends set_config_option");
    assert!(composer.read_with(cx, |c, _| c.popover.is_some()), "the picker stays open");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(composer.read_with(cx, |c, _| c.popover.is_none()), "Escape closes it");
    let focused =
        cx.update(|window, cx| gpui::Focusable::focus_handle(composer.read(cx), cx).is_focused(window));
    assert!(focused, "editor regains focus after Escape");
}

/// The open model picker's search field.
fn model_search(
    composer: &gpui::Entity<crate::ComposerView>,
    cx: &mut VisualTestContext,
) -> gpui::Entity<soprano_ui::InputState> {
    composer.read_with(cx, |c, cx| {
        let picker = c.popover.as_ref().and_then(|p| p.picker.as_ref()).expect("the model picker");
        picker.read(cx).search_input().clone()
    })
}

/// The effort column as painted, if it lists levels.
fn effort_level(cx: &mut VisualTestContext) -> Option<gpui::Bounds<gpui::Pixels>> {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds("composer-effort-pane").expect("the effort column is always there");
    cx.debug_bounds("composer-effort-1")
}

fn set_options(chat: &Chat) -> Vec<(Value, Value)> {
    let state = chat.agent.state();
    let set = state.requests.iter().filter(|(method, _)| method == "session/set_config_option");
    set.map(|(_, params)| (params["configId"].clone(), params["value"].clone())).collect()
}

#[gpui::test]
fn browsing_another_agent_in_model_picker_keeps_the_effort_levels_in_view(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    cx.update(|_, cx| {
        chat.view.update(cx, |v, cx| v.set_available_agents(sample_available_agents(), cx));
    });
    settle(cx);

    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    cx.run_until_parked();
    assert!(effort_level(cx).is_some());

    let codex_rail = cx.debug_bounds("composer-model-rail-codex").expect("codex rail button");
    cx.simulate_click(codex_rail.center(), Modifiers::none());
    cx.run_until_parked();
    assert!(effort_level(cx).is_some(), "the current model's levels stay");

    cx.simulate_input("gem");
    let search = model_search(&composer, cx);
    assert_eq!(search.read_with(cx, |s, _| s.value().to_string()), "gem", "typing still searches");
}

#[gpui::test]
fn the_model_picker_keeps_its_size_whatever_it_lists(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    let mut agents = sample_available_agents();
    agents[1].models = (0..40)
        .map(|n| ConfigOptionValue { value: format!("m{n}"), name: format!("Model {n}"), detail: None })
        .collect();
    agents[2].models.clear();
    cx.update(|_, cx| chat.view.update(cx, |v, cx| v.set_available_agents(agents, cx)));
    settle(cx);
    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    let picker = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.debug_bounds("composer-model-picker").expect("the picker")
    };
    let opened = picker(cx);
    for rail in ["composer-model-rail-codex", "composer-model-rail-agy"] {
        let button = cx.debug_bounds(rail).expect("rail button");
        cx.simulate_click(button.center(), Modifiers::none());
        assert_eq!(picker(cx), opened, "browsing {rail}");
    }
    cx.simulate_input("no such model");
    assert_eq!(picker(cx), opened, "an empty search");

    // A model without effort levels does not change it either.
    chat.agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "a/one",
         "options": [{"value": "a/one", "name": "One"}, {"value": "a/two", "name": "Two"}]},
    ]}));
    settle(cx);
    assert_eq!(picker(cx).size, opened.size, "no effort levels");
}

#[gpui::test]
fn picking_a_model_moves_the_keyboard_to_its_effort_levels(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    cx.run_until_parked();

    cx.simulate_keystrokes("down enter");
    settle(cx);
    assert_eq!(set_options(&chat), [(json!("model"), json!("a/two"))]);
    cx.simulate_keystrokes("down enter");
    settle(cx);
    assert_eq!(set_options(&chat)[1..], [(json!("thinking"), json!("high"))]);

    // ← returns to the models, → at the end of the search text goes back to the levels.
    cx.simulate_keystrokes("left");
    cx.simulate_input("one");
    cx.run_until_parked();
    let search = model_search(&composer, cx);
    assert_eq!(search.read_with(cx, |s, _| s.value().to_string()), "one");
    cx.simulate_keystrokes("right down enter");
    settle(cx);
    assert_eq!(set_options(&chat).len(), 3);
    assert_eq!(set_options(&chat)[2], (json!("thinking"), json!("high")));
}

#[gpui::test]
fn picking_another_agents_model_keeps_the_picker_open_on_its_effort_levels(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    cx.run_until_parked();

    // What the host does on `SwitchAgent`: the next session starts out with cached settings.
    let mut next_session = session(&FakeAgent::default());
    next_session.seed_config_options(AgentChatConfigOption::parse(Some(&json!([
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "a/one",
         "options": [{"value": "a/one", "name": "One"}, {"value": "a/two", "name": "Two"}]},
        {"id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select",
         "currentValue": "low", "options": [{"value": "low", "name": "Low"}, {"value": "max", "name": "Max"}]},
    ]))));
    let picked_model = Some(("model".to_owned(), "a/two".to_owned()));
    cx.update(|window, cx| {
        chat.view.update(cx, |view, cx| {
            view.swap_session(next_session, "Codex", picked_model, window, cx);
            let session = view.session();
            assert_eq!(session.borrow().config_options()[0].current_value, "a/two", "the pick shows at once");
        });
    });
    settle(cx);

    assert_eq!(composer.read_with(cx, |c, _| c.popover.as_ref().map(|p| p.kind)), Some(PopoverKind::Model));
    assert!(effort_level(cx).is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(composer.read_with(cx, |c, _| c.popover.is_none()), "the picker still has the keyboard");
}

#[gpui::test]
fn a_model_without_effort_levels_says_so_in_the_column(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    chat.agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": [
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "a/one",
         "options": [{"value": "a/one", "name": "One"}, {"value": "a/two", "name": "Two"}]},
    ]}));
    settle(cx);
    let composer = composer(&chat, cx);
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_popover(PopoverKind::Model, window, cx)));
    cx.run_until_parked();
    assert!(effort_level(cx).is_none());
}

#[gpui::test]
fn effort_only_agent_still_shows_standalone_effort_chip(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    chat.agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": [
        {"id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select",
         "currentValue": "low", "options": [{"value": "low", "name": "Low"}, {"value": "high", "name": "High"}]},
    ]}));
    settle(cx);

    assert!(cx.debug_bounds("composer-model").is_none());
    let traits_chip = cx.debug_bounds("composer-traits").expect("fallback effort chip");
    cx.simulate_click(traits_chip.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        composer(&chat, cx).read_with(cx, |c, _| c.popover.as_ref().map(|p| p.kind)),
        Some(PopoverKind::Traits)
    );
}

/// A started chat whose composer records with a fake.
fn open_dictating(cx: &mut TestAppContext) -> (Chat, std::rc::Rc<FakeRecorder>, &mut VisualTestContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    let recorder = std::rc::Rc::new(FakeRecorder::default());
    let composer = composer(&chat, cx);
    let start = recorder.start();
    cx.update(|_, cx| {
        composer.read(cx).dictation().clone().update(cx, |dictation, cx| dictation.set_recorder(start, cx))
    });
    settle(cx);
    (chat, recorder, cx)
}

fn click_microphone(cx: &mut VisualTestContext) {
    let button = cx.debug_bounds("composer-dictation").expect("the microphone");
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
}

fn dictation_phase(chat: &Chat, cx: &mut VisualTestContext) -> Phase {
    composer(chat, cx).read_with(cx, |c, cx| c.dictation().read(cx).phase.clone())
}

#[gpui::test]
fn without_the_voice_input_helper_there_is_no_microphone(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    resize(&chat, 1000.0, cx);
    assert!(cx.debug_bounds("composer-dictation").is_none());
}

#[gpui::test]
fn the_microphone_records_until_it_is_clicked_again_and_types_the_transcript(cx: &mut TestAppContext) {
    let (chat, recorder, cx) = open_dictating(cx);
    chat.type_text("Please", cx);
    click_microphone(cx);
    assert_eq!(dictation_phase(&chat, cx), Phase::Starting);
    recorder.send(RecorderEvent::Recording);
    recorder.send(RecorderEvent::Level(0.4));
    settle(cx);
    assert_eq!(dictation_phase(&chat, cx), Phase::Recording);
    let meter = cx.debug_bounds("composer-dictation-meter").expect("the level meter");
    let card = cx.debug_bounds("chat-composer-card").expect("card");
    assert!(inside(meter, card));

    click_microphone(cx);
    assert_eq!(*recorder.log.borrow(), ["start", "finish"]);
    recorder.send(RecorderEvent::Text("fix the redirect.".into()));
    settle(cx);
    assert_eq!(chat.composer_text(cx), "Please fix the redirect.");
    assert_eq!(dictation_phase(&chat, cx), Phase::Idle);
    assert!(chat.agent.sent_prompts().is_empty(), "it is not sent by itself");
}

#[gpui::test]
fn return_while_recording_sends_the_message_with_its_transcript(cx: &mut TestAppContext) {
    let (chat, recorder, cx) = open_dictating(cx);
    click_microphone(cx);
    recorder.send(RecorderEvent::Recording);
    settle(cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(chat.agent.sent_prompts().is_empty(), "the transcript is not there yet");
    recorder.send(RecorderEvent::Text("Run the tests.".into()));
    settle(cx);
    assert_eq!(chat.agent.sent_prompts(), ["session/prompt: Run the tests."]);
    assert_eq!(chat.composer_text(cx), "");
}

#[gpui::test]
fn escape_discards_a_recording_before_it_would_stop_the_turn(cx: &mut TestAppContext) {
    let (chat, recorder, cx) = open_dictating(cx);
    chat.type_text("Go", cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
    click_microphone(cx);
    recorder.send(RecorderEvent::Recording);
    settle(cx);
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert_eq!(dictation_phase(&chat, cx), Phase::Idle);
    assert_eq!(*recorder.log.borrow(), ["start", "drop"]);
    assert_eq!(chat.phase(cx), soprano_chat::ChatPhase::Working, "the turn goes on");
}

#[gpui::test]
fn a_recording_without_speech_or_with_a_failure_says_so_and_can_start_again(cx: &mut TestAppContext) {
    let (chat, recorder, cx) = open_dictating(cx);
    click_microphone(cx);
    recorder.send(RecorderEvent::Recording);
    settle(cx);
    click_microphone(cx);
    recorder.send(RecorderEvent::Text(" ".into()));
    settle(cx);
    assert_eq!(dictation_phase(&chat, cx), Phase::Failed("No speech heard".into()));
    cx.executor().advance_clock(std::time::Duration::from_secs(3));
    settle(cx);
    assert_eq!(dictation_phase(&chat, cx), Phase::Idle, "the note goes away");

    click_microphone(cx);
    recorder.send(RecorderEvent::Failed("Allow the microphone.".into()));
    settle(cx);
    assert_eq!(dictation_phase(&chat, cx), Phase::Failed("Allow the microphone.".into()));
    click_microphone(cx);
    recorder.events.borrow_mut().take();
    settle(cx);
    assert!(matches!(dictation_phase(&chat, cx), Phase::Failed(_)), "a helper that vanished is a failure");
}

#[gpui::test]
fn closing_the_chat_discards_its_recording(cx: &mut TestAppContext) {
    let (chat, recorder, cx) = open_dictating(cx);
    click_microphone(cx);
    recorder.send(RecorderEvent::Recording);
    settle(cx);
    cx.update(|_, cx| chat.view.update(cx, |view, cx| view.close(cx)));
    assert_eq!(*recorder.log.borrow(), ["start", "drop"]);
}
