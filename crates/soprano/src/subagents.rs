//! The app-wide [`SubagentMonitor`]: follows the subagents of every agent tab with a known
//! conversation (terminal agents and chat panes alike, keyed by tab id) and notifies its
//! observers, on the main thread, whenever one of them changed.

use std::collections::HashMap;
use std::time::SystemTime;

use gpui::{Context, Subscription, Task};
use soprano_agents::{AgentTimeline, AgentTranscriptSource, SubagentMonitor, SubagentSnapshot};
use soprano_model::Workspace;

use crate::workspace::WorkspaceHandle;

pub struct SubagentFeed {
    monitor: SubagentMonitor,
    /// What the monitor follows, by tab id.
    sources: HashMap<String, AgentTranscriptSource>,
    _workspace: Subscription,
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
        let subscription = cx.observe(&workspace.model, |feed, model, cx| feed.track(model.read(cx)));
        let mut feed = Self { monitor, sources: HashMap::new(), _workspace: subscription, _changes: task };
        feed.track(workspace.read(cx));
        feed
    }

    /// Follows every agent tab whose conversation is known; re-tracks only when that set changed.
    fn track(&mut self, ws: &Workspace) {
        let sources: HashMap<String, AgentTranscriptSource> = ws
            .panes()
            .values()
            .flat_map(|pane| &pane.tabs)
            .filter_map(|tab| {
                let agent = tab.agent.as_ref()?;
                let source = AgentTranscriptSource::new(&agent.profile_id, agent.conversation.as_ref())?;
                Some((tab.id.clone(), source))
            })
            .collect();
        if sources != self.sources {
            self.monitor.track(sources.clone());
            self.sources = sources;
        }
    }

    /// The subagents of the agent in tab `tab_id`, as of the monitor's last discovery.
    pub fn subagents(&self, tab_id: &str, now: SystemTime) -> Vec<SubagentSnapshot> {
        if !self.sources.contains_key(tab_id) {
            return Vec::new();
        }
        self.monitor.subagents(tab_id, now.into())
    }

    /// Every followed tab that has subagents, by tab id.
    pub fn by_tab(&self, now: SystemTime) -> HashMap<String, Vec<SubagentSnapshot>> {
        self.sources
            .keys()
            .filter_map(|tab_id| {
                let subagents = self.monitor.subagents(tab_id, now.into());
                (!subagents.is_empty()).then(|| (tab_id.clone(), subagents))
            })
            .collect()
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
