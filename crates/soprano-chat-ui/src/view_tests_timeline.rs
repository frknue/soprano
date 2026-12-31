//! Regression tests for the timeline fixes of the Chat UI audit. Shares the fake agent and chat
//! helpers of `view_tests`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    Entity, ListOffset, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext, point, px, size,
};
use soprano_agents::{
    AgentTimeline, AgentTimelineItem, AgentToolCall, ChatThread, FileChange, FileChangeKind,
    TimelineItemKind, ToolCallState, Turn, TurnItem, TurnItemKind, TurnItemStatus, TurnStatus, UserMessage,
};
use soprano_ui::{ActiveSopranoTheme, SopranoTheme};

use crate::TimelineEvent;
use crate::rows::{ExpansionSet, TimelineRowContent};
use crate::source::TranscriptSource;
use crate::timeline_view::{TOP_PADDING, TimelineView};

/// `turns` finished turns, each a prompt, a command with `output` and an eight-paragraph answer.
fn long_transcript(turns: usize, output: &str, running: bool) -> ChatThread {
    let start = chrono::Utc::now() - chrono::Duration::hours(1);
    let mut items = Vec::new();
    for turn in 0..turns {
        let at = |s: i64| Some(start + chrono::Duration::seconds(turn as i64 * 120 + s));
        items.push(AgentTimelineItem::new(
            format!("p{turn}"),
            at(0),
            TimelineItemKind::Prompt(format!("Prompt {turn}")),
        ));
        let mut call = AgentToolCall::new("Bash", "swift test");
        call.state = ToolCallState::Succeeded;
        call.output = Some(output.to_owned());
        call.finished_at = at(20);
        items.push(AgentTimelineItem::new(format!("c{turn}"), at(5), TimelineItemKind::Tool(call)));
        items.push(AgentTimelineItem::new(format!("r{turn}"), at(40), TimelineItemKind::Reply(answer(8))));
    }
    ChatThread::from_transcript(&AgentTimeline::new(items), running)
}

fn answer(paragraphs: usize) -> String {
    (1..=paragraphs)
        .map(|n| format!("Paragraph {n} of the answer, long enough to take a line."))
        .collect::<Vec<_>>()
        .join("\n\n")
}

struct Timeline {
    view: Entity<TimelineView>,
    source: Rc<TranscriptSource>,
    events: Rc<RefCell<Vec<TimelineEvent>>>,
}

fn open_timeline(
    cx: &mut TestAppContext,
    thread: ChatThread,
    window: gpui::Size<gpui::Pixels>,
) -> (Timeline, &mut VisualTestContext) {
    cx.update(soprano_ui::init_for_tests);
    let source = TranscriptSource::new();
    source.set(thread, "No conversation yet.");
    let shared = source.clone();
    let (view, cx) =
        cx.add_window_view(move |window, cx| TimelineView::new(shared, "Claude Code", window, cx));
    cx.simulate_resize(window);
    draw(cx);
    let events: Rc<RefCell<Vec<TimelineEvent>>> = Rc::default();
    let recorded = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &TimelineEvent, _| recorded.borrow_mut().push(event.clone()))
            .detach();
    });
    (Timeline { view, source, events }, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

impl Timeline {
    fn index_of(&self, id: &str, cx: &mut VisualTestContext) -> Option<usize> {
        self.view.read_with(cx, |t, _| t.rows().iter().position(|r| r.id == id))
    }

    fn top(&self, cx: &mut VisualTestContext) -> ListOffset {
        self.view.read_with(cx, |t, _| t.list.logical_scroll_top())
    }

    fn overflows(&self, cx: &mut VisualTestContext) -> bool {
        self.view.read_with(cx, |t, _| t.list.max_offset_for_scrollbar().y > px(0.))
    }

    fn scroll_to(&self, item_ix: usize, offset: f32, cx: &mut VisualTestContext) {
        self.view.update(cx, |t, cx| {
            t.list.scroll_to(ListOffset { item_ix, offset_in_item: px(offset) });
            cx.notify();
        });
        draw(cx);
    }

    /// Where row `index` is painted (the list leaves its top padding out of item bounds).
    fn painted_top(&self, index: usize, cx: &mut VisualTestContext) -> Option<gpui::Pixels> {
        cx.update(|_, cx| {
            let t = self.view.read(cx);
            t.list.bounds_for_item(index).map(|b| b.top() + cx.soprano_theme().cz(TOP_PADDING))
        })
    }

    fn viewport(&self, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
        self.view.read_with(cx, |t, _| t.list.viewport_bounds())
    }

    fn last_following(&self) -> Option<bool> {
        self.events.borrow().iter().rev().find_map(|event| match event {
            TimelineEvent::FollowingChanged(following) => Some(*following),
            _ => None,
        })
    }
}

#[gpui::test]
fn streaming_into_a_row_scrolled_to_the_top_keeps_the_reading_position(cx: &mut TestAppContext) {
    let mut thread = long_transcript(3, "passed", true);
    let (timeline, cx) = open_timeline(cx, thread.clone(), size(px(800.), px(500.)));
    assert!(timeline.overflows(cx));
    let answer_ix = timeline.index_of("assistant:r1", cx).expect("the middle answer");
    timeline.scroll_to(answer_ix, 120., cx);
    assert!(!timeline.view.read_with(cx, |t, _| t.is_following()));
    assert_eq!(timeline.top(cx), ListOffset { item_ix: answer_ix, offset_in_item: px(120.) });

    // The answer at the top grows, as a streaming one does with every chunk.
    for paragraphs in [10, 12] {
        let TurnItemKind::AssistantMessage { text, .. } =
            &mut thread.turns[1].items.iter_mut().find(|i| i.id == "r1").expect("r1").kind
        else {
            panic!("not an answer")
        };
        *text = answer(paragraphs);
        timeline.source.set(thread.clone(), "No conversation yet.");
        timeline.view.update(cx, |t, cx| t.reload(false, cx));
        draw(cx);
        assert_eq!(timeline.top(cx), ListOffset { item_ix: answer_ix, offset_in_item: px(120.) });
    }
}

#[gpui::test]
fn opening_a_visible_fold_in_a_long_chat_does_not_scroll(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, long_transcript(6, "passed", false), size(px(800.), px(500.)));
    timeline.view.update(cx, |t, cx| t.set_detailed(false, cx));
    draw(cx);
    assert!(timeline.overflows(cx));
    // `header_in_lane` relies on item bounds leaving out the list's top padding.
    timeline.scroll_to(0, 0., cx);
    let first = timeline.view.read_with(cx, |t, _| t.list.bounds_for_item(0)).expect("the first row");
    assert_eq!(first.top(), timeline.viewport(cx).top());
    let fold = timeline.index_of("fold:p2", cx).expect("the third turn's fold");
    // The fold mid-screen: its message above it at the top.
    timeline.scroll_to(fold - 1, 0., cx);
    let before = timeline.top(cx);
    let header = timeline.painted_top(fold, cx).expect("the fold is laid out");
    assert!(header > timeline.viewport(cx).top() + px(24.));

    timeline.view.update(cx, |t, cx| t.toggle(ExpansionSet::Turns, "p2", cx));
    draw(cx);
    assert!(timeline.view.read_with(cx, |t, _| t.expansion().is_turn_open("p2")));
    assert_eq!(timeline.top(cx), before);
    assert_eq!(timeline.painted_top(fold, cx), Some(header));
}

#[gpui::test]
fn opening_a_step_at_the_end_of_a_following_chat_keeps_its_header_in_view(cx: &mut TestAppContext) {
    // A long output on the last step: opening it pushes the step's header off the top while the
    // timeline follows its end, so it scrolls the header back to the top and stops following.
    let output = (1..=80).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
    let mut thread = long_transcript(3, &output, false);
    let last = thread.turns.last_mut().expect("turn");
    let TurnItemKind::AssistantMessage { text, .. } = &mut last.items.last_mut().expect("answer").kind else {
        panic!("not an answer")
    };
    *text = "Done.".into();
    let (timeline, cx) = open_timeline(cx, thread, size(px(800.), px(300.)));
    timeline.view.update(cx, |t, cx| t.set_detailed(true, cx));
    draw(cx);
    assert!(timeline.view.read_with(cx, |t, _| t.is_following()));
    let step = timeline.index_of("entry:c2", cx).expect("the last command");
    assert!(timeline.painted_top(step, cx).is_some_and(|top| top < timeline.viewport(cx).bottom() - px(60.)));

    timeline.view.update(cx, |t, cx| t.toggle(ExpansionSet::Entries, "c2", cx));
    draw(cx);
    let top = timeline.painted_top(step, cx).expect("the step's header is laid out");
    let viewport = timeline.viewport(cx);
    assert!(top >= viewport.top() && top < viewport.top() + px(40.), "{top:?} in {viewport:?}");
    assert!(!timeline.view.read_with(cx, |t, _| t.is_following()));
}

#[gpui::test]
fn stepping_to_a_find_match_keeps_it_below_the_find_bar(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, long_transcript(6, "passed", false), size(px(800.), px(500.)));
    let inset = px(52.);
    timeline.view.update(cx, |t, cx| t.set_top_inset(inset, cx));
    draw(cx);
    // The list starts under the bar: nothing it shows sits under it.
    assert_eq!(timeline.viewport(cx).top(), inset);

    timeline.view.update(cx, |t, cx| t.set_find_query("Prompt 2", cx));
    draw(cx);
    assert_eq!(timeline.view.read_with(cx, |t, _| t.find_summary()), (1, 1));
    let message = timeline.index_of("user:p2", cx).expect("the match");
    let top = timeline.painted_top(message, cx).expect("the match is laid out");
    assert!(top >= inset, "{top:?} under the bar");
    let position = timeline.top(cx);

    assert_eq!(position, ListOffset { item_ix: message, offset_in_item: px(0.) });

    // Typing on with the match on screen leaves the view where it is.
    timeline.view.update(cx, |t, cx| {
        t.list.scroll_by(px(-30.));
        cx.notify();
    });
    draw(cx);
    let moved = timeline.top(cx);
    assert_ne!(moved, position);
    timeline.view.update(cx, |t, cx| t.set_find_query("Prompt 2 ", cx));
    timeline.view.update(cx, |t, cx| t.set_find_query("Prompt 2", cx));
    draw(cx);
    assert_eq!(timeline.top(cx), moved);
}

#[gpui::test]
fn find_in_chat_finds_and_opens_a_command_inside_a_folded_turn(cx: &mut TestAppContext) {
    let (timeline, cx) =
        open_timeline(cx, long_transcript(3, "all 12 tests passed", false), size(px(800.), px(500.)));
    timeline.view.update(cx, |t, cx| t.set_detailed(false, cx));
    draw(cx);
    assert!(timeline.index_of("entry:c1", cx).is_none(), "the command sits behind its fold");

    // The command line: behind each turn's closed fold.
    timeline.view.update(cx, |t, cx| t.set_find_query("swift test", cx));
    draw(cx);
    assert_eq!(timeline.view.read_with(cx, |t, _| t.find_summary()), (1, 3));
    timeline.view.update(cx, |t, cx| t.find_step(true, cx));
    draw(cx);
    let step = timeline.index_of("entry:c1", cx).expect("the second turn opened on its match");
    assert_eq!(timeline.view.read_with(cx, |t, _| t.row_find_state(step)), Some(true));
    assert!(timeline.view.read_with(cx, |t, _| t.expansion().is_turn_open("p1")));
    // The other turns' matches tint the folds that hide them.
    let fold = timeline.index_of("fold:p2", cx).expect("the last fold");
    assert_eq!(timeline.view.read_with(cx, |t, _| t.row_find_state(fold)), Some(false));

    // Text only in a step's output opens the output too.
    timeline.view.update(cx, |t, cx| t.set_find_query("12 tests", cx));
    draw(cx);
    let current = timeline.view.read_with(cx, |t, _| {
        t.rows()
            .iter()
            .enumerate()
            .find(|(ix, _)| t.row_find_state(*ix) == Some(true))
            .map(|(_, r)| r.clone())
    });
    let Some(TimelineRowContent::WorkEntry(entry)) = current.map(|row| row.content.clone()) else {
        panic!("the current match is a step")
    };
    assert!(entry.expanded, "its output shows");
}

#[gpui::test]
fn changing_chat_zoom_while_scrolled_up_keeps_the_same_row_in_view(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, long_transcript(6, "passed", false), size(px(800.), px(500.)));
    let answer = timeline.index_of("assistant:r3", cx).expect("an answer mid-chat");
    timeline.scroll_to(answer, 40., cx);
    cx.update(|_, cx| SopranoTheme::set_chat_zoom(2.0, cx));
    draw(cx);
    draw(cx);
    assert_eq!(timeline.top(cx).item_ix, answer);
    assert!(!timeline.view.read_with(cx, |t, _| t.is_following()));
}

#[gpui::test]
fn toggling_full_width_chat_remeasures_wrapped_timeline_rows(cx: &mut TestAppContext) {
    let long_answer = "word ".repeat(160);
    let now = Some(chrono::Utc::now());
    let thread = ChatThread::from_transcript(
        &AgentTimeline::new(vec![
            AgentTimelineItem::new("p0", now, TimelineItemKind::Prompt("Explain".into())),
            AgentTimelineItem::new("r0", now, TimelineItemKind::Reply(long_answer)),
        ]),
        false,
    );
    let (timeline, cx) = open_timeline(cx, thread, size(px(1600.), px(600.)));
    let answer = timeline.index_of("assistant:r0", cx).expect("first answer");
    timeline.scroll_to(answer, 0., cx);
    draw(cx);
    let default_height = timeline
        .view
        .read_with(cx, |t, _| t.list.bounds_for_item(answer).expect("default bounds").size.height);

    cx.update(|_, cx| SopranoTheme::set_chat_full_width(true, cx));
    draw(cx);
    draw(cx);
    let full_height = timeline
        .view
        .read_with(cx, |t, _| t.list.bounds_for_item(answer).expect("full-width bounds").size.height);

    assert!(
        full_height < default_height,
        "full-width layout should wrap fewer lines: default={default_height:?}, full={full_height:?}"
    );
}

#[gpui::test]
fn arrow_keys_scroll_one_zoomed_step_at_double_chat_zoom(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, long_transcript(6, "passed", false), size(px(800.), px(500.)));
    cx.update(|_, cx| SopranoTheme::set_chat_zoom(2.0, cx));
    draw(cx);
    timeline.scroll_to(0, 0., cx);
    cx.update(|window, cx| {
        let handle = gpui::Focusable::focus_handle(timeline.view.read(cx), cx);
        window.focus(&handle, cx);
    });
    let offset = |cx: &mut VisualTestContext| {
        timeline.view.read_with(cx, |t, _| -t.list.scroll_px_offset_for_scrollbar().y)
    };
    let before = offset(cx);
    cx.simulate_keystrokes("down");
    draw(cx);
    let step = cx.update(|_, cx| cx.soprano_theme().cz(48.0));
    assert_eq!(offset(cx) - before, step);
    assert_eq!(step, px(96.0));
}

#[gpui::test]
fn paging_to_the_end_with_the_keyboard_hides_scroll_to_end(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, long_transcript(4, "passed", false), size(px(800.), px(500.)));
    assert!(timeline.overflows(cx));
    timeline.scroll_to(0, 0., cx);
    timeline.view.update(cx, |t, cx| t.scroll_by(px(1.), cx));
    draw(cx);
    assert_eq!(timeline.last_following(), Some(false));
    // Page down until the list re-attaches to its end, and look right then.
    for _ in 0..40 {
        let page = timeline.view.read_with(cx, |t, _| t.page_height());
        timeline.view.update(cx, |t, cx| t.scroll_by(page, cx));
        draw(cx);
        if timeline.view.read_with(cx, |t, _| t.is_following()) {
            break;
        }
    }
    assert!(timeline.view.read_with(cx, |t, _| t.is_following()));
    assert_eq!(timeline.last_following(), Some(true), "the host hears it follows again");
}

#[gpui::test]
fn wheeling_up_in_a_short_chat_keeps_following(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, long_transcript(1, "passed", false), size(px(800.), px(1400.)));
    assert!(!timeline.overflows(cx));
    cx.simulate_event(ScrollEvent {
        position: point(px(200.), px(200.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(200.))),
        ..Default::default()
    });
    draw(cx);
    assert!(timeline.view.read_with(cx, |t, _| t.is_following()));
    assert_ne!(timeline.last_following(), Some(false), "no Scroll to end left behind");
}

#[gpui::test]
fn a_new_timeline_lays_out_rows_at_the_lane_width_on_its_first_frame(cx: &mut TestAppContext) {
    cx.update(soprano_ui::init_for_tests);
    let source = TranscriptSource::new();
    source.set(long_transcript(1, "passed", false), "No conversation yet.");
    let (view, cx) =
        cx.add_window_view(move |window, cx| TimelineView::new(source, "Claude Code", window, cx));
    cx.run_until_parked();
    let first =
        view.read_with(cx, |t, _| (t.viewport, t.list.viewport_bounds().size, t.list.bounds_for_item(0)));
    assert!(first.1.width > px(0.));
    assert_eq!(first.0, first.1, "the rows saw this frame's viewport");
    view.update(cx, |_, cx| cx.notify());
    draw(cx);
    let second = view.read_with(cx, |t, _| t.list.bounds_for_item(0));
    assert_eq!(first.2.map(|b| b.size), second.map(|b| b.size));
}

/// A finished turn that edited `path` (outside the project, or a Windows path) behind its fold.
fn edit_thread(path: &str) -> ChatThread {
    let mut turn = Turn::new("t1", UserMessage::new("u1", "Write the notes", None));
    turn.status = TurnStatus::Completed;
    let change = FileChange::with_diff(path, FileChangeKind::Update, Some("@@ -1 +1 @@\n-a\n+b".into()));
    turn.items = vec![
        TurnItem::with_status("e1", TurnItemKind::FileChange(vec![change]), TurnItemStatus::Completed),
        TurnItem::with_status(
            "r1",
            TurnItemKind::AssistantMessage { text: "Done.".into(), is_final: true },
            TurnItemStatus::Completed,
        ),
    ];
    ChatThread { preamble: Vec::new(), turns: vec![turn], queue: Vec::new() }
}

#[gpui::test]
fn clicking_a_changed_file_outside_the_project_reveals_its_diff(cx: &mut TestAppContext) {
    for path in ["/tmp/notes.md", "C:\\work\\notes.md"] {
        let (timeline, cx) = open_timeline(cx, edit_thread(path), size(px(800.), px(500.)));
        timeline.view.update(cx, |t, cx| t.set_detailed(false, cx));
        draw(cx);
        let before = timeline.view.read_with(cx, |t, _| t.expansion().clone());
        // An unknown file changes nothing.
        timeline.view.update(cx, |t, cx| t.reveal_diff("t1", "elsewhere.md", cx));
        assert_eq!(timeline.view.read_with(cx, |t, _| t.expansion().clone()), before);

        // What the changed-files tree passes: the path as the tree names it.
        let card_path = crate::changed_file_tree::normalized_path(path);
        timeline.view.update(cx, |t, cx| t.reveal_diff("t1", &card_path, cx));
        draw(cx);
        let diff = timeline.view.read_with(cx, |t, _| {
            t.rows().iter().find_map(|r| match &r.content {
                TimelineRowContent::FileDiff(model) => Some(model.expanded),
                _ => None,
            })
        });
        assert_eq!(diff, Some(true), "{path}: its diff shows, open");
    }
}

#[gpui::test]
fn changed_files_card_starts_collapsed_and_expands_when_toggled(cx: &mut TestAppContext) {
    let (timeline, cx) = open_timeline(cx, edit_thread("src/app.rs"), size(px(800.), px(500.)));
    draw(cx);
    let assistant_index = timeline
        .view
        .read_with(cx, |t, _| {
            t.rows().iter().position(
                |r| matches!(&r.content, TimelineRowContent::Assistant(m) if m.changed_files.is_some()),
            )
        })
        .expect("assistant row with changed-files card");

    let collapsed_state = timeline.view.read_with(cx, |t, _| {
        let expanded = match &t.rows()[assistant_index].content {
            TimelineRowContent::Assistant(m) => m.changed_files.as_ref().map(|c| c.expanded),
            _ => None,
        };
        let height = t.list.bounds_for_item(assistant_index).map(|b| b.size.height);
        (expanded, height)
    });
    assert_eq!(collapsed_state.0, Some(false), "collapsed by default");

    timeline.view.update(cx, |t, cx| t.toggle(ExpansionSet::ChangedFiles, "t1", cx));
    draw(cx);
    let expanded_state = timeline.view.read_with(cx, |t, _| {
        let expanded = match &t.rows()[assistant_index].content {
            TimelineRowContent::Assistant(m) => m.changed_files.as_ref().map(|c| c.expanded),
            _ => None,
        };
        let height = t.list.bounds_for_item(assistant_index).map(|b| b.size.height);
        (expanded, height)
    });
    assert_eq!(expanded_state.0, Some(true), "expanded after toggle");
    assert!(
        expanded_state.1 > collapsed_state.1,
        "expanding the card increases row height: {:?} -> {:?}",
        collapsed_state.1,
        expanded_state.1
    );

    timeline.view.update(cx, |t, cx| t.toggle(ExpansionSet::ChangedFiles, "t1", cx));
    draw(cx);
    let recollapsed = timeline.view.read_with(cx, |t, _| match &t.rows()[assistant_index].content {
        TimelineRowContent::Assistant(m) => m.changed_files.as_ref().map(|c| c.expanded),
        _ => None,
    });
    assert_eq!(recollapsed, Some(false), "collapsed again after second toggle");
}
