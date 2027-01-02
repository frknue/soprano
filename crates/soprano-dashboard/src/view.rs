//! The Agent Dashboard view, in Soprano Agents' layout: the thread inbox on the left (search,
//! New Thread, cards under Needs you / Working / Ready / Stopped), and beside it the open
//! thread as a chat — a 52 px header naming project and thread, the conversation in the
//! centered lane, and the floating composer. A new thread is drafted in the same column.

mod chat;
mod sidebar;

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Bounds, ClipboardEntry, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement, IntoElement, Keystroke, MouseButton, ParentElement, PathPromptOptions,
    Pixels, Render, ScrollHandle, Styled, Subscription, Task, Window, canvas, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Enter, InputEvent, InputState, TextareaState};
use soprano_agents::{
    AgentTimeline, AgentTimelineActivity, AgentTranscriptSource, AgentTranscriptStore, ChatThread,
    SubagentSnapshot,
};
use soprano_chat::AgentChatConfigOption;
use soprano_chat_ui::composer_logic::{AvailableChatAgent, MODEL_CATEGORY, ModelChoice};
use soprano_chat_ui::dictation::{Dictation, DictationEvent, spaced_transcript};
use soprano_chat_ui::mentions::{
    ComposerContextInfo, IndexedProjectFile, MENTION_ROW_LIMIT, MentionMenu, MentionToken, index_files,
    index_project_files, matching_indexed_files,
};
use soprano_chat_ui::timeline_view::{gutter, lane_width_for};
use soprano_chat_ui::{
    BranchSwitcher, BranchSwitcherEvent, ModelPicker, ModelPickerContext, ModelPickerEvent, SessionSource,
    SharedSession, SubagentDrawer, SubagentDrawerEvent, TimelineEvent, TimelineSource, TimelineView,
    TranscriptSource,
};
use soprano_model::{SettledThread, Workspace};
use soprano_platform::StateStore;
use soprano_types::{AgentStatus, TerminalTarget};
use soprano_ui::fonts;
use soprano_ui::status::StatusClock;
use soprano_ui::theme::ActiveSopranoTheme;
use soprano_ui::{IconName, Picker, PickerEvent, PickerItem, SopranoTheme};

use crate::attachments::{self, Attachment};
use crate::keys::{KeyAction, KeyFocus, ScrollAmount, key_action};
use crate::state::{self, AgentChoice, AgentList, Controls, DashboardEntry, ProjectChoice, ThreadOption};

/// The inbox's width (Soprano Agents' sidebar); a narrow window takes it down to 40 %.
const SIDEBAR_WIDTH: f32 = 256.0;
const SIDEBAR_MAXIMUM_FRACTION: f32 = 0.4;
/// The band over the inbox and the chat: brand and header, and what the window is moved by.
const TOPBAR_HEIGHT: f32 = 52.0;
/// One J/K line of scrolling.
const LINE_SCROLL: f32 = 48.0;
/// The picker row that asks for any folder.
const CHOOSE_FOLDER_ID: &str = "choose-folder";
/// How long the agent gets to answer a changed setting before it is read back.
const OPTION_READ_DELAY: Duration = Duration::from_millis(200);

/// What the dashboard asks the app shell to do. The dashboard never mutates the workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DashboardEvent {
    /// Return, a double-click or Open: show that exact pane tab in its window.
    Open(TerminalTarget),
    /// `Workspace::stop_agent`.
    Stop(TerminalTarget),
    /// `Workspace::restart_agent`.
    Restart(TerminalTarget),
    /// `Workspace::settle_agent`.
    Settle(TerminalTarget),
    /// Reopen a settled thread from the Settled shelf, optionally sending `prompt`.
    ReopenSettled { id: String, prompt: Option<String> },
    /// Remove a settled thread from the Settled shelf.
    RemoveSettled(String),
    /// Send `text` to that pane tab's agent: typed into its terminal (line breaks become
    /// spaces there), or to the chat session of a chat tab. When it cannot be delivered, call
    /// [`AgentDashboard::reply_failed`].
    Reply { target: TerminalTarget, text: String },
    /// Start an agent in `cwd` with `prompt` as its first message, as a tab of the window
    /// that works on that project (`Workspace::open_thread`); an agent that runs as a chat
    /// starts with `options` (option id, value) set. Answer with
    /// [`AgentDashboard::thread_opened`] or [`AgentDashboard::thread_failed`].
    NewThread { profile_id: String, cwd: String, prompt: String, options: Vec<(String, String)> },
    /// Set the option `id` of that pane tab's chat session to `value` (its model, its
    /// thinking level).
    SetOption { target: TerminalTarget, id: String, value: String },
    /// Ask for any folder for the thread being drafted; answer with
    /// [`AgentDashboard::set_draft_project`].
    ChooseProject,
    /// Pin (`Some(subagent_id)`) or unpin (`None`) a native CLI subagent transcript while the
    /// drawer inspects it.
    InspectSubagent { tab_id: String, subagent_id: Option<String> },
    /// Manually delegate a new cross-provider subagent from the drawer's `+` form.
    DelegateSubagent {
        parent: TerminalTarget,
        provider: String,
        model: Option<String>,
        thinking: Option<String>,
        title: Option<String>,
        task: String,
        worktree: bool,
    },
    /// Send a follow-up message to an orchestrated subagent from its detail composer.
    SubagentFollowUp { task_id: String, message: String },
    /// Stop a running orchestrated subagent.
    CancelSubagent { task_id: String },
    /// Esc on the list or ⌘W: close the dashboard.
    Close,
}

/// Unified subagents (orchestrated + native CLI) for a given parent `tab_id`.
pub type SubagentsProvider = Rc<dyn Fn(&str, &App) -> Vec<SubagentSnapshot>>;
/// Live session and source for an orchestrated subagent `task_id`.
pub type SubagentSessionProvider = Rc<dyn Fn(&str, &App) -> Option<(SharedSession, Rc<SessionSource>)>>;
/// Native CLI subagent transcript for `(parent_tab_id, subagent_id)`.
pub type SubagentTimelineProvider = Rc<dyn Fn(&str, &str, &App) -> Option<AgentTimeline>>;
/// Available chat-capable agents and their models for manual subagent delegation.
pub type AvailableAgentsProvider = Rc<dyn Fn(&App) -> Vec<AvailableChatAgent>>;

/// Whether the exact pane tab's agent can take a message right now.
pub type RepliesProvider = Rc<dyn Fn(&TerminalTarget, &App) -> bool>;
/// A folder's branch when it is not its repository's default (the branch monitor).
pub type BranchProvider = Rc<dyn Fn(&str, &App) -> Option<String>>;
/// The folders a new thread is offered, in the order to list them.
pub type ProjectsProvider = Rc<dyn Fn(&App) -> Vec<ProjectChoice>>;
/// The settings the exact pane tab's chat session offers right now (model, thinking level);
/// none for an agent in its terminal.
pub type ThreadOptionsProvider = Rc<dyn Fn(&TerminalTarget, &App) -> Vec<AgentChatConfigOption>>;
/// The settings a new thread of that agent would offer once the (option id, value) pairs are
/// applied in order, read from a throwaway conversation; none for an agent in its terminal.
pub type DraftOptionsProvider =
    Rc<dyn Fn(&str, Vec<(String, String)>, &mut App) -> Task<Vec<AgentChatConfigOption>>>;

/// What the shell answers that the workspace model does not know.
#[derive(Clone)]
pub struct DashboardHost {
    /// Read for the selected thread when it changes, the workspace notifies, and once a second.
    pub accepts_replies: RepliesProvider,
    pub notable_branch: BranchProvider,
    pub projects: ProjectsProvider,
    /// Read for the selected thread like `accepts_replies`.
    pub thread_options: ThreadOptionsProvider,
    /// Asked when a draft opens, changes its agent, or changes its model.
    pub draft_options: DraftOptionsProvider,
    /// Subagents of a parent tab (orchestrated + native CLI).
    pub subagents: SubagentsProvider,
    /// Live session & source for an orchestrated subagent id.
    pub subagent_session: SubagentSessionProvider,
    /// Read-only transcript for a native CLI subagent `(parent_tab_id, subagent_id)`.
    pub subagent_timeline: SubagentTimelineProvider,
    /// Installed providers and discovered models for manual delegation in the drawer.
    pub available_agents: AvailableAgentsProvider,
    /// Where the agent CLIs keep their transcripts and where `~` points.
    pub home: PathBuf,
    /// Where an image pasted into the composer is kept as a file for its agent to read.
    pub attachments: PathBuf,
    /// App state: the agent the last thread was started with.
    pub state: StateStore,
    /// What the window's own controls take at the inbox's top-left (the macOS traffic
    /// lights); the brand starts after it.
    pub leading_inset: f32,
}

impl DashboardHost {
    pub fn new() -> Self {
        Self {
            accepts_replies: Rc::new(|_, _| false),
            notable_branch: Rc::new(|_, _| None),
            projects: Rc::new(|_| Vec::new()),
            thread_options: Rc::new(|_, _| Vec::new()),
            draft_options: Rc::new(|_, _, _| Task::ready(Vec::new())),
            subagents: Rc::new(|_, _| Vec::new()),
            subagent_session: Rc::new(|_, _| None),
            subagent_timeline: Rc::new(|_, _, _| None),
            available_agents: Rc::new(|_| Vec::new()),
            home: state::default_home(),
            attachments: std::env::temp_dir().join("soprano-attachments"),
            state: StateStore::in_memory(),
            leading_inset: 0.0,
        }
    }

    pub fn accepts_replies(mut self, provider: impl Fn(&TerminalTarget, &App) -> bool + 'static) -> Self {
        self.accepts_replies = Rc::new(provider);
        self
    }

    pub fn notable_branch(mut self, provider: impl Fn(&str, &App) -> Option<String> + 'static) -> Self {
        self.notable_branch = Rc::new(provider);
        self
    }

    pub fn projects(mut self, provider: impl Fn(&App) -> Vec<ProjectChoice> + 'static) -> Self {
        self.projects = Rc::new(provider);
        self
    }

    pub fn thread_options(
        mut self,
        provider: impl Fn(&TerminalTarget, &App) -> Vec<AgentChatConfigOption> + 'static,
    ) -> Self {
        self.thread_options = Rc::new(provider);
        self
    }

    pub fn draft_options(
        mut self,
        provider: impl Fn(&str, Vec<(String, String)>, &mut App) -> Task<Vec<AgentChatConfigOption>> + 'static,
    ) -> Self {
        self.draft_options = Rc::new(provider);
        self
    }

    pub fn subagents(mut self, provider: impl Fn(&str, &App) -> Vec<SubagentSnapshot> + 'static) -> Self {
        self.subagents = Rc::new(provider);
        self
    }

    pub fn subagent_session(
        mut self,
        provider: impl Fn(&str, &App) -> Option<(SharedSession, Rc<SessionSource>)> + 'static,
    ) -> Self {
        self.subagent_session = Rc::new(provider);
        self
    }

    pub fn subagent_timeline(
        mut self,
        provider: impl Fn(&str, &str, &App) -> Option<AgentTimeline> + 'static,
    ) -> Self {
        self.subagent_timeline = Rc::new(provider);
        self
    }

    pub fn available_agents(mut self, provider: impl Fn(&App) -> Vec<AvailableChatAgent> + 'static) -> Self {
        self.available_agents = Rc::new(provider);
        self
    }

    pub fn home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = home.into();
        self
    }

    pub fn attachments(mut self, folder: impl Into<PathBuf>) -> Self {
        self.attachments = folder.into();
        self
    }

    pub fn state(mut self, state: StateStore) -> Self {
        self.state = state;
        self
    }

    pub fn leading_inset(mut self, inset: f32) -> Self {
        self.leading_inset = inset;
        self
    }
}

impl Default for DashboardHost {
    fn default() -> Self {
        Self::new()
    }
}

/// The thread being drafted.
struct Draft {
    project: ProjectChoice,
    agent: AgentChoice,
    /// The window its tab joins; `None`: it opens a window of its own.
    window_title: Option<String>,
    /// The workspace layout `window_title` was read from.
    layout_generation: u64,
    /// Sent to the shell, which has not answered yet.
    launching: bool,
    /// Why the last launch did not happen.
    error: Option<String>,
    /// What the agent offers a new conversation (its model, its thinking level), with what
    /// the thread will start with as the current values; empty until the host answered, and
    /// for an agent in its terminal.
    options: Vec<AgentChatConfigOption>,
    /// The host is still reading what `agent` offers.
    reading: bool,
    /// The host reading `options`.
    _probe: Option<Task<()>>,
}

/// The open `@` file-mention menu together with its cached filtered candidates so renders and
/// Up/Down highlight navigation never rescan `project_files`.
pub(super) struct CachedMentionMenu {
    pub(super) menu: MentionMenu,
    cached_query: String,
    cached_loaded_at: Option<Instant>,
    matches: Vec<String>,
}

/// The Agent Dashboard. Create it with [`AgentDashboard::new`], render it as a window's
/// content, focus it ([`Focusable`]) when it opens and drop it when it closes (that stops
/// following transcripts).
pub struct AgentDashboard {
    workspace: Entity<Workspace>,
    host: DashboardHost,
    list: AgentList,
    settled_threads: Vec<SettledThread>,
    settled_folded: bool,
    selected_settled_id: Option<String>,
    /// Settled thread id currently awaiting host reopen confirmation (`settled_reopened` /
    /// `settled_reopen_failed`) so follow-up keystrokes cannot leak to another live agent.
    reopening_settled_id: Option<String>,
    last_restore_generation: u64,
    /// The inbox's keyboard focus (the dashboard root).
    focus: FocusHandle,
    search: Entity<InputState>,
    editor: Entity<TextareaState>,
    /// The microphone beside the send button.
    dictation: Entity<Dictation>,
    /// The files and pasted images the composer's message brings along.
    attachments: Vec<Attachment>,
    /// Why the last pasted image is not among them.
    attach_error: Option<String>,
    /// The `@` file-mention menu while it shows over the composer.
    pub(super) mention: Option<CachedMentionMenu>,
    mention_scroll: ScrollHandle,
    mention_dismissed: bool,
    project_files: Vec<IndexedProjectFile>,
    project_files_root: Option<PathBuf>,
    project_files_loaded_at: Option<Instant>,
    file_index_task: Option<Task<()>>,
    /// Cached host, folder, checkout kind, and git branch shown beneath the composer card.
    composer_context: ComposerContextInfo,
    draft: Option<Draft>,
    /// The last message could not be delivered: the status and availability it failed under;
    /// either changing clears it.
    send_failed: Option<(Option<AgentStatus>, bool)>,
    /// The thread the chat shows; its unsent text is cleared when another is selected.
    detail_id: Option<String>,
    /// Whether the selected thread's agent takes a message.
    accepts_replies: bool,
    /// The settings the selected thread's chat session offers.
    options: Vec<AgentChatConfigOption>,
    /// Reads `options` back once the agent answered a change.
    _option_read: Option<Task<()>>,
    transcripts: AgentTranscriptStore,
    sources: HashMap<String, AgentTranscriptSource>,
    timelines: HashMap<String, AgentTimeline>,
    transcript_source: Rc<TranscriptSource>,
    timeline: Entity<TimelineView>,
    /// Side-by-side Subagents & Orchestration drawer (toggled via ⇧⌘B or header button).
    subagent_drawer: Entity<SubagentDrawer>,
    drawer_open: bool,
    /// Project folder names by working directory: finding a project walks the disk.
    project_names: HashMap<String, String>,
    list_scroll: ScrollHandle,
    picker: Option<Entity<Picker>>,
    /// The agent, model and effort picker over the composer's chip.
    model_picker: Option<(Entity<ModelPicker>, Subscription)>,
    branch_switcher: Option<(Entity<BranchSwitcher>, Subscription)>,
    /// The chat column, the model chip, and the branch chip as last drawn.
    column_bounds: Rc<Cell<Bounds<Pixels>>>,
    model_chip_bounds: Rc<Cell<Bounds<Pixels>>>,
    branch_bounds: Rc<Cell<Bounds<Pixels>>>,
    now: SystemTime,
    /// 1s timer active only while the dashboard window is visible.
    tick_task: Option<Task<()>>,
    _overlay: Option<Subscription>,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<DashboardEvent> for AgentDashboard {}

impl Focusable for AgentDashboard {
    /// What takes the keyboard when the dashboard opens: the inbox, or the composer when it
    /// opens on a new thread, so the first key typed is the message's first letter.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.draft.is_some() { self.editor.focus_handle(cx) } else { self.focus.clone() }
    }
}

impl AgentDashboard {
    pub fn new(
        workspace: Entity<Workspace>,
        host: DashboardHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, soprano_chat_ui::composer::EDITOR_MAX_LINES)
                .placeholder(state::PLACEHOLDER)
        });
        let transcript_source = TranscriptSource::new();
        let timeline = cx.new(|cx| {
            let source: Rc<dyn TimelineSource> = transcript_source.clone();
            let mut timeline = TimelineView::new(source, "", window, cx);
            // The minimal work log until O.
            timeline.set_detailed(false, cx);
            timeline.set_can_paste_to_terminal(false);
            timeline
        });
        let subagent_drawer = cx.new(|cx| {
            let mut drawer = SubagentDrawer::new(window, cx);
            drawer.set_open(false);
            drawer
        });
        let transcripts = AgentTranscriptStore::with_home(host.home.clone());
        let (changes, mut changed) = futures::channel::mpsc::unbounded::<String>();
        transcripts.set_on_change(move |id| {
            let _ = changes.unbounded_send(id.to_owned());
        });

        let dictation = cx.new(|_| Dictation::new(false));
        let entity = cx.entity().downgrade();
        let subscriptions = vec![
            // Its error is the composer's hint.
            cx.observe(&dictation, |_, _, cx| cx.notify()),
            cx.subscribe_in(&dictation, window, |this, _, event: &DictationEvent, window, cx| match event {
                DictationEvent::Started => this.focus_composer(window, cx),
                DictationEvent::Transcript { text, send } => {
                    let (typed, range) = {
                        let editor = this.editor.read(cx);
                        (editor.value().to_string(), editor.selected_range())
                    };
                    let insert = spaced_transcript(&typed, &range, text);
                    this.editor.update(cx, |editor, cx| editor.replace(insert, window, cx));
                    if send.is_some() {
                        this.send(window, cx);
                    }
                }
            }),
            cx.subscribe_in(&timeline, window, |this, _, event: &TimelineEvent, window, cx| {
                if let TimelineEvent::QuoteRequested(text) = event {
                    this.quote(text, window, cx);
                }
            }),
            cx.observe_in(&workspace, window, |this, _, window, cx| this.refresh(window, cx)),
            cx.subscribe_in(&subagent_drawer, window, |this, _, event: &SubagentDrawerEvent, window, cx| {
                this.handle_drawer_event(event, window, cx);
            }),
            cx.subscribe_in(&search, window, |this, search, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = search.read(cx).value().to_string();
                    this.list.set_query(&query);
                    this.list_scroll.scroll_to_item(0);
                }
                cx.notify();
            }),
            cx.subscribe_in(&editor, window, |this, _, event: &InputEvent, window, cx| {
                // Typing again puts the status hint back in place of "Could not send".
                match event {
                    InputEvent::Change => {
                        this.send_failed = None;
                        this.attach_error = None;
                        if let Some(draft) = &mut this.draft {
                            draft.error = None;
                        }
                        this.sync_mention_menu(window, cx);
                    }
                    InputEvent::Blur => {
                        this.mention = None;
                    }
                    _ => {}
                }
                cx.notify();
            }),
            cx.intercept_keystrokes(move |event, window, cx| {
                let Some(this) = entity.upgrade() else { return };
                if this.update(cx, |this, cx| this.handle_keystroke(&event.keystroke, window, cx)) {
                    cx.stop_propagation();
                }
            }),
            cx.observe_window_visibility(window, |this, visibility, window, cx| {
                if visibility.is_visible() {
                    this.start_tick_loop(window, cx);
                    this.refresh_on_visible(window, cx);
                } else {
                    this.tick_task = None;
                }
            }),
        ];
        let tasks = vec![cx.spawn_in(window, async move |this, cx| {
            while let Some(id) = changed.next().await {
                if this.update_in(cx, |this, window, cx| this.transcript_changed(&id, window, cx)).is_err() {
                    return;
                }
            }
        })];

        let mut dashboard = Self {
            workspace,
            host,
            list: AgentList::default(),
            settled_threads: Vec::new(),
            settled_folded: true,
            selected_settled_id: None,
            reopening_settled_id: None,
            last_restore_generation: 0,
            focus: cx.focus_handle(),
            search,
            editor,
            dictation,
            attachments: Vec::new(),
            attach_error: None,
            mention: None,
            mention_scroll: ScrollHandle::new(),
            mention_dismissed: false,
            project_files: Vec::new(),
            project_files_root: None,
            project_files_loaded_at: None,
            file_index_task: None,
            composer_context: ComposerContextInfo::default(),
            draft: None,
            send_failed: None,
            detail_id: None,
            accepts_replies: false,
            options: Vec::new(),
            _option_read: None,
            transcripts,
            sources: HashMap::new(),
            timelines: HashMap::new(),
            transcript_source,
            timeline,
            subagent_drawer,
            drawer_open: false,
            project_names: HashMap::new(),
            list_scroll: ScrollHandle::new(),
            picker: None,
            model_picker: None,
            branch_switcher: None,
            column_bounds: Rc::new(Cell::new(Bounds::default())),
            model_chip_bounds: Rc::new(Cell::new(Bounds::default())),
            branch_bounds: Rc::new(Cell::new(Bounds::default())),
            now: SystemTime::now(),
            tick_task: None,
            _overlay: None,
            _subscriptions: subscriptions,
            _tasks: tasks,
        };
        dashboard.refresh(window, cx);
        // With no thread to show, the dashboard opens on a new one.
        dashboard.draft_when_empty(window, cx);
        dashboard.sync_composer(window, cx);
        dashboard.start_tick_loop(window, cx);
        dashboard
    }

    // MARK: - Model

    /// Brings the dashboard up to date with the workspace (every model notification).
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_entries(window, cx);
        // The agent of the open thread stopped: its settings can't change any more.
        if self.model_picker.is_some() && !self.can_pick_model() {
            self.close_model_picker(window, cx);
        }
    }

    fn refresh_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = SystemTime::now();
        // `StatusClock` is a global; take it out so the entries can read the workspace alongside.
        let mut clock = std::mem::take(cx.default_global::<StatusClock>());
        let workspace = self.workspace.read(cx);
        let layout_generation = workspace.layout_generation();
        let entries: Vec<DashboardEntry> = workspace
            .agent_dashboard_entries()
            .into_iter()
            .map(|mut entry| {
                let agent = workspace.agent(&entry.pane_id, &entry.tab_id);
                let waiting_reason = agent.and_then(|agent| agent.waiting_reason);
                let since =
                    agent.map_or(now, |agent| clock.since(&agent.id, agent.status, agent.started_at, now));
                entry.branch = entry
                    .cwd
                    .as_deref()
                    .filter(|_| entry.machine.is_none())
                    .and_then(|cwd| (self.host.notable_branch)(cwd, cx));
                let project = project_name(&mut self.project_names, &entry);
                DashboardEntry { entry, waiting_reason, project, since }
            })
            .collect();
        let restore_generation = workspace.workspace_restore_generation();
        let settled_threads = workspace.settled_threads().to_vec();
        let draft_window =
            self.draft.as_ref().filter(|draft| draft.layout_generation != layout_generation).map(|draft| {
                workspace.window_for_thread(&draft.project.path).map(|window| window.title.clone())
            });
        *cx.default_global::<StatusClock>() = clock;
        let restored = restore_generation != self.last_restore_generation;
        self.last_restore_generation = restore_generation;
        let settled_changed = settled_threads != self.settled_threads || restored;
        let prev_settled_conv = self
            .selected_settled_id
            .as_deref()
            .and_then(|id| self.settled_threads.iter().find(|t| t.id == id))
            .map(|t| t.conversation.id.clone());
        self.settled_threads = settled_threads;
        let mut settled_vanished = false;
        if let Some(sel_id) = self.selected_settled_id.as_deref() {
            let still_matches = !restored
                && self.settled_threads.iter().any(|t| {
                    t.id == sel_id && prev_settled_conv.as_deref().is_none_or(|cid| t.conversation.id == cid)
                });
            if !still_matches {
                self.selected_settled_id = None;
                self.reopening_settled_id = None;
                settled_vanished = true;
            }
        }
        // A working agent retitles its tab several times a second (its spinner): most
        // notifications change nothing the dashboard shows.
        if !settled_changed && draft_window.is_none() && self.list.holds(&entries) {
            let accepted = self.accepts_replies;
            self.read_availability(cx);
            if accepted != self.accepts_replies {
                self.sync_composer(window, cx);
                cx.notify();
            }
            return;
        }
        if let (Some(draft), Some(window_title)) = (&mut self.draft, draft_window) {
            draft.window_title = window_title;
            draft.layout_generation = layout_generation;
        }
        self.now = now;
        let had_selection = self.list.selected_id().is_some();
        let selection_moved = self.list.update(entries);
        // The open thread (live or settled) went away or the workspace was restored: return focus
        // to the list and clear unsent text so subsequent typing cannot go to an unrelated agent.
        if settled_vanished || restored {
            self.clear_composer(window, cx);
            if self.editor.focus_handle(cx).contains_focused(window, cx) {
                window.focus(&self.focus, cx);
            }
        } else if selection_moved
            && had_selection
            && self.draft.is_none()
            && self.selected_settled_id.is_none()
            && self.editor.focus_handle(cx).contains_focused(window, cx)
        {
            window.focus(&self.focus, cx);
        }
        self.track_transcripts();
        self.draft_when_empty(window, cx);
        self.sync_detail(window, cx);
        self.refresh_composer_context();
        if selection_moved {
            self.scroll_selection_into_view();
        }
        cx.notify();
    }

    /// Follows the transcripts of the listed agents whose CLI writes one, plus the selected
    /// settled thread (if any).
    fn track_transcripts(&mut self) {
        let mut sources: HashMap<String, AgentTranscriptSource> = self
            .list
            .entries()
            .filter_map(|entry| {
                AgentTranscriptSource::new(&entry.entry.profile_id, entry.entry.conversation.as_ref())
                    .map(|source| (entry.id(), source))
            })
            .collect();
        if let Some(settled) = self.selected_settled()
            && let Some(source) = AgentTranscriptSource::new(&settled.profile_id, Some(&settled.conversation))
        {
            sources.insert(format!("settled:{}", settled.id), source);
        }
        if sources == self.sources {
            return;
        }
        self.timelines
            .retain(|id, _| sources.get(id).is_some_and(|source| self.sources.get(id) == Some(source)));
        for id in sources.keys() {
            if !self.timelines.contains_key(id)
                && let Some(timeline) = self.transcripts.timeline(id)
            {
                self.timelines.insert(id.clone(), timeline);
            }
        }
        self.transcripts.track(sources.clone());
        self.sources = sources;
    }

    fn transcript_changed(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        match self.transcripts.timeline(id) {
            Some(timeline) => self.timelines.insert(id.to_owned(), timeline),
            None => self.timelines.remove(id),
        };
        let active_key = self
            .selected_settled_id
            .as_ref()
            .map(|sid| format!("settled:{sid}"))
            .or_else(|| self.list.selected_id().map(str::to_owned));
        if active_key.as_deref() == Some(id) {
            self.render_timeline(false, window, cx);
        }
        cx.notify();
    }

    fn start_tick_loop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_visible() || self.tick_task.is_some() {
            return;
        }
        self.tick_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    fn refresh_on_visible(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.now = SystemTime::now();
        self.transcripts.refresh();
        self.refresh(window, cx);
        if self.drawer_open {
            self.refresh_subagents(cx);
        }
        cx.notify();
    }

    /// Once a second while visible: live durations, transcripts, and whether the thread takes a
    /// message. Skips unnecessary disk refreshes when idle and skips `cx.notify()` when nothing
    /// visible actually changed.
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_visible() {
            self.tick_task = None;
            return;
        }
        let prev_now = self.now;
        let now = SystemTime::now();
        self.now = now;
        let minute_of = |time: SystemTime| {
            time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or(Duration::ZERO).as_secs() / 60
        };
        let minute_changed = minute_of(now) != minute_of(prev_now);
        let any_active = self
            .list
            .entries()
            .any(|entry| matches!(entry.status(), AgentStatus::Running | AgentStatus::Starting));
        if any_active || minute_changed {
            self.transcripts.refresh();
        }
        let accepted = self.accepts_replies;
        let availability_changed = self.read_availability(cx);
        if accepted != self.accepts_replies {
            self.sync_composer(window, cx);
        }
        let mut subagents_changed = false;
        if self.drawer_open {
            let prev_counts = self.subagent_counts(cx);
            self.refresh_subagents(cx);
            subagents_changed = self.subagent_counts(cx) != prev_counts;
        }
        if availability_changed || subagents_changed || self.time_display_changed(prev_now, now) {
            cx.notify();
        }
    }

    /// Whether advancing `self.now` from `prev` to `now` changes any displayed duration,
    /// relative time, or slow-start composer hint.
    fn time_display_changed(&self, prev: SystemTime, now: SystemTime) -> bool {
        if state::composer_hint(self.selected(), self.accepts_replies, prev)
            != state::composer_hint(self.selected(), self.accepts_replies, now)
        {
            return true;
        }
        for entry in self.list.entries() {
            let prev_secs = prev.duration_since(entry.since).unwrap_or(Duration::ZERO).as_secs();
            let now_secs = now.duration_since(entry.since).unwrap_or(Duration::ZERO).as_secs();
            match entry.status() {
                AgentStatus::Running
                    if (now_secs < 60 && now_secs != prev_secs) || prev_secs / 60 != now_secs / 60 =>
                {
                    return true;
                }
                AgentStatus::Idle | AgentStatus::Stopped if prev_secs / 60 != now_secs / 60 => {
                    return true;
                }
                _ => {}
            }
        }
        if !self.settled_folded || self.list.is_searching() {
            for settled in &self.settled_threads {
                let since = settled.settled_system_time();
                let prev_secs = prev.duration_since(since).unwrap_or(Duration::ZERO).as_secs();
                let now_secs = now.duration_since(since).unwrap_or(Duration::ZERO).as_secs();
                if prev_secs / 60 != now_secs / 60 {
                    return true;
                }
            }
        }
        false
    }

    /// Refreshes the Subagents drawer from the host's live orchestrator and subagent feed.
    pub fn refresh_subagents(&mut self, cx: &mut Context<Self>) {
        let tab_id = self.selected().map(|entry| entry.entry.tab_id.clone());
        let subagents = tab_id.as_deref().map(|id| (self.host.subagents)(id, cx)).unwrap_or_default();
        if !self.drawer_open {
            self.subagent_drawer.update(cx, |drawer, cx| {
                drawer.set_subagents(subagents, cx);
            });
            return;
        }
        let available = (self.host.available_agents)(cx);
        let open_id = self.subagent_drawer.read(cx).active_detail_id().map(str::to_owned);
        let native_timeline = match (tab_id.as_deref(), open_id.as_deref()) {
            (Some(tab), Some(sub)) => (self.host.subagent_timeline)(tab, sub, cx),
            _ => None,
        };
        self.subagent_drawer.update(cx, |drawer, cx| {
            drawer.set_available_agents(available, cx);
            drawer.set_subagents(subagents, cx);
            if let Some(sub_id) = open_id.as_deref() {
                drawer.set_native_timeline(sub_id, native_timeline, cx);
            }
            drawer.refresh_live_timelines(cx);
        });
    }

    /// Reports a newly delegated subagent back to the drawer so its tab opens immediately.
    pub fn subagent_delegated(&mut self, task_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let live = (self.host.subagent_session)(task_id, cx);
        self.drawer_open = true;
        self.subagent_drawer.update(cx, |drawer, _| drawer.set_open(true));
        self.refresh_subagents(cx);
        self.subagent_drawer.update(cx, |drawer, cx| {
            drawer.delegate_succeeded(task_id, live, window, cx);
        });
        cx.notify();
    }

    /// Shows a delegation error on the drawer's inline form.
    pub fn subagent_delegate_failed(&mut self, error: String, cx: &mut Context<Self>) {
        self.subagent_drawer.update(cx, |drawer, cx| drawer.set_delegate_error(error, cx));
    }

    pub(super) fn toggle_subagent_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer_open = !self.drawer_open;
        self.subagent_drawer.update(cx, |drawer, _| drawer.set_open(self.drawer_open));
        if self.drawer_open {
            self.refresh_subagents(cx);
        }
        cx.notify();
    }

    pub(super) fn subagent_counts(&self, cx: &App) -> (usize, usize) {
        let (total, running, _, _, _) = self.subagent_drawer.read(cx).counts();
        (total, running)
    }

    fn handle_drawer_event(
        &mut self,
        event: &SubagentDrawerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SubagentDrawerEvent::OpenRequested(id) => {
                let live = (self.host.subagent_session)(id, cx);
                let native =
                    self.selected().and_then(|e| (self.host.subagent_timeline)(&e.entry.tab_id, id, cx));
                self.subagent_drawer.update(cx, |drawer, cx| {
                    drawer.open_subagent(id, live, native, window, cx);
                });
                if let Some(entry) = self.selected() {
                    cx.emit(DashboardEvent::InspectSubagent {
                        tab_id: entry.entry.tab_id.clone(),
                        subagent_id: Some(id.clone()),
                    });
                }
            }
            SubagentDrawerEvent::InspectChanged(sub_id) => {
                if let Some(entry) = self.selected() {
                    cx.emit(DashboardEvent::InspectSubagent {
                        tab_id: entry.entry.tab_id.clone(),
                        subagent_id: sub_id.clone(),
                    });
                }
            }
            SubagentDrawerEvent::Delegate { provider, model, thinking, title, task, worktree } => {
                if let Some(entry) = self.selected() {
                    cx.emit(DashboardEvent::DelegateSubagent {
                        parent: entry.target(),
                        provider: provider.clone(),
                        model: model.clone(),
                        thinking: thinking.clone(),
                        title: title.clone(),
                        task: task.clone(),
                        worktree: *worktree,
                    });
                } else {
                    self.subagent_delegate_failed("Select a thread before delegating a subagent.".into(), cx);
                }
            }
            SubagentDrawerEvent::SendFollowUp { task_id, message } => {
                cx.emit(DashboardEvent::SubagentFollowUp {
                    task_id: task_id.clone(),
                    message: message.clone(),
                });
            }
            SubagentDrawerEvent::Cancel { task_id } => {
                cx.emit(DashboardEvent::CancelSubagent { task_id: task_id.clone() });
            }
            SubagentDrawerEvent::CloseDrawer => {
                self.drawer_open = false;
                self.subagent_drawer.update(cx, |drawer, _| drawer.set_open(false));
                cx.notify();
            }
        }
    }

    fn selected(&self) -> Option<&DashboardEntry> {
        if self.selected_settled_id.is_some() {
            return None;
        }
        self.list.selected()
    }

    pub(super) fn selected_settled(&self) -> Option<&SettledThread> {
        let id = self.selected_settled_id.as_deref()?;
        self.settled_threads.iter().find(|t| t.id == id)
    }

    pub(super) fn filtered_settled(&self) -> Vec<&SettledThread> {
        let query = self.list.query();
        self.settled_threads.iter().filter(|t| t.matches(query)).collect()
    }

    pub(super) fn select_settled(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        let was_drafting = self.draft.take().is_some();
        self.selected_settled_id = Some(id.to_owned());
        self.reopening_settled_id = None;
        if was_drafting {
            // Returning from a discarded draft to a settled thread must drop the draft's unsent
            // text instead of carrying it into the settled reply composer.
            self.clear_composer(window, cx);
        }
        self.track_transcripts();
        self.transcripts.refresh();
        self.sync_detail(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_settled_fold(&mut self, cx: &mut Context<Self>) {
        self.settled_folded = !self.settled_folded;
        cx.notify();
    }

    pub(super) fn settle_or_reopen_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(settled) = self.selected_settled() {
            let id = settled.id.clone();
            self.reopening_settled_id = Some(id.clone());
            cx.emit(DashboardEvent::ReopenSettled { id, prompt: None });
            cx.notify();
            return;
        }
        if self.draft.is_none()
            && let Some(entry) = self.selected()
            && entry.entry.owns_tab
            && entry.entry.machine.is_none()
        {
            cx.emit(DashboardEvent::Settle(entry.target()));
        }
    }

    /// The shell reopened a settled thread as `target`: select the live thread and drop settled
    /// preview state so follow-up messages go directly to the reopened conversation.
    pub fn settled_reopened(&mut self, target: &TerminalTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_settled_id = None;
        self.reopening_settled_id = None;
        self.draft = None;
        self.refresh_entries(window, cx);
        let id = format!("{}:{}", target.pane_id, target.tab_id);
        self.list.select(&id);
        self.track_transcripts();
        self.sync_detail(window, cx);
        self.scroll_selection_into_view();
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// The shell could not reopen a settled thread: restore any unsent reply text so the user
    /// can retry or copy it.
    pub fn settled_reopen_failed(
        &mut self,
        id: &str,
        text: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.reopening_settled_id.as_deref() == Some(id) {
            self.reopening_settled_id = None;
        }
        if self.settled_threads.iter().any(|t| t.id == id) {
            self.selected_settled_id = Some(id.to_owned());
            if let Some(text) = text
                && self.editor.read(cx).value().is_empty()
            {
                self.editor.update(cx, |editor, cx| editor.set_value(text.to_owned(), window, cx));
            }
            self.sync_composer(window, cx);
            cx.notify();
        }
    }

    /// Whether the selected thread's conversation can be read: its CLI writes a transcript the
    /// dashboard follows.
    fn has_conversation(&self) -> bool {
        self.list.selected_id().is_some_and(|id| self.sources.contains_key(id))
    }

    fn selected_timeline(&self) -> Option<&AgentTimeline> {
        self.list.selected_id().and_then(|id| self.timelines.get(id))
    }

    /// What a thread's agent does right now, or last said: the line under its title.
    fn current_activity(&self, entry: &DashboardEntry) -> Option<AgentTimelineActivity> {
        let now = soprano_agents::Date::from(self.now);
        AgentTimelineActivity::current(self.timelines.get(&entry.id()), entry.status(), now)
    }

    fn controls(&self) -> Controls {
        Controls::new(self.selected(), self.has_conversation(), self.accepts_replies)
    }

    fn read_availability(&mut self, cx: &mut Context<Self>) -> bool {
        let target = self.selected().map(DashboardEntry::target);
        let next_accepts = target.as_ref().is_some_and(|target| (self.host.accepts_replies)(target, cx));
        let next_options =
            target.as_ref().map(|target| (self.host.thread_options)(target, cx)).unwrap_or_default();
        let mut changed = self.accepts_replies != next_accepts || self.options != next_options;
        self.accepts_replies = next_accepts;
        self.options = next_options;
        // A new status or availability puts the status hint back in place of "Could not send".
        if self.send_failed.is_some_and(|state| state != self.reply_state()) {
            self.send_failed = None;
            changed = true;
        }
        changed
    }

    /// What the composer hint depends on: the selected thread's status and whether its agent
    /// takes a message.
    fn reply_state(&self) -> (Option<AgentStatus>, bool) {
        (self.selected().map(DashboardEntry::status), self.accepts_replies)
    }

    /// Follows the selection into the chat column.
    fn sync_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self
            .selected_settled()
            .map(|s| format!("settled:{}:{}:{}", self.last_restore_generation, s.id, s.conversation.id))
            .or_else(|| {
                self.list.selected_id().map(|id| format!("live:{}:{id}", self.last_restore_generation))
            });
        let selection_changed = selected != self.detail_id;
        self.read_availability(cx);
        if selection_changed {
            self.detail_id = selected;
            self.send_failed = None;
            self.subagent_drawer.update(cx, |drawer, cx| drawer.reset_for_parent(cx));
            if self.draft.is_none() {
                self.clear_composer(window, cx);
            }
        }
        self.refresh_subagents(cx);
        let agent_name = self
            .selected_settled()
            .map(|s| s.profile_name.clone())
            .or_else(|| self.selected().map(|entry| entry.entry.profile_name.clone()))
            .unwrap_or_default();
        if self.timeline.read(cx).agent_name() != agent_name {
            self.timeline.update(cx, |timeline, cx| timeline.set_agent_name(agent_name, cx));
        }
        self.sync_composer(window, cx);
        self.render_timeline(selection_changed, window, cx);
    }

    /// Whether the composer takes a message: while a draft is being written, a settled thread is
    /// previewed (replying auto-reopens it), or the open thread's agent takes one.
    pub(super) fn composer_enabled(&self) -> bool {
        if self.selected_settled().is_some() {
            return self.reopening_settled_id.is_none();
        }
        match &self.draft {
            Some(draft) => !draft.launching,
            None => self.controls().reply,
        }
    }

    /// The editor takes text while the composer takes a message.
    fn sync_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let enabled = self.composer_enabled();
        let _ = window;
        self.editor.update(cx, |editor, cx| editor.set_disabled(!enabled, cx));
        // Quoting puts text into the composer.
        self.timeline.update(cx, |timeline, _| timeline.set_has_composer(enabled));
        self.refresh_composer_context();
    }

    /// Hands the transcript to the timeline as turns; the last one runs while the agent works.
    fn render_timeline(&mut self, scroll_to_end: bool, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(settled) = self.selected_settled() {
            let key = format!("settled:{}", settled.id);
            let thread = self
                .timelines
                .get(&key)
                .map(|timeline| ChatThread::from_transcript(timeline, false))
                .unwrap_or_default();
            let empty = if thread.turns.is_empty() {
                "Reply below or click Reopen to continue this settled thread."
            } else {
                ""
            };
            self.transcript_source.set(thread, empty);
            self.timeline.update(cx, |timeline, cx| timeline.reload(scroll_to_end, cx));
            return;
        }
        let Some(entry) = self.selected() else { return };
        let running = state::is_agent_working(Some(entry.status()));
        let empty = state::timeline_empty_text(entry, self.has_conversation());
        let thread = self
            .selected_timeline()
            .map(|timeline| ChatThread::from_transcript(timeline, running))
            .unwrap_or_default();
        self.transcript_source.set(thread, empty);
        self.timeline.update(cx, |timeline, cx| timeline.reload(scroll_to_end, cx));
    }

    // MARK: - Threads

    fn select(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if self.list.is_empty() && self.selected_settled_id.is_some() {
            return;
        }
        let was_settled = self.selected_settled_id.take().is_some();
        self.reopening_settled_id = None;
        self.leave_draft(window, cx);
        if was_settled {
            self.track_transcripts();
        }
        if self.list.select(id) || was_settled {
            self.sync_detail(window, cx);
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: i32, window: &mut Window, cx: &mut Context<Self>) {
        // J/K drive the list even from the conversation; the search field keeps the keyboard
        // while it is typed in.
        if !self.search.focus_handle(cx).contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        if self.list.is_empty() && self.selected_settled_id.is_some() {
            return;
        }
        let was_settled = self.selected_settled_id.take().is_some();
        self.reopening_settled_id = None;
        if was_settled {
            self.track_transcripts();
        }
        // Out of a draft, the first key shows the thread that was open.
        let was_drafting = self.draft.is_some();
        self.leave_draft(window, cx);
        if (!was_drafting && self.list.move_selection(delta)) || was_settled {
            self.sync_detail(window, cx);
        }
        self.scroll_selection_into_view();
        cx.notify();
    }

    fn scroll_selection_into_view(&self) {
        if let Some(row) = self.list.selected_row() {
            self.list_scroll.scroll_to_item(row);
        }
    }

    fn emit_for_selection(
        &self,
        event: impl FnOnce(TerminalTarget) -> DashboardEvent,
        cx: &mut Context<Self>,
    ) {
        if self.draft.is_none()
            && let Some(entry) = self.selected()
        {
            cx.emit(event(entry.target()));
        }
    }

    /// Folds a section's threads away, or shows them again.
    pub fn toggle_fold(&mut self, section: soprano_agents::AgentDashboardSection, cx: &mut Context<Self>) {
        self.list.toggle_fold(section);
        cx.notify();
    }

    /// Narrows the inbox to the threads matching `query`, as typing in the search field does.
    pub fn set_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_value(query.to_owned(), window, cx));
        self.list.set_query(query);
        self.list_scroll.scroll_to_item(0);
        cx.notify();
    }

    /// Replaces what the composer holds.
    pub fn set_composer_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_value(text.to_owned(), window, cx));
        cx.notify();
    }

    /// Adds text quoted from the conversation to what the composer holds, ready for a comment
    /// below it.
    fn quote(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.editor.read(cx).value().trim_end().to_owned();
        let gap = if typed.is_empty() { "" } else { "\n\n" };
        let text = format!("{typed}{gap}{}\n\n", soprano_chat_ui::notes::quoted(text));
        self.editor.update(cx, |editor, cx| {
            editor.set_value(text.clone(), window, cx);
            editor.set_selected_range(text.len()..text.len(), cx);
        });
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn toggle_details(&mut self, cx: &mut Context<Self>) {
        if !self.controls().details || self.draft.is_some() {
            return;
        }
        self.timeline.update(cx, |timeline, cx| {
            let detailed = !timeline.is_detailed();
            timeline.set_detailed(detailed, cx);
        });
        cx.notify();
    }

    fn scroll_text(&mut self, amount: ScrollAmount, cx: &mut Context<Self>) {
        self.timeline.update(cx, |timeline, cx| {
            let delta = match amount {
                ScrollAmount::Lines(count) => px(count as f32 * LINE_SCROLL),
                ScrollAmount::Pages(count) => timeline.page_height() * count as f32,
            };
            timeline.scroll_by(delta, cx);
        });
    }

    fn focus_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer_enabled() {
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
            cx.notify();
        }
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.focus(window, cx));
        cx.notify();
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.set_value("", window, cx));
        self.list.set_query("");
        window.focus(&self.focus, cx);
        self.scroll_selection_into_view();
        cx.notify();
    }

    // MARK: - Composer

    /// Return in the composer: ⇧Return adds a line, Return sends.
    fn on_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            return;
        }
        cx.stop_propagation();
        self.send(window, cx);
    }

    /// Sends what the composer holds: the first message of the drafted thread, or a message to
    /// the open one.
    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // What is being said belongs to the message: it goes out once the transcript is in.
        if self.dictation.read(cx).is_active() {
            self.dictation.update(cx, |dictation, cx| dictation.finish(Some(false), cx));
            return;
        }
        let Some(text) = attachments::message_text(&self.editor.read(cx).value(), &self.attachments) else {
            return;
        };
        if let Some(draft) = &mut self.draft {
            if draft.launching {
                return;
            }
            draft.launching = true;
            draft.error = None;
            draft.agent.remember(&self.host.state);
            let options = ThreadOption::opening(&draft.options);
            ThreadOption::remember(&self.host.state, &draft.agent.profile_id, &options);
            let event = DashboardEvent::NewThread {
                profile_id: draft.agent.profile_id.clone(),
                cwd: draft.project.path.clone(),
                prompt: text,
                options,
            };
            self.sync_composer(window, cx);
            cx.emit(event);
            cx.notify();
            return;
        }
        if let Some(settled) = self.selected_settled() {
            if self.reopening_settled_id.is_some() {
                return;
            }
            let id = settled.id.clone();
            self.reopening_settled_id = Some(id.clone());
            self.attachments.clear();
            self.editor.update(cx, |editor, cx| editor.set_value("", window, cx));
            self.sync_composer(window, cx);
            cx.emit(DashboardEvent::ReopenSettled { id, prompt: Some(text) });
            cx.notify();
            return;
        }
        let Some(target) = self.selected().map(DashboardEntry::target) else { return };
        if !self.controls().reply {
            return;
        }
        self.send_failed = None;
        // Sent: the files stay for the agent to read.
        self.attachments.clear();
        self.editor.update(cx, |editor, cx| editor.set_value("", window, cx));
        self.timeline.update(cx, |timeline, cx| timeline.jump_to_latest(cx));
        cx.emit(DashboardEvent::Reply { target, text });
        cx.notify();
    }

    /// The shell could not deliver a [`DashboardEvent::Reply`]: the text comes back (unless
    /// something new was typed) and the hint says so in the error color.
    pub fn reply_failed(
        &mut self,
        target: &TerminalTarget,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.draft.is_some() || self.selected().map(DashboardEntry::target).as_ref() != Some(target) {
            return;
        }
        if self.editor.read(cx).value().is_empty() {
            self.editor.update(cx, |editor, cx| editor.set_value(text.to_owned(), window, cx));
        }
        // After the text: putting it back counts as typing, which clears the hint.
        self.send_failed = Some(self.reply_state());
        cx.notify();
    }

    // MARK: - Attachments

    /// The files and pasted images the composer's message brings along.
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    /// Adds files to the message, each once (a drop onto the composer, copied files pasted
    /// into it).
    pub fn attach_files(&mut self, paths: impl IntoIterator<Item = PathBuf>, cx: &mut Context<Self>) {
        if !self.composer_enabled() {
            return;
        }
        for path in paths {
            if !self.attachments.iter().any(|attachment| attachment.path == path) {
                self.attachments.push(Attachment::file(path));
            }
        }
        self.attach_error = None;
        cx.notify();
    }

    /// Adds a pasted image (`bytes` in the format `extension` names) to the message, kept as
    /// a file in the host's attachments folder.
    pub fn attach_image(&mut self, extension: &str, bytes: &[u8], cx: &mut Context<Self>) {
        if !self.composer_enabled() {
            return;
        }
        let stored =
            attachments::store_pasted_image(&self.host.attachments, extension, bytes, SystemTime::now());
        self.attach_error = match stored {
            Ok(attachment) => {
                self.attachments.push(attachment);
                None
            }
            Err(error) => Some(format!("Could not keep the pasted image: {error}")),
        };
        cx.notify();
    }

    /// Takes one attachment out of the message again (its ✕).
    pub fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index).discard();
            cx.notify();
        }
    }

    /// A paste into the composer: copied files, or a copied image, become attachments. False
    /// leaves the paste to the editor, which inserts the clipboard's text.
    pub(super) fn paste(&mut self, clipboard: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        let entries = clipboard.entries();
        let files = entries.iter().find_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => Some(paths.paths()),
            _ => None,
        });
        if let Some(files) = files {
            self.attach_files(files.iter().cloned(), cx);
            return true;
        }
        let image = entries.iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(image),
            _ => None,
        });
        match image {
            // An image copied along with text (a table cell, a web selection) pastes as text.
            Some(image) if clipboard.text().is_none() => {
                self.attach_image(image.format.extension(), &image.bytes, cx);
                true
            }
            _ => false,
        }
    }

    /// Gives up what the composer holds unsent: its text, its attachments
    /// and a recording.
    fn clear_composer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor.update(cx, |editor, cx| editor.set_value("", window, cx));
        self.dictation.update(cx, |dictation, cx| dictation.cancel(cx));
        self.attachments.drain(..).for_each(Attachment::discard);
        self.attach_error = None;
        self.mention = None;
        self.mention_dismissed = false;
        if !self.branch_switching(cx) {
            self.branch_switcher = None;
        }
    }

    /// Opens the OS file dialog to attach one or more files/images (`+` button).
    pub(super) fn open_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer_enabled() {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.attach_files(paths, cx);
                    this.focus_composer(window, cx);
                });
            }
        })
        .detach();
    }

    /// Populates the `@` file-mention candidate list directly (also used in tests).
    pub fn set_project_files(&mut self, files: Vec<String>, cx: &mut Context<Self>) {
        self.project_files = index_files(files);
        self.project_files_root = self.active_composer_cwd().map(|(cwd, _)| cwd);
        self.project_files_loaded_at = Some(Instant::now());
        self.refresh_mention_matches();
        cx.notify();
    }

    fn active_composer_cwd(&self) -> Option<(PathBuf, Option<String>)> {
        if let Some(draft) = &self.draft {
            return Some((PathBuf::from(&draft.project.path), None));
        }
        let entry = self.selected()?;
        let cwd = entry.entry.cwd.as_deref()?;
        Some((PathBuf::from(cwd), entry.entry.machine.clone()))
    }

    fn refresh_composer_context(&mut self) {
        self.composer_context = match self.active_composer_cwd() {
            Some((cwd, machine)) => ComposerContextInfo::from_cwd(&cwd, machine.as_deref()),
            None => ComposerContextInfo::default(),
        };
    }

    pub(super) fn can_switch_branch(&self) -> bool {
        self.composer_context.branch.is_some()
            && self.active_composer_cwd().is_some_and(|(_, machine)| machine.is_none())
    }

    /// Whether the branch switcher is open with a checkout running: it stays until git answers,
    /// or the checkout's result (the new branch, or why git refused) would be lost.
    fn branch_switching(&self, cx: &App) -> bool {
        self.branch_switcher.as_ref().is_some_and(|(switcher, _)| switcher.read(cx).is_switching())
    }

    pub(super) fn toggle_branch_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.branch_switching(cx) {
            return;
        }
        if self.branch_switcher.take().is_some() {
            self.focus_composer(window, cx);
            cx.notify();
            return;
        }
        let Some((cwd, None)) = self.active_composer_cwd() else { return };
        if self.composer_context.branch.is_none() {
            return;
        }
        self.picker = None;
        self.model_picker = None;
        self._overlay = None;
        self.mention = None;
        let anchor = self.branch_bounds.get();
        let switcher = cx.new(|cx| BranchSwitcher::new(cwd, anchor, false, window, cx));
        // The card follows the chip through a resize or a zoom change.
        switcher.update(cx, |switcher, _| switcher.set_anchor_cell(self.branch_bounds.clone()));
        let subscription =
            cx.subscribe_in(&switcher, window, |this, _, event: &BranchSwitcherEvent, window, cx| {
                this.branch_switcher = None;
                if matches!(event, BranchSwitcherEvent::Switched(_)) {
                    this.refresh_composer_context();
                }
                this.focus_composer(window, cx);
                cx.notify();
            });
        self.branch_switcher = Some((switcher, subscription));
        cx.notify();
    }

    fn ensure_project_files(&mut self, cx: &mut Context<Self>) {
        let Some((cwd, _)) = self.active_composer_cwd() else { return };
        let fresh = self.project_files_root.as_ref() == Some(&cwd)
            && self.project_files_loaded_at.is_some_and(|at| at.elapsed() < Duration::from_secs(10));
        if fresh || self.file_index_task.is_some() {
            return;
        }
        let target_cwd = cwd.clone();
        self.file_index_task = Some(cx.spawn(async move |this, cx| {
            let files = cx.background_executor().spawn(async move { index_project_files(&target_cwd) }).await;
            let _ = this.update(cx, |this, cx| {
                this.project_files = files;
                this.project_files_root = Some(cwd);
                this.project_files_loaded_at = Some(Instant::now());
                this.file_index_task = None;
                this.refresh_mention_matches();
                cx.notify();
            });
        }));
    }

    fn refresh_mention_matches(&mut self) {
        let Some(cached) = self.mention.as_mut() else { return };
        if cached.cached_loaded_at == self.project_files_loaded_at
            && cached.cached_query == cached.menu.token.query
        {
            return;
        }
        let matches: Vec<String> =
            matching_indexed_files(&self.project_files, &cached.menu.token.query, MENTION_ROW_LIMIT)
                .into_iter()
                .map(str::to_owned)
                .collect();
        let kept = cached.menu.highlighted_path.clone();
        let highlighted = kept
            .and_then(|path| matches.iter().position(|candidate| candidate == &path))
            .or((!matches.is_empty()).then_some(0));
        cached.menu.highlighted = highlighted;
        cached.menu.highlighted_path = highlighted.and_then(|h| matches.get(h)).cloned();
        cached.cached_query = cached.menu.token.query.clone();
        cached.cached_loaded_at = self.project_files_loaded_at;
        cached.matches = matches;
        if let Some(index) = highlighted {
            self.mention_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn sync_mention_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.composer_enabled() {
            self.mention = None;
            return;
        }
        let (text, selection) = {
            let editor = self.editor.read(cx);
            (editor.value().to_string(), editor.selected_range())
        };
        let token = selection.is_empty().then(|| MentionToken::at(&text, selection.start)).flatten();
        let Some(token) = token else {
            self.mention_dismissed = false;
            self.mention = None;
            return;
        };
        let focused = self.editor.focus_handle(cx).is_focused(window);
        if self.mention_dismissed || !focused {
            self.mention = None;
            return;
        }
        self.ensure_project_files(cx);
        let cache_hit = self.mention.as_ref().is_some_and(|cached| {
            cached.cached_query == token.query && cached.cached_loaded_at == self.project_files_loaded_at
        });
        if cache_hit {
            if let Some(cached) = self.mention.as_mut()
                && cached.menu.token != token
            {
                cached.menu.token = token;
            }
            return;
        }
        let matches: Vec<String> =
            matching_indexed_files(&self.project_files, &token.query, MENTION_ROW_LIMIT)
                .into_iter()
                .map(str::to_owned)
                .collect();
        let kept = match &self.mention {
            Some(cached) if cached.menu.token == token => cached.menu.highlighted_path.clone(),
            _ => None,
        };
        let highlighted = kept
            .and_then(|path| matches.iter().position(|candidate| candidate == &path))
            .or((!matches.is_empty()).then_some(0));
        let changed = self
            .mention
            .as_ref()
            .is_none_or(|cached| cached.menu.token != token || cached.menu.highlighted != highlighted);
        let highlighted_path = highlighted.and_then(|h| matches.get(h)).cloned();
        let cached_query = token.query.clone();
        self.mention = Some(CachedMentionMenu {
            menu: MentionMenu { token, highlighted, highlighted_path },
            cached_query,
            cached_loaded_at: self.project_files_loaded_at,
            matches,
        });
        if changed && let Some(index) = highlighted {
            self.mention_scroll.scroll_to_item(index);
        }
    }

    pub(super) fn shown_mentions(&self) -> &[String] {
        match &self.mention {
            Some(cached) => &cached.matches,
            None => &[],
        }
    }

    pub(super) fn set_mention_highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(cached) = self.mention.as_mut() {
            let path = cached.matches.get(index).cloned();
            if cached.menu.highlighted == Some(index) && cached.menu.highlighted_path == path {
                return;
            }
            cached.menu.highlighted = Some(index);
            cached.menu.highlighted_path = path;
            self.mention_scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    fn move_mention_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.shown_mentions().len();
        if count == 0 {
            return;
        }
        let current = self.mention.as_ref().and_then(|c| c.menu.highlighted);
        let current = current.map_or(if delta > 0 { -1 } else { count as isize }, |h| h as isize);
        self.set_mention_highlight((current + delta).clamp(0, count as isize - 1) as usize, cx);
    }

    pub(super) fn insert_mention(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cached) = self.mention.take() else { return };
        let text = self.editor.read(cx).value().to_string();
        let (range, insert) = cached.menu.token.replacement(path, &text);
        let mut edited = String::with_capacity(text.len() + insert.len());
        edited.push_str(&text[..range.start]);
        edited.push_str(&insert);
        edited.push_str(&text[range.end.min(text.len())..]);
        let caret = range.start + insert.len();
        self.editor.update(cx, |editor, cx| {
            editor.set_value(edited, window, cx);
            editor.set_selected_range(caret..caret, cx);
        });
        self.mention_dismissed = true;
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn choose_highlighted_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(path) =
            self.mention.as_ref().and_then(|c| c.menu.highlighted.and_then(|h| c.matches.get(h))).cloned()
        else {
            return false;
        };
        self.insert_mention(&path, window, cx);
        true
    }

    fn dismiss_mention_menu(&mut self, cx: &mut Context<Self>) {
        self.mention_dismissed = true;
        self.mention = None;
        cx.notify();
    }

    // MARK: - New thread

    /// Opens the draft of a new thread (N, ⌘N, the pencil button) and gives its composer the
    /// keyboard.
    pub fn new_thread(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.list.is_empty() && self.selected_settled_id.is_some() {
            return;
        }
        let was_settled = self.selected_settled_id.take().is_some();
        self.reopening_settled_id = None;
        if was_settled {
            self.track_transcripts();
        }
        if self.draft.is_none() {
            self.start_draft(cx);
            self.clear_composer(window, cx);
        }
        self.sync_composer(window, cx);
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// A draft in the open thread's project, else where the workspace's active tab works,
    /// else the home folder; with the agent the last thread started with.
    fn start_draft(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = AgentChoice::initial(&self.host.state) else { return };
        let workspace = self.workspace.read(cx);
        let folder = self
            .selected()
            .filter(|entry| entry.entry.machine.is_none())
            .and_then(|entry| entry.entry.cwd.clone())
            .or_else(|| {
                workspace
                    .active_working_directory()
                    .filter(|_| workspace.machine_of_pane(workspace.active_pane_id()).is_none())
            });
        let path = match folder {
            Some(folder) => Workspace::project_root(&folder),
            None => self.host.home.clone(),
        };
        self.draft = Some(Draft {
            project: ProjectChoice::at(path.to_string_lossy().into_owned()),
            agent,
            window_title: None,
            layout_generation: 0,
            launching: false,
            error: None,
            options: Vec::new(),
            reading: false,
            _probe: None,
        });
        self.read_draft_window(cx);
        self.read_draft_options(None, cx);
    }

    /// Which window the drafted thread's tab would join.
    fn read_draft_window(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else { return };
        let workspace = self.workspace.read(cx);
        draft.window_title =
            workspace.window_for_thread(&draft.project.path).map(|window| window.title.clone());
        draft.layout_generation = workspace.layout_generation();
    }

    /// Gives a draft up for the open thread; a draft the shell is starting stays, and so does
    /// the only thing there is to show.
    fn leave_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.list.is_empty() || self.draft.as_ref().is_none_or(|draft| draft.launching) {
            return;
        }
        self.draft = None;
        self.clear_composer(window, cx);
        self.sync_composer(window, cx);
        self.render_timeline(true, window, cx);
        cx.notify();
    }

    /// The folder the drafted thread works in (the project picker, or the shell's answer to
    /// [`DashboardEvent::ChooseProject`]).
    pub fn set_draft_project(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else { return };
        if draft.launching {
            return;
        }
        draft.project = ProjectChoice::at(path);
        draft.error = None;
        self.read_draft_window(cx);
        self.refresh_composer_context();
        self.focus_composer(window, cx);
        cx.notify();
    }

    fn set_draft_agent(&mut self, agent: AgentChoice, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.draft
            && !draft.launching
            && draft.agent != agent
        {
            draft.agent = agent;
            draft.options.clear();
            self.read_draft_options(None, cx);
            cx.notify();
        }
    }

    /// Drafts the thread for another agent on the model picked from it. The host is asked for the
    /// model's thinking levels; until it answers, the draft shows the models it knew before.
    fn set_draft_model(&mut self, choice: &ModelChoice, cx: &mut Context<Self>) {
        if self.draft.as_ref().is_none_or(|draft| draft.launching) {
            return;
        }
        let agents = self.picker_agents(cx);
        let models = agents.into_iter().find(|agent| agent.profile_id == choice.profile_id);
        let mut opening = ThreadOption::remembered(&self.host.state, &choice.profile_id);
        opening.retain(|(id, _)| *id != choice.option_id);
        opening.insert(0, (choice.option_id.clone(), choice.value.value.clone()));
        let Some(draft) = &mut self.draft else { return };
        draft.agent = AgentChoice { profile_id: choice.profile_id.clone() };
        draft.options = vec![AgentChatConfigOption {
            id: choice.option_id.clone(),
            name: "Model".into(),
            category: Some(MODEL_CATEGORY.into()),
            current_value: choice.value.value.clone(),
            values: models.map(|agent| agent.models).unwrap_or_default(),
        }];
        self.read_draft_options(Some(opening), cx);
        cx.notify();
    }

    /// Asks the host what the draft's agent offers a new conversation that starts with
    /// `opening`, else with what the agent's last thread started with.
    fn read_draft_options(&mut self, opening: Option<Vec<(String, String)>>, cx: &mut Context<Self>) {
        let Some(draft) = &mut self.draft else { return };
        let profile_id = draft.agent.profile_id.clone();
        let opening = opening.unwrap_or_else(|| ThreadOption::remembered(&self.host.state, &profile_id));
        let reading = (self.host.draft_options)(&profile_id, opening, cx);
        draft.reading = true;
        draft._probe = Some(cx.spawn(async move |this, cx| {
            let mut options = reading.await;
            let _ = this.update(cx, |this, cx| {
                // An agent that did not answer leaves what was offered before.
                let Some(draft) = this.draft.as_mut().filter(|draft| draft.agent.profile_id == profile_id)
                else {
                    return;
                };
                draft.reading = false;
                cx.notify();
                if !options.is_empty() {
                    // The answer takes a moment: what was picked meanwhile stands where the
                    // agent still offers it.
                    for (id, value) in ThreadOption::opening(&draft.options) {
                        ThreadOption::choose(&mut options, &id, &value);
                    }
                    draft.options = options;
                }
            });
        }));
    }

    /// The settings the composer offers: the drafted thread's, else the open thread's.
    pub fn composer_options(&self) -> &[AgentChatConfigOption] {
        match &self.draft {
            Some(draft) => &draft.options,
            None => &self.options,
        }
    }

    /// Whether a setting can be changed now: not while the draft is being started, and only
    /// while the open thread's agent runs.
    fn options_enabled(&self) -> bool {
        match &self.draft {
            Some(draft) => !draft.launching,
            None => self.accepts_replies,
        }
    }

    /// Sets the option `id` of the drafted or open thread to `value`.
    pub fn pick_option(&mut self, id: &str, value: &str, cx: &mut Context<Self>) {
        if !self.options_enabled() {
            return;
        }
        if let Some(draft) = &mut self.draft {
            let was_model = ThreadOption::Model.of(&draft.options).is_some_and(|option| option.id == id);
            if ThreadOption::choose(&mut draft.options, id, value) && was_model {
                // Another model thinks in other levels: ask what it offers.
                let opening = ThreadOption::opening(&draft.options);
                self.read_draft_options(Some(opening), cx);
            }
            cx.notify();
            return;
        }
        let Some(target) = self.selected().map(DashboardEntry::target) else { return };
        if !ThreadOption::choose(&mut self.options, id, value) {
            return;
        }
        cx.emit(DashboardEvent::SetOption { target, id: id.to_owned(), value: value.to_owned() });
        self._option_read = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(OPTION_READ_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.read_availability(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// With no thread to show, the chat column holds a new one, ready to type: an empty
    /// column would also leave the keyboard nowhere.
    fn draft_when_empty(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.list.is_empty() || self.draft.is_some() || self.selected_settled_id.is_some() {
            return;
        }
        self.start_draft(cx);
        if self.draft.is_some() {
            self.clear_composer(window, cx);
            self.editor.update(cx, |editor, cx| {
                editor.set_disabled(false, cx);
                editor.focus(window, cx);
            });
        }
    }

    /// The shell opened the drafted thread as `target`: the draft gives way to it, and the
    /// keyboard goes back to the inbox (its agent is still starting and takes no message yet).
    pub fn thread_opened(&mut self, target: &TerminalTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.draft = None;
        // Sent with the thread's first message: the files stay for the agent to read.
        self.attachments.clear();
        self.editor.update(cx, |editor, cx| editor.set_value("", window, cx));
        self.refresh(window, cx);
        self.list.select(&format!("{}:{}", target.pane_id, target.tab_id));
        self.draft_when_empty(window, cx);
        if self.draft.is_none() {
            window.focus(&self.focus, cx);
        }
        self.sync_detail(window, cx);
        self.scroll_selection_into_view();
        cx.notify();
    }

    /// The shell could not open the drafted thread: the draft stays as written and says why.
    pub fn thread_failed(&mut self, message: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = &mut self.draft {
            draft.launching = false;
            draft.error = Some(message.to_owned());
        }
        self.sync_composer(window, cx);
        cx.notify();
    }

    /// The project picker over the dashboard (a click on the draft's project): the host's
    /// folders, then any folder.
    pub fn open_project_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.as_ref().is_none_or(|draft| draft.launching) {
            return;
        }
        let mut items: Vec<PickerItem> = (self.host.projects)(cx)
            .into_iter()
            .map(|project| {
                PickerItem::new(format!("project:{}", project.path), project.name)
                    .icon(IconName::Folder)
                    .description(soprano_platform::paths::abbreviate_home_in(
                        std::path::Path::new(&project.path),
                        &self.host.home,
                    ))
            })
            .collect();
        items.push(
            PickerItem::new(CHOOSE_FOLDER_ID, "Choose Folder…")
                .icon(IconName::FolderPlus)
                .description("Start the thread in any folder"),
        );
        let picker = Picker::new(items, window, cx);
        picker.update(cx, |picker, cx| picker.set_placeholder("Search projects…", window, cx));
        self._overlay = Some(cx.subscribe_in(&picker, window, |this, _, event: &PickerEvent, window, cx| {
            this.picker = None;
            this._overlay = None;
            if let PickerEvent::Confirmed { id, .. } = event {
                match id.strip_prefix("project:") {
                    Some(path) => this.set_draft_project(path, window, cx),
                    None => cx.emit(DashboardEvent::ChooseProject),
                }
            }
            cx.notify();
        }));
        self.picker = Some(picker);
        cx.notify();
    }

    /// The agents the model picker offers: those a drafted thread can start with and the models
    /// known of each; an open thread keeps its agent.
    fn picker_agents(&self, cx: &App) -> Vec<AvailableChatAgent> {
        if self.draft.is_none() {
            return Vec::new();
        }
        let known = (self.host.available_agents)(cx);
        AgentChoice::all()
            .into_iter()
            .map(|choice| {
                known.iter().find(|agent| agent.profile_id == choice.profile_id).cloned().unwrap_or_else(
                    || AvailableChatAgent {
                        name: choice.name(),
                        profile_id: choice.profile_id,
                        model_option_id: None,
                        models: Vec::new(),
                    },
                )
            })
            .collect()
    }

    /// The composer's agent, as (profile id, name).
    fn composer_agent(&self) -> Option<(String, String)> {
        match &self.draft {
            Some(draft) => Some((draft.agent.profile_id.clone(), draft.agent.name())),
            None => self
                .selected()
                .map(|entry| (entry.entry.profile_id.clone(), entry.entry.profile_name.clone())),
        }
    }

    /// Whether the chip has something to pick: a draft its agent, a thread its model or level.
    fn can_pick_model(&self) -> bool {
        self.options_enabled()
            && (self.draft.is_some()
                || ThreadOption::ALL.iter().any(|kind| kind.of(self.composer_options()).is_some()))
    }

    fn model_picker_context(&self, cx: &App) -> ModelPickerContext {
        let (profile_id, agent_name) = self.composer_agent().unwrap_or_default();
        ModelPickerContext {
            profile_id,
            agent_name,
            options: self.composer_options().to_vec(),
            agents: self.picker_agents(cx),
            can_switch: self.draft.is_some(),
            loading: self.draft.as_ref().is_some_and(|draft| draft.reading),
        }
    }

    /// The agent, model and effort picker over the composer's chip (a click on it, ⇧⌘M).
    pub fn open_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_pick_model() || self.model_picker.is_some() {
            return;
        }
        let context = self.model_picker_context(cx);
        // The composer's footer keeps the window's zoom, and so does its picker.
        let picker = cx.new(|cx| ModelPicker::new(context, false, window, cx));
        let subscription = cx.subscribe_in(&picker, window, Self::on_model_picker);
        self.model_picker = Some((picker, subscription));
        cx.notify();
    }

    /// The picker with the keyboard on the model's effort levels (⇧⌘E).
    pub fn open_effort_levels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if ThreadOption::Thinking.of(self.composer_options()).is_none() {
            return;
        }
        self.open_model_picker(window, cx);
        if let Some((picker, _)) = &self.model_picker {
            picker.update(cx, |picker, cx| picker.focus_effort_levels(window, cx));
        }
    }

    fn toggle_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model_picker.is_some() {
            self.close_model_picker(window, cx);
        } else {
            self.open_model_picker(window, cx);
        }
    }

    /// Closes the picker; the keyboard goes back to the composer, where the message goes.
    fn close_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model_picker.take().is_none() {
            return;
        }
        if self.composer_enabled() {
            self.focus_composer(window, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn on_model_picker(
        &mut self,
        picker: &Entity<ModelPicker>,
        event: &ModelPickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let switched = match event {
            ModelPickerEvent::PickModel(choice) if choice.is_current_agent => {
                self.pick_option(&choice.option_id, &choice.value.value, cx);
                false
            }
            ModelPickerEvent::PickModel(choice) => {
                self.set_draft_model(choice, cx);
                true
            }
            ModelPickerEvent::PickEffort { id, value } => {
                self.pick_option(id, value, cx);
                false
            }
            ModelPickerEvent::SwitchAgent(profile_id) => {
                self.set_draft_agent(AgentChoice { profile_id: profile_id.clone() }, cx);
                true
            }
            ModelPickerEvent::Dismiss => {
                self.close_model_picker(window, cx);
                false
            }
        };
        if switched {
            let context = self.model_picker_context(cx);
            picker.update(cx, |picker, cx| {
                picker.set_context(context);
                picker.show_current_agent(window, cx);
            });
        }
    }

    // MARK: - Keyboard

    /// Runs the dashboard shortcut for `keystroke` while the keyboard is anywhere inside the
    /// dashboard. Returns whether it was one.
    fn handle_keystroke(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // A picker or the branch switcher over the dashboard takes every key.
        if self.picker.is_some()
            || self.model_picker.is_some()
            || self.branch_switcher.is_some()
            || !self.focus.contains_focused(window, cx)
        {
            return false;
        }
        let focus = if self.editor.focus_handle(cx).contains_focused(window, cx) {
            KeyFocus::Composer
        } else if self.search.focus_handle(cx).contains_focused(window, cx) {
            KeyFocus::Search
        } else {
            KeyFocus::List
        };
        if focus == KeyFocus::Composer
            && self.mention.is_some()
            && !keystroke.modifiers.platform
            && !keystroke.modifiers.control
            && !keystroke.modifiers.alt
        {
            match keystroke.key.as_str() {
                "escape" => {
                    self.dismiss_mention_menu(cx);
                    return true;
                }
                "up" => {
                    self.move_mention_highlight(-1, cx);
                    return true;
                }
                "down" => {
                    self.move_mention_highlight(1, cx);
                    return true;
                }
                "tab" => {
                    if !self.choose_highlighted_mention(window, cx) {
                        self.dismiss_mention_menu(cx);
                    }
                    return true;
                }
                "enter" if !keystroke.modifiers.shift => {
                    if !self.choose_highlighted_mention(window, cx) {
                        self.dismiss_mention_menu(cx);
                    }
                    return true;
                }
                _ => {}
            }
        }
        let Some(action) = key_action(keystroke, focus) else { return false };
        self.perform(action, window, cx);
        true
    }

    /// Runs one keyboard action.
    pub fn perform(&mut self, action: KeyAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            KeyAction::Dismiss => {
                // Esc first gives up a draft; with nothing else to show it closes the window.
                let drafting = self.draft.as_ref().is_some_and(|draft| !draft.launching);
                if drafting && !self.list.is_empty() {
                    self.leave_draft(window, cx);
                } else {
                    cx.emit(DashboardEvent::Close);
                }
            }
            KeyAction::Move(delta) => self.move_selection(delta, window, cx),
            KeyAction::Activate => self.emit_for_selection(DashboardEvent::Open, cx),
            KeyAction::FocusComposer => self.focus_composer(window, cx),
            // Esc in the composer first discards a recording.
            KeyAction::FocusList if self.dictation.update(cx, |d, cx| d.cancel(cx)) => {}
            KeyAction::FocusList => {
                window.focus(&self.focus, cx);
                cx.notify();
            }
            KeyAction::FocusSearch => self.focus_search(window, cx),
            KeyAction::ClearSearch => self.clear_search(window, cx),
            KeyAction::NewThread => self.new_thread(window, cx),
            KeyAction::PickModel => self.open_model_picker(window, cx),
            KeyAction::PickThinking => self.open_effort_levels(window, cx),
            KeyAction::ToggleSubagents => self.toggle_subagent_drawer(cx),
            KeyAction::Settle => self.settle_or_reopen_selected(cx),
            KeyAction::Scroll(amount) => self.scroll_text(amount, cx),
            KeyAction::JumpTurn(direction) => {
                self.timeline.update(cx, |timeline, cx| timeline.jump_to_message(direction, cx));
            }
            KeyAction::ToggleDetails => self.toggle_details(cx),
            KeyAction::FollowLatest => self.timeline.update(cx, |timeline, cx| timeline.jump_to_latest(cx)),
        }
    }

    // MARK: - Reading (for the shell and tests)

    /// The inbox.
    pub fn list(&self) -> &AgentList {
        &self.list
    }

    pub fn timeline_view(&self) -> &Entity<TimelineView> {
        &self.timeline
    }

    /// The composer's text.
    pub fn composer_text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// Whether a new thread is being drafted.
    pub fn is_drafting(&self) -> bool {
        self.draft.is_some()
    }

    /// The folder and agent the drafted thread starts with.
    pub fn draft_choice(&self) -> Option<(&ProjectChoice, &AgentChoice)> {
        self.draft.as_ref().map(|draft| (&draft.project, &draft.agent))
    }

    /// The line beside the send button: why nothing can be sent, or what went wrong; empty
    /// otherwise. The flag marks an error.
    pub fn composer_hint(&self) -> (String, bool) {
        if let Some(error) = &self.attach_error {
            return (error.clone(), true);
        }
        if let Some(draft) = &self.draft {
            return match (&draft.error, draft.launching) {
                (Some(error), _) => (error.clone(), true),
                (None, true) => (format!("Starting {}…", draft.agent.name()), false),
                (None, false) => (String::new(), false),
            };
        }
        if self.send_failed.is_some() {
            return (state::SEND_FAILED.to_owned(), true);
        }
        (state::composer_hint(self.selected(), self.accepts_replies, self.now).to_owned(), false)
    }
}

/// The folder name of the project `entry` works in: its checkout's on this computer, the
/// folder's own on a machine; empty without a folder.
fn project_name(names: &mut HashMap<String, String>, entry: &soprano_model::AgentDashboardEntry) -> String {
    let Some(cwd) = entry.cwd.as_deref() else { return String::new() };
    if entry.machine.is_some() {
        return ProjectChoice::at(cwd).name;
    }
    names
        .entry(cwd.to_owned())
        .or_insert_with(|| {
            ProjectChoice::at(Workspace::project_root(cwd).to_string_lossy().into_owned()).name
        })
        .clone()
}

// MARK: - Rendering

impl Render for AgentDashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme().clone();
        div()
            .id("agent-dashboard")
            .key_context("AgentDashboard")
            .track_focus(&self.focus)
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .font_family(fonts::UI_FONT_FAMILY)
            .text_size(theme.z(soprano_chat_ui::widgets::text_size::BODY))
            .child(self.render_sidebar(&theme, window, cx))
            .child(self.render_chat(&theme, window, cx))
            .when(self.drawer_open, |root| root.child(self.subagent_drawer.clone()))
            .children(self.picker.clone())
            .children(self.render_model_picker(&theme, cx))
            .children(self.branch_switcher.as_ref().map(|(switcher, _)| switcher.clone()))
    }
}

impl AgentDashboard {
    /// The chat column's page gutter and lane width in chat-zoom units (draw them with
    /// [`SopranoTheme::cz`]), from its last drawn width: the timeline sizes its rows the same
    /// way, so the composer stays on the conversation's lane at every chat zoom.
    fn lane(&self, theme: &SopranoTheme) -> (f32, f32) {
        let width = f32::from(self.column_bounds.get().size.width) / theme.chat_zoom();
        // Before the first layout the column has no width; the lane cap stands in.
        if width <= 0.0 {
            return (soprano_chat_ui::timeline_view::GUTTER, soprano_chat_ui::timeline_view::CHAT_MAX_WIDTH);
        }
        (gutter(width), lane_width_for(width, theme.chat_full_width()))
    }
}

/// A band the window is moved by: mouse-down drags it, a double-click zooms it.
fn drag_region<E: InteractiveElement>(element: E) -> E {
    element.on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count >= 2 {
            window.zoom_window();
        } else {
            window.start_window_move();
        }
    })
}

/// Records where `bounds` is drawn, as an invisible layer over its parent.
fn measure(bounds: &Rc<Cell<Bounds<Pixels>>>) -> impl IntoElement {
    let bounds = bounds.clone();
    canvas(move |drawn, _, _| bounds.set(drawn), |_, _, _, _| {}).absolute().size_full()
}

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
