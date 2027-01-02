//! The app-wide [`SubagentMonitor`]: follows the subagents of every agent tab with a known
//! conversation (terminal agents and chat panes alike, keyed by tab id) and notifies its
//! observers, on the main thread, whenever one of them changed.

use std::collections::{HashMap, HashSet};
use std::time::SystemTime;

use gpui::{App, Context, Entity, Subscription, Task};
use soprano_agents::{
    AgentTimeline, AgentTranscriptFormat, AgentTranscriptSource, SubagentMonitor, SubagentSnapshot,
};
use soprano_model::Workspace;

use crate::orchestrator::Orchestrator;
use crate::workspace::WorkspaceHandle;

pub struct SubagentFeed {
    monitor: SubagentMonitor,
    /// What the monitor follows, by tab id.
    sources: HashMap<String, AgentTranscriptSource>,
    /// Tabs that currently have an attached agent (`tab.agent.is_some()`).
    agent_tabs: HashSet<String>,
    /// Optional live cross-provider orchestrator whose subagents merge into every tab's feed.
    orchestrator: Option<Entity<Orchestrator>>,
    _workspace: Subscription,
    _orchestrator: Option<Subscription>,
    _changes: Task<()>,
}

impl SubagentFeed {
    pub fn new(workspace: &WorkspaceHandle, monitor: SubagentMonitor, cx: &mut Context<Self>) -> Self {
        // The monitor reports from its worker thread: hop onto the main thread to notify.
        let (changed, changes) = async_channel::unbounded::<()>();
        monitor.set_on_change(move || {
            let _ = changed.try_send(());
        });
        let task = cx.spawn(async move |this, cx| {
            while changes.recv().await.is_ok() {
                while changes.try_recv().is_ok() {}
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let subscription = cx.observe(&workspace.model, |feed, model, cx| feed.sync(&model, cx));
        let mut feed = Self {
            monitor,
            sources: HashMap::new(),
            agent_tabs: HashSet::new(),
            orchestrator: None,
            _workspace: subscription,
            _orchestrator: None,
            _changes: task,
        };
        let _ = feed.track(workspace.read(cx));
        feed
    }

    /// Connects the live [`Orchestrator`] so orchestrated subagents appear alongside native CLI
    /// subagents in every tab's feed and trigger change notifications.
    pub fn set_orchestrator(&mut self, orchestrator: Entity<Orchestrator>, cx: &mut Context<Self>) {
        let sub = cx.observe(&orchestrator, |_, _, cx| cx.notify());
        self.orchestrator = Some(orchestrator);
        self._orchestrator = Some(sub);
        cx.notify();
    }

    /// Synchronizes followed transcript sources with `workspace` immediately, clearing
    /// orchestrated subagents for any tab whose agent ended or switched to a different
    /// conversation, and notifies observers whenever the followed set changed.
    pub fn sync(&mut self, workspace: &Entity<Workspace>, cx: &mut Context<Self>) {
        let (sources_changed, reset_tabs) = self.track(workspace.read(cx));
        if !reset_tabs.is_empty()
            && let Some(orch) = self.orchestrator.clone()
        {
            cx.defer(move |cx| {
                orch.update(cx, |orch, cx| {
                    for tab_id in reset_tabs {
                        orch.clear_parent(&tab_id, cx);
                    }
                });
            });
        }
        if sources_changed {
            cx.notify();
        }
    }

    /// Follows every agent tab whose conversation is known; re-tracks only when that set changed.
    /// Returns whether `sources` changed and any tab ids whose agent session ended or changed
    /// conversation in place.
    fn track(&mut self, ws: &Workspace) -> (bool, Vec<String>) {
        let mut sources = HashMap::new();
        let mut active_parents = HashSet::new();
        let mut agent_tabs = HashSet::new();
        for tab in ws.panes().values().flat_map(|pane| &pane.tabs) {
            if let Some(agent) = tab.agent.as_ref() {
                agent_tabs.insert(tab.id.clone());
                if let Some(source) =
                    AgentTranscriptSource::new(&agent.profile_id, agent.conversation.as_ref())
                {
                    if matches!(
                        agent.status,
                        soprano_types::AgentStatus::Running | soprano_types::AgentStatus::Starting
                    ) {
                        active_parents.insert(tab.id.clone());
                    }
                    sources.insert(tab.id.clone(), source);
                }
            }
        }
        let mut reset_tabs: Vec<String> =
            self.agent_tabs.iter().filter(|tab_id| !agent_tabs.contains(*tab_id)).cloned().collect();
        for (tab_id, next_source) in &sources {
            if let Some(prev_source) = self.sources.get(tab_id)
                && prev_source.format == next_source.format
                && prev_source.format != AgentTranscriptFormat::Hermes
                && prev_source.conversation_id != next_source.conversation_id
            {
                reset_tabs.push(tab_id.clone());
            }
        }
        self.agent_tabs = agent_tabs;
        let sources_changed = sources != self.sources;
        if sources_changed {
            self.monitor.track(sources.clone());
            self.sources = sources;
        }
        self.monitor.set_active_parents(active_parents);
        (sources_changed, reset_tabs)
    }

    /// The subagents of the agent in tab `tab_id` (both live orchestrated subagents and native
    /// CLI subagents discovered on disk).
    pub fn subagents(&self, tab_id: &str, now: SystemTime, cx: &App) -> Vec<SubagentSnapshot> {
        let mut all =
            self.orchestrator.as_ref().map(|orch| orch.read(cx).subagents(tab_id)).unwrap_or_default();
        if self.sources.contains_key(tab_id) {
            all.extend(self.monitor.subagents(tab_id, now.into()));
        }
        SubagentSnapshot::sort(&mut all);
        all
    }

    /// Every followed tab that has subagents, by tab id.
    pub fn by_tab(&self, now: SystemTime, cx: &App) -> HashMap<String, Vec<SubagentSnapshot>> {
        let mut merged = self.orchestrator.as_ref().map(|orch| orch.read(cx).by_parent()).unwrap_or_default();
        for tab_id in self.sources.keys() {
            let native = self.monitor.subagents(tab_id, now.into());
            if !native.is_empty() {
                let entry = merged.entry(tab_id.clone()).or_default();
                entry.extend(native);
                SubagentSnapshot::sort(entry);
            }
        }
        merged
    }

    /// Keeps one subagent of `tab_id` followed while a chat view inspects its full transcript,
    /// even if it finished longer than [`SubagentMonitor::RECENT`] ago. Pass `None` to unpin.
    pub fn pin(&self, tab_id: &str, id: Option<&str>) {
        self.monitor.pin(tab_id, id);
    }

    /// The followed full transcript of `tab_id`'s subagent `id`, when loaded.
    pub fn timeline(&self, tab_id: &str, id: &str) -> Option<AgentTimeline> {
        if !self.sources.contains_key(tab_id) {
            return None;
        }
        self.monitor.timeline(tab_id, id)
    }
}
