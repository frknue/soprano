//! Spawning, splitting, focusing, resizing and maximizing panes, and their tabs.

use std::path::Path;

use soprano_types::AgentCatalog;

use super::{Place, TabSpec, TerminalLifecycleAction, Workspace, WorkspaceChange, WorkspaceEvent};
use crate::agent_instance::AgentInstance;
use crate::pane::{PaneContentKind, PaneState, PaneTab, PaneType, Remote};
use crate::split_node::{SplitBranchSide, SplitNode};
use crate::terminal_title;
use soprano_types::TerminalTarget;
use soprano_types::{NavigationDirection, SplitDirection};

impl Workspace {
    // MARK: - Pane spawning

    /// Opens a pane beside the active one with `profile_id`'s agent, as a chat when `chat` is
    /// set and the agent supports one. An unknown profile or `terminal` opens a shell. It
    /// starts in `cwd` here, else where the active tab is (its folder, and its machine).
    /// `None` when the visible tab is full; no id is used up then.
    pub fn spawn_agent(&mut self, profile_id: &str, cwd: Option<&str>, chat: bool) -> Option<String> {
        let place = self.place(cwd);
        self.spawn_agent_at(profile_id, place, chat)
    }

    /// Resumes an existing agent conversation in a new split pane beside the active one, or in
    /// a new layout tab when `new_layout_tab` is set. Returns the new pane id (or layout tab id
    /// when `new_layout_tab` is true), or `None` if the profile is unknown, the conversation id
    /// is invalid, or there is no room.
    pub fn resume_agent_session(
        &mut self,
        profile_id: &str,
        conversation: soprano_types::AgentConversation,
        chat: bool,
        new_layout_tab: bool,
    ) -> Option<String> {
        if !soprano_types::AgentConversation::supports(profile_id)
            || !soprano_types::AgentConversation::valid_id(&conversation.id)
        {
            return None;
        }
        let profile =
            AgentCatalog::shared().profile(profile_id).filter(|profile| profile.id != "terminal")?;
        if !new_layout_tab && !self.can_add_pane(&self.active_window_id) {
            return None;
        }
        if new_layout_tab && !self.windows.contains_key(&self.active_window_id) {
            return None;
        }
        let cwd = conversation.cwd.clone().or_else(|| self.local_place(None).cwd);
        let pane_id = self.next_pane_id();
        let tab_id = self.next_tab_id();
        let mut tab = Self::create_pane_tab(
            tab_id,
            TabSpec {
                pane_type: PaneType::Agent,
                profile_id: Some(profile.id),
                cwd,
                content_kind: chat.then(|| PaneContentKind::CHAT.to_owned()),
                ..TabSpec::default()
            },
        );
        // Drop any matching Settled shelf entry so resuming from Session History cannot leave a
        // duplicate entry that reopens the same conversation a second time.
        self.settled_threads.retain(|settled| {
            !(settled.profile_id == profile_id && settled.conversation.id == conversation.id)
        });
        if let Some(agent) = tab.agent.as_mut() {
            agent.conversation = Some(conversation);
            agent.has_conversation_activity = true;
        }
        if new_layout_tab {
            self.panes.insert(pane_id.clone(), PaneState::new(&pane_id, vec![tab]));
            self.append_layout_tab(pane_id)
        } else {
            self.insert_pane(PaneState::new(&pane_id, vec![tab])).then_some(pane_id)
        }
    }

    fn spawn_agent_at(&mut self, profile_id: &str, place: Place, chat: bool) -> Option<String> {
        if !self.can_add_pane(&self.active_window_id) {
            return None;
        }
        let pane_id = self.next_pane_id();
        let tab_id = self.next_tab_id();
        let remote = place.machine.map(Remote::on);
        let tab = match AgentCatalog::shared().profile(profile_id).filter(|profile| profile.id != "terminal")
        {
            Some(profile) => Self::create_pane_tab(
                tab_id,
                TabSpec {
                    pane_type: PaneType::Agent,
                    profile_id: Some(profile.id),
                    cwd: place.cwd,
                    content_kind: chat.then(|| PaneContentKind::CHAT.to_owned()),
                    remote,
                    ..TabSpec::default()
                },
            ),
            None => Self::create_pane_tab(tab_id, TabSpec { cwd: place.cwd, remote, ..TabSpec::default() }),
        };
        self.insert_pane(PaneState::new(&pane_id, vec![tab])).then_some(pane_id)
    }

    pub fn spawn_terminal(&mut self, cwd: Option<&str>) -> Option<String> {
        self.spawn_agent("terminal", cwd, false)
    }

    /// Opens a terminal on `machine` (a `machines` name) beside the active pane, in the
    /// machine's own starting folder.
    pub fn spawn_terminal_on(&mut self, machine: &str) -> Option<String> {
        self.spawn_agent_at("terminal", Place { cwd: None, machine: Some(machine.to_owned()) }, false)
    }

    /// Turns a terminal tab into a fresh shell on `machine` (`soprano <machine>` typed in it):
    /// its program ends, and the host starts the remote one. False for other tabs.
    pub fn move_tab_to_machine(&mut self, pane_id: &str, tab_id: &str, machine: &str) -> bool {
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return false };
        if tab.pane_type != PaneType::Terminal {
            return false;
        }
        tab.remote = Some(Remote::on(machine));
        tab.cwd = None;
        tab.agent = None;
        tab.startup_command = None;
        tab.title = "Terminal".into();
        self.events.push(WorkspaceEvent::Terminal(TerminalLifecycleAction::Restart(TerminalTarget::new(
            pane_id, tab_id,
        ))));
        self.notify_model(false);
        true
    }

    /// Switches a local chat-capable agent tab between Chat UI and its terminal CLI, keeping
    /// the agent's conversation record so the new view resumes the same conversation. A
    /// terminal running an agent typed into it becomes that agent's chat: its shell ends with
    /// the CLI, and switching back opens the agent's own CLI.
    pub fn toggle_tab_chat_mode(&mut self, pane_id: &str, tab_id: &str) -> bool {
        let target = TerminalTarget::new(pane_id, tab_id);
        if !self.tab(pane_id, tab_id).is_some_and(|tab| tab.can_toggle_chat() && tab.agent.is_some()) {
            return false;
        }
        // A Codex CLI's readiness fallback would mark the chat that replaces it ready before
        // its own session has reported.
        self.cancel_agent_readiness_generation(&target);
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return false };
        let was_chat = tab.is_chat();
        tab.pane_type = PaneType::Agent;
        let Some(agent) = tab.agent.as_mut() else { return false };
        agent.status = soprano_types::AgentStatus::Starting;
        agent.needs_attention = false;
        agent.waiting_reason = None;
        agent.exit_code = None;
        agent.started_at = Some(std::time::SystemTime::now());
        // The ending CLI's own shutdown report names this process; it must not stop the view
        // that replaces it (a stop from the tab's process turns an agent tab into a terminal).
        agent.process_id = None;
        if !was_chat {
            // A chat shows its title as is, and only some agents retitle a chat: the CLI's
            // spinner glyphs or shell prompt would stay. The terminal shows its own title
            // through `terminal_title` again, so switching back needs nothing.
            let name = Self::agent_name(&agent.profile_id);
            let cleaned = terminal_title::display_in(&tab.title, None, Some(&name), "");
            tab.title = if cleaned == name { Self::agent_title(&name, tab.cwd.as_deref()) } else { cleaned };
        }
        tab.content_kind = (!was_chat).then(|| PaneContentKind::CHAT.to_owned());
        self.events.push(WorkspaceEvent::Terminal(TerminalLifecycleAction::Restart(TerminalTarget::new(
            pane_id, tab_id,
        ))));
        self.notify_model(true);
        true
    }

    /// Turns a terminal in which `profile_id`'s CLI was just typed into that agent's new chat in
    /// `cwd`: the CLI and its shell end. Nothing is resumed, so the CLI's conversation must still
    /// be empty. False for other tabs, remote ones, and terminals opened for one command.
    pub fn open_typed_agent_as_chat(
        &mut self,
        pane_id: &str,
        tab_id: &str,
        profile_id: &str,
        cwd: Option<&str>,
    ) -> bool {
        if !crate::pane::chat_supports(profile_id) {
            return false;
        }
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return false };
        if tab.pane_type != PaneType::Terminal || tab.remote.is_some() || tab.startup_command.is_some() {
            return false;
        }
        if let Some(cwd) = cwd {
            tab.cwd = Some(cwd.to_owned());
        }
        tab.pane_type = PaneType::Agent;
        // A report the CLI already sent names its conversation and process: neither is the chat's.
        tab.agent = Some(AgentInstance::new(tab_id, profile_id));
        tab.title = Self::agent_title(&Self::agent_name(profile_id), tab.cwd.as_deref());
        tab.content_kind = Some(PaneContentKind::CHAT.to_owned());
        self.events.push(WorkspaceEvent::Terminal(TerminalLifecycleAction::Restart(TerminalTarget::new(
            pane_id, tab_id,
        ))));
        self.notify_model(true);
        true
    }

    /// Stops a chat tab's agent and turns the tab back into a plain shell terminal in the same
    /// directory. False for non-chat tabs.
    pub fn return_chat_to_terminal(&mut self, pane_id: &str, tab_id: &str) -> bool {
        let target = TerminalTarget::new(pane_id, tab_id);
        if !self.tab(pane_id, tab_id).is_some_and(PaneTab::is_chat) {
            return false;
        }
        self.cancel_agent_readiness_generation(&target);
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return false };
        let cwd = tab
            .agent
            .as_ref()
            .and_then(|agent| agent.conversation.as_ref().and_then(|c| c.cwd.clone()))
            .or_else(|| tab.cwd.clone())
            .or_else(|| {
                tab.agent
                    .as_ref()
                    .and_then(|agent| AgentCatalog::shared().profile(&agent.profile_id))
                    .and_then(|profile| profile.cwd)
            });
        tab.cwd = cwd;
        tab.pane_type = PaneType::Terminal;
        tab.content_kind = None;
        tab.agent = None;
        tab.startup_command = None;
        tab.title =
            tab.cwd.as_deref().and_then(crate::file_url::last_segment).unwrap_or("Terminal").to_owned();
        self.events.push(WorkspaceEvent::Terminal(TerminalLifecycleAction::Restart(target)));
        self.notify_model(true);
        true
    }

    /// Starts another conversation in this chat tab, leaving the previous session on disk.
    pub fn new_chat_in_tab(&mut self, target: &TerminalTarget) -> bool {
        let (pane_id, tab_id) = (&target.pane_id, &target.tab_id);
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return false };
        if !tab.is_chat() || !tab.can_toggle_chat() {
            return false;
        }
        let Some(agent) = tab.agent.as_mut() else { return false };
        if let Some(cwd) = agent.conversation.as_ref().and_then(|c| c.cwd.clone()) {
            tab.cwd = Some(cwd);
        }
        tab.title = Self::agent_title(&Self::agent_name(&agent.profile_id), tab.cwd.as_deref());
        *agent = AgentInstance::new(tab_id, &agent.profile_id);
        self.cancel_agent_readiness_generation(target);
        self.focus_tab(pane_id, tab_id, false);
        self.events.push(WorkspaceEvent::Terminal(TerminalLifecycleAction::NewChat(target.clone())));
        self.notify_model(true);
        true
    }

    /// Switches a local chat tab to another chat-capable agent in place, keeping the tab a chat
    /// in its working folder. Clears the previous agent's conversation record so the new agent
    /// opens its own conversation, and updates an auto-generated `<Agent>: <folder>` title.
    /// Does not emit `TerminalLifecycleAction::Restart`: the host swaps the live `ChatView`'s
    /// session directly so earlier turns stay visible above a divider.
    pub fn switch_chat_agent(&mut self, pane_id: &str, tab_id: &str, profile_id: &str) -> bool {
        if !crate::pane::chat_supports(profile_id) {
            return false;
        }
        let target = TerminalTarget::new(pane_id, tab_id);
        let can_switch = self.tab(pane_id, tab_id).is_some_and(|tab| {
            tab.is_chat()
                && tab.remote.is_none()
                && tab.agent.as_ref().is_some_and(|agent| agent.profile_id != profile_id)
        });
        if !can_switch {
            return false;
        }
        self.cancel_agent_readiness_generation(&target);
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return false };
        let old_profile = tab.agent.as_ref().map(|a| a.profile_id.clone()).unwrap_or_default();
        let old_cwd = tab.cwd.clone();
        let cwd = tab
            .agent
            .as_ref()
            .and_then(|agent| agent.conversation.as_ref().and_then(|c| c.cwd.clone()))
            .or_else(|| old_cwd.clone());
        tab.cwd = cwd;
        let old_name = Self::agent_name(&old_profile);
        let auto_old = Self::agent_title(&old_name, old_cwd.as_deref());
        let auto_new = Self::agent_title(&old_name, tab.cwd.as_deref());
        if tab.title == auto_old || tab.title == auto_new || tab.title == old_name {
            tab.title = Self::agent_title(&Self::agent_name(profile_id), tab.cwd.as_deref());
        }
        let mut next = AgentInstance::new(tab_id, profile_id);
        next.status = soprano_types::AgentStatus::Starting;
        next.started_at = Some(std::time::SystemTime::now());
        tab.agent = Some(next);
        self.notify_model(true);
        true
    }

    /// Opens a terminal running `<launcher> web` (omp's web UI) beside the active pane, on
    /// this computer.
    pub fn spawn_omp_web(&mut self, launcher: &Path) -> Option<String> {
        if !self.can_add_pane(&self.active_window_id) {
            return None;
        }
        let pane_id = self.next_pane_id();
        let mut tab = PaneTab::new(self.next_tab_id(), PaneType::Terminal, "omp web");
        tab.cwd = self.local_place(None).cwd;
        tab.startup_command = Some(vec![launcher.to_string_lossy().into_owned(), "web".into()]);
        self.insert_pane(PaneState::new(&pane_id, vec![tab])).then_some(pane_id)
    }

    pub fn spawn_browser(&mut self, url: Option<&str>) -> Option<String> {
        if !self.can_add_pane(&self.active_window_id) {
            return None;
        }
        let pane_id = self.next_pane_id();
        let mut tab = PaneTab::new(self.next_tab_id(), PaneType::Browser, "Browser");
        tab.url = url.map(str::to_owned);
        self.insert_pane(PaneState::new(&pane_id, vec![tab])).then_some(pane_id)
    }

    // MARK: - Pane splitting

    /// Splits `pane_id`, opening a copy of its active tab beside it: the same agent profile
    /// (as a fresh agent), page, or a shell in the same directory. A terminal's manually
    /// attached agent is not cloned. `None` when that layout tab is full.
    pub fn split_pane(&mut self, direction: SplitDirection, pane_id: &str) -> Option<String> {
        let source = self.panes.get(pane_id)?.active_tab()?.clone();
        let window_id = self.window_id_containing_pane(pane_id)?;
        let window = self.windows.get(&window_id)?;
        let layout_tab_index = window.tab_index_containing_pane(pane_id)?;
        if window.tabs()[layout_tab_index].layout.as_ref().map_or(0, SplitNode::leaf_count)
            >= Self::MAX_PANES_PER_TAB
        {
            return None;
        }
        self.set_active_window(&window_id);
        if let Some(window) = self.windows.get_mut(&window_id) {
            window.activate_tab(layout_tab_index);
            window.set_active_pane_id(pane_id);
        }
        self.exit_maximize();

        let new_pane_id = self.next_pane_id();
        let new_tab_id = self.next_tab_id();
        let mut new_tab = PaneTab::new(&new_tab_id, source.pane_type, &source.title);
        new_tab.cwd = source.cwd.clone();
        match (source.pane_type, &source.agent) {
            (PaneType::Agent, Some(agent)) => {
                new_tab.agent = Some(AgentInstance::new(&new_tab_id, &agent.profile_id));
                new_tab.content_kind = source.is_chat().then(|| PaneContentKind::CHAT.to_owned());
            }
            (PaneType::Browser, _) => {
                new_tab.url = source.url.clone();
                new_tab.content_kind = source.content_kind.clone();
            }
            _ => new_tab.pane_type = PaneType::Terminal,
        }
        if new_tab.pane_type != PaneType::Browser {
            new_tab.remote = source.remote.as_ref().map(|remote| Remote::on(&remote.machine));
        }
        self.panes.insert(new_pane_id.clone(), PaneState::new(&new_pane_id, vec![new_tab]));

        let inserted = self
            .windows
            .get_mut(&window_id)
            .is_some_and(|window| window.insert_split(pane_id, &new_pane_id, direction));
        if !inserted {
            self.panes.remove(&new_pane_id);
            return None;
        }
        self.set_active_pane_id(&new_pane_id);
        self.notify_model(true);
        Some(new_pane_id)
    }

    // MARK: - Navigation

    /// Focuses `pane_id`, bringing its window and layout tab to the front, and marks its
    /// active tab seen. Focusing the already focused pane only clears its attention mark.
    pub fn focus_pane(&mut self, pane_id: &str) {
        if !self.panes.contains_key(pane_id) {
            return;
        }
        let Some(window_id) = self.window_id_containing_pane(pane_id) else { return };
        let pane_is_visible =
            self.windows.get(&window_id).and_then(|w| w.layout()).is_some_and(|l| l.contains_leaf(pane_id));
        if self.active_window_id == window_id && pane_is_visible && self.active_pane_id() == pane_id {
            if let Some(tab_id) =
                self.panes.get(pane_id).and_then(PaneState::active_tab).map(|t| t.id.clone())
            {
                self.record_last_agent_in_room(pane_id, &tab_id);
            }
            let cleared_attention = self.clear_attention_without_notification(pane_id);
            let cleared_outcomes = self.clear_outcomes_in_pane(pane_id);
            if cleared_attention || cleared_outcomes {
                self.notify_model(false);
            }
            return;
        }
        let (window_changed, layout_tab_changed) = self.bring_pane_forward(&window_id, pane_id);
        // Only exit maximize if focusing a pane hidden behind maximize in the target room.
        if self.maximized_pane_id().is_some_and(|maximized| maximized != pane_id) {
            self.exit_maximize();
        }
        if let Some(tab_id) = self.panes.get(pane_id).and_then(PaneState::active_tab).map(|t| t.id.clone()) {
            self.record_last_agent_in_room(pane_id, &tab_id);
        }
        self.clear_attention_without_notification(pane_id);
        self.clear_outcomes_in_pane(pane_id);
        self.notify_model(window_changed || layout_tab_changed);
    }

    /// Focuses an agent pane from the inbox card: brings its room forward and focuses
    /// `(pane_id, tab_id)` while preserving the room's tucked/unfolded shape. If another pane
    /// in the same room was maximized (such as a terminal or a sibling agent), switches the
    /// maximized leaf to `pane_id` so the selected agent is always shown.
    pub fn focus_agent_card(&mut self, pane_id: &str, tab_id: &str) {
        let Some(index) = self.panes.get(pane_id).and_then(|pane| pane.tab_index(tab_id)) else { return };
        let Some(window_id) = self.window_id_containing_pane(pane_id) else { return };
        let (window_changed, layout_tab_changed) = self.bring_pane_forward(&window_id, pane_id);
        if let Some(pane) = self.panes.get_mut(pane_id) {
            pane.active_tab_index = index;
        }
        self.record_last_agent_in_room(pane_id, tab_id);
        let mut max_changed = false;
        if let Some(window) = self.windows.get_mut(&window_id)
            && let Some(maximized) = window.maximized_pane_id()
            && maximized != pane_id
        {
            let multi_leaf = window.layout().is_some_and(|l| l.leaf_count() > 1);
            window.set_maximized_pane_id(multi_leaf.then(|| pane_id.to_owned()));
            max_changed = true;
        }
        self.clear_attention_without_notification(pane_id);
        self.clear_visible_command_outcomes();
        self.notify_model(window_changed || layout_tab_changed || max_changed);
    }

    /// Focuses a standalone terminal room (or a stopped-agent room with an active dev server)
    /// from the `Terminals` sidebar section, ensuring its running or primary terminal tab is
    /// visible and focused (clearing incompatible maximize if a stopped agent was maximized).
    pub fn focus_standalone_terminal_room(&mut self, layout_tab_id: &str) {
        let Some(window_id) =
            self.window_containing_layout_tab(layout_tab_id).map(|window| window.id.clone())
        else {
            return;
        };
        let Some(tab_index) = self.windows.get(&window_id).and_then(|w| w.tab_index_of(layout_tab_id)) else {
            return;
        };
        let target_term = self
            .find_room_terminal_target_in(&window_id, tab_index, true)
            .or_else(|| self.find_room_terminal_target_in(&window_id, tab_index, false));
        let window_changed = self.set_active_window(&window_id);
        let tab_changed = self.windows.get_mut(&window_id).is_some_and(|w| w.activate_tab(tab_index));
        let mut max_cleared = false;
        if let Some(target) = target_term {
            if let Some(pane) = self.panes.get_mut(&target.pane_id)
                && let Some(idx) = pane.tab_index(&target.tab_id)
            {
                pane.active_tab_index = idx;
            }
            if let Some(window) = self.windows.get_mut(&window_id) {
                window.set_active_pane_id(&target.pane_id);
                if window.maximized_pane_id().is_some_and(|m| m != target.pane_id) {
                    window.set_maximized_pane_id(None);
                    max_cleared = true;
                }
            }
        }
        self.clear_visible_command_outcomes();
        self.notify_model(window_changed || tab_changed || max_cleared);
    }

    /// Opens the room containing `pane_id` in its unfolded layout (clearing maximize) and
    /// focuses its first non-agent terminal pane/tab, or creates a 35% bottom shell if none
    /// exists. Validates capacity before switching rooms so a full room never mutates focus.
    pub fn unfold_room_terminals(&mut self, pane_id: &str) -> Option<String> {
        let window_id = self.window_id_containing_pane(pane_id)?;
        let tab_index = self.windows.get(&window_id)?.tab_index_containing_pane(pane_id)?;
        let existing_terminal = self.find_room_terminal_target_in(&window_id, tab_index, false);
        if existing_terminal.is_none() {
            let leaf_count = self.windows.get(&window_id)?.tabs()[tab_index]
                .layout
                .as_ref()
                .map_or(0, SplitNode::leaf_count);
            if leaf_count >= Self::MAX_PANES_PER_TAB {
                return None;
            }
        }
        let (window_changed, layout_tab_changed) = self.bring_pane_forward(&window_id, pane_id);
        let max_cleared = self
            .windows
            .get_mut(&window_id)
            .and_then(|window| window.active_tab_mut().maximized_pane_id.take())
            .is_some();
        if let Some(target) = existing_terminal {
            if let Some(pane) = self.panes.get_mut(&target.pane_id)
                && let Some(idx) = pane.tab_index(&target.tab_id)
            {
                pane.active_tab_index = idx;
            }
            if let Some(window) = self.windows.get_mut(&window_id) {
                window.set_active_pane_id(&target.pane_id);
            }
            self.clear_visible_command_outcomes();
            self.notify_model(window_changed || layout_tab_changed || max_cleared);
            return Some(target.pane_id);
        }
        let anchor = self.active_pane_id().to_owned();
        self.split_plain_terminal_below(&anchor, 65.0)
    }

    /// `⌘J` — toggles this room's terminal arrangement:
    /// - If the room has no sibling non-agent terminal pane yet (or is single-pane), splits a
    ///   plain Ghostty shell below at 35% height (inheriting cwd & remote) and focuses it.
    /// - If the room's terminals are tucked (chat/another pane is maximized), unfolds the room
    ///   and focuses the terminal pane/tab.
    /// - If terminals are visible and a terminal pane currently has focus, tucks them away by
    ///   maximizing the room's remembered primary agent pane (keeping all terminal processes alive).
    /// - If terminals are visible and a non-terminal pane has focus, jumps focus into the room's
    ///   terminal pane/tab.
    pub fn toggle_room_terminal(&mut self) -> Option<String> {
        let window_id = self.active_window_id.clone();
        let active_pane = self.active_pane_id().to_owned();
        if active_pane.is_empty() {
            return None;
        }
        let layout_tab_id = self.active_window()?.active_tab().id.clone();
        let tab_index = self.active_window()?.active_tab_index();
        let leaf_count = self.layout().map_or(0, SplitNode::leaf_count);
        let existing_terminal = self.find_room_terminal_target_in(&window_id, tab_index, false);
        let primary_agent = self.primary_agent_in_room(&layout_tab_id);
        let maximized = self.maximized_pane_id().map(str::to_owned);

        let Some(term_target) = existing_terminal else {
            return self.split_plain_terminal_below(&active_pane, 65.0);
        };
        if leaf_count <= 1 {
            return self.split_plain_terminal_below(&active_pane, 65.0);
        }

        if let Some(max_id) = maximized {
            if self.is_plain_terminal_pane(&max_id) {
                if let Some(agent_target) = primary_agent {
                    if let Some(pane) = self.panes.get_mut(&agent_target.pane_id)
                        && let Some(idx) = pane.tab_index(&agent_target.tab_id)
                    {
                        pane.active_tab_index = idx;
                    }
                    if let Some(window) = self.windows.get_mut(&window_id) {
                        window.set_active_pane_id(&agent_target.pane_id);
                        window.set_maximized_pane_id(Some(agent_target.pane_id.clone()));
                    }
                    self.clear_attention_without_notification(&agent_target.pane_id);
                    self.notify_model(true);
                    return Some(agent_target.pane_id);
                }
                if let Some(window) = self.windows.get_mut(&window_id) {
                    window.set_maximized_pane_id(None);
                }
                self.clear_visible_command_outcomes();
                self.notify_model(true);
                return Some(max_id);
            }
            if let Some(pane) = self.panes.get_mut(&term_target.pane_id)
                && let Some(idx) = pane.tab_index(&term_target.tab_id)
            {
                pane.active_tab_index = idx;
            }
            if let Some(window) = self.windows.get_mut(&window_id) {
                window.set_maximized_pane_id(None);
                window.set_active_pane_id(&term_target.pane_id);
            }
            self.clear_visible_command_outcomes();
            self.notify_model(true);
            return Some(term_target.pane_id);
        }

        if self.is_plain_terminal_pane(&active_pane) {
            if let Some(agent_target) = primary_agent {
                if let Some(pane) = self.panes.get_mut(&agent_target.pane_id)
                    && let Some(idx) = pane.tab_index(&agent_target.tab_id)
                {
                    pane.active_tab_index = idx;
                }
                if let Some(window) = self.windows.get_mut(&window_id) {
                    window.set_active_pane_id(&agent_target.pane_id);
                    window.set_maximized_pane_id(Some(agent_target.pane_id.clone()));
                }
                self.clear_attention_without_notification(&agent_target.pane_id);
                self.notify_model(true);
                return Some(agent_target.pane_id);
            }
            return Some(active_pane);
        }

        if let Some(pane) = self.panes.get_mut(&term_target.pane_id)
            && let Some(idx) = pane.tab_index(&term_target.tab_id)
        {
            pane.active_tab_index = idx;
        }
        if let Some(window) = self.windows.get_mut(&window_id) {
            window.set_active_pane_id(&term_target.pane_id);
        }
        self.clear_visible_command_outcomes();
        self.notify_model(false);
        Some(term_target.pane_id)
    }

    /// Ensures the active room has a visible, focused **idle** plain terminal tab for
    /// "Paste into terminal" (preferring an idle shell in the room, or splitting a fresh 35%
    /// bottom shell when every existing terminal is busy running `nvim` / a dev server).
    /// `is_busy_surface` lets the host also exclude alternate-screen terminals (e.g. `nvim`
    /// without OSC 133). Returns `(target, newly_created)`.
    pub fn ensure_idle_room_terminal_for_paste(&mut self) -> Option<(TerminalTarget, bool)> {
        self.ensure_idle_room_terminal_for_paste_where(|_| false)
    }

    pub fn ensure_idle_room_terminal_for_paste_where(
        &mut self,
        is_busy_surface: impl Fn(&TerminalTarget) -> bool,
    ) -> Option<(TerminalTarget, bool)> {
        let window_id = self.active_window_id.clone();
        let active_pane = self.active_pane_id().to_owned();
        if active_pane.is_empty() {
            return None;
        }
        let tab_index = self.active_window()?.active_tab_index();
        if let Some(tab) = self.panes.get(&active_pane).and_then(PaneState::active_tab)
            && tab.pane_type == PaneType::Terminal
            && tab.agent.is_none()
            && !self.is_running_command(tab, &active_pane)
        {
            let target = TerminalTarget::new(&active_pane, &tab.id);
            if !is_busy_surface(&target) {
                let max_cleared = self.maximized_pane_id().is_some_and(|m| m != active_pane);
                if max_cleared && let Some(window) = self.windows.get_mut(&window_id) {
                    window.set_maximized_pane_id(None);
                }
                self.clear_visible_command_outcomes();
                if max_cleared {
                    self.notify_model(true);
                }
                return Some((target, false));
            }
        }
        if let Some(idle_target) =
            self.find_idle_room_terminal_target(&window_id, tab_index, &is_busy_surface)
        {
            let mut layout_changed = false;
            if let Some(pane) = self.panes.get_mut(&idle_target.pane_id)
                && let Some(idx) = pane.tab_index(&idle_target.tab_id)
            {
                pane.active_tab_index = idx;
            }
            if let Some(window) = self.windows.get_mut(&window_id) {
                if window.maximized_pane_id().is_some_and(|m| m != idle_target.pane_id) {
                    window.set_maximized_pane_id(None);
                    layout_changed = true;
                }
                window.set_active_pane_id(&idle_target.pane_id);
            }
            self.clear_visible_command_outcomes();
            self.notify_model(layout_changed);
            return Some((idle_target, false));
        }
        let new_pane = self.split_plain_terminal_below(&active_pane, 65.0)?;
        let new_tab = self.panes.get(&new_pane)?.active_tab()?.id.clone();
        Some((TerminalTarget::new(new_pane, new_tab), true))
    }

    /// Ensures the active room has a focused PTY-backed terminal for full-viewport Zen mode
    /// (`⇧⌘J`): if the active tab is already a terminal surface (plain shell OR CLI agent TUI),
    /// keeps it; otherwise focuses an existing room terminal or splits a fresh 35% bottom shell.
    /// Returns `(target, created_new)`.
    pub fn ensure_room_terminal_for_zen(&mut self) -> Option<(TerminalTarget, bool)> {
        let window_id = self.active_window_id.clone();
        let active_pane = self.active_pane_id().to_owned();
        if active_pane.is_empty() {
            return None;
        }
        if let Some(tab) = self.panes.get(&active_pane).and_then(PaneState::active_tab)
            && self.is_terminal_surface_tab(tab)
        {
            let target = TerminalTarget::new(&active_pane, &tab.id);
            return Some((target, false));
        }
        let tab_index = self.active_window()?.active_tab_index();
        if let Some(term_target) = self.find_room_terminal_target_in(&window_id, tab_index, false) {
            if let Some(pane) = self.panes.get_mut(&term_target.pane_id)
                && let Some(idx) = pane.tab_index(&term_target.tab_id)
            {
                pane.active_tab_index = idx;
            }
            if let Some(window) = self.windows.get_mut(&window_id) {
                window.set_active_pane_id(&term_target.pane_id);
            }
            self.clear_visible_command_outcomes();
            self.notify_model(false);
            return Some((term_target, false));
        }
        let new_pane = self.split_plain_terminal_below(&active_pane, 65.0)?;
        let new_tab = self.panes.get(&new_pane)?.active_tab()?.id.clone();
        Some((TerminalTarget::new(new_pane, new_tab), true))
    }

    /// True when `tab` renders a live Ghostty PTY terminal (plain shell or running/ready
    /// non-chat CLI/TUI agent; stopped dedicated agents have no live PTY).
    pub fn is_terminal_surface_tab(&self, tab: &PaneTab) -> bool {
        match tab.pane_type {
            PaneType::Terminal => true,
            PaneType::Agent => {
                (!tab.is_chat() || tab.remote.is_some())
                    && tab.agent.as_ref().is_none_or(|a| a.status != soprano_types::AgentStatus::Stopped)
            }
            PaneType::Browser => false,
        }
    }

    /// True when the active tab of `pane_id` renders a Ghostty PTY terminal.
    pub fn is_terminal_surface_pane(&self, pane_id: &str) -> bool {
        self.panes
            .get(pane_id)
            .and_then(PaneState::active_tab)
            .is_some_and(|tab| self.is_terminal_surface_tab(tab))
    }

    /// Splits a plain Ghostty terminal pane below `pane_id` with `first_percent` given to the
    /// existing pane (so `65.0` gives the new terminal 35% height). Always creates a shell,
    /// never clones an agent, and inherits cwd and remote machine.
    pub fn split_plain_terminal_below(&mut self, pane_id: &str, first_percent: f64) -> Option<String> {
        let source = self.panes.get(pane_id)?.active_tab()?.clone();
        let window_id = self.window_id_containing_pane(pane_id)?;
        let window = self.windows.get(&window_id)?;
        let layout_tab_index = window.tab_index_containing_pane(pane_id)?;
        if window.tabs()[layout_tab_index].layout.as_ref().map_or(0, SplitNode::leaf_count)
            >= Self::MAX_PANES_PER_TAB
        {
            return None;
        }
        self.set_active_window(&window_id);
        if let Some(window) = self.windows.get_mut(&window_id) {
            window.activate_tab(layout_tab_index);
            window.set_active_pane_id(pane_id);
        }
        self.exit_maximize();

        let new_pane_id = self.next_pane_id();
        let new_tab_id = self.next_tab_id();
        let mut new_tab = PaneTab::new(&new_tab_id, PaneType::Terminal, "Terminal");
        new_tab.cwd = source.cwd.clone();
        if source.pane_type != PaneType::Browser {
            new_tab.remote = source.remote.as_ref().map(|remote| Remote::on(&remote.machine));
        }
        self.panes.insert(new_pane_id.clone(), PaneState::new(&new_pane_id, vec![new_tab]));

        let inserted = self.windows.get_mut(&window_id).is_some_and(|window| {
            window.insert_split_with_percentage(
                pane_id,
                &new_pane_id,
                SplitDirection::Vertical,
                first_percent,
            )
        });
        if !inserted {
            self.panes.remove(&new_pane_id);
            return None;
        }
        self.set_active_pane_id(&new_pane_id);
        self.notify_model(true);
        Some(new_pane_id)
    }

    pub fn is_plain_terminal_pane(&self, pane_id: &str) -> bool {
        self.panes
            .get(pane_id)
            .and_then(PaneState::active_tab)
            .is_some_and(|tab| tab.pane_type == PaneType::Terminal && tab.agent.is_none())
    }

    fn find_room_terminal_target_in(
        &self,
        window_id: &str,
        tab_index: usize,
        running_only: bool,
    ) -> Option<TerminalTarget> {
        let layout = self.windows.get(window_id)?.tabs().get(tab_index)?.layout.as_ref()?;
        for pane_id in layout.ordered_leaf_ids() {
            let Some(pane) = self.panes.get(&pane_id) else { continue };
            if let Some(tab) = pane.active_tab()
                && tab.pane_type == PaneType::Terminal
                && tab.agent.is_none()
                && (!running_only || self.is_running_command(tab, &pane_id))
            {
                return Some(TerminalTarget::new(&pane_id, &tab.id));
            }
        }
        for pane_id in layout.ordered_leaf_ids() {
            let Some(pane) = self.panes.get(&pane_id) else { continue };
            for tab in &pane.tabs {
                if tab.pane_type == PaneType::Terminal
                    && tab.agent.is_none()
                    && (!running_only || self.is_running_command(tab, &pane_id))
                {
                    return Some(TerminalTarget::new(&pane_id, &tab.id));
                }
            }
        }
        None
    }

    fn find_idle_room_terminal_target(
        &self,
        window_id: &str,
        tab_index: usize,
        is_busy_surface: &dyn Fn(&TerminalTarget) -> bool,
    ) -> Option<TerminalTarget> {
        let layout = self.windows.get(window_id)?.tabs().get(tab_index)?.layout.as_ref()?;
        for pane_id in layout.ordered_leaf_ids() {
            let Some(pane) = self.panes.get(&pane_id) else { continue };
            if let Some(tab) = pane.active_tab()
                && tab.pane_type == PaneType::Terminal
                && tab.agent.is_none()
                && !self.is_running_command(tab, &pane_id)
            {
                let target = TerminalTarget::new(&pane_id, &tab.id);
                if !is_busy_surface(&target) {
                    return Some(target);
                }
            }
        }
        for pane_id in layout.ordered_leaf_ids() {
            let Some(pane) = self.panes.get(&pane_id) else { continue };
            for tab in &pane.tabs {
                if tab.pane_type == PaneType::Terminal
                    && tab.agent.is_none()
                    && !self.is_running_command(tab, &pane_id)
                {
                    let target = TerminalTarget::new(&pane_id, &tab.id);
                    if !is_busy_surface(&target) {
                        return Some(target);
                    }
                }
            }
        }
        None
    }

    /// Focuses one pane tab. `reveal_in_sidebar` unfolds the window group the sidebar lists it
    /// under, for jumps from outside the sidebar such as the Agent Dashboard; clicks inside a
    /// pane leave the sidebar as it is.
    pub fn focus_tab(&mut self, pane_id: &str, tab_id: &str, reveal_in_sidebar: bool) {
        let Some(index) = self.panes.get(pane_id).and_then(|pane| pane.tab_index(tab_id)) else { return };
        let Some(window_id) = self.window_id_containing_pane(pane_id) else { return };

        let mut unfolded = false;
        if let Some(window) = self.windows.get_mut(&window_id)
            && reveal_in_sidebar
            && window.is_sidebar_collapsed
        {
            window.is_sidebar_collapsed = false;
            unfolded = true;
        }
        let is_already_focused = self.active_window_id == window_id
            && self.windows.get(&window_id).is_some_and(|window| {
                window.layout().is_some_and(|layout| layout.contains_leaf(pane_id))
                    && window.active_pane_id() == pane_id
            })
            && self.panes.get(pane_id).is_some_and(|pane| pane.active_tab_index == index);
        if is_already_focused {
            let cleared = self.clear_attention_without_notification(pane_id);
            if cleared || unfolded {
                self.notify_model(false);
            }
            return;
        }
        let (window_changed, layout_tab_changed) = self.bring_pane_forward(&window_id, pane_id);
        if self.maximized_pane_id().is_some_and(|maximized| maximized != pane_id) {
            self.exit_maximize();
        }
        if let Some(pane) = self.panes.get_mut(pane_id) {
            pane.active_tab_index = index;
        }
        self.record_last_agent_in_room(pane_id, tab_id);
        self.clear_attention_without_notification(pane_id);
        self.clear_outcomes_in_pane(pane_id);
        self.notify_model(window_changed || layout_tab_changed);
    }

    /// Moves focus to the pane bordering the focused one in `direction`, wrapping to the far
    /// side of its row or column when there is none.
    pub fn navigate_to_pane(&mut self, direction: NavigationDirection) {
        let Some(layout) = self.layout().cloned() else { return };
        self.exit_maximize();
        let active = self.active_pane_id().to_owned();
        if let Some(target) =
            layout.adjacent_pane(&active, direction).or_else(|| layout.wrapping_pane(&active, direction))
        {
            self.set_active_pane_id(&target);
            if let Some(tab_id) =
                self.panes.get(&target).and_then(PaneState::active_tab).map(|t| t.id.clone())
            {
                self.record_last_agent_in_room(&target, &tab_id);
            }
            self.clear_visible_command_outcomes();
        }
        self.notify_model(false);
    }

    // MARK: - Resizing

    /// Sets the visible layout's split at `path` to `percentage` (clamped to 10…90).
    pub fn set_split_percentage(&mut self, path: &[SplitBranchSide], percentage: f64) {
        let changed = self
            .windows
            .get_mut(&self.active_window_id)
            .is_some_and(|window| window.set_split_percentage(path, percentage));
        if changed {
            self.notify_model(false);
        }
    }

    /// Grows or shrinks the focused pane by `tick_percent` along `direction`'s axis, using the
    /// nearest enclosing split on that axis.
    pub fn resize_pane(&mut self, direction: NavigationDirection, tick_percent: f64) {
        let Some(layout) = self.layout().cloned() else { return };
        let Some(path) = layout.path_to(self.active_pane_id()) else { return };
        self.exit_maximize();

        let axis =
            if direction.is_horizontal() { SplitDirection::Horizontal } else { SplitDirection::Vertical };
        let delta = if matches!(direction, NavigationDirection::Left | NavigationDirection::Up) {
            -tick_percent
        } else {
            tick_percent
        };

        // Walk up the path to find a split with the matching axis.
        for depth in (0..path.len()).rev() {
            let ancestor = &path[..depth];
            let matches_axis = matches!(layout.node_at(ancestor), Some(SplitNode::Split(branch)) if branch.direction == axis);
            if !matches_axis {
                continue;
            }
            let adjusted = self
                .windows
                .get_mut(&self.active_window_id)
                .is_some_and(|window| window.adjust_split(ancestor, delta));
            if adjusted {
                self.notify_model(false);
            }
            return;
        }
    }

    // MARK: - Layout

    /// Replaces the visible layout, keeping focus on a pane that is in it.
    pub fn set_layout(&mut self, layout: Option<SplitNode>) {
        self.exit_maximize();
        let active = self.active_pane_id().to_owned();
        let new_active = layout
            .as_ref()
            .filter(|layout| layout.path_to(&active).is_none())
            .map(|layout| layout.first_leaf().to_owned());
        if let Some(window) = self.windows.get_mut(&self.active_window_id) {
            window.set_layout(layout);
            if let Some(pane_id) = new_active {
                window.set_active_pane_id(pane_id);
            }
        }
        self.notify_model(true);
    }

    // MARK: - Maximize

    /// Shows the focused pane full-size instead of the split tree, or ends that.
    pub fn toggle_maximize(&mut self) {
        if self.maximized_pane_id().is_some() {
            if let Some(window) = self.windows.get_mut(&self.active_window_id) {
                window.set_maximized_pane_id(None);
            }
            self.clear_visible_command_outcomes();
            self.notify_model(true);
            return;
        }
        if self.layout().map_or(0, SplitNode::leaf_count) <= 1
            || !self.panes.contains_key(self.active_pane_id())
        {
            return;
        }
        let active = self.active_pane_id().to_owned();
        if let Some(window) = self.windows.get_mut(&self.active_window_id) {
            window.set_maximized_pane_id(Some(active));
        }
        self.notify_model(true);
    }

    /// Explicitly sets or clears the active room's maximized pane.
    pub fn set_room_maximized_pane(&mut self, pane_id: Option<&str>) {
        let Some(layout_tab_id) = self.active_window().map(|w| w.active_tab().id.clone()) else {
            return;
        };
        self.set_layout_tab_maximized_pane(&layout_tab_id, pane_id);
    }

    /// Explicitly sets or clears `maximized_pane_id` on a specific `layout_tab_id` (even when
    /// another room is active), validating that the room has >1 pane and contains `pane_id`.
    pub fn set_layout_tab_maximized_pane(&mut self, layout_tab_id: &str, pane_id: Option<&str>) {
        let Some(window_id) = self.window_containing_layout_tab(layout_tab_id).map(|w| w.id.clone()) else {
            return;
        };
        let Some(tab_index) = self.windows.get(&window_id).and_then(|w| w.tab_index_of(layout_tab_id)) else {
            return;
        };
        let valid = pane_id.filter(|id| {
            self.panes.contains_key(*id)
                && self
                    .windows
                    .get(&window_id)
                    .and_then(|w| w.tabs().get(tab_index))
                    .and_then(|t| t.layout.as_ref())
                    .is_some_and(|layout| layout.leaf_count() > 1 && layout.contains_leaf(id))
        });
        let next = valid.map(str::to_owned);
        let changed =
            self.windows.get_mut(&window_id).and_then(|w| w.tab_mut(tab_index)).is_some_and(|tab| {
                if tab.maximized_pane_id == next {
                    return false;
                }
                if let Some(ref id) = next {
                    tab.active_pane_id = id.clone();
                }
                tab.maximized_pane_id = next;
                true
            });
        if changed {
            self.clear_visible_command_outcomes();
            self.notify_model(true);
        }
    }

    // MARK: - Pane tabs

    /// Adds a tab to `pane_id` (at most [`PaneState::MAX_TABS_PER_PANE`]) in the directory of
    /// its active tab, and shows it.
    pub fn add_tab_to_pane(
        &mut self,
        pane_id: &str,
        pane_type: PaneType,
        profile_id: Option<&str>,
        content_kind: Option<&str>,
    ) -> Option<String> {
        let pane = self.panes.get(pane_id)?;
        let window_id = self.window_id_containing_pane(pane_id)?;
        if pane.tabs.len() >= PaneState::MAX_TABS_PER_PANE {
            return None;
        }
        let source = pane.active_tab();
        let cwd = source.and_then(|tab| tab.cwd.clone());
        let remote = source
            .and_then(|tab| tab.remote.as_ref())
            .filter(|_| pane_type != PaneType::Browser)
            .map(|remote| Remote::on(&remote.machine));
        let tab_id = self.next_tab_id();
        let tab = Self::create_pane_tab(
            tab_id.clone(),
            TabSpec {
                pane_type,
                profile_id: profile_id.map(str::to_owned),
                cwd,
                content_kind: content_kind.map(str::to_owned),
                remote,
                ..TabSpec::default()
            },
        );
        let pane = self.panes.get_mut(pane_id)?;
        pane.tabs.push(tab);
        pane.active_tab_index = pane.tabs.len() - 1;
        let (window_changed, layout_tab_changed) = self.bring_pane_forward(&window_id, pane_id);
        self.record_last_agent_in_room(pane_id, &tab_id);
        self.notify_model(window_changed || layout_tab_changed);
        Some(tab_id)
    }

    /// Shows the pane's tab at `index` (clamped) and focuses the pane.
    pub fn switch_tab(&mut self, pane_id: &str, index: usize) {
        self.select_pane_tab(pane_id, |pane| index.min(pane.tabs.len() - 1));
    }

    /// Shows the pane's next tab, wrapping after the last.
    pub fn next_tab(&mut self, pane_id: &str) {
        self.select_pane_tab(pane_id, |pane| (pane.clamped_active_index() + 1) % pane.tabs.len());
    }

    /// Shows the pane's previous tab, wrapping before the first.
    pub fn prev_tab(&mut self, pane_id: &str) {
        self.select_pane_tab(pane_id, |pane| {
            (pane.clamped_active_index() + pane.tabs.len() - 1) % pane.tabs.len()
        });
    }

    fn select_pane_tab(&mut self, pane_id: &str, index: impl FnOnce(&PaneState) -> usize) {
        let Some(window_id) = self.window_id_containing_pane(pane_id) else { return };
        let Some(pane) = self.panes.get_mut(pane_id) else { return };
        if pane.tabs.is_empty() {
            return;
        }
        pane.active_tab_index = index(pane);
        let tab_id = pane.active_tab().map(|t| t.id.clone());
        let (window_changed, layout_tab_changed) = self.bring_pane_forward(&window_id, pane_id);
        if let Some(tab_id) = tab_id {
            self.record_last_agent_in_room(pane_id, &tab_id);
        }
        self.clear_attention_without_notification(pane_id);
        self.clear_visible_command_outcomes();
        self.notify_model(window_changed || layout_tab_changed);
    }

    /// Renames a pane tab. Line breaks become spaces; blank or unchanged titles are ignored.
    pub fn rename_tab(&mut self, pane_id: &str, tab_id: &str, title: &str) {
        let sanitized: String = title
            .chars()
            .map(|c| {
                if matches!(c, '\n' | '\u{0B}' | '\u{0C}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}') {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let sanitized = sanitized.trim();
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return };
        if sanitized.is_empty() || tab.title == sanitized {
            return;
        }
        tab.title = sanitized.to_owned();
        self.notify(WorkspaceChange::TabTitle(TerminalTarget::new(pane_id, tab_id)));
    }

    /// Records the directory the tab's shell reports.
    pub fn update_working_directory(&mut self, pane_id: &str, tab_id: &str, working_directory: &str) {
        if working_directory.is_empty() {
            return;
        }
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return };
        if tab.cwd.as_deref() == Some(working_directory) {
            return;
        }
        tab.cwd = Some(working_directory.to_owned());
        self.notify(WorkspaceChange::TabWorkingDirectory(TerminalTarget::new(pane_id, tab_id)));
    }

    /// Records a browser tab's committed location.
    pub fn update_browser_url(&mut self, pane_id: &str, tab_id: &str, url: &str) {
        if url.is_empty() {
            return;
        }
        let Some(tab) = self.tab_mut(pane_id, tab_id) else { return };
        if tab.pane_type != PaneType::Browser || tab.url.as_deref() == Some(url) {
            return;
        }
        tab.url = Some(url.to_owned());
        self.notify(WorkspaceChange::BrowserUrl(TerminalTarget::new(pane_id, tab_id)));
    }

    pub(super) fn tab_mut(&mut self, pane_id: &str, tab_id: &str) -> Option<&mut PaneTab> {
        self.panes.get_mut(pane_id)?.tabs.iter_mut().find(|tab| tab.id == tab_id)
    }
}
