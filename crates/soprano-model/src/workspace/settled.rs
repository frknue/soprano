//! Settling and reopening agent threads: moves finished chats out of live panes onto the
//! lightweight [`SettledThread`] shelf and revives them on demand.

use soprano_types::{AgentCatalog, AgentConversation, AgentStatus, TerminalTarget};

use super::{CloseOutcome, CloseRequest, TabSpec, TerminalLifecycleAction, Workspace, WorkspaceEvent};
use crate::pane::{PaneContentKind, PaneState, PaneType, chat_supports};
use crate::session::ReferenceDate;
use crate::settled::SettledThread;
use crate::split_node::SplitNode;
use crate::window::{LayoutTab, WorkspaceWindowState};

/// Maximum settled threads retained on the shelf (older ones drop off; their transcripts remain
/// searchable in Session History).
pub const MAX_SETTLED_THREADS: usize = 200;

/// What [`Workspace::settle_agent`] did.
#[derive(Clone, Debug, PartialEq)]
pub enum SettleOutcome {
    /// The agent tab (and its room when no non-idle panes remained) was closed and its
    /// conversation recorded on the Settled shelf (`settled_id` is `None` when the agent had no
    /// resumable conversation with activity yet). `next_focus` is the active agent that received
    /// focus when the settled thread was active.
    Settled { settled_id: Option<String>, next_focus: Option<TerminalTarget> },
    /// The target was not found, did not hold an agent, or was an agent typed into a regular
    /// shell tab (`PaneType::Terminal`) rather than a dedicated agent tab.
    NotAnAgent,
    /// Remote agents (`tab.remote.is_some()`) cannot be settled onto the local Settled shelf.
    UnsupportedRemote,
    /// Closing the tab/room requires confirmation (e.g. a close-confirmation predicate asked).
    /// Replaying `request` via [`Workspace::force_close`] completes the full settlement.
    NeedsConfirmation { targets: Vec<TerminalTarget>, request: CloseRequest },
}

impl Workspace {
    /// Settled threads on the shelf, most recently settled first.
    pub fn settled_threads(&self) -> &[SettledThread] {
        &self.settled_threads
    }

    /// Look up one settled thread by id.
    pub fn settled_thread(&self, id: &str) -> Option<&SettledThread> {
        self.settled_threads.iter().find(|thread| thread.id == id)
    }

    /// Settles the dedicated local agent tab at `target`: stops its process, records a
    /// lightweight [`SettledThread`] when it has a resumable conversation with activity, closes
    /// the tab (and its room if only idle shells share it), and advances focus to the next active
    /// agent if `target` (or its closing room) was active.
    pub fn settle_agent(&mut self, target: &TerminalTarget, branch: Option<String>) -> SettleOutcome {
        self.settle_agent_with(target, branch, false)
    }

    pub(super) fn settle_agent_with(
        &mut self,
        target: &TerminalTarget,
        branch: Option<String>,
        force: bool,
    ) -> SettleOutcome {
        let Some(pane) = self.panes.get(&target.pane_id) else {
            return SettleOutcome::NotAnAgent;
        };
        let Some(tab) = pane.tab(&target.tab_id).cloned() else {
            return SettleOutcome::NotAnAgent;
        };
        // Only dedicated agent tabs (`owns_tab`) may be settled; an agent typed inside a user's
        // shell (`PaneType::Terminal`) owns no tab and settling must never close their shell.
        if tab.pane_type != PaneType::Agent {
            return SettleOutcome::NotAnAgent;
        }
        let Some(agent) = tab.agent.clone() else {
            return SettleOutcome::NotAnAgent;
        };
        if tab.remote.is_some() {
            return SettleOutcome::UnsupportedRemote;
        }
        let Some(window) = self.window_containing_pane(&target.pane_id) else {
            return SettleOutcome::NotAnAgent;
        };
        let window_title = window.title.clone();
        let session_name = self.terminal_sessions.get(&window.session_id).map(|session| session.name.clone());
        let layout_tab_id = self.layout_tab_id_of_pane(&target.pane_id).map(str::to_owned);

        // Close the entire room only when this pane has no other tabs and every sibling pane in
        // the room is an idle local shell (no other agent, no running command, no editor/browser).
        let close_room = layout_tab_id
            .as_deref()
            .filter(|_| pane.tabs.len() == 1)
            .is_some_and(|lt_id| self.room_siblings_are_all_idle_shells(lt_id, &target.pane_id));

        let active_pane_id = self.active_pane_id().to_owned();
        let target_is_focused = active_pane_id == target.pane_id
            && self
                .panes
                .get(&target.pane_id)
                .and_then(|p| p.active_tab())
                .is_some_and(|t| t.id == target.tab_id);
        let room_is_active_and_closing = close_room
            && layout_tab_id
                .as_deref()
                .is_some_and(|lt_id| self.layout_tab_id_of_pane(&active_pane_id) == Some(lt_id));
        let was_active = target_is_focused || room_is_active_and_closing;

        // Check close confirmation up front with a `CloseRequest::SettleAgent` so replaying
        // through `force_close` preserves full settlement semantics (shelf + Stop + focus).
        let confirm_targets = if close_room
            && let Some(lt_id) = layout_tab_id.as_deref()
            && let Some(window) = self.window_containing_layout_tab(lt_id)
            && let Some(index) = window.tab_index_of(lt_id)
        {
            let pane_ids = window.tabs()[index]
                .layout
                .as_ref()
                .map(|layout| layout.ordered_leaf_ids())
                .unwrap_or_default();
            self.targets_in_panes(&pane_ids)
        } else {
            vec![target.clone()]
        };
        if let Some(CloseOutcome::NeedsConfirmation { targets, request }) =
            self.confirmation_needed(confirm_targets, force, || CloseRequest::SettleAgent {
                target: target.clone(),
                branch: branch.clone(),
            })
        {
            return SettleOutcome::NeedsConfirmation { targets, request };
        }

        // Only record a settled thread when the conversation is valid, resumable, and has actual
        // history/activity (prevents untouched initialized ACP sessions with 0 turns from creating
        // empty settled rows).
        let has_history = agent.has_conversation_activity
            || agent.last_message.as_deref().is_some_and(|m| !m.trim().is_empty());
        let settled_record = has_history
            .then(|| {
                let conv = agent.conversation.clone()?;
                if !AgentConversation::valid_id(&conv.id) || !AgentConversation::supports(&agent.profile_id) {
                    return None;
                }
                let profile = AgentCatalog::shared().profile(&agent.profile_id);
                let profile_name = profile.map_or_else(|| tab.title.clone(), |p| p.name);
                let cwd = tab.cwd.clone().or_else(|| conv.cwd.clone());
                Some(SettledThread {
                    id: self.next_settled_id(),
                    title: tab.title.clone(),
                    window_title,
                    profile_id: agent.profile_id.clone(),
                    profile_name,
                    cwd,
                    session_name,
                    conversation: conv,
                    chat_options: agent.chat_options.clone(),
                    was_chat: tab.is_chat(),
                    settled_at: ReferenceDate::now(),
                    last_message: agent.last_message.clone(),
                    branch,
                })
            })
            .flatten();

        // Stop the agent process cleanly before tearing down the tab.
        self.events.push(WorkspaceEvent::Terminal(TerminalLifecycleAction::Stop(target.clone())));

        let close_request = if close_room && let Some(lt_id) = layout_tab_id {
            CloseRequest::LayoutTab(lt_id)
        } else {
            CloseRequest::PaneTab(target.clone())
        };
        let _ = self.force_close(close_request);

        let settled_id = settled_record.map(|record| {
            let id = record.id.clone();
            self.settled_threads.retain(|existing| {
                !(existing.profile_id == record.profile_id
                    && existing.conversation.id == record.conversation.id)
            });
            self.settled_threads.insert(0, record);
            if self.settled_threads.len() > MAX_SETTLED_THREADS {
                self.settled_threads.truncate(MAX_SETTLED_THREADS);
            }
            id
        });

        let next_focus = if was_active {
            if let Some(next) = self.next_active_agent_after_settle() {
                self.focus_agent_card(&next.pane_id, &next.tab_id);
                Some(next)
            } else {
                // If ordinary close fallback landed on a stopped agent while a neutral standalone
                // terminal room exists, move focus to that neutral room instead.
                let landed_on_stopped = self
                    .pane(self.active_pane_id())
                    .and_then(|p| p.active_tab())
                    .and_then(|t| t.agent.as_ref())
                    .is_some_and(|a| a.status == AgentStatus::Stopped);
                if landed_on_stopped
                    && let Some(neutral) =
                        self.standalone_terminal_rooms().into_iter().find(|room| !room.has_stopped_agents)
                {
                    self.focus_standalone_terminal_room(&neutral.layout_tab_id);
                }
                None
            }
        } else {
            None
        };

        self.notify_model(true);
        SettleOutcome::Settled { settled_id, next_focus }
    }

    /// Reopens a settled thread by `settled_id`, removing it from the Settled shelf. If a live
    /// tab is already running that exact `(profile_id, conversation.id)` (e.g. resumed via
    /// Session History), focuses the existing live tab instead of opening a duplicate; otherwise
    /// opens a live agent tab in the project's window restoring conversation, title, and saved
    /// chat options, and focuses it.
    pub fn reopen_settled_thread(
        &mut self,
        settled_id: &str,
        as_chat_override: Option<bool>,
    ) -> Option<TerminalTarget> {
        let index = self.settled_threads.iter().position(|thread| thread.id == settled_id)?;
        let settled = self.settled_threads[index].clone();
        if !AgentConversation::valid_id(&settled.conversation.id)
            || !AgentConversation::supports(&settled.profile_id)
        {
            return None;
        }
        let profile =
            AgentCatalog::shared().profile(&settled.profile_id).filter(|profile| profile.id != "terminal")?;

        // Deduplicate against live tabs: if this exact conversation is already open live, drop
        // the shelf entry, wake the live agent if it was stopped, and focus it instead of
        // spawning a second instance.
        if let Some(existing) = self.find_live_conversation(&settled.profile_id, &settled.conversation.id) {
            self.settled_threads.remove(index);
            if self
                .agent(&existing.pane_id, &existing.tab_id)
                .is_some_and(|a| a.status == AgentStatus::Stopped)
            {
                self.restart_agent(&existing);
            }
            self.focus_agent_card(&existing.pane_id, &existing.tab_id);
            return Some(existing);
        }

        let is_chat = as_chat_override.unwrap_or(settled.was_chat) && chat_supports(&profile.id);
        let cwd = settled
            .cwd
            .clone()
            .or_else(|| settled.conversation.cwd.clone())
            .or_else(|| self.local_place(None).cwd);

        self.settled_threads.remove(index);

        let pane_id = self.next_pane_id();
        let tab_id = self.next_tab_id();
        let mut tab = Self::create_pane_tab(
            tab_id.clone(),
            TabSpec {
                pane_type: PaneType::Agent,
                profile_id: Some(profile.id.clone()),
                cwd: cwd.clone(),
                title: Some(settled.title.clone()),
                content_kind: is_chat.then(|| PaneContentKind::CHAT.to_owned()),
                ..TabSpec::default()
            },
        );
        if let Some(agent) = tab.agent.as_mut() {
            agent.conversation = Some(settled.conversation);
            agent.chat_options = settled.chat_options;
            agent.last_message = settled.last_message;
            agent.has_conversation_activity = true;
        }
        let suggested = if !settled.window_title.trim().is_empty() {
            settled.window_title.clone()
        } else {
            Self::suggested_window_title(Some(&tab))
        };
        self.panes.insert(pane_id.clone(), PaneState::new(&pane_id, vec![tab]));
        let layout_tab = LayoutTab {
            id: self.next_layout_tab_id(),
            layout: Some(SplitNode::leaf(&pane_id)),
            active_pane_id: pane_id.clone(),
            maximized_pane_id: None,
            last_agent_target: Some(TerminalTarget::new(&pane_id, &tab_id)),
        };
        let existing_window = cwd.as_deref().and_then(|dir| self.window_working_on(&Self::project_root(dir)));
        match existing_window {
            Some(window_id) => {
                if let Some(window) = self.windows.get_mut(&window_id) {
                    window.add_tab(layout_tab);
                }
            }
            None => {
                let session_id = self.active_session_id().to_owned();
                let window_id = self.next_window_id();
                let title = self.unique_automatic_window_title(&suggested, None, Some(&session_id));
                self.windows.insert(
                    window_id.clone(),
                    WorkspaceWindowState::new(&window_id, &session_id, title, vec![layout_tab], 0),
                );
            }
        }
        let target = TerminalTarget::new(&pane_id, &tab_id);
        self.focus_agent_card(&target.pane_id, &target.tab_id);
        Some(target)
    }

    /// Removes one settled thread from the shelf (its on-disk transcript remains in History).
    pub fn remove_settled_thread(&mut self, settled_id: &str) -> bool {
        let before = self.settled_threads.len();
        self.settled_threads.retain(|thread| thread.id != settled_id);
        let removed = self.settled_threads.len() != before;
        if removed {
            self.notify_model(false);
        }
        removed
    }

    /// Clears every entry from the Settled shelf; returns how many were removed.
    pub fn clear_settled_threads(&mut self) -> usize {
        let count = self.settled_threads.len();
        if count > 0 {
            self.settled_threads.clear();
            self.notify_model(false);
        }
        count
    }

    fn next_settled_id(&mut self) -> String {
        loop {
            self.next_id += 1;
            let candidate = format!("settled-{}", self.next_id);
            if !self.settled_threads.iter().any(|t| t.id == candidate) {
                return candidate;
            }
        }
    }

    fn find_live_conversation(&self, profile_id: &str, conversation_id: &str) -> Option<TerminalTarget> {
        self.agent_dashboard_entries()
            .into_iter()
            .find(|entry| {
                entry.profile_id == profile_id
                    && entry.conversation.as_ref().is_some_and(|c| c.id == conversation_id)
            })
            .map(|entry| entry.target())
    }

    fn room_siblings_are_all_idle_shells(&self, layout_tab_id: &str, agent_pane_id: &str) -> bool {
        let Some(window) = self.window_containing_layout_tab(layout_tab_id) else {
            return false;
        };
        let Some(index) = window.tab_index_of(layout_tab_id) else {
            return false;
        };
        let Some(layout) = window.tabs()[index].layout.as_ref() else {
            return false;
        };
        layout.ordered_leaf_ids().into_iter().filter(|id| id != agent_pane_id).all(|pane_id| {
            let Some(pane) = self.panes.get(&pane_id) else { return true };
            pane.tabs.iter().all(|tab| {
                tab.pane_type == PaneType::Terminal
                    && tab.agent.is_none()
                    && tab.remote.is_none()
                    && tab.startup_command.is_none()
                    && !self.running_command_targets.contains(&TerminalTarget::new(&pane_id, &tab.id))
            })
        })
    }

    /// Best next active agent to focus after settling the active thread:
    /// Needs you (attention/waiting/error) → Ready (idle) → Working (running/starting), skipping
    /// Stopped agents.
    fn next_active_agent_after_settle(&self) -> Option<TerminalTarget> {
        let mut entries = self.agent_dashboard_entries();
        entries.retain(|entry| entry.status != AgentStatus::Stopped);
        entries.sort_by_key(|entry| {
            if entry.needs_attention {
                return 0u8;
            }
            match entry.status {
                AgentStatus::Waiting => 1,
                AgentStatus::Error => 2,
                AgentStatus::Idle => 3,
                AgentStatus::Running => 4,
                AgentStatus::Starting => 5,
                AgentStatus::Stopped => 6,
            }
        });
        entries.first().map(|entry| entry.target())
    }
}
