//! Read-only views over the workspace the UI renders: pane order and hints, window search,
//! the Agent Dashboard entries (`AgentManager+Dashboard.swift`), tab badges and the status bar
//! location.

use std::time::SystemTime;

use soprano_types::{AgentCatalog, AgentConversation, AgentStatus, AgentWaitingReason};

use super::Workspace;
use crate::pane::{PaneState, PaneTab};
use crate::terminal_title;
use crate::window::WorkspaceWindowState;
use soprano_types::TerminalTarget;

/// A pane and the letters that jump to it (`⌃⇧` + key).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneShortcut {
    pub key: String,
    pub pane_id: String,
}

/// One agent tab as presented by the global monitoring dashboard.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentDashboardEntry {
    pub pane_id: String,
    pub tab_id: String,
    pub tab_title: String,
    pub window_title: String,
    pub profile_id: String,
    pub profile_name: String,
    pub status: AgentStatus,
    pub needs_attention: bool,
    pub started_at: Option<SystemTime>,
    pub cwd: Option<String>,
    pub session_name: Option<String>,
    /// The agent's own conversation, which locates the transcript the dashboard renders as a
    /// timeline.
    pub conversation: Option<AgentConversation>,
    /// A chat tab: it has no terminal, and replies go to its session.
    pub is_chat: bool,
    /// The tab is the agent's own, so Stop and Restart act on it. False for an agent that was
    /// typed into a terminal: that tab is the person's shell.
    pub owns_tab: bool,
    /// The branch the agent works on when it is not its repository's default; the dashboard
    /// fills it in from the shared branch monitor.
    pub branch: Option<String>,
    /// The machine the agent runs on; `cwd` is then a folder there and has no branch here.
    pub machine: Option<String>,
}

impl AgentDashboardEntry {
    /// `pane-3:tab-4`.
    pub fn id(&self) -> String {
        format!("{}:{}", self.pane_id, self.tab_id)
    }

    pub fn target(&self) -> TerminalTarget {
        TerminalTarget::new(&self.pane_id, &self.tab_id)
    }

    /// What the agent works on, as the sidebar names it: its task title without the CLI's
    /// brand and spinner, or its name before it has one.
    pub fn title(&self) -> String {
        terminal_title::display(&self.tab_title, self.cwd.as_deref(), Some(&self.profile_name))
    }

    /// `session ▸ window ▸ title`, for tooltips.
    pub fn location(&self) -> String {
        [self.session_name.clone(), Some(self.window_title.clone()), Some(self.title())]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ▸ ")
    }
}

/// The agents and running commands under one window or layout tab, for its badges and
/// tooltip. Stopped agents are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivitySummary {
    /// Status (and waiting reason) of each open agent, in pane and tab order.
    pub agents: Vec<(AgentStatus, Option<AgentWaitingReason>)>,
    pub running_commands: usize,
}

impl ActivitySummary {
    /// Badge order, most urgent first.
    pub const URGENCY_ORDER: [AgentStatus; 5] = [
        AgentStatus::Error,
        AgentStatus::Waiting,
        AgentStatus::Running,
        AgentStatus::Starting,
        AgentStatus::Idle,
    ];

    /// The first agent in [`Self::URGENCY_ORDER`]: the one the agent badge shows.
    pub fn most_urgent_agent(&self) -> Option<(AgentStatus, Option<AgentWaitingReason>)> {
        Self::URGENCY_ORDER
            .iter()
            .find_map(|status| self.agents.iter().find(|(agent_status, _)| agent_status == status).copied())
    }

    /// `2 agents: 1 working, 1 ready` for tooltips; `None` without agents.
    pub fn agents_summary(&self) -> Option<String> {
        if self.agents.is_empty() {
            return None;
        }
        let noun = if self.agents.len() == 1 { "agent" } else { "agents" };
        let counts: Vec<String> = Self::URGENCY_ORDER
            .iter()
            .filter_map(|status| {
                let count = self.agents.iter().filter(|(agent_status, _)| agent_status == status).count();
                (count > 0).then(|| format!("{count} {}", status.display_label().to_lowercase()))
            })
            .collect();
        Some(format!("{} {noun}: {}", self.agents.len(), counts.join(", ")))
    }

    /// `2 commands running` for tooltips; `None` when none is.
    pub fn running_commands_summary(&self) -> Option<String> {
        match self.running_commands {
            0 => None,
            1 => Some("1 command running".into()),
            count => Some(format!("{count} commands running")),
        }
    }

    /// `prefix — 1 agent: 1 working — 1 command running`: a tab's tooltip and accessibility
    /// label, e.g. with prefix `Window 1: Editor` or `Tab 2: server`.
    pub fn describe(&self, prefix: &str) -> String {
        let mut description = prefix.to_owned();
        for summary in [self.agents_summary(), self.running_commands_summary()].into_iter().flatten() {
            description.push_str(" — ");
            description.push_str(&summary);
        }
        description
    }
}

/// Outcome state for tucked/background terminal commands in a room (`>_` pill).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOutcome {
    Running,
    Succeeded,
    Failed,
    Finished,
}

/// Terminal summary for one `LayoutTab` ("room"), driving the `>_` pill on thread cards and the
/// 52 px thread header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomTerminalInfo {
    pub layout_tab_id: String,
    /// Number of non-agent terminal panes in this room.
    pub terminal_count: usize,
    /// Number of running shell commands across non-agent terminal panes in this room.
    pub running_commands: usize,
    /// Live running state or unseen completion outcome for tucked terminals.
    pub outcome: Option<CommandOutcome>,
    /// First non-agent terminal pane in this room, if any.
    pub primary_terminal_pane_id: Option<String>,
    /// True when the room has terminals that are currently hidden behind a maximized non-terminal pane.
    pub is_tucked: bool,
}

/// What kind of standalone non-agent room a sidebar row represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandaloneRoomKind {
    Terminal,
    Browser,
    Document,
}

/// A standalone room shown in the conditional `Terminals N ⌄` sidebar section: either an
/// agentless layout tab, or a room whose agents are all stopped while a command is still running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandaloneTerminalRoom {
    pub window_id: String,
    pub layout_tab_id: String,
    pub window_title: String,
    pub title: String,
    pub pane_id: String,
    pub tab_id: String,
    pub kind: StandaloneRoomKind,
    pub pane_count: usize,
    pub running_commands: usize,
    pub outcome: Option<CommandOutcome>,
    pub is_active: bool,
    /// True when this room also contains stopped agent(s) so the inbox can suppress duplicate
    /// Stopped rows for it while a dev server or script keeps running.
    pub has_stopped_agents: bool,
}

/// The focused location, for the status bar: `Session 1  /  Soprano  /  Claude · Tab 2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveLocation {
    pub session_name: String,
    pub window_title: String,
    /// The focused pane's active tab's title.
    pub pane_title: Option<String>,
    /// 1-based, only when the window has more than one layout tab.
    pub tab_number: Option<usize>,
}

impl ActiveLocation {
    /// The plain text the status bar shows.
    pub fn text(&self) -> String {
        let mut text = format!("{}  /  {}", self.session_name, self.window_title);
        if let Some(pane_title) = &self.pane_title {
            text.push_str("  /  ");
            text.push_str(pane_title);
        }
        if let Some(number) = self.tab_number {
            text.push_str(&format!(" · Tab {number}"));
        }
        text
    }
}

impl Workspace {
    // MARK: - Pane order and hints

    /// The window's panes, tab by tab, each tab in on-screen order.
    pub fn ordered_panes(&self, window_id: &str) -> Vec<&PaneState> {
        self.windows
            .get(window_id)
            .map(|window| window.ordered_pane_ids().iter().filter_map(|id| self.panes.get(id)).collect())
            .unwrap_or_default()
    }

    /// The first tab in `window_id`, in on-screen pane order and then tab order, whose search
    /// terms contain `query` case-insensitively. `None` for a blank query or no match.
    pub fn first_tab_matching(&self, window_id: &str, query: &str) -> Option<TerminalTarget> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return None;
        }
        self.ordered_panes(window_id).into_iter().find_map(|pane| {
            pane.tabs
                .iter()
                .find(|tab| tab.search_terms().iter().any(|term| term.to_lowercase().contains(&needle)))
                .map(|tab| TerminalTarget::new(&pane.id, &tab.id))
        })
    }

    /// Every pane of the session's windows, top to bottom, with its hint.
    pub fn pane_shortcut_assignments(&self) -> Vec<PaneShortcut> {
        let pane_ids: Vec<String> = self
            .active_session_windows()
            .into_iter()
            .flat_map(|window| self.ordered_panes(&window.id).into_iter().map(|pane| pane.id.clone()))
            .collect();
        Self::pane_hints(pane_ids.len())
            .into_iter()
            .zip(pane_ids)
            .map(|(key, pane_id)| PaneShortcut { key, pane_id })
            .collect()
    }

    /// `count` pane hints in list order, the way Vimium labels links: single letters while
    /// they last; past that, the last letters become the first key of two-letter hints (three
    /// past 400 panes), so every pane gets one and no hint starts another.
    pub fn pane_hints(count: usize) -> Vec<String> {
        const KEYS: &str = "bdefgimnopqrstuvwxyz";
        let letters: Vec<String> = KEYS.chars().map(String::from).collect();
        if count <= letters.len() {
            return letters.into_iter().take(count).collect();
        }
        // `capacity` hints of `length` letters exist; enough for `count`.
        let mut length = 1;
        let mut capacity = letters.len();
        while capacity < count {
            length += 1;
            capacity *= letters.len();
        }
        let mut shorter = vec![String::new()];
        for _ in 1..length {
            shorter = shorter
                .iter()
                .flat_map(|prefix| letters.iter().map(move |letter| format!("{prefix}{letter}")))
                .collect();
        }
        // Keep as many one-letter-shorter hints as still leave room for the rest; each of the
        // others becomes the start of `letters.len()` hints.
        let kept = (capacity - count) / (letters.len() - 1);
        let expanded = shorter[kept..]
            .iter()
            .flat_map(|prefix| letters.iter().map(move |letter| format!("{prefix}{letter}")));
        shorter[..kept].iter().cloned().chain(expanded).take(count).collect()
    }

    // MARK: - Agent Dashboard

    /// Every agent tab in stable visual workspace order (windows in creation order, panes tab
    /// by tab on screen, tabs in order), before the dashboard sorts them by urgency.
    pub fn agent_dashboard_entries(&self) -> Vec<AgentDashboardEntry> {
        self.sorted_windows()
            .into_iter()
            .flat_map(|window| {
                self.ordered_panes(&window.id).into_iter().flat_map(move |pane| {
                    pane.tabs.iter().filter_map(move |tab| self.dashboard_entry(tab, pane, window))
                })
            })
            .collect()
    }

    /// The dashboard entry for one tab, or `None` when the tab holds no agent. A title or
    /// directory change touches only its own tab, so the dashboard follows those without
    /// rebuilding the whole snapshot.
    pub fn agent_dashboard_entry(&self, target: &TerminalTarget) -> Option<AgentDashboardEntry> {
        let pane = self.panes.get(&target.pane_id)?;
        let tab = pane.tab(&target.tab_id)?;
        let window = self.window_containing_pane(&target.pane_id)?;
        self.dashboard_entry(tab, pane, window)
    }

    fn dashboard_entry(
        &self,
        tab: &PaneTab,
        pane: &PaneState,
        window: &WorkspaceWindowState,
    ) -> Option<AgentDashboardEntry> {
        let agent = tab.agent.as_ref()?;
        let profile = AgentCatalog::shared().profile(&agent.profile_id);
        // A machine's agent works in a folder there: neither the profile's nor this app's.
        let machine = tab.remote.as_ref().map(|remote| remote.machine.clone());
        let cwd = if machine.is_some() {
            tab.cwd.clone()
        } else {
            tab.cwd
                .clone()
                .or_else(|| profile.as_ref().and_then(|profile| profile.cwd.clone()))
                .or_else(|| std::env::current_dir().ok().map(|dir| dir.to_string_lossy().into_owned()))
        };
        Some(AgentDashboardEntry {
            pane_id: pane.id.clone(),
            tab_id: tab.id.clone(),
            tab_title: tab.title.clone(),
            window_title: window.title.clone(),
            profile_id: agent.profile_id.clone(),
            profile_name: profile.map_or_else(|| tab.title.clone(), |profile| profile.name),
            status: agent.status,
            needs_attention: agent.needs_attention,
            started_at: agent.started_at,
            cwd,
            session_name: self.terminal_sessions.get(&window.session_id).map(|session| session.name.clone()),
            conversation: agent.conversation.clone(),
            is_chat: tab.is_chat(),
            owns_tab: tab.pane_type == crate::PaneType::Agent,
            branch: None,
            machine,
        })
    }

    // MARK: - Badges

    /// The open agents and running commands in every tab of `window_id` (its window tab's
    /// badges).
    pub fn window_activity(&self, window_id: &str) -> ActivitySummary {
        self.activity(self.ordered_panes(window_id))
    }

    /// The open agents and running commands in one layout tab (its tab's badges).
    pub fn layout_tab_activity(&self, layout_tab_id: &str) -> ActivitySummary {
        let panes = self
            .window_containing_layout_tab(layout_tab_id)
            .and_then(|window| window.tab_index_of(layout_tab_id).map(|index| &window.tabs()[index]))
            .and_then(|tab| tab.layout.as_ref())
            .map(|layout| layout.ordered_leaf_ids().iter().filter_map(|id| self.panes.get(id)).collect())
            .unwrap_or_default();
        self.activity(panes)
    }

    fn activity(&self, panes: Vec<&PaneState>) -> ActivitySummary {
        let mut summary = ActivitySummary::default();
        for pane in panes {
            for tab in &pane.tabs {
                if let Some(agent) = tab.agent.as_ref().filter(|agent| agent.status != AgentStatus::Stopped) {
                    summary.agents.push((agent.status, agent.waiting_reason));
                }
                if self.is_running_command(tab, &pane.id) {
                    summary.running_commands += 1;
                }
            }
        }
        summary
    }

    // MARK: - Room terminal & standalone terminal queries

    /// The `LayoutTab` id holding `pane_id`.
    pub fn layout_tab_id_of_pane(&self, pane_id: &str) -> Option<&str> {
        let window = self.window_containing_pane(pane_id)?;
        let index = window.tab_index_containing_pane(pane_id)?;
        Some(window.tabs()[index].id.as_str())
    }

    /// The remembered last-focused agent `(pane_id, tab_id)` in `layout_tab_id`, falling back to
    /// the first agent in layout order. Used to route `ThreadHeader`, `⌘J` tucking, and terminal
    /// "Quote in reply" back to the right agent in multi-agent rooms.
    pub fn primary_agent_in_room(&self, layout_tab_id: &str) -> Option<TerminalTarget> {
        let window = self.window_containing_layout_tab(layout_tab_id)?;
        let index = window.tab_index_of(layout_tab_id)?;
        let layout_tab = &window.tabs()[index];
        let layout = layout_tab.layout.as_ref()?;
        if let Some(last) = &layout_tab.last_agent_target
            && layout.contains_leaf(&last.pane_id)
            && self
                .panes
                .get(&last.pane_id)
                .and_then(|p| p.tab(&last.tab_id))
                .is_some_and(|t| t.agent.is_some())
        {
            return Some(last.clone());
        }
        for pane_id in layout.ordered_leaf_ids() {
            let Some(pane) = self.panes.get(&pane_id) else { continue };
            if let Some(tab) = pane.active_tab().filter(|t| t.agent.is_some()) {
                return Some(TerminalTarget::new(&pane.id, &tab.id));
            }
            if let Some(tab) = pane.tabs.iter().find(|t| t.agent.is_some()) {
                return Some(TerminalTarget::new(&pane.id, &tab.id));
            }
        }
        None
    }

    /// Terminal summary for one `LayoutTab` ("room"). Counts every non-agent terminal tab across
    /// all panes (including mixed pane tabs).
    pub fn room_terminal_info(&self, layout_tab_id: &str) -> Option<RoomTerminalInfo> {
        let window = self.window_containing_layout_tab(layout_tab_id)?;
        let index = window.tab_index_of(layout_tab_id)?;
        let layout_tab = &window.tabs()[index];
        let layout = layout_tab.layout.as_ref()?;

        let mut terminal_count = 0usize;
        let mut running_commands = 0usize;
        let mut primary_terminal_pane_id = None;
        let mut unseen_outcome: Option<CommandOutcome> = None;

        for pane_id in layout.ordered_leaf_ids() {
            let Some(pane) = self.panes.get(&pane_id) else { continue };
            let mut pane_has_terminal = false;
            for tab in &pane.tabs {
                if tab.agent.is_some() || tab.pane_type != crate::PaneType::Terminal {
                    continue;
                }
                pane_has_terminal = true;
                let target = TerminalTarget::new(&pane.id, &tab.id);
                if self.is_running_command(tab, &pane.id) {
                    running_commands += 1;
                } else if let Some(&outcome) = self.last_command_outcomes.get(&target) {
                    unseen_outcome = match (unseen_outcome, outcome) {
                        (_, CommandOutcome::Failed) | (Some(CommandOutcome::Failed), _) => {
                            Some(CommandOutcome::Failed)
                        }
                        (None, other) => Some(other),
                        (Some(CommandOutcome::Finished), CommandOutcome::Succeeded) => {
                            Some(CommandOutcome::Succeeded)
                        }
                        (existing, _) => existing,
                    };
                }
            }
            if pane_has_terminal {
                terminal_count += 1;
                if primary_terminal_pane_id.is_none() {
                    primary_terminal_pane_id = Some(pane_id.clone());
                }
            }
        }

        let outcome = if running_commands > 0 { Some(CommandOutcome::Running) } else { unseen_outcome };
        let is_tucked = terminal_count > 0
            && layout_tab
                .maximized_pane_id
                .as_deref()
                .is_some_and(|max_id| !self.is_plain_terminal_pane(max_id));

        Some(RoomTerminalInfo {
            layout_tab_id: layout_tab_id.to_owned(),
            terminal_count,
            running_commands,
            outcome,
            primary_terminal_pane_id,
            is_tucked,
        })
    }

    /// Standalone rooms for the conditional `Terminals N ⌄` sidebar section:
    /// - Rooms with no agent tabs at all (manual shells, `nvim`, dev servers; browser/document
    ///   rooms carry their accurate [`StandaloneRoomKind`]), plus
    /// - Rooms whose agents are all `Stopped` while a shell command is still running.
    pub fn standalone_terminal_rooms(&self) -> Vec<StandaloneTerminalRoom> {
        let mut rooms = Vec::new();
        for window in self.active_session_windows() {
            let is_active_window = window.id == self.active_window_id;
            for (tab_idx, layout_tab) in window.tabs().iter().enumerate() {
                let Some(layout) = layout_tab.layout.as_ref() else { continue };
                let leaf_ids = layout.ordered_leaf_ids();
                let mut any_agent = false;
                let mut any_live_agent = false;
                let mut running_commands = 0usize;
                let mut first_terminal: Option<(String, String, String)> = None;
                let mut running_terminal: Option<(String, String, String)> = None;
                let mut agent_title: Option<String> = None;

                for pane_id in &leaf_ids {
                    let Some(pane) = self.panes.get(pane_id) else { continue };
                    for tab in &pane.tabs {
                        if let Some(agent) = tab.agent.as_ref() {
                            any_agent = true;
                            if agent.status != AgentStatus::Stopped {
                                any_live_agent = true;
                            }
                            if agent_title.is_none() {
                                agent_title =
                                    Some(terminal_title::display(&tab.title, tab.cwd.as_deref(), None));
                            }
                        } else if tab.pane_type == crate::PaneType::Terminal {
                            let label = terminal_title::display(&tab.title, tab.cwd.as_deref(), None);
                            if self.is_running_command(tab, pane_id) {
                                running_commands += 1;
                                if running_terminal.is_none() {
                                    running_terminal = Some((pane_id.clone(), tab.id.clone(), label.clone()));
                                }
                            }
                            if first_terminal.is_none() {
                                first_terminal = Some((pane_id.clone(), tab.id.clone(), label));
                            }
                        }
                    }
                }

                // Pure non-agent room, or stopped-agent room with a running command.
                let include = if !any_agent { true } else { !any_live_agent && running_commands > 0 };
                if !include {
                    continue;
                }

                let (pane_id, tab_id, term_title, kind) = if let Some((p, t, l)) =
                    running_terminal.or(first_terminal)
                {
                    (p, t, l, StandaloneRoomKind::Terminal)
                } else {
                    let fallback_pane = layout_tab.active_pane_id.clone();
                    let Some(pane) = self.panes.get(&fallback_pane) else { continue };
                    let Some(tab) = pane.active_tab() else { continue };
                    let kind =
                        if tab.is_diff() || tab.is_editor() || tab.is_markdown() || tab.is_file_preview() {
                            StandaloneRoomKind::Document
                        } else if tab.pane_type == crate::PaneType::Browser {
                            StandaloneRoomKind::Browser
                        } else {
                            StandaloneRoomKind::Terminal
                        };
                    let label = if tab.pane_type == crate::PaneType::Browser {
                        tab.title.clone()
                    } else {
                        terminal_title::display(&tab.title, tab.cwd.as_deref(), None)
                    };
                    (fallback_pane, tab.id.clone(), label, kind)
                };

                let title = if any_agent { agent_title.unwrap_or(term_title) } else { term_title };
                let outcome = self.room_terminal_info(&layout_tab.id).and_then(|info| info.outcome);
                rooms.push(StandaloneTerminalRoom {
                    window_id: window.id.clone(),
                    layout_tab_id: layout_tab.id.clone(),
                    window_title: window.title.clone(),
                    title,
                    pane_id,
                    tab_id,
                    kind,
                    pane_count: leaf_ids.len(),
                    running_commands,
                    outcome,
                    is_active: is_active_window && window.active_tab_index() == tab_idx,
                    has_stopped_agents: any_agent && !any_live_agent,
                });
            }
        }
        rooms
    }

    // MARK: - Status bar

    /// `session / window / pane` for the focused location, with the active tab when the window
    /// has more than one. `None` when nothing is open.
    pub fn active_location(&self) -> Option<ActiveLocation> {
        let window = self.active_window()?;
        Some(ActiveLocation {
            session_name: self
                .active_session()
                .map_or_else(|| "Session".to_owned(), |session| session.name.clone()),
            window_title: window.title.clone(),
            pane_title: self
                .panes
                .get(self.active_pane_id())
                .and_then(PaneState::active_tab)
                .map(|tab| tab.title.clone()),
            tab_number: (window.tabs().len() > 1).then(|| window.active_tab_index() + 1),
        })
    }
}
