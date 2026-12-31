//! What each pane tab shows, the non-visual half of `Views/SplitTreeView.swift`.
//!
//! Content entities are cached by exact pane/tab target and survive layout rebuilds: a tab's
//! terminal is never recreated because the split tree changed, a window was switched away from,
//! or a tab moved to the back. Content goes away only when its tab does (or a restored
//! workspace replaces every tab). Terminal reports flow back into the workspace here: titles,
//! folders, running commands, agent input and exits, closes, copy mode.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use gpui::{
    AnyView, App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};
use soprano_accounts::AccountProvider;
use soprano_browser::{BrowserEvent, BrowserView};
use soprano_chat::ChatPhase;
use soprano_chat::session::{AgentChatConfigOption, AgentChatEvent, ConfigOptionValue};
use soprano_chat_ui::{AvailableChatAgent, ChatView, ChatViewEvent};
use soprano_editor::{
    DiffEvent, DiffView, DocumentsEvent, EditorDocuments, EditorEvent, EditorView, LineComment,
    MarkdownReaderView, ReaderEvent,
};
use soprano_ipc::AgentEventState;
use soprano_launch::{
    AgentRequest, LaunchContext, LaunchSpec, RemoteProgram, RemoteTarget, remote_kill_command,
    remote_session_name, ssh_arguments,
};
use soprano_model::file_url;
use soprano_model::{PaneTab, PaneType, TerminalLifecycleAction, WorkspaceChange, WorkspaceEvent};
use soprano_platform::StateStore;
use soprano_term::ClipboardConfirmationCoordinator;
use soprano_term::program_resume::ProgramResume;
use soprano_term::{
    ClipboardRequest, TerminalEvent, TerminalLaunch, TerminalSettings, TerminalTheme, TerminalView,
};
use soprano_text::DocumentId;
use soprano_types::TerminalTarget;
use soprano_types::{AgentCatalog, AgentConversation, AgentStatus, KeybindingState, Machine};

use crate::shell::{CloseTarget, Command, Shell, dispatch};
use crate::subagents::SubagentFeed;
use crate::workspace::{WorkspaceHandle, WorkspaceUpdate};

/// Seconds between samples of which terminals are running a command (Swift
/// `runningCommandSampleInterval`). Shell integration reports the end of a command at once;
/// the sample catches the start.
pub const RUNNING_COMMAND_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// How long, and with what progressive backoff, a command that just started is checked for being an agent.
const TYPED_AGENT_WATCH: Duration = Duration::from_secs(3);
const TYPED_AGENT_BACKOFF: [Duration; 4] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(350),
];
/// How long a starting Codex agent may stay "starting" before it counts as ready.
pub const CODEX_READINESS_DELAY: Duration = Duration::from_millis(2500);
/// How long an agent gets to say what a new thread would offer: its login shell starts first.
const THREAD_OPTIONS_TIMEOUT: Duration = Duration::from_secs(20);
const CHAT_CONFIG_CACHE_KEY: &str = "soprano-chat-config-options";
/// The model and thinking level last picked in a chat, per chat agent profile id.
const LAST_CHAT_OPTIONS_KEY: &str = "soprano-chat-last-options";
/// How long a fresh shell opened from Chat UI via double `Ctrl+C` drops follow-up `Ctrl+C`
/// presses (unless another key is typed first) so extra taps from habit cannot abort startup.
const RETURN_TO_TERMINAL_CTRL_C_GRACE: Duration = Duration::from_millis(1500);

/// One tab's content.
#[derive(Clone)]
pub enum PaneContent {
    Terminal(Entity<TerminalView>),
    Browser(Entity<BrowserView>),
    /// A chat tab: the agent's ACP session in the chat view.
    Chat(Entity<ChatView>),
    /// A file in the code editor.
    Editor(Entity<EditorView<TerminalTarget>>),
    /// The git diff of a file.
    Diff(Entity<DiffView>),
    /// A Markdown reader.
    Reader(Entity<MarkdownReaderView>),
    /// An agent tab whose agent was stopped before this view existed: no process runs until
    /// it is restarted (Swift's surface-less terminal view).
    Stopped,
    /// The content could not start; the pane shows why.
    Failed(SharedString),
}

impl PaneContent {
    pub fn view(&self) -> Option<AnyView> {
        match self {
            PaneContent::Terminal(view) => Some(view.clone().into()),
            PaneContent::Browser(view) => Some(view.clone().into()),
            PaneContent::Chat(view) => Some(view.clone().into()),
            PaneContent::Editor(view) => Some(view.clone().into()),
            PaneContent::Diff(view) => Some(view.clone().into()),
            PaneContent::Reader(view) => Some(view.clone().into()),
            PaneContent::Stopped | PaneContent::Failed(_) => None,
        }
    }

    /// Whether the keyboard is anywhere in this content. A chat's [`Self::focus_handle`] is
    /// its composer; its popovers and its conversation take the keyboard too.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        match self {
            PaneContent::Chat(view) => view.read(cx).contains_focused(window, cx),
            _ => self.focus_handle(cx).is_some_and(|handle| handle.contains_focused(window, cx)),
        }
    }

    pub fn focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        match self {
            PaneContent::Terminal(view) => Some(view.focus_handle(cx)),
            PaneContent::Browser(view) => Some(view.focus_handle(cx)),
            PaneContent::Chat(view) => Some(view.focus_handle(cx)),
            PaneContent::Editor(view) => Some(view.focus_handle(cx)),
            PaneContent::Diff(view) => Some(view.focus_handle(cx)),
            PaneContent::Reader(view) => Some(view.focus_handle(cx)),
            PaneContent::Stopped | PaneContent::Failed(_) => None,
        }
    }

    /// What has the keyboard when this content does, for the chords content keeps
    /// (`focusedContent(of:)`): an editor keeps ⌘F, ⌘G, ⇧⌘G and ⌘S.
    pub fn focused_content(&self) -> soprano_keys::FocusedContent {
        match self {
            PaneContent::Terminal(_) => soprano_keys::FocusedContent::Terminal,
            PaneContent::Browser(_) => soprano_keys::FocusedContent::Browser,
            PaneContent::Editor(_) => soprano_keys::FocusedContent::Editor,
            PaneContent::Chat(_) => soprano_keys::FocusedContent::Chat,
            _ => soprano_keys::FocusedContent::Other,
        }
    }

    pub fn terminal(&self) -> Option<&Entity<TerminalView>> {
        match self {
            PaneContent::Terminal(view) => Some(view),
            _ => None,
        }
    }

    pub fn chat(&self) -> Option<&Entity<ChatView>> {
        match self {
            PaneContent::Chat(view) => Some(view),
            _ => None,
        }
    }
}

/// What has the keyboard among `contents`. A chat counts as a whole, not only its composer
/// (its focus handle): its find field, conversation and popovers keep the chat's chords too,
/// so ⇧⌘G in the find field steps back through the matches.
fn focused_content_of<'a>(
    contents: impl IntoIterator<Item = &'a PaneContent>,
    window: &Window,
    cx: &App,
) -> soprano_keys::FocusedContent {
    contents
        .into_iter()
        .find(|content| content.contains_focused(window, cx))
        .map_or(soprano_keys::FocusedContent::Other, PaneContent::focused_content)
}

/// Starts terminals; tests swap in one that never spawns a shell.
pub trait TerminalFactory {
    fn create(
        &self,
        launch: TerminalLaunch,
        settings: TerminalSettings,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<Entity<TerminalView>>;

    /// Restarts `view` with `launch` (Swift `recreateSurface`); false when it could not start.
    fn restart(&self, view: &Entity<TerminalView>, launch: TerminalLaunch, cx: &mut App) -> bool;

    /// Runs `argv` in the background, without a terminal (ending a tab's program on its
    /// machine over ssh).
    fn run_detached(&self, argv: Vec<String>);
}

/// The real factory: a PTY with the launch's process.
pub struct PtyTerminals;

impl TerminalFactory for PtyTerminals {
    fn create(
        &self,
        launch: TerminalLaunch,
        settings: TerminalSettings,
        window: &mut Window,
        cx: &mut App,
    ) -> anyhow::Result<Entity<TerminalView>> {
        TerminalView::spawn(launch, settings, window, cx)
    }

    fn restart(&self, view: &Entity<TerminalView>, launch: TerminalLaunch, cx: &mut App) -> bool {
        view.update(cx, |view, cx| view.restart(launch, cx)).is_ok()
    }

    fn run_detached(&self, argv: Vec<String>) {
        let Some((program, arguments)) = argv.split_first() else { return };
        let spawned = std::process::Command::new(program)
            .args(arguments)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match spawned {
            // Reaped off the UI thread; ssh gives up on an unreachable machine by itself.
            Ok(mut child) => drop(std::thread::spawn(move || child.wait())),
            Err(error) => tracing::warn!("cannot run {program}: {error}"),
        }
    }
}

/// What the main view handles for the content layer.
#[derive(Clone, Debug)]
pub enum ContentEvent {
    /// A terminal entered or left copy mode (the status bar's mode).
    CopyModeChanged(KeybindingState),
    /// A terminal needs a clipboard confirmation.
    ClipboardConfirmation { terminal: Entity<TerminalView>, request: ClipboardRequest },
    /// A program posted a desktop notification (OSC 9 / 777).
    DesktopNotification { target: TerminalTarget, title: String, body: String },
    /// A program reported its status (OSC 7501): agents on a remote machine, through
    /// Soprano's helper there, and programs that speak the protocol.
    ProgramStatus { target: TerminalTarget, status: soprano_types::program_status::ProgramStatus },
    /// A program reported, signed with its pane's token, the command that resumes it
    /// (OSC 7577): see [`record_program_resume`].
    ProgramResume { target: TerminalTarget, resume: ProgramResume },
    /// A chat tab's agent reported a status the way a hook does (`AgentEventPayload`).
    ChatStatus(soprano_ipc::AgentEvent),
    /// A chat is moving on to another session. Keep the last one available in History.
    ChatHistory(Box<soprano_agents::AgentSessionSummary>),
    /// A terminal or a chat took the keyboard (clears its attention and delivered banners).
    SurfaceFocused(TerminalTarget),
    /// A terminal was destroyed or restarted: its pending clipboard prompts are denied.
    TerminalDestroyed(u64),
    /// User chose "Quote in reply" on selected terminal output.
    QuoteInReply { target: TerminalTarget, text: String },
    /// User chose "Paste into terminal" on a chat selection or command block.
    PasteIntoTerminal(String),
    /// Something to tell the user in a toast (no room for a file's tab, …).
    ShowError(String),
}

/// Which tab shows which editor document, and which documents have unsaved changes: what
/// the workspace's close-confirmation predicate (which must be `Send + Sync`) reads.
#[derive(Clone, Debug, Default)]
pub struct UnsavedEditors {
    shown: Vec<(TerminalTarget, DocumentId)>,
    dirty: HashSet<DocumentId>,
}

impl UnsavedEditors {
    pub fn new(shown: Vec<(TerminalTarget, DocumentId)>, dirty: HashSet<DocumentId>) -> Self {
        Self { shown, dirty }
    }

    /// Whether any open document has unsaved changes (a system quit on macOS asks first).
    #[cfg(target_os = "macos")]
    pub fn has_unsaved(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Whether closing `targets` loses unsaved changes: a dirty document no tab outside
    /// `targets` still shows (`EditorDocumentStore::unsaved_when_closing` is not empty).
    pub fn loses_changes(&self, targets: &[TerminalTarget]) -> bool {
        self.shown.iter().any(|(target, document)| {
            targets.contains(target)
                && self.dirty.contains(document)
                && !self.shown.iter().any(|(other, shown)| shown == document && !targets.contains(other))
        })
    }
}

pub type SharedUnsaved = Arc<Mutex<UnsavedEditors>>;

/// The workspace predicate asking before tabs with unsaved editor changes close.
pub fn close_confirmation(unsaved: SharedUnsaved) -> soprano_model::CloseConfirmation {
    Box::new(move |targets| unsaved.lock().unwrap_or_else(|e| e.into_inner()).loses_changes(targets))
}

pub struct ContentHost {
    workspace: WorkspaceHandle,
    shell: Entity<Shell>,
    terminals: Rc<dyn TerminalFactory>,
    launch_context: LaunchContext,
    /// What new terminals start with; `font_size` is the app-wide zoom.
    terminal_settings: TerminalSettings,
    /// The configured font size ⌘0 goes back to.
    configured_font_size: f32,
    documents: Entity<EditorDocuments<TerminalTarget>>,
    state: StateStore,
    unsaved: SharedUnsaved,
    clipboard: Option<Rc<ClipboardConfirmationCoordinator>>,
    contents: HashMap<TerminalTarget, PaneContent>,
    subscriptions: HashMap<TerminalTarget, Subscription>,
    /// Every tab's remote session (tmux session name → machine) as of the last update: one
    /// that disappears had its tab closed, and ends on the machine too.
    remote_sessions: HashMap<String, Machine>,
    /// The chat last worked in: comments on files and diffs go to it while its session shows.
    last_chat: Option<TerminalTarget>,
    /// Tabs whose next launch is a restart.
    restarting: HashSet<TerminalTarget>,
    /// Running chat tabs waiting to restart with newly selected provider credentials once idle.
    pending_account_restarts: HashSet<TerminalTarget>,
    /// Tabs whose `Chat` view is being replaced by a plain shell after double `Ctrl+C`.
    returning_from_chat: HashSet<TerminalTarget>,
    last_restore_generation: u64,
    /// Last synced `(maximized_pane_id, visible_targets)` so status/title-only workspace updates
    /// can skip redundant orphan pruning, visibility syncs, and notifications.
    last_visible_state: Option<(Option<String>, Vec<TerminalTarget>)>,
    copy_mode_target: Option<TerminalTarget>,
    /// The subagent monitor chat views show their tab agent's subagents from.
    subagents: Option<(Entity<SubagentFeed>, Subscription)>,
    /// The app-wide cross-provider orchestrator for manual delegation and live subagent detail.
    orchestrator: Option<Entity<crate::orchestrator::Orchestrator>>,
    /// Installed chat-capable agent profile ids in catalog order (`None` until discovered).
    installed_chat_agents: Option<Vec<String>>,
    /// Cached config options (models, effort levels, permission modes) per chat agent profile id,
    /// persisted in `StateStore` and updated from live sessions so new chats render interactive
    /// composer chips immediately and cross-agent model search works without re-probing.
    chat_config_cache: HashMap<String, Vec<AgentChatConfigOption>>,
    /// Profile ids whose models are currently being probed in the background.
    #[cfg_attr(test, allow(dead_code))]
    probing_chat_models: HashSet<String>,
    agent_discovery_started: bool,
    _bus: Subscription,
    _documents: Subscription,
    _sampler: Option<Task<()>>,
}
impl EventEmitter<ContentEvent> for ContentHost {}

impl ContentHost {
    /// Also installs the workspace's close-confirmation predicate: closing tabs whose editor
    /// documents have unsaved changes returns `CloseOutcome::NeedsConfirmation`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        workspace: WorkspaceHandle,
        shell: Entity<Shell>,
        terminals: Rc<dyn TerminalFactory>,
        launch_context: LaunchContext,
        terminal_settings: TerminalSettings,
        documents: Entity<EditorDocuments<TerminalTarget>>,
        state: StateStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let bus = cx.subscribe_in(&workspace.bus, window, |host, _, update: &WorkspaceUpdate, window, cx| {
            host.handle_update(update, window, cx);
        });
        let documents_subscription = cx.subscribe(&documents, |host, _, event: &DocumentsEvent, cx| {
            if let DocumentsEvent::Changed { .. } = event {
                host.refresh_unsaved(cx);
            }
        });
        let unsaved: SharedUnsaved = Arc::default();
        let predicate = close_confirmation(unsaved.clone());
        workspace.model.update(cx, |ws, _| ws.set_close_confirmation(Some(predicate)));
        let last_restore_generation = workspace.read(cx).workspace_restore_generation();
        let chat_config_cache = state.get(CHAT_CONFIG_CACHE_KEY).unwrap_or_default();
        let mut host = Self {
            workspace,
            shell,
            terminals,
            launch_context,
            configured_font_size: terminal_settings.font_size,
            terminal_settings,
            documents,
            state,
            unsaved,
            clipboard: None,
            contents: HashMap::new(),
            subscriptions: HashMap::new(),
            remote_sessions: HashMap::new(),
            last_chat: None,
            restarting: HashSet::new(),
            pending_account_restarts: HashSet::new(),
            returning_from_chat: HashSet::new(),
            last_restore_generation,
            last_visible_state: None,
            copy_mode_target: None,
            subagents: None,
            orchestrator: None,
            installed_chat_agents: None,
            chat_config_cache,
            probing_chat_models: HashSet::new(),
            agent_discovery_started: false,
            _bus: bus,
            _documents: documents_subscription,
            _sampler: None,
        };
        host.remote_sessions = host.current_remote_sessions(cx);
        host.capture_login_shell_env_async(cx);
        host.sync_visible_contents(window, cx);
        host.last_visible_state = Some(host.visible_content_state(cx));
        host.sync_comment_targets(cx);
        host
    }

    /// Captures the user's login-shell environment once on a background thread so subsequent
    /// chat sessions can spawn directly without paying interactive shell startup on every tab.
    fn capture_login_shell_env_async(&self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            let _ = cx;
        }
        #[cfg(not(test))]
        {
            if self.launch_context.shell_env.is_some() {
                return;
            }
            let login_shell = self.launch_context.login_shell.clone();
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move { soprano_launch::capture_login_shell_env(&login_shell) })
                    .await;
                if let Some(env) = captured {
                    let _ = this.update(cx, |host, _| {
                        host.launch_context.shell_env = Some(env);
                    });
                }
            })
            .detach();
        }
    }

    /// The unsaved-documents mirror (Send + Sync, for the model and the system quit check).
    pub fn unsaved(&self) -> SharedUnsaved {
        self.unsaved.clone()
    }

    pub fn documents(&self) -> &Entity<EditorDocuments<TerminalTarget>> {
        &self.documents
    }

    /// The app's clipboard prompt queue, handed to every terminal (existing and future) so a
    /// destroyed terminal withdraws its own prompts.
    pub fn set_clipboard_coordinator(
        &mut self,
        coordinator: Rc<ClipboardConfirmationCoordinator>,
        cx: &mut Context<Self>,
    ) {
        for content in self.contents.values() {
            if let PaneContent::Terminal(view) = content {
                let coordinator = coordinator.clone();
                view.update(cx, |view, _| view.set_clipboard_coordinator(Some(coordinator)));
            }
        }
        self.clipboard = Some(coordinator);
    }

    /// Where chat views read their agent's subagents: each gets its tab's now and on every
    /// change, new chat views when they open.
    pub fn set_subagent_feed(&mut self, feed: Entity<SubagentFeed>, cx: &mut Context<Self>) {
        let subscription = cx.observe(&feed, |host, _, cx| host.push_subagents(cx));
        self.subagents = Some((feed, subscription));
        self.push_subagents(cx);
    }

    pub fn set_orchestrator(
        &mut self,
        orchestrator: Entity<crate::orchestrator::Orchestrator>,
        _cx: &mut Context<Self>,
    ) {
        self.orchestrator = Some(orchestrator);
    }

    fn push_subagents(&self, cx: &mut Context<Self>) {
        let Some((feed, _)) = &self.subagents else { return };
        let now = SystemTime::now();
        for (target, content) in &self.contents {
            if let PaneContent::Chat(view) = content {
                let subagents = feed.read(cx).subagents(&target.tab_id, now, cx);
                let open_id = view.read(cx).open_subagent_id().map(str::to_owned);
                let drawer_id = view.read(cx).drawer_detail_id(cx);
                let timeline = open_id.as_deref().and_then(|id| feed.read(cx).timeline(&target.tab_id, id));
                let drawer_timeline =
                    drawer_id.as_deref().and_then(|id| feed.read(cx).timeline(&target.tab_id, id));
                view.update(cx, |view, cx| {
                    view.set_subagents(subagents, cx);
                    if let Some(id) = open_id.as_deref() {
                        view.set_subagent_timeline(id, timeline, cx);
                    }
                    if let Some(id) = drawer_id.as_deref() {
                        view.set_drawer_native_timeline(id, drawer_timeline, cx);
                    }
                });
            }
        }
    }

    #[cfg(feature = "visual-snapshot")]
    pub fn prepare_snapshot(&self, window: &mut Window, cx: &mut Context<Self>) {
        for chat in self.contents.values().filter_map(PaneContent::chat) {
            chat.update(cx, |chat, cx| chat.refresh_pending(window, cx));
        }
    }

    /// The Chat UI view hosted for `target`, when the tab runs in Chat UI.
    pub fn chat_for(&self, target: &TerminalTarget) -> Option<Entity<ChatView>> {
        match self.contents.get(target)? {
            PaneContent::Chat(view) => Some(view.clone()),
            _ => None,
        }
    }

    /// Mirrors which tab shows which editor document and which are dirty for the predicate.
    fn refresh_unsaved(&mut self, cx: &App) {
        let documents = self.documents.read(cx);
        let shown: Vec<(TerminalTarget, DocumentId)> = self
            .contents
            .iter()
            .filter_map(|(target, content)| match content {
                PaneContent::Editor(view) => Some((target.clone(), view.read(cx).document_id())),
                _ => None,
            })
            .collect();
        let dirty = shown
            .iter()
            .map(|(_, id)| *id)
            .filter(|id| documents.document(*id).is_some_and(|d| d.is_dirty()))
            .collect();
        *self.unsaved.lock().unwrap_or_else(|e| e.into_inner()) = UnsavedEditors::new(shown, dirty);
    }

    /// Samples running commands every second (the app does this; tests drive it by hand).
    pub fn start_sampling(&mut self, cx: &mut Context<Self>) {
        self._sampler = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(RUNNING_COMMAND_SAMPLE_INTERVAL).await;
                if this.update(cx, |this, cx| this.sample_running_commands(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    pub fn content(&self, target: &TerminalTarget) -> Option<&PaneContent> {
        self.contents.get(target)
    }

    /// The content of `pane_id`'s active tab.
    pub fn active_content(&self, pane_id: &str, cx: &App) -> Option<&PaneContent> {
        let tab = self.workspace.read(cx).pane(pane_id)?.active_tab()?;
        self.contents.get(&TerminalTarget::new(pane_id, &tab.id))
    }

    /// The terminal of the focused pane's active tab.
    pub fn active_terminal(&self, cx: &App) -> Option<Entity<TerminalView>> {
        let pane_id = self.workspace.read(cx).active_pane_id().to_owned();
        self.active_content(&pane_id, cx)?.terminal().cloned()
    }

    /// The chat view of the focused pane's active tab.
    pub fn active_chat(&self, cx: &App) -> Option<Entity<ChatView>> {
        let pane_id = self.workspace.read(cx).active_pane_id().to_owned();
        self.active_content(&pane_id, cx)?.chat().cloned()
    }

    /// Quotes `text` into the chat view at `target`, ensuring the surface exists first.
    pub fn quote_in_chat(
        &mut self,
        target: &TerminalTarget,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).cloned();
        if let Some(tab) = tab {
            self.ensure_content(&tab, &target.pane_id, None, window, cx);
        }
        let Some(PaneContent::Chat(chat)) = self.contents.get(target).cloned() else {
            return false;
        };
        chat.update(cx, |view, cx| view.quote(text, window, cx));
        true
    }

    /// Pastes `text` into the terminal at `target` without submitting it (never auto-executes),
    /// ensuring the terminal surface exists first. Returns whether the terminal accepted it.
    pub fn paste_command_into_terminal(
        &mut self,
        target: &TerminalTarget,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).cloned();
        if let Some(tab) = tab {
            self.ensure_content(&tab, &target.pane_id, None, window, cx);
        }
        let Some(PaneContent::Terminal(terminal)) = self.contents.get(target).cloned() else {
            return false;
        };
        terminal.update(cx, |view, cx| view.paste_command(text, cx))
    }

    /// Clears the terminal selection at `target` (called after "Quote in reply" succeeds).
    pub fn clear_terminal_selection(&self, target: &TerminalTarget, cx: &mut App) {
        if let Some(PaneContent::Terminal(terminal)) = self.contents.get(target) {
            terminal.update(cx, |view, cx| view.clear_selection(cx));
        }
    }

    /// True when `target` is a live terminal currently running an alternate-screen program
    /// (such as `nvim`, `less`, or `htop`).
    pub fn is_terminal_alt_screen(&self, target: &TerminalTarget, cx: &App) -> bool {
        matches!(self.contents.get(target), Some(PaneContent::Terminal(view)) if view.read(cx).is_alt_screen())
    }

    /// Updates every live terminal's floating "Quote in reply" pill eligibility based on whether
    /// its room currently has an agent to receive quotes.
    pub fn sync_terminal_quote_pills(&self, cx: &mut App) {
        let ws = self.workspace.read(cx);
        let updates: Vec<(Entity<TerminalView>, bool)> = self
            .contents
            .iter()
            .filter_map(|(target, content)| {
                let PaneContent::Terminal(view) = content else { return None };
                let has_agent = ws
                    .layout_tab_id_of_pane(&target.pane_id)
                    .and_then(|lt| ws.primary_agent_in_room(lt))
                    .is_some();
                Some((view.clone(), has_agent))
            })
            .collect();
        for (view, has_agent) in updates {
            view.update(cx, |v, cx| v.set_can_quote_in_reply(has_agent, cx));
        }
    }

    /// Whether `handle` belongs to any pane content (a dead pane's focus is reclaimed).
    pub fn owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.contents.values().any(|content| content.contains_focused(window, cx))
    }

    /// What has the keyboard among the panes' contents, for the chords content keeps.
    pub fn focused_content(&self, window: &Window, cx: &App) -> soprano_keys::FocusedContent {
        focused_content_of(self.contents.values(), window, cx)
    }

    /// New colors for every terminal (the app's theme changed).
    pub fn set_terminal_theme(&mut self, theme: TerminalTheme, cx: &mut Context<Self>) {
        if theme == self.terminal_settings.theme {
            return;
        }
        self.terminal_settings.theme = theme.clone();
        for content in self.contents.values() {
            if let PaneContent::Terminal(view) = content {
                let theme = theme.clone();
                view.update(cx, |view, cx| view.set_theme(theme, cx));
            }
        }
    }

    /// ⌘= / ⌘-: every terminal's font grows or shrinks by `delta` points
    /// (`changeActiveTerminalFontSize`), new ones included; the rest of the UI keeps its size.
    pub fn change_terminal_font_size(&mut self, delta: i32, cx: &mut Context<Self>) {
        let size = (self.terminal_settings.font_size + delta as f32).max(1.0);
        self.set_terminal_font_size(size, cx);
    }

    /// ⌘0: every terminal's font goes back to the configured size
    /// (`resetActiveTerminalFontSize`).
    pub fn reset_terminal_font_size(&mut self, cx: &mut Context<Self>) {
        self.set_terminal_font_size(self.configured_font_size, cx);
    }

    fn set_terminal_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.terminal_settings.font_size = size;
        for content in self.contents.values() {
            if let PaneContent::Terminal(view) = content {
                view.update(cx, |view, cx| view.set_font_size(size, cx));
            }
        }
    }

    /// Future agent launches use the active shared library.
    pub fn set_agent_setup(&mut self, setup: Option<soprano_launch::setup::AgentSetup>) {
        self.launch_context.agent_setup = setup;
    }

    /// Updates Vim mode on every open file editor immediately when settings change.
    pub fn set_editor_vim_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        for content in self.contents.values() {
            if let PaneContent::Editor(view) = content {
                view.update(cx, |view, cx| view.set_vim_mode(enabled, cx));
            }
        }
    }

    // MARK: - Workspace changes

    fn handle_update(&mut self, update: &WorkspaceUpdate, window: &mut Window, cx: &mut Context<Self>) {
        let did_lifecycle = !update.events.is_empty();
        for event in &update.events {
            match event {
                WorkspaceEvent::Terminal(action) => self.handle_lifecycle(action, window, cx),
            }
        }
        let mut did_document = false;
        for change in &update.changes {
            if let WorkspaceChange::Document(target) = change {
                did_document = true;
                self.handle_document_change(target, cx);
            }
        }
        let generation = self.workspace.read(cx).workspace_restore_generation();
        let did_restore = generation != self.last_restore_generation;
        if did_restore {
            self.last_restore_generation = generation;
            self.invalidate_all(cx);
        }
        // Pure title / working-directory / browser-URL changes never alter tab existence,
        // visibility, or copy mode.
        if !did_lifecycle
            && !did_document
            && !did_restore
            && update.changes.iter().all(|c| {
                matches!(
                    c,
                    WorkspaceChange::TabTitle(_)
                        | WorkspaceChange::TabWorkingDirectory(_)
                        | WorkspaceChange::BrowserUrl(_)
                )
            })
        {
            return;
        }
        self.cancel_copy_mode_outside_active_terminal(cx);
        let has_orphans = did_restore || self.has_orphans(cx);
        let visible_state = self.visible_content_state(cx);
        let all_visible_present = visible_state.1.iter().all(|target| self.contents.contains_key(target));
        let visible_changed = self.last_visible_state.as_ref() != Some(&visible_state);
        // Status-only `WorkspaceChange::Model` updates leave the tab set and visible contents
        // unchanged; skip expensive pruning, visibility updates, and redundant redraws.
        if !did_lifecycle
            && !did_document
            && !did_restore
            && !has_orphans
            && all_visible_present
            && !visible_changed
        {
            return;
        }
        if has_orphans {
            self.prune_orphans(cx);
        }
        if !all_visible_present || visible_changed || did_lifecycle || did_document || did_restore {
            self.sync_visible_contents(window, cx);
            self.sync_content_visibility(window, cx);
            self.last_visible_state = Some(self.visible_content_state(cx));
        }
        self.sync_comment_targets(cx);
        self.refresh_unsaved(cx);
        cx.notify();
    }

    fn visible_content_state(&self, cx: &App) -> (Option<String>, Vec<TerminalTarget>) {
        let workspace = self.workspace.read(cx);
        let maximized = workspace.maximized_pane_id().map(str::to_owned);
        let targets = workspace
            .layout()
            .map(|layout| {
                layout
                    .leaf_ids()
                    .into_iter()
                    .filter_map(|pane_id| {
                        let tab = workspace.pane(&pane_id)?.active_tab()?;
                        Some(TerminalTarget::new(&pane_id, &tab.id))
                    })
                    .collect()
            })
            .unwrap_or_default();
        (maximized, targets)
    }

    fn has_orphans(&self, cx: &App) -> bool {
        let workspace = self.workspace.read(cx);
        if self.contents.keys().any(|target| workspace.tab(&target.pane_id, &target.tab_id).is_none()) {
            return true;
        }
        if !self.remote_sessions.is_empty() {
            return true;
        }
        workspace.panes().values().any(|pane| pane.tabs.iter().any(|tab| tab.remote.is_some()))
    }

    /// A file tab now shows another file (a rename or move, a reused preview): a reader
    /// opens it in place; an editor or diff whose file differs is rebuilt. Editor documents
    /// follow a move themselves (`EditorDocuments::relocate`), so their views stay.
    fn handle_document_change(&mut self, target: &TerminalTarget, cx: &mut Context<Self>) {
        let Some(path) = self
            .workspace
            .read(cx)
            .tab(&target.pane_id, &target.tab_id)
            .and_then(|tab| tab.url.as_deref().and_then(file_url::path_from_file_url))
        else {
            return;
        };
        let stale = match self.contents.get(target) {
            Some(PaneContent::Reader(view)) => {
                if view.read(cx).path() != path {
                    view.update(cx, |view, cx| view.open_document(&path, None, false, cx));
                }
                false
            }
            Some(PaneContent::Editor(view)) => {
                view.read(cx).path(cx).is_none_or(|shown| !same_file(&shown, &path))
            }
            Some(PaneContent::Diff(view)) => !same_file(view.read(cx).file(), &path),
            _ => false,
        };
        if stale {
            self.remove_content(target, cx);
        }
    }

    /// Hidden diffs stop watching and hidden chats defer timeline work until revealed.
    fn sync_content_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown: HashSet<TerminalTarget> = {
            let workspace = self.workspace.read(cx);
            workspace
                .layout()
                .map(|layout| layout.leaf_ids())
                .unwrap_or_default()
                .into_iter()
                .filter_map(|pane_id| {
                    let tab = workspace.pane(&pane_id)?.active_tab()?;
                    Some(TerminalTarget::new(&pane_id, &tab.id))
                })
                .collect()
        };
        let maximized = self.workspace.read(cx).maximized_pane_id().map(str::to_owned);
        for (target, content) in &self.contents {
            match content {
                PaneContent::Diff(view) => {
                    view.update(cx, |view, cx| view.set_shown(shown.contains(target), cx))
                }
                PaneContent::Chat(view) => {
                    let visible =
                        shown.contains(target) && maximized.as_ref().is_none_or(|id| id == &target.pane_id);
                    view.update(cx, |view, cx| view.set_shown(visible, window, cx));
                }
                _ => {}
            }
        }
    }

    /// The chat that takes comments on lines of files and diffs: the one last worked in, else
    /// one on screen, else any open one of the session on screen.
    fn comment_chat(&self, cx: &App) -> Option<(TerminalTarget, Entity<ChatView>)> {
        let workspace = self.workspace.read(cx);
        let panes: HashSet<String> =
            workspace.active_session_windows().iter().flat_map(|window| window.pane_ids()).collect();
        let shown = |target: &TerminalTarget| {
            workspace.layout().is_some_and(|layout| layout.contains_leaf(&target.pane_id))
                && workspace
                    .pane(&target.pane_id)
                    .and_then(|pane| pane.active_tab())
                    .is_some_and(|tab| tab.id == target.tab_id)
        };
        self.contents
            .iter()
            .filter_map(|(target, content)| Some((target, content.chat()?)))
            .filter(|(target, _)| panes.contains(&target.pane_id))
            .min_by_key(|(target, _)| {
                (
                    self.last_chat.as_ref() != Some(*target),
                    !shown(target),
                    target.pane_id.clone(),
                    target.tab_id.clone(),
                )
            })
            .map(|(target, view)| (target.clone(), view.clone()))
    }

    /// Tells the files and diffs which agent's chat takes their comments.
    fn sync_comment_targets(&mut self, cx: &mut Context<Self>) {
        let agent =
            self.comment_chat(cx).map(|(_, view)| SharedString::from(view.read(cx).agent_name().to_owned()));
        for content in self.contents.values() {
            match content {
                PaneContent::Diff(view) => {
                    view.update(cx, |view, cx| view.set_comment_target(agent.clone(), cx))
                }
                PaneContent::Editor(view) => {
                    view.update(cx, |view, cx| view.set_comment_target(agent.clone(), cx))
                }
                _ => {}
            }
        }
    }

    /// A comment on lines of a file or diff goes into the chat's composer.
    fn comment_added(&mut self, comment: &LineComment, cx: &mut Context<Self>) {
        match self.comment_chat(cx) {
            Some((_, chat)) => chat.update(cx, |chat, cx| chat.add_line_comment(comment.clone(), cx)),
            None => cx.emit(ContentEvent::ShowError("Open a chat to comment on these lines.".to_owned())),
        }
    }

    fn clear_subagents_for_tab(&self, tab_id: &str, cx: &mut Context<Self>) {
        if let Some(orch) = self.orchestrator.clone() {
            orch.update(cx, |orch, cx| orch.clear_parent(tab_id, cx));
        }
        if let Some((feed, _)) = &self.subagents {
            let feed = feed.clone();
            let model = self.workspace.model.clone();
            feed.update(cx, |feed, cx| feed.sync(&model, cx));
        }
    }

    fn handle_lifecycle(
        &mut self,
        action: &TerminalLifecycleAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            TerminalLifecycleAction::Stop(target) => {
                self.pending_account_restarts.remove(target);
                match self.contents.get(target) {
                    Some(PaneContent::Terminal(view)) => view.update(cx, |view, cx| view.destroy(cx)),
                    Some(PaneContent::Chat(view)) => view.update(cx, |view, cx| view.stop(window, cx)),
                    _ => {}
                }
                // Closing ssh would leave the machine's program running.
                if let Some((machine, session)) = self.remote_session_of(target, cx) {
                    self.end_remote_session(&machine, &session, Some(&now_stamp()));
                }
            }
            TerminalLifecycleAction::NewChat(target) => {
                use soprano_chat_ui::composer_logic::{
                    MODE_CATEGORY, MODEL_CATEGORY, THINKING_CATEGORY, option_of,
                };

                self.pending_account_restarts.remove(target);
                let Some(tab) = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).cloned() else {
                    return;
                };
                // Rebuild the whole view: a restart resumes the old session, and switching
                // agents would keep the earlier turns and handoff in the timeline.
                self.remember_chat(target, cx);
                self.harvest_chat_options(target, cx);
                let options = self.chat_options(target, cx);
                self.clear_subagents_for_tab(&target.tab_id, cx);
                self.remove_content(target, cx);
                if let PaneContent::Chat(view) = self.ensure_content(&tab, &target.pane_id, None, window, cx)
                {
                    let opening = [MODEL_CATEGORY, THINKING_CATEGORY, MODE_CATEGORY]
                        .into_iter()
                        .filter_map(|category| option_of(&options, category))
                        .map(|option| (option.id.clone(), option.current_value.clone()))
                        .collect();
                    view.read(cx).session().borrow_mut().set_opening_options(opening);
                }
            }
            TerminalLifecycleAction::Restart(target) => {
                self.pending_account_restarts.remove(target);
                let Some(tab) = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).cloned() else {
                    return;
                };
                self.restarting.insert(target.clone());
                match self.contents.get(target).cloned() {
                    Some(PaneContent::Chat(view)) if tab.is_chat() => {
                        let conversation =
                            tab.agent.as_ref().and_then(|a| a.conversation.as_ref()).map(|c| c.id.clone());
                        view.update(cx, |view, cx| view.restart(conversation.as_deref(), window, cx));
                    }
                    Some(PaneContent::Terminal(view)) if !tab.is_chat() => {
                        let launch = self.launch_for(&tab, target, cx);
                        if self.terminals.restart(&view, launch, cx) {
                            self.schedule_readiness(target, cx);
                        }
                    }
                    Some(previous) => {
                        // Mode switched (Chat <-> Terminal) or a stopped/failed placeholder:
                        // tear down the previous view and build the matching one.
                        let returned_from_chat =
                            matches!(previous, PaneContent::Chat(_)) && tab.pane_type == PaneType::Terminal;
                        let started_fresh_chat = matches!(previous, PaneContent::Terminal(_))
                            && tab.is_chat()
                            && tab.agent.as_ref().is_some_and(|agent| agent.conversation.is_none());
                        if returned_from_chat || started_fresh_chat {
                            self.clear_subagents_for_tab(&target.tab_id, cx);
                        }
                        if returned_from_chat {
                            self.returning_from_chat.insert(target.clone());
                        }
                        self.remove_content(target, cx);
                        let content = self.ensure_content(&tab, &target.pane_id, Some(true), window, cx);
                        self.returning_from_chat.remove(target);
                        if returned_from_chat && let PaneContent::Terminal(view) = content {
                            view.update(cx, |view, cx| {
                                view.ignore_ctrl_c_for(RETURN_TO_TERMINAL_CTRL_C_GRACE, cx);
                            });
                        }
                    }
                    None => {
                        self.ensure_content(&tab, &target.pane_id, None, window, cx);
                    }
                }
                self.restarting.remove(target);
            }
        }
    }

    /// Creates the content of every pane in the active layout that lacks it (each pane's
    /// active tab).
    fn sync_visible_contents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let wanted: Vec<(PaneTab, String)> = {
            let workspace = self.workspace.read(cx);
            let Some(layout) = workspace.layout() else { return };
            layout
                .leaf_ids()
                .into_iter()
                .filter_map(|pane_id| {
                    let tab = workspace.pane(&pane_id)?.active_tab()?.clone();
                    Some((tab, pane_id))
                })
                .collect()
        };
        for (tab, pane_id) in wanted {
            self.ensure_content(&tab, &pane_id, None, window, cx);
        }
    }

    fn prune_orphans(&mut self, cx: &mut Context<Self>) {
        let live: HashSet<TerminalTarget> = {
            let workspace = self.workspace.read(cx);
            workspace
                .panes()
                .values()
                .flat_map(|pane| pane.tabs.iter().map(|tab| TerminalTarget::new(&pane.id, &tab.id)))
                .collect()
        };
        let live_tabs: HashSet<String> = live.iter().map(|target| target.tab_id.clone()).collect();
        let orphans: Vec<TerminalTarget> =
            self.contents.keys().filter(|target| !live.contains(*target)).cloned().collect();
        if let Some(orch) = self.orchestrator.clone() {
            orch.update(cx, |orch, cx| {
                for target in &orphans {
                    if !live_tabs.contains(&target.tab_id) {
                        orch.clear_parent(&target.tab_id, cx);
                    }
                }
                orch.retain_parents(&live_tabs, cx);
            });
        }
        for target in orphans {
            cx.default_global::<soprano_ui::StatusClock>().forget(&target.tab_id);
            self.remove_content(&target, cx);
        }
        self.end_orphaned_remote_sessions(cx);
    }

    fn invalidate_all(&mut self, cx: &mut Context<Self>) {
        self.last_visible_state = None;
        if let Some(orch) = self.orchestrator.clone() {
            orch.update(cx, |orch, cx| orch.clear_all(cx));
        }
        let targets: Vec<TerminalTarget> = self.contents.keys().cloned().collect();
        for target in targets {
            cx.default_global::<soprano_ui::StatusClock>().forget(&target.tab_id);
            self.remove_content(&target, cx);
        }
        self.end_orphaned_remote_sessions(cx);
    }

    /// The machine and tmux session of a tab whose program runs on a machine.
    fn remote_session_of(&self, target: &TerminalTarget, cx: &App) -> Option<(Machine, String)> {
        let remote = self.workspace.read(cx).remote_of_tab(&target.pane_id, &target.tab_id)?;
        Some((self.machine_named(&remote.machine, cx), remote_session_name(&remote.key, &target.tab_id)))
    }

    /// A `machines` entry; one removed from `settings.json` still connects by its name.
    fn machine_named(&self, name: &str, cx: &App) -> Machine {
        let machines = &self.shell.read(cx).machines;
        machines.iter().find(|machine| machine.name == name).cloned().unwrap_or_else(|| Machine::new(name))
    }

    fn current_remote_sessions(&self, cx: &App) -> HashMap<String, Machine> {
        self.workspace
            .read(cx)
            .panes()
            .values()
            .flat_map(|pane| pane.tabs.iter())
            .filter_map(|tab| {
                let remote = tab.remote.as_ref()?;
                Some((remote_session_name(&remote.key, &tab.id), self.machine_named(&remote.machine, cx)))
            })
            .collect()
    }

    /// Ends the remote programs whose tab is gone (closed, or replaced by a loaded workspace).
    /// Quitting the app ends none: a restore reattaches to them.
    fn end_orphaned_remote_sessions(&mut self, cx: &mut Context<Self>) {
        let current = self.current_remote_sessions(cx);
        let previous = std::mem::replace(&mut self.remote_sessions, current);
        for (session, machine) in previous {
            if !self.remote_sessions.contains_key(&session) {
                self.end_remote_session(&machine, &session, None);
            }
        }
    }

    /// Ends a tab's program on its machine, in the background (see `remote_kill_command`).
    fn end_remote_session(&self, machine: &Machine, session: &str, generation: Option<&str>) {
        let mut argv = ssh_arguments(machine, false);
        argv.push(remote_kill_command(session, generation));
        self.terminals.run_detached(argv);
    }

    fn remove_content(&mut self, target: &TerminalTarget, cx: &mut Context<Self>) {
        self.pending_account_restarts.remove(target);
        self.last_visible_state = None;
        self.subscriptions.remove(target);
        match self.contents.remove(target) {
            Some(PaneContent::Terminal(view)) => view.update(cx, |view, cx| view.destroy(cx)),
            Some(PaneContent::Chat(view)) => {
                if let Some((feed, _)) = &self.subagents {
                    feed.read(cx).pin(&target.tab_id, None);
                }
                view.update(cx, |view, cx| view.close(cx));
            }
            _ => {}
        }
        if self.copy_mode_target.as_ref() == Some(target) {
            self.copy_mode_target = None;
            cx.emit(ContentEvent::CopyModeChanged(KeybindingState::Normal));
        }
    }

    // MARK: - Creating content

    /// The content of `tab`, created when missing. `starts` overrides whether an agent tab
    /// starts its process (`None`: unless its agent is stopped).
    pub fn ensure_content(
        &mut self,
        tab: &PaneTab,
        pane_id: &str,
        starts: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PaneContent {
        let target = TerminalTarget::new(pane_id, &tab.id);
        if let Some(existing) = self.contents.get(&target) {
            return existing.clone();
        }
        // A chat speaks ACP to an agent on this computer; on a machine its agent runs in a
        // terminal there instead.
        let remote = tab.remote.is_some();
        let content = match tab.pane_type {
            PaneType::Browser if tab.is_editor() || tab.is_diff() || tab.is_markdown() => {
                self.make_file_view(tab, &target, window, cx)
            }
            PaneType::Browser => self.make_browser(tab, &target, window, cx),
            PaneType::Agent if tab.is_chat() && !remote => match self.make_chat(tab, &target, window, cx) {
                Some(chat) => chat,
                None => self.make_terminal(tab, &target, window, cx),
            },
            PaneType::Terminal | PaneType::Agent => {
                let starts = starts.unwrap_or(
                    tab.pane_type != PaneType::Agent
                        || tab.agent.as_ref().map(|a| a.status) != Some(AgentStatus::Stopped),
                );
                if starts { self.make_terminal(tab, &target, window, cx) } else { PaneContent::Stopped }
            }
        };
        if let PaneContent::Chat(view) = &content {
            // A dashboard can start a thread directly in a background tab.
            let ws = self.workspace.read(cx);
            let visible = ws.maximized_pane_id().is_none_or(|id| id == pane_id)
                && ws.layout().is_some_and(|layout| layout.leaf_ids().iter().any(|id| id == pane_id))
                && ws
                    .pane(pane_id)
                    .and_then(|pane| pane.active_tab())
                    .is_some_and(|active| active.id == tab.id);
            view.update(cx, |view, cx| view.set_shown(visible, window, cx));
        }
        self.contents.insert(target.clone(), content.clone());
        if matches!(content, PaneContent::Terminal(_)) {
            self.schedule_readiness(&target, cx);
        }
        content
    }

    /// An editor, diff or Markdown reader for a file tab.
    fn make_file_view(
        &mut self,
        tab: &PaneTab,
        target: &TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PaneContent {
        let Some(path) = tab.url.as_deref().and_then(file_url::path_from_file_url) else {
            return PaneContent::Failed("This tab's file could not be found.".into());
        };
        let workspace = self.workspace.clone();
        let events_target = target.clone();
        let (content, subscription) = if tab.is_editor() {
            let documents = self.documents.clone();
            let view_target = target.clone();
            let vim_mode = self.shell.read(cx).settings.editor_vim_mode;
            let view = cx
                .new(|cx| EditorView::new(documents, view_target, path, window, cx).with_vim_mode(vim_mode));
            let subscription = cx.subscribe(&view, move |host, _, event: &EditorEvent, cx| {
                host.handle_editor_event(&events_target, event, cx)
            });
            (PaneContent::Editor(view), subscription)
        } else if tab.is_diff() {
            let staged = tab.content_kind.as_deref() == Some(soprano_model::PaneContentKind::STAGED_DIFF);
            let state = self.state.clone();
            let view = cx.new(|cx| DiffView::new(path, staged, state, window, cx));
            let subscription = cx.subscribe(&view, move |host, _, event: &DiffEvent, cx| match event {
                DiffEvent::OpenFile(path) => {
                    let opened = workspace.update(cx, |ws| ws.open_editor(path, false, None));
                    if opened.is_none() {
                        cx.emit(ContentEvent::ShowError(soprano_explorer::NO_ROOM_MESSAGE.to_owned()));
                    }
                }
                DiffEvent::CommentAdded(comment) => host.comment_added(comment, cx),
                DiffEvent::FocusRequested => host.focus_tab(&events_target, cx),
            });
            (PaneContent::Diff(view), subscription)
        } else {
            let view = cx.new(|cx| MarkdownReaderView::new(&path, window, cx));
            let subscription = cx.subscribe(&view, move |host, _, event: &ReaderEvent, cx| {
                let (pane, tab) = (events_target.pane_id.as_str(), events_target.tab_id.as_str());
                match event {
                    ReaderEvent::TitleChanged(title) => {
                        workspace.update(cx, |ws| ws.rename_tab(pane, tab, title))
                    }
                    ReaderEvent::DocumentChanged(path) => {
                        workspace.update(cx, |ws| ws.update_file_document(pane, tab, path))
                    }
                    ReaderEvent::OpenExternal(url) => open_external(&workspace, url, cx),
                    ReaderEvent::FocusRequested => host.focus_tab(&events_target, cx),
                }
            });
            (PaneContent::Reader(view), subscription)
        };
        self.subscriptions.insert(target.clone(), subscription);
        content
    }

    /// What an editor tab reports (`EditorPaneView`'s delegate).
    fn handle_editor_event(&mut self, target: &TerminalTarget, event: &EditorEvent, cx: &mut Context<Self>) {
        let (pane, tab) = (target.pane_id.as_str(), target.tab_id.as_str());
        match event {
            EditorEvent::TitleChanged(title) => {
                self.workspace.update(cx, |ws| ws.rename_tab(pane, tab, title))
            }
            EditorEvent::ModifiedChanged(_) | EditorEvent::Saved => self.refresh_unsaved(cx),
            EditorEvent::KeepTab => self.workspace.update(cx, |ws| ws.keep_editor_tab(pane, tab)),
            EditorEvent::OpenMarkdownPreview(path) => {
                self.workspace.update(cx, |ws| preview_markdown_in_file_pane(ws, path));
            }
            EditorEvent::CommentAdded(comment) => self.comment_added(comment, cx),
            EditorEvent::FocusRequested => self.focus_tab(target, cx),
        }
    }

    fn focus_tab(&self, target: &TerminalTarget, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws| ws.focus_tab(&target.pane_id, &target.tab_id, false));
    }

    fn make_browser(
        &mut self,
        tab: &PaneTab,
        target: &TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PaneContent {
        let browser_target = TerminalTarget::new(&target.pane_id, &target.tab_id);
        let url = tab.url.clone();
        let view = cx.new(|cx| BrowserView::new(browser_target, url.as_deref(), window, cx));
        let workspace = self.workspace.clone();
        let target_for_events = target.clone();
        let subscription = cx.subscribe(&view, move |_, _, event: &BrowserEvent, cx| {
            let target = &target_for_events;
            match event {
                BrowserEvent::UrlChanged(url) => {
                    workspace.update(cx, |ws| ws.update_browser_url(&target.pane_id, &target.tab_id, url))
                }
                BrowserEvent::TitleChanged(title) => {
                    workspace.update(cx, |ws| ws.rename_tab(&target.pane_id, &target.tab_id, title))
                }
                BrowserEvent::FocusRequested => {
                    workspace.update(cx, |ws| ws.focus_tab(&target.pane_id, &target.tab_id, false))
                }
                BrowserEvent::LoadingChanged(_) => {}
            }
        });
        self.subscriptions.insert(target.clone(), subscription);
        PaneContent::Browser(view)
    }

    /// A chat tab's view and the session running its agent (`makeChatView`): starts the agent
    /// on the tab's conversation unless the tab was stopped; `None` when the agent has no chat,
    /// so the tab opens as a terminal instead.
    fn make_chat(
        &mut self,
        tab: &PaneTab,
        target: &TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<PaneContent> {
        let agent = tab.agent.as_ref()?;
        let profile = AgentCatalog::shared().profile(&agent.profile_id)?;
        let cwd = agent.conversation.as_ref().and_then(|c| c.cwd.clone()).or_else(|| tab.cwd.clone());
        let chat_launch = self.chat_launch_for_parent(&profile, cwd.as_deref(), Some(target))?;
        let mut session = soprano_chat::session::AgentChatSession::new(chat_launch);
        session.seed_config_options(self.cached_config_options(&profile.id, cx));
        if agent.chat_options.is_empty() && agent.conversation.is_none() {
            // A new chat starts with the model and effort picked last.
            session.set_opening_options(self.last_chat_options(&profile.id));
        } else {
            session.set_kept_options(agent.chat_options.clone());
        }
        let agent_name = profile.name.clone();
        let attachments = soprano_platform::paths::data_dir(&soprano_platform::AppIdentity::current())
            .join(crate::agents_window::ATTACHMENTS_FOLDER);
        let view = cx.new(|cx| ChatView::new(session, agent_name.clone(), window, cx));
        let machine = tab.remote.as_ref().map(|r| r.machine.clone());
        let subagents = self
            .subagents
            .as_ref()
            .map(|(feed, _)| feed.read(cx).subagents(&target.tab_id, SystemTime::now(), cx))
            .unwrap_or_default();
        let available_agents = self.available_chat_agents(Some(&profile.id), cx);
        view.update(cx, |view, cx| {
            view.set_attachments_dir(attachments, cx);
            view.set_machine_name(machine, cx);
            view.set_subagents(subagents, cx);
            view.set_available_agents(available_agents, cx);
        });
        let target_for_events = target.clone();
        let subscription = cx.subscribe_in(
            &view,
            window,
            move |host, view, event: &ChatViewEvent, window, cx| match event {
                ChatViewEvent::SwitchAgent { profile_id, model } => {
                    host.switch_chat_agent(&target_for_events, view, profile_id, model.clone(), window, cx);
                }
                ChatViewEvent::Agent(AgentChatEvent::Status { status, .. }) => {
                    let agent_name = view.read(cx).agent_name().to_owned();
                    host.handle_chat_event(&target_for_events, &agent_name, event, cx);
                    host.maybe_finish_pending_account_restart(&target_for_events, view, *status, window, cx);
                }
                ChatViewEvent::DrawerOpenSubagent(id) => {
                    let live = host.orchestrator.as_ref().and_then(|orch| {
                        let o = orch.read(cx);
                        Some((o.session(id)?, o.source(id)?))
                    });
                    let native = host
                        .subagents
                        .as_ref()
                        .and_then(|(feed, _)| feed.read(cx).timeline(&target_for_events.tab_id, id));
                    view.update(cx, |view, cx| view.open_subagent_in_drawer(id, live, native, window, cx));
                }
                ChatViewEvent::DelegateSubagent { provider, model, thinking, title, task, worktree } => {
                    host.delegate_from_chat(
                        &target_for_events,
                        view,
                        provider,
                        model.as_deref(),
                        thinking.as_deref(),
                        title.as_deref(),
                        task,
                        *worktree,
                        window,
                        cx,
                    );
                }
                ChatViewEvent::SubagentFollowUp { task_id, message } => {
                    if let Some(orch) = host.orchestrator.clone()
                        && let Err(err) =
                            orch.update(cx, |o, cx| o.send_follow_up(task_id, message, false, cx))
                    {
                        cx.emit(ContentEvent::ShowError(err));
                    }
                }
                ChatViewEvent::CancelSubagent { task_id } => {
                    if let Some(orch) = host.orchestrator.clone()
                        && let Err(err) = orch.update(cx, |o, cx| o.cancel(task_id, cx))
                    {
                        cx.emit(ContentEvent::ShowError(err));
                    }
                }
                ChatViewEvent::PasteIntoTerminal(text) => {
                    cx.emit(ContentEvent::PasteIntoTerminal(text.clone()));
                }
                _ => {
                    let agent_name = view.read(cx).agent_name().to_owned();
                    host.handle_chat_event(&target_for_events, &agent_name, event, cx);
                }
            },
        );
        self.subscriptions.insert(target.clone(), subscription);
        if agent.status != AgentStatus::Stopped {
            self.shell.read(cx).record_last_chat_agent(&profile.id);
            let resume = agent.conversation.as_ref().map(|c| c.id.clone());
            view.update(cx, |view, cx| view.start(resume.as_deref(), window, cx));
            self.ensure_chat_agents_discovered(cx);
        }
        Some(PaneContent::Chat(view))
    }

    /// Installed chat-capable agent profile ids (if discovered), or fast PATH-based discovery.
    pub fn installed_chat_agents(&self) -> Vec<String> {
        if let Some(installed) = &self.installed_chat_agents {
            return installed.clone();
        }
        discover_installed_on_path(&self.launch_context)
    }

    /// Chat-capable agents offered by the composer's agent chip and cross-agent model search,
    /// keeping `ensure_included` (the tab's active agent) present even if PATH lookup missed it.
    fn available_chat_agents(&self, ensure_included: Option<&str>, cx: &App) -> Vec<AvailableChatAgent> {
        let profiles = soprano_launch::ChatLaunch::chat_profiles();
        let installed = self.installed_chat_agents.as_deref();
        let mut live_models: HashMap<String, (String, Vec<ConfigOptionValue>)> = HashMap::new();
        for content in self.contents.values() {
            if let PaneContent::Chat(view) = content {
                let session_rc = view.read(cx).session();
                let session = session_rc.borrow();
                if let Some(option) = session
                    .config_options()
                    .iter()
                    .find(|o| o.category.as_deref() == Some("model") && !o.values.is_empty())
                {
                    live_models
                        .entry(session.launch.profile_id.clone())
                        .or_insert_with(|| (option.id.clone(), option.values.clone()));
                }
            }
        }
        let filtered: Vec<_> = profiles
            .iter()
            .filter(|profile| {
                ensure_included == Some(profile.id.as_str())
                    || installed.is_none_or(|ids| ids.is_empty() || ids.iter().any(|id| id == &profile.id))
            })
            .collect();
        let chosen = if filtered.is_empty() { profiles.iter().collect() } else { filtered };
        chosen
            .into_iter()
            .map(|profile| {
                let cached = live_models.get(&profile.id).cloned().or_else(|| {
                    self.chat_config_cache
                        .get(&profile.id)
                        .and_then(|opts| {
                            opts.iter()
                                .find(|o| o.category.as_deref() == Some("model") && !o.values.is_empty())
                        })
                        .map(|o| (o.id.clone(), o.values.clone()))
                });
                AvailableChatAgent {
                    profile_id: profile.id.clone(),
                    name: profile.name.clone(),
                    model_option_id: cached.as_ref().map(|(id, _)| id.clone()),
                    models: cached.map(|(_, models)| models).unwrap_or_default(),
                }
            })
            .collect()
    }

    /// Best-known config options for `profile_id`: a live chat's options if one is already open,
    /// otherwise the persisted cache. Used to seed new chats so composer chips show immediately.
    fn cached_config_options(&self, profile_id: &str, cx: &App) -> Vec<AgentChatConfigOption> {
        for content in self.contents.values() {
            if let PaneContent::Chat(view) = content {
                let session_rc = view.read(cx).session();
                let session = session_rc.borrow();
                if session.launch.profile_id == profile_id && !session.config_options().is_empty() {
                    return session.config_options().to_vec();
                }
            }
        }
        self.chat_config_cache.get(profile_id).cloned().unwrap_or_default()
    }

    /// The model and thinking level last picked in a chat with `profile_id`, as (option id,
    /// value); empty before the first pick.
    fn last_chat_options(&self, profile_id: &str) -> Vec<(String, String)> {
        self.state
            .get::<HashMap<String, Vec<(String, String)>>>(LAST_CHAT_OPTIONS_KEY)
            .and_then(|mut all| all.remove(profile_id))
            .unwrap_or_default()
    }

    fn record_last_chat_options(&self, profile_id: &str, options: &[(String, String)]) {
        let mut all: HashMap<String, Vec<(String, String)>> =
            self.state.get(LAST_CHAT_OPTIONS_KEY).unwrap_or_default();
        all.insert(profile_id.to_owned(), options.to_vec());
        self.state.set(LAST_CHAT_OPTIONS_KEY, &all);
    }

    fn sync_chat_available_agents(&self, cx: &mut Context<Self>) {
        let targets: Vec<(String, Entity<ChatView>)> = self
            .contents
            .values()
            .filter_map(|content| match content {
                PaneContent::Chat(view) => {
                    let profile_id = view.read(cx).session().borrow().launch.profile_id.clone();
                    Some((profile_id, view.clone()))
                }
                _ => None,
            })
            .collect();
        for (profile_id, view) in targets {
            let available = self.available_chat_agents(Some(&profile_id), cx);
            view.update(cx, |view, cx| view.set_available_agents(available, cx));
        }
    }

    /// Harvests the config options from a live chat view into `chat_config_cache` (persisted in
    /// `StateStore`) and pushes model updates to every open chat view.
    fn harvest_chat_options(&mut self, target: &TerminalTarget, cx: &mut Context<Self>) {
        let Some(PaneContent::Chat(view)) = self.contents.get(target) else { return };
        let extracted = {
            let session_rc = view.read(cx).session();
            let session = session_rc.borrow();
            let options = session.config_options();
            (!options.is_empty()).then(|| (session.launch.profile_id.clone(), options.to_vec()))
        };
        let Some((profile_id, options)) = extracted else { return };
        self.record_chat_config_options(profile_id, options, cx);
    }

    fn record_chat_config_options(
        &mut self,
        profile_id: String,
        options: Vec<AgentChatConfigOption>,
        cx: &mut Context<Self>,
    ) {
        if options.is_empty() {
            return;
        }
        if self.chat_config_cache.get(&profile_id) == Some(&options) {
            return;
        }
        self.chat_config_cache.insert(profile_id, options);
        self.state.set(CHAT_CONFIG_CACHE_KEY, &self.chat_config_cache);
        self.sync_chat_available_agents(cx);
    }

    /// Discovers which chat-capable CLIs are installed (checking PATH and, in real builds, the
    /// user's login shell PATH once) and probes their models in the background so cross-agent
    /// search has them ready.
    fn ensure_chat_agents_discovered(&mut self, cx: &mut Context<Self>) {
        if self.agent_discovery_started {
            self.probe_missing_chat_models(cx);
            return;
        }
        self.agent_discovery_started = true;
        #[cfg(test)]
        {
            let _ = cx;
        }
        #[cfg(not(test))]
        {
            let ctx = self.launch_context.clone();
            let profiles = soprano_launch::ChatLaunch::chat_profiles();
            cx.spawn(async move |this, cx| {
                let installed = cx
                    .background_executor()
                    .spawn(async move { discover_installed_chat_agents(&ctx, &profiles) })
                    .await;
                let _ = this.update(cx, |host, cx| {
                    host.installed_chat_agents = Some(installed);
                    host.sync_chat_available_agents(cx);
                    host.probe_missing_chat_models(cx);
                });
            })
            .detach();
        }
    }

    fn probe_missing_chat_models(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            let _ = cx;
        }
        #[cfg(not(test))]
        {
            let Some(installed) = self.installed_chat_agents.clone() else { return };
            let live_profiles: HashSet<String> = self
                .contents
                .values()
                .filter_map(|content| match content {
                    PaneContent::Chat(view) => {
                        Some(view.read(cx).session().borrow().launch.profile_id.clone())
                    }
                    _ => None,
                })
                .collect();
            for profile_id in installed {
                if self.chat_config_cache.contains_key(&profile_id)
                    || self.probing_chat_models.contains(&profile_id)
                    || live_profiles.contains(&profile_id)
                {
                    continue;
                }
                self.probing_chat_models.insert(profile_id.clone());
                let task = self.thread_options_probe(&profile_id, Vec::new(), cx);
                cx.spawn(async move |this, cx| {
                    let options = task.await;
                    let _ = this.update(cx, |host, cx| {
                        host.probing_chat_models.remove(&profile_id);
                        host.record_chat_config_options(profile_id, options, cx);
                    });
                })
                .detach();
            }
        }
    }

    fn remember_chat(&self, target: &TerminalTarget, cx: &mut Context<Self>) {
        if let Some(summary) = self.chat_for(target).and_then(|view| view.read(cx).history_summary()) {
            cx.emit(ContentEvent::ChatHistory(Box::new(summary)));
        }
    }

    /// Switches a live chat tab to `profile_id` in place (preserving earlier turns above a
    /// divider and handing off context), optionally selecting `model` on startup.
    fn switch_chat_agent(
        &mut self,
        target: &TerminalTarget,
        view: &Entity<ChatView>,
        profile_id: &str,
        model: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile) = AgentCatalog::shared().profile(profile_id) else { return };
        let cwd = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).and_then(|tab| {
            tab.agent
                .as_ref()
                .and_then(|agent| agent.conversation.as_ref().and_then(|c| c.cwd.clone()))
                .or_else(|| tab.cwd.clone())
        });
        let Some(chat_launch) = self.chat_launch_for_parent(&profile, cwd.as_deref(), Some(target)) else {
            return;
        };
        let switched =
            self.workspace.update(cx, |ws| ws.switch_chat_agent(&target.pane_id, &target.tab_id, profile_id));
        if !switched {
            return;
        }
        self.pending_account_restarts.remove(target);
        self.remember_chat(target, cx);
        self.harvest_chat_options(target, cx);
        self.shell.read(cx).record_last_chat_agent(profile_id);
        let mut next_session = soprano_chat::session::AgentChatSession::new(chat_launch);
        next_session.seed_config_options(self.cached_config_options(profile_id, cx));
        next_session.set_opening_options(self.last_chat_options(profile_id));
        view.update(cx, |view, cx| view.swap_session(next_session, profile.name.clone(), model, window, cx));
        self.sync_chat_available_agents(cx);
        self.ensure_chat_agents_discovered(cx);
    }

    /// How `profile`'s chat server starts in `cwd` as a standalone/child session (without
    /// injecting the orchestrator MCP server, avoiding recursive delegation loops).
    pub fn chat_launch(
        &self,
        profile: &soprano_types::AgentProfile,
        cwd: Option<&str>,
    ) -> Option<soprano_chat::session::AgentChatLaunch> {
        self.chat_launch_for_parent(profile, cwd, None)
    }

    /// How `profile`'s chat server starts in `cwd`; when `parent_target` is `Some`, injects
    /// Soprano's built-in `soprano-orchestrator` MCP server so the agent can delegate tasks
    /// across installed providers.
    fn chat_launch_for_parent(
        &self,
        profile: &soprano_types::AgentProfile,
        cwd: Option<&str>,
        parent_target: Option<&TerminalTarget>,
    ) -> Option<soprano_chat::session::AgentChatLaunch> {
        let adjustments = soprano_accounts::AccountLaunchState::shared().adjustments(&profile.id);
        let accounts = soprano_launch::AccountAdjustments {
            environment: adjustments.environment,
            arguments: adjustments.arguments,
        };
        let ctx = &self.launch_context;
        let orch_mcp = parent_target.and_then(|target| {
            let socket = ctx.socket.clone()?;
            Some(soprano_launch::OrchestratorMcp {
                soprano_bin: ctx.soprano_bin.clone(),
                socket,
                parent_pane_id: target.pane_id.clone(),
                parent_tab_id: target.tab_id.clone(),
                parent_cwd: cwd.map(str::to_owned),
                parent_profile_id: profile.id.clone(),
            })
        });
        let mut launch_profile = profile.clone();
        if let Some(mcp) = &orch_mcp {
            let mcp_dir = std::env::temp_dir().join("soprano-orch-mcp");
            mcp.apply_to_profile(&mut launch_profile, &mcp_dir);
        }
        let launch = soprano_launch::ChatLaunch::in_context(&launch_profile, cwd, &accounts, ctx)?;
        let mut argv = vec![launch.shell.clone()];
        argv.extend(launch.arguments.iter().cloned());
        let spec = soprano_chat::session::LaunchSpec {
            argv,
            cwd: PathBuf::from(&launch.working_directory),
            env: launch.environment.clone().into_iter().collect(),
        };
        let mut chat = soprano_chat::session::AgentChatLaunch::new(&launch_profile, spec)?;
        if profile.id == "agy"
            && let Some(library) = &ctx.agent_setup
        {
            // The child validates the same library and reports any error on startup.
            chat.mcp_servers = library
                .acp_servers(std::path::Path::new(&ctx.soprano_bin), &chat.spec.cwd)
                .unwrap_or_default();
        }
        if let Some(mcp) = &orch_mcp
            && chat.protocol() == soprano_chat::ChatProtocol::Acp
        {
            chat.mcp_servers.push(mcp.acp_server_value());
        }
        Some(chat)
    }

    /// Snapshot of all installed chat-capable agents and their discovered models, for the
    /// orchestrator's `orchestrator_capabilities` tool and manual delegation picker.
    pub fn available_chat_agents_snapshot(&self, cx: &App) -> Vec<AvailableChatAgent> {
        self.available_chat_agents(None, cx)
    }

    /// Cached or live config options (model, effort, mode) for `profile_id`, on the model and
    /// effort a new chat starts with.
    pub fn cached_chat_options(&self, profile_id: &str, cx: &App) -> Vec<AgentChatConfigOption> {
        let mut options = self.cached_config_options(profile_id, cx);
        for (id, value) in self.last_chat_options(profile_id) {
            if let Some(option) = options.iter_mut().find(|option| option.id == id)
                && option.values.iter().any(|offered| offered.value == value)
            {
                option.current_value = value;
            }
        }
        options
    }

    /// Hands off a live chat tab to `profile_id` in place (with optional model selection).
    pub fn handoff_chat_agent(
        &mut self,
        target: &TerminalTarget,
        profile_id: &str,
        model: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.chat_for(target) else { return false };
        self.switch_chat_agent(target, &view, profile_id, model, window, cx);
        true
    }

    /// Current subagent snapshots for a thread tab.
    pub fn subagents_for(&self, target: &TerminalTarget, cx: &App) -> Vec<soprano_agents::SubagentSnapshot> {
        self.subagents
            .as_ref()
            .map(|(feed, _)| feed.read(cx).subagents(&target.tab_id, SystemTime::now(), cx))
            .unwrap_or_default()
    }

    /// What a new thread of `profile_id` would offer (its models, its thinking levels) once
    /// `opening` (option id, value) is applied: read off the UI thread from a throwaway
    /// conversation the agent keeps in a temporary folder. Nothing for an agent without a
    /// chat, or one that does not answer.
    pub fn thread_options_probe(
        &self,
        profile_id: &str,
        opening: Vec<(String, String)>,
        cx: &App,
    ) -> Task<Vec<AgentChatConfigOption>> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let folder = std::env::temp_dir().join(format!(
            "soprano-thread-options-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let launch = AgentCatalog::shared().profile(profile_id).and_then(|mut profile| {
            profile.args.extend(soprano_launch::ChatLaunch::throwaway_arguments_for(profile_id, &folder));
            let mut chat = self.chat_launch(&profile, Some(&folder.to_string_lossy()))?;
            // A throwaway options probe only reads configOptions and never needs MCP servers.
            chat.mcp_servers.clear();
            Some(chat)
        });
        let Some(launch) = launch else { return Task::ready(Vec::new()) };
        cx.background_executor().spawn(async move {
            if std::fs::create_dir_all(&folder).is_err() {
                return Vec::new();
            }
            let options = soprano_chat::session::AgentChatSession::new(launch)
                .probe_config_options(opening, THREAD_OPTIONS_TIMEOUT);
            let _ = std::fs::remove_dir_all(&folder);
            options
        })
    }

    /// Restarts live chat sessions for `provider` after its credentials switched in the OS
    /// keyring so long-lived agent servers (such as `agy acp`) stop using cached tokens from the
    /// previous account and stop overwriting the live keyring when refreshing them.
    ///
    /// Idle sessions restart immediately and resume their conversation; sessions currently in a
    /// turn or starting restart as soon as they settle to idle. Codex uses per-launch isolated
    /// `CODEX_HOME` folders, so existing Codex chats keep their own account.
    pub fn handle_account_switch(
        &mut self,
        provider: AccountProvider,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(profile_id) = chat_profile_for_provider(provider) else {
            return;
        };
        let matching: Vec<(TerminalTarget, Entity<ChatView>)> = self
            .contents
            .iter()
            .filter_map(|(target, content)| match content {
                PaneContent::Chat(view)
                    if view.read(cx).session().borrow().launch.profile_id == profile_id =>
                {
                    Some((target.clone(), view.clone()))
                }
                _ => None,
            })
            .collect();
        for (target, view) in matching {
            let (is_stopped, ready_to_restart) = {
                let session = view.read(cx).session();
                let session = session.borrow();
                (matches!(session.phase(), ChatPhase::Stopped(_)), session.can_switch_account())
            };
            if is_stopped {
                self.pending_account_restarts.remove(&target);
            } else if ready_to_restart {
                self.restart_chat_for_account_switch(&target, &view, window, cx);
            } else {
                self.pending_account_restarts.insert(target);
            }
        }
    }

    fn maybe_finish_pending_account_restart(
        &mut self,
        target: &TerminalTarget,
        view: &Entity<ChatView>,
        status: AgentStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pending_account_restarts.contains(target) {
            return;
        }
        if status == AgentStatus::Stopped {
            self.pending_account_restarts.remove(target);
            return;
        }
        let ready = view.read(cx).session().borrow().can_switch_account();
        if ready {
            self.restart_chat_for_account_switch(target, view, window, cx);
        }
    }

    fn restart_chat_for_account_switch(
        &mut self,
        target: &TerminalTarget,
        view: &Entity<ChatView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_account_restarts.remove(target);
        let conversation = self
            .workspace
            .read(cx)
            .tab(&target.pane_id, &target.tab_id)
            .and_then(|tab| tab.agent.as_ref()?.conversation.as_ref())
            .map(|c| c.id.clone());
        view.update(cx, |view, cx| view.restart_on_new_account(conversation.as_deref(), window, cx));
    }

    /// What a chat session reports turns into the tab's status, conversation and title
    /// (`handleChatEvent`).
    fn handle_chat_event(
        &mut self,
        target: &TerminalTarget,
        agent_name: &str,
        event: &ChatViewEvent,
        cx: &mut Context<Self>,
    ) {
        let (pane, tab) = (target.pane_id.as_str(), target.tab_id.as_str());
        match event {
            ChatViewEvent::Agent(AgentChatEvent::Status { status, waiting_reason, notify, message }) => {
                if matches!(status, AgentStatus::Idle | AgentStatus::Waiting) {
                    self.harvest_chat_options(target, cx);
                }
                let state = match status {
                    AgentStatus::Idle => AgentEventState::Ready,
                    AgentStatus::Running => AgentEventState::Running,
                    AgentStatus::Waiting => AgentEventState::NeedsInput,
                    AgentStatus::Error => AgentEventState::Error,
                    // Hooks never report these; a stop must not turn the tab into a terminal
                    // the way a hook's stop does.
                    AgentStatus::Starting | AgentStatus::Stopped => {
                        let status = *status;
                        self.workspace
                            .update(cx, |ws| ws.update_agent_status(pane, tab, status, Some(false), None));
                        return;
                    }
                };
                cx.emit(ContentEvent::ChatStatus(soprano_ipc::AgentEvent {
                    pane_id: pane.to_owned(),
                    tab_id: tab.to_owned(),
                    state,
                    notify: *notify,
                    title: agent_name.to_owned(),
                    body: message.clone().unwrap_or_default(),
                    profile_id: None,
                    process_id: None,
                    message: message.clone(),
                    reason: *waiting_reason,
                    conversation: None,
                }));
            }
            ChatViewEvent::Agent(AgentChatEvent::Conversation { id, cwd }) => {
                let mut conversation = AgentConversation::new(id.clone());
                conversation.cwd = Some(cwd.clone());
                self.workspace.update(cx, |ws| ws.record_agent_conversation(conversation, pane, tab, None));
                self.harvest_chat_options(target, cx);
            }
            ChatViewEvent::Agent(AgentChatEvent::Settings(options)) => {
                self.workspace.update(cx, |ws| ws.record_chat_options(options.clone(), pane, tab))
            }
            ChatViewEvent::Agent(AgentChatEvent::Picked(options)) => {
                let profile_id =
                    self.workspace.read(cx).agent(pane, tab).map(|agent| agent.profile_id.clone());
                if let Some(profile_id) = profile_id {
                    self.record_last_chat_options(&profile_id, options);
                }
            }
            ChatViewEvent::Agent(AgentChatEvent::Title(title)) => {
                self.workspace.update(cx, |ws| ws.rename_tab(pane, tab, title))
            }
            ChatViewEvent::FocusRequested => {
                self.last_chat = Some(target.clone());
                self.workspace.update(cx, |ws| ws.focus_tab(pane, tab, false));
                // The chat is now the surface you are reading, as a focused terminal is: its
                // own turn ends post no banner, and the terminal you left gets them again.
                cx.emit(ContentEvent::SurfaceFocused(target.clone()));
            }
            ChatViewEvent::RestartRequested => self.workspace.update(cx, |ws| ws.restart_agent(target)),
            ChatViewEvent::ReturnToTerminalRequested => {
                self.workspace.update(cx, |ws| ws.return_chat_to_terminal(pane, tab));
            }
            ChatViewEvent::SwitchAgent { .. }
            | ChatViewEvent::DrawerOpenSubagent(_)
            | ChatViewEvent::DelegateSubagent { .. }
            | ChatViewEvent::SubagentFollowUp { .. }
            | ChatViewEvent::CancelSubagent { .. }
            | ChatViewEvent::PasteIntoTerminal(_) => {}
            ChatViewEvent::SubagentOpened(id) => {
                if let Some((feed, _)) = &self.subagents {
                    feed.read(cx).pin(tab, id.as_deref());
                    if let Some(id) = id.as_deref()
                        && let Some(timeline) = feed.read(cx).timeline(tab, id)
                        && let Some(PaneContent::Chat(view)) = self.contents.get(target).cloned()
                    {
                        view.update(cx, |view, cx| {
                            view.set_subagent_timeline(id, Some(timeline.clone()), cx);
                            view.set_drawer_native_timeline(id, Some(timeline), cx);
                        });
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn delegate_from_chat(
        &mut self,
        target: &TerminalTarget,
        view: &Entity<ChatView>,
        provider: &str,
        model: Option<&str>,
        thinking: Option<&str>,
        title: Option<&str>,
        task: &str,
        worktree: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(orch) = self.orchestrator.clone() else {
            view.update(cx, |v, cx| v.subagent_delegate_failed("Orchestrator is unavailable.".into(), cx));
            return;
        };
        let Some(profile_id) = crate::orchestrator::Orchestrator::resolve_profile_id(provider) else {
            view.update(cx, |v, cx| {
                v.subagent_delegate_failed(format!("Unsupported provider {provider}."), cx)
            });
            return;
        };
        let Some(profile) = AgentCatalog::shared().profile(&profile_id) else {
            view.update(cx, |v, cx| {
                v.subagent_delegate_failed(format!("Unknown agent profile {profile_id}."), cx)
            });
            return;
        };
        let parent_cwd = self
            .workspace
            .read(cx)
            .tab(&target.pane_id, &target.tab_id)
            .and_then(|t| t.effective_working_directory());
        let available = self.available_chat_agents_snapshot(cx);
        let Some(launch) = self.chat_launch(&profile, parent_cwd.as_deref()) else {
            view.update(cx, |v, cx| {
                v.subagent_delegate_failed(format!("Could not prepare chat launch for {}.", profile.name), cx)
            });
            return;
        };
        let opening = crate::orchestrator::Orchestrator::resolve_opening_options(
            &available,
            &profile_id,
            model,
            thinking,
        );
        let req = crate::orchestrator::DelegateRequest {
            parent_pane_id: Some(target.pane_id.clone()),
            parent_tab_id: target.tab_id.clone(),
            task: task.to_owned(),
            title: title.map(str::to_owned),
            role: None,
            profile_id,
            model: model.map(str::to_owned),
            thinking: thinking.map(str::to_owned),
            isolation: if worktree {
                crate::orchestrator::IsolationMode::Worktree
            } else {
                crate::orchestrator::IsolationMode::Shared
            },
            notify_parent_on_complete: false,
        };
        let task = orch.update(cx, |o, cx| o.delegate(req, launch, opening, cx));
        let view = view.downgrade();
        cx.spawn_in(window, async move |_, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |v, window, cx| match result {
                Ok(task_id) => {
                    let live = {
                        let o = orch.read(cx);
                        o.session(&task_id).zip(o.source(&task_id))
                    };
                    v.subagent_delegated(&task_id, live, window, cx);
                }
                Err(err) => {
                    v.subagent_delegate_failed(err, cx);
                }
            });
        })
        .detach();
    }

    fn make_terminal(
        &mut self,
        tab: &PaneTab,
        target: &TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PaneContent {
        let launch = self.launch_for(tab, target, cx);
        match self.terminals.create(launch, self.terminal_settings.clone(), window, cx) {
            Ok(view) => {
                if let Some(coordinator) = self.clipboard.clone() {
                    view.update(cx, |view, _| view.set_clipboard_coordinator(Some(coordinator)));
                }
                let target_for_events = target.clone();
                let subscription = cx.subscribe(&view, move |host, view, event: &TerminalEvent, cx| {
                    host.handle_terminal_event(&target_for_events, view, event, cx);
                });
                self.subscriptions.insert(target.clone(), subscription);
                PaneContent::Terminal(view)
            }
            Err(error) => {
                tracing::error!(
                    "cannot start the terminal of {}/{}: {error:#}",
                    target.pane_id,
                    target.tab_id
                );
                PaneContent::Failed(format!("The terminal could not start: {error}").into())
            }
        }
    }

    /// How `tab`'s process starts (Swift `terminalConfig(for:paneId:)`): here, or on its
    /// session's machine.
    pub fn launch_for(&mut self, tab: &PaneTab, target: &TerminalTarget, cx: &App) -> TerminalLaunch {
        let restarting = self.restarting.remove(target);
        let returned_from_chat = self.returning_from_chat.remove(target);
        let Some((machine, session)) = self.remote_session_of(target, cx) else {
            let spec =
                if returned_from_chat && tab.pane_type == PaneType::Terminal && tab.startup_command.is_none()
                {
                    LaunchSpec::fallback_default_shell(
                        &self.launch_context,
                        tab.cwd.as_deref(),
                        &target.pane_id,
                        &tab.id,
                    )
                } else {
                    launch_spec(&self.launch_context, tab, &target.pane_id)
                };
            return terminal_launch(&spec);
        };
        let generation = restarting.then(now_stamp);
        let remote = RemoteTarget {
            machine: &machine,
            directory: tab.cwd.as_deref(),
            session: &session,
            generation: generation.as_deref(),
        };
        terminal_launch(&remote_launch_spec(&self.launch_context, tab, &target.pane_id, remote))
    }

    fn schedule_readiness(&mut self, target: &TerminalTarget, cx: &mut Context<Self>) {
        let Some(generation) = self.workspace.update(cx, |ws| ws.begin_agent_readiness_generation(target))
        else {
            return;
        };
        let workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(CODEX_READINESS_DELAY).await;
            cx.update(|cx| workspace.update(cx, |ws| ws.mark_agent_ready_if_starting(&generation)));
        })
        .detach();
    }

    // MARK: - Terminal reports

    fn handle_terminal_event(
        &mut self,
        target: &TerminalTarget,
        view: Entity<TerminalView>,
        event: &TerminalEvent,
        cx: &mut Context<Self>,
    ) {
        let (pane, tab) = (target.pane_id.as_str(), target.tab_id.as_str());
        match event {
            TerminalEvent::TitleChanged(title) => {
                self.workspace.update(cx, |ws| ws.rename_tab(pane, tab, title))
            }
            TerminalEvent::WorkingDirectoryChanged(path) => {
                self.workspace.update(cx, |ws| ws.update_working_directory(pane, tab, path))
            }
            TerminalEvent::DesktopNotification { title, body } => {
                cx.emit(ContentEvent::DesktopNotification {
                    target: target.clone(),
                    title: title.clone(),
                    body: body.clone(),
                })
            }
            TerminalEvent::Bell => {
                // Codex on a machine rings the bell for approvals (tmux drops its OSC 9): the
                // same request a local Codex posts as a notification.
                let ws = self.workspace.read(cx);
                let remote_codex = ws.remote_of_tab(pane, tab).is_some()
                    && ws.agent(pane, tab).is_some_and(|agent| agent.profile_id == "codex");
                if remote_codex {
                    cx.emit(ContentEvent::DesktopNotification {
                        target: target.clone(),
                        title: String::new(),
                        body: String::new(),
                    })
                }
            }
            TerminalEvent::CommandFinished { exit_code } => {
                let exit_code = *exit_code;
                self.workspace.update(cx, |ws| {
                    let mut targets = ws.running_command_targets().clone();
                    targets.remove(target);
                    ws.set_running_command_targets(targets);
                    ws.record_terminal_command_finished(target, exit_code);
                    ws.agent_command_did_finish(target, exit_code);
                });
            }
            TerminalEvent::RunningCommandChanged(running) => {
                self.sample_running_commands(cx);
                if *running {
                    self.watch_for_typed_agent(target, view, cx);
                }
            }
            TerminalEvent::ChildExited { exit_code } => {
                let exit_code = *exit_code;
                self.workspace.update(cx, |ws| ws.agent_process_did_exit(target, exit_code));
            }
            TerminalEvent::CloseRequested => dispatch(
                &self.shell,
                Command::Close(CloseTarget::TerminalClosed {
                    pane_id: pane.to_owned(),
                    tab_id: tab.to_owned(),
                }),
                cx,
            ),
            TerminalEvent::ClipboardConfirmationRequested(request) => {
                cx.emit(ContentEvent::ClipboardConfirmation { terminal: view, request: request.clone() })
            }
            TerminalEvent::AgentInputSubmitted => self.workspace.update(cx, |ws| {
                if ws.agent(pane, tab).is_some() {
                    ws.update_agent_status(pane, tab, AgentStatus::Running, Some(false), None);
                }
            }),
            TerminalEvent::CopyModeStateChanged(state) => {
                match state {
                    KeybindingState::Copy | KeybindingState::CopySelection => {
                        self.copy_mode_target = Some(target.clone())
                    }
                    KeybindingState::Normal => {
                        if self.copy_mode_target.as_ref() != Some(target) {
                            return;
                        }
                        self.copy_mode_target = None;
                    }
                    KeybindingState::Prefix => {}
                }
                cx.emit(ContentEvent::CopyModeChanged(*state));
            }
            TerminalEvent::QuoteInReply(text) => {
                cx.emit(ContentEvent::QuoteInReply { target: target.clone(), text: text.clone() });
            }
            TerminalEvent::FocusRequested => self.workspace.update(cx, |ws| ws.focus_tab(pane, tab, false)),
            TerminalEvent::Focused => cx.emit(ContentEvent::SurfaceFocused(target.clone())),
            TerminalEvent::Destroyed => cx.emit(ContentEvent::TerminalDestroyed(view.entity_id().as_u64())),
            TerminalEvent::ProgramStatus(status) => {
                cx.emit(ContentEvent::ProgramStatus { target: target.clone(), status: status.clone() })
            }
            TerminalEvent::ProgramResume(resume) => {
                cx.emit(ContentEvent::ProgramResume { target: target.clone(), resume: resume.clone() })
            }
            TerminalEvent::ClipboardWrite { .. } | TerminalEvent::ClipboardReadRequested(_) => {}
        }
    }

    /// A command started in a terminal: if it turns out to be an agent that opens in Chat UI by
    /// default (Settings ▸ Chat UI), the tab becomes its chat. Shell functions and launchers run
    /// other programs first, so the foreground is looked at briefly off the UI thread with
    /// progressive backoff, stopping early for commands that are not shells/wrappers/agents.
    fn watch_for_typed_agent(
        &mut self,
        target: &TerminalTarget,
        view: Entity<TerminalView>,
        cx: &mut Context<Self>,
    ) {
        let is_local_shell =
            self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).is_some_and(|tab| {
                tab.pane_type == PaneType::Terminal && tab.remote.is_none() && tab.startup_command.is_none()
            });
        if !is_local_shell || !self.shell.read(cx).settings.chat_ui.enabled {
            return;
        }
        let target = target.clone();
        let view = view.downgrade();
        cx.spawn(async move |this, cx| {
            let started = std::time::Instant::now();
            let mut attempt = 0usize;
            while started.elapsed() < TYPED_AGENT_WATCH {
                let Ok(Some(pid)) = view
                    .update(cx, |view, _| view.is_running_command().then(|| view.foreground_pid()).flatten())
                else {
                    return;
                };
                let probe = cx.background_spawn(async move { probe_typed_agent(pid) }).await;
                match probe {
                    TypedAgentProbe::Matched(profile_id) => {
                        let Ok(Some(base_env)) = this.read_with(cx, |this, cx| {
                            this.shell
                                .read(cx)
                                .launches_as_chat(profile_id)
                                .then(|| this.launch_context.base_env.clone())
                        }) else {
                            return;
                        };
                        let outcome = cx
                            .background_spawn(async move {
                                if shell_has_other_jobs(pid) {
                                    return None;
                                }
                                let env = soprano_term::os::process_environment(pid)?;
                                if soprano_launch::typed_account_differs(&env, &base_env) {
                                    return None;
                                }
                                Some(
                                    soprano_term::os::process_cwd(pid)
                                        .map(|cwd| cwd.to_string_lossy().into_owned()),
                                )
                            })
                            .await;
                        if let Some(cwd) = outcome {
                            let _ = this.update(cx, |this, cx| {
                                this.workspace.update(cx, |ws| {
                                    ws.open_typed_agent_as_chat(
                                        &target.pane_id,
                                        &target.tab_id,
                                        profile_id,
                                        cwd.as_deref(),
                                    )
                                });
                            });
                        }
                        return;
                    }
                    TypedAgentProbe::Stop => return,
                    TypedAgentProbe::KeepWatching => {}
                }
                let delay = TYPED_AGENT_BACKOFF[attempt.min(TYPED_AGENT_BACKOFF.len() - 1)];
                attempt += 1;
                cx.background_executor().timer(delay).await;
            }
        })
        .detach();
    }

    /// Whether the agent running as `pid` opens as a chat: not when its CLI is the default, when
    /// ending the shell would end other jobs of it, or when it runs with another account. An
    /// unreadable environment could name any account.
    #[cfg(test)]
    fn opens_typed_agent(&self, profile_id: &str, pid: u32, cx: &App) -> bool {
        self.shell.read(cx).launches_as_chat(profile_id)
            && !shell_has_other_jobs(pid)
            && soprano_term::os::process_environment(pid).is_some_and(|environment| {
                !soprano_launch::typed_account_differs(&environment, &self.launch_context.base_env)
            })
    }

    /// Publishes which terminals, in every window, are running a command.
    pub fn sample_running_commands(&mut self, cx: &mut Context<Self>) {
        let running: HashSet<TerminalTarget> = self
            .contents
            .iter()
            .filter_map(|(target, content)| match content {
                PaneContent::Terminal(view) if view.read(cx).is_running_command() => Some(target.clone()),
                _ => None,
            })
            .collect();
        self.workspace.update(cx, |ws| ws.set_running_command_targets(running));
    }

    /// A pane change moved focus away from the terminal in copy mode: copy mode ends.
    fn cancel_copy_mode_outside_active_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(copy_target) = self.copy_mode_target.clone() else { return };
        let active = {
            let workspace = self.workspace.read(cx);
            let pane_id = workspace.active_pane_id();
            workspace
                .pane(pane_id)
                .and_then(|p| p.active_tab())
                .map(|tab| TerminalTarget::new(pane_id, &tab.id))
        };
        if active.as_ref() == Some(&copy_target) {
            return;
        }
        if let Some(PaneContent::Terminal(view)) = self.contents.get(&copy_target) {
            view.update(cx, |view, cx| view.cancel_copy_mode(cx));
            return;
        }
        self.copy_mode_target = None;
        cx.emit(ContentEvent::CopyModeChanged(KeybindingState::Normal));
    }

    // MARK: - Host queries (dashboard)

    /// Starts the agent of a tab in a window or tab nobody is looking at (a thread opened
    /// from the Agent Dashboard), where laying out the pane would not.
    pub fn start_background_terminal(
        &mut self,
        target: &TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).cloned() else {
            return false;
        };
        if tab.pane_type != PaneType::Agent || tab.is_chat() {
            return false;
        }
        match self.contents.get(target).cloned() {
            Some(PaneContent::Terminal(view)) if !view.read(cx).has_exited() => true,
            Some(PaneContent::Terminal(view)) => {
                let launch = self.launch_for(&tab, target, cx);
                let started = self.terminals.restart(&view, launch, cx);
                if started {
                    self.schedule_readiness(target, cx);
                }
                started
            }
            Some(_) => {
                self.remove_content(target, cx);
                matches!(
                    self.ensure_content(&tab, &target.pane_id, Some(true), window, cx),
                    PaneContent::Terminal(_)
                )
            }
            None => matches!(
                self.ensure_content(&tab, &target.pane_id, Some(true), window, cx),
                PaneContent::Terminal(_)
            ),
        }
    }

    /// The text a live terminal shows.
    pub fn visible_terminal_text(&self, target: &TerminalTarget, cx: &App) -> Option<String> {
        match self.contents.get(target)? {
            PaneContent::Terminal(view) if !view.read(cx).has_exited() => view.read(cx).visible_text(),
            _ => None,
        }
    }

    /// Whether `target`'s agent takes a message now (the Agent Dashboard's composer): a live
    /// terminal, or a chat whose session runs.
    pub fn accepts_prompt(&self, target: &TerminalTarget, cx: &App) -> bool {
        match self.contents.get(target) {
            Some(PaneContent::Chat(view)) => view.read(cx).session().borrow().is_running(),
            Some(PaneContent::Terminal(view)) => !view.read(cx).has_exited(),
            _ => false,
        }
    }

    /// The settings `target`'s chat session offers (the Agent Dashboard's model and thinking
    /// chips); none for a terminal.
    pub fn chat_options(&self, target: &TerminalTarget, cx: &App) -> Vec<AgentChatConfigOption> {
        match self.contents.get(target) {
            Some(PaneContent::Chat(view)) => view.read(cx).session().borrow().config_options().to_vec(),
            _ => Vec::new(),
        }
    }

    /// Sets one of them.
    pub fn set_chat_option(
        &mut self,
        target: &TerminalTarget,
        id: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(PaneContent::Chat(view)) = self.contents.get(target).cloned() {
            view.update(cx, |view, cx| view.set_option(id, value, window, cx));
        }
    }

    /// Starts the agent of a thread's tab (`Workspace::open_thread`), which waits behind its
    /// window's visible tab where nothing would start it. A chat opens with `options` set and
    /// takes `prompt` as its first message once its session is up; a terminal agent got the
    /// prompt on its command line. False when the agent could not start with it.
    pub fn start_thread(
        &mut self,
        target: &TerminalTarget,
        prompt: &str,
        options: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(tab) = self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).cloned() else {
            return false;
        };
        if !tab.is_chat() {
            return self.start_background_terminal(target, window, cx);
        }
        match self.ensure_content(&tab, &target.pane_id, Some(true), window, cx) {
            PaneContent::Chat(view) => {
                view.update(cx, |view, cx| view.submit_opening(options, prompt, window, cx))
            }
            // The agent serves no chat after all: its terminal started without the message.
            _ => false,
        }
    }

    /// A reply typed in the Agent Dashboard: a chat tab's prompt goes through its composer's
    /// submit, a terminal agent gets it typed in. False when it could not be sent.
    pub fn reply_to_agent(
        &mut self,
        prompt: &str,
        target: &TerminalTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.contents.get(target).cloned() {
            Some(PaneContent::Chat(view)) => {
                view.update(cx, |view, cx| view.submit_prompt(prompt, window, cx))
            }
            _ => self.submit_agent_prompt(prompt, target, cx),
        }
    }

    /// Types `prompt` into an agent's terminal and submits it; the agent turns running.
    pub fn submit_agent_prompt(
        &mut self,
        prompt: &str,
        target: &TerminalTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(PaneContent::Terminal(view)) = self.contents.get(target).cloned() else { return false };
        if view.read(cx).has_exited() {
            return false;
        }
        if !view.update(cx, |view, cx| view.submit_text(prompt, cx)) {
            return false;
        }
        self.workspace.update(cx, |ws| {
            ws.update_agent_status(&target.pane_id, &target.tab_id, AgentStatus::Running, Some(false), None)
        });
        true
    }

    /// Drops `paths` onto the terminal (as shell-escaped words) or chat composer (as
    /// attachments) of `target`.
    pub fn drop_paths(
        &mut self,
        target: &TerminalTarget,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.contents.get(target).cloned() {
            Some(PaneContent::Terminal(view)) => {
                let payload = soprano_term::drop_content::DropPayload::files(paths);
                view.update(cx, |view, cx| view.drop_payload(&payload, window, cx));
            }
            Some(PaneContent::Chat(view)) => {
                view.update(cx, |view, cx| view.attach_files(paths, window, cx));
            }
            _ => {}
        }
    }
}

/// Outcome of inspecting a foreground process off the UI thread for [`ContentHost::watch_for_typed_agent`].
enum TypedAgentProbe {
    Matched(&'static str),
    KeepWatching,
    Stop,
}

fn probe_typed_agent(pid: u32) -> TypedAgentProbe {
    let Some(argv) = soprano_term::os::process_arguments(pid) else {
        return TypedAgentProbe::KeepWatching;
    };
    if let Some(profile_id) = soprano_launch::typed_chat_agent(&argv) {
        return TypedAgentProbe::Matched(profile_id);
    }
    if let Some(env) = soprano_term::os::process_environment(pid) {
        let marker = format!("SOPRANO_TYPED_CHAT={pid}:");
        if let Some(name) = env.iter().find_map(|v| v.strip_prefix(&marker))
            && let Some(profile_id) = soprano_launch::setup::PROFILES.iter().copied().find(|p| *p == name)
        {
            return TypedAgentProbe::Matched(profile_id);
        }
    }
    if argv_could_become_typed_agent(&argv) { TypedAgentProbe::KeepWatching } else { TypedAgentProbe::Stop }
}

/// True only when `argv[0]` is a shell, version-manager/shim/wrapper, or JS runtime that might
/// still `exec` into a chat agent. Ordinary commands (`git`, `cargo`, `vim`, `ls`, …) and agent
/// binaries already invoked with non-chat flags (`claude -p …`, `codex exec …`) stop early.
fn argv_could_become_typed_agent(argv: &[String]) -> bool {
    let Some(program) = argv.first() else {
        return false;
    };
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.strip_prefix('-').unwrap_or(name);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "sh" | "bash"
            | "zsh"
            | "fish"
            | "dash"
            | "ash"
            | "ksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "nushell"
            | "pwsh"
            | "elvish"
            | "env"
            | "nohup"
            | "time"
            | "nice"
            | "timeout"
            | "mise"
            | "asdf"
            | "volta"
            | "fnm"
            | "nvm"
            | "nodenv"
            | "nix"
            | "direnv"
            | "npx"
            | "pnpx"
            | "bunx"
            | "node"
            | "bun"
            | "deno"
            | "soprano"
            | "soprano-dev"
    )
}

/// Whether the shell that runs `pid` in its foreground has background jobs too. Copies of the
/// shell itself are its prompt's helpers. Unknown counts as yes: the jobs would end unasked.
fn shell_has_other_jobs(pid: u32) -> bool {
    use soprano_ipc::agent_event::process::parent_and_name;
    let Some((shell, _)) = parent_and_name(pid as i32) else { return true };
    let shell = shell as u32;
    let (Some(name), Some(children)) =
        (soprano_term::os::process_name(shell), soprano_term::os::process_children(shell))
    else {
        return true;
    };
    children.into_iter().any(|child| {
        child != pid && soprano_term::os::process_name(child).is_some_and(|child_name| child_name != name)
    })
}

/// The launch spec for a tab (`TerminalConfig.forCommand` / `.forAgent` / plain shell).
pub fn launch_spec(ctx: &LaunchContext, tab: &PaneTab, pane_id: &str) -> LaunchSpec {
    let cwd = tab.cwd.as_deref();
    if tab.pane_type == PaneType::Terminal
        && let Some(command) = &tab.startup_command
    {
        return LaunchSpec::for_command(ctx, command, cwd, pane_id, &tab.id);
    }
    if tab.pane_type == PaneType::Agent
        && let Some(agent) = &tab.agent
        && let Some(profile) = AgentCatalog::shared().profile(&agent.profile_id)
    {
        let adjustments = soprano_accounts::AccountLaunchState::shared().adjustments(&profile.id);
        let accounts = soprano_launch::AccountAdjustments {
            environment: adjustments.environment,
            arguments: adjustments.arguments,
        };
        let mcp_dir = std::env::temp_dir().join("soprano-orch-mcp");
        let mut request = AgentRequest::new(&profile, pane_id, &tab.id);
        request.cwd = cwd;
        request.conversation = agent.conversation.as_ref();
        request.launch = agent.launch.as_ref();
        request.accounts = &accounts;
        request.orchestrator_mcp_dir = Some(&mcp_dir);
        return LaunchSpec::for_agent(ctx, &request);
    }
    LaunchSpec::default_shell(ctx, cwd, pane_id, &tab.id)
}

/// The launch spec for a tab whose program runs on a remote machine: its command, agent or shell
/// there. The local accounts layer has no say on another machine.
pub fn remote_launch_spec(
    ctx: &LaunchContext,
    tab: &PaneTab,
    pane_id: &str,
    target: RemoteTarget<'_>,
) -> LaunchSpec {
    if tab.pane_type == PaneType::Terminal
        && let Some(command) = &tab.startup_command
    {
        return LaunchSpec::remote(ctx, target, RemoteProgram::Command(command), pane_id, &tab.id);
    }
    if tab.pane_type == PaneType::Agent
        && let Some(agent) = &tab.agent
        && let Some(profile) = AgentCatalog::shared().profile(&agent.profile_id)
    {
        let mut request = AgentRequest::new(&profile, pane_id, &tab.id);
        request.conversation = agent.conversation.as_ref();
        request.launch = agent.launch.as_ref();
        return LaunchSpec::remote(ctx, target, RemoteProgram::Agent(&request), pane_id, &tab.id);
    }
    LaunchSpec::remote(ctx, target, RemoteProgram::Shell, pane_id, &tab.id)
}

/// Now in nanoseconds since 1970: a restart's generation, compared with a stop's moment on
/// the machine (`remote_kill_command`).
fn now_stamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    now.as_nanos().to_string()
}

/// What an OSC 7577 resume report means for its tab: a `hermes … --resume <id>` command makes
/// the tab a Hermes agent tab (Hermes started by hand in a plain terminal too) and records the
/// session as its conversation, which the tab resumes on restore. Returns whether it was taken.
///
/// Other commands, and clears, change nothing: the agent's stop arrives on its own. Remote
/// tabs are skipped: their token never leaves this computer, and a session there would not be
/// in this computer's Hermes database (`home`).
pub(crate) fn record_program_resume(
    workspace: &mut soprano_model::Workspace,
    target: &TerminalTarget,
    resume: &ProgramResume,
    home: &Path,
) -> bool {
    let ProgramResume::Report { argv, cwd, .. } = resume else { return false };
    if workspace.remote_of_tab(&target.pane_id, &target.tab_id).is_some() {
        return false;
    }
    let Some(conversation) = AgentConversation::from_hermes_resume_command(argv, cwd.as_deref(), home) else {
        return false;
    };
    const HERMES: &str = "hermes";
    if workspace
        .attach_agent_if_needed(&target.pane_id, &target.tab_id, HERMES)
        .is_none_or(|agent| agent.profile_id != HERMES)
    {
        return false;
    }
    workspace.record_agent_conversation(conversation, &target.pane_id, &target.tab_id, Some(HERMES));
    true
}

pub fn terminal_launch(spec: &LaunchSpec) -> TerminalLaunch {
    TerminalLaunch {
        argv: spec.argv.clone(),
        cwd: spec.cwd.clone(),
        env: spec.env.clone(),
        initial_input: spec.initial_input.clone(),
        wait_after_command: spec.wait_after_command,
    }
}

/// The terminal palette of a Soprano theme (ThemeManager → GhosttyAppManager glue).
pub fn terminal_theme(theme: &soprano_ui::theme::AppTheme) -> TerminalTheme {
    let colors = &theme.terminal;
    TerminalTheme {
        background: colors.background,
        foreground: colors.foreground,
        cursor: colors.cursor,
        cursor_text: colors.cursor_accent,
        selection_background: colors.selection_background,
        palette: colors.ansi,
    }
}

/// Shows `path` in the window's file pane's reusable reader, or a new reader pane when the
/// window has no file pane (the explorer's and the editor's Open Markdown Preview).
pub fn preview_markdown_in_file_pane(ws: &mut soprano_model::Workspace, path: &Path) {
    let window_id = ws.active_window_id().to_owned();
    match ws.file_pane(&window_id) {
        Some(pane) => {
            ws.preview_markdown(path, &pane);
        }
        None => {
            ws.spawn_markdown(path, None);
        }
    }
}

/// A reader's external link: web pages open in a browser pane, anything else (mailto) in
/// the system's handler.
fn open_external(workspace: &WorkspaceHandle, url: &str, cx: &mut App) {
    if url.starts_with("http://") || url.starts_with("https://") {
        workspace.update(cx, |ws| ws.spawn_browser(Some(url)));
    } else {
        cx.open_url(url);
    }
}

/// Whether two paths name the same file, compared the way the model compares tab files.
fn same_file(a: &Path, b: &Path) -> bool {
    file_url::comparable_path(a) == file_url::comparable_path(b)
}

/// Fast, shell-free check for which chat-capable agents are on `ctx`'s `PATH` (or bundled via
/// `ctx.agent_command`), preserving catalog order.
fn chat_profile_for_provider(provider: AccountProvider) -> Option<&'static str> {
    match provider {
        AccountProvider::Antigravity => Some("agy"),
        AccountProvider::Claude => Some("claude-code"),
        AccountProvider::Codex => None,
    }
}

fn discover_installed_on_path(ctx: &LaunchContext) -> Vec<String> {
    let profiles = soprano_launch::ChatLaunch::chat_profiles();
    profiles.into_iter().filter(|profile| is_agent_on_path(ctx, profile)).map(|profile| profile.id).collect()
}

fn is_agent_on_path(ctx: &LaunchContext, profile: &soprano_types::AgentProfile) -> bool {
    let argv = ctx.agent_command(profile, true);
    let Some(program) = argv.first() else { return false };
    let program_path = Path::new(program);
    if program_path.is_absolute() {
        return program_path.is_file();
    }
    let mut dirs: Vec<PathBuf> = ctx
        .shell_env
        .as_ref()
        .and_then(|env| env.get("PATH"))
        .or_else(|| ctx.base_env.get("PATH"))
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default();
    for extra in [
        ctx.home.join(".local/bin"),
        ctx.home.join(".bun/bin"),
        ctx.home.join(".cargo/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ] {
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    dirs.into_iter().any(|dir| {
        let candidate = dir.join(program);
        candidate.is_file() || (cfg!(windows) && dir.join(format!("{program}.exe")).is_file())
    })
}

/// Checks which chat-capable agent CLIs are installed, first on `PATH` and then (for any not yet
/// found) with one login-shell lookup so version-manager installs (`nvm`, `mise`, …) are found.
#[cfg(not(test))]
fn discover_installed_chat_agents(
    ctx: &LaunchContext,
    profiles: &[soprano_types::AgentProfile],
) -> Vec<String> {
    let mut found: HashSet<String> = profiles
        .iter()
        .filter(|profile| is_agent_on_path(ctx, profile))
        .map(|profile| profile.id.clone())
        .collect();
    let missing: Vec<&soprano_types::AgentProfile> =
        profiles.iter().filter(|profile| !found.contains(&profile.id)).collect();
    if !missing.is_empty() && ctx.shell_env.is_none() {
        let output = match soprano_launch::ShellFlavor::of(&ctx.login_shell) {
            soprano_launch::ShellFlavor::Posix => {
                let script: Vec<String> = missing
                    .iter()
                    .map(|p| {
                        format!(
                            "command -v {} >/dev/null 2>&1 && printf '%s\\n' {}",
                            soprano_launch::shell_quoted(&p.command),
                            soprano_launch::shell_quoted(&p.id),
                        )
                    })
                    .collect();
                std::process::Command::new(&ctx.login_shell).args(["-lic", &script.join("; ")]).output().ok()
            }
            soprano_launch::ShellFlavor::PowerShell => {
                let script: Vec<String> = missing
                    .iter()
                    .map(|p| {
                        format!(
                            "if (Get-Command -ErrorAction SilentlyContinue '{}') {{ Write-Output '{}' }}",
                            p.command.replace('\'', "''"),
                            p.id.replace('\'', "''"),
                        )
                    })
                    .collect();
                std::process::Command::new(&ctx.login_shell)
                    .args(["-NoLogo", "-Command", &script.join("; ")])
                    .output()
                    .ok()
            }
        };
        if let Some(output) = output {
            for line in String::from_utf8_lossy(&output.stdout).lines() {
                let id = line.trim();
                if missing.iter().any(|p| p.id == id) {
                    found.insert(id.to_owned());
                }
            }
        }
    }
    profiles.iter().filter(|p| found.contains(&p.id)).map(|p| p.id.clone()).collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    use gpui::TestAppContext;
    use soprano_config::{AppSettings, DefaultKeybindings};
    use soprano_launch::Resources;
    use soprano_model::Workspace;
    use soprano_platform::StateStore;
    use soprano_types::SplitDirection;

    use super::*;

    /// Never spawns a shell: records each start and fails it, so content stays `Failed`;
    /// with `program_cwd` it starts `cat` there instead (a real PTY, not the user's shell).
    #[derive(Default)]
    struct RecordingTerminals {
        created: RefCell<Vec<TerminalLaunch>>,
        font_sizes: RefCell<Vec<f32>>,
        detached: RefCell<Vec<Vec<String>>>,
        program_cwd: Option<std::path::PathBuf>,
    }

    impl TerminalFactory for RecordingTerminals {
        fn create(
            &self,
            launch: TerminalLaunch,
            settings: TerminalSettings,
            window: &mut Window,
            cx: &mut App,
        ) -> anyhow::Result<Entity<TerminalView>> {
            self.created.borrow_mut().push(launch);
            self.font_sizes.borrow_mut().push(settings.font_size);
            let Some(cwd) = &self.program_cwd else { anyhow::bail!("no shells in tests") };
            let home = cwd.display().to_string();
            let launch = TerminalLaunch {
                argv: vec!["/bin/sh".into(), "-c".into(), "exec cat".into()],
                cwd: Some(cwd.clone()),
                env: [("PATH".to_owned(), "/bin:/usr/bin".to_owned()), ("HOME".to_owned(), home)].into(),
                ..TerminalLaunch::default()
            };
            TerminalView::spawn(launch, settings, window, cx)
        }

        fn restart(&self, _: &Entity<TerminalView>, _: TerminalLaunch, _: &mut App) -> bool {
            false
        }

        fn run_detached(&self, argv: Vec<String>) {
            self.detached.borrow_mut().push(argv);
        }
    }

    pub(crate) fn context() -> LaunchContext {
        LaunchContext {
            agent_setup: None,
            soprano_bin: "/Applications/Soprano.app/Contents/MacOS/Soprano".into(),
            app_pid: 42,
            socket: Some("/tmp/soprano-test.sock".into()),
            app_version: "0.6.0".into(),
            login_shell: "/bin/zsh".into(),
            resources: Resources::none(),
            base_env: BTreeMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]),
            shell_env: None,
            home: "/Users/test".into(),
            platform: soprano_launch::spec::Platform::Unix,
            shell_integration: soprano_launch::ShellIntegrationConfig::default(),
        }
    }

    fn host(
        workspace: Workspace,
        cx: &mut TestAppContext,
    ) -> (WorkspaceHandle, Entity<ContentHost>, Rc<RecordingTerminals>, &mut gpui::VisualTestContext) {
        host_with(workspace, RecordingTerminals::default(), cx)
    }

    fn host_with(
        workspace: Workspace,
        terminals: RecordingTerminals,
        cx: &mut TestAppContext,
    ) -> (WorkspaceHandle, Entity<ContentHost>, Rc<RecordingTerminals>, &mut gpui::VisualTestContext) {
        let terminals = Rc::new(terminals);
        let factory: Rc<dyn TerminalFactory> = terminals.clone();
        let cx = cx.add_empty_window();
        let (workspace, host) = cx.update(|window, cx| {
            let workspace = WorkspaceHandle::new(workspace, cx);
            let shell = cx.new(|_| {
                Shell::new(
                    StateStore::in_memory(),
                    AppSettings::default_settings(),
                    DefaultKeybindings::config(),
                )
            });
            let host = cx.new(|cx| {
                ContentHost::new(
                    workspace.clone(),
                    shell,
                    factory,
                    context(),
                    TerminalSettings::default(),
                    cx.new(|_| EditorDocuments::new()),
                    StateStore::in_memory(),
                    window,
                    cx,
                )
            });
            (workspace, host)
        });
        cx.run_until_parked();
        (workspace, host, terminals, cx)
    }

    fn active_target(workspace: &WorkspaceHandle, cx: &mut gpui::VisualTestContext) -> TerminalTarget {
        cx.update(|_, cx| {
            let ws = workspace.read(cx);
            let pane = ws.active_pane_id().to_owned();
            let tab = ws.pane(&pane).and_then(|p| p.active_tab()).map(|t| t.id.clone()).expect("tab");
            TerminalTarget::new(pane, tab)
        })
    }

    /// An agent that never starts and never answers.
    struct SilentPeer;

    impl soprano_chat::JsonRpcPeer for SilentPeer {
        fn start(&mut self, _: soprano_chat::PeerSink) -> std::io::Result<()> {
            Ok(())
        }

        fn request(&mut self, _: &str, _: serde_json::Value) -> Result<u64, soprano_chat::JsonRpcError> {
            Ok(1)
        }

        fn notify(&mut self, _: &str, _: serde_json::Value) {}

        fn reply(&mut self, _: serde_json::Value, _: Result<serde_json::Value, soprano_chat::JsonRpcError>) {}

        fn terminate(&mut self) {}

        fn has_exited(&self) -> bool {
            true
        }
    }

    /// Regression: the main view puts the keyboard back on the active pane's content after
    /// every workspace change unless the content has it, and asked a chat only about its
    /// composer. A working agent changes the workspace several times a second, so the keyboard
    /// left the chat's model picker and its conversation mid-key.
    #[gpui::test]
    fn a_chat_has_the_keyboard_while_its_conversation_does(cx: &mut TestAppContext) {
        let (view, cx) = chat_in_window(cx);
        let content = PaneContent::Chat(view.clone());

        cx.update(|window, cx| {
            let composer = content.focus_handle(cx).expect("composer");
            window.focus(&composer, cx);
        });
        cx.run_until_parked();
        assert!(cx.update(|window, cx| content.contains_focused(window, cx)));

        cx.update(|window, cx| {
            let conversation = view.read(cx).timeline().focus_handle(cx);
            window.focus(&conversation, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let composer = content.focus_handle(cx).expect("composer");
            assert!(!composer.contains_focused(window, cx));
            assert!(content.contains_focused(window, cx));
        });
    }

    /// Regression: the keyboard's owner was looked up through each content's focus handle,
    /// which for a chat is only its composer. With the Find-in-Chat field focused the chat
    /// did not count, so ⇧⌘G toggled the Source Control sidebar instead of stepping back.
    #[gpui::test]
    fn shift_cmd_g_in_the_find_in_chat_field_is_left_to_the_chat(cx: &mut TestAppContext) {
        let (view, cx) = chat_in_window(cx);
        let content = PaneContent::Chat(view.clone());
        cx.update(|window, cx| view.update(cx, |view, cx| view.open_find(window, cx)));
        cx.run_until_parked();

        cx.update(|window, cx| {
            let composer = content.focus_handle(cx).expect("composer");
            assert!(!composer.contains_focused(window, cx), "the find field has the keyboard");
            let focused = focused_content_of([&content], window, cx);
            assert_eq!(focused, soprano_keys::FocusedContent::Chat);
            let command_shift = soprano_keys::Modifiers { cmd: true, shift: true, ..Default::default() };
            assert!(focused.owns_chord("g", command_shift));
        });
    }

    /// A chat view on an agent that never answers, as a window's root.
    fn chat_in_window(cx: &mut TestAppContext) -> (Entity<ChatView>, &mut gpui::VisualTestContext) {
        cx.update(soprano_ui::init_for_tests);
        let chat: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::default();
        let stash = chat.clone();
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let launch = soprano_chat::AgentChatLaunch {
                profile_id: "omp".into(),
                agent_name: "omp".into(),
                spec: soprano_chat::LaunchSpec {
                    argv: vec!["omp".into(), "acp".into()],
                    cwd: "/work/repo".into(),
                    env: Vec::new(),
                },
                tool_style: soprano_chat::AcpToolStyle::Omp,
                mcp_servers: Vec::new(),
            };
            let session = soprano_chat::AgentChatSession::with_peer_factory(
                launch,
                Box::new(|_| Box::new(SilentPeer) as Box<dyn soprano_chat::JsonRpcPeer>),
            );
            let view = cx.new(|cx| ChatView::new(session, "omp", window, cx));
            *stash.borrow_mut() = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let view = chat.borrow().clone().expect("chat");
        (view, cx)
    }

    /// Regression: only a terminal taking the keyboard made it the focused surface. Typing in
    /// a chat left the last terminal focused, so the chat's own finished turn marked its tab
    /// and posted a banner, and the terminal you had left got none.
    #[gpui::test]
    fn a_chat_that_took_the_keyboard_posts_no_banner_when_its_turn_ends(cx: &mut TestAppContext) {
        let mut workspace = Workspace::new();
        let pane = workspace.active_pane_id().to_owned();
        let terminal = TerminalTarget::new(&pane, workspace.pane(&pane).expect("pane").tabs[0].id.clone());
        // An agent tab stands in for the chat: a real one would start its agent.
        let tab = workspace.add_tab_to_pane(&pane, PaneType::Agent, Some("omp"), None).expect("tab");
        let chat = TerminalTarget::new(&pane, &tab);
        let (workspace, host, _, cx) = host(workspace, cx);
        let manager =
            soprano_notify::NotificationManager::with_backend(None, StateStore::in_memory(), || false);
        let notifications = Rc::new(RefCell::new(manager));
        cx.update(|_, cx| {
            let (workspace, notifications) = (workspace.clone(), notifications.clone());
            cx.subscribe(&host, move |_, event: &ContentEvent, cx| {
                workspace.update(cx, |ws| match event {
                    ContentEvent::SurfaceFocused(target) => {
                        notifications.borrow_mut().surface_did_focus(ws, target.clone())
                    }
                    ContentEvent::ChatStatus(event) => {
                        notifications.borrow_mut().handle_chat_event(ws, event.clone())
                    }
                    _ => {}
                })
            })
            .detach();
        });
        cx.update(|_, cx| {
            workspace.update(cx, |ws| notifications.borrow_mut().surface_did_focus(ws, terminal.clone()))
        });

        let report = |event: ChatViewEvent, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| host.update(cx, |host, cx| host.handle_chat_event(&chat, "omp", &event, cx)));
            cx.run_until_parked();
        };
        report(ChatViewEvent::FocusRequested, cx);
        assert_eq!(notifications.borrow().focused_target(), Some(chat.clone()));
        report(
            ChatViewEvent::Agent(AgentChatEvent::Status {
                status: AgentStatus::Waiting,
                waiting_reason: Some(soprano_types::AgentWaitingReason::TurnEnded),
                notify: true,
                message: None,
            }),
            cx,
        );
        let marked = cx.update(|_, cx| {
            workspace.read(cx).agent(&chat.pane_id, &chat.tab_id).map(|agent| agent.needs_attention)
        });
        assert_eq!(marked, Some(false));
    }

    #[gpui::test]
    fn returning_from_chat_ui_replaces_the_tab_with_a_plain_shell_terminal(cx: &mut TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let mut workspace = Workspace::new();
        let pane = workspace.spawn_agent("omp", Some("/work/repo"), true).expect("chat pane");
        let tab = workspace.pane(&pane).expect("pane").tabs[0].id.clone();
        let target = TerminalTarget::new(&pane, &tab);
        // Keep the chat stopped so ContentHost builds a real ChatView without spawning `omp`.
        workspace.stop_agent(&target);
        let (workspace, host, terminals, cx) = host(workspace, cx);
        cx.update(|_, cx| {
            assert!(
                matches!(host.read(cx).content(&target), Some(PaneContent::Chat(_))),
                "the chat view is hosted before returning"
            );
        });
        terminals.created.borrow_mut().clear();

        cx.update(|_, cx| {
            host.update(cx, |host, cx| {
                host.handle_chat_event(&target, "omp", &ChatViewEvent::ReturnToTerminalRequested, cx)
            });
        });
        cx.run_until_parked();

        let tab_state = cx.update(|_, cx| workspace.read(cx).tab(&pane, &tab).cloned().expect("tab"));
        assert_eq!(tab_state.pane_type, PaneType::Terminal);
        assert!(!tab_state.is_chat());
        assert!(tab_state.agent.is_none());
        assert_eq!(tab_state.cwd.as_deref(), Some("/work/repo"));
        assert_eq!(tab_state.title, "repo");
        let created = terminals.created.borrow();
        assert_eq!(created.len(), 1, "returning to terminal starts a fresh shell");
        assert_eq!(created[0].cwd.as_deref(), Some(Path::new("/work/repo")));
        assert_eq!(created[0].argv, vec!["/bin/zsh", "-l"]);
    }

    #[gpui::test]
    fn new_chat_replaces_the_view_and_drops_the_old_draft_without_opening_a_terminal(
        cx: &mut TestAppContext,
    ) {
        cx.update(soprano_ui::init_for_tests);
        let mut model = Workspace::new();
        let pane = model.spawn_agent("omp", Some("/work/repo"), true).expect("chat");
        let target = TerminalTarget::new(&pane, &model.pane(&pane).unwrap().tabs[0].id);
        model.stop_agent(&target);
        let (workspace, host, terminals, cx) = host(model, cx);
        terminals.created.borrow_mut().clear();
        let old = cx.update(|window, cx| {
            let view = host.read(cx).chat_for(&target).unwrap();
            view.read(cx)
                .composer()
                .clone()
                .update(cx, |composer, cx| composer.set_text("unsent", window, cx));
            view
        });
        cx.update(|_, cx| {
            workspace.update(cx, |ws| {
                assert!(ws.new_chat_in_tab(&target));
                // Keep the new view stopped too, so no real agent process runs in this test.
                ws.stop_agent(&target);
            })
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            let new = host.read(cx).chat_for(&target).unwrap();
            assert_ne!(old.entity_id(), new.entity_id());
            assert!(new.read(cx).composer().read(cx).text(cx).is_empty());
            let session = new.read(cx).session();
            assert!(session.borrow().session_id().is_none());
            assert!(session.borrow().thread().turns.is_empty());
            assert!(terminals.created.borrow().is_empty());
        });
    }

    #[gpui::test]
    fn new_chat_in_tab_clears_previous_sessions_subagents_without_affecting_other_tabs(
        cx: &mut TestAppContext,
    ) {
        cx.update(soprano_ui::init_for_tests);
        let mut model = Workspace::new();
        let pane_a = model.spawn_agent("omp", Some("/work/repo"), true).expect("chat a");
        let target_a = TerminalTarget::new(&pane_a, &model.pane(&pane_a).unwrap().tabs[0].id);
        let pane_b = model.spawn_agent("omp", Some("/work/repo"), true).expect("chat b");
        let target_b = TerminalTarget::new(&pane_b, &model.pane(&pane_b).unwrap().tabs[0].id);
        model.stop_agent(&target_a);
        model.stop_agent(&target_b);
        let (workspace, host, _, cx) = host(model, cx);

        let orchestrator = cx.update(|_, cx| {
            let orch = cx.new(|_| {
                crate::orchestrator::Orchestrator::new(
                    std::env::temp_dir().join("soprano-new-chat-subagents"),
                )
            });
            let feed = cx.new(|cx| {
                let mut feed = SubagentFeed::new(
                    &workspace,
                    soprano_agents::SubagentMonitor::with_home(
                        std::env::temp_dir(),
                        std::time::Duration::from_secs(60),
                    ),
                    cx,
                );
                feed.set_orchestrator(orch.clone(), cx);
                feed
            });
            host.update(cx, |host, cx| {
                host.set_orchestrator(orch.clone(), cx);
                host.set_subagent_feed(feed, cx);
            });
            orch.update(cx, |orch, cx| {
                orch.insert_test_task("orch-a1", &target_a.tab_id, soprano_types::SubagentState::Done, cx);
                orch.insert_test_task("orch-a2", &target_a.tab_id, soprano_types::SubagentState::Done, cx);
                orch.insert_test_task("orch-b1", &target_b.tab_id, soprano_types::SubagentState::Done, cx);
            });
            orch
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            assert_eq!(host.read(cx).subagents_for(&target_a, cx).len(), 2);
            assert_eq!(host.read(cx).subagents_for(&target_b, cx).len(), 1);
            workspace.update(cx, |ws| {
                assert!(ws.new_chat_in_tab(&target_a));
                ws.stop_agent(&target_a);
            });
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            assert!(
                host.read(cx).subagents_for(&target_a, cx).is_empty(),
                "a fresh chat session in the same tab must not show the previous session's subagents"
            );
            assert!(orchestrator.read(cx).subagents(&target_a.tab_id).is_empty());
            assert_eq!(
                host.read(cx).subagents_for(&target_b, cx).len(),
                1,
                "other tabs' subagents must stay untouched"
            );
            // Closing tab B clears its orchestrated subagents too.
            workspace.update(cx, |ws| {
                ws.remove_tab_from_pane(&target_b.pane_id, &target_b.tab_id);
            });
        });
        cx.run_until_parked();

        cx.update(|_, cx| {
            assert!(orchestrator.read(cx).subagents(&target_b.tab_id).is_empty());
        });
    }

    #[gpui::test]
    fn comments_on_a_files_lines_go_to_the_chat_last_worked_in(cx: &mut TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let folder = tempfile::tempdir().expect("folder");
        let code = folder.path().join("main.rs");
        std::fs::write(&code, "fn main() {}\n").expect("write");
        let mut model = Workspace::new();
        let chat = |profile: &str, model: &mut Workspace| {
            let pane = model.spawn_agent(profile, Some("/work/repo"), true).expect("chat");
            let target = TerminalTarget::new(&pane, &model.pane(&pane).unwrap().tabs[0].id);
            // Stopped, so no real agent process runs in this test.
            model.stop_agent(&target);
            target
        };
        let claude = chat("claude-code", &mut model);
        let codex = chat("codex", &mut model);
        let editor = model.open_editor(&code, false, None).expect("editor");
        model.take_changes();
        model.take_events();
        let (workspace, host, _, cx) = host(model, cx);
        for target in [&claude, &codex, &editor] {
            cx.update(|_, cx| {
                workspace.update(cx, |ws| ws.focus_tab(&target.pane_id, &target.tab_id, false))
            });
            cx.run_until_parked();
        }
        let comment = LineComment {
            path: code.clone(),
            lines: 1..=1,
            before_change: false,
            code: "fn main() {}".into(),
            is_diff: false,
            comment: "Say hello".into(),
        };
        let notes = |target: &TerminalTarget, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                let chat = host.read(cx).chat_for(target).expect("chat");
                chat.read(cx).composer().read(cx).notes().len()
            })
        };
        for (worked_in, expected) in [(&codex, (0, 1)), (&claude, (1, 1))] {
            cx.update(|_, cx| {
                host.update(cx, |host, cx| {
                    host.handle_chat_event(worked_in, "agent", &ChatViewEvent::FocusRequested, cx)
                })
            });
            cx.run_until_parked();
            let Some(PaneContent::Editor(view)) = cx.update(|_, cx| host.read(cx).content(&editor).cloned())
            else {
                panic!("no editor")
            };
            cx.update(|_, cx| {
                view.update(cx, |_, cx| cx.emit(EditorEvent::CommentAdded(comment.clone())));
            });
            cx.run_until_parked();
            assert_eq!((notes(&claude, cx), notes(&codex, cx)), expected);
        }
    }

    #[gpui::test]
    fn a_chats_model_and_effort_are_saved_with_its_tab(cx: &mut TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let mut model = Workspace::new();
        let pane = model.spawn_agent("claude-code", Some("/work/repo"), true).expect("chat");
        let target = TerminalTarget::new(&pane, &model.pane(&pane).unwrap().tabs[0].id);
        // Stopped, so no real agent process runs in this test.
        model.stop_agent(&target);
        let (workspace, host, _, cx) = host(model, cx);
        let options = vec![("model".to_owned(), "opus".to_owned()), ("effort".to_owned(), "high".to_owned())];
        let event = ChatViewEvent::Agent(AgentChatEvent::Settings(options.clone()));
        cx.update(|_, cx| {
            host.update(cx, |host, cx| host.handle_chat_event(&target, "Claude Code", &event, cx));
            let saved = workspace.read(cx).snapshot_workspace();
            let tab = saved.panes.iter().flat_map(|p| &p.tabs).find(|t| t.id == target.tab_id).unwrap();
            assert_eq!(tab.chat_options, options);
        });
    }

    #[gpui::test]
    fn a_new_chat_starts_with_the_model_and_effort_picked_last(cx: &mut TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        // Every chat is stopped, so no real agent process runs in this test.
        let stopped_chat = |model: &mut Workspace, profile: &str| {
            let pane = model.spawn_agent(profile, Some("/work/repo"), true).expect("chat");
            let target = TerminalTarget::new(&pane, &model.pane(&pane).unwrap().tabs[0].id);
            model.stop_agent(&target);
            target
        };
        let mut model = Workspace::new();
        let first = stopped_chat(&mut model, "claude-code");
        let (workspace, host, _, cx) = host(model, cx);
        let options = |model: &str, effort: &str| {
            vec![("model".to_owned(), model.to_owned()), ("effort".to_owned(), effort.to_owned())]
        };
        let report = |event: AgentChatEvent, cx: &mut gpui::VisualTestContext| {
            cx.update(|_, cx| {
                host.update(cx, |host, cx| {
                    host.handle_chat_event(&first, "Claude Code", &ChatViewEvent::Agent(event), cx)
                })
            });
        };
        report(AgentChatEvent::Picked(options("opus", "high")), cx);
        // What a chat merely opened on is no pick.
        report(AgentChatEvent::Settings(options("default", "medium")), cx);

        // What the agent offers, on its own defaults.
        let offered = soprano_chat::session::AgentChatConfigOption::parse(Some(&serde_json::json!([
            {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "default",
             "options": [{"value": "default", "name": "Default"}, {"value": "opus", "name": "Opus"}]},
            {"id": "effort", "name": "Effort", "category": "thought_level", "type": "select",
             "currentValue": "medium",
             "options": [{"value": "medium", "name": "Medium"}, {"value": "high", "name": "High"}]},
        ])));
        cx.update(|_, cx| {
            host.update(cx, |host, cx| {
                host.record_chat_config_options("claude-code".into(), offered.clone(), cx);
                host.record_chat_config_options("codex".into(), offered, cx);
            })
        });
        let mut shown = |open: &dyn Fn(&mut Workspace) -> TerminalTarget| {
            let target = cx.update(|_, cx| workspace.update(cx, |ws| open(ws)));
            cx.run_until_parked();
            cx.update(|_, cx| {
                let options = host.read(cx).chat_options(&target, cx);
                options.into_iter().map(|o| (o.id, o.current_value)).collect::<Vec<_>>()
            })
        };
        let resumed = shown(&|ws| {
            let conversation = AgentConversation::new("6f1f0f0e-0000-4000-8000-000000000001");
            let pane = ws.resume_agent_session("claude-code", conversation, true, false).expect("chat");
            let target = TerminalTarget::new(&pane, &ws.pane(&pane).unwrap().tabs[0].id);
            ws.stop_agent(&target);
            target
        });
        assert_eq!(resumed, options("default", "medium"), "a conversation stays on its own model");
        assert_eq!(shown(&|ws| stopped_chat(ws, "claude-code")), options("opus", "high"));
        assert_eq!(shown(&|ws| stopped_chat(ws, "codex")), options("default", "medium"), "its own memory");
    }

    #[gpui::test]
    fn switching_agents_in_chat_ui_reuses_the_chat_view_and_remembers_the_last_agent(
        cx: &mut TestAppContext,
    ) {
        cx.update(soprano_ui::init_for_tests);
        let mut workspace = Workspace::new();
        let pane = workspace.spawn_agent("claude-code", Some("/work/repo"), true).expect("chat pane");
        let tab = workspace.pane(&pane).expect("pane").tabs[0].id.clone();
        let target = TerminalTarget::new(&pane, &tab);
        // Keep stopped so initial make_chat doesn't spawn a real CLI.
        workspace.stop_agent(&target);
        let (workspace, host, _terminals, cx) = host(workspace, cx);

        let before_view = cx.update(|_, cx| host.read(cx).chat_for(&target).expect("chat view"));
        assert_eq!(cx.update(|_, cx| before_view.read(cx).agent_name().to_owned()), "Claude Code");

        // Verify installed-agent filtering keeps all chat profiles when none are on PATH,
        // and updates the tab + last_chat_agent when switching.
        cx.update(|_, cx| {
            host.update(cx, |host, cx| {
                let available = host.available_chat_agents(Some("claude-code"), cx);
                assert!(available.iter().any(|a| a.profile_id == "claude-code"));
                assert!(available.iter().any(|a| a.profile_id == "codex"));
                assert!(available.iter().any(|a| a.profile_id == "agy"));
                host.shell.read(cx).record_last_chat_agent("codex");
                assert_eq!(host.shell.read(cx).last_chat_agent().as_deref(), Some("codex"));
            });
        });

        // Switch via workspace model and verify the ChatView entity is not torn down.
        cx.update(|_, cx| {
            assert!(workspace.update(cx, |ws| ws.switch_chat_agent(&pane, &tab, "codex")));
        });
        cx.run_until_parked();
        let after_view = cx.update(|_, cx| host.read(cx).chat_for(&target).expect("chat view still hosted"));
        assert_eq!(before_view.entity_id(), after_view.entity_id(), "same ChatView entity stays mounted");
        let tab_state = cx.update(|_, cx| workspace.read(cx).tab(&pane, &tab).cloned().expect("tab"));
        assert_eq!(tab_state.agent.as_ref().map(|a| a.profile_id.as_str()), Some("codex"));
        assert_eq!(tab_state.title, "Codex: repo");
    }

    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn extra_control_c_presses_after_returning_from_chat_ui_do_not_abort_shell_startup(
        cx: &mut TestAppContext,
    ) {
        struct ZshStartupTerminals {
            home: std::path::PathBuf,
            target_pane: String,
        }

        impl TerminalFactory for ZshStartupTerminals {
            fn create(
                &self,
                mut launch: TerminalLaunch,
                settings: TerminalSettings,
                window: &mut Window,
                cx: &mut App,
            ) -> anyhow::Result<Entity<TerminalView>> {
                if launch.env.get("SOPRANO_PANE_ID").map(String::as_str) != Some(self.target_pane.as_str()) {
                    anyhow::bail!("skip non-target pane in test");
                }
                // Keep the test isolated from the user's real shell startup files while keeping
                // whatever ZDOTDIR / SOPRANO_ZSH_ZDOTDIR the launch spec selected.
                let home = self.home.display().to_string();
                launch.cwd = Some(self.home.clone());
                launch.env.insert("HOME".into(), home.clone());
                if !launch.env.contains_key("ZDOTDIR") {
                    launch.env.insert("ZDOTDIR".into(), home);
                } else if launch.env.contains_key("SOPRANO_ZSH_ZDOTDIR") {
                    launch.env.insert("SOPRANO_ZSH_ZDOTDIR".into(), home);
                }
                TerminalView::spawn(launch, settings, window, cx)
            }

            fn restart(&self, _: &Entity<TerminalView>, _: TerminalLaunch, _: &mut App) -> bool {
                false
            }

            fn run_detached(&self, _: Vec<String>) {}
        }

        let home = tempfile::tempdir().expect("home");
        let started = home.path().join("started");
        let proceed = home.path().join("proceed");
        let finished = home.path().join("finished");
        let plugin = home.path().join("plugin.zsh");
        std::fs::write(
            &plugin,
            format!(": > '{}'\nwhile [[ ! -f '{}' ]]; do :; done\n", started.display(), proceed.display()),
        )
        .expect("plugin");
        std::fs::write(
            home.path().join(".zshrc"),
            format!("source '{}'\n: > '{}'\n", plugin.display(), finished.display()),
        )
        .expect("zshrc");

        cx.executor().allow_parking();
        cx.update(|cx| {
            soprano_ui::init_for_tests(cx);
            gpui_component::init(cx);
            cx.bind_keys(soprano_term::default_key_bindings());
        });

        let mut workspace = Workspace::new();
        let pane =
            workspace.spawn_agent("omp", Some(&home.path().display().to_string()), true).expect("chat");
        let tab = workspace.pane(&pane).expect("pane").tabs[0].id.clone();
        let target = TerminalTarget::new(&pane, &tab);
        workspace.stop_agent(&target);

        let resources_root = soprano_platform::paths::normalize(
            &std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../resources"),
        );
        let mut ctx = context();
        ctx.home = home.path().to_path_buf();
        ctx.resources = Resources::at(Some(resources_root));

        let host_slot: Rc<RefCell<Option<Entity<ContentHost>>>> = Rc::default();
        let stash = host_slot.clone();
        let factory =
            Rc::new(ZshStartupTerminals { home: home.path().to_path_buf(), target_pane: pane.clone() });
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let workspace = WorkspaceHandle::new(workspace, cx);
            let shell = cx.new(|_| {
                Shell::new(
                    StateStore::in_memory(),
                    AppSettings::default_settings(),
                    DefaultKeybindings::config(),
                )
            });
            let host = cx.new(|cx| {
                ContentHost::new(
                    workspace.clone(),
                    shell.clone(),
                    factory,
                    ctx,
                    TerminalSettings::default(),
                    cx.new(|_| soprano_editor::EditorDocuments::new()),
                    StateStore::in_memory(),
                    window,
                    cx,
                )
            });
            *stash.borrow_mut() = Some(host.clone());
            let tree = cx.new(|cx| crate::views::split_tree::SplitTree::new(workspace, host, shell, cx));
            gpui_component::Root::new(tree, window, cx)
        });
        cx.run_until_parked();
        let host = host_slot.borrow().clone().expect("host");

        // Double Ctrl+C returns the chat tab to a plain terminal, which MainView immediately focuses.
        cx.update(|window, cx| {
            host.update(cx, |host, cx| {
                host.handle_chat_event(&target, "omp", &ChatViewEvent::ReturnToTerminalRequested, cx)
            });
            let _ = window;
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            let terminal = host.read(cx).active_terminal(cx).expect("terminal");
            window.focus(&terminal.focus_handle(cx), cx);
        });
        cx.run_until_parked();

        // Wait until .zshrc is mid-startup, then mash extra Ctrl+C presses as users do.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !started.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert!(started.exists(), ".zshrc should have started");

        cx.simulate_keystrokes("ctrl-c ctrl-c");
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(&proceed, "").expect("proceed");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !finished.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            cx.run_until_parked();
        }
        let terminal = cx.update(|_, cx| host.read(cx).active_terminal(cx)).expect("terminal");
        cx.update(|_, cx| terminal.update(cx, |terminal, cx| terminal.destroy(cx)));
        cx.run_until_parked();

        assert!(finished.exists(), "extra Ctrl+C presses aborted .zshrc before it finished");
    }

    #[cfg(unix)]
    #[gpui::test]
    fn post_return_ctrl_c_grace_drops_plain_and_held_ctrl_c_until_another_key_or_timeout(
        cx: &mut TestAppContext,
    ) {
        let folder = tempfile::tempdir().expect("folder");
        let ready = folder.path().join("ready");
        let output = folder.path().join("bytes");
        let script = format!("stty raw -echo; : > '{}'; head -c 3 > '{}'", ready.display(), output.display());
        let launch = TerminalLaunch {
            argv: vec!["/bin/sh".into(), "-c".into(), script],
            env: [("PATH".to_owned(), "/bin:/usr/bin".to_owned())].into(),
            ..TerminalLaunch::default()
        };

        cx.executor().allow_parking();
        let (view, cx) = cx.add_window_view(move |window, cx| {
            TerminalView::new(launch, TerminalSettings::default(), window, cx).expect("terminal")
        });
        cx.run_until_parked();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ready.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(ready.exists(), "program did not start");

        cx.update(|window, cx| {
            window.focus(&view.focus_handle(cx), cx);
            view.update(cx, |view, cx| view.ignore_ctrl_c_for(RETURN_TO_TERMINAL_CTRL_C_GRACE, cx));
        });
        cx.run_until_parked();

        // Plain and held Ctrl+C are dropped during the grace window.
        cx.simulate_keystrokes("ctrl-c");
        cx.simulate_event(gpui::KeyDownEvent {
            keystroke: gpui::Keystroke::parse("ctrl-c").expect("ctrl-c"),
            is_held: true,
            prefer_character_input: false,
        });
        cx.run_until_parked();

        // Any other key clears the guard immediately, so the next Ctrl+C goes through.
        cx.simulate_keystrokes("a ctrl-c");
        cx.run_until_parked();

        // Re-arming and letting the timeout expire also restores Ctrl+C.
        cx.update(|_, cx| {
            view.update(cx, |view, cx| view.ignore_ctrl_c_for(RETURN_TO_TERMINAL_CTRL_C_GRACE, cx));
        });
        cx.simulate_keystrokes("ctrl-c");
        cx.executor().advance_clock(RETURN_TO_TERMINAL_CTRL_C_GRACE + Duration::from_millis(100));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-c");
        cx.run_until_parked();

        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let bytes = loop {
            let read = std::fs::read(&output).ok().filter(|b| b.len() >= 3);
            if read.is_some() || std::time::Instant::now() > deadline {
                break read;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        cx.update(|_, cx| view.update(cx, |view, cx| view.destroy(cx)));
        cx.run_until_parked();

        assert_eq!(bytes.as_deref(), Some(&b"a\x03\x03"[..]));
    }

    #[cfg(unix)]
    #[test]
    fn a_background_job_of_the_shell_is_noticed_and_a_lone_command_is_not() {
        let check = |script: &str| {
            let mut shell = std::process::Command::new("/bin/sh").args(["-c", script]).spawn().expect("sh");
            let children = || soprano_term::os::process_children(shell.id()).unwrap_or_default();
            let sleeping = |seconds: &str| {
                children().into_iter().find(|pid| {
                    soprano_term::os::process_arguments(*pid).is_some_and(|argv| argv == ["sleep", seconds])
                })
            };
            let has_job = script.contains('&');
            let mut foreground = None;
            for _ in 0..500 {
                foreground = sleeping("31").filter(|_| !has_job || sleeping("30").is_some());
                if foreground.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let result = foreground.map(super::shell_has_other_jobs);
            let started = children();
            shell.kill().expect("kill");
            shell.wait().expect("wait");
            for pid in started {
                let _ = std::process::Command::new("/bin/kill").arg(pid.to_string()).status();
            }
            result
        };
        assert_eq!(check("sleep 31; :"), Some(false));
        assert_eq!(check("sleep 30 & sleep 31; :"), Some(true));
    }

    /// The program the next test runs: macOS hides the environment of the system's own programs.
    #[cfg(unix)]
    #[test]
    #[ignore = "run by a_typed_agent_opens_as_a_chat_only_with_chat_ui_on_and_the_chats_account"]
    fn stand_in_for_a_typed_agent() {
        std::thread::sleep(Duration::from_secs(60));
    }

    #[cfg(unix)]
    #[gpui::test]
    fn a_typed_agent_opens_as_a_chat_only_with_chat_ui_on_and_the_chats_account(cx: &mut TestAppContext) {
        use soprano_config::ChatLaunchMode;
        let (_, host, _, cx) = host(Workspace::new(), cx);
        let program = std::env::current_exe().expect("test program");
        let type_agent = |variables: &[(&str, &str)]| {
            let mut shell = std::process::Command::new("/bin/sh")
                .args(["-c", "\"$0\" --ignored --exact content::tests::stand_in_for_a_typed_agent; :"])
                .arg(&program)
                .env_clear()
                .envs(variables.iter().copied())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("sh");
            let mut agent = None;
            for _ in 0..500 {
                // Until it runs the program, the child is still a copy of the shell.
                agent = soprano_term::os::process_children(shell.id()).unwrap_or_default().into_iter().find(
                    |pid| {
                        soprano_term::os::process_arguments(*pid)
                            .is_some_and(|argv| argv.get(1).is_some_and(|option| option == "--ignored"))
                    },
                );
                if agent.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            if agent.is_none() {
                let _ = shell.kill();
            }
            (shell, agent.expect("the stand-in runs"))
        };
        let (mut shell, agent) = type_agent(&[("PATH", "/bin")]);
        let (mut other_shell, other_account) = type_agent(&[("PATH", "/bin"), ("CLAUDE_CONFIG_DIR", "/x")]);
        let mut opens = |pid: u32, enabled: bool, mode: ChatLaunchMode| {
            cx.update(|_, cx| {
                host.update(cx, |host, cx| {
                    host.shell.update(cx, |shell, _| {
                        shell.settings.chat_ui.enabled = enabled;
                        shell.settings.chat_ui.agents.insert("claude-code".into(), mode);
                    });
                    host.opens_typed_agent("claude-code", pid, cx)
                })
            })
        };
        let results = [
            opens(agent, true, ChatLaunchMode::Chat),
            opens(agent, false, ChatLaunchMode::Chat),
            opens(agent, true, ChatLaunchMode::Cli),
            opens(other_account, true, ChatLaunchMode::Chat),
        ];
        for pid in [agent, other_account] {
            let _ = std::process::Command::new("/bin/kill").arg(pid.to_string()).status();
        }
        for shell in [&mut shell, &mut other_shell] {
            shell.kill().expect("kill");
            shell.wait().expect("wait");
        }
        assert_eq!(results, [true, false, false, false]);
    }

    #[gpui::test]
    fn the_visible_panes_get_their_content_once(cx: &mut TestAppContext) {
        let (workspace, host, terminals, cx) = host(Workspace::new(), cx);
        let first = active_target(&workspace, cx);
        assert_eq!(terminals.created.borrow().len(), 1);
        cx.update(|_, cx| assert!(host.read(cx).content(&first).is_some()));

        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.split_pane(SplitDirection::Horizontal, &first.pane_id));
        });
        cx.run_until_parked();
        // The split started one new terminal; the first pane's content was kept.
        assert_eq!(terminals.created.borrow().len(), 2);
    }

    #[gpui::test]
    fn terminals_opened_after_a_zoom_start_at_the_zoomed_size(cx: &mut TestAppContext) {
        let (workspace, host, terminals, cx) = host(Workspace::new(), cx);
        let first = active_target(&workspace, cx);
        let configured = TerminalSettings::DEFAULT_FONT_SIZE;

        cx.update(|_, cx| host.update(cx, |host, cx| host.change_terminal_font_size(2, cx)));
        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.split_pane(SplitDirection::Horizontal, &first.pane_id));
        });
        cx.run_until_parked();

        cx.update(|_, cx| host.update(cx, |host, cx| host.reset_terminal_font_size(cx)));
        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.split_pane(SplitDirection::Horizontal, &first.pane_id));
        });
        cx.run_until_parked();

        assert_eq!(*terminals.font_sizes.borrow(), [configured, configured + 2.0, configured]);
    }

    /// Unix only: the terminals run `/bin/sh`.
    #[cfg(unix)]
    #[gpui::test]
    fn zooming_resizes_every_open_terminal_including_hidden_tabs(cx: &mut TestAppContext) {
        let folder = tempfile::tempdir().expect("folder");
        // Real PTYs: their reader and wait threads wake tasks from outside the test scheduler.
        cx.executor().allow_parking();
        let terminals =
            RecordingTerminals { program_cwd: Some(folder.path().to_owned()), ..Default::default() };
        let (workspace, host, _, cx) = host_with(Workspace::new(), terminals, cx);
        let first = active_target(&workspace, cx);
        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.split_pane(SplitDirection::Horizontal, &first.pane_id));
            workspace.update(cx, |ws| ws.add_tab_to_pane(&first.pane_id, PaneType::Terminal, None, None));
        });
        cx.run_until_parked();
        let views: Vec<Entity<TerminalView>> = cx
            .update(|_, cx| host.read(cx).contents.values().filter_map(|c| c.terminal().cloned()).collect());
        assert_eq!(views.len(), 3, "the hidden first tab, its sibling, and the split");
        let sizes = |cx: &mut gpui::VisualTestContext| -> Vec<f32> {
            cx.update(|_, cx| views.iter().map(|view| view.read(cx).settings().font_size).collect())
        };
        let configured = TerminalSettings::DEFAULT_FONT_SIZE;

        cx.update(|_, cx| host.update(cx, |host, cx| host.change_terminal_font_size(3, cx)));
        assert_eq!(sizes(cx), [configured + 3.0; 3]);
        cx.update(|_, cx| host.update(cx, |host, cx| host.change_terminal_font_size(-1, cx)));
        assert_eq!(sizes(cx), [configured + 2.0; 3]);
        cx.update(|_, cx| host.update(cx, |host, cx| host.reset_terminal_font_size(cx)));
        assert_eq!(sizes(cx), [configured; 3]);

        for view in &views {
            cx.update(|_, cx| view.update(cx, |view, cx| view.destroy(cx)));
        }
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_layout_change_never_recreates_a_terminal(cx: &mut TestAppContext) {
        let (workspace, _host, terminals, cx) = host(Workspace::new(), cx);
        let first = active_target(&workspace, cx);
        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.split_pane(SplitDirection::Vertical, &first.pane_id));
        });
        cx.run_until_parked();
        let started = terminals.created.borrow().len();
        cx.update(|_, cx| {
            workspace.update(cx, |ws| {
                ws.toggle_maximize();
                ws.toggle_maximize();
                ws.focus_pane(&first.pane_id);
                ws.create_layout_tab(None, None);
            })
        });
        cx.run_until_parked();
        // Only the new layout tab's pane started.
        assert_eq!(terminals.created.borrow().len(), started + 1);
        cx.update(|_, cx| workspace.update(cx, |ws| ws.activate_previous_layout_tab()));
        cx.run_until_parked();
        assert_eq!(terminals.created.borrow().len(), started + 1);
    }

    #[gpui::test]
    fn a_machines_panes_run_there_restart_fresh_and_end_there_when_closed(cx: &mut TestAppContext) {
        let mut workspace = Workspace::new();
        let first = workspace.active_pane_id().to_owned();
        workspace.spawn_terminal_on("vps").expect("remote terminal");
        let pane = workspace.spawn_agent("claude-code", None, false).expect("agent");
        let (workspace, _host, terminals, cx) = host(workspace, cx);
        let agent = active_target(&workspace, cx);
        assert_eq!(agent.pane_id, pane);
        let key = cx.update(|_, cx| {
            workspace.read(cx).remote_of_tab(&agent.pane_id, &agent.tab_id).map(|remote| remote.key.clone())
        });
        let session = remote_session_name(&key.expect("remote"), &agent.tab_id);

        // The first pane stays on this computer; the other two run on the machine.
        let started = terminals.created.borrow().clone();
        let remote = |launch: &TerminalLaunch| {
            launch.argv.get(1..5).is_some_and(|argv| argv == ["remote-attach", "--machine", "vps", "--"])
        };
        assert_eq!(started.iter().filter(|launch| remote(launch)).count(), 2);
        assert_eq!(cx.update(|_, cx| workspace.read(cx).machine_of_pane(&first).map(str::to_owned)), None);
        let scripts: Vec<String> = started.iter().filter_map(|launch| launch.argv.last().cloned()).collect();
        let script = scripts.iter().find(|script| script.contains(&session)).expect("the agent's launch");
        assert!(!script.contains("--generation"), "{script}");

        // A restart replaces whatever an earlier start left running there.
        cx.update(|_, cx| workspace.update(cx, |ws| ws.restart_agent(&agent)));
        cx.run_until_parked();
        let restarted =
            terminals.created.borrow().last().and_then(|l| l.argv.last().cloned()).unwrap_or_default();
        assert!(restarted.contains("--generation"), "{restarted}");

        // Closing the tab ends its program on the machine; nothing else is ended.
        assert!(terminals.detached.borrow().is_empty());
        cx.update(|_, cx| workspace.update(cx, |ws| ws.remove_tab_from_pane(&agent.pane_id, &agent.tab_id)));
        cx.run_until_parked();
        let detached = terminals.detached.borrow().clone();
        assert_eq!(detached.len(), 1);
        assert_eq!(detached[0][0], "ssh");
        assert!(detached[0].iter().any(|arg| arg == "vps"));
        let kill = detached[0].last().cloned().unwrap_or_default();
        assert!(kill.contains("kill-session") && kill.contains(&session), "{kill}");
    }

    #[gpui::test]
    fn a_terminal_moved_to_a_machine_starts_again_there(cx: &mut TestAppContext) {
        let (workspace, _host, terminals, cx) = host(Workspace::new(), cx);
        let target = active_target(&workspace, cx);
        let local = terminals.created.borrow().last().map(|launch| launch.argv.clone()).expect("local start");
        assert_ne!(local.get(1).map(String::as_str), Some("remote-attach"));

        let moved = cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.move_tab_to_machine(&target.pane_id, &target.tab_id, "vps"))
        });
        assert!(moved);
        cx.run_until_parked();

        let argv = terminals.created.borrow().last().map(|launch| launch.argv.clone()).expect("restart");
        assert_eq!(argv[1..5], ["remote-attach", "--machine", "vps", "--"]);
        // Nothing ran on the machine before, so nothing is ended there.
        assert!(terminals.detached.borrow().is_empty());
    }

    #[gpui::test]
    fn closing_a_tab_drops_its_content(cx: &mut TestAppContext) {
        let (workspace, host, _terminals, cx) = host(Workspace::new(), cx);
        let first = active_target(&workspace, cx);
        let second = cx.update(|_, cx| workspace.update(cx, |ws| ws.spawn_terminal(None))).expect("pane");
        cx.run_until_parked();
        let second_target = cx.update(|_, cx| {
            let tab = workspace.read(cx).pane(&second).and_then(|p| p.active_tab()).map(|t| t.id.clone());
            TerminalTarget::new(second.clone(), tab.expect("tab"))
        });
        cx.update(|_, cx| assert!(host.read(cx).content(&second_target).is_some()));
        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.close_pane(&second));
        });
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert!(host.read(cx).content(&second_target).is_none());
            assert!(host.read(cx).content(&first).is_some());
        });
    }

    #[gpui::test]
    fn restoring_a_workspace_replaces_every_cached_content(cx: &mut TestAppContext) {
        let (workspace, host, terminals, cx) = host(Workspace::new(), cx);
        let first = active_target(&workspace, cx);
        let snapshot = cx.update(|_, cx| workspace.read(cx).snapshot_workspace());
        cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.restore_workspace(snapshot));
        });
        cx.run_until_parked();
        // Same ids, new terminals: the restored tab started again.
        assert_eq!(terminals.created.borrow().len(), 2);
        cx.update(|_, cx| assert!(host.read(cx).content(&first).is_some()));
    }

    #[gpui::test]
    fn a_stopped_agent_tab_starts_no_process_until_restarted(cx: &mut TestAppContext) {
        let mut model = Workspace::new();
        let pane =
            model.spawn_agent(soprano_types::DefaultAgents::CLAUDE_CODE, None, false).expect("agent pane");
        let tab = model.pane(&pane).and_then(|p| p.active_tab()).map(|t| t.id.clone()).expect("tab");
        let target = TerminalTarget::new(&pane, &tab);
        model.stop_agent(&target);
        model.take_changes();
        model.take_events();
        let (workspace, host, terminals, cx) = host(model, cx);
        let started = terminals.created.borrow().len();
        cx.update(|_, cx| {
            assert!(!matches!(host.read(cx).content(&target), Some(PaneContent::Terminal(_))));
        });
        cx.update(|_, cx| workspace.update(cx, |ws| ws.restart_agent(&target)));
        cx.run_until_parked();
        assert_eq!(terminals.created.borrow().len(), started + 1);
        cx.update(|_, cx| assert!(matches!(host.read(cx).content(&target), Some(PaneContent::Failed(_)))));
    }

    fn resume_report(argv: &[&str], cwd: Option<&str>) -> ProgramResume {
        ProgramResume::Report {
            pid: 42,
            time: 1_790_000_000,
            argv: argv.iter().map(|a| a.to_string()).collect(),
            cwd: cwd.map(str::to_owned),
        }
    }

    #[test]
    fn a_hermes_resume_report_turns_a_plain_terminal_into_a_hermes_tab_that_resumes_its_session() {
        let home = Path::new("/home/me");
        let mut model = Workspace::new();
        let pane = model.active_pane_id().to_owned();
        let tab = model.pane(&pane).and_then(|p| p.active_tab()).map(|t| t.id.clone()).expect("tab");
        let target = TerminalTarget::new(&pane, &tab);
        assert!(model.agent(&pane, &tab).is_none());

        // Other programs' commands and clears change nothing.
        assert!(!record_program_resume(&mut model, &target, &resume_report(&["vim", "x"], None), home));
        let clear = ProgramResume::Clear { pid: 42, time: 1 };
        assert!(!record_program_resume(&mut model, &target, &clear, home));
        assert!(model.agent(&pane, &tab).is_none());

        let argv = ["/home/me/.local/bin/hermes", "-p", "default", "--cli", "--resume", "20261129_abc"];
        assert!(record_program_resume(&mut model, &target, &resume_report(&argv, Some("/work")), home));
        let agent = model.agent(&pane, &tab).expect("a Hermes agent");
        assert_eq!(agent.profile_id, "hermes");
        let conversation = agent.conversation.clone().expect("its session");
        assert_eq!(conversation.id, "20261129_abc");
        assert_eq!(conversation.cwd.as_deref(), Some("/work"));
        assert_eq!(
            conversation.transcript_path,
            Some(home.join(".hermes/state.db").to_string_lossy().into_owned())
        );

        // A new session in the same tab replaces the old one; a clear keeps it for restore.
        let next = ["hermes", "--tui", "--resume", "20261129_def"];
        assert!(record_program_resume(&mut model, &target, &resume_report(&next, None), home));
        assert!(!record_program_resume(&mut model, &target, &clear, home));
        let agent = model.agent(&pane, &tab).expect("still Hermes");
        assert_eq!(agent.conversation.as_ref().map(|c| c.id.as_str()), Some("20261129_def"));
    }

    #[test]
    fn a_resume_report_from_a_remote_tab_is_ignored() {
        let mut model = Workspace::new();
        let pane = model.active_pane_id().to_owned();
        let tab = model.pane(&pane).and_then(|p| p.active_tab()).map(|t| t.id.clone()).expect("tab");
        assert!(model.move_tab_to_machine(&pane, &tab, "box"));
        let report = resume_report(&["hermes", "--cli", "--resume", "s1"], None);
        assert!(!record_program_resume(
            &mut model,
            &TerminalTarget::new(&pane, &tab),
            &report,
            Path::new("/h")
        ));
        assert!(model.agent(&pane, &tab).is_none());
    }

    fn editor_id(
        host: &Entity<ContentHost>,
        target: &TerminalTarget,
        cx: &mut gpui::VisualTestContext,
    ) -> DocumentId {
        cx.update(|_, cx| match host.read(cx).content(target) {
            Some(PaneContent::Editor(view)) => view.read(cx).document_id(),
            _ => panic!("no editor for {target:?}"),
        })
    }

    fn type_into(host: &Entity<ContentHost>, id: DocumentId, cx: &mut gpui::VisualTestContext) {
        cx.update(|_, cx| {
            let documents = host.read(cx).documents().clone();
            documents.update(cx, |documents, cx| {
                documents.update(id, cx, |document| document.replace(0..0, "edit "))
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn file_tabs_show_the_editor_the_diff_and_the_reader(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let folder = tempfile::tempdir().expect("folder");
        let code = folder.path().join("main.rs");
        let notes = folder.path().join("notes.md");
        std::fs::write(&code, "fn main() {}\n").expect("write");
        std::fs::write(&notes, "# Notes\n").expect("write");
        let mut model = Workspace::new();
        let editor = model.open_editor(&code, false, None).expect("editor");
        let diff = model.open_diff(&code, false, false, None).expect("diff");
        let reader = model.open_markdown(&notes, &editor.pane_id).expect("reader");
        model.take_changes();
        model.take_events();
        let (workspace, host, _, cx) = host(model, cx);
        for target in [&editor, &diff] {
            cx.update(|_, cx| {
                workspace.update(cx, |ws| ws.focus_tab(&target.pane_id, &target.tab_id, false))
            });
            cx.run_until_parked();
        }
        cx.update(|_, cx| workspace.update(cx, |ws| ws.focus_tab(&reader.pane_id, &reader.tab_id, false)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let host = host.read(cx);
            assert!(matches!(host.content(&editor), Some(PaneContent::Editor(_))));
            // An editor keeps its own chords (⌘F finds in the file, not a window).
            let focused = host.content(&editor).map(PaneContent::focused_content);
            assert_eq!(focused, Some(soprano_keys::FocusedContent::Editor));
            assert_eq!(
                host.content(&reader).map(PaneContent::focused_content),
                Some(soprano_keys::FocusedContent::Other)
            );
            assert!(matches!(host.content(&diff), Some(PaneContent::Diff(_))));
            assert!(matches!(host.content(&reader), Some(PaneContent::Reader(_))));
        });
    }

    #[gpui::test]
    fn closing_the_only_tab_of_an_unsaved_file_asks_first(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let folder = tempfile::tempdir().expect("folder");
        let code = folder.path().join("main.rs");
        std::fs::write(&code, "fn main() {}\n").expect("write");
        let mut model = Workspace::new();
        let editor = model.open_editor(&code, false, None).expect("editor");
        model.take_changes();
        model.take_events();
        let (workspace, host, _, cx) = host(model, cx);
        let id = editor_id(&host, &editor, cx);
        type_into(&host, id, cx);
        let outcome = cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.remove_tab_from_pane(&editor.pane_id, &editor.tab_id))
        });
        assert!(matches!(outcome, soprano_model::CloseOutcome::NeedsConfirmation { .. }));
        // Don't Save: the document drops its changes and the close goes through.
        cx.update(|_, cx| {
            let documents = host.read(cx).documents().clone();
            let unsaved = documents.read(cx).store().unsaved_when_closing(std::slice::from_ref(&editor));
            assert_eq!(unsaved, vec![id]);
            documents.update(cx, |documents, cx| {
                documents.resolve_unsaved(&unsaved, soprano_text::editor_store::SaveChoice::Discard, cx)
            });
        });
        cx.run_until_parked();
        let outcome = cx.update(|_, cx| {
            workspace.update(cx, |ws| ws.remove_tab_from_pane(&editor.pane_id, &editor.tab_id))
        });
        assert!(!matches!(outcome, soprano_model::CloseOutcome::NeedsConfirmation { .. }));
    }

    #[test]
    fn a_file_another_tab_still_shows_closes_without_asking() {
        let (first, second) =
            (TerminalTarget::new("pane-1", "tab-1"), TerminalTarget::new("pane-2", "tab-2"));
        let mut store: soprano_text::EditorDocumentStore<TerminalTarget, u8> =
            soprano_text::EditorDocumentStore::new();
        let id = store.open("/tmp/never-read.rs");
        let unsaved =
            UnsavedEditors::new(vec![(first.clone(), id), (second.clone(), id)], HashSet::from([id]));
        assert!(!unsaved.loses_changes(std::slice::from_ref(&first)));
        assert!(unsaved.loses_changes(&[first.clone(), second.clone()]));
        let clean = UnsavedEditors::new(vec![(first.clone(), id)], HashSet::new());
        assert!(!clean.loses_changes(&[first]));
    }

    #[test]
    fn terminals_start_the_login_shell_in_their_folder() {
        let mut workspace = Workspace::new();
        let pane = workspace.spawn_terminal(Some("/tmp")).expect("pane");
        let tab = workspace.pane(&pane).and_then(|p| p.active_tab()).cloned().expect("tab");
        let spec = launch_spec(&context(), &tab, &pane);
        assert_eq!(spec.argv.first().map(String::as_str), Some("/bin/zsh"));
        assert_eq!(spec.cwd.as_deref(), Some(std::path::Path::new("/tmp")));
        assert_eq!(spec.env.get("SOPRANO_PANE_ID").map(String::as_str), Some(pane.as_str()));
        assert_eq!(spec.env.get("SOPRANO_TAB_ID").map(String::as_str), Some(tab.id.as_str()));
        assert_eq!(spec.env.get("SOPRANO_SOCKET").map(String::as_str), Some("/tmp/soprano-test.sock"));
        let launch = terminal_launch(&spec);
        assert_eq!(launch.argv, spec.argv);
        assert_eq!(launch.env, spec.env);
    }

    #[test]
    fn agent_tabs_launch_their_agent_through_the_login_shell() {
        let mut workspace = Workspace::new();
        let pane = workspace.spawn_agent("codex", None, false).expect("pane");
        let tab = workspace.pane(&pane).and_then(|p| p.active_tab()).cloned().expect("tab");
        let spec = launch_spec(&context(), &tab, &pane);
        let script = spec.argv.last().cloned().unwrap_or_default();
        assert!(script.contains("'codex'"), "{script}");
        assert_eq!(spec.env.get("SOPRANO_AGENT_PROFILE").map(String::as_str), Some("codex"));
    }

    #[test]
    fn the_terminal_palette_follows_the_theme() {
        let theme = soprano_ui::theme::theme_for("nord", soprano_ui::Appearance::Dark);
        let palette = terminal_theme(theme);
        assert_eq!(palette.background, theme.terminal.background);
        assert_eq!(palette.palette, theme.terminal.ansi);
        assert_eq!(palette.cursor_text, theme.terminal.cursor_accent);
    }

    #[derive(Clone, Default)]
    struct SwitchTestPeerState {
        starts: Arc<Mutex<usize>>,
        loaded_sessions: Arc<Mutex<Vec<String>>>,
        pending_prompt: Arc<Mutex<Option<(soprano_chat::PeerSink, u64)>>>,
        next_id: Arc<Mutex<u64>>,
    }

    struct SwitchTestPeer {
        state: SwitchTestPeerState,
        sink: Option<soprano_chat::PeerSink>,
        exited: bool,
    }

    impl soprano_chat::JsonRpcPeer for SwitchTestPeer {
        fn start(&mut self, sink: soprano_chat::PeerSink) -> std::io::Result<()> {
            *self.state.starts.lock().unwrap() += 1;
            self.sink = Some(sink);
            self.exited = false;
            Ok(())
        }

        fn request(
            &mut self,
            method: &str,
            params: serde_json::Value,
        ) -> Result<u64, soprano_chat::JsonRpcError> {
            let mut next = self.state.next_id.lock().unwrap();
            *next += 1;
            let id = *next;
            let sink = self.sink.clone().expect("started");
            match method {
                "initialize" => {
                    sink.send(soprano_chat::PeerEvent::Response {
                        id,
                        result: Ok(serde_json::json!({
                            "protocolVersion": 1,
                            "agentCapabilities": { "loadSession": true }
                        })),
                    });
                }
                "session/new" => {
                    sink.send(soprano_chat::PeerEvent::Response {
                        id,
                        result: Ok(serde_json::json!({ "sessionId": "conv-1" })),
                    });
                }
                "session/load" => {
                    if let Some(session_id) = params.get("sessionId").and_then(|v| v.as_str()) {
                        self.state.loaded_sessions.lock().unwrap().push(session_id.to_owned());
                    }
                    sink.send(soprano_chat::PeerEvent::Response { id, result: Ok(serde_json::json!({})) });
                }
                "session/prompt" => {
                    *self.state.pending_prompt.lock().unwrap() = Some((sink, id));
                }
                _ => {
                    sink.send(soprano_chat::PeerEvent::Response { id, result: Ok(serde_json::json!({})) });
                }
            }
            Ok(id)
        }

        fn notify(&mut self, _: &str, _: serde_json::Value) {}

        fn reply(&mut self, _: serde_json::Value, _: Result<serde_json::Value, soprano_chat::JsonRpcError>) {}

        fn terminate(&mut self) {
            self.exited = true;
        }

        fn has_exited(&self) -> bool {
            self.exited
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn attach_test_chat(
        host: &Entity<ContentHost>,
        target: &TerminalTarget,
        profile_id: &str,
        agent_name: &str,
        state: SwitchTestPeerState,
        start_now: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ChatView> {
        let launch = soprano_chat::AgentChatLaunch {
            profile_id: profile_id.into(),
            agent_name: agent_name.into(),
            spec: soprano_chat::LaunchSpec {
                argv: vec![profile_id.into(), "acp".into()],
                cwd: "/work/repo".into(),
                env: Vec::new(),
            },
            tool_style: soprano_chat::AcpToolStyle::Generic,
            mcp_servers: Vec::new(),
        };
        let session = soprano_chat::AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                Box::new(SwitchTestPeer { state: state.clone(), sink: None, exited: true })
                    as Box<dyn soprano_chat::JsonRpcPeer>
            }),
        );
        let view = cx.new(|cx| ChatView::new(session, agent_name, window, cx));
        let target_clone = target.clone();
        host.update(cx, |host, cx| {
            let sub = cx.subscribe_in(&view, window, move |host, view, event: &ChatViewEvent, window, cx| {
                if let ChatViewEvent::Agent(AgentChatEvent::Status { status, .. }) = event {
                    let name = view.read(cx).agent_name().to_owned();
                    host.handle_chat_event(&target_clone, &name, event, cx);
                    host.maybe_finish_pending_account_restart(&target_clone, view, *status, window, cx);
                }
            });
            host.subscriptions.insert(target.clone(), sub);
            host.contents.insert(target.clone(), PaneContent::Chat(view.clone()));
            if start_now {
                view.update(cx, |view, cx| view.start(None, window, cx));
            }
        });
        view
    }

    fn settle_chat(cx: &mut gpui::VisualTestContext) {
        for _ in 0..4 {
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(60));
        }
        cx.run_until_parked();
    }

    #[gpui::test]
    fn switching_antigravity_account_restarts_idle_agy_chats_and_defers_working_ones(
        cx: &mut TestAppContext,
    ) {
        cx.update(soprano_ui::init_for_tests);
        let mut model = Workspace::new();
        let pane = model.active_pane_id().to_owned();
        let agy_idle_tab = model.add_tab_to_pane(&pane, PaneType::Agent, Some("agy"), None).expect("agy");
        let agy_working_tab =
            model.add_tab_to_pane(&pane, PaneType::Agent, Some("agy"), None).expect("agy working");
        let agy_stopped_tab =
            model.add_tab_to_pane(&pane, PaneType::Agent, Some("agy"), None).expect("agy stopped");
        let omp_tab = model.add_tab_to_pane(&pane, PaneType::Agent, Some("omp"), None).expect("omp");
        for tab in [&agy_idle_tab, &agy_working_tab, &agy_stopped_tab, &omp_tab] {
            model.stop_agent(&TerminalTarget::new(&pane, tab));
        }
        model.take_changes();
        model.take_events();
        let (_, host, _, cx) = host(model, cx);

        let idle_target = TerminalTarget::new(&pane, &agy_idle_tab);
        let working_target = TerminalTarget::new(&pane, &agy_working_tab);
        let stopped_target = TerminalTarget::new(&pane, &agy_stopped_tab);
        let omp_target = TerminalTarget::new(&pane, &omp_tab);

        let idle_state = SwitchTestPeerState::default();
        let working_state = SwitchTestPeerState::default();
        let stopped_state = SwitchTestPeerState::default();
        let omp_state = SwitchTestPeerState::default();

        let working_view = cx.update(|window, cx| {
            attach_test_chat(&host, &idle_target, "agy", "Antigravity", idle_state.clone(), true, window, cx);
            let working_view = attach_test_chat(
                &host,
                &working_target,
                "agy",
                "Antigravity",
                working_state.clone(),
                true,
                window,
                cx,
            );
            attach_test_chat(
                &host,
                &stopped_target,
                "agy",
                "Antigravity",
                stopped_state.clone(),
                false,
                window,
                cx,
            );
            attach_test_chat(&host, &omp_target, "omp", "omp", omp_state.clone(), true, window, cx);
            working_view
        });
        settle_chat(cx);

        // Start a turn on `working_view` so it is actively `Working` during the account switch.
        cx.update(|window, cx| {
            working_view.update(cx, |view, cx| {
                assert_eq!(view.session().borrow().phase(), &ChatPhase::Ready, "expected working_view ready");
                assert!(view.submit_prompt("still working", window, cx));
            });
        });
        settle_chat(cx);
        assert_eq!(*idle_state.starts.lock().unwrap(), 1);
        assert_eq!(*working_state.starts.lock().unwrap(), 1);
        assert_eq!(*stopped_state.starts.lock().unwrap(), 0);
        assert_eq!(*omp_state.starts.lock().unwrap(), 1);

        // Switching Antigravity restarts the idle `agy` chat immediately (resuming `conv-1`),
        // leaves the working `agy` chat alive until its turn finishes, and leaves stopped & `omp` untouched.
        cx.update(|window, cx| {
            host.update(cx, |host, cx| host.handle_account_switch(AccountProvider::Antigravity, window, cx));
        });
        settle_chat(cx);

        assert_eq!(*idle_state.starts.lock().unwrap(), 2, "idle agy chat must restart immediately");
        assert_eq!(*idle_state.loaded_sessions.lock().unwrap(), vec!["conv-1".to_owned()]);
        assert_eq!(*working_state.starts.lock().unwrap(), 1, "working agy chat must finish its turn first");
        assert_eq!(*stopped_state.starts.lock().unwrap(), 0, "stopped agy chat must stay stopped");
        assert_eq!(*omp_state.starts.lock().unwrap(), 1, "unrelated omp chat must not restart");

        // Once the working turn finishes, the deferred account restart runs automatically.
        let (sink, prompt_id) = working_state.pending_prompt.lock().unwrap().take().expect("pending prompt");
        sink.send(soprano_chat::PeerEvent::Response {
            id: prompt_id,
            result: Ok(serde_json::json!({ "stopReason": "end_turn" })),
        });
        settle_chat(cx);

        assert_eq!(*working_state.starts.lock().unwrap(), 2, "working agy chat must restart once idle");
        assert_eq!(*working_state.loaded_sessions.lock().unwrap(), vec!["conv-1".to_owned()]);
    }

    #[test]
    fn typed_agent_watch_stops_early_for_non_wrapper_commands() {
        let args = |parts: &[&str]| parts.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(argv_could_become_typed_agent(&args(&["/bin/zsh", "-c", "claude"])));
        assert!(argv_could_become_typed_agent(&args(&["-bash"])));
        assert!(argv_could_become_typed_agent(&args(&["node", "/opt/bin/wrapper.js"])));
        assert!(argv_could_become_typed_agent(&args(&["mise", "exec", "--", "codex"])));
        assert!(argv_could_become_typed_agent(&args(&["soprano", "chat"])));
        assert!(!argv_could_become_typed_agent(&args(&["git", "status"])));
        assert!(!argv_could_become_typed_agent(&args(&["cargo", "test"])));
        assert!(!argv_could_become_typed_agent(&args(&["vim", "README.md"])));
        assert!(!argv_could_become_typed_agent(&args(&["claude", "-p", "hi"])));
        assert!(!argv_could_become_typed_agent(&[]));
    }
}
