//! Regression tests for the rows fixes of the Chat UI audit. Shares the fake agent and chat
//! helpers of `view_tests`.

use gpui::{Bounds, Modifiers, MouseButton, Pixels, TestAppContext, VisualTestContext, point, px};
use serde_json::json;

use crate::rows::{ExpansionSet, TimelineRowContent};
use crate::view_tests::*;

/// A chat 1000 × 700 with one sent prompt.
fn chat_with_prompt<'a>(prompt: &str, cx: &'a mut TestAppContext) -> (Chat, &'a mut VisualTestContext) {
    let (chat, cx) = open_chat(cx);
    chat.start(cx);
    cx.simulate_resize(gpui::size(px(1000.), px(700.)));
    cx.update(|window, cx| chat.view.update(cx, |view, cx| view.submit_prompt(prompt, window, cx)));
    settle(cx);
    (chat, cx)
}

/// A finished `make` whose output is `output`.
fn run_make(chat: &Chat, output: &str) {
    chat.agent.send(
        json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "name": "bash", "title": "$ make",
        "status": "completed", "rawInput": {"command": "make"},
        "rawOutput": {"content": [{"type": "text", "text": output}], "details": {"exitCode": 0}}}),
    );
}

fn draw(cx: &mut VisualTestContext) {
    for _ in 0..2 {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }
}

fn bounds(selector: &str, cx: &mut VisualTestContext) -> Bounds<Pixels> {
    drawn(selector, cx).unwrap_or_else(|| panic!("no {selector} drawn"))
}

fn drawn(selector: &str, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
}

/// The id of the first row `matches` picks.
fn row_id(chat: &Chat, cx: &mut VisualTestContext, matches: fn(&TimelineRowContent) -> bool) -> String {
    let timeline = cx.update(|_, cx| chat.view.read(cx).timeline().clone());
    let id =
        timeline.read_with(cx, |t, _| t.rows().iter().find(|r| matches(&r.content)).map(|r| r.id.clone()));
    id.expect("the row")
}

/// Opens the running turn's compact live work group so its entry/diff rows appear.
fn expand_live_group(chat: &Chat, cx: &mut VisualTestContext) {
    let timeline = cx.update(|_, cx| chat.view.read(cx).timeline().clone());
    let group_id = timeline
        .read_with(cx, |t, _| {
            t.rows().iter().find_map(|r| match &r.content {
                TimelineRowContent::LiveWork(model) => Some(model.group_id.clone()),
                _ => None,
            })
        })
        .expect("the compact live row");
    timeline.update(cx, |t, cx| t.toggle(ExpansionSet::Groups, &group_id, cx));
    settle(cx);
}

#[gpui::test]
fn a_work_log_line_gives_its_label_the_full_width_when_not_hovered(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Build it", cx);
    run_make(&chat, "ok");
    settle(cx);
    expand_live_group(&chat, cx);
    let entry = row_id(&chat, cx, |row| matches!(row, TimelineRowContent::WorkEntry(_)));
    let (label, time) = (format!("work-log-label:{entry}"), format!("work-log-time:{entry}"));
    cx.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::none());
    draw(cx);
    // Away from the row its time takes no room at all.
    assert!(drawn(&time, cx).is_none());

    let center = bounds(&label, cx).center();
    cx.simulate_mouse_move(center, None, Modifiers::none());
    draw(cx);
    assert!(drawn(&time, cx).is_some(), "the hovered row shows its time");

    cx.simulate_mouse_move(point(px(1.), px(1.)), None, Modifiers::none());
    draw(cx);
    assert!(drawn(&time, cx).is_none());
}

#[gpui::test]
fn a_command_outputs_text_can_be_selected_and_copied(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Build it", cx);
    run_make(&chat, "error: expected one of `,` or `)`");
    settle(cx);
    expand_live_group(&chat, cx);
    let timeline = cx.update(|_, cx| chat.view.read(cx).timeline().clone());
    let entry = timeline.read_with(cx, |t, _| {
        t.rows().iter().find_map(|r| match &r.content {
            TimelineRowContent::WorkEntry(model) => Some(model.entry.id.clone()),
            _ => None,
        })
    });
    timeline.update(cx, |t, cx| t.toggle(ExpansionSet::Entries, &entry.expect("the command"), cx));
    settle(cx);
    draw(cx);
    let output = bounds("work-log-output", cx);
    // From the first character (inside the panel's 8 px padding) past the end of the text.
    let from = point(output.left() + px(9.), output.top() + px(10.));
    let to = point(output.right() - px(2.), output.bottom() - px(9.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-c");
    cx.run_until_parked();
    let copied = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
    assert!(copied.ends_with("error: expected one of `,` or `)`"), "{copied:?}");
}

#[gpui::test]
fn an_approval_rows_title_detail_and_status_share_one_left_edge(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Clean up", cx);
    chat.agent.ask(
        "session/request_permission",
        json!({
            "sessionId": "new-session",
            "toolCall": {"toolCallId": "t1", "title": "rm -rf build", "kind": "execute",
                "rawInput": {"command": "rm -rf build"}},
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
            ],
        }),
    );
    settle(cx);
    draw(cx);
    let approval = row_id(&chat, cx, |row| matches!(row, TimelineRowContent::Approval(_)));
    let title = bounds(&format!("work-log-label:{approval}"), cx).left();
    assert_eq!(bounds("approval-detail", cx).left(), title);
    assert_eq!(bounds("approval-status", cx).left(), title);
}

#[gpui::test]
fn a_short_multi_paragraph_message_is_not_folded(cx: &mut TestAppContext) {
    let (_chat, cx) = chat_with_prompt("a\n\nb\n\nc\n\nd\n\ne", cx);
    draw(cx);
    // The source is 9 lines (204 px), the rendered paragraphs 5 lines and 4 gaps (154 px).
    assert!(cx.debug_bounds("user-message-fold").is_none());
}

#[gpui::test]
fn a_long_message_still_folds(cx: &mut TestAppContext) {
    let (_chat, cx) = chat_with_prompt(&"A line of its own\n".repeat(12), cx);
    draw(cx);
    assert!(cx.debug_bounds("user-message-fold").is_some());
}

#[gpui::test]
fn stepping_to_a_find_match_does_not_change_its_rows_layout(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Build it", cx);
    run_make(&chat, "ok");
    settle(cx);
    expand_live_group(&chat, cx);
    draw(cx);
    let label = format!(
        "work-log-label:{}",
        row_id(&chat, cx, |row| matches!(row, TimelineRowContent::WorkEntry(_)))
    );
    let before = bounds(&label, cx);
    let timeline = cx.update(|_, cx| chat.view.read(cx).timeline().clone());
    timeline.update(cx, |t, cx| t.set_find_query("ran command", cx));
    settle(cx);
    draw(cx);
    let entry = timeline.read_with(cx, |t, _| {
        t.rows().iter().position(|r| matches!(r.content, TimelineRowContent::WorkEntry(_)))
    });
    let entry = entry.expect("the command's row");
    assert_eq!(timeline.read_with(cx, |t, _| t.row_find_state(entry)), Some(true));
    assert_eq!(bounds(&label, cx), before);
}

#[gpui::test]
fn an_error_rows_time_shows_the_full_date_on_hover(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Build it", cx);
    // A turn that fails ends in an error row.
    let prompt = chat.agent.state().prompts.remove(0);
    chat.agent.sink().send(soprano_chat::PeerEvent::Response {
        id: prompt,
        result: Err(soprano_chat::JsonRpcError::new(
            soprano_chat::JsonRpcError::INTERNAL_ERROR,
            "Overloaded",
        )),
    });
    settle(cx);
    assert!(
        chat.rows(cx).iter().any(|r| matches!(r, TimelineRowContent::Error { .. })),
        "{:?}",
        chat.rows(cx)
    );
    draw(cx);
    // The time is the rows' shared time label, whose tooltip is the full date; resting on it
    // runs the tooltip without trouble.
    let time = bounds("error-row-time", cx);
    cx.simulate_mouse_move(time.center(), None, Modifiers::none());
    cx.executor().advance_clock(std::time::Duration::from_millis(800));
    cx.run_until_parked();
    draw(cx);
    assert!(cx.debug_bounds("error-row-time").is_some());
}

#[gpui::test]
fn an_unwrapped_diff_scrolls_sideways_under_its_scrollbar(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Write it", cx);
    // Too narrow for 40 columns of code: the diff keeps its lines whole and scrolls sideways.
    cx.simulate_resize(gpui::size(px(300.), px(700.)));
    let content = format!("fn main() {{ println!(\"{}\"); }}\n", "x".repeat(120));
    chat.agent.send(json!({"sessionUpdate": "tool_call", "toolCallId": "w1", "name": "write",
        "title": "Write src/main.rs", "kind": "edit", "status": "pending",
        "rawInput": {"path": "/work/repo/src/main.rs", "content": content}}));
    chat.agent.send(json!({"sessionUpdate": "tool_call_update", "toolCallId": "w1", "status": "completed",
        "content": [{"type": "diff", "path": "/work/repo/src/main.rs", "oldText": "", "newText": content}]}));
    settle(cx);
    expand_live_group(&chat, cx);
    let timeline = cx.update(|_, cx| chat.view.read(cx).timeline().clone());
    let (row, diff, open) = timeline
        .read_with(cx, |t, _| {
            t.rows().iter().find_map(|r| match &r.content {
                TimelineRowContent::FileDiff(model) => Some((r.id.clone(), model.id.clone(), model.expanded)),
                _ => None,
            })
        })
        .expect("the write's row");
    if !open {
        timeline.update(cx, |t, cx| t.toggle(ExpansionSet::Diffs, &diff, cx));
    }
    settle(cx);
    draw(cx);
    let max = timeline.read_with(cx, |t, _| t.diff_scrolls[&format!("{row}|diff")].max_offset());
    assert!(max.x > px(0.), "{max:?}");
}

#[gpui::test]
fn clicking_a_compact_work_group_and_live_row_expands_and_collapses_their_steps(cx: &mut TestAppContext) {
    let (chat, cx) = chat_with_prompt("Check DNS", cx);
    for (id, cmd) in [("t1", "dig A hub"), ("t2", "dig A abtool")] {
        chat.agent.send(json!({"sessionUpdate": "tool_call", "toolCallId": id, "name": "bash",
            "title": format!("$ {cmd}"), "status": "completed", "rawInput": {"command": cmd},
            "rawOutput": {"content": [{"type": "text", "text": "ok"}], "details": {"exitCode": 0}}}));
    }
    chat.agent.send(json!({"sessionUpdate": "agent_message_chunk",
        "content": {"type": "text", "text": "Checking IPv6 next."}}));
    chat.agent.send(json!({"sessionUpdate": "tool_call", "toolCallId": "t3", "name": "bash",
        "title": "$ dig AAAA hub", "status": "in_progress", "rawInput": {"command": "dig AAAA hub"}}));
    settle(cx);
    draw(cx);

    // Compact by default: the earlier group and the live row are both collapsed.
    assert!(!chat.rows(cx).iter().any(|r| matches!(r, TimelineRowContent::WorkEntry(_))));
    let group_row = row_id(&chat, cx, |row| matches!(row, TimelineRowContent::WorkGroup(g) if !g.expanded));
    let live_row = row_id(&chat, cx, |row| matches!(row, TimelineRowContent::LiveWork(l) if !l.expanded));

    // Clicking the collapsed group expands its two commands.
    let group_center = bounds(&format!("work-log-label:{group_row}"), cx).center();
    cx.simulate_click(group_center, Modifiers::none());
    draw(cx);
    assert_eq!(chat.rows(cx).iter().filter(|r| matches!(r, TimelineRowContent::WorkEntry(_))).count(), 2);

    // Clicking the live row expands the running command too; clicking again collapses it.
    let live_center = bounds(&format!("work-log-label:{live_row}"), cx).center();
    cx.simulate_click(live_center, Modifiers::none());
    draw(cx);
    assert_eq!(chat.rows(cx).iter().filter(|r| matches!(r, TimelineRowContent::WorkEntry(_))).count(), 3);
    let live_center = bounds(&format!("work-log-label:{live_row}"), cx).center();
    cx.simulate_click(live_center, Modifiers::none());
    draw(cx);
    assert_eq!(chat.rows(cx).iter().filter(|r| matches!(r, TimelineRowContent::WorkEntry(_))).count(), 2);
}
