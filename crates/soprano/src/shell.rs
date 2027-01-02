//! The window's shell state every chrome view reads (sidebar visibility and width, keybinding
//! mode, held Control, the page covering the workspace, the settings in force) and the one
//! funnel for everything the chrome asks the app to do: [`Command`].
//!
//! Views never run app-level work themselves. They read the [`WorkspaceHandle`] (and may run
//! plain model mutations through it), and for anything else they `dispatch` a [`Command`]; the
//! main view carries it out with the window at hand (dialogs, focus, pages, closes that need
//! confirmation).
//!
//! [`WorkspaceHandle`]: crate::workspace::WorkspaceHandle

use std::time::SystemTime;

use gpui::{AnyView, App, Context, DismissEvent, Entity, EventEmitter, ManagedView, Subscription, Window};
use soprano_config::AppSettings;
use soprano_explorer::SidebarWidthStore;
use soprano_platform::StateStore;
use soprano_types::{KeyBindingConfig, KeybindingState, Machine, TerminalTarget};

/// Persisted visibility of the left sidebar (`MainContentViewController.sidebarVisibleKey`).
pub const SIDEBAR_VISIBLE_KEY: &str = "soprano-sidebar-visible";
/// Persisted profile id of the last chat agent opened or switched to (`soprano` in a terminal
/// opens Chat UI with this agent pre-selected).
pub const LAST_CHAT_AGENT_KEY: &str = "soprano-last-chat-agent";

/// A full-workspace page right of the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    Statistics,
    /// Read-only transcript preview of a settled thread on the Settled shelf (no live process),
    /// with a reply composer that auto-reopens and submits on send.
    SettledThread(String),
}

/// Something to close; the main view asks about unsaved editors first when the model says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CloseTarget {
    Session(String),
    Window(String),
    Pane(String),
    #[allow(dead_code)]
    LayoutTab(String),
    ActiveLayoutTab,
    PaneTab {
        pane_id: String,
        tab_id: String,
    },
    /// A terminal's process is gone (and, with wait-after-command, a key was pressed).
    TerminalClosed {
        pane_id: String,
        tab_id: String,
    },
}

/// Where a chosen Markdown file opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MarkdownTarget {
    /// A new reader pane beside the active one.
    NewPane,
    /// A new tab of the active window.
    NewTab,
    /// A tab of this pane.
    PaneTab(String),
}

/// Everything the chrome asks the app to do beyond a plain model mutation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Run a keybinding's command exactly as if its chord had been pressed.
    RunBinding(String),
    OpenCommandPalette,
    FindWindow,
    FindSession,
    OpenProjectSearch,
    /// Ask for a directory and open a new logical window there.
    NewWindow,
    NewSession,
    /// Choose a machine (`machines` in settings.json) and open a terminal on it.
    MachineTerminal,
    /// Ask for an ssh destination and add it to `machines`, then check it.
    AddMachine,
    /// Open a terminal on this machine beside the active pane.
    NewTerminalOn(String),
    RenameSession,
    /// Close the active session, after confirming.
    CloseSession,
    /// Rename a window (`None`: the active one).
    RenameWindow(Option<String>),
    SaveWorkspaceAs,
    /// Load a saved workspace by id.
    LoadWorkspace(String),
    Close(CloseTarget),
    ToggleSidebar,
    ToggleRightSidebar,
    ToggleExplorer,
    ToggleSourceControl,
    ToggleSessionHistory,
    ToggleSubagents,
    /// Open and focus the Subagents drawer without closing it if already open.
    OpenSubagentsDrawer,
    OpenSettings,
    OpenAccountsSettings,
    OpenSettingsFile,
    /// Open the Agents window, bring it forward, or close it while it is in front.
    ToggleDashboard,
    /// A sidebar row was chosen: the Statistics page gives way to the workspace.
    LeavePage,
    /// Show the statistics board, or return from it to the workspace.
    ToggleStatistics,
    /// Choose a Markdown file and open it in a live reader there.
    OpenMarkdown(MarkdownTarget),
    /// A file URL clicked in a chat answer or dashboard transcript.
    OpenChatFile(String),
    OpenInSopranoGit,
    /// Open the active tab's directory in Visual Studio Code.
    OpenInVsCode,
    StartCopyMode,
    /// Switch a local chat-capable agent tab between Chat UI and its terminal CLI (`None` = active tab).
    ToggleChatUi {
        pane_id: Option<String>,
        tab_id: Option<String>,
    },
    /// Start a fresh conversation with the same agent in this chat tab.
    NewChatInTab(TerminalTarget),
    /// Settle the active agent thread (or `Some(target)`), or reopen the settled thread in view.
    SettleThread(Option<TerminalTarget>),
    /// Open a settled thread's read-only transcript preview.
    ViewSettledThread(String),
    /// Reopen a settled thread into a live agent tab, optionally sending an initial reply.
    ReopenSettledThread {
        id: String,
        prompt: Option<String>,
    },
    /// Remove a single entry from the Settled shelf (its transcript stays in Session History).
    RemoveSettledThread(String),
    /// Clear all entries from the Settled shelf.
    ClearSettledThreads,
    /// Open Find in Chat for the active chat tab.
    FindInChat,
    /// Focus a parent tab and enter one of its subagents when the tab runs in Chat UI.
    #[allow(dead_code)]
    OpenSubagent {
        pane_id: String,
        tab_id: String,
        subagent_id: String,
        reveal: bool,
    },
    /// Unfold/focus the active room's bottom terminal (`⌘J`), or tuck it away.
    ToggleTerminal,
    /// Fill the viewport with the focused terminal (`⇧⌘J`), or restore the previous layout.
    MaximizeTerminal,
    /// Open a new terminal pane beside the focused pane (`⌘D`).
    NewTerminalBeside,
    /// Open a room with its terminals unfolded and focused (clicking a `>_` pill on a card).
    UnfoldRoomTerminals(String),
    /// Focus an agent thread card from the inbox without disturbing its tucked/unfolded state.
    FocusAgentCard {
        pane_id: String,
        tab_id: String,
    },
    /// Focus a standalone terminal room from the conditional `Terminals` inbox section.
    FocusStandaloneRoom {
        layout_tab_id: String,
    },
    /// Open the on-demand full session/window/tab/pane Workspace Overview (`⇧⌘O`).
    OpenWorkspaceOverview,
    /// Start a new agent thread in a chosen project (inbox `✎` button).
    NewThread,
    /// Exit full-viewport zen terminal mode and restore the previous layout.
    ExitZenMode,
    /// From zen mode, jump to the most urgent agent needing attention.
    JumpToUrgentAgent,
    /// Return keyboard focus from a chrome input (e.g. inbox search on Escape) back to the active pane.
    ReturnFocusToPanes,
    /// A one-button notice over the window.
    ShowNotice {
        title: String,
        message: String,
    },
}

/// The chrome's shared state, an entity the views observe.
pub struct Shell {
    pub state: StateStore,
    pub settings: AppSettings,
    /// The `machines` of `settings.json`.
    pub machines: Vec<Machine>,
    pub keybindings: KeyBindingConfig,
    pub sidebar_visible: bool,
    /// True while full-viewport zen terminal mode (`⇧⌘J`) is active.
    pub zen_mode: bool,
    /// The width the sidebar has (and reopens at).
    pub sidebar_width: f32,
    pub keybinding_mode: KeybindingState,
    /// Control is held: agent jump numbers show in the sidebar's Agents section.
    pub control_held: bool,
    pub page: Option<Page>,
    /// When the app started (the status bar's uptime).
    pub launched_at: SystemTime,
    /// The open context menu or popup (a soprano-ui `ContextMenu`, the usage card, …), drawn
    /// by the main view above everything else.
    pub popup: Option<AnyView>,
    popup_subscription: Option<Subscription>,
}

impl EventEmitter<Command> for Shell {}

impl Shell {
    /// Whether launching `profile_id` with its default launcher should open in Chat UI.
    pub fn launches_as_chat(&self, profile_id: &str) -> bool {
        soprano_model::chat_supports(profile_id) && self.settings.chat_ui.default_opens_in_chat(profile_id)
    }

    /// Whether a session of `profile_id` resumed from History opens in Chat UI.
    pub fn resumes_as_chat(&self, profile_id: &str, mode: soprano_explorer::ResumeMode) -> bool {
        match mode {
            soprano_explorer::ResumeMode::Default => self.launches_as_chat(profile_id),
            soprano_explorer::ResumeMode::Chat => soprano_model::chat_supports(profile_id),
            soprano_explorer::ResumeMode::Terminal => false,
        }
    }

    /// Last chat-capable agent the user opened or switched to, if still chat-capable.
    pub fn last_chat_agent(&self) -> Option<String> {
        self.state.get::<String>(LAST_CHAT_AGENT_KEY).filter(|id| soprano_model::chat_supports(id))
    }

    /// Remembers `profile_id` as the last chat agent used, for bare `soprano` in a terminal.
    pub fn record_last_chat_agent(&self, profile_id: &str) {
        if soprano_model::chat_supports(profile_id) {
            self.state.set(LAST_CHAT_AGENT_KEY, &profile_id.to_owned());
        }
    }

    /// Resolves a CLI name, profile id, or display name (e.g. `claude`, `claude-code`, `codex`,
    /// `antigravity`, `agy`) to a chat-capable agent profile id.
    pub fn resolve_chat_agent_name(raw: &str) -> Option<String> {
        let needle = raw.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        let profiles = soprano_launch::ChatLaunch::chat_profiles();
        if let Some(exact) = profiles.iter().find(|p| p.id.eq_ignore_ascii_case(&needle)) {
            return Some(exact.id.clone());
        }
        if let Some(by_cmd) = profiles.iter().find(|p| p.command.eq_ignore_ascii_case(&needle)) {
            return Some(by_cmd.id.clone());
        }
        if let Some(by_name) = profiles.iter().find(|p| {
            p.name.eq_ignore_ascii_case(&needle)
                || p.name.replace(' ', "-").eq_ignore_ascii_case(&needle)
                || p.name.replace(' ', "").eq_ignore_ascii_case(&needle)
        }) {
            return Some(by_name.id.clone());
        }
        None
    }

    pub fn new(state: StateStore, settings: AppSettings, keybindings: KeyBindingConfig) -> Self {
        let sidebar_visible = state.get::<bool>(SIDEBAR_VISIBLE_KEY).unwrap_or(true);
        let sidebar_width = SidebarWidthStore::LEFT.load(&state);
        Self {
            state,
            settings,
            machines: Vec::new(),
            keybindings,
            sidebar_visible,
            zen_mode: false,
            sidebar_width,
            keybinding_mode: KeybindingState::Normal,
            control_held: false,
            page: None,
            launched_at: SystemTime::now(),
            popup: None,
            popup_subscription: None,
        }
    }

    /// Shows `popup` (anything that dismisses itself, such as soprano-ui's `ContextMenu`) above
    /// the window and gives it the keyboard; it goes away on its `DismissEvent`.
    pub fn show_popup<M: ManagedView>(
        &mut self,
        popup: Entity<M>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = popup.read(cx).focus_handle(cx);
        // The keyboard goes back where it was when the popup closes (the usage card does not
        // restore it itself, unlike `ContextMenu`), as closing Swift's child window did.
        let previous = window.focused(cx);
        self.popup_subscription =
            Some(cx.subscribe_in(&popup, window, move |shell, _, _: &DismissEvent, window, cx| {
                if let Some(previous) = &previous {
                    window.focus(previous, cx);
                }
                shell.popup = None;
                shell.popup_subscription = None;
                cx.notify();
            }));
        self.popup = Some(popup.into());
        window.focus(&handle, cx);
        cx.notify();
    }

    /// The keycaps of the first of `binding_ids` that is bound (Swift `commandShortcut(for:)`).
    pub fn shortcut(&self, binding_ids: &[&str]) -> Vec<String> {
        binding_ids
            .iter()
            .filter_map(|id| self.keybindings.bindings.iter().find(|binding| binding.id == *id))
            .map(|binding| soprano_ui::keycaps::keycaps(binding, &self.keybindings.prefix_key))
            .find(|caps| !caps.is_empty())
            .unwrap_or_default()
    }

    pub fn set_sidebar_visible(&mut self, visible: bool) {
        self.sidebar_visible = visible;
        self.state.set(SIDEBAR_VISIBLE_KEY, &visible);
    }

    /// Applies a dragged width, clamped to the allowed range and to what the window can spare
    /// for panes. False when nothing changed (or the sidebar is hidden).
    pub fn drag_sidebar_width(&mut self, proposed: f32, available_width: Option<f32>) -> bool {
        if !self.sidebar_visible {
            return false;
        }
        let width = SidebarWidthStore::LEFT.clamp(proposed, available_width);
        if width == self.sidebar_width {
            return false;
        }
        self.sidebar_width = width;
        true
    }

    pub fn save_sidebar_width(&self) {
        SidebarWidthStore::LEFT.save(self.sidebar_width, &self.state);
    }

    pub fn reset_sidebar_width(&mut self) {
        self.sidebar_width = SidebarWidthStore::LEFT.default_width;
        self.save_sidebar_width();
    }
}

/// Asks the main view to carry out `command`.
pub fn dispatch(shell: &Entity<Shell>, command: Command, cx: &mut App) {
    shell.update(cx, |_, cx| cx.emit(command));
}

#[cfg(test)]
mod tests {
    use super::*;
    use soprano_config::DefaultKeybindings;

    fn shell() -> Shell {
        Shell::new(StateStore::in_memory(), AppSettings::default_settings(), DefaultKeybindings::config())
    }

    struct Card(gpui::FocusHandle);

    impl EventEmitter<DismissEvent> for Card {}

    impl gpui::Focusable for Card {
        fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
            self.0.clone()
        }
    }

    impl gpui::Render for Card {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            gpui::Empty
        }
    }

    #[gpui::test]
    fn closing_a_popup_gives_the_keyboard_back(cx: &mut gpui::TestAppContext) {
        let cx = cx.add_empty_window();
        let (shell, terminal) = cx.update(|window, cx| {
            let terminal = cx.focus_handle();
            window.focus(&terminal, cx);
            (gpui::AppContext::new(cx, |_| shell()), terminal)
        });
        let card = cx.update(|window, cx| {
            let card = gpui::AppContext::new(cx, |cx| Card(cx.focus_handle()));
            shell.update(cx, |shell, cx| shell.show_popup(card.clone(), window, cx));
            card
        });
        cx.update(|window, cx| assert!(card.read(cx).0.is_focused(window)));
        cx.update(|_, cx| card.update(cx, |_, cx| cx.emit(DismissEvent)));
        cx.run_until_parked();
        cx.update(|window, cx| {
            assert!(terminal.is_focused(window));
            assert!(shell.read(cx).popup.is_none());
        });
    }

    #[test]
    fn the_sidebar_starts_visible_at_its_default_width() {
        let shell = shell();
        assert!(shell.sidebar_visible);
        assert_eq!(shell.sidebar_width, SidebarWidthStore::LEFT.default_width);
    }

    #[test]
    fn a_dragged_width_survives_into_the_next_launch() {
        let state = StateStore::in_memory();
        let mut shell =
            Shell::new(state.clone(), AppSettings::default_settings(), DefaultKeybindings::config());
        assert!(shell.drag_sidebar_width(280.0, Some(1400.0)));
        shell.save_sidebar_width();
        let relaunched = Shell::new(state, AppSettings::default_settings(), DefaultKeybindings::config());
        assert_eq!(relaunched.sidebar_width, 280.0);
    }

    #[test]
    fn dragging_beyond_the_allowed_range_stops_at_the_bound() {
        let mut shell = shell();
        shell.drag_sidebar_width(-500.0, Some(1400.0));
        assert_eq!(shell.sidebar_width, SidebarWidthStore::LEFT.minimum_width);
        shell.drag_sidebar_width(5000.0, Some(1400.0));
        assert_eq!(shell.sidebar_width, SidebarWidthStore::LEFT.maximum_width);
    }

    #[test]
    fn double_clicking_the_handle_restores_the_default_width() {
        let mut shell = shell();
        shell.drag_sidebar_width(400.0, Some(1400.0));
        shell.reset_sidebar_width();
        assert_eq!(shell.sidebar_width, SidebarWidthStore::LEFT.default_width);
        assert_eq!(SidebarWidthStore::LEFT.load(&shell.state), SidebarWidthStore::LEFT.default_width);
    }

    #[test]
    fn dragging_a_hidden_sidebar_does_not_change_its_width() {
        let mut shell = shell();
        shell.set_sidebar_visible(false);
        assert!(!shell.drag_sidebar_width(340.0, Some(1400.0)));
        assert_eq!(shell.sidebar_width, SidebarWidthStore::LEFT.default_width);
    }

    #[test]
    fn the_sidebar_visibility_survives_a_relaunch() {
        let state = StateStore::in_memory();
        let mut shell =
            Shell::new(state.clone(), AppSettings::default_settings(), DefaultKeybindings::config());
        shell.set_sidebar_visible(false);
        assert!(
            !Shell::new(state, AppSettings::default_settings(), DefaultKeybindings::config()).sidebar_visible
        );
    }

    #[test]
    fn both_sidebars_together_still_leave_panes_the_reserved_width() {
        let mut shell = shell();
        let right = SidebarWidthStore::RIGHT.default_width;
        shell.drag_sidebar_width(5000.0, Some(1000.0 - right));
        assert_eq!(shell.sidebar_width, 1000.0 - right - SidebarWidthStore::RESERVED_CONTENT_WIDTH);
    }

    #[test]
    fn command_shortcuts_use_the_first_bound_binding() {
        let shell = shell();
        assert!(!shell.shortcut(&["command-palette"]).is_empty());
        assert!(shell.shortcut(&["no-such-binding"]).is_empty());
        assert_eq!(
            shell.shortcut(&["no-such-binding", "command-palette"]),
            shell.shortcut(&["command-palette"])
        );
    }

    #[test]
    fn a_session_resumed_from_history_follows_chat_ui_unless_a_mode_was_chosen() {
        use soprano_explorer::ResumeMode;
        let mut shell = Shell::new(
            StateStore::in_memory(),
            AppSettings::default_settings(),
            soprano_config::DefaultKeybindings::config(),
        );
        let opens = |shell: &Shell| {
            [ResumeMode::Default, ResumeMode::Chat, ResumeMode::Terminal]
                .map(|mode| shell.resumes_as_chat("claude-code", mode))
        };
        shell.settings.chat_ui.enabled = false;
        assert_eq!(opens(&shell), [false, true, false]);
        shell.settings.chat_ui.enabled = true;
        assert_eq!(opens(&shell), [true, true, false]);
        shell.settings.chat_ui.agents.insert("claude-code".into(), soprano_config::ChatLaunchMode::Cli);
        assert_eq!(opens(&shell), [false, true, false]);
    }

    #[test]
    fn last_chat_agent_persists_in_state_and_resolves_friendly_cli_names() {
        let shell = shell();
        assert_eq!(shell.last_chat_agent(), None);
        shell.record_last_chat_agent("terminal");
        assert_eq!(shell.last_chat_agent(), None, "plain terminal is not a chat agent");
        shell.record_last_chat_agent("claude-code");
        assert_eq!(shell.last_chat_agent().as_deref(), Some("claude-code"));

        assert_eq!(Shell::resolve_chat_agent_name("claude").as_deref(), Some("claude-code"));
        assert_eq!(Shell::resolve_chat_agent_name("claude-code").as_deref(), Some("claude-code"));
        assert_eq!(Shell::resolve_chat_agent_name("codex").as_deref(), Some("codex"));
        assert_eq!(Shell::resolve_chat_agent_name("antigravity").as_deref(), Some("agy"));
        assert_eq!(Shell::resolve_chat_agent_name("agy").as_deref(), Some("agy"));
        assert_eq!(Shell::resolve_chat_agent_name("open-code").as_deref(), Some("opencode"));
        assert_eq!(Shell::resolve_chat_agent_name("terminal"), None);
        assert_eq!(Shell::resolve_chat_agent_name("unknown"), None);
    }
}
