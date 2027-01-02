//! A chat tab (`AgentChatPaneView.swift`): the conversation with an agent — the timeline of
//! turns in the centered lane and the floating composer over its end — instead of the agent's
//! terminal. Holds the tab's [`AgentChatSession`], so the agent runs as long as the view does.
//!
//! ```text
//! ┌ timeline (lane ≤ 736, centered) ───────────────────────────┐
//! │                         user bubble right (≤ 80%, r16)     │
//! │ Worked for 3m 12s ⌄                                        │
//! │ assistant markdown 14/1.625                                │
//! │ N changed files card                                       │
//! │      ┌ composer r16 (≤ 736, 20 above the bottom) ┐         │
//! └──────┴───────────────────────────────────────────┴─────────┘
//! ```

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gpui::{
    App, Bounds, ClickEvent, Context, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable,
    FontWeight, IntoElement, KeyDownEvent, ModifiersChangedEvent, MouseButton, ParentElement, Pixels, Render,
    Styled, Subscription, Task, Window, canvas, div, prelude::*, px,
};
use gpui_component::input::{self as component_input, Input, InputEvent, InputState};
use soprano_agents::{AgentTimeline, ChatThread, SubagentSnapshot};
use soprano_chat::{AgentChatEvent, AgentChatSession, ChatPhase};
use soprano_editor::LineComment;
use soprano_ui::button::{IconButton, IconButtonSize};
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::{
    ActiveSopranoTheme, IconName, Keycaps, SopranoTheme, StatusPill, StatusPillSpec, fill_style, icon,
};

use crate::composer::{ComposerEvent, ComposerView};
use crate::composer_logic::AvailableChatAgent;
use crate::keys;
use crate::notes::ComposerNote;
use crate::source::{SessionSource, SharedSession, TranscriptSource};
use crate::subagent_drawer::{SubagentDrawer, SubagentDrawerEvent};
use crate::subagents::{SubagentsPanel, SubagentsPanelEvent};
use crate::timeline_view::{TimelineEvent, TimelineView, gutter, lane_width_for};
use crate::widgets::text_size;

/// Delay that batches streamed chunks into one redraw.
const RENDER_DELAY: Duration = Duration::from_millis(50);
/// How often a chat that goes on after a usage limit's reset looks at the clock.
pub(crate) const LIMIT_CHECK_INTERVAL: Duration = Duration::from_secs(20);
/// How long a first `Ctrl+C` stays armed for a second press to return to a plain terminal.
pub(crate) const RETURN_TO_TERMINAL_WINDOW: Duration = Duration::from_millis(1500);

/// What the chat tells the tab that hosts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatViewEvent {
    /// The session's status, conversation and title, for the tab's agent (the host turns them
    /// into the workspace's agent status, conversation record and tab title).
    Agent(AgentChatEvent),
    /// The person works in the chat: activate its pane tab (and clear its attention).
    FocusRequested,
    /// Restart the agent through the tab, so its status starts over too.
    RestartRequested,
    /// Stop the chat agent and turn the tab back into a plain shell terminal (double `Ctrl+C`).
    ReturnToTerminalRequested,
    /// Switch the chat tab in-place to another agent (and optionally `(option_id, model_value)`).
    SwitchAgent { profile_id: String, model: Option<(String, String)> },
    /// The person entered (`Some(id)`) or left (`None`) a subagent's conversation.
    SubagentOpened(Option<String>),
    /// User clicked a subagent inside the side-by-side drawer to inspect it.
    DrawerOpenSubagent(String),
    /// User delegated a new cross-provider subagent from the drawer's `+` form.
    DelegateSubagent {
        provider: String,
        model: Option<String>,
        thinking: Option<String>,
        title: Option<String>,
        task: String,
        worktree: bool,
    },
    /// User sent a follow-up message in an orchestrated subagent's drawer composer.
    SubagentFollowUp { task_id: String, message: String },
    /// User stopped a running orchestrated subagent in the drawer.
    CancelSubagent { task_id: String },
    /// User asked to paste a command or snippet into the room's terminal (without executing).
    PasteIntoTerminal(String),
}

/// State while the chat shows one of its subagents' transcripts instead of the parent conversation.
struct OpenSubagent {
    snapshot: SubagentSnapshot,
    source: Rc<TranscriptSource>,
    timeline: Entity<TimelineView>,
    /// The last transcript applied to `source`, so unrelated refreshes skip re-layout.
    last_timeline: Option<AgentTimeline>,
}

pub struct ChatView {
    session: SharedSession,
    source: Rc<SessionSource>,
    agent_name: String,
    wake: async_channel::Sender<()>,
    timeline: Entity<TimelineView>,
    composer: Entity<ComposerView>,
    find_input: Entity<InputState>,
    find_open: bool,
    focus_handle: FocusHandle,
    /// What the session reported, emitted once the session is no longer borrowed.
    reported: Rc<RefCell<Vec<AgentChatEvent>>>,
    render_scheduled: Option<Task<()>>,
    tab_shown: bool,
    window_visible: bool,
    render_pending: bool,
    subagent_pending: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
    subagents: Entity<SubagentsPanel>,
    drawer: Entity<SubagentDrawer>,
    drawer_open: bool,
    open_subagent: Option<OpenSubagent>,
    return_armed: bool,
    return_arm_timer: Option<Task<()>>,
    /// Looks at the clock while a turn waits for its usage limit to reset.
    limit_timer: Option<Task<()>>,
    _pump: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ChatViewEvent> for ChatView {}

impl Focusable for ChatView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if let Some(open) = &self.open_subagent {
            open.timeline.focus_handle(cx)
        } else {
            self.composer.focus_handle(cx)
        }
    }
}

impl ChatView {
    /// The chat over `session`. It installs the session's change, event and waker callbacks
    /// (its events come out as [`ChatViewEvent::Agent`]); start the agent with
    /// [`start`](Self::start) unless the tab was stopped.
    pub fn new(
        session: AgentChatSession,
        agent_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let agent_name = agent_name.into();
        let session: SharedSession = Rc::new(RefCell::new(session));
        let reported = Rc::new(RefCell::new(Vec::new()));
        // These carry no data. One pending wake covers all queued RPC events,
        // session changes and host notifications, even during a large replay.
        let (wake, woken) = async_channel::bounded::<()>(1);
        {
            let mut session = session.borrow_mut();
            let on_change = wake.clone();
            session.set_on_change(move || {
                on_change.try_send(()).ok();
            });
            let on_event = wake.clone();
            let events = reported.clone();
            session.set_on_event(move |event| {
                events.borrow_mut().push(event.clone());
                on_event.try_send(()).ok();
            });
            let waker = wake.clone();
            session.set_waker(move || {
                waker.try_send(()).ok();
            });
        }
        let source = Rc::new(SessionSource::new(session.clone()));
        let timeline = cx.new(|cx| TimelineView::new(source.clone(), agent_name.clone(), window, cx));
        timeline.update(cx, |timeline, _| {
            timeline.set_has_composer(true);
            timeline.set_can_paste_to_terminal(true);
        });
        let composer = cx.new(|cx| ComposerView::new(session.clone(), agent_name.clone(), window, cx));
        let subagents = cx.new(|_| SubagentsPanel::new());
        let drawer = cx.new(|cx| SubagentDrawer::new(window, cx));
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in chat…"));
        let pump = cx.spawn_in(window, async move |this, cx| {
            while woken.recv().await.is_ok() {
                let Ok(yield_ui) = this.update_in(cx, |this, window, cx| this.pump(window, cx)) else {
                    break;
                };
                if yield_ui {
                    cx.background_executor().timer(Duration::from_millis(1)).await;
                }
            }
        });
        let subscriptions = vec![
            cx.subscribe_in(&timeline, window, |this, _, event: &TimelineEvent, window, cx| match event {
                TimelineEvent::QuoteRequested(text) => {
                    this.composer.update(cx, |composer, cx| composer.quote(text, window, cx));
                }
                TimelineEvent::PasteIntoTerminal(text) => {
                    cx.emit(ChatViewEvent::PasteIntoTerminal(text.clone()));
                }
                TimelineEvent::EditQueuedRequested(id) => {
                    this.composer.update(cx, |composer, cx| composer.edit_queued(id, window, cx));
                }
                TimelineEvent::FollowingChanged(_) => {}
            }),
            cx.subscribe_in(&composer, window, |this, _, event: &ComposerEvent, _window, cx| match event {
                ComposerEvent::Submitted => {
                    this.timeline.update(cx, |timeline, cx| timeline.jump_to_latest(cx))
                }
                ComposerEvent::RestartRequested => {
                    cx.emit(ChatViewEvent::FocusRequested);
                    cx.emit(ChatViewEvent::RestartRequested);
                }
                ComposerEvent::SwitchAgent { profile_id, model } => {
                    cx.emit(ChatViewEvent::FocusRequested);
                    cx.emit(ChatViewEvent::SwitchAgent {
                        profile_id: profile_id.clone(),
                        model: model.clone(),
                    });
                }
                ComposerEvent::FocusChanged(true) => cx.emit(ChatViewEvent::FocusRequested),
                ComposerEvent::FocusChanged(false) => {}
            }),
            cx.subscribe_in(
                &subagents,
                window,
                |this, _, event: &SubagentsPanelEvent, window, cx| match event {
                    SubagentsPanelEvent::Open(id) => {
                        this.open_subagent(id, window, cx);
                    }
                },
            ),
            cx.subscribe_in(&drawer, window, |this, _, event: &SubagentDrawerEvent, _, cx| match event {
                SubagentDrawerEvent::OpenRequested(id) => {
                    cx.emit(ChatViewEvent::DrawerOpenSubagent(id.clone()));
                    cx.emit(ChatViewEvent::SubagentOpened(Some(id.clone())));
                }
                SubagentDrawerEvent::InspectChanged(id) => {
                    cx.emit(ChatViewEvent::SubagentOpened(id.clone()));
                }
                SubagentDrawerEvent::Delegate { provider, model, thinking, title, task, worktree } => {
                    cx.emit(ChatViewEvent::DelegateSubagent {
                        provider: provider.clone(),
                        model: model.clone(),
                        thinking: thinking.clone(),
                        title: title.clone(),
                        task: task.clone(),
                        worktree: *worktree,
                    });
                }
                SubagentDrawerEvent::SendFollowUp { task_id, message } => {
                    cx.emit(ChatViewEvent::SubagentFollowUp {
                        task_id: task_id.clone(),
                        message: message.clone(),
                    });
                }
                SubagentDrawerEvent::Cancel { task_id } => {
                    cx.emit(ChatViewEvent::CancelSubagent { task_id: task_id.clone() });
                }
                SubagentDrawerEvent::CloseDrawer => {
                    this.drawer_open = false;
                    cx.notify();
                }
            }),
            cx.subscribe_in(
                &find_input,
                window,
                |this, input, event: &InputEvent, _window, cx| match event {
                    InputEvent::Change => {
                        let query = input.read(cx).value().to_string();
                        this.active_timeline().update(cx, |timeline, cx| timeline.set_find_query(&query, cx));
                        cx.notify();
                    }
                    InputEvent::PressEnter { secondary, shift } => {
                        this.active_timeline()
                            .update(cx, |timeline, cx| timeline.find_step(!*shift && !*secondary, cx));
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.observe_window_visibility(window, |this, _, window, cx| {
                this.sync_visibility(window, cx);
            }),
            cx.observe_global::<SopranoTheme>(|_, cx| cx.notify()),
        ];
        Self {
            session,
            source,
            agent_name,
            wake,
            timeline,
            composer,
            find_input,
            find_open: false,
            focus_handle: cx.focus_handle(),
            reported,
            render_scheduled: None,
            tab_shown: true,
            window_visible: window.is_visible(),
            render_pending: false,
            subagent_pending: false,
            bounds: Rc::new(Cell::new(Bounds::default())),
            subagents,
            drawer,
            drawer_open: false,
            open_subagent: None,
            return_armed: false,
            return_arm_timer: None,
            limit_timer: None,
            _pump: pump,
            _subscriptions: subscriptions,
        }
    }

    /// The tab's session (the host reads its conversation and phase).
    pub fn session(&self) -> SharedSession {
        self.session.clone()
    }

    /// Replacing an idle conversation is one click. Ask first if work would be lost.
    pub fn needs_new_chat_confirmation(&self, cx: &App) -> bool {
        let session = self.session.borrow();
        let composer = self.composer.read(cx);
        *session.phase() == ChatPhase::Working
            || !session.queued_messages().is_empty()
            || !composer.text(cx).is_empty()
            || !composer.attachments().is_empty()
            || !composer.notes().is_empty()
    }

    /// The agent's own conversation, excluding earlier agents' turns above the divider.
    pub fn history_summary(&self) -> Option<soprano_agents::AgentSessionSummary> {
        let session = self.session.borrow();
        let mut conversation = soprano_types::AgentConversation::new(session.session_id()?);
        conversation.cwd = Some(session.launch.working_directory());
        soprano_agents::AgentSessionSummary::from_chat(
            &session.launch.profile_id,
            &conversation,
            &session.builder().thread().turns,
        )
    }

    /// The display name of the agent currently running in this chat tab.
    pub fn agent_name(&self) -> &str {
        &self.agent_name
    }

    /// Supplies the available chat-capable agents for the composer's agent picker and cross-agent
    /// model search.
    pub fn set_available_agents(&mut self, agents: Vec<AvailableChatAgent>, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.set_available_agents(agents.clone(), cx));
        self.drawer.update(cx, |drawer, cx| drawer.set_available_agents(agents, cx));
    }

    /// Replaces the live agent session in-place: stops the previous agent, archives any earlier
    /// turns above a `Switched to <new>` divider, attaches a compact handoff summary for the new
    /// agent's first prompt, optionally pins `opening_model`, and starts the new session without
    /// discarding the composer's draft text or attachments.
    pub fn swap_session(
        &mut self,
        mut next_session: AgentChatSession,
        next_agent_name: impl Into<String>,
        opening_model: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next_agent_name = next_agent_name.into();
        self.source.archive_current(&self.agent_name, &next_agent_name);
        next_session.set_handoff_context(self.source.handoff_context());
        if let Some((option_id, value)) = opening_model {
            next_session.pick_opening_model(&option_id, &value);
        }
        let on_change = self.wake.clone();
        next_session.set_on_change(move || {
            on_change.try_send(()).ok();
        });
        let on_event = self.wake.clone();
        let events = self.reported.clone();
        next_session.set_on_event(move |event| {
            events.borrow_mut().push(event.clone());
            on_event.try_send(()).ok();
        });
        let waker = self.wake.clone();
        next_session.set_waker(move || {
            waker.try_send(()).ok();
        });
        let mut old = std::mem::replace(&mut *self.session.borrow_mut(), next_session);
        old.set_on_change(|| {});
        old.set_on_event(|_| {});
        old.stop();
        self.reported.borrow_mut().clear();

        self.agent_name = next_agent_name.clone();
        let scroll_to_end = self.source.has_archived_turns();
        self.timeline.update(cx, |timeline, cx| {
            timeline.set_agent_name(next_agent_name.clone(), cx);
            timeline.reload(scroll_to_end, cx);
        });
        self.composer.update(cx, |composer, cx| composer.set_agent_name(next_agent_name, window, cx));
        self.start(None, window, cx);
        cx.notify();
    }

    pub fn timeline(&self) -> &Entity<TimelineView> {
        &self.timeline
    }

    pub fn composer(&self) -> &Entity<ComposerView> {
        &self.composer
    }

    /// The Subagents section above the composer.
    pub fn subagents(&self) -> &Entity<SubagentsPanel> {
        &self.subagents
    }

    /// The id of the subagent currently entered, if any (either full-pane or inside the drawer).
    pub fn open_subagent_id(&self) -> Option<&str> {
        self.open_subagent.as_ref().map(|open| open.snapshot.id.as_str())
    }

    /// The id of the subagent currently active in the side-by-side drawer, if any.
    pub fn drawer_detail_id(&self, cx: &App) -> Option<String> {
        self.drawer.read(cx).active_detail_id().map(str::to_owned)
    }

    /// Toggles the side-by-side Subagents & Orchestration drawer.
    pub fn toggle_subagent_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer_open = !self.drawer_open;
        cx.notify();
    }

    /// Opens subagent `id` inside the side-by-side drawer.
    pub fn open_subagent_in_drawer(
        &mut self,
        id: &str,
        live: Option<(SharedSession, Rc<SessionSource>)>,
        native_timeline: Option<AgentTimeline>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawer_open = true;
        self.drawer.update(cx, |drawer, cx| drawer.open_subagent(id, live, native_timeline, window, cx));
        cx.notify();
    }

    /// Reports a newly delegated subagent to the drawer so its live tab opens immediately.
    pub fn subagent_delegated(
        &mut self,
        task_id: &str,
        live: Option<(SharedSession, Rc<SessionSource>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.drawer_open = true;
        self.drawer.update(cx, |drawer, cx| drawer.delegate_succeeded(task_id, live, window, cx));
        cx.notify();
    }

    /// Shows a delegation error in the drawer's inline form.
    pub fn subagent_delegate_failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.drawer.update(cx, |drawer, cx| drawer.set_delegate_error(error, cx));
    }

    /// Updates a native CLI subagent's transcript inside the side-by-side drawer.
    pub fn set_drawer_native_timeline(
        &mut self,
        id: &str,
        timeline: Option<AgentTimeline>,
        cx: &mut Context<Self>,
    ) {
        self.drawer.update(cx, |drawer, cx| drawer.set_native_timeline(id, timeline, cx));
    }

    /// The timeline shown while viewing an entered subagent.
    pub fn open_subagent_timeline(&self) -> Option<&Entity<TimelineView>> {
        self.open_subagent.as_ref().map(|open| &open.timeline)
    }

    fn active_timeline(&self) -> &Entity<TimelineView> {
        self.open_subagent.as_ref().map_or(&self.timeline, |open| &open.timeline)
    }

    /// The tab agent's subagents, shown above the composer (hidden while there are none). The
    /// panel redraws itself; the chat only lays out again when the section appears or goes or
    /// when the currently entered subagent's snapshot changes.
    pub fn set_subagents(&mut self, subagents: Vec<SubagentSnapshot>, cx: &mut Context<Self>) {
        let was_empty = self.subagents.read(cx).is_empty();
        self.drawer.update(cx, |drawer, cx| drawer.set_subagents(subagents.clone(), cx));
        self.subagents.update(cx, |panel, cx| panel.set_subagents(subagents, cx));
        let mut notify = self.subagents.read(cx).is_empty() != was_empty;
        if let Some(open_id) = self.open_subagent.as_ref().map(|open| open.snapshot.id.clone())
            && let Some(updated) = self.subagents.read(cx).subagent(&open_id).cloned()
        {
            let changed = self.open_subagent.as_ref().is_some_and(|open| open.snapshot != updated);
            if changed {
                let name = updated.name.clone();
                if let Some(open) = &mut self.open_subagent {
                    open.snapshot = updated;
                    if open.timeline.read(cx).agent_name() != name {
                        open.timeline.update(cx, |timeline, cx| timeline.set_agent_name(name, cx));
                    }
                }
                self.sync_open_subagent_timeline(cx);
                notify = true;
            }
        }
        if notify {
            cx.notify();
        }
    }

    /// Enters subagent `id`, showing its own transcript timeline with a header bar to return to
    /// the parent conversation. Returns `false` if `id` is not among the tab's subagents.
    pub fn open_subagent(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(snapshot) = self.subagents.read(cx).subagent(id).cloned() else {
            return false;
        };
        if self.open_subagent.as_ref().is_some_and(|open| open.snapshot.id == id) {
            let handle = self.active_timeline().focus_handle(cx);
            window.focus(&handle, cx);
            cx.emit(ChatViewEvent::FocusRequested);
            return true;
        }
        self.clear_find_state(cx);
        if let Some(prev) = self.open_subagent.take() {
            prev.timeline.update(cx, |timeline, _| timeline.close());
        }
        let source = TranscriptSource::new();
        source.set(ChatThread::default(), subagent_empty_text(&snapshot, false));
        let timeline = cx.new(|cx| TimelineView::new(source.clone(), snapshot.name.clone(), window, cx));
        let handle = timeline.focus_handle(cx);
        self.open_subagent = Some(OpenSubagent { snapshot, source, timeline, last_timeline: None });
        window.focus(&handle, cx);
        cx.emit(ChatViewEvent::FocusRequested);
        cx.emit(ChatViewEvent::SubagentOpened(Some(id.to_owned())));
        cx.notify();
        true
    }

    /// Leaves the entered subagent view and returns to the parent conversation.
    pub fn close_subagent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.open_subagent.take() else {
            return;
        };
        if self.find_open {
            self.find_open = false;
            open.timeline.update(cx, |timeline, cx| timeline.clear_find(cx));
        }
        open.timeline.update(cx, |timeline, _| timeline.close());
        self.focus_composer(window, cx);
        cx.emit(ChatViewEvent::SubagentOpened(None));
        cx.notify();
    }

    /// Supplies the full followed transcript for an entered subagent.
    pub fn set_subagent_timeline(
        &mut self,
        id: &str,
        timeline: Option<AgentTimeline>,
        cx: &mut Context<Self>,
    ) {
        let Some(open) = &mut self.open_subagent else {
            return;
        };
        if open.snapshot.id != id || open.last_timeline == timeline {
            return;
        }
        open.last_timeline = timeline;
        self.sync_open_subagent_timeline(cx);
    }

    fn sync_open_subagent_timeline(&mut self, cx: &mut Context<Self>) {
        if !self.tab_shown || !self.window_visible {
            self.subagent_pending = true;
            return;
        }
        self.refresh_open_subagent(cx);
    }

    fn refresh_open_subagent(&mut self, cx: &mut Context<Self>) {
        self.subagent_pending = false;
        let Some(open) = &self.open_subagent else {
            return;
        };
        let running = open.snapshot.state.is_running();
        let empty = subagent_empty_text(&open.snapshot, open.last_timeline.is_some());
        let thread = open
            .last_timeline
            .as_ref()
            .map(|timeline| ChatThread::from_transcript(timeline, running))
            .unwrap_or_default();
        open.source.set(thread, empty);
        open.timeline.update(cx, |timeline, cx| timeline.reload(false, cx));
    }

    fn clear_find_state(&mut self, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        self.active_timeline().update(cx, |timeline, cx| timeline.clear_find(cx));
    }

    /// Starts the agent on `resuming` (the tab's conversation), else a new conversation.
    pub fn start(&mut self, resuming: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().start(resuming);
        self.render_now(window, cx);
    }

    /// Ends the agent's process; the chat stays, stopped.
    pub fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().stop();
        self.render_now(window, cx);
    }

    /// Starts the agent again on its conversation, or on `fallback` when it never opened one.
    pub fn restart(&mut self, fallback: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().restart(fallback);
        self.render_now(window, cx);
    }

    /// Starts the agent again on its conversation after its account changed.
    pub fn restart_on_new_account(
        &mut self,
        fallback: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.session.borrow_mut().restart_on_new_account(fallback);
        self.render_now(window, cx);
    }

    /// Sends a prompt from outside the chat (the dashboard's or a phone's reply) as the
    /// composer's Return would: it declines a pending approval and steers the turn, else it is
    /// queued while a turn runs.
    pub fn submit_prompt(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let sent = self.session.borrow_mut().reply(text);
        if sent {
            self.timeline.update(cx, |timeline, cx| timeline.jump_to_latest(cx));
        }
        self.render_now(window, cx);
        sent
    }

    /// Starts the conversation of a new thread: `options` (option id, value) are set once it
    /// is open, then `text` goes out as its first message. Without any, the thread keeps the
    /// settings its session was given.
    pub fn submit_opening(
        &mut self,
        options: Vec<(String, String)>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !options.is_empty() {
            self.session.borrow_mut().set_opening_options(options);
        }
        self.submit_prompt(text, window, cx)
    }

    /// Changes one of the agent's session settings from outside the chat (the dashboard's
    /// model and thinking chips).
    pub fn set_option(&mut self, id: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().set_config_option(id, value);
        self.render_now(window, cx);
    }

    /// Ends the agent when the tab goes away.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self.open_subagent.take() {
            open.timeline.update(cx, |timeline, _| timeline.close());
        }
        self.timeline.update(cx, |timeline, _| timeline.close());
        self.subagents.update(cx, |panel, _| panel.close());
        self.composer.update(cx, |composer, cx| composer.close(cx));
        {
            let mut session = self.session.borrow_mut();
            session.set_on_change(|| {});
            session.set_on_event(|_| {});
            session.stop();
        }
        self.reported.borrow_mut().clear();
        self.render_scheduled = None;
        self.render_pending = false;
        self.subagent_pending = false;
        self.return_armed = false;
        self.return_arm_timer = None;
        self.limit_timer = None;
    }

    /// Whether the keyboard is anywhere in the chat: the composer, one of its popovers, or
    /// the conversation. [`Focusable::focus_handle`] is only where it goes when the chat gets
    /// it.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// Whether a menu or card floating over the composer has the keys (the model picker and
    /// the other settings popovers, the `/` and `@` menus, the branch switcher). The host then
    /// passes every key through instead of running its own chords, so ⌘1–⌘9 pick a model
    /// rather than launch an agent.
    pub fn captures_keys(&self, cx: &App) -> bool {
        self.composer.read(cx).captures_keys()
    }

    /// Gives the composer the keyboard.
    pub fn focus_composer(&self, window: &mut Window, cx: &mut App) {
        let editor = self.composer.read(cx).editor.clone();
        editor.update(cx, |editor, cx| editor.focus(window, cx));
    }

    /// Quotes `text` (for example from a terminal selection) into this chat's composer without
    /// submitting, and focuses the composer.
    pub fn quote(&self, text: &str, window: &mut Window, cx: &mut App) {
        self.composer.update(cx, |composer, cx| composer.quote(text, window, cx));
    }

    /// Where images pasted into the composer are kept as files for the agent to read.
    pub fn set_attachments_dir(&self, folder: impl Into<PathBuf>, cx: &mut App) {
        let folder = folder.into();
        self.composer.update(cx, |composer, _| composer.set_attachments_dir(folder));
    }

    /// Sets the remote machine label shown in the composer's bottom metadata bar (`None` = local).
    pub fn set_machine_name(&self, machine: Option<String>, cx: &mut App) {
        self.composer.update(cx, |composer, cx| composer.set_machine_name(machine, cx));
    }

    /// Attaches files to the composer (a drop onto the chat or from the file explorer) and
    /// focuses its editor.
    pub fn attach_files(
        &mut self,
        paths: impl IntoIterator<Item = PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_subagent.is_some() {
            return;
        }
        self.composer.update(cx, |composer, cx| {
            composer.attach_files(paths, cx);
            composer.focus_editor(window, cx);
        });
        cx.emit(ChatViewEvent::FocusRequested);
    }

    /// Puts commented lines of a file or diff into the composer's message. The keyboard stays
    /// where it is: there may be more to comment on.
    pub fn add_line_comment(&mut self, comment: LineComment, cx: &mut Context<Self>) {
        self.composer.update(cx, |composer, cx| composer.add_note(ComposerNote::lines(comment), cx));
    }

    /// Opens the Find-in-Chat bar and focuses its search input.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_open = true;
        let query = self.find_input.read(cx).value().to_string();
        if !query.is_empty() {
            self.active_timeline().update(cx, |timeline, cx| timeline.set_find_query(&query, cx));
        }
        // The previous query comes back selected, so typing starts a new search.
        self.find_input.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    /// Closes the Find-in-Chat bar, clears match highlights, and returns focus to the active
    /// view (the subagent timeline or the composer).
    pub fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        self.active_timeline().update(cx, |timeline, cx| timeline.clear_find(cx));
        if let Some(open) = &self.open_subagent {
            let handle = open.timeline.focus_handle(cx);
            window.focus(&handle, cx);
        } else {
            self.focus_composer(window, cx);
        }
        cx.notify();
    }

    pub fn is_find_open(&self) -> bool {
        self.find_open
    }

    pub fn is_return_armed(&self) -> bool {
        self.return_armed
    }

    #[cfg(test)]
    pub(crate) fn find_input(&self) -> &Entity<InputState> {
        &self.find_input
    }

    /// Whether the chat's own root (not the composer, find bar or conversation) has the keyboard.
    #[cfg(test)]
    pub(crate) fn root_is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    #[cfg(test)]
    pub(crate) fn focus_root(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Escape from anywhere in the chat while the find bar shows: it closes the bar before the
    /// composer would stop the turn with it, unless one of the composer's own menus is open
    /// (Escape closes the topmost thing first).
    fn escape_closes_find(
        &mut self,
        _: &component_input::Escape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.find_open {
            return;
        }
        let composer = self.composer.read(cx);
        let menu_open = composer.slash.is_some()
            || composer.mention.is_some()
            || composer.popover.is_some()
            || composer.branch_switcher.is_some()
            || composer.more_menu.is_some();
        if menu_open {
            return;
        }
        cx.stop_propagation();
        self.close_find(window, cx);
    }

    pub fn find_next(&mut self, cx: &mut Context<Self>) {
        self.active_timeline().update(cx, |timeline, cx| timeline.find_step(true, cx));
        cx.notify();
    }

    pub fn find_prev(&mut self, cx: &mut Context<Self>) {
        self.active_timeline().update(cx, |timeline, cx| timeline.find_step(false, cx));
        cx.notify();
    }

    /// Keep processing messages and delivering events even while the pane is offscreen.
    pub fn set_shown(&mut self, shown: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_shown != shown {
            self.tab_shown = shown;
            self.sync_visibility(window, cx);
        }
    }

    fn sync_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window_visible = window.is_visible();
        if !self.tab_shown || !self.window_visible {
            self.timeline.update(cx, |timeline, _| timeline.release_diff_cache());
            if let Some(open) = &self.open_subagent {
                open.timeline.update(cx, |timeline, _| timeline.release_diff_cache());
            }
            if self.render_scheduled.take().is_some() {
                self.render_pending = true;
            }
            return;
        }
        self.refresh_pending(window, cx);
    }

    /// Flush deferred changes before an explicit offscreen snapshot or on reveal.
    /// Background tabs remain deferred even when their window is captured.
    pub fn refresh_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tab_shown || !(self.render_pending || self.subagent_pending) {
            return;
        }
        if self.subagent_pending {
            self.refresh_open_subagent(cx);
        }
        if std::mem::take(&mut self.render_pending) {
            self.timeline.update(cx, |timeline, cx| timeline.refresh_session(&self.source, cx));
            self.composer.update(cx, |composer, cx| composer.refresh(window, cx));
            let rewound = self.session.borrow_mut().take_rewound_prompt();
            if let Some(message) = rewound {
                self.composer.update(cx, |composer, cx| composer.take_back(&message, window, cx));
            }
        }
        cx.notify();
    }

    /// Applies what the agent said and batches the redraw.
    fn pump(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let yield_ui = self.session.borrow_mut().process_event_batch();
        if yield_ui {
            let _ = self.wake.try_send(());
        }
        self.flush_events(cx);
        self.sync_limit_timer(cx);
        if !self.tab_shown || !window.is_visible() {
            self.render_pending = true;
            return yield_ui;
        }
        if self.render_scheduled.is_some() {
            return yield_ui;
        }
        self.render_scheduled = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RENDER_DELAY).await;
            this.update_in(cx, |this, window, cx| {
                this.render_scheduled = None;
                this.render_now(window, cx);
            })
            .ok();
        }));
        yield_ui
    }

    /// Runs while the turn a usage limit ended is to go on by itself, also in a hidden tab. It
    /// compares the time of day, which a computer that slept in between has right again.
    fn sync_limit_timer(&mut self, cx: &mut Context<Self>) {
        let waits = self.session.borrow().usage_limit().is_some_and(|limit| limit.resumes);
        if !waits {
            self.limit_timer = None;
        } else if self.limit_timer.is_none() {
            self.limit_timer = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(LIMIT_CHECK_INTERVAL).await;
                    let Ok(resumed) = this
                        .update(cx, |this, _| this.session.borrow_mut().resume_if_reset(chrono::Utc::now()))
                    else {
                        break;
                    };
                    if resumed {
                        break;
                    }
                }
            }));
        }
    }

    fn flush_events(&mut self, cx: &mut Context<Self>) {
        let events = std::mem::take(&mut *self.reported.borrow_mut());
        for event in events {
            cx.emit(ChatViewEvent::Agent(event));
        }
    }

    fn render_now(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flush_events(cx);
        self.render_pending = true;
        if window.is_visible() {
            self.refresh_pending(window, cx);
        }
    }

    fn arm_return(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.return_armed = true;
        self.return_arm_timer = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RETURN_TO_TERMINAL_WINDOW).await;
            this.update(cx, |this, cx| {
                this.return_armed = false;
                this.return_arm_timer = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn disarm_return(&mut self, cx: &mut Context<Self>) {
        self.return_arm_timer = None;
        if self.return_armed {
            self.return_armed = false;
            cx.notify();
        }
    }

    fn focused_input_has_selection(&self, window: &Window, cx: &App) -> bool {
        let editor = self.composer.read(cx).editor.read(cx);
        if editor.focus_handle(cx).is_focused(window) && !editor.selected_range().is_empty() {
            return true;
        }
        let find = self.find_input.read(cx);
        find.focus_handle(cx).is_focused(window) && !find.selected_range().is_empty()
    }

    /// Double `Ctrl+C` stops the chat and returns the tab to a plain shell terminal: the first
    /// press arms a brief hint, a second press within [`RETURN_TO_TERMINAL_WINDOW`] emits
    /// [`ChatViewEvent::ReturnToTerminalRequested`], and any other key disarms immediately.
    fn capture_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if is_ctrl_c(event) {
            if !self.return_armed
                && !cfg!(target_os = "macos")
                && self.focused_input_has_selection(window, cx)
            {
                return;
            }
            if event.is_held {
                cx.stop_propagation();
                return;
            }
            cx.stop_propagation();
            if self.return_armed {
                self.disarm_return(cx);
                cx.emit(ChatViewEvent::ReturnToTerminalRequested);
            } else {
                self.arm_return(window, cx);
            }
            return;
        }
        if self.return_armed {
            self.disarm_return(cx);
        }
    }

    fn render_return_hint(&self, t: &SopranoTheme) -> impl IntoElement {
        let fill = if t.is_dark() { t.popover } else { t.background };
        let zoom = t.chat_zoom_factor();
        div()
            .id("agent-chat-return-hint-wrap")
            .absolute()
            .left_0()
            .right_0()
            .bottom(t.cz(10.0))
            .px(t.cz(12.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("agent-chat-return-hint")
                    .debug_selector(|| "agent-chat-return-hint".into())
                    .max_w_full()
                    .h(t.cz(26.0))
                    .px(t.cz(10.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(t.cz(5.0))
                    .rounded(t.cz(13.0))
                    .border_1()
                    .border_color(t.border)
                    .bg(fill)
                    .shadow_md()
                    .overflow_hidden()
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.foreground)
                    .child(icon(IconName::Terminal).size(12.0 * zoom).color(t.muted))
                    .child(div().flex_none().whitespace_nowrap().child("Press"))
                    .child(Keycaps::new([keys::ctrl_c()]).small().scale(zoom))
                    .child(div().min_w_0().truncate().child("again to return to terminal")),
            )
    }

    /// Handles find shortcuts (⌘F / ⌘G / ⇧⌘G), Escape to close find or cancel a running turn,
    /// and forwards plain keys typed in the timeline to the composer.
    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        // ⌘ is Ctrl+Shift and ⇧⌘ Ctrl+Shift+Alt off the Mac, so Shift alone can't tell ⌘G
        // from ⇧⌘G there.
        if keys::is_command(&keystroke.modifiers) && keystroke.key == "f" {
            self.open_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.find_open && keystroke.key == "g" {
            if keys::is_command(&keystroke.modifiers) {
                self.find_next(cx);
                cx.stop_propagation();
                return;
            }
            if keys::is_command_shift(&keystroke.modifiers) {
                self.find_prev(cx);
                cx.stop_propagation();
                return;
            }
        }
        if self.find_open && keystroke.key == "escape" && !keystroke.modifiers.modified() {
            self.close_find(window, cx);
            cx.stop_propagation();
            return;
        }
        if self.open_subagent.is_some() {
            if keystroke.key == "escape" && !keystroke.modifiers.modified() {
                self.close_subagent(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        // The conversation, or the chat itself after a click on its blank gutter, keeps the
        // keyboard for the composer: typing goes there and Escape stops the turn.
        let in_conversation = self.timeline.focus_handle(cx).contains_focused(window, cx)
            || self.focus_handle.is_focused(window);
        if !in_conversation {
            return;
        }
        if keystroke.key == "escape" && *self.session.borrow().phase() == ChatPhase::Working {
            self.session.borrow_mut().cancel();
            self.render_now(window, cx);
            cx.stop_propagation();
            return;
        }
        let Some(typed) =
            keystroke.key_char.clone().filter(|c| !c.is_empty() && !c.chars().any(char::is_control))
        else {
            return;
        };
        if !keys::is_plain(&keystroke.modifiers) {
            return;
        }
        cx.stop_propagation();
        self.composer.update(cx, |composer, cx| composer.type_forwarded(&typed, window, cx));
    }

    fn render_find_bar(&self, t: &SopranoTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let (current, total) = self.active_timeline().read(cx).find_summary();
        let has_query = !self.find_input.read(cx).value().trim().is_empty();
        let count_text = if !has_query {
            String::new()
        } else if total == 0 {
            "No matches".to_owned()
        } else {
            format!("{current} / {total}")
        };
        let fill = if t.is_dark() { t.popover } else { t.background };
        let zoom = t.chat_zoom_factor();
        // At most 310 wide, and never wider than the pane less its margins, so a narrow pane
        // shrinks the input instead of clipping the bar's left side. Before the first paint
        // the pane's width is unknown (0): take the full width then.
        let full = f32::from(t.cz(310.0));
        let pane = f32::from(self.bounds.get().size.width);
        let width = if pane > 0.0 { full.min((pane - 2.0 * f32::from(t.cz(12.0))).max(0.0)) } else { full };
        div()
            .id("agent-chat-find-bar")
            .debug_selector(|| "agent-chat-find-bar".into())
            .absolute()
            .top(t.cz(10.0))
            .right(t.cz(12.0))
            .w(px(width))
            .h(t.cz(34.0))
            .px(t.cz(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(t.cz(6.0))
            .rounded(t.cz(8.0))
            .border_1()
            .border_color(t.border)
            .bg(fill)
            .shadow_md()
            .block_mouse_except_scroll()
            .capture_action(cx.listener(|this, _: &component_input::Escape, window, cx| {
                cx.stop_propagation();
                this.close_find(window, cx);
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(ChatViewEvent::FocusRequested)),
            )
            .child(icon(IconName::Search).size(13.0 * zoom).color(t.muted))
            .child(div().flex_1().min_w_0().child(soprano_ui::controls::scaled_input(
                Input::new(&self.find_input).appearance(false).cleanable(false),
                zoom,
                t,
            )))
            .when(!count_text.is_empty(), |bar| {
                bar.child(
                    div()
                        .flex_none()
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(if total == 0 { t.failed } else { t.muted })
                        .whitespace_nowrap()
                        .child(count_text),
                )
            })
            .child(
                IconButton::new("chat-find-prev", IconName::ChevronUp)
                    .size(IconButtonSize::Pane)
                    .scale(zoom)
                    .tooltip(format!("Previous match ({})", keys::shift_enter()))
                    .disabled(total == 0)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_prev(cx))),
            )
            .child(
                IconButton::new("chat-find-next", IconName::ChevronDown)
                    .size(IconButtonSize::Pane)
                    .scale(zoom)
                    .tooltip(format!("Next match ({})", keys::enter()))
                    .disabled(total == 0)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_next(cx))),
            )
            .child(
                IconButton::new("chat-find-close", IconName::X)
                    .size(IconButtonSize::Pane)
                    .scale(zoom)
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_find(window, cx))),
            )
    }

    fn render_subagent_header(
        &self,
        snapshot: &SubagentSnapshot,
        t: &SopranoTheme,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let zoom = t.chat_zoom_factor();
        let hover = t.hover;
        let started_at = snapshot.started_at.map(SystemTime::from);
        let tip = snapshot.task.clone().unwrap_or_else(|| snapshot.name.clone());
        div()
            .id("chat-subagent-header")
            .debug_selector(|| "chat-subagent-header".into())
            .flex_none()
            .w_full()
            .h(t.cz(40.0))
            .px(t.cz(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(t.cz(8.0))
            .border_b_1()
            .border_color(t.border)
            .bg(t.background)
            .child(
                div()
                    .id("chat-subagent-back")
                    .debug_selector(|| "chat-subagent-back".into())
                    .flex_none()
                    .h(t.cz(26.0))
                    .px(t.cz(8.0))
                    .rounded(t.cz(6.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(t.cz(5.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .tooltip(soprano_ui::tooltip("Back to conversation (Esc)"))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.close_subagent(window, cx);
                    }))
                    .child(icon(IconName::ArrowLeft).size(13.0 * zoom).color(t.muted))
                    .child(
                        div()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::ROW))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child("Back"),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::ROW))
                    .text_color(t.dim)
                    .child("/"),
            )
            .child(
                div()
                    .id("chat-subagent-title")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(t.cz(6.0))
                    .tooltip(soprano_ui::tooltip(tip))
                    .child(icon(IconName::SUBAGENT).size(13.0 * zoom).color(t.muted))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::ROW))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child(snapshot.name.clone()),
                    )
                    .when_some(snapshot.agent_type.clone(), |title, agent_type| {
                        title.child(
                            div()
                                .flex_none()
                                .max_w(t.cz(140.0))
                                .truncate()
                                .font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(text_size::SMALL))
                                .text_color(t.muted)
                                .child(agent_type),
                        )
                    }),
            )
            .child(div().flex_none().child(
                StatusPill::new(Some(StatusPillSpec::for_subagent(snapshot.state, started_at))).scale(zoom),
            ))
    }
}

fn is_ctrl_c(event: &KeyDownEvent) -> bool {
    let keystroke = &event.keystroke;
    let m = &keystroke.modifiers;
    keystroke.key.eq_ignore_ascii_case("c") && m.control && !m.alt && !m.platform && !m.shift && !m.function
}

fn subagent_empty_text(snapshot: &SubagentSnapshot, loaded: bool) -> String {
    if !snapshot.steps_recorded {
        "Its own transcript isn't recorded; only its call and result in the parent conversation.".into()
    } else if !snapshot.has_transcript {
        "This subagent's transcript isn't available on disk.".into()
    } else if loaded {
        if snapshot.state.is_running() {
            "Waiting for activity…".into()
        } else {
            "No messages in this subagent's transcript.".into()
        }
    } else if snapshot.state.is_running() {
        "Waiting for activity…".into()
    } else {
        "Loading transcript…".into()
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(open) = self.open_subagent.as_ref().filter(|open| open.snapshot.state.is_running()) {
            let now = SystemTime::now();
            let subminute =
                open.snapshot.started_at.map(SystemTime::from).is_some_and(|start| {
                    now.duration_since(start).unwrap_or_default() < Duration::from_secs(60)
                });
            let cadence = if subminute {
                soprano_ui::live_time::TickCadence::Second
            } else {
                soprano_ui::live_time::TickCadence::Minute
            };
            soprano_ui::live_time::tick_with_cadence(
                ("subagent-header-time", cx.entity_id()),
                cadence,
                window,
                cx,
            );
        }
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom();
        let width = f32::from(self.bounds.get().size.width) / zoom;
        let gutter = gutter(width);
        let composer_width = lane_width_for(width, t.chat_full_width());
        self.composer.update(cx, |composer, _| composer.set_width(composer_width));
        self.active_timeline().update(cx, |timeline, cx| timeline.set_bottom_inset(t.cz(16.0), cx));
        // The open find bar floats over the top of the conversation it searches: that timeline
        // starts below it, the other (left behind by entering or leaving a subagent) doesn't.
        let find_inset = t.cz(10.0) + t.cz(34.0) + t.cz(8.0);
        let subagent_inset = if self.find_open { find_inset } else { px(0.) };
        let main_inset = if self.open_subagent.is_none() { subagent_inset } else { px(0.) };
        self.timeline.update(cx, |timeline, cx| timeline.set_top_inset(main_inset, cx));
        if let Some(open) = &self.open_subagent {
            open.timeline.update(cx, |timeline, cx| timeline.set_top_inset(subagent_inset, cx));
        }
        let bounds = self.bounds.clone();
        let open_header =
            self.open_subagent.as_ref().map(|open| self.render_subagent_header(&open.snapshot, &t, cx));
        let active_timeline = self.active_timeline().clone();
        let viewing_subagent = self.open_subagent.is_some();
        let chat_column = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
            .children(open_header)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(active_timeline.cached(fill_style()))
                    .when(self.find_open, |view| view.child(self.render_find_bar(&t, cx)))
                    .when(self.return_armed, |view| view.child(self.render_return_hint(&t))),
            )
            .when(!viewing_subagent, |view| {
                view.child(
                    div()
                        .id("agent-chat-bottom")
                        // A click on the blank strip around the composer leaves the keyboard in
                        // it (as Swift's chat did) rather than parking it on the chat root.
                        // The root still reports the click, so no FocusRequested here.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                this.focus_composer(window, cx);
                                window.prevent_default();
                            }),
                        )
                        .flex_none()
                        .w_full()
                        .pt(t.cz(8.0))
                        .pb(t.cz(gutter))
                        .px(t.cz(gutter))
                        .bg(t.background)
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(t.cz(8.0))
                        .when(!self.subagents.read(cx).is_empty() && !self.drawer_open, |area| {
                            area.child(
                                div()
                                    .id("agent-chat-subagents")
                                    .w(t.cz(composer_width))
                                    .block_mouse_except_scroll()
                                    .child(self.subagents.clone()),
                            )
                        })
                        .child(
                            div()
                                .id("agent-chat-composer")
                                .w(t.cz(composer_width))
                                .block_mouse_except_scroll()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|_, _, _, cx| cx.emit(ChatViewEvent::FocusRequested)),
                                )
                                .child(self.composer.clone()),
                        ),
                )
            });
        div()
            .id("agent-chat")
            .key_context("AgentChat")
            .track_focus(&self.focus_handle)
            .capture_action(cx.listener(Self::escape_closes_find))
            .capture_key_down(cx.listener(Self::capture_key_down))
            .on_key_down(cx.listener(Self::key_down))
            // ⌘ turns the composer's queue button into steer wherever the chat has the keyboard
            // (the conversation, the find bar), not only while the composer has it.
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| {
                let held = keys::holds_command(&event.modifiers);
                this.composer.update(cx, |composer, cx| composer.set_alternate_held(held, cx));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(ChatViewEvent::FocusRequested)),
            )
            .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                this.attach_files(dropped.paths().iter().cloned(), window, cx);
            }))
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .overflow_hidden()
            .bg(t.background)
            .child(chat_column)
            .when(self.drawer_open, |root| root.child(self.drawer.clone()))
    }
}
