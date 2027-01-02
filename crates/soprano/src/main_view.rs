//! The window's root (`MainWindowController` + `MainContentViewController`): lays out the
//! sidebar, the tab rows, the split tree, the right sidebar and the status bar per SHELL-MAP.md,
//! carries out every [`Command`], routes every key through the keybinding resolver before any
//! content sees it, answers the CLI, hosts the overlays (palette, dialogs, Settings, toasts,
//! popups), and owns the Agents window beside it.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeystrokeEvent, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, PathPromptOptions, Pixels,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity, Window, canvas,
    div, prelude::FluentBuilder, px,
};
use soprano_chat_ui::{SubagentDrawer, SubagentDrawerEvent};
use soprano_config::ConfigSnapshot;
use soprano_dashboard::{AgentDashboard, DashboardEvent, DashboardHost};
use soprano_explorer::{RightSidebar, SidebarEvent};
use soprano_ipc::transport::{Incoming, IpcServer};
use soprano_ipc::{PassthroughMode, Request, Response};
use soprano_keys::{
    BindingCommand, FocusedContent, KeyContext, KeyOutcome, KeybindingResolver, PaneNavigationClaimRegistry,
    Platform, ResolverChange,
};
use soprano_mobile::MobileSource as _;
use soprano_model::{
    CloseOutcome, CloseRequest, SettleOutcome, TerminalLifecycleAction, WorkspaceChange, WorkspaceEvent,
};
use soprano_notify::{Authorization, BannerClick, NotificationManager, TerminalNotification};
use soprano_settings::{
    NotificationAuthorization, NotificationStatusProvider, SettingsEvent, SettingsTab, SettingsView,
};
use soprano_term::{
    ClipboardConfirmationCoordinator, ClipboardConfirmationDecision, ClipboardConfirmationPresentation,
    ClipboardConfirmationPresenter, ClipboardConfirmationPrompt, TerminalView,
};
use soprano_types::AgentCatalog;
use soprano_types::TerminalTarget;
use soprano_ui::{
    ActiveSopranoTheme, Dialog, DialogButton, DialogContent, DialogResult, Picker, PickerEvent,
    STATUS_BAR_HEIGHT, SopranoTheme, Toast, ToastLevel, ToastStack, fill_style, fixed_height_row_style,
    fixed_width_column_style,
};

use crate::agents_window::{self, AgentsWindowHandle};
use crate::content::{ContentEvent, ContentHost, PaneContent, terminal_theme};
use crate::palette::{self, PaletteAction, PaletteEntry};
use crate::services::Services;
use crate::shell::{CloseTarget, Command, MarkdownTarget, Page, Shell, dispatch};
use crate::views::inbox_sidebar::InboxSidebar;
use crate::views::pane_header::chat_toggle_hint;
use crate::views::settled_thread::SettledThreadView;
use crate::views::split_tree::SplitTree;
use crate::views::status_bar::StatusBar;
use crate::views::thread_header::{THREAD_HEADER_HEIGHT, ThreadHeader, ZEN_BAR_HEIGHT};
use crate::workspace::{WorkspaceHandle, WorkspaceUpdate};
use crate::{menus, sizing, window_chrome};
use soprano_statistics::{StatisticsBoard, StatisticsEvent};
use soprano_text::DocumentId;
use soprano_text::editor_store::{
    CloseResolution, OVERWRITE_MESSAGE, SaveChoice, SaveOutcome, overwrite_question, save_question,
};

/// What runs once the unsaved-changes question is answered with Save or Don't Save.
type Proceed = Box<dyn FnOnce(&mut MainView, &mut Window, &mut Context<MainView>)>;

/// The sidebar's resize strip straddling its trailing edge.
const SIDEBAR_HANDLE_WIDTH: f32 = 8.0;
/// How long the window must stay put before its frame is saved.
const FRAME_SAVE_DELAY: Duration = Duration::from_millis(500);
/// How often the notification manager's upkeep runs.
const NOTIFICATION_TICK: Duration = Duration::from_secs(1);

/// What answers Settings' notification permission row.
struct NotificationStatus(Rc<RefCell<NotificationManager>>);

impl NotificationStatusProvider for NotificationStatus {
    fn authorization(&self) -> Option<NotificationAuthorization> {
        self.0.borrow().authorization().map(|status| match status {
            Authorization::Authorized => NotificationAuthorization::Authorized,
            Authorization::Denied => NotificationAuthorization::Denied,
            Authorization::NotDetermined => NotificationAuthorization::NotDetermined,
            Authorization::Unavailable => NotificationAuthorization::Unavailable,
        })
    }
}

/// Clipboard prompts go onto a channel the main view turns into dialogs.
struct ClipboardPrompts(async_channel::Sender<ClipboardPromptRequest>);

/// A prompt to show, its answer, and whether the terminal withdrew it meanwhile.
type ClipboardPromptRequest =
    (ClipboardConfirmationPrompt, Box<dyn FnOnce(ClipboardConfirmationDecision)>, Rc<RefCell<bool>>);

/// What runs when a queued dialog is answered.
type DialogCompletion = Box<dyn FnOnce(DialogResult, &mut Window, &mut App)>;

struct ClipboardPromptHandle(Rc<RefCell<bool>>);

impl ClipboardConfirmationPresentation for ClipboardPromptHandle {
    fn dismiss(&self) {
        *self.0.borrow_mut() = true;
    }
}

impl ClipboardConfirmationPresenter for ClipboardPrompts {
    fn present(
        &self,
        prompt: &ClipboardConfirmationPrompt,
        completion: Box<dyn FnOnce(ClipboardConfirmationDecision)>,
    ) -> Box<dyn ClipboardConfirmationPresentation> {
        let dismissed = Rc::new(RefCell::new(false));
        // The receiver lives as long as the main view; a closed channel means the window is
        // gone, where denying is right.
        if let Err(error) = self.0.try_send((prompt.clone(), completion, dismissed.clone())) {
            let (_, completion, _) = error.into_inner();
            completion(ClipboardConfirmationDecision::Dismissed);
        }
        Box::new(ClipboardPromptHandle(dismissed))
    }
}

/// Things the app starts once and the view keeps alive.
pub struct Startup {
    pub ipc: Option<(IpcServer, async_channel::Receiver<Incoming>)>,
    pub banner_clicks: async_channel::Receiver<BannerClick>,
    pub config_changes: async_channel::Receiver<ConfigSnapshot>,
    pub mobile_commands: async_channel::Receiver<soprano_mobile::MobileCommand>,
}

/// Saved layout state before entering full-viewport zen terminal mode (`⇧⌘J`), restored on exit.
#[derive(Clone, Debug)]
struct ZenRestore {
    prev_sidebar_visible: bool,
    prev_right_sidebar_open: bool,
    prev_maximized_pane: Option<String>,
    prev_active_pane: String,
    prev_active_tab: Option<String>,
    prev_leaf_count: usize,
    created_terminal: bool,
    pane_id: String,
    tab_id: String,
    layout_tab_id: String,
}

pub struct MainView {
    workspace: WorkspaceHandle,
    shell: Entity<Shell>,
    services: Services,
    content: Entity<ContentHost>,
    split_tree: Entity<SplitTree>,
    sidebar: Entity<InboxSidebar>,
    thread_header: Entity<ThreadHeader>,
    status_bar: Entity<StatusBar>,
    right_sidebar: Entity<RightSidebar>,
    /// Active full-viewport zen terminal session, if any (`⇧⌘J`).
    zen_terminal: Option<ZenRestore>,
    /// Main window's Subagents & Orchestration drawer, mounted inside `right_sidebar`'s Subagents tab
    /// so both terminal agent tabs and Chat UI tabs get the full side-by-side orchestration view.
    subagent_drawer: Entity<SubagentDrawer>,
    /// The focused tab id `subagent_drawer` is currently showing.
    drawer_parent_tab: Option<String>,
    toasts: Entity<ToastStack>,
    picker: Option<(Entity<Picker>, Subscription)>,
    /// Background tasks owned by the currently open picker (async directory completion and
    /// cold-cache project discovery), cancelled immediately when the picker closes.
    picker_tasks: Vec<Task<()>>,
    dialog: Option<Entity<Dialog>>,
    queued_dialogs: Vec<(DialogContent, DialogCompletion)>,
    settings: Option<(Entity<SettingsView>, Subscription)>,
    /// The Agents window while it is open, with the subscription to its dashboard.
    agents: Option<(AgentsWindowHandle, Subscription)>,
    /// This window: keys typed in the Agents window are not the workspace's.
    window_id: gpui::WindowId,
    statistics: Option<(Entity<StatisticsBoard>, Subscription)>,
    settled_view: Option<Entity<SettledThreadView>>,
    last_restore_generation: u64,
    /// The focused tab's folder the right sidebar last followed.
    explorer_directory: Option<Option<String>>,
    notifications: Rc<RefCell<NotificationManager>>,
    resolver: KeybindingResolver,
    claims: PaneNavigationClaimRegistry,
    resolver_timer: Option<Task<()>>,
    clipboard: Rc<ClipboardConfirmationCoordinator>,
    clipboard_answers: async_channel::Sender<(WeakEntity<TerminalView>, u64, bool)>,
    focus: FocusHandle,
    /// The sidebar edge is being dragged: the pointer's start and the width it started at.
    sidebar_drag: Option<(Pixels, f32)>,
    /// The 8 px sidebar resize strip is hovered: kept local to `MainView` so hovering it does
    /// not notify `Shell` and redraw unrelated chrome views.
    sidebar_resize_highlighted: bool,
    /// The pending frame save while the window moves or resizes.
    frame_save: Option<Task<()>>,
    mobile_bridge: crate::mobile::MobileBridge,
    account_switch_observer_id: String,
    /// 1 Hz mobile sync loop, active ONLY while Mobile Access is enabled and >= 1 phone is connected.
    mobile_tick_task: Option<Task<()>>,
    /// 1 Hz notification upkeep timer, active ONLY while duplicate fingerprints are expiring or a
    /// terminal tab has a hook-owner process id to monitor.
    notification_tick_task: Option<Task<()>>,
    _ipc_server: Option<IpcServer>,
    _subscriptions: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl Focusable for MainView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MainView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        workspace: WorkspaceHandle,
        shell: Entity<Shell>,
        services: Services,
        content: Entity<ContentHost>,
        notifications: Rc<RefCell<NotificationManager>>,
        startup: Startup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let split_tree = cx.new(|cx| SplitTree::new(workspace.clone(), content.clone(), shell.clone(), cx));
        let sidebar =
            cx.new(|cx| InboxSidebar::new(workspace.clone(), shell.clone(), services.clone(), window, cx));
        let right_sidebar = cx.new(|cx| RightSidebar::new(services.state.clone(), window, cx));
        let drawer_initially_open = {
            let sidebar = right_sidebar.read(cx);
            sidebar.is_open() && sidebar.active_tab() == Some(soprano_explorer::RightSidebarTab::Subagents)
        };
        let subagent_drawer = cx.new(|cx| {
            let mut drawer = SubagentDrawer::new(window, cx);
            drawer.set_embedded(true);
            drawer.set_open(drawer_initially_open);
            drawer
        });
        right_sidebar
            .update(cx, |sidebar, cx| sidebar.set_subagents_view(subagent_drawer.clone().into(), cx));
        let surface_shortcuts = right_sidebar_shortcuts(shell.read(cx));
        right_sidebar.update(cx, |sidebar, cx| sidebar.set_shortcuts(surface_shortcuts, cx));
        let thread_header =
            cx.new(|cx| ThreadHeader::new(workspace.clone(), shell.clone(), right_sidebar.clone(), cx));
        let status_bar =
            cx.new(|cx| StatusBar::new(workspace.clone(), shell.clone(), services.clone(), window, cx));
        let toasts = ToastStack::new(cx);

        let (prompt_sender, prompt_receiver) = async_channel::unbounded();
        let clipboard = ClipboardConfirmationCoordinator::new(ClipboardPrompts(prompt_sender));
        let (clipboard_answers, answer_receiver) =
            async_channel::unbounded::<(WeakEntity<TerminalView>, u64, bool)>();
        let keybindings = shell.read(cx).keybindings.clone();
        let resolver = KeybindingResolver::new(keybindings, Platform::current());
        content.update(cx, |content, cx| {
            content.set_clipboard_coordinator(clipboard.clone(), cx);
            content.set_subagent_feed(services.subagents.clone(), cx);
            content.set_orchestrator(services.orchestrator.clone(), cx);
        });

        let (quit_sender, quit_requests) = async_channel::unbounded::<()>();
        crate::terminate::install(content.read(cx).unsaved(), quit_sender);

        let this_for_keys = cx.entity().downgrade();
        let mut subscriptions = vec![
            cx.subscribe_in(&shell, window, |this, _, command: &Command, window, cx| {
                this.run(command.clone(), window, cx)
            }),
            cx.subscribe_in(&workspace.bus, window, |this, _, update: &WorkspaceUpdate, window, cx| {
                this.workspace_changed(update, window, cx)
            }),
            cx.subscribe_in(&content, window, |this, _, event: &ContentEvent, window, cx| {
                this.content_event(event, window, cx)
            }),
            cx.subscribe_in(&right_sidebar, window, |this, _, event: &SidebarEvent, window, cx| {
                this.sidebar_event(event, window, cx)
            }),
            cx.subscribe_in(&subagent_drawer, window, |this, _, event: &SubagentDrawerEvent, window, cx| {
                this.main_subagent_drawer_event(event, window, cx);
            }),
            cx.subscribe_in(
                &services.orchestrator,
                window,
                |this, _, event: &crate::orchestrator::OrchestratorEvent, window, cx| {
                    this.orchestrator_event(event, window, cx);
                },
            ),
            cx.observe(&services.subagents, |this, _, cx| {
                this.sync_main_subagent_drawer(cx);
                this.with_dashboard(cx, |dashboard, _, cx| dashboard.refresh_subagents(cx));
            }),
            cx.observe(&shell, |_, _, cx| cx.notify()),
            cx.observe(&right_sidebar, |this, _, cx| {
                this.sync_main_subagent_drawer(cx);
                cx.notify();
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.window_activation_changed(window, cx)
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                this.schedule_frame_save(window, cx);
                this.update_right_sidebar_width(window, cx);
            }),
            cx.observe_global_in::<SopranoTheme>(window, |this, _, cx| this.theme_changed(cx)),
            cx.intercept_keystrokes(move |event, window, cx| {
                if let Some(this) = this_for_keys.upgrade() {
                    this.update(cx, |this, cx| this.intercept_key(event, window, cx));
                }
            }),
            SopranoTheme::observe_system_appearance(window),
        ];
        let account_switch_observer_id = format!("MainView-{}", cx.entity_id());
        let (account_switch_tx, account_switch_rx) =
            async_channel::unbounded::<soprano_accounts::AccountProvider>();
        services.accounts.add_switch_observer(
            &account_switch_observer_id,
            std::sync::Arc::new(move |provider| {
                let _ = account_switch_tx.try_send(provider);
            }),
        );
        subscriptions.push(cx.on_release(|this, _| {
            this.services.accounts.remove_switch_observer(&this.account_switch_observer_id);
            this.notifications.borrow_mut().app_did_resign_active();
            this.services.mobile.remove_observer("soprano-main-mobile");
            this.services.mobile.shutdown_local_server();
        }));

        // Wake the UI thread whenever mobile enabled/client count changes so snapshots publish
        // immediately on a 0 -> >0 connect and the 1 Hz tick stays off while idle.
        let (mobile_wake_tx, mobile_wake_rx) = async_channel::bounded::<()>(1);
        services.mobile.add_observer(
            "soprano-main-mobile",
            Arc::new(move |_| {
                let _ = mobile_wake_tx.try_send(());
            }),
        );

        // Pre-warm the configured project directories cache off the UI thread at startup.
        let initial_roots = shell.read(cx).settings.project_directories.clone();
        if !initial_roots.is_empty() {
            cx.background_spawn(async move {
                let _ = palette::refresh_projects(&initial_roots);
            })
            .detach();
        }

        let mut tasks = Vec::new();
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(provider) = account_switch_rx.recv().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.content.update(cx, |content, cx| {
                            content.handle_account_switch(provider, window, cx);
                        });
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        let (ipc_server, ipc_receiver) = match startup.ipc {
            Some((server, receiver)) => (Some(server), Some(receiver)),
            None => (None, None),
        };
        if let Some(receiver) = ipc_receiver {
            tasks.push(cx.spawn_in(window, async move |this, cx| {
                while let Ok(incoming) = receiver.recv().await {
                    if this
                        .update_in(cx, |this, window, cx| this.handle_request(incoming, window, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok((prompt, completion, dismissed)) = prompt_receiver.recv().await {
                if this
                    .update_in(cx, |this, window, cx| {
                        this.present_clipboard_prompt(prompt, completion, dismissed, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        tasks.push(cx.spawn(async move |_, cx| {
            while let Ok((terminal, id, allowed)) = answer_receiver.recv().await {
                cx.update(|cx| {
                    terminal
                        .update(cx, |terminal, cx| terminal.resolve_clipboard_request(id, allowed, cx))
                        .ok();
                });
            }
        }));
        let clicks = startup.banner_clicks;
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(click) = clicks.recv().await {
                if this.update_in(cx, |this, window, cx| this.banner_clicked(click, window, cx)).is_err() {
                    break;
                }
            }
        }));
        let config_changes = startup.config_changes;
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(snapshot) = config_changes.recv().await {
                if this.update_in(cx, |this, window, cx| this.config_changed(snapshot, window, cx)).is_err() {
                    break;
                }
            }
        }));
        let mobile_commands = startup.mobile_commands;
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Ok(command) = mobile_commands.recv().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    let changed = crate::mobile::handle_command(
                        command,
                        &mut this.mobile_bridge,
                        &this.workspace,
                        &this.content,
                        &this.shell,
                        &this.services,
                        window,
                        cx,
                    );
                    if changed {
                        this.publish_mobile_snapshot(cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        tasks.push(cx.spawn(async move |this, cx| {
            while mobile_wake_rx.recv().await.is_ok() {
                while mobile_wake_rx.try_recv().is_ok() {}
                let alive = this.update(cx, |this, cx| this.on_mobile_state_changed(cx));
                if alive.is_err() {
                    break;
                }
            }
        }));
        // A system quit (Dock, logout) held back for unsaved files asks here.
        tasks.push(cx.spawn_in(window, async move |this, cx| {
            while quit_requests.recv().await.is_ok() {
                if this.update_in(cx, |this, window, cx| this.request_quit(window, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.defer_in(window, |this, _window, cx| {
            this.on_mobile_state_changed(cx);
        });

        let initial_restore_generation = workspace.read(cx).workspace_restore_generation();
        let mut view = Self {
            workspace,
            shell,
            services,
            content,
            split_tree,
            sidebar,
            thread_header,
            status_bar,
            right_sidebar,
            zen_terminal: None,
            subagent_drawer,
            drawer_parent_tab: None,
            toasts,
            picker: None,
            picker_tasks: Vec::new(),
            dialog: None,
            queued_dialogs: Vec::new(),
            settings: None,
            agents: None,
            window_id: window.window_handle().window_id(),
            statistics: None,
            settled_view: None,
            last_restore_generation: initial_restore_generation,
            explorer_directory: None,
            notifications,
            resolver,
            claims: PaneNavigationClaimRegistry::new(),
            resolver_timer: None,
            clipboard,
            clipboard_answers,
            focus: cx.focus_handle(),
            sidebar_drag: None,
            sidebar_resize_highlighted: false,
            frame_save: None,
            mobile_bridge: crate::mobile::MobileBridge::default(),
            account_switch_observer_id,
            mobile_tick_task: None,
            notification_tick_task: None,
            _ipc_server: ipc_server,
            _subscriptions: subscriptions,
            _tasks: tasks,
        };
        view.sync_notification_tick(cx);
        view.sync_right_sidebar(window, cx);
        view.theme_changed(cx);
        window_chrome::apply_window_bar(window, view.shell.read(cx).settings.hide_window_bar);
        view.sync_keyboard_focus(window, cx);
        view
    }

    // MARK: - Commands

    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Command::RunBinding(id) => self.run_binding(&id, window, cx),
            Command::OpenCommandPalette => self.open_command_palette(window, cx),
            Command::FindWindow => {
                let items = palette::window_items(&self.workspace, cx);
                self.show_picker(items, Some("Search windows and panes..."), Vec::new(), window, cx);
            }
            Command::FindSession => {
                let items = palette::session_items(&self.workspace, cx);
                self.show_picker(items, Some("Search sessions..."), Vec::new(), window, cx);
            }
            Command::OpenProjectSearch => {
                let caps = self.shell.read(cx).shortcut(&["open-project"]);
                self.open_new_thread_picker(caps, window, cx);
            }
            Command::NewWindow => self.open_new_window_picker(window, cx),
            Command::NewSession => {
                self.prompt_for_session_name("New Session", String::new(), None, window, cx)
            }
            Command::MachineTerminal => {
                let machines = self.shell.read(cx).machines.clone();
                match machines.as_slice() {
                    [] => self.prompt_to_add_machine(window, cx),
                    [machine] => self.run(Command::NewTerminalOn(machine.name.clone()), window, cx),
                    _ => {
                        let mut items = palette::machine_items(&self.shell, &machines);
                        items.push(palette::add_machine_item(&self.shell));
                        self.show_picker(items, Some("Open a terminal on…"), Vec::new(), window, cx);
                    }
                }
            }
            Command::AddMachine => self.prompt_to_add_machine(window, cx),
            Command::NewTerminalOn(machine) => {
                self.workspace.update(cx, |ws| ws.spawn_terminal_on(&machine));
            }
            Command::RenameSession => {
                let Some(session) = self.workspace.read(cx).active_session().cloned() else { return };
                self.prompt_for_session_name(
                    "Rename Session",
                    session.name.clone(),
                    Some(session.id),
                    window,
                    cx,
                );
            }
            Command::CloseSession => self.confirm_close_session(window, cx),
            Command::RenameWindow(id) => self.prompt_to_rename_window(id, window, cx),
            Command::SaveWorkspaceAs => self.save_workspace_as(window, cx),
            Command::LoadWorkspace(id) => {
                // The saved list lives in the state store; read it there so the workspace can be
                // borrowed for the restore.
                let sessions = soprano_model::SessionManager::new(self.services.state.clone());
                let outcome = self.workspace.update(cx, |ws| sessions.load_session(&id, ws));
                self.resolve_close(outcome, window, cx);
            }
            Command::Close(target) => self.close(target, window, cx),
            Command::ToggleSidebar => {
                self.shell.update(cx, |shell, cx| {
                    let visible = !shell.sidebar_visible;
                    shell.set_sidebar_visible(visible);
                    cx.notify();
                });
                self.sync_right_sidebar(window, cx);
            }
            Command::ToggleRightSidebar => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.toggle_open(window, cx));
                self.after_right_sidebar_toggle(window, cx);
            }
            Command::ToggleExplorer => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.toggle_explorer(window, cx));
                self.after_right_sidebar_toggle(window, cx);
            }
            Command::ToggleSourceControl => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.toggle_source_control(window, cx));
                self.after_right_sidebar_toggle(window, cx);
            }
            Command::ToggleSessionHistory => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.toggle_history(window, cx));
                self.after_right_sidebar_toggle(window, cx);
            }
            Command::ToggleSubagents => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.toggle_subagents(window, cx));
                self.sync_main_subagent_drawer(cx);
                self.after_right_sidebar_toggle(window, cx);
            }
            Command::OpenSubagentsDrawer => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.open_subagents(window, cx));
                self.sync_main_subagent_drawer(cx);
                if !self.right_sidebar.read(cx).contains_focus(window, cx) {
                    self.return_keyboard_focus_to_panes(window, cx);
                }
            }
            Command::OpenSettings => self.show_settings(None, window, cx),
            Command::OpenAccountsSettings => self.show_settings(Some(SettingsTab::Accounts), window, cx),
            Command::OpenSettingsFile => {
                if let Err(message) = self.services.config.open_in_editor() {
                    self.toast(ToastLevel::Error, message, cx);
                }
            }
            Command::ToggleDashboard => self.toggle_agents_window(window, cx),
            Command::LeavePage => {
                if self.shell.read(cx).page.is_some() {
                    self.close_page(true, window, cx);
                }
            }
            Command::ToggleStatistics => {
                if self.shell.read(cx).page == Some(Page::Statistics) {
                    self.close_page(true, window, cx);
                } else {
                    self.show_page(Page::Statistics, window, cx);
                }
            }
            Command::OpenMarkdown(target) => self.choose_markdown_file(target, window, cx),
            Command::OpenChatFile(url) => self.open_chat_file(&url, window, cx),
            Command::OpenInSopranoGit => {
                let (machine, cwd) = {
                    let ws = self.workspace.read(cx);
                    (
                        ws.machine_of_pane(ws.active_pane_id()).map(str::to_owned),
                        ws.active_working_directory(),
                    )
                };
                if let Some(machine) = machine {
                    let message = format!("Soprano Git opens folders on this computer, not on {machine}.");
                    self.toast(ToastLevel::Error, message, cx);
                    return;
                }
                let shell = self.shell.downgrade();
                let (sender, receiver) = async_channel::bounded::<String>(1);
                soprano_git::launcher::open(cwd.as_deref(), move |message| {
                    let _ = sender.try_send(message);
                });
                cx.spawn(async move |_, cx| {
                    if let Ok(message) = receiver.recv().await {
                        cx.update(|cx| {
                            if let Some(shell) = shell.upgrade() {
                                dispatch(
                                    &shell,
                                    Command::ShowNotice { title: "Open in Soprano Git".into(), message },
                                    cx,
                                );
                            }
                        });
                    }
                })
                .detach();
            }
            Command::OpenInVsCode => {
                let (machine, cwd) = {
                    let ws = self.workspace.read(cx);
                    (
                        ws.machine_of_pane(ws.active_pane_id()).map(str::to_owned),
                        ws.active_working_directory(),
                    )
                };
                if let Some(machine) = machine {
                    let message = format!("VS Code opens folders on this computer, not on {machine}.");
                    self.toast(ToastLevel::Error, message, cx);
                    return;
                }
                let Some(cwd) = cwd else {
                    self.toast(ToastLevel::Error, "The active tab has no directory to open in VS Code.", cx);
                    return;
                };
                let open = cx.background_spawn(async move {
                    let application = soprano_explorer::open_in::visual_studio_code()
                        .ok_or_else(|| "Visual Studio Code is not installed.".to_owned())?;
                    application
                        .open(std::path::Path::new(&cwd))
                        .map_err(|error| format!("VS Code could not open {cwd}: {error}"))
                });
                cx.spawn(async move |this, cx| {
                    if let Err(message) = open.await {
                        let _ = this.update(cx, |this, cx| this.toast(ToastLevel::Error, message, cx));
                    }
                })
                .detach();
            }
            Command::StartCopyMode => {
                if let Some(terminal) = self.content.read(cx).active_terminal(cx) {
                    terminal.update(cx, |terminal, cx| {
                        terminal.enter_copy_mode(cx);
                    });
                }
            }
            Command::ToggleChatUi { pane_id, tab_id } => {
                let target = {
                    let ws = self.workspace.read(cx);
                    let pane = pane_id.unwrap_or_else(|| ws.active_pane_id().to_owned());
                    let tab = tab_id.or_else(|| ws.pane(&pane)?.active_tab().map(|t| t.id.clone()));
                    tab.map(|tab| (pane, tab))
                };
                if let Some((pane, tab)) = target {
                    let toggled = self.workspace.update(cx, |ws| ws.toggle_tab_chat_mode(&pane, &tab));
                    let hint = (!toggled)
                        .then(|| self.workspace.read(cx).tab(&pane, &tab).and_then(chat_toggle_hint))
                        .flatten();
                    if let Some(hint) = hint {
                        self.toast(ToastLevel::Warning, hint, cx);
                    }
                }
            }
            Command::NewChatInTab(target) => self.new_chat_in_tab(target, window, cx),
            Command::SettleThread(target) => {
                if target.is_none() {
                    match self.shell.read(cx).page.clone() {
                        Some(Page::SettledThread(id)) => {
                            self.reopen_settled_thread(&id, None, window, cx);
                        }
                        Some(Page::Statistics) => {}
                        None => self.settle_thread(None, window, cx),
                    }
                } else {
                    self.settle_thread(target, window, cx);
                }
            }
            Command::ViewSettledThread(id) => self.view_settled_thread(&id, window, cx),
            Command::ReopenSettledThread { id, prompt } => {
                self.reopen_settled_thread(&id, prompt, window, cx);
            }
            Command::RemoveSettledThread(id) => {
                let viewing = matches!(
                    self.shell.read(cx).page.as_ref(),
                    Some(Page::SettledThread(current)) if current == &id
                );
                if self.workspace.update(cx, |ws| ws.remove_settled_thread(&id)) && viewing {
                    self.close_page(true, window, cx);
                }
            }
            Command::ClearSettledThreads => {
                let viewing = matches!(self.shell.read(cx).page, Some(Page::SettledThread(_)));
                let cleared = self.workspace.update(cx, |ws| ws.clear_settled_threads());
                if viewing {
                    self.close_page(true, window, cx);
                }
                if cleared > 0 {
                    let noun = if cleared == 1 { "thread" } else { "threads" };
                    self.toast(ToastLevel::Info, format!("Cleared {cleared} settled {noun}."), cx);
                }
            }
            Command::FindInChat => match self.content.read(cx).active_chat(cx) {
                Some(chat) => chat.update(cx, |chat, cx| chat.open_find(window, cx)),
                None => self.toast(ToastLevel::Warning, "Find in Chat works in a Chat UI tab.", cx),
            },
            Command::OpenSubagent { pane_id, tab_id, subagent_id, reveal } => {
                self.run(Command::LeavePage, window, cx);
                self.workspace.update(cx, |ws| ws.focus_tab(&pane_id, &tab_id, reveal));
                self.right_sidebar.update(cx, |sidebar, cx| {
                    sidebar.select_tab(soprano_explorer::RightSidebarTab::Subagents, window, cx);
                    sidebar.set_open(true, window, cx);
                });
                self.sync_main_subagent_drawer(cx);
                let live = {
                    let orch = self.services.orchestrator.read(cx);
                    orch.session(&subagent_id).zip(orch.source(&subagent_id))
                };
                let native = self.services.subagents.read(cx).timeline(&tab_id, &subagent_id);
                self.services.subagents.read(cx).pin(&tab_id, Some(&subagent_id));
                self.subagent_drawer.update(cx, |drawer, cx| {
                    drawer.open_subagent(&subagent_id, live, native, window, cx);
                });
            }
            Command::ToggleTerminal => self.toggle_room_terminal(window, cx),
            Command::MaximizeTerminal => self.toggle_zen_terminal(window, cx),
            Command::NewTerminalBeside => self.spawn_terminal_beside(window, cx),
            Command::UnfoldRoomTerminals(pane_id) => {
                self.exit_zen_mode_if_active(false, window, cx);
                if self.workspace.update(cx, |ws| ws.unfold_room_terminals(&pane_id)).is_none() {
                    self.toast(ToastLevel::Warning, "This room already has the maximum number of panes.", cx);
                } else {
                    self.return_keyboard_focus_to_panes(window, cx);
                }
            }
            Command::FocusAgentCard { pane_id, tab_id } => {
                self.workspace.update(cx, |ws| ws.focus_agent_card(&pane_id, &tab_id));
                self.exit_zen_mode_if_active(false, window, cx);
                self.return_keyboard_focus_to_panes(window, cx);
            }
            Command::FocusStandaloneRoom { layout_tab_id } => {
                self.workspace.update(cx, |ws| ws.focus_standalone_terminal_room(&layout_tab_id));
                self.exit_zen_mode_if_active(false, window, cx);
                self.return_keyboard_focus_to_panes(window, cx);
            }
            Command::OpenWorkspaceOverview => {
                let items = palette::workspace_overview_items(&self.workspace, &self.shell, cx);
                self.show_picker(
                    items,
                    Some("Workspace Overview — search sessions, windows, rooms and panes…"),
                    Vec::new(),
                    window,
                    cx,
                );
            }
            Command::NewThread => {
                let caps = self.shell.read(cx).shortcut(&["new-window"]);
                self.open_new_thread_picker(caps, window, cx);
            }
            Command::ExitZenMode => self.exit_zen_mode_if_active(true, window, cx),
            Command::JumpToUrgentAgent => self.jump_to_urgent_agent(window, cx),
            Command::ReturnFocusToPanes => self.return_keyboard_focus_to_panes(window, cx),
            Command::ShowNotice { title, message } => {
                self.present_dialog(DialogContent::alert(title, message), |_, _, _| {}, window, cx)
            }
        }
    }

    /// `KeybindingManager.executeBinding`.
    fn run_binding(&mut self, binding_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(command) = BindingCommand::from_binding_id(binding_id, AgentCatalog::shared()) else {
            return;
        };
        let tick = self.shell.read(cx).keybindings.resize_tick_percent;
        // While a full-window page (Statistics or a SettledThread preview) covers the workspace,
        // prevent workspace/pane bindings from acting silently on hidden live tabs behind the page:
        // - CloseActivePaneTab / CloseTab close the page itself (`LeavePage`),
        // - Explicit room/window/agent navigation or creation bindings leave the page first,
        // - Hidden pane-layout / editor-only bindings are ignored while the page is visible.
        if self.shell.read(cx).page.is_some() {
            match command {
                BindingCommand::CloseActivePaneTab | BindingCommand::CloseTab => {
                    self.run(Command::LeavePage, window, cx);
                    return;
                }
                BindingCommand::ToggleTerminal
                | BindingCommand::MaximizeTerminal
                | BindingCommand::NewTerminal
                | BindingCommand::NewBrowser
                | BindingCommand::LaunchAgent(_)
                | BindingCommand::NewChat
                | BindingCommand::NewTab
                | BindingCommand::NewWindowCurrentDirectory
                | BindingCommand::PreviousWindow
                | BindingCommand::NextWindow
                | BindingCommand::LastWindow
                | BindingCommand::SelectAgent(_) => {
                    self.close_page(false, window, cx);
                }
                BindingCommand::Split(_)
                | BindingCommand::ToggleChatUi
                | BindingCommand::FindInChat
                | BindingCommand::Navigate(_)
                | BindingCommand::Resize(_)
                | BindingCommand::ClosePane
                | BindingCommand::CloseWindow
                | BindingCommand::ToggleMaximize
                | BindingCommand::StartCopyMode
                | BindingCommand::NewPaneTab
                | BindingCommand::NextPaneTab
                | BindingCommand::PreviousPaneTab
                | BindingCommand::NextTab
                | BindingCommand::PreviousTab => {
                    return;
                }
                _ => {}
            }
        }
        let ws = self.workspace.clone();
        match command {
            BindingCommand::SelectAgent(number) => {
                let sidebar_visible = self.shell.read(cx).sidebar_visible;
                let target = usize::try_from(number).ok().and_then(|n| {
                    if sidebar_visible {
                        self.sidebar.read(cx).agent_target(n)
                    } else {
                        crate::views::sidebar::agent_target(ws.read(cx), n)
                    }
                });
                if let Some(target) = target {
                    ws.update(cx, |ws| ws.focus_agent_card(&target.pane_id, &target.tab_id));
                    self.exit_zen_mode_if_active(false, window, cx);
                    self.close_page(true, window, cx);
                    self.return_keyboard_focus_to_panes(window, cx);
                }
            }
            BindingCommand::LaunchAgent(id) => {
                let as_chat = self.shell.read(cx).launches_as_chat(&id);
                ws.update(cx, |ws| ws.spawn_agent(&id, None, as_chat));
            }
            BindingCommand::Split(direction) => {
                ws.update(cx, |ws| {
                    let pane = ws.active_pane_id().to_owned();
                    ws.split_pane(direction, &pane)
                });
            }
            BindingCommand::NewChat => {
                let profile_id =
                    self.shell.read(cx).last_chat_agent().or_else(|| {
                        soprano_launch::ChatLaunch::chat_profiles().first().map(|p| p.id.clone())
                    });
                if let Some(profile_id) = profile_id {
                    ws.update(cx, |ws| ws.spawn_agent(&profile_id, None, true));
                    self.return_keyboard_focus_to_panes(window, cx);
                }
            }
            BindingCommand::ToggleChatUi => {
                self.run(Command::ToggleChatUi { pane_id: None, tab_id: None }, window, cx);
            }
            BindingCommand::SettleThread => self.run(Command::SettleThread(None), window, cx),
            BindingCommand::FindInChat => self.run(Command::FindInChat, window, cx),
            BindingCommand::Navigate(direction) => ws.update(cx, |ws| ws.navigate_to_pane(direction)),
            BindingCommand::PreviousWindow => ws.update(cx, |ws| ws.activate_previous_window()),
            BindingCommand::NextWindow => ws.update(cx, |ws| ws.activate_next_window()),
            BindingCommand::LastWindow => ws.update(cx, |ws| ws.activate_last_window()),
            BindingCommand::Resize(direction) => ws.update(cx, |ws| ws.resize_pane(direction, tick)),
            BindingCommand::ClosePane => {
                let pane = ws.read(cx).active_pane_id().to_owned();
                self.close(CloseTarget::Pane(pane), window, cx);
            }
            BindingCommand::CloseActivePaneTab => self.close_active_pane_tab(window, cx),
            BindingCommand::ToggleMaximize => {
                if self.zen_terminal.is_some() {
                    self.exit_zen_mode_if_active(true, window, cx);
                } else {
                    let is_term_surface = {
                        let r = ws.read(cx);
                        r.is_terminal_surface_pane(r.active_pane_id())
                    };
                    if is_term_surface {
                        self.toggle_zen_terminal(window, cx);
                    } else {
                        ws.update(cx, |ws| ws.toggle_maximize());
                    }
                }
            }
            BindingCommand::ToggleTerminal => self.toggle_room_terminal(window, cx),
            BindingCommand::MaximizeTerminal => self.toggle_zen_terminal(window, cx),
            BindingCommand::WorkspaceOverview => self.run(Command::OpenWorkspaceOverview, window, cx),
            BindingCommand::StartCopyMode => self.run(Command::StartCopyMode, window, cx),
            BindingCommand::NewWindow => self.run(Command::NewThread, window, cx),
            BindingCommand::NewWindowCurrentDirectory => {
                ws.update(cx, |ws| ws.create_window(None, None));
            }
            BindingCommand::NewSession => self.run(Command::NewSession, window, cx),
            BindingCommand::FindSession => self.run(Command::FindSession, window, cx),
            BindingCommand::MachineTerminal => self.run(Command::MachineTerminal, window, cx),
            BindingCommand::NewTab => {
                ws.update(cx, |ws| ws.create_layout_tab(None, None));
            }
            BindingCommand::CloseTab => self.close(CloseTarget::ActiveLayoutTab, window, cx),
            BindingCommand::NextTab => ws.update(cx, |ws| ws.activate_next_layout_tab()),
            BindingCommand::PreviousTab => ws.update(cx, |ws| ws.activate_previous_layout_tab()),
            BindingCommand::NewPaneTab => {
                ws.update(cx, |ws| {
                    let pane = ws.active_pane_id().to_owned();
                    ws.add_tab_to_pane(&pane, soprano_model::PaneType::Terminal, None, None)
                });
            }
            BindingCommand::NextPaneTab => ws.update(cx, |ws| {
                let pane = ws.active_pane_id().to_owned();
                ws.next_tab(&pane)
            }),
            BindingCommand::PreviousPaneTab => ws.update(cx, |ws| {
                let pane = ws.active_pane_id().to_owned();
                ws.prev_tab(&pane)
            }),
            BindingCommand::CommandPalette => self.run(Command::OpenCommandPalette, window, cx),
            BindingCommand::FindWindow => self.run(Command::FindWindow, window, cx),
            BindingCommand::OpenProject => self.run(Command::OpenProjectSearch, window, cx),
            BindingCommand::OpenInSopranoGit => self.run(Command::OpenInSopranoGit, window, cx),
            BindingCommand::OpenInVsCode => self.run(Command::OpenInVsCode, window, cx),
            BindingCommand::RenameWindow => self.run(Command::RenameWindow(None), window, cx),
            BindingCommand::CloseWindow => {
                let id = ws.read(cx).active_window_id().to_owned();
                self.close(CloseTarget::Window(id), window, cx);
            }
            BindingCommand::NewTerminal => self.spawn_terminal_beside(window, cx),
            BindingCommand::NewBrowser => {
                ws.update(cx, |ws| ws.spawn_browser(None));
            }
            BindingCommand::SaveSession => self.run(Command::SaveWorkspaceAs, window, cx),
            BindingCommand::ToggleSidebar => self.run(Command::ToggleSidebar, window, cx),
            BindingCommand::ToggleRightSidebar => self.run(Command::ToggleRightSidebar, window, cx),
            BindingCommand::ToggleExplorer => self.run(Command::ToggleExplorer, window, cx),
            BindingCommand::ToggleSourceControl => self.run(Command::ToggleSourceControl, window, cx),
            BindingCommand::ToggleSessionHistory => self.run(Command::ToggleSessionHistory, window, cx),
            BindingCommand::ToggleSubagents => self.run(Command::ToggleSubagents, window, cx),
            BindingCommand::OpenSettings => self.run(Command::OpenSettings, window, cx),
            BindingCommand::OpenAgentDashboard => self.run(Command::ToggleDashboard, window, cx),
            BindingCommand::ToggleStatistics => self.run(Command::ToggleStatistics, window, cx),
            // `keybindingZoom`: every terminal's font and chat view zoom, not the whole UI chrome.
            BindingCommand::Zoom(delta) => {
                self.content.update(cx, |content, cx| content.change_terminal_font_size(delta, cx));
                SopranoTheme::change_chat_zoom(delta, cx);
            }
            BindingCommand::ZoomReset => {
                self.content.update(cx, |content, cx| content.reset_terminal_font_size(cx));
                SopranoTheme::reset_chat_zoom(cx);
            }
        }
    }

    /// Closes the active pane's active tab; its last tab takes the pane with it.
    fn close_active_pane_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ws = self.workspace.read(cx);
        let pane_id = ws.active_pane_id().to_owned();
        match ws.pane(&pane_id).and_then(|pane| pane.active_tab()).map(|tab| tab.id.clone()) {
            Some(tab_id) => self.close(CloseTarget::PaneTab { pane_id, tab_id }, window, cx),
            None => self.close(CloseTarget::Pane(pane_id), window, cx),
        }
    }

    // MARK: - Closing

    fn close(&mut self, target: CloseTarget, window: &mut Window, cx: &mut Context<Self>) {
        let outcome = self.workspace.update(cx, |ws| match &target {
            CloseTarget::Session(id) => ws.close_session(id),
            CloseTarget::Window(id) => ws.close_window(id),
            CloseTarget::Pane(id) => ws.close_pane(id),
            CloseTarget::LayoutTab(id) => ws.close_layout_tab(id),
            CloseTarget::ActiveLayoutTab => ws.close_active_layout_tab(),
            CloseTarget::PaneTab { pane_id, tab_id } => ws.remove_tab_from_pane(pane_id, tab_id),
            CloseTarget::TerminalClosed { pane_id, tab_id } => {
                ws.handle_terminal_close(&TerminalTarget::new(pane_id, tab_id))
            }
        });
        self.resolve_close(outcome, window, cx);
    }

    /// A close the model held back because something showing in the closing tabs is unsaved:
    /// ask, then close (or not).
    fn resolve_close(&mut self, outcome: CloseOutcome, window: &mut Window, cx: &mut Context<Self>) {
        let CloseOutcome::NeedsConfirmation { targets, request } = outcome else { return };
        self.confirm_closing(targets, request, window, cx);
    }

    /// Closes `request` once the unsaved documents only its tabs show are saved or dropped
    /// (Save / Don't Save / Cancel); Cancel keeps everything open.
    fn confirm_closing(
        &mut self,
        targets: Vec<TerminalTarget>,
        request: CloseRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let documents = self.documents(cx).read(cx).store().unsaved_when_closing(&targets);
        self.ask_to_save(
            documents,
            Box::new(move |this, _, cx| {
                let outcome = this.workspace.update(cx, |ws| ws.force_close(request));
                if let CloseOutcome::NeedsConfirmation { .. } = outcome {
                    tracing::warn!("a confirmed close asked for confirmation again");
                }
            }),
            window,
            cx,
        );
    }

    /// Quit (⌘Q, the menu, closing the main window): asks about every unsaved document first.
    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let documents = self.documents(cx).read(cx).store().unsaved_when_closing_all();
        if !documents.is_empty() {
            // The question shows in this window: quitting from the Agents window must not leave
            // it waiting behind that one.
            window.activate_window();
        }
        self.ask_to_save(documents, Box::new(|_, _, cx| cx.quit()), window, cx);
    }

    /// Whether quitting has to ask about unsaved documents first.
    pub fn has_unsaved_documents(&self, cx: &App) -> bool {
        !self.documents(cx).read(cx).store().unsaved_when_closing_all().is_empty()
    }

    /// The save question for `documents` (`soprano_text::save_question`); `proceed` runs once
    /// they are saved or discarded. Without documents it runs at once.
    fn ask_to_save(
        &mut self,
        documents: Vec<DocumentId>,
        proceed: Proceed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if documents.is_empty() {
            proceed(self, window, cx);
            return;
        }
        let names = self.documents(cx).read(cx).store().names(&documents);
        let (title, message, save_title) = save_question(&names);
        let this = cx.entity().downgrade();
        self.present_dialog(
            DialogContent::save_changes(title, message, save_title),
            move |result, window, cx| {
                let choice = match result.index {
                    Some(0) => SaveChoice::Discard,
                    Some(2) => SaveChoice::Save,
                    _ => SaveChoice::Cancel,
                };
                this.update(cx, |this, cx| this.resolve_saves(documents, choice, proceed, window, cx)).ok();
            },
            window,
            cx,
        );
    }

    /// Applies the answer; a save that needs an overwrite confirmation asks for it and goes
    /// on with the rest, a failed save reports the error and keeps everything open.
    fn resolve_saves(
        &mut self,
        documents: Vec<DocumentId>,
        choice: SaveChoice,
        proceed: Proceed,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let store = self.documents(cx);
        match store.update(cx, |store, cx| store.resolve_unsaved(&documents, choice, cx)) {
            CloseResolution::Proceed => proceed(self, window, cx),
            CloseResolution::Cancel => {}
            CloseResolution::SaveBlocked { document, outcome: SaveOutcome::NeedsOverwriteConfirmation } => {
                let name = store.read(cx).store().names(&[document]).pop().unwrap_or_default();
                let this = cx.entity().downgrade();
                self.present_dialog(
                    DialogContent::confirm(
                        overwrite_question(&name),
                        OVERWRITE_MESSAGE,
                        "Save Anyway",
                        false,
                    ),
                    move |result, window, cx| {
                        if result.index != Some(1) {
                            return;
                        }
                        this.update(cx, |this, cx| {
                            let store = this.documents(cx);
                            match store.update(cx, |store, cx| store.save_anyway(document, cx)) {
                                SaveOutcome::Saved => {
                                    let rest: Vec<DocumentId> = documents
                                        .into_iter()
                                        .filter(|id| {
                                            store.read(cx).document(*id).is_some_and(|d| d.is_dirty())
                                        })
                                        .collect();
                                    this.resolve_saves(rest, SaveChoice::Save, proceed, window, cx);
                                }
                                SaveOutcome::Failed(error) => this.report_save_failure(&error, window, cx),
                                SaveOutcome::NeedsOverwriteConfirmation => {}
                            }
                        })
                        .ok();
                    },
                    window,
                    cx,
                );
            }
            CloseResolution::SaveBlocked { outcome: SaveOutcome::Failed(error), .. } => {
                self.report_save_failure(&error, window, cx)
            }
            CloseResolution::SaveBlocked { outcome: SaveOutcome::Saved, .. } => proceed(self, window, cx),
        }
    }

    /// A save error in an alert, its description as the title (as the editor reports it).
    fn report_save_failure(&mut self, error: &std::io::Error, window: &mut Window, cx: &mut Context<Self>) {
        self.present_dialog(DialogContent::alert(error.to_string(), ""), |_, _, _| {}, window, cx);
    }

    // MARK: - Prompts

    fn present_dialog(
        &mut self,
        content: DialogContent,
        completion: impl FnOnce(DialogResult, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.dialog.is_some() {
            self.queued_dialogs.push((content, Box::new(completion)));
            return;
        }
        let dialog = Dialog::new(content, window, cx);
        let this = cx.entity().downgrade();
        dialog.update(cx, |dialog, _| {
            dialog.on_finish(move |result, window, cx| {
                completion(result, window, cx);
                if let Some(this) = this.upgrade() {
                    this.update(cx, |this, cx| this.dialog_finished(window, cx));
                }
            })
        });
        self.dialog = Some(dialog);
        cx.notify();
    }

    fn dialog_finished(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dialog = None;
        if !self.queued_dialogs.is_empty() {
            let (content, completion) = self.queued_dialogs.remove(0);
            self.present_dialog(content, completion, window, cx);
        } else {
            self.sync_keyboard_focus(window, cx);
        }
        cx.notify();
    }

    fn prompt_for_session_name(
        &mut self,
        title: &str,
        initial: String,
        session_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let confirm = if initial.is_empty() { "Create" } else { "Rename" };
        let content = DialogContent::prompt(
            title.to_owned(),
            "Name this group of windows.",
            "Session name",
            initial,
            confirm,
        );
        let workspace = self.workspace.clone();
        self.present_dialog(
            content,
            move |result, _, cx| {
                let Some(name) = result.prompt_value() else { return };
                workspace.update(cx, |ws| match &session_id {
                    Some(id) => ws.rename_session(id, &name),
                    None => {
                        ws.create_session(&name, None);
                    }
                });
            },
            window,
            cx,
        );
    }

    /// "Add Machine…": asks for an ssh destination, lists it in `machines` and checks the
    /// login in the background; the result arrives as a toast.
    fn prompt_to_add_machine(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = DialogContent::prompt(
            "Add Machine".to_owned(),
            "Soprano lists it under machines in settings.json and checks that ssh can log in.",
            "user@host, or a Host from ~/.ssh/config",
            String::new(),
            "Add",
        );
        let this = cx.entity().downgrade();
        self.present_dialog(
            content,
            move |result, _, cx| {
                let Some(raw) = result.prompt_value() else { return };
                let _ = this.update(cx, |this, cx| this.add_machine(&raw, cx));
            },
            window,
            cx,
        );
    }

    fn add_machine(&mut self, raw: &str, cx: &mut Context<Self>) {
        let Some(machine) = soprano_config::machine_for_destination(raw) else { return };
        let failure = match soprano_config::add_machine(&self.services.config, &machine) {
            soprano_config::MachineEdit::Done => None,
            soprano_config::MachineEdit::Exists => Some(format!("{} is listed already.", machine.name)),
            soprano_config::MachineEdit::InvalidName => Some(format!(
                "\"{}\" cannot name a machine: it needs no spaces and no leading dash.",
                machine.name
            )),
            soprano_config::MachineEdit::NotFound | soprano_config::MachineEdit::WriteFailed => {
                Some("settings.json could not be written, so the machine was not added.".to_owned())
            }
        };
        if let Some(message) = failure {
            self.toast(ToastLevel::Error, message, cx);
            return;
        }
        self.toast(ToastLevel::Info, format!("{} added · checking…", machine.name), cx);
        let check = cx.background_spawn({
            let machine = machine.clone();
            async move { soprano_launch::check_machine(&machine) }
        });
        cx.spawn(async move |this, cx| {
            let result = check.await;
            let _ = this.update(cx, |this, cx| match result {
                soprano_launch::MachineCheck::Ready { tmux: Some(_), .. } => this.toast(
                    ToastLevel::Success,
                    format!("{} added · {}", machine.name, result.summary()),
                    cx,
                ),
                soprano_launch::MachineCheck::Ready { tmux: None, .. } => this.toast(
                    ToastLevel::Warning,
                    format!("{} added · {}", machine.name, result.summary()),
                    cx,
                ),
                soprano_launch::MachineCheck::Unreachable { .. } => this.toast(
                    ToastLevel::Error,
                    format!("{} added, but ssh cannot log in: {}", machine.name, result.summary()),
                    cx,
                ),
            });
        })
        .detach();
    }

    fn new_chat_in_tab(&mut self, target: TerminalTarget, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.content.read(cx).chat_for(&target) else { return };
        if !chat.read(cx).needs_new_chat_confirmation(cx) {
            self.workspace.update(cx, |ws| ws.new_chat_in_tab(&target));
            return;
        }
        let workspace = self.workspace.clone();
        let content = self.content.clone();
        self.present_dialog(
            DialogContent::confirm(
                "Start a new chat?",
                "This stops any active turn and discards drafts and queued messages. You can resume the conversation from History.",
                "New Chat",
                true,
            ),
            move |result, _, cx| {
                if result.index == Some(1) && content.read(cx).chat_for(&target).as_ref() == Some(&chat) {
                    workspace.update(cx, |ws| ws.new_chat_in_tab(&target));
                }
            },
            window, cx,
        );
    }

    fn confirm_close_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.workspace.read(cx).active_session().cloned() else { return };
        let content = DialogContent::confirm(
            format!("Close \"{}\"?", session.name),
            "All windows and running terminals in this session will close.",
            "Close Session",
            true,
        );
        let shell = self.shell.clone();
        self.present_dialog(
            content,
            move |result, _, cx| {
                if result.index == Some(1) {
                    dispatch(&shell, Command::Close(CloseTarget::Session(session.id.clone())), cx);
                }
            },
            window,
            cx,
        );
    }

    fn prompt_to_rename_window(
        &mut self,
        window_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ws = self.workspace.read(cx);
        let id = window_id.unwrap_or_else(|| ws.active_window_id().to_owned());
        let Some(terminal_window) = ws.window(&id) else { return };
        let content = DialogContent::prompt(
            "Rename Window",
            "Choose a stable name for this window.",
            "",
            terminal_window.title.clone(),
            "Rename",
        );
        let workspace = self.workspace.clone();
        self.present_dialog(
            content,
            move |result, _, cx| {
                if let Some(name) = result.prompt_value() {
                    workspace.update(cx, |ws| ws.rename_window(&id, &name));
                }
            },
            window,
            cx,
        );
    }

    fn save_workspace_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = DialogContent::prompt(
            "Save Workspace",
            "Save a snapshot of all sessions and their window layouts:",
            "Workspace name",
            "",
            "Save",
        );
        let workspace = self.workspace.clone();
        let sessions = self.services.sessions.clone();
        self.present_dialog(
            content,
            move |result, _, cx| {
                let Some(name) = result.prompt_value() else { return };
                let snapshot_source = workspace.model.clone();
                sessions.update(cx, |sessions, cx| {
                    sessions.save_session(&name, snapshot_source.read(cx));
                    cx.notify();
                });
            },
            window,
            cx,
        );
    }

    // MARK: - Pickers

    fn present_picker(
        &mut self,
        picker: Entity<Picker>,
        on_confirm: impl Fn(&str, &str, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.picker_tasks.clear();
        let on_confirm = Rc::new(on_confirm);
        let subscription =
            cx.subscribe_in(&picker, window, move |this, picker, event: &PickerEvent, window, cx| {
                if this.picker.as_ref().map(|(current, _)| current) != Some(picker) {
                    return;
                }
                this.picker = None;
                this.picker_tasks.clear();
                let confirmed = match event {
                    PickerEvent::Confirmed { id, query } => Some((id.clone(), query.clone())),
                    PickerEvent::Dismissed => None,
                };
                cx.notify();
                match confirmed {
                    // The palette closes first; the action runs on the next turn so a picker or
                    // dialog it opens takes the keyboard.
                    Some((id, query)) => {
                        let on_confirm = on_confirm.clone();
                        cx.defer_in(window, move |this, window, cx| {
                            on_confirm(&id, &query, window, cx);
                            if this.picker.is_none() && this.dialog.is_none() {
                                this.sync_keyboard_focus(window, cx);
                            }
                        })
                    }
                    None => this.sync_keyboard_focus(window, cx),
                }
            });
        self.picker = Some((picker, subscription));
        cx.notify();
    }

    fn show_picker(
        &mut self,
        entries: Vec<PaletteEntry>,
        placeholder: Option<&str>,
        search_keycaps: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions: HashMap<SharedString, PaletteAction> =
            entries.iter().map(|entry| (entry.item.id.clone(), entry.action.clone())).collect();
        let items = entries.into_iter().map(|entry| entry.item).collect();
        let picker = Picker::new(items, window, cx);
        picker.update(cx, |picker, cx| {
            if let Some(placeholder) = placeholder {
                picker.set_placeholder(placeholder.to_owned(), window, cx);
            }
            picker.set_search_keycaps(search_keycaps);
        });
        self.present_picker(
            picker,
            move |id, query, window, cx| {
                if let Some(action) = actions.get(id) {
                    action(query, window, cx);
                }
            },
            window,
            cx,
        );
    }

    fn open_directory_picker(
        &mut self,
        placeholder: impl Into<String>,
        caps: Vec<String>,
        on_confirm: impl Fn(&str, &str, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let roots = self.shell.read(cx).settings.project_directories.clone();
        let cached_projects = palette::projects_cached_nonblocking(&roots);
        let needs_project_scan = cached_projects.is_none();
        let initial_projects = cached_projects.unwrap_or_default();
        let (items, base_dir) = {
            let ws = self.workspace.read(cx);
            let items = palette::new_window_items_with_projects(ws, &initial_projects);
            let base_dir = ws
                .machine_of_pane(ws.active_pane_id())
                .is_none()
                .then(|| ws.active_working_directory())
                .flatten()
                .map(PathBuf::from)
                .unwrap_or_else(soprano_platform::paths::home_dir);
            (items, base_dir)
        };

        struct AsyncDirQuery {
            last_requested: String,
            completed_query: String,
            completed_items: Vec<soprano_ui::PickerItem>,
        }
        let query_state = Rc::new(RefCell::new(AsyncDirQuery {
            last_requested: String::new(),
            completed_query: String::new(),
            completed_items: Vec::new(),
        }));
        let (req_tx, req_rx) = async_channel::unbounded::<String>();

        let picker = Picker::new(items, window, cx);
        let state_for_provider = query_state.clone();
        let placeholder = placeholder.into();
        picker.update(cx, |picker, cx| {
            picker.set_placeholder(placeholder, window, cx);
            picker.set_search_keycaps(caps);
            picker.set_query_items(
                move |query| {
                    let trimmed = query.trim();
                    if trimmed.is_empty() {
                        return Vec::new();
                    }
                    let mut st = state_for_provider.borrow_mut();
                    if st.completed_query == trimmed {
                        return st.completed_items.clone();
                    }
                    if st.last_requested != trimmed {
                        st.last_requested = trimmed.to_owned();
                        let _ = req_tx.try_send(trimmed.to_owned());
                    }
                    Vec::new()
                },
                cx,
            );
            picker.set_tab_complete(palette::directory_tab_completion);
        });

        let weak_picker = picker.downgrade();
        let query_task = cx.spawn(async move |_, cx| {
            while let Ok(mut query) = req_rx.recv().await {
                // Coalesce rapid typing to the latest query before hitting disk.
                while let Ok(newer) = req_rx.try_recv() {
                    query = newer;
                }
                if weak_picker.upgrade().is_none() {
                    break;
                }
                let query_bg = query.clone();
                let base_bg = base_dir.clone();
                let computed = cx
                    .background_spawn(async move {
                        palette::directory_query_items(&query_bg, Some(base_bg.as_path()))
                    })
                    .await;
                if !req_rx.is_empty() {
                    continue;
                }
                let should_apply = {
                    let mut st = query_state.borrow_mut();
                    if st.last_requested == query {
                        st.completed_query = query;
                        st.completed_items = computed;
                        true
                    } else {
                        false
                    }
                };
                if should_apply
                    && weak_picker
                        .update(cx, |picker, cx| {
                            let items = picker.state().items().to_vec();
                            picker.set_items(items, cx);
                        })
                        .is_err()
                {
                    break;
                }
            }
        });

        let project_scan_task = needs_project_scan.then(|| {
            let weak_picker = picker.downgrade();
            let workspace = self.workspace.clone();
            cx.spawn(async move |_, cx| {
                let listed = cx.background_spawn(async move { palette::refresh_projects(&roots) }).await;
                let _ = weak_picker.update(cx, |picker, cx| {
                    let items = palette::new_window_items_with_projects(workspace.read(cx), &listed);
                    picker.set_items(items, cx);
                });
            })
        });

        self.present_picker(picker, on_confirm, window, cx);
        self.picker_tasks.push(query_task);
        if let Some(task) = project_scan_task {
            self.picker_tasks.push(task);
        }
    }

    fn open_new_window_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        self.open_directory_picker(
            "Choose directory or type a path…",
            Vec::new(),
            move |id, _, _, cx| {
                if id == palette::NEW_WINDOW_CURRENT_ID {
                    workspace.update(cx, |ws| ws.create_window(None, None));
                } else if id == palette::NEW_WINDOW_CHOOSE_ID {
                    let workspace = workspace.clone();
                    let paths = cx.prompt_for_paths(PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: Some("New Window".into()),
                    });
                    cx.spawn(async move |cx| {
                        if let Ok(Ok(Some(paths))) = paths.await
                            && let Some(path) = paths.first()
                        {
                            let path = soprano_model::file_url::standardized_path(path)
                                .to_string_lossy()
                                .into_owned();
                            cx.update(|cx| workspace.update(cx, |ws| ws.create_window(Some(&path), None)));
                        }
                    })
                    .detach();
                } else if let Some(path) = id.strip_prefix(palette::NEW_WINDOW_PATH_PREFIX) {
                    workspace.update(cx, |ws| ws.create_window(Some(path), None));
                }
            },
            window,
            cx,
        );
    }

    fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let installed = soprano_git::launcher::installed_application().is_some();
        let display_path = self.services.config.display_path();
        let entries = palette::command_items(&self.workspace, &self.shell, installed, &display_path, cx);
        let caps = self.shell.read(cx).shortcut(&["command-palette"]);
        self.show_picker(entries, None, caps, window, cx);
    }

    fn open_chat_file(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = soprano_model::file_url::local_link_path(url).filter(|path| path.exists()) else {
            window.activate_window();
            self.toast(ToastLevel::Error, "This link doesn't point to an existing local file.", cx);
            return;
        };
        if is_markdown(&path) && path.is_file() {
            let opened = self.workspace.update(cx, |ws| ws.open_markdown_in_file_pane(&path));
            if let Some(target) = opened {
                self.show_tab(&target, false, window, cx);
            } else {
                window.activate_window();
                self.file_opened(false, true, window, cx);
            }
            return;
        }
        // Match the reader: view documents, only reveal scripts and executables.
        let result = if soprano_text::markdown::opens_linked_file(&path) {
            soprano_platform::system::open_default(&path.to_string_lossy())
        } else {
            soprano_platform::system::reveal_in_file_manager(&path)
        };
        if let Err(error) = result {
            window.activate_window();
            self.toast(ToastLevel::Error, format!("Could not open {}: {error}", path.display()), cx);
        }
    }

    /// `MarkdownFilePicker`: a Markdown file into a new reader pane, a new tab, or as a tab of
    /// a pane.
    fn choose_markdown_file(&mut self, target: MarkdownTarget, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Open".into()),
        });
        let workspace = self.workspace.clone();
        let shell = self.shell.downgrade();
        let _ = window;
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(paths))) = paths.await else { return };
            let Some(path) = paths.first().map(|p| soprano_model::file_url::standardized_path(p)) else {
                return;
            };
            cx.update(|cx| {
                if !is_markdown(&path) {
                    if let Some(shell) = shell.upgrade() {
                        dispatch(
                            &shell,
                            Command::ShowNotice {
                                title: "Open Markdown…".into(),
                                message: "Choose a Markdown file to open in a live reader.".into(),
                            },
                            cx,
                        );
                    }
                    return;
                }
                workspace.update(cx, |ws| match &target {
                    MarkdownTarget::PaneTab(pane) => {
                        ws.open_markdown(&path, pane);
                    }
                    MarkdownTarget::NewPane => {
                        ws.spawn_markdown(&path, None);
                    }
                    MarkdownTarget::NewTab => {
                        ws.open_markdown_in_new_layout_tab(&path);
                    }
                })
            });
        })
        .detach();
    }

    // MARK: - Pages and Settings

    fn show_settings(&mut self, tab: Option<SettingsTab>, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.read(cx).page.is_some() {
            self.close_page(false, window, cx);
        }
        self.notifications.borrow().refresh_authorization();
        let view = match &self.settings {
            Some((view, _)) => {
                view.update(cx, |view, cx| view.reload(window, cx));
                view.clone()
            }
            None => {
                let store = self.services.config.clone();
                let accounts: Rc<dyn soprano_accounts::AccountsSource> =
                    Rc::new(self.services.accounts.clone());
                let mobile: Rc<dyn soprano_mobile::MobileSource> = Rc::new(self.services.mobile.clone());
                let status: Rc<dyn NotificationStatusProvider> =
                    Rc::new(NotificationStatus(self.notifications.clone()));
                let view =
                    cx.new(|cx| SettingsView::with_mobile(store, accounts, mobile, status, window, cx));
                let subscription = cx.subscribe_in(
                    &view,
                    window,
                    |this, _, event: &SettingsEvent, window, cx| match event {
                        SettingsEvent::Close => this.close_settings(window, cx),
                        SettingsEvent::EditLibraryFile(path) => {
                            this.close_settings(window, cx);
                            let opened = this.workspace.update(cx, |ws| ws.open_editor(path, false, None));
                            this.file_opened(opened.is_some(), true, window, cx);
                        }
                        SettingsEvent::OpenSettingsFile { error } => {
                            if let Some(error) = error {
                                this.toast(ToastLevel::Error, error.clone(), cx);
                            }
                        }
                    },
                );
                self.settings = Some((view.clone(), subscription));
                view
            }
        };
        if let Some(tab) = tab {
            view.update(cx, |view, cx| view.switch_tab(tab, window, cx));
        }
        let handle = view.focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.take().is_some() {
            cx.notify();
            self.sync_keyboard_focus(window, cx);
        }
    }

    fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            self.close_settings(window, cx);
        }
        if page != Page::Statistics {
            self.statistics = None;
        }
        if !matches!(page, Page::SettledThread(_)) {
            self.settled_view = None;
        }
        match &page {
            Page::Statistics => {
                if self.statistics.is_none() {
                    let host = crate::statistics::host(self.workspace.model.clone());
                    let board = cx.new(|cx| StatisticsBoard::new(host, window, cx));
                    let subscription =
                        cx.subscribe_in(&board, window, |this, _, event: &StatisticsEvent, window, cx| {
                            match event {
                                StatisticsEvent::Close => this.close_page(true, window, cx),
                            }
                        });
                    let handle = board.focus_handle(cx);
                    self.statistics = Some((board, subscription));
                    window.focus(&handle, cx);
                }
            }
            Page::SettledThread(id) => {
                let Some(thread) = self.workspace.read(cx).settled_thread(id).cloned() else {
                    return;
                };
                let already = self.settled_view.as_ref().is_some_and(|view| {
                    let v = view.read(cx);
                    v.settled_id() == id && v.conversation_id() == thread.conversation.id
                });
                if !already {
                    let shell = self.shell.clone();
                    let view = cx.new(|cx| SettledThreadView::new(thread, shell, window, cx));
                    let handle = view.focus_handle(cx);
                    self.settled_view = Some(view);
                    window.focus(&handle, cx);
                }
            }
        }
        self.shell.update(cx, |shell, cx| {
            shell.page = Some(page);
            cx.notify();
        });
    }

    fn close_page(&mut self, restore_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.statistics = None;
        self.settled_view = None;
        self.shell.update(cx, |shell, cx| {
            shell.page = None;
            cx.notify();
        });
        if restore_focus {
            self.sync_keyboard_focus(window, cx);
        }
    }

    fn settle_thread(&mut self, target: Option<TerminalTarget>, window: &mut Window, cx: &mut Context<Self>) {
        let resolved = target.or_else(|| {
            let ws = self.workspace.read(cx);
            let pane_id = ws.active_pane_id();
            if let Some(tab) = ws.pane(pane_id).and_then(|p| p.active_tab())
                && tab.agent.is_some()
            {
                return Some(TerminalTarget::new(pane_id, &tab.id));
            }
            ws.active_window().map(|w| w.active_tab().id.as_str()).and_then(|lt| ws.primary_agent_in_room(lt))
        });
        let Some(target) = resolved else {
            self.toast(ToastLevel::Info, "No active agent thread to settle.", cx);
            return;
        };
        let (title, branch) = {
            let ws = self.workspace.read(cx);
            let entry = ws.agent_dashboard_entry(&target);
            let title = entry.as_ref().map(|e| e.title()).unwrap_or_else(|| "Thread".to_owned());
            let branch = entry
                .as_ref()
                .filter(|e| e.machine.is_none())
                .and_then(|e| e.cwd.as_deref())
                .and_then(|cwd| self.services.branches.notable_branch(cwd));
            (title, branch)
        };
        let outcome = self.workspace.update(cx, |ws| ws.settle_agent(&target, branch));
        match outcome {
            SettleOutcome::Settled { settled_id, .. } => {
                self.exit_zen_mode_if_active(false, window, cx);
                // Only return focus to panes when no full-window page (e.g. a Settled preview or
                // Statistics) is open; otherwise keep keyboard focus on the visible page.
                if self.shell.read(cx).page.is_none() {
                    self.return_keyboard_focus_to_panes(window, cx);
                }
                let msg = if settled_id.is_some() {
                    format!("Settled “{title}”")
                } else {
                    format!("Closed empty thread “{title}”")
                };
                self.toast(ToastLevel::Info, msg, cx);
            }
            SettleOutcome::UnsupportedRemote => {
                self.toast(
                    ToastLevel::Warning,
                    "Remote agent threads cannot be settled — use Stop or Close instead.",
                    cx,
                );
            }
            SettleOutcome::NeedsConfirmation { targets, request } => {
                self.resolve_close(CloseOutcome::NeedsConfirmation { targets, request }, window, cx);
            }
            SettleOutcome::NotAnAgent => {
                self.toast(ToastLevel::Info, "No active agent thread to settle.", cx);
            }
        }
    }

    fn view_settled_thread(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.workspace.read(cx).settled_thread(id).is_none() {
            return;
        }
        self.exit_zen_mode_if_active(false, window, cx);
        self.show_page(Page::SettledThread(id.to_owned()), window, cx);
    }

    fn reopen_settled_thread(
        &mut self,
        id: &str,
        prompt: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TerminalTarget> {
        let profile_id = self.workspace.read(cx).settled_thread(id).map(|t| t.profile_id.clone())?;
        let prompt_trimmed = prompt.map(|p| p.trim().to_owned()).filter(|p| !p.is_empty());
        // When reopening with a reply typed into the preview composer, open in Chat UI whenever
        // supported so the message queues and delivers cleanly once the session loads.
        let as_chat_override =
            prompt_trimmed.as_ref().and_then(|_| soprano_model::chat_supports(&profile_id).then_some(true));
        if self.shell.read(cx).page.is_some() {
            self.close_page(false, window, cx);
        }
        let reopened = self.workspace.update(cx, |ws| ws.reopen_settled_thread(id, as_chat_override));
        let Some(target) = reopened else {
            self.toast(ToastLevel::Error, "Could not reopen this settled thread.", cx);
            return None;
        };
        if let Some(text) = prompt_trimmed {
            let is_chat =
                self.workspace.read(cx).tab(&target.pane_id, &target.tab_id).is_some_and(|tab| tab.is_chat());
            let started = self.content.update(cx, |content, cx| {
                if is_chat {
                    content.start_thread(&target, &text, Vec::new(), window, cx)
                } else {
                    content.reply_to_agent(&text, &target, window, cx)
                }
            });
            if !started {
                self.toast(ToastLevel::Warning, "Thread reopened, but the reply could not be sent.", cx);
            }
        }
        self.exit_zen_mode_if_active(false, window, cx);
        self.return_keyboard_focus_to_panes(window, cx);
        Some(target)
    }

    // MARK: - Agents window

    /// `⇧⌘D`: opens the Agents window, brings it forward while it is behind, and closes it
    /// while it is in front.
    fn toggle_agents_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((agents, _)) = self.agents.as_ref().filter(|(agents, _)| agents.is_open()) else {
            return self.open_agents_window(window, cx);
        };
        let handle = agents.window;
        let state = self.services.state.clone();
        let closed = handle.update(cx, |_, window, _| {
            let in_front = window.is_window_active();
            if in_front {
                agents_window::close(window, &state);
            } else {
                window.activate_window();
            }
            in_front
        });
        match closed {
            Ok(true) => self.agents = None,
            Ok(false) => {}
            // The window is in the middle of an update of its own: the request came from a key
            // or the menu in it, so it is the one in front. It closes once that update is over.
            Err(_) => {
                self.agents = None;
                cx.defer(move |cx| {
                    handle.update(cx, |_, window, _| agents_window::close(window, &state)).ok();
                });
            }
        }
    }

    fn open_agents_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.content.clone();
        let (thread_content, draft_content, available_content) =
            (content.clone(), content.clone(), content.clone());
        let branches = self.services.branches.clone();
        let workspace = self.workspace.clone();
        let shell = self.shell.clone();
        let subagents_feed = self.services.subagents.clone();
        let subagents_timeline_feed = self.services.subagents.clone();
        let orchestrator = self.services.orchestrator.clone();
        let host = DashboardHost::new()
            .accepts_replies(move |target, cx| content.read(cx).accepts_prompt(target, cx))
            .thread_options(move |target, cx| thread_content.read(cx).chat_options(target, cx))
            .draft_options(move |profile_id, opening, cx| {
                draft_content.read(cx).thread_options_probe(profile_id, opening, cx)
            })
            .subagents(move |tab_id, cx| {
                subagents_feed.read(cx).subagents(tab_id, std::time::SystemTime::now(), cx)
            })
            .subagent_session(move |task_id, cx| {
                let orch = orchestrator.read(cx);
                Some((orch.session(task_id)?, orch.source(task_id)?))
            })
            .subagent_timeline(move |tab_id, sub_id, cx| {
                subagents_timeline_feed.read(cx).timeline(tab_id, sub_id)
            })
            .available_agents(move |cx| available_content.read(cx).available_chat_agents_snapshot(cx))
            .notable_branch(move |cwd, _| branches.notable_branch(cwd))
            .projects(move |cx| {
                agents_window::project_choices(
                    workspace.read(cx),
                    &shell.read(cx).settings.project_directories,
                )
            })
            .state(self.services.state.clone())
            .attachments(
                soprano_platform::paths::data_dir(&soprano_platform::AppIdentity::current())
                    .join(agents_window::ATTACHMENTS_FOLDER),
            )
            .leading_inset(window_chrome::agents_leading_inset());
        let display = match window.display(cx) {
            Some(display) => window_chrome::frame_of(display.visible_bounds()),
            None => window_chrome::main_visible_frame(cx),
        };
        match agents_window::open(self.workspace.model.clone(), host, &self.services.state, display, cx) {
            Ok(agents) => {
                let Some(dashboard) = agents.dashboard.upgrade() else { return };
                let subscription =
                    cx.subscribe_in(&dashboard, window, |this, _, event: &DashboardEvent, window, cx| {
                        this.dashboard_event(event, window, cx)
                    });
                self.agents = Some((agents, subscription));
            }
            Err(error) => {
                self.toast(ToastLevel::Error, format!("The Agents window could not open: {error}"), cx)
            }
        }
    }

    /// The Agents window while it is open (the Dev build's `--agents` debug target).
    #[cfg(feature = "visual-snapshot")]
    fn open_agents(&self) -> Option<gpui::WindowHandle<gpui_component::Root>> {
        self.agents.as_ref().filter(|(agents, _)| agents.is_open()).map(|(agents, _)| agents.window)
    }

    fn close_agents_window(&mut self, cx: &mut Context<Self>) {
        let Some((agents, _)) = self.agents.take() else { return };
        let state = self.services.state.clone();
        agents.window.update(cx, |_, window, _| agents_window::close(window, &state)).ok();
    }

    /// Runs `f` on the dashboard in its own window.
    fn with_dashboard(
        &self,
        cx: &mut App,
        f: impl FnOnce(&mut AgentDashboard, &mut Window, &mut Context<AgentDashboard>),
    ) {
        let Some((agents, _)) = &self.agents else { return };
        let Some(dashboard) = agents.dashboard.upgrade() else { return };
        agents
            .window
            .update(cx, |_, window, cx| dashboard.update(cx, |dashboard, cx| f(dashboard, window, cx)))
            .ok();
    }

    /// What the dashboard asks for. `window` is the main window: the dashboard's events arrive
    /// here once its own window is done with the key or click that caused them.
    fn dashboard_event(&mut self, event: &DashboardEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            DashboardEvent::Open(target) => {
                // The agent shows in the main window, which comes forward; the Agents window
                // stays where it is.
                self.show_tab(target, true, window, cx);
            }
            DashboardEvent::Stop(target) => self.workspace.update(cx, |ws| ws.stop_agent(target)),
            DashboardEvent::Restart(target) => self.workspace.update(cx, |ws| ws.restart_agent(target)),
            DashboardEvent::Settle(target) => self.settle_thread(Some(target.clone()), window, cx),
            DashboardEvent::ReopenSettled { id, prompt } => {
                match self.reopen_settled_thread(id, prompt.clone(), window, cx) {
                    Some(target) => {
                        self.with_dashboard(cx, |dashboard, window, cx| {
                            dashboard.settled_reopened(&target, window, cx);
                        });
                    }
                    None => {
                        let id = id.clone();
                        let prompt = prompt.clone();
                        self.with_dashboard(cx, |dashboard, window, cx| {
                            dashboard.settled_reopen_failed(&id, prompt.as_deref(), window, cx);
                        });
                    }
                }
            }
            DashboardEvent::RemoveSettled(id) => {
                let viewing = matches!(
                    self.shell.read(cx).page.as_ref(),
                    Some(Page::SettledThread(current)) if current == id
                );
                if self.workspace.update(cx, |ws| ws.remove_settled_thread(id)) && viewing {
                    self.close_page(true, window, cx);
                }
            }
            DashboardEvent::Reply { target, text } => {
                let sent =
                    self.content.update(cx, |content, cx| content.reply_to_agent(text, target, window, cx));
                if !sent {
                    self.with_dashboard(cx, |dashboard, window, cx| {
                        dashboard.reply_failed(target, text, window, cx)
                    });
                }
            }
            DashboardEvent::NewThread { profile_id, cwd, prompt, options } => {
                let as_chat = profile_id == "omp" || self.shell.read(cx).launches_as_chat(profile_id);
                let opened = self
                    .workspace
                    .update(cx, |ws| ws.open_thread_with_mode(profile_id, cwd, Some(prompt), as_chat));
                let Some(target) = opened else {
                    return self.with_dashboard(cx, |dashboard, window, cx| {
                        dashboard.thread_failed(
                            "This agent can no longer be started with a message.",
                            window,
                            cx,
                        )
                    });
                };
                // Its tab waits behind the visible one, so nothing has started its agent yet.
                let started = self.content.update(cx, |content, cx| {
                    content.start_thread(&target, prompt, options.clone(), window, cx)
                });
                if !started {
                    self.toast(ToastLevel::Error, "The agent could not start. Open it in its window.", cx);
                }
                self.with_dashboard(cx, |dashboard, window, cx| dashboard.thread_opened(&target, window, cx));
            }
            DashboardEvent::SetOption { target, id, value } => {
                self.content.update(cx, |content, cx| content.set_chat_option(target, id, value, window, cx));
            }
            DashboardEvent::ChooseProject => {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Choose".into()),
                });
                cx.spawn(async move |this, cx| {
                    let Ok(Ok(Some(paths))) = paths.await else { return };
                    let Some(path) = paths.first().map(|path| path.to_string_lossy().into_owned()) else {
                        return;
                    };
                    this.update(cx, |this, cx| {
                        this.with_dashboard(cx, |dashboard, window, cx| {
                            dashboard.set_draft_project(&path, window, cx)
                        })
                    })
                    .ok();
                })
                .detach();
            }
            DashboardEvent::InspectSubagent { tab_id, subagent_id } => {
                self.services.subagents.read(cx).pin(tab_id, subagent_id.as_deref());
            }
            DashboardEvent::DelegateSubagent { parent, provider, model, thinking, title, task, worktree } => {
                let Some(profile_id) = crate::orchestrator::Orchestrator::resolve_profile_id(provider) else {
                    self.with_dashboard(cx, |dashboard, _, cx| {
                        dashboard.subagent_delegate_failed(format!("Unsupported provider {provider}."), cx)
                    });
                    return;
                };
                let Some(profile) = AgentCatalog::shared().profile(&profile_id) else {
                    self.with_dashboard(cx, |dashboard, _, cx| {
                        dashboard.subagent_delegate_failed(format!("Unknown agent profile {profile_id}."), cx)
                    });
                    return;
                };
                let parent_cwd = self
                    .workspace
                    .read(cx)
                    .tab(&parent.pane_id, &parent.tab_id)
                    .and_then(|t| t.effective_working_directory());
                let available = self.content.read(cx).available_chat_agents_snapshot(cx);
                let Some(launch) = self.content.read(cx).chat_launch(&profile, parent_cwd.as_deref()) else {
                    self.with_dashboard(cx, |dashboard, _, cx| {
                        dashboard.subagent_delegate_failed(
                            format!("Could not prepare chat launch for {}.", profile.name),
                            cx,
                        )
                    });
                    return;
                };
                let opening = crate::orchestrator::Orchestrator::resolve_opening_options(
                    &available,
                    &profile_id,
                    model.as_deref(),
                    thinking.as_deref(),
                );
                let req = crate::orchestrator::DelegateRequest {
                    parent_pane_id: Some(parent.pane_id.clone()),
                    parent_tab_id: parent.tab_id.clone(),
                    task: task.clone(),
                    title: title.clone(),
                    role: None,
                    profile_id,
                    model: model.clone(),
                    thinking: thinking.clone(),
                    isolation: if *worktree {
                        crate::orchestrator::IsolationMode::Worktree
                    } else {
                        crate::orchestrator::IsolationMode::Shared
                    },
                    notify_parent_on_complete: false,
                };
                let delegate_task =
                    self.services.orchestrator.update(cx, |orch, cx| orch.delegate(req, launch, opening, cx));
                cx.spawn(async move |this, cx| {
                    let result = delegate_task.await;
                    let _ = this.update(cx, |this, cx| match result {
                        Ok(task_id) => {
                            this.with_dashboard(cx, |dashboard, window, cx| {
                                dashboard.subagent_delegated(&task_id, window, cx);
                            });
                        }
                        Err(err) => {
                            this.with_dashboard(cx, |dashboard, _, cx| {
                                dashboard.subagent_delegate_failed(err, cx);
                            });
                        }
                    });
                })
                .detach();
            }
            DashboardEvent::SubagentFollowUp { task_id, message } => {
                if let Err(err) = self
                    .services
                    .orchestrator
                    .update(cx, |orch, cx| orch.send_follow_up(task_id, message, false, cx))
                {
                    self.toast(ToastLevel::Error, err, cx);
                }
            }
            DashboardEvent::CancelSubagent { task_id } => {
                if let Err(err) = self.services.orchestrator.update(cx, |orch, cx| orch.cancel(task_id, cx)) {
                    self.toast(ToastLevel::Error, err, cx);
                }
            }
            DashboardEvent::Close => {
                self.close_agents_window(cx);
                window.activate_window();
            }
        }
    }

    // MARK: - Right sidebar

    fn sidebar_event(&mut self, event: &SidebarEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            SidebarEvent::OpenFile { path, preview, focus } => {
                // A file with unsaved changes never opens as a preview the next file replaces.
                let preview = *preview && !self.documents(cx).read(cx).store().has_unsaved_changes(path);
                let path = path.clone();
                let opened = self.workspace.update(cx, |ws| ws.open_editor(&path, preview, None));
                self.file_opened(opened.is_some(), *focus, window, cx);
            }
            SidebarEvent::OpenDiff { path, staged, preview, focus } => {
                let (path, staged, preview) = (path.clone(), *staged, *preview);
                let opened = self.workspace.update(cx, |ws| ws.open_diff(&path, staged, preview, None));
                self.file_opened(opened.is_some(), *focus, window, cx);
            }
            SidebarEvent::OpenMarkdownPreview { path } => {
                let path = path.clone();
                self.workspace.update(cx, |ws| crate::content::preview_markdown_in_file_pane(ws, &path));
            }
            SidebarEvent::OpenInTerminal { directory } => {
                let directory = directory.to_string_lossy().into_owned();
                self.workspace.update(cx, |ws| ws.spawn_terminal(Some(&directory)));
            }
            SidebarEvent::ResumeSession { profile_id, conversation, mode, new_tab } => {
                let profile_id = profile_id.clone();
                let conversation = conversation.clone();
                let chat = self.shell.read(cx).resumes_as_chat(&profile_id, *mode);
                let new_tab = *new_tab;
                let opened = self
                    .workspace
                    .update(cx, |ws| ws.resume_agent_session(&profile_id, conversation, chat, new_tab));
                self.file_opened(opened.is_some(), true, window, cx);
            }
            SidebarEvent::FocusPane => self.return_keyboard_focus_to_panes(window, cx),
            SidebarEvent::ItemMoved { from, to } => {
                let (from, to) = (from.clone(), to.clone());
                self.documents(cx).update(cx, |documents, cx| documents.relocate(&from, &to, cx));
                self.workspace.update(cx, |ws| ws.relocate_file_tabs(&from, &to));
            }
            SidebarEvent::ShowInfo(message) => self.toast(ToastLevel::Info, message.clone(), cx),
            SidebarEvent::ShowError(message) => self.toast(ToastLevel::Error, message.clone(), cx),
        }
    }

    fn documents(&self, cx: &App) -> Entity<soprano_editor::EditorDocuments<TerminalTarget>> {
        self.content.read(cx).documents().clone()
    }

    /// After the explorer opened a file or diff: the keyboard follows it into the panes when
    /// asked (`onReturnFocus`); no room for the tab says so.
    fn file_opened(&mut self, opened: bool, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !opened {
            self.toast(ToastLevel::Error, soprano_explorer::NO_ROOM_MESSAGE, cx);
        } else if focus {
            self.return_keyboard_focus_to_panes(window, cx);
        }
    }

    /// The explorer follows the focused tab's folder (`effectiveWorkingDirectory`, none for
    /// file and browser tabs, which keep the roots); finding roots walks the disk, so only a
    /// changed folder is passed on.
    fn sync_right_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_right_sidebar_width(window, cx);
        let (cwd, machine) = {
            let ws = self.workspace.read(cx);
            let machine = ws.machine_of_pane(ws.active_pane_id()).map(str::to_owned);
            // A remote pane's folder is on its machine; the panels keep their roots.
            let cwd = ws
                .pane(ws.active_pane_id())
                .and_then(|pane| pane.active_tab())
                .filter(|_| machine.is_none())
                .and_then(|tab| tab.effective_working_directory());
            (cwd, machine)
        };
        self.right_sidebar.update(cx, |sidebar, cx| sidebar.set_remote_machine(machine, cx));
        if self.explorer_directory.as_ref() == Some(&cwd) {
            return;
        }
        self.explorer_directory = Some(cwd.clone());
        self.right_sidebar.update(cx, |sidebar, cx| sidebar.set_working_directory(cwd.as_deref(), cx));
    }

    /// The explorer's width leaves the panes their share of the window.
    fn update_right_sidebar_width(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = self.shell.read(cx);
        let left = if shell.sidebar_visible { shell.sidebar_width } else { 0.0 };
        let zoom = cx.soprano_theme().zoom();
        let available = f32::from(window.viewport_size().width) / zoom - left;
        self.right_sidebar.update(cx, |sidebar, _| sidebar.set_available_width(Some(available)));
    }

    fn after_right_sidebar_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sidebar = self.right_sidebar.read(cx);
        if !sidebar.is_open() || !sidebar.contains_focus(window, cx) {
            self.sync_keyboard_focus(window, cx);
        }
    }

    // MARK: - Workspace and content

    fn workspace_changed(&mut self, update: &WorkspaceUpdate, window: &mut Window, cx: &mut Context<Self>) {
        let has_model_or_layout =
            update.changes.iter().any(|c| matches!(c, WorkspaceChange::Model | WorkspaceChange::Layout));
        if has_model_or_layout {
            // Passthrough claims of closed tabs go; a restored workspace drops them all.
            let (valid, generation) = {
                let ws = self.workspace.read(cx);
                let valid: HashSet<soprano_types::TerminalTarget> = ws
                    .panes()
                    .values()
                    .flat_map(|pane| {
                        pane.tabs.iter().map(|tab| soprano_types::TerminalTarget::new(&pane.id, &tab.id))
                    })
                    .collect();
                (valid, ws.workspace_restore_generation())
            };
            self.claims.synchronize(&valid, generation as i64);
            if generation != self.last_restore_generation {
                self.last_restore_generation = generation;
                if matches!(self.shell.read(cx).page, Some(Page::SettledThread(_))) {
                    self.close_page(true, window, cx);
                }
            } else if let Some(Page::SettledThread(id)) = self.shell.read(cx).page.clone() {
                let matches_live = self.workspace.read(cx).settled_thread(&id).is_some_and(|t| {
                    self.settled_view
                        .as_ref()
                        .is_some_and(|v| v.read(cx).conversation_id() == t.conversation.id)
                });
                if !matches_live {
                    self.close_page(true, window, cx);
                }
            }
            let changes = update.changes.clone();
            let notifications = self.notifications.clone();
            self.workspace.update(cx, |ws| notifications.borrow_mut().workspace_did_change(ws, &changes));
        }
        self.sync_notification_tick(cx);
        if self.services.sessions.update(cx, |sessions, _| sessions.take_changed()) {
            cx.notify();
        }
        if update.events.iter().any(|event| {
            matches!(
                event,
                WorkspaceEvent::Terminal(TerminalLifecycleAction::NewChat(target))
                    if self.drawer_parent_tab.as_deref() == Some(target.tab_id.as_str())
            )
        }) {
            self.subagent_drawer.update(cx, |drawer, cx| drawer.reset_for_parent(cx));
        }
        // Enforce Zen mode invariants: if the room changed, another pane/tab took focus,
        // the active tab ceased to be a live terminal surface (e.g. CLI→Chat or stopped CLI),
        // splits were revealed, or the zen terminal closed, cleanly exit Zen.
        if let Some(zen) = &self.zen_terminal {
            let ws = self.workspace.read(cx);
            let same_room = ws.active_window().is_some_and(|w| w.active_tab().id == zen.layout_tab_id);
            let same_pane = ws.active_pane_id() == zen.pane_id;
            let same_terminal_tab = ws
                .pane(&zen.pane_id)
                .and_then(|p| p.active_tab())
                .is_some_and(|t| t.id == zen.tab_id && ws.is_terminal_surface_tab(t));
            let still_maximized = ws.layout().is_none_or(|l| l.leaf_count() <= 1)
                || ws.maximized_pane_id() == Some(zen.pane_id.as_str());
            if !(same_room && same_pane && same_terminal_tab && still_maximized) {
                self.exit_zen_mode_if_active(false, window, cx);
            }
        }
        self.content.update(cx, |host, cx| host.sync_terminal_quote_pills(cx));
        self.sync_right_sidebar(window, cx);
        self.sync_main_subagent_drawer(cx);
        if self.picker.is_none() && self.dialog.is_none() && self.settings.is_none() {
            self.sync_keyboard_focus(window, cx);
        }
        self.publish_mobile_snapshot(cx);
        cx.notify();
    }

    fn content_event(&mut self, event: &ContentEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ContentEvent::CopyModeChanged(state) => {
                self.resolver.copy_mode_changed(*state);
                self.apply_resolver_changes(window, cx);
            }
            ContentEvent::ClipboardConfirmation { terminal, request } => {
                let answers = self.clipboard_answers.clone();
                let weak = terminal.downgrade();
                let id = request.id;
                // The coordinator answers without a context; the answer reaches the terminal
                // through the view's answer task.
                let resolve = move |allowed: bool| {
                    let _ = answers.try_send((weak, id, allowed));
                };
                self.clipboard.enqueue(
                    terminal.entity_id().as_u64(),
                    request.kind,
                    request.content.clone(),
                    resolve,
                );
            }
            ContentEvent::DesktopNotification { target, title, body } => {
                let notification =
                    TerminalNotification { target: target.clone(), title: title.clone(), body: body.clone() };
                let notifications = self.notifications.clone();
                self.workspace.update(cx, |ws| {
                    notifications.borrow_mut().handle_terminal_notification(ws, notification)
                });
                self.sync_notification_tick(cx);
            }
            ContentEvent::ProgramStatus { target, status } => {
                let notifications = self.notifications.clone();
                let (target, status) = (target.clone(), status.clone());
                self.workspace
                    .update(cx, |ws| notifications.borrow_mut().handle_program_status(ws, target, status));
                self.sync_notification_tick(cx);
            }
            ContentEvent::ProgramResume { target, resume } => {
                let home = soprano_platform::paths::home_dir();
                self.workspace
                    .update(cx, |ws| crate::content::record_program_resume(ws, target, resume, &home));
            }
            ContentEvent::TerminalDestroyed(id) => self.clipboard.cancel_requests(*id),
            ContentEvent::ShowError(message) => self.toast(ToastLevel::Error, message.clone(), cx),
            ContentEvent::ChatHistory(summary) => {
                let history = self.right_sidebar.read(cx).history().clone();
                history.update(cx, |panel, cx| panel.remember_chat(*summary.clone(), cx));
            }
            ContentEvent::ChatStatus(event) => {
                let notifications = self.notifications.clone();
                let event = event.clone();
                self.workspace.update(cx, |ws| notifications.borrow_mut().handle_chat_event(ws, event));
                self.sync_notification_tick(cx);
            }
            ContentEvent::SurfaceFocused(target) => {
                let notifications = self.notifications.clone();
                let target = target.clone();
                self.workspace.update(cx, |ws| notifications.borrow_mut().surface_did_focus(ws, target));
            }
            ContentEvent::QuoteInReply { target, text } => {
                self.handle_quote_in_reply(target, text, window, cx);
            }
            ContentEvent::PasteIntoTerminal(text) => {
                self.handle_paste_into_terminal(text, window, cx);
            }
        }
    }

    // MARK: - Unfolding Thread (⌘J / ⇧⌘J / Bidirectional Bridges)

    fn toggle_room_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zen_terminal.is_some() {
            self.exit_zen_mode_if_active(false, window, cx);
        }
        self.close_page(false, window, cx);
        if self.workspace.update(cx, |ws| ws.toggle_room_terminal()).is_none() {
            self.toast(ToastLevel::Warning, "This room already has the maximum number of panes.", cx);
            return;
        }
        self.return_keyboard_focus_to_panes(window, cx);
    }

    fn spawn_terminal_beside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zen_terminal.is_some() {
            self.exit_zen_mode_if_active(false, window, cx);
        }
        self.close_page(false, window, cx);
        // Validate pane capacity BEFORE touching sidebar visibility.
        let can_add = {
            let ws = self.workspace.read(cx);
            ws.can_add_pane(ws.active_window_id())
        };
        if !can_add {
            self.toast(ToastLevel::Warning, "This room already has the maximum number of panes.", cx);
            return;
        }
        // Preserve explicitly opened right inspection surfaces (`⌘L`) by collapsing the inbox first
        // if horizontal space is tight for side-by-side splits.
        let zoom = cx.soprano_theme().zoom();
        let viewport_w = f32::from(window.viewport_size().width) / zoom;
        let right_open = self.right_sidebar.read(cx).is_open();
        let sidebar_visible = self.shell.read(cx).sidebar_visible;
        if right_open && sidebar_visible && viewport_w < 1160.0 {
            self.shell.update(cx, |shell, cx| {
                shell.sidebar_visible = false;
                cx.notify();
            });
        }
        self.workspace.update(cx, |ws| ws.spawn_terminal(None));
        self.return_keyboard_focus_to_panes(window, cx);
    }

    fn toggle_zen_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.zen_terminal.is_some() {
            self.exit_zen_mode_if_active(true, window, cx);
            return;
        }
        self.close_page(false, window, cx);
        let prev_sidebar_visible = self.shell.read(cx).sidebar_visible;
        let prev_right_sidebar_open = self.right_sidebar.read(cx).is_open();
        let (prev_maximized_pane, prev_active_pane, prev_active_tab, prev_leaf_count) = {
            let ws = self.workspace.read(cx);
            let active_pane = ws.active_pane_id().to_owned();
            let active_tab = ws.pane(&active_pane).and_then(|p| p.active_tab()).map(|t| t.id.clone());
            let leaf_count = ws.layout().map_or(1, soprano_model::SplitNode::leaf_count);
            (ws.maximized_pane_id().map(str::to_owned), active_pane, active_tab, leaf_count)
        };

        let Some((term_target, created_terminal)) =
            self.workspace.update(cx, |ws| ws.ensure_room_terminal_for_zen())
        else {
            self.toast(ToastLevel::Warning, "This room already has the maximum number of panes.", cx);
            return;
        };
        let Some(layout_tab_id) =
            self.workspace.read(cx).layout_tab_id_of_pane(&term_target.pane_id).map(str::to_owned)
        else {
            return;
        };
        self.workspace
            .update(cx, |ws| ws.set_layout_tab_maximized_pane(&layout_tab_id, Some(&term_target.pane_id)));
        self.shell.update(cx, |shell, cx| {
            shell.sidebar_visible = false;
            shell.zen_mode = true;
            cx.notify();
        });
        if prev_right_sidebar_open {
            self.right_sidebar.update(cx, |sidebar, cx| sidebar.set_open(false, window, cx));
        }
        self.zen_terminal = Some(ZenRestore {
            prev_sidebar_visible,
            prev_right_sidebar_open,
            prev_maximized_pane,
            prev_active_pane,
            prev_active_tab,
            prev_leaf_count,
            created_terminal,
            pane_id: term_target.pane_id,
            tab_id: term_target.tab_id,
            layout_tab_id,
        });
        self.return_keyboard_focus_to_panes(window, cx);
        cx.notify();
    }

    fn exit_zen_mode_if_active(
        &mut self,
        explicit_restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(restore) = self.zen_terminal.take() else { return };
        self.shell.update(cx, |shell, cx| {
            shell.zen_mode = false;
            shell.sidebar_visible = restore.prev_sidebar_visible;
            cx.notify();
        });
        // Symmetrically restore the right sidebar to its exact pre-zen state.
        if self.right_sidebar.read(cx).is_open() != restore.prev_right_sidebar_open {
            self.right_sidebar.update(cx, |sidebar, cx| {
                sidebar.set_open(restore.prev_right_sidebar_open, window, cx);
            });
        }
        if explicit_restore && restore.created_terminal && restore.prev_leaf_count <= 1 {
            // Zen itself created the terminal from a calm 1-pane view: tuck the new terminal
            // cleanly behind the original pane while keeping the terminal process alive.
            self.workspace.update(cx, |ws| {
                ws.set_layout_tab_maximized_pane(&restore.layout_tab_id, Some(&restore.prev_active_pane));
                if let Some(tab_id) = &restore.prev_active_tab
                    && ws.tab(&restore.prev_active_pane, tab_id).is_some()
                {
                    ws.focus_agent_card(&restore.prev_active_pane, tab_id);
                } else if ws.pane(&restore.prev_active_pane).is_some() {
                    ws.focus_pane(&restore.prev_active_pane);
                }
            });
        } else if explicit_restore {
            self.workspace.update(cx, |ws| {
                ws.set_layout_tab_maximized_pane(
                    &restore.layout_tab_id,
                    restore.prev_maximized_pane.as_deref(),
                );
                if let Some(tab_id) = &restore.prev_active_tab
                    && ws.tab(&restore.prev_active_pane, tab_id).is_some()
                {
                    ws.focus_agent_card(&restore.prev_active_pane, tab_id);
                } else if ws.pane(&restore.prev_active_pane).is_some() {
                    ws.focus_pane(&restore.prev_active_pane);
                }
            });
        } else {
            // Auto-exit (split opened, tab/pane navigated, room switched, or CLI→Chat/stopped):
            // only restore `prev_maximized_pane` when leaving the Zen room or when the active pane
            // is already `prev_maximized_pane`; otherwise clear maximize so newly opened panes
            // and the currently focused pane stay visible.
            let restore_prev_max = {
                let ws = self.workspace.read(cx);
                let same_room =
                    ws.active_window().is_some_and(|w| w.active_tab().id == restore.layout_tab_id);
                let active_is_prev_max =
                    restore.prev_maximized_pane.as_deref().is_some_and(|prev| ws.active_pane_id() == prev);
                !same_room || active_is_prev_max
            };
            let target_max = restore_prev_max.then_some(restore.prev_maximized_pane.as_deref()).flatten();
            self.workspace.update(cx, |ws| {
                ws.set_layout_tab_maximized_pane(&restore.layout_tab_id, target_max);
            });
        }
        self.sync_right_sidebar(window, cx);
        self.return_keyboard_focus_to_panes(window, cx);
        cx.notify();
    }

    fn jump_to_urgent_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let urgent = {
            let ws = self.workspace.read(cx);
            let mut entries = ws.agent_dashboard_entries();
            entries.sort_by_key(|e| {
                if e.needs_attention {
                    0
                } else if e.status == soprano_types::AgentStatus::Error {
                    1
                } else if e.status == soprano_types::AgentStatus::Waiting {
                    2
                } else {
                    3
                }
            });
            entries.into_iter().next()
        };
        if let Some(entry) = urgent {
            self.workspace.update(cx, |ws| ws.focus_agent_card(&entry.pane_id, &entry.tab_id));
        }
        self.exit_zen_mode_if_active(false, window, cx);
        self.shell.update(cx, |shell, cx| {
            shell.set_sidebar_visible(true);
            cx.notify();
        });
        self.return_keyboard_focus_to_panes(window, cx);
    }

    fn open_new_thread_picker(&mut self, caps: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let profile_id = self
            .shell
            .read(cx)
            .last_chat_agent()
            .or_else(|| soprano_launch::ChatLaunch::chat_profiles().first().map(|p| p.id.clone()))
            .unwrap_or_else(|| "claude-code".into());
        let agent_name =
            AgentCatalog::shared().profile(&profile_id).map(|p| p.name).unwrap_or_else(|| profile_id.clone());
        let placeholder = format!("New {agent_name} thread — pick a project or type a path…");
        let workspace = self.workspace.clone();
        let shell = self.shell.clone();

        fn launch_thread_in_dir(
            workspace: &WorkspaceHandle,
            shell: &Entity<Shell>,
            profile_id: &str,
            cwd: &str,
            cx: &mut App,
        ) {
            let as_chat = shell.read(cx).launches_as_chat(profile_id);
            if let Some(target) =
                workspace.update(cx, |ws| ws.open_thread_with_mode(profile_id, cwd, None, as_chat))
            {
                dispatch(shell, Command::LeavePage, cx);
                dispatch(
                    shell,
                    Command::FocusAgentCard { pane_id: target.pane_id, tab_id: target.tab_id },
                    cx,
                );
            }
        }

        self.open_directory_picker(
            placeholder,
            caps,
            move |id, _, _, cx| {
                if id == palette::NEW_WINDOW_CURRENT_ID {
                    let is_remote = {
                        let ws = workspace.read(cx);
                        ws.machine_of_pane(ws.active_pane_id()).is_some()
                    };
                    if is_remote {
                        workspace.update(cx, |ws| ws.create_window(None, None));
                    } else {
                        let home = soprano_platform::paths::home_dir().to_string_lossy().into_owned();
                        launch_thread_in_dir(&workspace, &shell, &profile_id, &home, cx);
                    }
                } else if id == palette::NEW_WINDOW_CHOOSE_ID {
                    let workspace = workspace.clone();
                    let shell = shell.clone();
                    let profile_id = profile_id.clone();
                    let paths = cx.prompt_for_paths(PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: Some("New Thread".into()),
                    });
                    cx.spawn(async move |cx| {
                        if let Ok(Ok(Some(paths))) = paths.await
                            && let Some(path) = paths.first()
                        {
                            let path = soprano_model::file_url::standardized_path(path)
                                .to_string_lossy()
                                .into_owned();
                            cx.update(|cx| {
                                launch_thread_in_dir(&workspace, &shell, &profile_id, &path, cx);
                            });
                        }
                    })
                    .detach();
                } else if let Some(path) = id.strip_prefix(palette::NEW_WINDOW_PATH_PREFIX) {
                    launch_thread_in_dir(&workspace, &shell, &profile_id, path, cx);
                }
            },
            window,
            cx,
        );
    }

    fn handle_quote_in_reply(
        &mut self,
        target: &TerminalTarget,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent_target = {
            let ws = self.workspace.read(cx);
            ws.layout_tab_id_of_pane(&target.pane_id).and_then(|lt| ws.primary_agent_in_room(lt))
        };
        let Some(agent_target) = agent_target else {
            self.toast(ToastLevel::Info, "No agent thread in this room to quote into.", cx);
            return;
        };
        let is_chat = self
            .workspace
            .read(cx)
            .tab(&agent_target.pane_id, &agent_target.tab_id)
            .is_some_and(|t| t.is_chat());
        if !is_chat {
            // Verify CLI agent isn't stopped before mutating focus or clearing selection.
            let is_stopped = self
                .workspace
                .read(cx)
                .agent(&agent_target.pane_id, &agent_target.tab_id)
                .is_some_and(|a| a.status == soprano_types::AgentStatus::Stopped);
            if is_stopped {
                self.toast(
                    ToastLevel::Warning,
                    "The agent in this room is stopped — restart it to quote into it.",
                    cx,
                );
                return;
            }
        }
        if self.zen_terminal.is_some() {
            self.exit_zen_mode_if_active(false, window, cx);
        }
        let delivered = if is_chat {
            self.workspace.update(cx, |ws| {
                ws.focus_agent_card(&agent_target.pane_id, &agent_target.tab_id);
                ws.set_room_maximized_pane(Some(&agent_target.pane_id));
            });
            self.content.update(cx, |host, cx| host.quote_in_chat(&agent_target, text, window, cx))
        } else {
            self.workspace.update(cx, |ws| ws.focus_agent_card(&agent_target.pane_id, &agent_target.tab_id));
            let ok = self
                .content
                .update(cx, |host, cx| host.paste_command_into_terminal(&agent_target, text, window, cx));
            if ok {
                self.sync_keyboard_focus(window, cx);
            }
            ok
        };
        if delivered {
            self.content.update(cx, |host, cx| host.clear_terminal_selection(target, cx));
        } else {
            self.toast(ToastLevel::Warning, "Could not deliver quote to the room's agent.", cx);
        }
    }

    fn handle_paste_into_terminal(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let alt_screen_targets: HashSet<TerminalTarget> = {
            let ws = self.workspace.read(cx);
            let content = self.content.read(cx);
            ws.layout()
                .map(|layout| {
                    layout
                        .ordered_leaf_ids()
                        .into_iter()
                        .flat_map(|pane_id| {
                            ws.pane(&pane_id)
                                .map(|pane| {
                                    pane.tabs
                                        .iter()
                                        .filter(|tab| {
                                            tab.pane_type == soprano_model::PaneType::Terminal
                                                && tab.agent.is_none()
                                        })
                                        .map(|tab| TerminalTarget::new(&pane.id, &tab.id))
                                        .collect::<Vec<_>>()
                                })
                                .unwrap_or_default()
                        })
                        .filter(|target| content.is_terminal_alt_screen(target, cx))
                        .collect()
                })
                .unwrap_or_default()
        };
        let Some((target, _created)) = self.workspace.update(cx, |ws| {
            ws.ensure_idle_room_terminal_for_paste_where(|t| alt_screen_targets.contains(t))
        }) else {
            self.toast(
                ToastLevel::Warning,
                "Could not open an idle terminal (room is at the 20-pane limit).",
                cx,
            );
            return;
        };
        self.content.update(cx, |host, cx| {
            host.paste_command_into_terminal(&target, text, window, cx);
        });
        self.return_keyboard_focus_to_panes(window, cx);
    }

    fn present_clipboard_prompt(
        &mut self,
        prompt: ClipboardConfirmationPrompt,
        completion: Box<dyn FnOnce(ClipboardConfirmationDecision)>,
        dismissed: Rc<RefCell<bool>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *dismissed.borrow() {
            completion(ClipboardConfirmationDecision::Dismissed);
            return;
        }
        let message = format!("{}\n\n{}", prompt.message(), prompt.content);
        let content = DialogContent::new(
            prompt.title(),
            message,
            vec![
                DialogButton::new(prompt.deny_button_title()),
                DialogButton::new(prompt.allow_button_title()).primary(),
            ],
        );
        self.present_dialog(
            content,
            move |result, _, _| {
                completion(match result.index {
                    Some(1) => ClipboardConfirmationDecision::Allow,
                    Some(_) => ClipboardConfirmationDecision::Deny,
                    None => ClipboardConfirmationDecision::Dismissed,
                })
            },
            window,
            cx,
        );
    }

    fn banner_clicked(&mut self, click: BannerClick, window: &mut Window, cx: &mut Context<Self>) {
        cx.activate(true);
        match click {
            BannerClick::Tab(target) => self.show_tab(&target, false, window, cx),
        }
    }

    /// Shows `target`'s tab to the person who asked for it from outside the panes (the Agents
    /// window's Open, a banner): this window comes in front of the Agents window, whatever
    /// covers the panes (a page, Settings) closes, and the tab gets the keyboard even when the
    /// file explorer had it.
    fn show_tab(
        &mut self,
        target: &TerminalTarget,
        reveal_in_sidebar: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings = None;
        self.close_page(false, window, cx);
        self.workspace.update(cx, |ws| ws.focus_tab(&target.pane_id, &target.tab_id, reveal_in_sidebar));
        window.activate_window();
        self.return_keyboard_focus_to_panes(window, cx);
        cx.notify();
    }

    // MARK: - Settings, theme, window

    fn config_changed(&mut self, snapshot: ConfigSnapshot, window: &mut Window, cx: &mut Context<Self>) {
        let settings = snapshot.resolved.settings.clone();
        let keybindings = snapshot.resolved.keybindings.clone();
        SopranoTheme::update_settings(&settings.theme_id, theme_appearance(settings.appearance), cx);
        SopranoTheme::set_chat_full_width(settings.chat_ui.width.is_full(), cx);
        window_chrome::apply_window_bar(window, settings.hide_window_bar);
        self.resolver.apply_config(keybindings.clone());
        menus::install(&keybindings, cx);
        self.workspace.update(cx, |ws| ws.reload_agent_profiles());
        let is_dev = soprano_platform::AppIdentity::current().is_dev();
        self.services.mobile.apply_config(settings.mobile.enabled, settings.mobile.effective_port(is_dev));
        let setup = settings
            .shared_agent_setup
            .then(|| soprano_launch::setup::AgentSetup::beside(self.services.config.file_path()));
        self.content.update(cx, |host, _| host.set_agent_setup(setup));
        let editor_vim_mode = settings.editor_vim_mode;
        self.content.update(cx, |host, cx| host.set_editor_vim_mode(editor_vim_mode, cx));
        let project_roots = settings.project_directories.clone();
        self.shell.update(cx, |shell, cx| {
            shell.settings = settings;
            shell.keybindings = keybindings;
            shell.machines = snapshot.resolved.machines.clone();
            cx.notify();
        });
        if !project_roots.is_empty() {
            cx.background_spawn(async move {
                let _ = palette::refresh_projects(&project_roots);
            })
            .detach();
        }
        let surface_shortcuts = right_sidebar_shortcuts(self.shell.read(cx));
        self.right_sidebar.update(cx, |sidebar, cx| sidebar.set_shortcuts(surface_shortcuts, cx));
        if let Some((view, _)) = &self.settings {
            view.update(cx, |view, cx| view.reload(window, cx));
        }
        self.apply_resolver_changes(window, cx);
        self.on_mobile_state_changed(cx);
    }

    fn publish_mobile_snapshot(&mut self, cx: &mut Context<Self>) {
        if !self.services.mobile.is_enabled() || self.services.mobile.connected_clients() == 0 {
            return;
        }
        let snapshot = crate::mobile::with_status_clock(cx, |clock, cx| {
            crate::mobile::build_snapshot(
                self.workspace.read(cx),
                self.content.read(cx),
                &self.services,
                cx.soprano_theme(),
                clock,
                cx,
            )
        });
        self.services.mobile.publish_snapshot(snapshot);
    }

    /// Runs the 1 Hz notification upkeep timer only while duplicate fingerprints are expiring or
    /// a plain terminal tab has a hook-owner process id to monitor.
    fn sync_notification_tick(&mut self, cx: &mut Context<Self>) {
        if !self.notifications.borrow().needs_tick(self.workspace.read(cx)) {
            self.notification_tick_task = None;
            return;
        }
        if self.notification_tick_task.is_some() {
            return;
        }
        self.notification_tick_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(NOTIFICATION_TICK).await;
                let keep_going = this.update(cx, |this, cx| {
                    let notifications = this.notifications.clone();
                    this.workspace.update(cx, |ws| notifications.borrow_mut().tick(Instant::now(), ws));
                    let needed = this.notifications.borrow().needs_tick(this.workspace.read(cx));
                    if !needed {
                        this.notification_tick_task = None;
                    }
                    needed
                });
                if !matches!(keep_going, Ok(true)) {
                    break;
                }
            }
        }));
    }

    /// Starts or stops the 1 Hz mobile sync loop when Mobile Access or client count changes,
    /// publishing a fresh snapshot immediately as soon as the first phone connects.
    fn on_mobile_state_changed(&mut self, cx: &mut Context<Self>) {
        if !self.services.mobile.is_enabled() || self.services.mobile.connected_clients() == 0 {
            self.mobile_tick_task = None;
            self.mobile_bridge.release();
            return;
        }
        self.publish_mobile_snapshot(cx);
        if self.mobile_tick_task.is_none() {
            self.mobile_tick_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let Ok(keep_going) = this.update(cx, |this, cx| this.tick_mobile(cx)) else {
                        break;
                    };
                    if !keep_going {
                        break;
                    }
                }
            }));
        }
    }

    /// Every second while a phone is connected: keeps its inbox and the threads it shows
    /// current. Returns false once mobile is disabled or no clients remain.
    fn tick_mobile(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.services.mobile.is_enabled() || self.services.mobile.connected_clients() == 0 {
            self.mobile_tick_task = None;
            self.mobile_bridge.release();
            return false;
        }
        self.publish_mobile_snapshot(cx);
        crate::mobile::with_status_clock(cx, |clock, cx| {
            self.mobile_bridge.tick(
                self.workspace.read(cx),
                self.content.read(cx),
                &self.services,
                clock,
                cx,
            );
        });
        true
    }

    fn theme_changed(&mut self, cx: &mut Context<Self>) {
        let theme = cx.soprano_theme();
        let palette = terminal_theme(theme.theme());
        self.content.update(cx, |content, cx| content.set_terminal_theme(palette, cx));
        self.publish_mobile_snapshot(cx);
        cx.notify();
    }

    fn window_activation_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let notifications = self.notifications.clone();
        if window.is_window_active() {
            self.workspace.update(cx, |ws| notifications.borrow_mut().app_did_become_active(ws));
        } else {
            notifications.borrow_mut().app_did_resign_active();
            self.resolver.app_resigned_active();
            self.apply_resolver_changes(window, cx);
        }
    }

    /// Saves the frame once moving or resizing has paused for [`FRAME_SAVE_DELAY`]: writing
    /// state.json on every bounds event would stutter a live resize. Close and quit save at once.
    fn schedule_frame_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.frame_save = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(FRAME_SAVE_DELAY).await;
            this.update_in(cx, |this, window, cx| this.save_window_frame(window, cx)).ok();
        }));
    }

    pub fn save_window_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.frame_save = None;
        if window.is_fullscreen() {
            return;
        }
        let frame = window_chrome::current_frame(window);
        sizing::save_frame(&self.services.state, frame);
        let _ = cx;
    }

    /// Writes the window frame and, with `restoreLastSession`, the workspace (quit and close).
    /// Transient Zen maximization is never persisted on quit.
    pub fn save_last_workspace_if_needed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save_window_frame(window, cx);
        if !self.shell.read(cx).settings.restore_last_session {
            return;
        }
        if self.zen_terminal.is_some() {
            self.exit_zen_mode_if_active(true, window, cx);
        }
        let snapshot = self.workspace.read(cx).snapshot_workspace();
        soprano_model::WorkspaceSession::save_last(&snapshot, &self.services.state);
    }

    // MARK: - Keyboard

    /// What has the keyboard, for chords a content view keeps (`keybindingFocusedContent`).
    fn focused_content(&self, window: &Window, cx: &App) -> FocusedContent {
        self.content.read(cx).focused_content(window, cx)
    }

    fn keys_captured(&self, window: &Window, cx: &App) -> bool {
        self.picker.is_some()
            || self.dialog.is_some()
            || self.sidebar.read(cx).contains_focus(window, cx)
            || self
                .settings
                .as_ref()
                .is_some_and(|(view, _)| view.read(cx).captures_keys() || view.read(cx).is_confirming())
            // A chat's model picker and menus keep their keys (⌘1–⌘9 pick a model there).
            || self.content.read(cx).active_chat(cx).is_some_and(|chat| {
                let chat = chat.read(cx);
                chat.captures_keys(cx) && chat.contains_focused(window, cx)
            })
    }

    /// The app-level binding `keystroke` triggers inside the Agents window (the dashboard toggle
    /// and chat zoom), read against the bindings alone so the main window's prefix and pane-hint
    /// state stays untouched.
    fn agents_window_binding(&self, keystroke: &gpui::Keystroke) -> Option<String> {
        let modifiers = &keystroke.modifiers;
        if !(modifiers.platform || modifiers.control || modifiers.alt) {
            return None;
        }
        let mut resolver = KeybindingResolver::new(self.resolver.config().clone(), self.resolver.platform());
        let outcome =
            resolver.handle(&crate::keyboard::key_event(keystroke), &KeyContext::new(Instant::now()));
        match outcome {
            KeyOutcome::Action(id) | KeyOutcome::MenuAction(id)
                if matches!(id.as_str(), "agent-dashboard" | "zoom-in" | "zoom-out" | "zoom-reset") =>
            {
                Some(id)
            }
            _ => None,
        }
    }

    fn intercept_key(&mut self, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<Self>) {
        if window.window_handle().window_id() != self.window_id {
            // Keys typed in the Agents window are its own; only the dashboard toggle and chat
            // zoom chords are handled here.
            if let Some(binding_id) = self.agents_window_binding(&event.keystroke) {
                cx.stop_propagation();
                match binding_id.as_str() {
                    "agent-dashboard" => self.toggle_agents_window(window, cx),
                    "zoom-in" => SopranoTheme::change_chat_zoom(1, cx),
                    "zoom-out" => SopranoTheme::change_chat_zoom(-1, cx),
                    "zoom-reset" => SopranoTheme::reset_chat_zoom(cx),
                    _ => {}
                }
            }
            return;
        }
        if self.dialog.is_some() && !soprano_ui::dialog::dialog_passes_chord_to_app(&event.keystroke) {
            // The dialog takes every key except the app's own editing chords.
            return;
        }
        let key = crate::keyboard::key_event(&event.keystroke);
        let active_target = {
            let ws = self.workspace.read(cx);
            let pane = ws.active_pane_id();
            ws.pane(pane)
                .and_then(|p| p.active_tab())
                .map(|tab| soprano_types::TerminalTarget::new(pane, &tab.id))
        };
        let context = KeyContext {
            focused_content: self.focused_content(window, cx),
            keys_captured: self.keys_captured(window, cx),
            active_target,
            claims: &self.claims,
            now: Instant::now(),
        };
        let outcome = self.resolver.handle(&key, &context);
        match outcome {
            KeyOutcome::PassThrough | KeyOutcome::LiteralPrefix => {}
            KeyOutcome::Consumed | KeyOutcome::EnterPrefix => cx.stop_propagation(),
            KeyOutcome::Action(id) | KeyOutcome::MenuAction(id) => {
                cx.stop_propagation();
                self.run_binding(&id, window, cx);
            }
        }
        self.apply_resolver_changes(window, cx);
    }

    pub fn modifiers_changed(
        &mut self,
        modifiers: &gpui::Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.resolver.modifiers_changed(crate::keyboard::modifiers(modifiers));
        self.apply_resolver_changes(window, cx);
    }

    /// Shows what the resolver changed and re-arms its timer.
    fn apply_resolver_changes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let changes = self.resolver.drain_changes();
        if !changes.is_empty() {
            let mode = self.resolver.display_state();
            self.shell.update(cx, |shell, cx| {
                for change in changes {
                    match change {
                        ResolverChange::State(_) => shell.keybinding_mode = mode,
                        ResolverChange::ControlKeyHeld(held) => shell.control_held = held,
                    }
                }
                cx.notify();
            });
        }
        self.resolver_timer = self.resolver.next_deadline().map(|deadline| {
            let delay = crate::keyboard::delay_until(deadline, Instant::now());
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                this.update_in(cx, |this, window, cx| {
                    if this.resolver.tick(Instant::now()) {
                        this.apply_resolver_changes(window, cx);
                    }
                })
                .ok();
            })
        });
    }

    // MARK: - Focus

    /// Keeps the keyboard on the active pane's content (`syncKeyboardFocus`): unless a page,
    /// overlay or another live view (the right sidebar, Settings) has it.
    pub fn sync_keyboard_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.shell.read(cx).page.is_some()
            || self.picker.is_some()
            || self.dialog.is_some()
            || self.settings.is_some()
        {
            return;
        }
        let content = self.content.read(cx);
        let focused_elsewhere = window.focused(cx).is_some()
            && !content.owns_focus(window, cx)
            && !self.focus.is_focused(window)
            && !self.shell.read(cx).popup.is_some();
        if focused_elsewhere
            && (self.right_sidebar.read(cx).contains_focus(window, cx)
                || self.sidebar.read(cx).contains_focus(window, cx))
        {
            return;
        }
        let pane_id = self.workspace.read(cx).active_pane_id().to_owned();
        let active = content.active_content(&pane_id, cx);
        let Some(handle) = active.and_then(|c| c.focus_handle(cx)) else {
            if window.focused(cx).is_none() {
                window.focus(&self.focus, cx);
            }
            return;
        };
        // A working agent changes the workspace several times a second: the keyboard stays
        // where it is inside the content (a chat's model picker, its conversation).
        if !active.is_some_and(|content| content.contains_focused(window, cx)) {
            match content.active_content(&pane_id, cx) {
                Some(PaneContent::Browser(browser)) => {
                    let browser = browser.clone();
                    browser.update(cx, |browser, cx| browser.focus_preferred_control(window, cx));
                }
                _ => window.focus(&handle, cx),
            }
        }
    }

    fn return_keyboard_focus_to_panes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.sync_keyboard_focus(window, cx);
    }

    // MARK: - IPC

    fn handle_request(&mut self, incoming: Incoming, window: &mut Window, cx: &mut Context<Self>) {
        let Incoming { request, reply } = incoming;
        let respond = move |response: Response| {
            if let Some(reply) = reply
                && let Err(error) = reply.send(&response)
            {
                tracing::warn!("cannot answer the CLI: {error}");
            }
        };
        match request {
            Request::AgentEvent(event) => {
                let notifications = self.notifications.clone();
                self.workspace.update(cx, |ws| notifications.borrow_mut().handle_agent_event(ws, event));
                self.sync_notification_tick(cx);
                respond_none(respond);
            }
            Request::NavigatePane { pane_id, tab_id, direction } => {
                self.workspace.update(cx, |ws| crate::ipc::navigate_pane(ws, &pane_id, &tab_id, direction));
                respond_none(respond);
            }
            Request::NavigationPassthrough { pane_id, tab_id, mode, source } => {
                let target = soprano_types::TerminalTarget::new(pane_id, tab_id);
                match mode {
                    PassthroughMode::Enable => self.claims.enable(&source, &target),
                    PassthroughMode::Disable => self.claims.disable(&source, &target),
                }
                respond_none(respond);
            }
            Request::OpenMarkdown { path, opens_new_pane, caller_pane_id, caller_tab_id } => {
                let response = self.workspace.update(cx, |ws| {
                    crate::ipc::open_markdown(
                        ws,
                        &path,
                        opens_new_pane,
                        caller_pane_id.as_deref(),
                        caller_tab_id.as_deref(),
                    )
                });
                respond(response);
            }
            #[cfg(feature = "visual-snapshot")]
            Request::DebugSnapshot { path, agents } => {
                let target: Option<gpui::AnyWindowHandle> =
                    if agents { self.open_agents().map(Into::into) } else { Some(window.window_handle()) };
                let Some(target) = target else {
                    return respond(Response::failure("The Agents window is not open."));
                };
                if !agents {
                    self.content.update(cx, |host, cx| host.prepare_snapshot(window, cx));
                }
                // Drawing renders this view, so it waits until this update is over.
                cx.defer(move |cx| {
                    let written =
                        target.update(cx, |_, window, cx| crate::snapshot::write_png(window, &path, cx));
                    respond(match written {
                        Ok(Ok(())) => Response::success(path.to_string_lossy().into_owned()),
                        Ok(Err(error)) | Err(error) => Response::failure(format!("{error:#}")),
                    });
                });
            }
            #[cfg(feature = "visual-snapshot")]
            Request::DebugInput { input, agents: false } => {
                crate::debug_input::perform(input, window, cx, respond)
            }
            #[cfg(feature = "visual-snapshot")]
            Request::DebugInput { input, agents: true } => match self.open_agents() {
                Some(agents) => {
                    let _ = agents
                        .update(cx, |_, window, cx| crate::debug_input::perform(input, window, cx, respond));
                }
                None => respond(Response::failure("The Agents window is not open.")),
            },
            Request::OpenOnMachine { pane_id, tab_id, machine } => {
                let machines = &self.shell.read(cx).machines;
                if !machines.iter().any(|known| known.name == machine) {
                    let known: Vec<&str> = machines.iter().map(|m| m.name.as_str()).collect();
                    let message = if known.is_empty() {
                        format!(
                            "No machine named {machine}. Add it with: soprano machine add {machine} <user@host>"
                        )
                    } else {
                        format!("No machine named {machine}. Machines: {}.", known.join(", "))
                    };
                    return respond(Response::failure(message));
                }
                let moved =
                    self.workspace.update(cx, |ws| ws.move_tab_to_machine(&pane_id, &tab_id, &machine));
                respond(if moved {
                    Response::success(format!("Connecting to {machine}…"))
                } else {
                    Response::failure("Only a terminal tab can continue on a machine.")
                });
            }
            Request::OpenChat { pane_id, tab_id, profile_id, cwd } => {
                let resolved_profile = match profile_id.as_deref() {
                    Some(requested) => match Shell::resolve_chat_agent_name(requested) {
                        Some(id) => id,
                        None => {
                            let known: Vec<String> = soprano_launch::ChatLaunch::chat_profiles()
                                .into_iter()
                                .map(|p| p.id)
                                .collect();
                            return respond(Response::failure(format!(
                                "No chat agent named {requested}. Available: {}.",
                                known.join(", ")
                            )));
                        }
                    },
                    None => match self.default_open_chat_profile(cx) {
                        Some(id) => id,
                        None => return respond(Response::failure("No chat-capable agent is available.")),
                    },
                };
                let tab_info = self
                    .workspace
                    .read(cx)
                    .tab(&pane_id, &tab_id)
                    .map(|tab| (tab.pane_type, tab.remote.is_some()));
                let opened = self.workspace.update(cx, |ws| {
                    ws.open_typed_agent_as_chat(&pane_id, &tab_id, &resolved_profile, cwd.as_deref())
                });
                if opened {
                    self.shell.read(cx).record_last_chat_agent(&resolved_profile);
                    let name = AgentCatalog::shared()
                        .profile(&resolved_profile)
                        .map(|p| p.name)
                        .unwrap_or_else(|| resolved_profile.clone());
                    respond(Response::success(format!("Opening {name}…")))
                } else {
                    let reason = match tab_info {
                        Some((_, true)) => "Chat UI is only available in local terminals.",
                        Some((soprano_model::PaneType::Terminal, false)) => {
                            "Cannot open Chat UI in this terminal."
                        }
                        _ => "soprano chat works in a local terminal tab.",
                    };
                    respond(Response::failure(reason))
                }
            }
            Request::Orchestrator {
                action,
                arguments_json,
                parent_pane_id,
                parent_tab_id,
                parent_cwd,
                parent_profile_id,
            } => {
                let resolved_cwd = parent_cwd.or_else(|| {
                    let ws = self.workspace.read(cx);
                    match (parent_pane_id.as_deref(), parent_tab_id.as_deref()) {
                        (Some(pane), Some(tab)) => {
                            ws.tab(pane, tab).and_then(|t| t.effective_working_directory())
                        }
                        _ => None,
                    }
                });
                let available = self.content.read(cx).available_chat_agents_snapshot(cx);
                let content = self.content.clone();
                let reply = self.services.orchestrator.update(cx, |orch, cx| {
                    orch.handle_ipc(
                        &action,
                        &arguments_json,
                        parent_pane_id,
                        parent_tab_id,
                        resolved_cwd,
                        parent_profile_id,
                        &available,
                        |profile, cwd, cx| content.read(cx).chat_launch(profile, cwd),
                        cx,
                    )
                });
                match reply {
                    crate::orchestrator::OrchestratorIpcReply::Ready(response) => respond(response),
                    crate::orchestrator::OrchestratorIpcReply::Pending(task) => {
                        cx.spawn(async move |_, _| {
                            respond(task.await);
                        })
                        .detach();
                    }
                }
            }
            Request::Browser { command, arguments, target_pane_id, .. } => {
                if soprano_browser::is_open_command(&command) {
                    let response = self.workspace.update(cx, |ws| crate::ipc::open_browser(ws, &arguments));
                    respond(response);
                    return;
                }
                let target =
                    match crate::ipc::browser_target(self.workspace.read(cx), target_pane_id.as_deref()) {
                        Ok(target) => target,
                        Err(message) => return respond(Response::failure(message)),
                    };
                self.workspace.update(cx, |ws| ws.focus_tab(&target.pane_id, &target.tab_id, false));
                // The tab's view exists once the layout has synced (next turn).
                cx.defer_in(window, move |_, window, cx| {
                    let Some(view) = soprano_browser::BrowserRegistry::view(&target, cx) else {
                        return respond(Response::failure(soprano_browser::unavailable_message(&target)));
                    };
                    let task =
                        view.update(cx, |view, cx| view.perform_automation(&command, &arguments, window, cx));
                    cx.spawn(async move |_, _| {
                        respond(match task.await {
                            Ok(output) => Response::success(output),
                            Err(error) => Response::failure(error),
                        })
                    })
                    .detach();
                });
            }
        }
    }

    /// Keeps the main window's Right Sidebar Subagents drawer synced to the active tab (both
    /// terminal-mode agents and Chat UI tabs). Skips syncing while the drawer is closed.
    fn sync_main_subagent_drawer(&mut self, cx: &mut Context<Self>) {
        let drawer_open = {
            let sidebar = self.right_sidebar.read(cx);
            sidebar.is_open() && sidebar.active_tab() == Some(soprano_explorer::RightSidebarTab::Subagents)
        };
        if self.subagent_drawer.read(cx).is_open() != drawer_open {
            self.subagent_drawer.update(cx, |drawer, _| drawer.set_open(drawer_open));
        }
        if !drawer_open {
            return;
        }
        let active_tab = {
            let ws = self.workspace.read(cx);
            ws.pane(ws.active_pane_id()).and_then(|pane| pane.active_tab()).map(|tab| tab.id.clone())
        };
        if active_tab != self.drawer_parent_tab {
            self.drawer_parent_tab = active_tab.clone();
            self.subagent_drawer.update(cx, |drawer, cx| drawer.reset_for_parent(cx));
        }
        let available = self.content.read(cx).available_chat_agents_snapshot(cx);
        let subagents = active_tab
            .as_deref()
            .map(|tab_id| {
                self.services.subagents.read(cx).subagents(tab_id, std::time::SystemTime::now(), cx)
            })
            .unwrap_or_default();
        let open_id = self.subagent_drawer.read(cx).active_detail_id().map(str::to_owned);
        let native_timeline = match (active_tab.as_deref(), open_id.as_deref()) {
            (Some(tab), Some(sub)) => self.services.subagents.read(cx).timeline(tab, sub),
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

    fn main_subagent_drawer_event(
        &mut self,
        event: &SubagentDrawerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = {
            let ws = self.workspace.read(cx);
            let pane_id = ws.active_pane_id().to_owned();
            ws.pane(&pane_id)
                .and_then(|p| p.active_tab())
                .map(|t| (pane_id, t.id.clone(), t.effective_working_directory()))
        };
        match event {
            SubagentDrawerEvent::OpenRequested(id) => {
                let live = {
                    let orch = self.services.orchestrator.read(cx);
                    orch.session(id).zip(orch.source(id))
                };
                let native = active
                    .as_ref()
                    .and_then(|(_, tab_id, _)| self.services.subagents.read(cx).timeline(tab_id, id));
                self.subagent_drawer.update(cx, |drawer, cx| {
                    drawer.open_subagent(id, live, native, window, cx);
                });
                if let Some((_, tab_id, _)) = active {
                    self.services.subagents.read(cx).pin(&tab_id, Some(id));
                }
            }
            SubagentDrawerEvent::InspectChanged(sub_id) => {
                if let Some((_, tab_id, _)) = active {
                    self.services.subagents.read(cx).pin(&tab_id, sub_id.as_deref());
                }
            }
            SubagentDrawerEvent::Delegate { provider, model, thinking, title, task, worktree } => {
                let Some((pane_id, tab_id, parent_cwd)) = active else {
                    self.subagent_drawer.update(cx, |drawer, cx| {
                        drawer.set_delegate_error("No active tab to attach this subagent to.".into(), cx)
                    });
                    return;
                };
                let Some(profile_id) = crate::orchestrator::Orchestrator::resolve_profile_id(provider) else {
                    self.subagent_drawer.update(cx, |drawer, cx| {
                        drawer.set_delegate_error(format!("Unsupported provider {provider}."), cx)
                    });
                    return;
                };
                let Some(profile) = AgentCatalog::shared().profile(&profile_id) else {
                    self.subagent_drawer.update(cx, |drawer, cx| {
                        drawer.set_delegate_error(format!("Unknown agent profile {profile_id}."), cx)
                    });
                    return;
                };
                let available = self.content.read(cx).available_chat_agents_snapshot(cx);
                let Some(launch) = self.content.read(cx).chat_launch(&profile, parent_cwd.as_deref()) else {
                    self.subagent_drawer.update(cx, |drawer, cx| {
                        drawer.set_delegate_error(
                            format!("Could not prepare chat launch for {}.", profile.name),
                            cx,
                        )
                    });
                    return;
                };
                let opening = crate::orchestrator::Orchestrator::resolve_opening_options(
                    &available,
                    &profile_id,
                    model.as_deref(),
                    thinking.as_deref(),
                );
                let req = crate::orchestrator::DelegateRequest {
                    parent_pane_id: Some(pane_id),
                    parent_tab_id: tab_id,
                    task: task.clone(),
                    title: title.clone(),
                    role: None,
                    profile_id,
                    model: model.clone(),
                    thinking: thinking.clone(),
                    isolation: if *worktree {
                        crate::orchestrator::IsolationMode::Worktree
                    } else {
                        crate::orchestrator::IsolationMode::Shared
                    },
                    notify_parent_on_complete: false,
                };
                let delegate_task =
                    self.services.orchestrator.update(cx, |orch, cx| orch.delegate(req, launch, opening, cx));
                cx.spawn_in(window, async move |this, cx| {
                    let result = delegate_task.await;
                    let _ = this.update_in(cx, |this, window, cx| match result {
                        Ok(task_id) => {
                            let live = {
                                let orch = this.services.orchestrator.read(cx);
                                orch.session(&task_id).zip(orch.source(&task_id))
                            };
                            this.sync_main_subagent_drawer(cx);
                            this.subagent_drawer.update(cx, |drawer, cx| {
                                drawer.delegate_succeeded(&task_id, live, window, cx);
                            });
                        }
                        Err(err) => {
                            this.subagent_drawer.update(cx, |drawer, cx| drawer.set_delegate_error(err, cx));
                        }
                    });
                })
                .detach();
            }
            SubagentDrawerEvent::SendFollowUp { task_id, message } => {
                if let Err(err) = self
                    .services
                    .orchestrator
                    .update(cx, |orch, cx| orch.send_follow_up(task_id, message, false, cx))
                {
                    self.toast(ToastLevel::Error, err, cx);
                }
            }
            SubagentDrawerEvent::Cancel { task_id } => {
                if let Err(err) = self.services.orchestrator.update(cx, |orch, cx| orch.cancel(task_id, cx)) {
                    self.toast(ToastLevel::Error, err, cx);
                }
            }
            SubagentDrawerEvent::CloseDrawer => {
                self.right_sidebar.update(cx, |sidebar, cx| sidebar.set_open(false, window, cx));
                self.after_right_sidebar_toggle(window, cx);
            }
        }
    }

    fn orchestrator_event(
        &mut self,
        event: &crate::orchestrator::OrchestratorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            crate::orchestrator::OrchestratorEvent::TaskCompleted {
                parent_pane_id,
                parent_tab_id,
                task_id,
                title,
                state,
                duration_secs,
                summary,
                error,
            } => {
                let target = parent_pane_id
                    .as_deref()
                    .map(|pane_id| TerminalTarget::new(pane_id, parent_tab_id))
                    .or_else(|| {
                        let ws = self.workspace.read(cx);
                        ws.panes().values().find_map(|pane| {
                            pane.tabs
                                .iter()
                                .any(|tab| tab.id == *parent_tab_id)
                                .then(|| TerminalTarget::new(&pane.id, parent_tab_id))
                        })
                    });
                let message = crate::orchestrator::Orchestrator::format_completion_notification(
                    task_id,
                    title,
                    *state,
                    *duration_secs,
                    summary.as_deref(),
                    error.as_deref(),
                );
                if let Some(target) = target {
                    let delivered = self
                        .content
                        .update(cx, |content, cx| content.reply_to_agent(&message, &target, window, cx));
                    if !delivered {
                        let level = if *state == soprano_types::SubagentState::Failed {
                            ToastLevel::Error
                        } else {
                            ToastLevel::Success
                        };
                        self.toast(level, format!("Subagent finished: {title}"), cx);
                    }
                }
            }
        }
    }

    // MARK: - Toasts

    /// The agent bare `soprano` opens in a terminal: the last-used chat agent when installed (or
    /// when no installed subset is known), else the first installed chat agent, else the first
    /// chat-capable profile in the catalog.
    fn default_open_chat_profile(&self, cx: &App) -> Option<String> {
        let installed = self.content.read(cx).installed_chat_agents();
        if let Some(last) = self.shell.read(cx).last_chat_agent()
            && (installed.is_empty() || installed.iter().any(|id| id == &last))
        {
            return Some(last);
        }
        installed
            .into_iter()
            .next()
            .or_else(|| soprano_launch::ChatLaunch::chat_profiles().into_iter().next().map(|p| p.id))
    }

    fn toast(&mut self, level: ToastLevel, title: impl Into<SharedString>, cx: &mut Context<Self>) {
        let toast = Toast::new(level, title);
        self.toasts.update(cx, |toasts, cx| {
            toasts.push(toast, cx);
        });
    }

    // MARK: - Rendering

    fn render_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.soprano_theme();
        let shell = self.shell.read(cx);
        let width = theme.z(shell.sidebar_width);
        let highlighted = self.sidebar_resize_highlighted || self.sidebar_drag.is_some();
        let border = if highlighted { theme.input } else { theme.border };
        let handle_color = if highlighted { theme.input } else { gpui::transparent_black() };
        let handle_width = theme.z(SIDEBAR_HANDLE_WIDTH);
        let dragging = self.sidebar_drag.is_some();
        let entity = cx.entity().downgrade();
        let _ = window;
        div()
            .relative()
            .flex_none()
            .h_full()
            .w(width)
            .flex()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .bg(theme.chrome)
                    .child(self.sidebar.clone().cached(fill_style())),
            )
            .child(div().w(px(1.)).h_full().flex_none().bg(border))
            .child(
                div()
                    .id("sidebar-resize-handle")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(-handle_width / 2.)
                    .w(handle_width)
                    .cursor_col_resize()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(handle_width / 2.)
                            .w(px(1.))
                            .bg(handle_color),
                    )
                    .tooltip(soprano_ui::tooltip("Drag to resize the sidebar, double-click to reset"))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if this.sidebar_drag.is_none() && this.sidebar_resize_highlighted != *hovered {
                            this.sidebar_resize_highlighted = *hovered;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count >= 2 {
                                this.shell.update(cx, |shell, cx| {
                                    shell.reset_sidebar_width();
                                    cx.notify();
                                });
                                return;
                            }
                            let width = this.shell.read(cx).sidebar_width;
                            this.sidebar_drag = Some((event.position.x, width));
                            cx.notify();
                        }),
                    ),
            )
            .when(dragging, |sidebar| {
                sidebar.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let moved = entity.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                                if phase.bubble() {
                                    moved
                                        .update(cx, |this, cx| {
                                            this.drag_sidebar_to(event.position.x, window, cx)
                                        })
                                        .ok();
                                }
                            });
                            let released = entity.clone();
                            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                if phase.bubble() {
                                    released.update(cx, |this, cx| this.end_sidebar_drag(cx)).ok();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .into_any_element()
    }

    fn drag_sidebar_to(&mut self, x: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start_x, start_width)) = self.sidebar_drag else { return };
        let zoom = cx.soprano_theme().zoom();
        let proposed = start_width + f32::from(x - start_x) / zoom;
        let right = {
            let sidebar = self.right_sidebar.read(cx);
            if sidebar.is_open() { sidebar.width() } else { 0.0 }
        };
        let available = f32::from(window.viewport_size().width) / zoom - right;
        let changed = self.shell.update(cx, |shell, cx| {
            let changed = shell.drag_sidebar_width(proposed, Some(available));
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.sync_right_sidebar(window, cx);
        }
    }

    fn end_sidebar_drag(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_drag.take().is_some() {
            self.shell.read(cx).save_sidebar_width();
            self.sidebar_resize_highlighted = false;
            cx.notify();
        }
    }

    fn render_work(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.soprano_theme();
        let shell = self.shell.read(cx);
        let gap = theme.z(8.0);
        let page = shell.page.clone();
        let zen_mode = shell.zen_mode;
        let header_height = theme.z(if zen_mode { ZEN_BAR_HEIGHT } else { THREAD_HEADER_HEIGHT });
        let status_bar_height = theme.z(STATUS_BAR_HEIGHT);
        let right_open = self.right_sidebar.read(cx).is_open();
        let right_sidebar_width = theme.z(self.right_sidebar.read(cx).width());
        let is_single_pane = {
            let ws = self.workspace.read(cx);
            let effective_single =
                ws.maximized_pane_id().is_some() || ws.layout().is_some_and(|l| l.leaf_count() <= 1);
            let single_tab = ws.pane(ws.active_pane_id()).is_none_or(|p| p.tabs.len() <= 1);
            effective_single && single_tab
        };
        let flush_canvas = is_single_pane && !right_open;
        let body: AnyElement = match page {
            Some(Page::Statistics) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(crate::views::tab_rows::page_top_row(&self.shell, window, cx))
                .child(self.render_page(&Page::Statistics, cx))
                .into_any_element(),
            Some(page @ Page::SettledThread(_)) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.render_page(&page, cx))
                .into_any_element(),
            None => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(self.thread_header.clone().cached(fixed_height_row_style(header_height)))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .when(!flush_canvas, |body| body.p(gap).gap(gap))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .h_full()
                                .child(self.split_tree.clone().cached(fill_style())),
                        )
                        .when(right_open, |body| {
                            body.child(
                                self.right_sidebar
                                    .clone()
                                    .cached(fixed_width_column_style(right_sidebar_width)),
                            )
                        }),
                )
                .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(body)
            .when(!zen_mode, |work| {
                work.child(self.status_bar.clone().cached(fixed_height_row_style(status_bar_height)))
            })
            .into_any_element()
    }

    fn render_page(&mut self, page: &Page, cx: &mut Context<Self>) -> AnyElement {
        let view: Option<gpui::AnyView> = match page {
            Page::Statistics => self.statistics.as_ref().map(|(board, _)| board.clone().into()),
            Page::SettledThread(_) => self.settled_view.as_ref().map(|view| view.clone().into()),
        };
        let theme = cx.soprano_theme();
        div()
            .flex_1()
            .min_h_0()
            .bg(theme.canvas)
            .children(view.map(|view| view.cached(fill_style())))
            .into_any_element()
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        cx.soprano_theme().apply_to_window(window);
        let theme = cx.soprano_theme().clone();
        let sidebar_visible = self.shell.read(cx).sidebar_visible;
        let sidebar = sidebar_visible.then(|| self.render_sidebar(window, cx));
        let work = self.render_work(window, cx);
        let popup = self.shell.read(cx).popup.clone();
        div()
            .id("soprano-main")
            .key_context("SopranoMain")
            .track_focus(&self.focus)
            .size_full()
            .relative()
            .flex()
            .bg(theme.canvas)
            .text_color(theme.foreground)
            .font_family(soprano_ui::fonts::UI_FONT_FAMILY)
            .text_size(theme.z(soprano_ui::fonts::size::UI))
            .on_modifiers_changed(cx.listener(|this, event: &gpui::ModifiersChangedEvent, window, cx| {
                this.modifiers_changed(&event.modifiers, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::FindWindow, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::CommandPalette, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::OpenProject, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::OpenInSopranoGit, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::OpenMarkdown, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::AgentDashboard, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::Statistics, window, cx| {
                this.menu_action(action, window, cx)
            }))
            .on_action(cx.listener(|this, action: &menus::OpenSettingsFile, window, cx| {
                this.menu_action(action, window, cx)
            }))
            // The Edit menu's Copy, Paste and Select All act on the terminal that has the
            // keyboard; anywhere else they go on to Root, which copies the window's text
            // selection (a chat's conversation, the Markdown reader).
            .on_action(cx.listener(|this, _: &gpui_component::input::Copy, window, cx| {
                match this.focused_terminal(window, cx) {
                    Some(terminal) => {
                        terminal.update(cx, |terminal, cx| terminal.copy_selection(cx));
                    }
                    None => cx.propagate(),
                }
            }))
            .on_action(cx.listener(|this, _: &gpui_component::input::Paste, window, cx| {
                match this.focused_terminal(window, cx) {
                    Some(terminal) => terminal.update(cx, |terminal, cx| terminal.paste_from_clipboard(cx)),
                    None => cx.propagate(),
                }
            }))
            .on_action(cx.listener(|this, _: &gpui_component::input::SelectAll, window, cx| {
                match this.focused_terminal(window, cx) {
                    Some(terminal) => terminal.update(cx, |terminal, cx| terminal.select_all(cx)),
                    None => cx.propagate(),
                }
            }))
            .children(sidebar)
            .child(work)
            .when_some(self.settings.as_ref().map(|(v, _)| v.clone()), |root, settings| root.child(settings))
            .when_some(self.picker.as_ref().map(|(v, _)| v.clone()), |root, picker| root.child(picker))
            .when_some(popup, |root, popup| root.child(popup))
            .when_some(self.dialog.clone(), |root, dialog| root.child(dialog))
            .child(self.toasts.clone())
            .children(crate::quit_guard::QuitGuard::hint(cx))
    }
}

impl MainView {
    fn menu_action(&mut self, action: &dyn gpui::Action, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = menus::command_for(action) {
            self.run(command, window, cx);
        }
    }

    /// The active pane's terminal, when it has the keyboard.
    fn focused_terminal(&self, window: &Window, cx: &App) -> Option<Entity<TerminalView>> {
        self.content
            .read(cx)
            .active_terminal(cx)
            .filter(|terminal| terminal.focus_handle(cx).contains_focused(window, cx))
    }
}

fn respond_none(respond: impl FnOnce(Response)) {
    // One-way requests have no replier; dropping the closure drops nothing to send.
    drop(respond);
}

pub fn theme_appearance(
    preference: soprano_config::AppearancePreference,
) -> soprano_ui::AppearancePreference {
    soprano_ui::AppearancePreference::parse(preference.raw_value())
        .unwrap_or(soprano_ui::AppearancePreference::System)
}

pub fn is_markdown(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_lowercase().as_str(), "md" | "markdown"))
}

fn right_sidebar_shortcuts(shell: &Shell) -> HashMap<soprano_explorer::RightSidebarTab, String> {
    use soprano_explorer::RightSidebarTab;
    [
        (RightSidebarTab::Explorer, "toggle-explorer"),
        (RightSidebarTab::SourceControl, "toggle-source-control"),
        (RightSidebarTab::History, "toggle-session-history"),
        (RightSidebarTab::Subagents, "toggle-subagents"),
    ]
    .into_iter()
    .filter_map(|(tab, id)| {
        let caps = shell.shortcut(&[id]);
        (!caps.is_empty()).then(|| (tab, caps.join(" ")))
    })
    .collect()
}
