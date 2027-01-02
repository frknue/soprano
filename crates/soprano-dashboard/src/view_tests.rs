//! The dashboard driven headlessly: the inbox, the chat column, and drafting a new thread.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AppContext as _, Bounds, ClipboardEntry, ClipboardItem, Entity, ExternalPaths, FileDropEvent,
    Focusable as _, Image, ImageFormat, Modifiers, Pixels, Task, TestAppContext, VisualTestContext, point,
    px, size,
};
use gpui_component::input::Paste;
use soprano_agents::AgentDashboardSection;
use soprano_chat::{AgentChatConfigOption, ConfigOptionValue};
use soprano_chat_ui::TimelineRowContent;
use soprano_chat_ui::dictation::{Recorder, RecorderEvent};
use soprano_chat_ui::work_log::WorkLogKind;
use soprano_model::Workspace;
use soprano_platform::StateStore;
use soprano_platform::shell::path_word;
use soprano_types::TerminalTarget;
use soprano_types::{AgentConversation, AgentStatus};

use super::{AgentDashboard, DashboardEvent, DashboardHost};
use crate::attachments::Attachment;
use crate::state::{AgentChoice, ListRow, ThreadOption};

struct Harness {
    dashboard: Entity<AgentDashboard>,
    workspace: Entity<Workspace>,
    events: Rc<RefCell<Vec<DashboardEvent>>>,
    _home: tempfile::TempDir,
}

/// A host whose agents all take messages.
fn replying() -> DashboardHost {
    DashboardHost::new().accepts_replies(|_, _| true)
}

/// Opens the dashboard over `workspace` in a `width`×`height` window. The harness plays the
/// shell: Stop and Restart change the workspace, every event is recorded.
fn open(
    cx: &mut TestAppContext,
    workspace: Workspace,
    host: DashboardHost,
    width: f32,
    height: f32,
) -> (Harness, &mut VisualTestContext) {
    cx.update(soprano_ui::init_for_tests);
    let home = tempfile::tempdir().expect("home");
    let host = host.home(home.path());
    let workspace = cx.new(|_| workspace);
    let model = workspace.clone();
    let (dashboard, cx) = cx.add_window_view(move |window, cx| AgentDashboard::new(model, host, window, cx));
    cx.simulate_resize(size(px(width), px(height)));
    let events = Rc::new(RefCell::new(Vec::new()));
    let recorded = events.clone();
    let model = workspace.clone();
    cx.update(|window, cx| {
        cx.subscribe(&dashboard, move |_, event: &DashboardEvent, cx| {
            recorded.borrow_mut().push(event.clone());
            match event {
                DashboardEvent::Stop(target) => model.update(cx, |workspace, cx| {
                    workspace.stop_agent(target);
                    workspace.take_changes();
                    cx.notify();
                }),
                DashboardEvent::Restart(target) => model.update(cx, |workspace, cx| {
                    workspace.restart_agent(target);
                    workspace.take_changes();
                    cx.notify();
                }),
                _ => {}
            }
        })
        .detach();
        let focus = dashboard.focus_handle(cx);
        window.focus(&focus, cx);
    });
    cx.run_until_parked();
    (Harness { dashboard, workspace, events, _home: home }, cx)
}

fn spawn(workspace: &mut Workspace, profile: &str, cwd: &str) -> TerminalTarget {
    let pane = workspace.spawn_agent(profile, Some(cwd), false).expect("pane");
    let tab =
        workspace.pane(&pane).and_then(|pane| pane.active_tab()).map(|tab| tab.id.clone()).expect("tab");
    TerminalTarget::new(pane, tab)
}

fn set_status(workspace: &mut Workspace, target: &TerminalTarget, status: AgentStatus) {
    workspace.update_agent_status(&target.pane_id, &target.tab_id, status, None, None);
}

fn change<R>(cx: &mut VisualTestContext, harness: &Harness, mutate: impl FnOnce(&mut Workspace) -> R) -> R {
    let result = harness.workspace.update(cx, |workspace, cx| {
        let result = mutate(workspace);
        workspace.take_changes();
        cx.notify();
        result
    });
    cx.run_until_parked();
    result
}

/// The inbox as it reads top to bottom.
fn shown(cx: &mut VisualTestContext, harness: &Harness) -> Vec<String> {
    harness.dashboard.read_with(cx, |dashboard, _| {
        dashboard
            .list()
            .rows()
            .into_iter()
            .map(|row| match row {
                ListRow::Header { section, count, folded } => {
                    format!("{} {count}{}", section.title(), if folded { " ›" } else { "" })
                }
                ListRow::Card(entry) => format!("card {}", entry.project),
                ListRow::Slim(entry) => format!("slim {}", entry.project),
            })
            .collect()
    })
}

fn selected_target(cx: &mut VisualTestContext, harness: &Harness) -> Option<TerminalTarget> {
    harness.dashboard.read_with(cx, |dashboard, _| dashboard.list().selected().map(|entry| entry.target()))
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.run_until_parked();
    cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn"))
}

/// Where a thread's row is drawn. `debug_bounds` only takes a `'static` selector, and a row's
/// is made of its ids: the test process keeps the few it asks for.
fn row_bounds(cx: &mut VisualTestContext, target: &TerminalTarget) -> Bounds<Pixels> {
    bounds(
        cx,
        Box::leak(format!("agent-dashboard-row-{}:{}", target.pane_id, target.tab_id).into_boxed_str()),
    )
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let center = bounds(cx, selector).center();
    cx.simulate_click(center, Modifiers::none());
    cx.run_until_parked();
}

fn click_row(cx: &mut VisualTestContext, target: &TerminalTarget) {
    let center = row_bounds(cx, target).center();
    cx.simulate_click(center, Modifiers::none());
    cx.run_until_parked();
}

fn list_focused(cx: &mut VisualTestContext, harness: &Harness) -> bool {
    let dashboard = harness.dashboard.clone();
    cx.update(|window, cx| dashboard.read(cx).focus.is_focused(window))
}

fn composer_focused(cx: &mut VisualTestContext, harness: &Harness) -> bool {
    let dashboard = harness.dashboard.clone();
    cx.update(|window, cx| {
        let editor = dashboard.read(cx).editor.clone();
        editor.focus_handle(cx).contains_focused(window, cx)
    })
}

fn composer_text(cx: &mut VisualTestContext, harness: &Harness) -> String {
    harness.dashboard.read_with(cx, |dashboard, cx| dashboard.composer_text(cx))
}

fn hint(cx: &mut VisualTestContext, harness: &Harness) -> (String, bool) {
    harness.dashboard.read_with(cx, |dashboard, _| dashboard.composer_hint())
}

/// A click on the composer's first line of text.
fn click_editor(cx: &mut VisualTestContext) {
    let composer = bounds(cx, "agent-dashboard-composer");
    cx.simulate_click(point(composer.origin.x + px(40.), composer.bottom() - px(84.)), Modifiers::none());
    cx.run_until_parked();
}

fn attached(cx: &mut VisualTestContext, harness: &Harness) -> Vec<Attachment> {
    harness.dashboard.read_with(cx, |dashboard, _| dashboard.attachments().to_vec())
}

/// ⌘V in the composer with `clipboard` copied.
fn paste(cx: &mut VisualTestContext, clipboard: ClipboardItem) {
    cx.write_to_clipboard(clipboard);
    cx.dispatch_action(Paste);
    cx.run_until_parked();
}

fn copied_image() -> ClipboardItem {
    ClipboardItem::new_image(&Image::from_bytes(ImageFormat::Png, b"a screenshot".to_vec()))
}

#[gpui::test]
fn cards_show_the_project_over_the_task_and_follow_renames_and_directory_changes(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Waiting);
    let host = DashboardHost::new()
        .notable_branch(|cwd, _| (cwd == "/tmp/projects/payments").then(|| "feat/refunds".to_owned()));
    let (harness, cx) = open(cx, workspace, host, 1000., 700.);

    // Before Codex titles itself, it goes by its name under its project; without a branch
    // the card has two lines.
    harness.dashboard.read_with(cx, |dashboard, _| {
        let entry = dashboard.list().selected().expect("thread");
        assert_eq!((entry.title().as_str(), entry.project.as_str()), ("Codex", "storefront"));
        // A wait without a stated reason reads as a finished turn.
        assert_eq!(entry.pill().map(|pill| pill.label), Some("Done"));
    });
    assert_eq!(row_bounds(cx, &target).size.height, px(63.));

    let window_id = harness.workspace.read_with(cx, |workspace, _| workspace.active_window_id().to_owned());
    change(cx, &harness, |workspace| {
        workspace.rename_tab(&target.pane_id, &target.tab_id, "⠙ Fix the checkout total");
        workspace.update_working_directory(&target.pane_id, &target.tab_id, "/tmp/projects/payments");
        workspace.rename_window(&window_id, "Payments App");
    });
    harness.dashboard.read_with(cx, |dashboard, _| {
        let entry = dashboard.list().selected().expect("thread");
        assert_eq!((entry.title().as_str(), entry.project.as_str()), ("Fix the checkout total", "payments"));
        assert_eq!(entry.entry.branch.as_deref(), Some("feat/refunds"));
        assert_eq!(entry.entry.window_title, "Payments App");
        assert!(entry.row_tooltip(&dashboard.host.home).contains("/tmp/projects/payments"));
    });
    // The branch takes a third line.
    assert_eq!(row_bounds(cx, &target).size.height, px(83.));
}

#[gpui::test]
fn the_chat_sends_messages_stops_and_restarts_the_agent_and_escape_closes_the_dashboard(
    cx: &mut TestAppContext,
) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Running);
    let (harness, cx) = open(cx, workspace, replying(), 1200., 760.);

    assert_eq!(shown(cx, &harness), ["Working 1", "card storefront"]);
    assert_eq!(bounds(cx, "agent-dashboard-list").size.width, px(256.));
    assert!(bounds(cx, "agent-dashboard-detail").size.width > px(900.));
    assert_eq!(hint(cx, &harness), (String::new(), false));

    cx.simulate_keystrokes("tab");
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("Run the focused tests");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        harness.events.borrow().contains(&DashboardEvent::Reply {
            target: target.clone(),
            text: "Run the focused tests".into()
        })
    );
    assert_eq!(composer_text(cx, &harness), "");

    click(cx, "agent-dashboard-stop");
    let status = |cx: &mut VisualTestContext| {
        harness.workspace.read_with(cx, |workspace, _| {
            workspace.agent(&target.pane_id, &target.tab_id).map(|agent| agent.status)
        })
    };
    assert_eq!(status(cx), Some(AgentStatus::Stopped));
    // The open thread stays listed in the folded Stopped shelf.
    assert_eq!(shown(cx, &harness), ["Stopped 1 ›", "slim storefront"]);
    assert_eq!(hint(cx, &harness), ("Restart the agent to message it.".to_owned(), false));

    click(cx, "agent-dashboard-restart");
    assert_eq!(status(cx), Some(AgentStatus::Starting));
    assert_eq!(shown(cx, &harness), ["Working 1", "card storefront"]);

    // Out of the composer first, then out of the dashboard.
    cx.simulate_keystrokes("escape");
    assert!(list_focused(cx, &harness));
    assert!(!harness.events.borrow().contains(&DashboardEvent::Close));
    cx.simulate_keystrokes("escape");
    assert_eq!(harness.events.borrow().last(), Some(&DashboardEvent::Close));
}

#[gpui::test]
fn a_message_keeps_the_lines_shift_return_adds(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Idle);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);

    cx.simulate_keystrokes("r");
    cx.simulate_input("Run the tests");
    cx.simulate_keystrokes("shift-enter");
    cx.simulate_input("Then commit");
    assert!(harness.events.borrow().is_empty());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::Reply { target, text: "Run the tests\nThen commit".into() })
    );
}

#[gpui::test]
fn j_and_k_move_the_selection_and_return_opens_the_chosen_thread(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let codex = spawn(&mut workspace, "codex", "/tmp/projects/a");
    let claude = spawn(&mut workspace, "claude-code", "/tmp/projects/b");
    let (harness, cx) = open(cx, workspace, DashboardHost::new(), 1100., 720.);

    assert_eq!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.list().len()), 2);
    assert_eq!(selected_target(cx, &harness), Some(codex.clone()));
    cx.simulate_keystrokes("j");
    assert_eq!(selected_target(cx, &harness), Some(claude.clone()));
    cx.simulate_keystrokes("k");
    assert_eq!(selected_target(cx, &harness), Some(codex.clone()));
    cx.simulate_keystrokes("down enter");
    assert_eq!(harness.events.borrow().last(), Some(&DashboardEvent::Open(claude.clone())));

    // A click opens a thread here, a double-click in its window.
    let first = row_bounds(cx, &codex).center();
    cx.simulate_click(first, Modifiers::none());
    assert_eq!(selected_target(cx, &harness), Some(codex.clone()));
    assert_eq!(harness.events.borrow().len(), 1);
    cx.simulate_event(gpui::MouseDownEvent {
        position: first,
        modifiers: Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position: first,
        modifiers: Modifiers::none(),
        button: gpui::MouseButton::Left,
        click_count: 2,
    });
    cx.run_until_parked();
    assert_eq!(harness.events.borrow().last(), Some(&DashboardEvent::Open(codex)));
}

#[gpui::test]
fn tab_moves_into_the_composer_and_shift_tab_returns_to_the_list_keeping_the_text(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/a");
    set_status(&mut workspace, &target, AgentStatus::Waiting);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);

    cx.simulate_keystrokes("tab");
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("Run the tests");
    // J, K, N and O are text while the composer has the keyboard.
    cx.simulate_input(" jkno");
    cx.simulate_keystrokes("shift-tab");
    assert!(list_focused(cx, &harness));
    assert_eq!(composer_text(cx, &harness), "Run the tests jkno");
    assert!(harness.events.borrow().is_empty());
    assert!(!harness.dashboard.read_with(cx, |dashboard, _| dashboard.is_drafting()));
}

#[gpui::test]
fn a_message_the_shell_could_not_deliver_comes_back_with_an_error_hint(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/a");
    set_status(&mut workspace, &target, AgentStatus::Idle);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);

    cx.simulate_keystrokes("r");
    cx.simulate_input("  Retry  ");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::Reply { target: target.clone(), text: "Retry".into() })
    );
    let dashboard = harness.dashboard.clone();
    cx.update(|window, cx| {
        dashboard.update(cx, |dashboard, cx| dashboard.reply_failed(&target, "Retry", window, cx))
    });
    cx.run_until_parked();
    assert_eq!(composer_text(cx, &harness), "Retry");
    assert_eq!(hint(cx, &harness), ("Could not send to this agent.".to_owned(), true));

    // A new status puts the status hint back; the text stays.
    change(cx, &harness, |workspace| set_status(workspace, &target, AgentStatus::Waiting));
    assert_eq!(hint(cx, &harness), (String::new(), false));
    assert_eq!(composer_text(cx, &harness), "Retry");
}

#[gpui::test]
fn messages_wait_for_an_agent_that_takes_them(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/a");
    set_status(&mut workspace, &target, AgentStatus::Running);
    let available = Rc::new(std::cell::Cell::new(false));
    let live = available.clone();
    let host = DashboardHost::new().accepts_replies(move |_, _| live.get());
    let (harness, cx) = open(cx, workspace, host, 1100., 720.);

    assert_eq!(hint(cx, &harness), ("Open the agent in its window to start it.".to_owned(), false));
    cx.simulate_keystrokes("tab");
    assert!(!composer_focused(cx, &harness));
    assert!(list_focused(cx, &harness));
    click_editor(cx);
    assert!(!composer_focused(cx, &harness));

    available.set(true);
    change(cx, &harness, |_| {});
    assert_eq!(hint(cx, &harness), (String::new(), false));
    cx.simulate_keystrokes("tab");
    assert!(composer_focused(cx, &harness));
}

#[gpui::test]
fn busy_agent_titles_keep_the_list_scroll_position(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let targets: Vec<TerminalTarget> = (0..12)
        .map(|index| spawn(&mut workspace, "codex", &format!("/tmp/projects/project-{index}")))
        .collect();
    let (harness, cx) = open(cx, workspace, DashboardHost::new(), 900., 600.);
    let ids = |cx: &mut VisualTestContext| {
        harness
            .dashboard
            .read_with(cx, |dashboard, _| dashboard.list().entries().map(|e| e.id()).collect::<Vec<_>>())
    };
    let before = ids(cx);
    assert_eq!(before.len(), 12);
    harness
        .dashboard
        .read_with(cx, |dashboard, _| dashboard.list_scroll.set_offset(point(px(0.), px(-150.))));
    cx.run_until_parked();

    // Busy agents retitle their tabs several times a second.
    for frame in ["✳", "✶", "✻"] {
        change(cx, &harness, |workspace| {
            workspace.rename_tab(
                &targets[5].pane_id,
                &targets[5].tab_id,
                &format!("{frame} Running the tests"),
            );
        });
    }

    assert_eq!(ids(cx), before);
    harness.dashboard.read_with(cx, |dashboard, _| {
        let busy = dashboard
            .list()
            .entry(&format!("{}:{}", targets[5].pane_id, targets[5].tab_id))
            .expect("busy agent");
        assert_eq!(busy.title(), "Running the tests");
        assert_eq!(dashboard.list_scroll.offset().y, px(-150.));
    });
}

#[gpui::test]
fn status_changes_move_the_cards_into_urgency_order_and_refresh_the_counts(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let targets: Vec<TerminalTarget> = (0..3)
        .map(|index| {
            let target = spawn(&mut workspace, "codex", &format!("/tmp/projects/project-{index}"));
            set_status(&mut workspace, &target, AgentStatus::Running);
            target
        })
        .collect();
    let (harness, cx) = open(cx, workspace, DashboardHost::new(), 900., 700.);
    assert_eq!(shown(cx, &harness), ["Working 3", "card project-0", "card project-1", "card project-2"]);

    change(cx, &harness, |workspace| {
        set_status(workspace, &targets[2], AgentStatus::Waiting);
        spawn(workspace, "claude-code", "/tmp/projects/project-3");
    });
    assert_eq!(
        shown(cx, &harness),
        ["Needs you 1", "card project-2", "Working 3", "card project-0", "card project-1", "card project-3"]
    );
}

#[gpui::test]
fn the_stopped_shelf_unfolds_into_one_line_rows_and_a_search_narrows_the_inbox(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let running = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &running, AgentStatus::Running);
    let stopped = spawn(&mut workspace, "claude-code", "/tmp/projects/payments");
    workspace.stop_agent(&stopped);
    let (harness, cx) = open(cx, workspace, DashboardHost::new(), 1000., 700.);

    assert_eq!(shown(cx, &harness), ["Working 1", "card storefront", "Stopped 1 ›"]);
    let dashboard = harness.dashboard.clone();
    cx.update(|_, cx| {
        dashboard.update(cx, |dashboard, cx| dashboard.toggle_fold(AgentDashboardSection::Stopped, cx))
    });
    assert_eq!(shown(cx, &harness), ["Working 1", "card storefront", "Stopped 1", "slim payments"]);
    assert_eq!(row_bounds(cx, &stopped).size.height, px(37.));
    cx.simulate_keystrokes("j");
    assert_eq!(selected_target(cx, &harness), Some(stopped.clone()));

    // `/` searches; the arrows keep moving the selection, Escape drops the search.
    cx.simulate_keystrokes("/");
    cx.simulate_input("store");
    assert_eq!(shown(cx, &harness), ["card storefront"]);
    assert_eq!(selected_target(cx, &harness), Some(stopped));
    cx.simulate_keystrokes("down");
    assert_eq!(selected_target(cx, &harness), Some(running));
    cx.simulate_keystrokes("escape");
    assert!(list_focused(cx, &harness));
    assert_eq!(shown(cx, &harness), ["Working 1", "card storefront", "Stopped 1", "slim payments"]);
    assert!(harness.events.borrow().is_empty());
}

#[gpui::test]
fn stop_and_restart_stay_in_the_header_and_work_in_a_narrow_window(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Running);
    workspace.rename_tab(
        &target.pane_id,
        &target.tab_id,
        "Upgrade the Terraform providers and fix what breaks",
    );
    let host = DashboardHost::new().notable_branch(|_, _| Some("chore/terraform-provider-upgrades".into()));
    let (harness, cx) = open(cx, workspace, host, 600., 400.);
    let window = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(400.)));

    // The list takes its 40 % at most.
    assert_eq!(bounds(cx, "agent-dashboard-list").size.width, px(240.));
    let stop = bounds(cx, "agent-dashboard-stop");
    assert!(window.contains(&stop.origin) && window.contains(&stop.bottom_right()), "{stop:?}");
    click(cx, "agent-dashboard-stop");
    let status = |cx: &mut VisualTestContext| {
        harness.workspace.read_with(cx, |workspace, _| {
            workspace.agent(&target.pane_id, &target.tab_id).map(|agent| agent.status)
        })
    };
    assert_eq!(status(cx), Some(AgentStatus::Stopped));

    let restart = bounds(cx, "agent-dashboard-restart");
    assert!(window.contains(&restart.origin) && window.contains(&restart.bottom_right()), "{restart:?}");
    click(cx, "agent-dashboard-restart");
    assert_eq!(status(cx), Some(AgentStatus::Starting));
    let composer = bounds(cx, "agent-dashboard-composer");
    assert!(window.contains(&composer.origin) && window.contains(&composer.bottom_right()), "{composer:?}");
}

#[gpui::test]
fn a_dashboard_without_threads_opens_on_a_new_one_ready_to_type(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx, Workspace::new(), DashboardHost::new(), 900., 600.);
    harness.dashboard.read_with(cx, |dashboard, _| {
        assert!(dashboard.list().is_empty());
        assert!(dashboard.is_drafting());
    });
    bounds(cx, "agent-dashboard-draft");
    assert!(cx.debug_bounds("agent-dashboard-stop").is_none());
    // The first key is the message's first letter, not a shortcut; an empty draft sends
    // nothing.
    assert!(composer_focused(cx, &harness));
    cx.simulate_keystrokes("enter");
    assert!(harness.events.borrow().is_empty());
    cx.simulate_input("Reply ok");
    assert_eq!(composer_text(cx, &harness), "Reply ok");

    // Out of the composer, then out of the dashboard: there is no thread to go back to.
    cx.simulate_keystrokes("escape escape");
    assert_eq!(*harness.events.borrow(), [DashboardEvent::Close]);
}

#[gpui::test]
fn when_the_last_thread_goes_away_the_dashboard_returns_to_a_new_one_with_the_keyboard(
    cx: &mut TestAppContext,
) {
    let mut workspace = Workspace::new();
    let only = spawn(&mut workspace, "omp", "/tmp/projects/storefront");
    set_status(&mut workspace, &only, AgentStatus::Running);
    let (harness, cx) = open(cx, workspace, replying(), 1000., 700.);
    cx.simulate_keystrokes("tab");
    assert!(composer_focused(cx, &harness));

    // The agent quit and its tab is a plain terminal again.
    change(cx, &harness, |workspace| workspace.agent_returned_to_shell(&only, Some(0)));

    harness.dashboard.read_with(cx, |dashboard, _| {
        assert!(dashboard.list().is_empty());
        assert!(dashboard.is_drafting());
    });
    bounds(cx, "agent-dashboard-draft");
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("Again");
    assert_eq!(composer_text(cx, &harness), "Again");
}

#[gpui::test]
fn a_new_thread_starts_in_the_open_threads_project_and_gives_way_to_the_thread_the_shell_opens(
    cx: &mut TestAppContext,
) {
    let mut workspace = Workspace::new();
    let first = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &first, AgentStatus::Idle);
    let window_title = workspace.active_window().map(|window| window.title.clone());
    let state = StateStore::in_memory();
    let (harness, cx) = open(cx, workspace, replying().state(state.clone()), 1100., 720.);

    cx.simulate_keystrokes("n");
    assert!(composer_focused(cx, &harness));
    let cwd = harness.dashboard.read_with(cx, |dashboard, _| {
        let (project, agent) = dashboard.draft_choice().expect("draft");
        assert_eq!(project.name, "storefront");
        assert_eq!(agent, &AgentChoice { profile_id: "omp".into() });
        // Its tab joins the window that already works there.
        assert_eq!(dashboard.draft.as_ref().and_then(|draft| draft.window_title.clone()), window_title);
        project.path.clone()
    });

    // Another agent, in another folder no window works in.
    let dashboard = harness.dashboard.clone();
    cx.update(|window, cx| {
        dashboard.update(cx, |dashboard, cx| {
            dashboard.set_draft_agent(AgentChoice { profile_id: "codex".into() }, cx);
            dashboard.set_draft_project("/tmp/projects/elsewhere", window, cx);
            assert_eq!(dashboard.draft.as_ref().and_then(|draft| draft.window_title.clone()), None);
            dashboard.set_draft_project(&cwd, window, cx);
        })
    });
    cx.simulate_input("Fix the totals");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::NewThread {
            profile_id: "codex".into(),
            cwd: cwd.clone(),
            prompt: "Fix the totals".into(),
            // Codex runs in its terminal: nothing to set.
            options: Vec::new(),
        })
    );
    // Until the shell answers, the draft waits as written.
    assert_eq!(hint(cx, &harness), ("Starting Codex…".to_owned(), false));
    assert_eq!(composer_text(cx, &harness), "Fix the totals");
    cx.simulate_keystrokes("enter");
    assert_eq!(harness.events.borrow().len(), 1);

    // The shell could not: the draft says why and can be sent again.
    cx.update(|window, cx| {
        dashboard.update(cx, |dashboard, cx| dashboard.thread_failed("Codex is not installed.", window, cx))
    });
    assert_eq!(hint(cx, &harness), ("Codex is not installed.".to_owned(), true));
    assert_eq!(composer_text(cx, &harness), "Fix the totals");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(harness.events.borrow().len(), 2);

    // The shell opened it: the thread takes the draft's place, and the keyboard goes back to
    // the inbox, where N starts the next one.
    let opened =
        change(cx, &harness, |workspace| workspace.open_thread("codex", &cwd, None)).expect("thread");
    cx.update(|window, cx| {
        dashboard.update(cx, |dashboard, cx| dashboard.thread_opened(&opened, window, cx))
    });
    cx.run_until_parked();
    assert!(!harness.dashboard.read_with(cx, |dashboard, _| dashboard.is_drafting()));
    assert_eq!(selected_target(cx, &harness), Some(opened));
    assert_eq!(composer_text(cx, &harness), "");
    assert!(list_focused(cx, &harness));
    cx.simulate_keystrokes("n");
    assert!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.is_drafting()));
    assert!(composer_focused(cx, &harness));

    // The next draft starts with the agent the last thread started with.
    assert_eq!(AgentChoice::initial(&state), Some(AgentChoice { profile_id: "codex".into() }));
    assert_eq!(
        harness
            .dashboard
            .read_with(cx, |dashboard, _| dashboard.draft_choice().map(|(_, agent)| agent.name())),
        Some("Codex".to_owned())
    );
}

#[gpui::test]
fn escape_gives_a_draft_up_for_the_open_thread_and_so_does_choosing_a_thread(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let first = spawn(&mut workspace, "codex", "/tmp/projects/a");
    let second = spawn(&mut workspace, "claude-code", "/tmp/projects/b");
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);
    let drafting =
        |cx: &mut VisualTestContext| harness.dashboard.read_with(cx, |dashboard, _| dashboard.is_drafting());

    click(cx, "agent-dashboard-new-thread");
    assert!(drafting(cx));
    cx.simulate_input("Half an idea");
    // Out of the composer, then out of the draft; the thread that was open shows again.
    cx.simulate_keystrokes("escape escape");
    assert!(!drafting(cx));
    assert_eq!(selected_target(cx, &harness), Some(first.clone()));
    assert_eq!(composer_text(cx, &harness), "");
    assert!(harness.events.borrow().is_empty());

    cx.simulate_keystrokes("n escape j");
    assert!(!drafting(cx));
    assert_eq!(selected_target(cx, &harness), Some(first));
    cx.simulate_keystrokes("n");
    let other = row_bounds(cx, &second).center();
    cx.simulate_click(other, Modifiers::none());
    assert!(!drafting(cx));
    assert_eq!(selected_target(cx, &harness), Some(second));
}

/// A Claude Code transcript of three turns: a prompt, `swift test`, and a long answer.
fn write_transcript(directory: &std::path::Path) -> std::path::PathBuf {
    let reply = (1..=8)
        .map(|n| format!("Paragraph {n} of the answer, long enough to take a line of its own."))
        .collect::<Vec<_>>()
        .join("\\n\\n");
    let cwd = directory.display();
    let mut lines = Vec::new();
    let mut parent = "null".to_owned();
    for turn in 1..=3 {
        let minute = format!("{:02}", turn * 2);
        lines.push(format!(
            r#"{{"type":"user","uuid":"u{turn}","parentUuid":{parent},"cwd":"{cwd}","timestamp":"2026-11-08T09:{minute}:00.000Z","message":{{"role":"user","content":"Prompt {turn}"}}}}"#
        ));
        lines.push(format!(
            r#"{{"type":"assistant","uuid":"c{turn}","parentUuid":"u{turn}","timestamp":"2026-11-08T09:{minute}:05.000Z","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"t{turn}","name":"Bash","input":{{"command":"swift test"}}}}]}}}}"#
        ));
        lines.push(format!(
            r#"{{"type":"user","uuid":"o{turn}","parentUuid":"c{turn}","timestamp":"2026-11-08T09:{minute}:20.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"t{turn}","content":"ignored"}}]}},"toolUseResult":{{"stdout":"passed","stderr":"","interrupted":false,"isImage":false}}}}"#
        ));
        lines.push(format!(
            r#"{{"type":"assistant","uuid":"r{turn}","parentUuid":"o{turn}","timestamp":"2026-11-08T09:{minute}:40.000Z","message":{{"role":"assistant","content":[{{"type":"text","text":"{reply}"}}]}}}}"#
        ));
        parent = format!("\"r{turn}\"");
    }
    let path = directory.join("session.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").expect("transcript");
    path
}

#[gpui::test]
fn an_agents_transcript_reads_as_the_chat_timeline_with_prompt_jumps_and_details_on_o(
    cx: &mut TestAppContext,
) {
    // The transcript store reads on its own worker thread and wakes the dashboard from there.
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("directory");
    let transcript = write_transcript(directory.path());
    let cwd = directory.path().to_string_lossy().into_owned();
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "claude-code", &cwd);
    set_status(&mut workspace, &target, AgentStatus::Idle);
    workspace.record_agent_conversation(
        AgentConversation {
            id: "dashboard-timeline".into(),
            cwd: Some(cwd.clone()),
            transcript_path: Some(transcript.to_string_lossy().into_owned()),
        },
        &target.pane_id,
        &target.tab_id,
        None,
    );
    let (harness, cx) = open(cx, workspace, replying(), 900., 520.);
    let timeline = harness.dashboard.read_with(cx, |dashboard, _| dashboard.timeline_view().clone());
    let user_rows = |cx: &mut VisualTestContext| {
        timeline.read_with(cx, |timeline, _| {
            timeline.rows().iter().filter(|row| matches!(row.content, TimelineRowContent::User(_))).count()
        })
    };
    // The transcript is read on the store's worker thread.
    for _ in 0..300 {
        cx.run_until_parked();
        if user_rows(cx) >= 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    // The prompts as bubbles, each finished turn folded behind "Worked for …" in the minimal
    // work log, the answers as Markdown.
    assert_eq!(user_rows(cx), 3);
    timeline.read_with(cx, |timeline, _| {
        let folds: Vec<&str> = timeline
            .rows()
            .iter()
            .filter_map(|row| match &row.content {
                TimelineRowContent::Fold(fold) => Some(fold.label.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(folds, ["Worked for 40s", "Worked for 40s", "Worked for 40s"]);
        assert!(timeline.rows().iter().any(|row| matches!(row.content, TimelineRowContent::Assistant(_))));
        assert!(!timeline.is_detailed());
        assert!(timeline.is_following());
    });
    // The thread's card says what the agent last said, which takes its third line.
    harness.dashboard.read_with(cx, |dashboard, _| {
        let entry = dashboard.list().selected().expect("thread");
        assert_eq!(
            dashboard.current_activity(entry).map(|activity| activity.text()).as_deref(),
            Some("Replied · Paragraph 1 of the answer, long enough to take a line of its own.")
        );
    });
    assert_eq!(row_bounds(cx, &target).size.height, px(83.));

    // [ leaves the newest entry for an earlier prompt; G follows the newest again.
    cx.simulate_keystrokes("[ [");
    assert!(!timeline.read_with(cx, |timeline, _| timeline.is_following()));
    cx.simulate_keystrokes("g");
    assert!(timeline.read_with(cx, |timeline, _| timeline.is_following()));

    // O opens the detailed work log: the folds open and the commands show.
    cx.simulate_keystrokes("o");
    timeline.read_with(cx, |timeline, _| {
        assert!(timeline.is_detailed());
        assert!(timeline.rows().iter().any(|row| {
            matches!(&row.content, TimelineRowContent::WorkEntry(model) if model.entry.kind == WorkLogKind::Command)
        }));
    });
    click(cx, "agent-dashboard-details");
    assert!(!timeline.read_with(cx, |timeline, _| timeline.is_detailed()));
}

#[gpui::test]
fn a_chat_tab_takes_messages_through_the_host(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let pane = workspace.spawn_agent("omp", Some("/tmp/projects/a"), true).expect("chat pane");
    let tab =
        workspace.pane(&pane).and_then(|pane| pane.active_tab()).map(|tab| tab.id.clone()).expect("tab");
    let chat = TerminalTarget::new(pane, tab);
    set_status(&mut workspace, &chat, AgentStatus::Running);
    let available = Rc::new(std::cell::Cell::new(true));
    let live = available.clone();
    let host = DashboardHost::new().accepts_replies(move |_, _| live.get());
    let (harness, cx) = open(cx, workspace, host, 1100., 720.);

    cx.simulate_keystrokes("r");
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("Summarize the diff");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::Reply { target: chat.clone(), text: "Summarize the diff".into() })
    );

    // A chat whose session ended says to restart it, where a terminal agent says to open it.
    available.set(false);
    change(cx, &harness, |_| {});
    assert_eq!(hint(cx, &harness), ("Restart the agent to message it.".to_owned(), false));
}

#[gpui::test]
fn selecting_another_thread_clears_the_composer(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let first = spawn(&mut workspace, "codex", "/tmp/projects/a");
    let second = spawn(&mut workspace, "claude-code", "/tmp/projects/b");
    for target in [&first, &second] {
        set_status(&mut workspace, target, AgentStatus::Waiting);
    }
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);

    cx.simulate_keystrokes("tab");
    cx.simulate_input("Half-written message");
    cx.simulate_keystrokes("shift-tab");
    assert_eq!(composer_text(cx, &harness), "Half-written message");
    cx.simulate_keystrokes("j");
    assert_eq!(selected_target(cx, &harness), Some(second));
    assert_eq!(composer_text(cx, &harness), "");
    cx.simulate_keystrokes("k");
    assert_eq!(selected_target(cx, &harness), Some(first));
    assert_eq!(composer_text(cx, &harness), "");
}

fn option(id: &str, category: &str, current: &str, values: &[&str]) -> AgentChatConfigOption {
    AgentChatConfigOption {
        id: id.into(),
        name: id.into(),
        category: Some(category.into()),
        current_value: current.into(),
        values: values
            .iter()
            .map(|value| ConfigOptionValue {
                value: (*value).into(),
                name: value.rsplit('/').next().unwrap_or(value).into(),
                detail: None,
            })
            .collect(),
    }
}

/// What a stand-in omp offers a conversation once `opening` is applied: its small model
/// thinks in fewer levels and starts on the lowest.
fn offered(opening: &[(String, String)]) -> Vec<AgentChatConfigOption> {
    let mut options = vec![
        option("model", "model", "a/opus", &["a/opus", "a/haiku"]),
        option("thinking", "thought_level", "high", &["low", "high", "max"]),
    ];
    for (id, value) in opening {
        if id == "model" && value == "a/haiku" {
            options[1] = option("thinking", "thought_level", "low", &["low", "medium"]);
        }
        ThreadOption::choose(&mut options, id, value);
    }
    options
}

type Asked = Rc<RefCell<Vec<(String, Vec<(String, String)>)>>>;

/// A host whose omp answers with [`offered`]; `asked` records what it was asked for.
fn offering(state: &StateStore) -> (DashboardHost, Asked) {
    let asked = Asked::default();
    let record = asked.clone();
    let host = replying().state(state.clone()).draft_options(move |profile_id, opening, _| {
        record.borrow_mut().push((profile_id.to_owned(), opening.clone()));
        Task::ready(if profile_id == "omp" { offered(&opening) } else { Vec::new() })
    });
    (host, asked)
}

fn chips(cx: &mut VisualTestContext, harness: &Harness) -> Vec<String> {
    harness.dashboard.read_with(cx, |dashboard, _| {
        ThreadOption::ALL
            .iter()
            .filter_map(|kind| kind.of(dashboard.composer_options()).map(|option| kind.label(option)))
            .collect()
    })
}

#[gpui::test]
fn a_drafted_omp_thread_picks_its_model_and_thinking_level_and_starts_with_them(cx: &mut TestAppContext) {
    let state = StateStore::in_memory();
    let (host, asked) = offering(&state);
    let (harness, cx) = open(cx, Workspace::new(), host, 1000., 700.);

    // The draft asks what omp offers and shows it beside the agent.
    assert_eq!(*asked.borrow(), [("omp".to_owned(), Vec::new())]);
    assert_eq!(chips(cx, &harness), ["opus", "High"]);

    // The chip opens the models; the picked one thinks in other levels.
    click(cx, "agent-dashboard-model");
    cx.simulate_input("haiku");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let picked = vec![("model".to_owned(), "a/haiku".to_owned()), ("thinking".to_owned(), "high".to_owned())];
    assert_eq!(asked.borrow().last(), Some(&("omp".to_owned(), picked)));
    assert_eq!(chips(cx, &harness), ["haiku", "Low"]);
    // The picker stays open on its levels; Escape goes back to the composer.
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(chips(cx, &harness), ["haiku", "Medium"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.model_picker.is_none()));
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("Fix the totals");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let opening =
        vec![("model".to_owned(), "a/haiku".to_owned()), ("thinking".to_owned(), "medium".to_owned())];
    assert!(matches!(
        harness.events.borrow().last(),
        Some(DashboardEvent::NewThread { profile_id, options, .. }) if profile_id == "omp" && *options == opening
    ));
    // While the shell starts it, the choice stands.
    harness.dashboard.update(cx, |dashboard, cx| dashboard.pick_option("thinking", "low", cx));
    assert_eq!(chips(cx, &harness), ["haiku", "Medium"]);

    // The next omp thread starts where this one did.
    let cwd = harness
        .dashboard
        .read_with(cx, |dashboard, _| dashboard.draft_choice().map(|(project, _)| project.path.clone()))
        .expect("draft");
    let opened = change(cx, &harness, |workspace| workspace.open_thread("omp", &cwd, None)).expect("thread");
    let dashboard = harness.dashboard.clone();
    cx.update(|window, cx| {
        dashboard.update(cx, |dashboard, cx| dashboard.thread_opened(&opened, window, cx))
    });
    cx.simulate_keystrokes("n");
    cx.run_until_parked();
    assert_eq!(asked.borrow().last(), Some(&("omp".to_owned(), opening)));
    assert_eq!(chips(cx, &harness), ["haiku", "Medium"]);
}

#[gpui::test]
fn a_thinking_level_picked_while_the_new_models_levels_are_read_is_kept(cx: &mut TestAppContext) {
    // A host that answers when the test says so, like an agent that takes a second to start.
    type Answers = Rc<RefCell<Vec<futures::channel::oneshot::Sender<Vec<AgentChatConfigOption>>>>>;
    let answers = Answers::default();
    let waiting = answers.clone();
    let host = replying().draft_options(move |_, _, cx| {
        let (answer, answered) = futures::channel::oneshot::channel();
        waiting.borrow_mut().push(answer);
        cx.spawn(async move |_| answered.await.unwrap_or_default())
    });
    let (harness, cx) = open(cx, Workspace::new(), host, 1000., 700.);
    let answer = |cx: &mut VisualTestContext, options: Vec<AgentChatConfigOption>| {
        let _ = answers.borrow_mut().remove(0).send(options);
        cx.run_until_parked();
    };
    answer(cx, offered(&[]));
    assert_eq!(chips(cx, &harness), ["opus", "High"]);

    // The model's levels are still being read when the level is picked.
    harness.dashboard.update(cx, |dashboard, cx| {
        dashboard.pick_option("model", "a/haiku", cx);
        dashboard.pick_option("thinking", "low", cx);
    });
    assert_eq!(chips(cx, &harness), ["haiku", "Low"]);
    // The answer was asked for with the old level, and the model would start on another.
    answer(
        cx,
        vec![
            option("model", "model", "a/haiku", &["a/opus", "a/haiku"]),
            option("thinking", "thought_level", "medium", &["low", "medium"]),
        ],
    );
    assert_eq!(chips(cx, &harness), ["haiku", "Low"]);

    // A level the new model does not have gives way to the model's own.
    harness.dashboard.update(cx, |dashboard, cx| {
        dashboard.pick_option("model", "a/opus", cx);
        dashboard.pick_option("thinking", "medium", cx);
    });
    answer(cx, offered(&[("model".to_owned(), "a/opus".to_owned())]));
    assert_eq!(chips(cx, &harness), ["opus", "High"]);
}

#[gpui::test]
fn an_agent_in_its_terminal_offers_no_model(cx: &mut TestAppContext) {
    let state = StateStore::in_memory();
    AgentChoice { profile_id: "codex".into() }.remember(&state);
    let (host, asked) = offering(&state);
    let (harness, cx) = open(cx, Workspace::new(), host, 1000., 700.);

    assert_eq!(*asked.borrow(), [("codex".to_owned(), Vec::new())]);
    assert!(chips(cx, &harness).is_empty());
    cx.run_until_parked();

    // Switching the draft to omp brings its settings.
    let dashboard = harness.dashboard.clone();
    cx.update(|_, cx| {
        dashboard.update(cx, |dashboard, cx| {
            dashboard.set_draft_agent(AgentChoice { profile_id: "omp".into() }, cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(chips(cx, &harness), ["opus", "High"]);
}

#[gpui::test]
fn the_open_chat_threads_model_and_thinking_level_are_set_through_the_shell(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let terminal = spawn(&mut workspace, "codex", "/tmp/projects/a");
    let chat = workspace.open_thread("omp", "/tmp/projects/b", None).expect("thread");
    set_status(&mut workspace, &terminal, AgentStatus::Idle);
    set_status(&mut workspace, &chat, AgentStatus::Idle);
    let running = Rc::new(std::cell::Cell::new(true));
    let (live, chat_tab) = (running.clone(), chat.clone());
    let host = DashboardHost::new()
        .accepts_replies(move |_, _| live.get())
        .thread_options(move |target, _| if *target == chat_tab { offered(&[]) } else { Vec::new() });
    let (harness, cx) = open(cx, workspace, host, 1000., 700.);

    click_row(cx, &terminal);
    assert!(chips(cx, &harness).is_empty());
    click_row(cx, &chat);
    assert_eq!(chips(cx, &harness), ["opus", "High"]);

    // ⇧⌘E opens the picker on the levels; the pick goes to the shell and shows at once.
    let dashboard = harness.dashboard.clone();
    cx.update(|window, cx| {
        dashboard.update(cx, |dashboard, cx| dashboard.perform(crate::KeyAction::PickThinking, window, cx))
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("composer-model-rail-codex").is_none(), "an open thread keeps its agent");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::SetOption { target: chat.clone(), id: "thinking".into(), value: "max".into() })
    );
    assert_eq!(chips(cx, &harness), ["opus", "Max"]);
    // What the agent did not offer is not asked for.
    let sent = harness.events.borrow().len();
    harness.dashboard.update(cx, |dashboard, cx| dashboard.pick_option("thinking", "ultra", cx));
    assert_eq!(harness.events.borrow().len(), sent);

    // A stopped agent's settings cannot be changed: the picker closes.
    assert!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.model_picker.is_some()));
    running.set(false);
    change(cx, &harness, |workspace| set_status(workspace, &chat, AgentStatus::Stopped));
    assert!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.model_picker.is_none()));
    harness.dashboard.update(cx, |dashboard, cx| dashboard.pick_option("thinking", "low", cx));
    assert_eq!(harness.events.borrow().len(), sent);
}

#[gpui::test]
fn a_click_into_the_composer_over_the_conversation_takes_the_keyboard(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/a");
    set_status(&mut workspace, &target, AgentStatus::Waiting);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);
    assert!(list_focused(cx, &harness));

    // The composer floats over the conversation, which takes the keyboard when clicked.
    click_editor(cx);
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("go on");
    assert_eq!(composer_text(cx, &harness), "go on");
}

#[gpui::test]
fn a_pasted_image_is_kept_as_a_file_and_sent_as_its_path(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/a");
    set_status(&mut workspace, &target, AgentStatus::Waiting);
    let folder = tempfile::tempdir().expect("attachments");
    let (harness, cx) = open(cx, workspace, replying().attachments(folder.path()), 1100., 720.);

    cx.simulate_keystrokes("tab");
    paste(cx, copied_image());
    paste(cx, copied_image());
    let pasted = attached(cx, &harness);
    assert_eq!(pasted.len(), 2);
    assert!(pasted.iter().all(|image| image.pasted && image.path.starts_with(folder.path())));
    assert_eq!(std::fs::read(&pasted[1].path).expect("image"), b"a screenshot");
    assert_eq!(composer_text(cx, &harness), "");

    // Its ✕ takes the first out again, file and all.
    let dashboard = harness.dashboard.clone();
    cx.update(|_, cx| dashboard.update(cx, |dashboard, cx| dashboard.remove_attachment(0, cx)));
    assert!(!pasted[0].path.exists());
    assert_eq!(attached(cx, &harness), pasted[1..]);

    // Text still pastes as text.
    paste(cx, ClipboardItem::new_string("What is wrong here?".into()));
    assert_eq!(composer_text(cx, &harness), "What is wrong here?");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::Reply {
            target,
            text: format!("What is wrong here?\n{}", path_word(&pasted[1].path)),
        })
    );
    // Sent: the composer is empty again and the agent finds the file.
    assert!(attached(cx, &harness).is_empty());
    assert!(pasted[1].path.exists());
}

#[gpui::test]
fn a_new_thread_starts_with_its_attachments_and_a_draft_given_up_forgets_them(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let first = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &first, AgentStatus::Idle);
    let folder = tempfile::tempdir().expect("attachments");
    let (harness, cx) = open(cx, workspace, replying().attachments(folder.path()), 1100., 720.);

    cx.simulate_keystrokes("n");
    paste(cx, copied_image());
    let pasted = attached(cx, &harness);
    assert_eq!(pasted.len(), 1);
    cx.simulate_keystrokes("escape escape");
    assert!(!harness.dashboard.read_with(cx, |dashboard, _| dashboard.is_drafting()));
    assert!(attached(cx, &harness).is_empty());
    assert!(!pasted[0].path.exists());

    // Copied files are attached where they are, each once, and an image alone is a message.
    cx.simulate_keystrokes("n");
    let files = vec![folder.path().join("Screen Shot 1.png"), folder.path().join("notes.md")];
    let copied =
        ClipboardItem { entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(files.clone().into()))] };
    paste(cx, copied.clone());
    paste(cx, copied);
    assert_eq!(attached(cx, &harness), [Attachment::file(&files[0]), Attachment::file(&files[1])]);
    assert_eq!(composer_text(cx, &harness), "");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let sent = harness.events.borrow().last().cloned();
    let Some(DashboardEvent::NewThread { prompt, .. }) = sent else { panic!("no thread: {sent:?}") };
    assert_eq!(prompt, format!("{} {}", path_word(&files[0]), path_word(&files[1])));
}

#[gpui::test]
fn files_dropped_onto_the_composer_are_attached_and_the_composer_takes_the_keyboard(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/a");
    set_status(&mut workspace, &target, AgentStatus::Waiting);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);

    let position = bounds(cx, "agent-dashboard-composer").center();
    let paths = ExternalPaths(vec![std::path::PathBuf::from("/tmp/shots/checkout.png")].into());
    cx.simulate_event(FileDropEvent::Entered { position, paths });
    cx.simulate_event(FileDropEvent::Submit { position });
    cx.run_until_parked();
    assert_eq!(attached(cx, &harness), [Attachment::file("/tmp/shots/checkout.png")]);
    assert!(composer_focused(cx, &harness));
    // The shelf over the editor shows it.
    assert!(cx.debug_bounds("agent-dashboard-attachments").is_some());
}

#[gpui::test]
fn when_the_open_thread_goes_away_the_composer_lets_go_of_the_keyboard(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let first = spawn(&mut workspace, "codex", "/tmp/projects/a");
    let second = spawn(&mut workspace, "claude-code", "/tmp/projects/b");
    for target in [&first, &second] {
        set_status(&mut workspace, target, AgentStatus::Waiting);
    }
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);
    click_row(cx, &second);
    cx.simulate_keystrokes("tab");
    cx.simulate_input("Half a message for the second thread");
    assert!(composer_focused(cx, &harness));

    // Its CLI quits: the tab is a plain terminal again and the thread leaves the inbox.
    change(cx, &harness, |workspace| workspace.agent_returned_to_shell(&second, Some(0)));
    assert_eq!(selected_target(cx, &harness), Some(first));
    assert_eq!(composer_text(cx, &harness), "");
    // What is typed next does not go to the thread that took its place.
    assert!(!composer_focused(cx, &harness));
    assert!(list_focused(cx, &harness));
    cx.simulate_input("x");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!harness.events.borrow().iter().any(|event| matches!(event, DashboardEvent::Reply { .. })));
}

#[gpui::test]
fn an_agent_typed_into_a_terminal_cannot_be_stopped_or_restarted_from_the_dashboard(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let pane = workspace.active_pane_id().to_owned();
    let tab =
        workspace.pane(&pane).and_then(|pane| pane.active_tab()).map(|tab| tab.id.clone()).expect("tab");
    // `claude` typed into the workspace's first terminal reports in.
    workspace.attach_agent_if_needed(&pane, &tab, "claude-code");
    set_status(&mut workspace, &TerminalTarget::new(&pane, &tab), AgentStatus::Running);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);
    assert_eq!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.list().len()), 1);

    click(cx, "agent-dashboard-stop");
    click(cx, "agent-dashboard-restart");
    assert!(harness.events.borrow().is_empty());
}

#[gpui::test]
fn dashboard_composer_supports_at_file_mentions_and_renders_orca_attach_and_context_bar(
    cx: &mut TestAppContext,
) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Waiting);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);

    assert!(cx.debug_bounds("agent-dashboard-attach").is_some());
    assert!(cx.debug_bounds("agent-dashboard-composer-context").is_some());

    let dashboard = harness.dashboard.clone();
    cx.update(|_, cx| {
        dashboard.update(cx, |dashboard, cx| {
            dashboard.set_project_files(vec!["src/main.rs".into(), "src/composer.rs".into()], cx);
        });
    });

    cx.simulate_keystrokes("tab");
    cx.simulate_input("Check @comp");
    cx.run_until_parked();
    assert!(cx.debug_bounds("agent-dashboard-mention-menu").is_some());

    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(composer_text(cx, &harness), "Check @src/composer.rs ");
    assert!(cx.debug_bounds("agent-dashboard-mention-menu").is_none());
    // Tab picked the mention rather than leaving the composer.
    assert!(composer_focused(cx, &harness));
}

/// Regression: the timeline sizes its lane at chat zoom (⌘= in the Agents window) while the
/// composer used the window zoom, so at 130 % the conversation ran about 220 px wider than the
/// composer under it.
#[gpui::test]
fn the_dashboard_composer_shares_the_timeline_lane_at_every_chat_zoom(cx: &mut TestAppContext) {
    use soprano_chat_ui::timeline_view::lane_width;
    use soprano_ui::SopranoTheme;

    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Running);
    let (_harness, cx) = open(cx, workspace, replying(), 1600., 900.);
    for zoom in [1.0, 1.3, 0.8] {
        cx.update(|_, cx| SopranoTheme::set_chat_zoom(zoom, cx));
        cx.run_until_parked();
        // The lane comes from the column's last drawn width: one more frame settles it.
        cx.update(|window, _| window.refresh());
        let column = f32::from(bounds(cx, "agent-dashboard-detail").size.width);
        let composer = f32::from(bounds(cx, "agent-dashboard-composer").size.width);
        let lane = lane_width(column / zoom) * zoom;
        assert!((composer - lane).abs() < 1.0, "at {zoom}: composer {composer}, timeline lane {lane}");
    }
}

/// Regression: the model picker checked the current model but highlighted the first row, so
/// Return switched a thread on its second model back to the first.
#[gpui::test]
fn the_dashboard_model_picker_opens_with_the_current_model_selected(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let chat = workspace.open_thread("omp", "/tmp/projects/b", None).expect("thread");
    set_status(&mut workspace, &chat, AgentStatus::Idle);
    let host = replying()
        .thread_options(|_, _| vec![option("model", "model", "a/haiku", &["a/opus", "a/haiku", "b/sonnet"])]);
    let (harness, cx) = open(cx, workspace, host, 1000., 700.);
    click_row(cx, &chat);

    click(cx, "agent-dashboard-model");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::SetOption { target: chat, id: "model".into(), value: "b/sonnet".into() }),
        "one below the current model"
    );
}

#[gpui::test]
fn full_width_chat_expands_the_dashboard_composer_to_the_column_gutters(cx: &mut TestAppContext) {
    use soprano_chat_ui::timeline_view::lane_width_for;
    use soprano_ui::SopranoTheme;

    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Running);
    let (_harness, cx) = open(cx, workspace, replying(), 1600., 900.);

    for full_width in [false, true, false] {
        cx.update(|_, cx| SopranoTheme::set_chat_full_width(full_width, cx));
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        let column = f32::from(bounds(cx, "agent-dashboard-detail").size.width);
        let composer = f32::from(bounds(cx, "agent-dashboard-composer").size.width);
        let expected = lane_width_for(column, full_width);
        assert!(
            (composer - expected).abs() < 1.0,
            "full_width={full_width}: composer {composer}, expected {expected}"
        );
        if full_width {
            assert!(composer > soprano_chat_ui::timeline_view::CHAT_MAX_WIDTH + 100.0);
        }
    }
}

struct SilentRecorder;

impl Recorder for SilentRecorder {
    fn finish(&mut self) {}
}

/// Gives the dashboard a voice input the test speaks for: the sender of the latest recording.
fn dictating(
    cx: &mut VisualTestContext,
    harness: &Harness,
) -> Rc<RefCell<Option<async_channel::Sender<RecorderEvent>>>> {
    let recording = Rc::new(RefCell::new(None));
    let latest = recording.clone();
    let dictation = harness.dashboard.read_with(cx, |dashboard, _| dashboard.dictation.clone());
    dictation.update(cx, |dictation, cx| {
        dictation.set_recorder(
            Rc::new(move || {
                let (events, received) = async_channel::unbounded();
                let _ = events.try_send(RecorderEvent::Recording);
                *latest.borrow_mut() = Some(events);
                Ok((received, Box::new(SilentRecorder)))
            }),
            cx,
        );
    });
    cx.run_until_parked();
    recording
}

#[gpui::test]
fn the_dashboards_microphone_types_into_the_message_and_return_sends_it(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    set_status(&mut workspace, &target, AgentStatus::Idle);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);
    let recording = dictating(cx, &harness);
    let say = |cx: &mut VisualTestContext, text: &str| {
        let events = recording.borrow().clone().expect("a recording");
        events.try_send(RecorderEvent::Text(text.into())).expect("listening");
        cx.run_until_parked();
    };

    click(cx, "composer-dictation");
    click(cx, "composer-dictation");
    say(cx, "Run the tests");
    assert_eq!(composer_text(cx, &harness), "Run the tests");

    click(cx, "composer-dictation");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(harness.events.borrow().is_empty(), "it waits for the transcript");
    say(cx, "and commit.");
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::Reply { target, text: "Run the tests and commit.".into() })
    );
}

#[gpui::test]
fn escape_or_another_thread_discards_the_dashboards_recording(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let first = spawn(&mut workspace, "codex", "/tmp/projects/storefront");
    let second = spawn(&mut workspace, "codex", "/tmp/projects/backend");
    set_status(&mut workspace, &first, AgentStatus::Idle);
    set_status(&mut workspace, &second, AgentStatus::Idle);
    let (harness, cx) = open(cx, workspace, replying(), 1100., 720.);
    dictating(cx, &harness);
    let active = |cx: &mut VisualTestContext| {
        harness.dashboard.read_with(cx, |dashboard, cx| dashboard.dictation.read(cx).is_active())
    };

    click(cx, "composer-dictation");
    assert!(active(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!active(cx));
    assert!(!list_focused(cx, &harness), "the keyboard stays in the composer");

    click(cx, "composer-dictation");
    assert!(active(cx));
    let other = if selected_target(cx, &harness).as_ref() == Some(&first) { second } else { first };
    click_row(cx, &other);
    assert!(!active(cx), "it was meant for the other thread");
}

#[gpui::test]
fn one_chip_drafts_a_thread_for_another_agents_model(cx: &mut TestAppContext) {
    use soprano_chat_ui::AvailableChatAgent;

    let state = StateStore::in_memory();
    ThreadOption::remember(&state, "codex", &[("effort".to_owned(), "high".to_owned())]);
    let asked = Asked::default();
    let record = asked.clone();
    let host = replying()
        .state(state.clone())
        .draft_options(move |profile_id, opening, _| {
            record.borrow_mut().push((profile_id.to_owned(), opening.clone()));
            // Codex does not answer: what was known of its models stands.
            Task::ready(if profile_id == "omp" { offered(&opening) } else { Vec::new() })
        })
        .available_agents(|_| {
            vec![AvailableChatAgent {
                profile_id: "codex".into(),
                name: "Codex".into(),
                model_option_id: Some("model".into()),
                models: option("model", "model", "x/one", &["x/one", "x/two"]).values,
            }]
        });
    let (harness, cx) = open(cx, Workspace::new(), host, 1000., 700.);
    assert!(cx.debug_bounds("agent-dashboard-agent").is_none(), "no chip of its own for the agent");

    click(cx, "agent-dashboard-model");
    click(cx, "composer-model-rail-codex");
    click(cx, "composer-model-1");
    let opening = vec![("model".to_owned(), "x/two".to_owned()), ("effort".to_owned(), "high".to_owned())];
    assert_eq!(asked.borrow().last(), Some(&("codex".to_owned(), opening)));
    assert_eq!(chips(cx, &harness), ["two"]);
    harness.dashboard.read_with(cx, |dashboard, _| {
        assert_eq!(dashboard.draft_choice().expect("draft").1.profile_id, "codex");
        assert!(dashboard.model_picker.is_some(), "it stays open for the effort level");
    });

    // A second click on the chip closes it, and the message goes to Codex on that model.
    click(cx, "agent-dashboard-model");
    assert!(harness.dashboard.read_with(cx, |dashboard, _| dashboard.model_picker.is_none()));
    assert!(composer_focused(cx, &harness));
    cx.simulate_input("Fix the totals");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(matches!(
        harness.events.borrow().last(),
        Some(DashboardEvent::NewThread { profile_id, options, .. })
            if profile_id == "codex" && *options == [("model".to_owned(), "x/two".to_owned())]
    ));
}

#[gpui::test]
fn ticks_skip_subagent_polling_when_drawer_is_closed_and_pause_when_hidden(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let target = spawn(&mut workspace, "claude-code", "/tmp/soprano");
    set_status(&mut workspace, &target, AgentStatus::Idle);

    let subagent_polls = Rc::new(Cell::new(0usize));
    let polls_clone = subagent_polls.clone();
    let host = replying().subagents(move |_, _| {
        polls_clone.set(polls_clone.get() + 1);
        Vec::new()
    });
    let (harness, cx) = open(cx, workspace, host, 1000., 700.);
    // Drawer starts closed and its SubagentDrawer entity reflects that.
    assert!(harness.dashboard.read_with(cx, |d, cx| !d.drawer_open && !d.subagent_drawer.read(cx).is_open()));

    // Observe dashboard notifications to ensure steady idle ticks do not trigger spurious notifies.
    let notifies = Rc::new(Cell::new(0usize));
    let notifies_clone = notifies.clone();
    let dashboard = harness.dashboard.clone();
    cx.update(|_, cx| {
        cx.observe(&dashboard, move |_, _| notifies_clone.set(notifies_clone.get() + 1)).detach();
    });

    let polls_before = subagent_polls.get();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(subagent_polls.get(), polls_before, "closed drawer must not poll subagents on tick");
    assert_eq!(notifies.get(), 0, "steady idle thread should not trigger cx.notify() on every 1s tick");

    // Opening the drawer sets open=true and enables tick polling.
    harness.dashboard.update(cx, |d, cx| d.toggle_subagent_drawer(cx));
    cx.run_until_parked();
    assert!(harness.dashboard.read_with(cx, |d, cx| d.drawer_open && d.subagent_drawer.read(cx).is_open()));
    let polls_open = subagent_polls.get();
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(subagent_polls.get() > polls_open, "open drawer polls subagents on tick while visible");

    // Hiding the window drops the tick loop so zero polls happen while hidden.
    cx.simulate_visibility_change(gpui::WindowVisibility::Hidden);
    cx.run_until_parked();
    let polls_hidden = subagent_polls.get();
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    assert_eq!(subagent_polls.get(), polls_hidden, "hidden dashboard must not run 1s ticks");

    // Becoming visible again triggers an immediate refresh and resumes ticking.
    cx.simulate_visibility_change(gpui::WindowVisibility::Visible);
    cx.run_until_parked();
    assert!(subagent_polls.get() > polls_hidden, "becoming visible refreshes immediately");
}

#[gpui::test]
fn sidebar_viewport_culling_handles_many_threads_and_keeps_visible_bounds(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let targets: Vec<TerminalTarget> = (0..12)
        .map(|i| {
            let target = spawn(&mut workspace, "claude-code", &format!("/tmp/proj-{i}"));
            set_status(&mut workspace, &target, AgentStatus::Running);
            target
        })
        .collect();
    // 12 compact cards (12 * 63 = 756 px) inside a 360 px window so bottom rows sit offscreen.
    let (harness, cx) = open(cx, workspace, replying(), 1000., 360.);
    // First row is visible and keeps its exact compact card height (63 px).
    assert_eq!(row_bounds(cx, &targets[0]).size.height, px(63.));
    // Offscreen row far below the 360 px viewport is culled during prepaint.
    let last_selector: &'static str = Box::leak(
        format!("agent-dashboard-row-{}:{}", targets[11].pane_id, targets[11].tab_id).into_boxed_str(),
    );
    assert!(cx.debug_bounds(last_selector).is_none(), "offscreen row should be viewport-culled");
    // Selection still reaches every item cleanly.
    harness.dashboard.update_in(cx, |d, w, cx| {
        d.select(&format!("{}:{}", targets[11].pane_id, targets[11].tab_id), w, cx);
    });
    cx.run_until_parked();
    assert_eq!(selected_target(cx, &harness), Some(targets[11].clone()));
}

#[gpui::test]
fn settling_and_replying_to_a_settled_thread_emit_dashboard_events(cx: &mut TestAppContext) {
    let mut workspace = Workspace::new();
    let other = spawn(&mut workspace, "codex", "/tmp/other-proj");
    set_status(&mut workspace, &other, AgentStatus::Idle);
    let target = spawn(&mut workspace, "claude-code", "/tmp/settled-proj");
    workspace.record_agent_conversation(
        soprano_types::AgentConversation {
            id: "conv-dash-1".into(),
            cwd: Some("/tmp/settled-proj".into()),
            transcript_path: None,
        },
        &target.pane_id,
        &target.tab_id,
        None,
    );
    set_status(&mut workspace, &target, AgentStatus::Running);
    set_status(&mut workspace, &target, AgentStatus::Idle);

    let (harness, cx) = open(cx, workspace, replying(), 1000., 700.);
    harness.dashboard.update_in(cx, |d, w, cx| {
        d.select(&format!("{}:{}", target.pane_id, target.tab_id), w, cx);
    });
    cx.run_until_parked();
    // Pressing Settle emits DashboardEvent::Settle for the selected thread.
    harness.dashboard.update(cx, |d, cx| d.settle_or_reopen_selected(cx));
    cx.run_until_parked();
    assert_eq!(harness.events.borrow().last(), Some(&DashboardEvent::Settle(target.clone())));

    // Perform the settlement on the model and verify the settled thread appears, draft text does
    // not leak into it, J/K leaves settled preview cleanly, and replying + host acknowledgement
    // routes subsequent replies to the reopened thread (not `other`).
    let settled_id = harness.workspace.update(cx, |ws, cx| {
        let outcome = ws.settle_agent(&target, None);
        cx.notify();
        match outcome {
            soprano_model::SettleOutcome::Settled { settled_id: Some(id), .. } => id,
            other => panic!("expected Settled with id, got {other:?}"),
        }
    });
    cx.run_until_parked();

    // Draft text must not leak into a settled thread when clicking it from a draft.
    harness.dashboard.update_in(cx, |d, w, cx| d.select_settled(&settled_id, w, cx));
    cx.run_until_parked();
    harness.dashboard.update_in(cx, |d, w, cx| d.new_thread(w, cx));
    cx.run_until_parked();
    cx.simulate_input("unsent draft");
    cx.run_until_parked();
    harness.dashboard.update_in(cx, |d, w, cx| d.select_settled(&settled_id, w, cx));
    cx.run_until_parked();
    assert_eq!(harness.dashboard.read_with(cx, |d, cx| d.composer_text(cx)), "");

    // J/K while previewing a settled thread exits settled preview back to live list.
    harness.dashboard.update_in(cx, |d, w, cx| d.perform(crate::keys::KeyAction::Move(1), w, cx));
    cx.run_until_parked();
    assert!(harness.dashboard.read_with(cx, |d, _| d.selected_settled().is_none()));

    // Reply in settled preview, acknowledge reopen, and verify follow-up goes to reopened target.
    harness.dashboard.update_in(cx, |d, w, cx| {
        d.select_settled(&settled_id, w, cx);
        d.focus_composer(w, cx);
    });
    cx.run_until_parked();
    cx.simulate_input("Follow up after settling");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::ReopenSettled {
            id: settled_id.clone(),
            prompt: Some("Follow up after settling".into()),
        })
    );
    let reopened = harness.workspace.update(cx, |ws, cx| {
        let reopened = ws.reopen_settled_thread(&settled_id, Some(true)).expect("reopened");
        ws.update_agent_status(&reopened.pane_id, &reopened.tab_id, AgentStatus::Idle, None, None);
        cx.notify();
        reopened
    });
    harness.dashboard.update_in(cx, |d, w, cx| {
        d.settled_reopened(&reopened, w, cx);
        d.focus_composer(w, cx);
    });
    cx.run_until_parked();
    assert_eq!(selected_target(cx, &harness), Some(reopened.clone()));
    cx.simulate_input("Second message");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        harness.events.borrow().last(),
        Some(&DashboardEvent::Reply { target: reopened, text: "Second message".into() })
    );
}
