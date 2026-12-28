//! Going back to a message, editing queued ones, quoting, comments on lines and usage limits
//! in a chat tab. Shares the fake agent and chat helpers of `view_tests`.

use gpui::{Bounds, Entity, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px};
use serde_json::json;
use soprano_chat::ChatPhase;
use soprano_editor::LineComment;

use crate::chat_view::LIMIT_CHECK_INTERVAL;
use crate::composer::ComposerView;
use crate::notes::NoteSubject;
use crate::rows::TimelineRowContent;
use crate::timeline_view::TimelineView;
use crate::view_tests::*;

fn send(chat: &Chat, text: &str, cx: &mut VisualTestContext) {
    chat.type_text(text, cx);
    cx.simulate_keystrokes("enter");
    settle(cx);
}

/// A finished turn the agent can go back to, as `prompt_id`.
fn turn(chat: &Chat, prompt: &str, prompt_id: &str, reply: &str, cx: &mut VisualTestContext) {
    send(chat, prompt, cx);
    chat.agent.extension("_session/prompt_id", json!({"promptId": prompt_id}));
    chat.agent
        .send(json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply}}));
    settle(cx);
    chat.agent.end_turn();
    settle(cx);
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    draw(cx);
    cx.debug_bounds(selector)
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let at = drawn(selector, cx).unwrap_or_else(|| panic!("no {selector} drawn")).center();
    cx.simulate_click(at, Modifiers::none());
    settle(cx);
}

fn timeline(chat: &Chat, cx: &mut VisualTestContext) -> Entity<TimelineView> {
    cx.update(|_, cx| chat.view.read(cx).timeline().clone())
}

fn composer(chat: &Chat, cx: &mut VisualTestContext) -> Entity<ComposerView> {
    cx.update(|_, cx| chat.view.read(cx).composer().clone())
}

fn turn_ids(chat: &Chat, cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        chat.view.read(cx).session().borrow().thread().turns.iter().map(|turn| turn.id.clone()).collect()
    })
}

fn prompts_shown(chat: &Chat, cx: &mut VisualTestContext) -> Vec<String> {
    chat.rows(cx)
        .into_iter()
        .filter_map(|row| match row {
            TimelineRowContent::User(model) => Some(model.message.text),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn editing_from_a_message_goes_back_to_it_and_keeps_the_draft_behind_it(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    turn(&chat, "First", "p1", "One", cx);
    turn(&chat, "Second", "p2", "Two", cx);
    chat.type_text("My draft", cx);
    let ids = turn_ids(&chat, cx);
    let view = timeline(&chat, cx);
    view.update_in(cx, |view, window, cx| {
        view.show_rewind_menu(point(px(100.), px(100.)), &ids[1], window, cx)
    });
    // The first choice keeps the files.
    cx.simulate_keystrokes("down enter");
    settle(cx);
    let request = chat.agent.state().requests.iter().find(|r| r.0 == "_session/rewind").cloned();
    let (_, params) = request.expect("the agent was asked to go back");
    assert_eq!(params["promptIds"], json!(["p2"]));
    assert_eq!(params["restoreFiles"], json!(false));
    assert_eq!(prompts_shown(&chat, cx), ["First"]);
    assert_eq!(chat.composer_text(cx), "Second\n\nMy draft");

    view.update_in(cx, |view, window, cx| {
        view.show_rewind_menu(point(px(100.), px(100.)), &ids[0], window, cx)
    });
    cx.simulate_keystrokes("down down enter");
    settle(cx);
    let last = chat.agent.state().requests.last().cloned().expect("a request");
    assert_eq!((last.0.as_str(), &last.1["restoreFiles"]), ("_session/rewind", &json!(true)));
    assert!(prompts_shown(&chat, cx).is_empty());
}

#[gpui::test]
fn a_running_turn_and_an_agent_without_support_offer_no_edit_from_here(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    turn(&chat, "First", "p1", "One", cx);
    // Sent, but the agent never named it.
    send(&chat, "Second", cx);
    let ids = turn_ids(&chat, cx);
    let view = timeline(&chat, cx);
    view.read_with(cx, |view, _| assert!(view.rewind_support(&ids[0]).is_none(), "a turn runs"));
    chat.agent.end_turn();
    settle(cx);
    view.read_with(cx, |view, _| {
        assert!(view.rewind_support(&ids[0]).is_some());
        assert!(view.rewind_support(&ids[1]).is_none(), "the agent did not name this message");
    });
}

fn queued_id(chat: &Chat, index: usize, cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| chat.view.read(cx).session().borrow().queued_messages()[index].id.clone())
}

fn edit_queued(chat: &Chat, index: usize, cx: &mut VisualTestContext) {
    let id = queued_id(chat, index, cx);
    composer(chat, cx).update_in(cx, |composer, window, cx| composer.edit_queued(&id, window, cx));
    settle(cx);
}

#[gpui::test]
fn return_saves_an_edited_queued_message_in_its_place_and_brings_the_draft_back(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    for text in ["Work", "Later", "Last"] {
        send(&chat, text, cx);
    }
    chat.type_text("My draft", cx);
    edit_queued(&chat, 0, cx);
    assert_eq!(chat.composer_text(cx), "Later");
    assert!(drawn("composer-queued-edit", cx).is_some());
    cx.simulate_input(", but better");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(chat.queued(cx), ["Later, but better", "Last"]);
    assert_eq!(chat.composer_text(cx), "My draft");
    assert!(drawn("composer-queued-edit", cx).is_none());
}

#[gpui::test]
fn escape_leaves_the_queued_message_as_it_was_before_it_would_stop_the_turn(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    send(&chat, "Work", cx);
    send(&chat, "Later", cx);
    edit_queued(&chat, 0, cx);
    cx.simulate_input(" on");
    cx.simulate_keystrokes("escape");
    settle(cx);
    assert_eq!(chat.queued(cx), ["Later"]);
    assert_eq!(chat.composer_text(cx), "");
    assert_eq!(chat.phase(cx), ChatPhase::Working);
}

#[gpui::test]
fn the_queue_waits_for_the_edit_and_goes_on_after_it(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    send(&chat, "Work", cx);
    send(&chat, "Later", cx);
    edit_queued(&chat, 0, cx);
    chat.agent.end_turn();
    settle(cx);
    assert_eq!(chat.queued(cx), ["Later"], "the message is not sent while it is edited");
    cx.simulate_input("!");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert!(chat.queued(cx).is_empty());
    assert_eq!(chat.agent.sent_prompts().last().map(String::as_str), Some("session/prompt: Later!"));
}

#[gpui::test]
fn an_edited_message_whose_session_goes_away_stays_in_the_composer(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    send(&chat, "Work", cx);
    send(&chat, "Later", cx);
    chat.type_text("My draft", cx);
    edit_queued(&chat, 0, cx);
    cx.simulate_input("!");
    let id = queued_id(&chat, 0, cx);
    cx.update(|_, cx| chat.view.read(cx).session().borrow_mut().remove_queued_prompt(&id));
    settle(cx);
    assert_eq!(chat.composer_text(cx), "Later!\n\nMy draft");
}

#[gpui::test]
fn selected_text_is_quoted_with_a_comment_into_the_message(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    // Narrow enough for the lane to fill the chat.
    cx.simulate_resize(gpui::size(px(600.), px(700.)));
    turn(&chat, "Question", "p1", "The answer is forty two", cx);
    draw(cx);
    let view = timeline(&chat, cx);
    let row = view.read_with(cx, |view, _| {
        let index = view.rows().iter().position(|r| matches!(r.content, TimelineRowContent::Assistant(_)));
        view.list.bounds_for_item(index.expect("the answer")).expect("laid out")
    });
    // Across the answer's only line.
    let y = row.top() + px(16.0 + 14.0);
    cx.simulate_mouse_down(point(row.left() + px(21.), y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(row.right() - px(30.), y), Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(point(row.right() - px(30.), y), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    click("timeline-quote", cx);
    let quote = composer(&chat, cx).read_with(cx, |composer, _| composer.notes()[0].subject.clone());
    let NoteSubject::Quote(quote) = quote else { panic!("no quote") };
    assert!(quote.ends_with("answer is forty two"), "{quote:?}");
    assert!(drawn("timeline-quote", cx).is_none(), "the pill is gone");

    // The comment has the keyboard; Return goes on to the message.
    cx.simulate_input("Why?");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("Explain");
    cx.simulate_keystrokes("enter");
    settle(cx);
    assert_eq!(
        chat.agent.sent_prompts().last().cloned(),
        Some(format!("session/prompt: > {quote}\n\nWhy?\n\nExplain"))
    );
    composer(&chat, cx).read_with(cx, |composer, _| assert!(composer.notes().is_empty()));
}

fn comment(line: usize, text: &str) -> LineComment {
    LineComment {
        path: "/work/repo/src/main.rs".into(),
        lines: line..=line,
        before_change: false,
        code: "+let a = 1;".into(),
        is_diff: true,
        comment: text.into(),
    }
}

#[gpui::test]
fn line_comments_collect_in_the_composer_and_go_out_as_one_message(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.update(|_, cx| {
        chat.view.update(cx, |view, cx| {
            view.add_line_comment(comment(3, "Rename"), cx);
            view.add_line_comment(comment(9, "Drop this"), cx);
            view.add_line_comment(comment(12, "Not this one"), cx);
        })
    });
    settle(cx);
    assert!(drawn("composer-note-1", cx).is_some());
    composer(&chat, cx).update_in(cx, |composer, window, cx| composer.remove_note(2, window, cx));
    // Clicking a card edits its comment.
    click("composer-note-1", cx);
    assert!(drawn("composer-note-input", cx).is_some());
    cx.simulate_input(" please");
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("enter");
    settle(cx);
    let sent = chat.agent.sent_prompts();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let block =
        |line: usize, text: &str| format!("`src/main.rs` line {line}:\n```diff\n+let a = 1;\n```\n\n{text}");
    let expected = format!("session/prompt: {}\n\n{}", block(3, "Rename"), block(9, "Drop this please"));
    assert_eq!(sent[0], expected);
}

#[gpui::test]
fn a_usage_limit_says_so_and_goes_on_by_itself_after_the_reset(cx: &mut TestAppContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    send(&chat, "Work", cx);
    let limit = |chat: &Chat, cx: &mut VisualTestContext| {
        cx.update(|_, cx| chat.view.read(cx).session().borrow().usage_limit().cloned())
    };
    // The clock the chat compares with is the computer's: a reset a minute ago is due.
    chat.agent.end_turn_at_limit(Some(chrono::Utc::now().timestamp() - 60));
    settle(cx);
    assert!(limit(&chat, cx).is_some());
    assert!(drawn("composer-usage-limit", cx).is_some());
    cx.executor().advance_clock(LIMIT_CHECK_INTERVAL * 2);
    settle(cx);
    assert_eq!(chat.agent.sent_prompts().len(), 1, "nobody asked it to go on");

    composer(&chat, cx).update(cx, |composer, cx| composer.set_resume_at_reset(true, cx));
    settle(cx);
    cx.executor().advance_clock(LIMIT_CHECK_INTERVAL);
    settle(cx);
    assert_eq!(chat.agent.sent_prompts().len(), 2);
    assert!(limit(&chat, cx).is_none());
    assert!(drawn("composer-usage-limit", cx).is_none());
}
