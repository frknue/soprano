//! The dashboard's presentation rules without GPUI: how a thread is named and described, the
//! inbox's sections, search, folding and selection, what a new thread can start with, and what
//! the chat column enables and says for the selected thread.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use soprano_agents::{AgentDashboardSection, AgentDashboardSnapshot, DashboardEntryStatus};
use soprano_chat::AgentChatConfigOption;
use soprano_chat_ui::composer_logic::{MODEL_CATEGORY, THINKING_CATEGORY, option_of, option_title};
use soprano_model::{AgentDashboardEntry, chat_supports};
use soprano_platform::StateStore;
use soprano_types::{AgentCatalog, AgentProfile, AgentStatus, AgentWaitingReason, TerminalTarget};
use soprano_ui::status::StatusPillSpec;

/// One thread in the inbox: an agent tab of the workspace (with its notable branch filled in),
/// why it waits, the project it works in and since when it is in its status.
#[derive(Clone, Debug, PartialEq)]
pub struct DashboardEntry {
    pub entry: AgentDashboardEntry,
    pub waiting_reason: Option<AgentWaitingReason>,
    /// The project's folder name: what the monogram and the line over the title show.
    pub project: String,
    /// When the agent entered its status, as far as the app saw: Working counts from it, an
    /// idle thread shows how long ago it was.
    pub since: SystemTime,
}

impl DashboardEntryStatus for DashboardEntry {
    fn status(&self) -> AgentStatus {
        self.entry.status
    }

    fn needs_attention(&self) -> bool {
        self.entry.needs_attention
    }
}

impl DashboardEntry {
    pub fn id(&self) -> String {
        self.entry.id()
    }

    pub fn target(&self) -> TerminalTarget {
        self.entry.target()
    }

    pub fn status(&self) -> AgentStatus {
        self.entry.status
    }

    /// What the agent works on, as the sidebar names it.
    pub fn title(&self) -> String {
        self.entry.title()
    }

    /// The status pill ("Working 2m", Approval, Input, Failed, Done, Starting, Stopped); none
    /// for an idle thread, which shows a relative time instead.
    pub fn pill(&self) -> Option<StatusPillSpec> {
        let working_since = (self.entry.status == AgentStatus::Running).then_some(self.since);
        StatusPillSpec::of(self.entry.status, self.waiting_reason, working_since)
    }

    /// A thread with nothing for the person steps back in the list: one that works on its own
    /// or sits idle, unless it is the open one or asks for attention.
    pub fn is_receded(&self, selected: bool) -> bool {
        !selected
            && !self.entry.needs_attention
            && matches!(
                self.entry.status,
                AgentStatus::Running | AgentStatus::Starting | AgentStatus::Idle | AgentStatus::Stopped
            )
    }

    /// Whether the card has a line under the title: the machine it runs on or its branch.
    pub fn has_meta(&self) -> bool {
        self.entry.machine.is_some() || self.entry.branch.is_some()
    }

    /// The working directory with the home folder as `~`; on a machine, `machine:folder` as
    /// written there.
    pub fn abbreviated_path(&self, home: &Path) -> Option<String> {
        match (&self.entry.machine, self.entry.cwd.as_deref()) {
            (Some(machine), Some(cwd)) => Some(format!("{machine}:{cwd}")),
            (Some(machine), None) => Some(machine.clone()),
            (None, cwd) => cwd.map(|cwd| soprano_platform::paths::abbreviate_home_in(Path::new(cwd), home)),
        }
    }

    /// The row's tooltip: title, agent and session, location, path, branch and the open hint.
    pub fn row_tooltip(&self, home: &Path) -> String {
        let description = [Some(self.entry.profile_name.clone()), self.entry.session_name.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        [
            Some(self.title()),
            Some(description),
            Some(self.entry.location()),
            self.abbreviated_path(home),
            self.entry.branch.as_ref().map(|branch| format!("⎇ {branch}")),
            Some("Double-click to open it in its window".to_owned()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// The header's location chip tooltip: where the tab is, its folder, and what a click does.
    pub fn location_tooltip(&self, home: &Path) -> String {
        [
            Some(self.entry.location()),
            self.abbreviated_path(home),
            Some("Click to open it in its window".into()),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// Whether the search text finds this thread: in its title, project, agent or branch.
    pub fn matches(&self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        [
            Some(self.title()),
            Some(self.project.clone()),
            Some(self.entry.profile_name.clone()),
            self.entry.branch.clone(),
        ]
        .into_iter()
        .flatten()
        .any(|text| text.to_lowercase().contains(&needle))
    }
}

/// One line of the inbox.
#[derive(Clone, Debug, PartialEq)]
pub enum ListRow<'a> {
    /// "Working 3 ⌄".
    Header { section: AgentDashboardSection, count: usize, folded: bool },
    /// A thread as a card: project and status over the title, its branch under it.
    Card(&'a DashboardEntry),
    /// A stopped thread on one line.
    Slim(&'a DashboardEntry),
}

/// The inbox: threads under Needs you / Working / Ready / Stopped, the search that narrows
/// them, which sections are folded, and the open thread. The selection survives refreshes
/// while its agent exists and otherwise falls to the first thread.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentList {
    /// Every thread, most urgent first.
    entries: Vec<DashboardEntry>,
    selected: Option<String>,
    query: String,
    folded: HashSet<AgentDashboardSection>,
}

impl Default for AgentList {
    /// Stopped threads start folded away, like a shelf.
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            selected: None,
            query: String::new(),
            folded: HashSet::from([AgentDashboardSection::Stopped]),
        }
    }
}

impl AgentList {
    /// Whether `entries` (in workspace order) are exactly what the list already holds.
    pub fn holds(&self, entries: &[DashboardEntry]) -> bool {
        entries.len() == self.entries.len()
            && AgentDashboardSnapshot::new(entries.to_vec()).entries == self.entries
    }

    /// Takes a new set of entries (in workspace order; sorted by urgency here). Returns whether
    /// the selection moved to a different agent.
    pub fn update(&mut self, entries: Vec<DashboardEntry>) -> bool {
        self.entries = AgentDashboardSnapshot::new(entries).entries;
        let previous = self.selected.take();
        self.selected = match previous.as_ref() {
            Some(id) if self.entry(id).is_some() => previous.clone(),
            _ => self.entries.first().map(DashboardEntry::id),
        };
        previous != self.selected
    }

    /// The threads the search leaves, under their sections; empty sections are left out.
    pub fn sections(&self) -> Vec<(AgentDashboardSection, Vec<&DashboardEntry>)> {
        AgentDashboardSection::ALL
            .into_iter()
            .filter_map(|section| {
                let members: Vec<&DashboardEntry> = self
                    .entries
                    .iter()
                    .filter(|entry| {
                        AgentDashboardSection::of(*entry) == section && entry.matches(&self.query)
                    })
                    .collect();
                (!members.is_empty()).then_some((section, members))
            })
            .collect()
    }

    /// Every thread in urgency order, whatever the search and the folds hide.
    pub fn entries(&self) -> impl Iterator<Item = &DashboardEntry> {
        self.entries.iter()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn entry(&self, id: &str) -> Option<&DashboardEntry> {
        self.entries.iter().find(|entry| entry.id() == id)
    }

    pub fn selected_id(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub fn selected(&self) -> Option<&DashboardEntry> {
        self.selected.as_deref().and_then(|id| self.entry(id))
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn is_searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// Narrows the list to threads matching `query`; the open thread stays open.
    pub fn set_query(&mut self, query: &str) {
        self.query = query.to_owned();
    }

    pub fn is_folded(&self, section: AgentDashboardSection) -> bool {
        self.folded.contains(&section)
    }

    pub fn toggle_fold(&mut self, section: AgentDashboardSection) {
        if !self.folded.remove(&section) {
            self.folded.insert(section);
        }
    }

    /// The list top to bottom. A search shows its matches as cards without headers; otherwise
    /// each section has its header, a folded one keeps only the open thread, and stopped
    /// threads take one line each.
    pub fn rows(&self) -> Vec<ListRow<'_>> {
        let searching = self.is_searching();
        let mut rows = Vec::new();
        for (section, members) in self.sections() {
            if searching {
                rows.extend(members.into_iter().map(ListRow::Card));
                continue;
            }
            let folded = self.is_folded(section);
            rows.push(ListRow::Header { section, count: members.len(), folded });
            let slim = section == AgentDashboardSection::Stopped;
            for entry in members {
                if folded && self.selected.as_deref() != Some(entry.id().as_str()) {
                    continue;
                }
                rows.push(if slim { ListRow::Slim(entry) } else { ListRow::Card(entry) });
            }
        }
        rows
    }

    /// The threads the list shows, top to bottom: what ↑/↓ move through.
    pub fn visible(&self) -> Vec<&DashboardEntry> {
        self.rows()
            .into_iter()
            .filter_map(|row| match row {
                ListRow::Card(entry) | ListRow::Slim(entry) => Some(entry),
                ListRow::Header { .. } => None,
            })
            .collect()
    }

    /// The open thread's position among [`Self::rows`]; `None` while the search hides it.
    pub fn selected_row(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        self.rows().iter().position(|row| match row {
            ListRow::Card(entry) | ListRow::Slim(entry) => entry.id() == selected,
            ListRow::Header { .. } => false,
        })
    }

    /// Selects a thread; false when there is no such agent.
    pub fn select(&mut self, id: &str) -> bool {
        if self.entry(id).is_none() {
            return false;
        }
        self.selected = Some(id.to_owned());
        true
    }

    /// Moves the selection by `delta` shown threads, stopping at the ends; from a thread the
    /// list hides, to the first or last shown. False when the list shows none.
    pub fn move_selection(&mut self, delta: i32) -> bool {
        let visible: Vec<String> = self.visible().into_iter().map(DashboardEntry::id).collect();
        if visible.is_empty() {
            return false;
        }
        let last = visible.len() as i64 - 1;
        let current = self.selected.as_ref().and_then(|id| visible.iter().position(|shown| shown == id));
        let next = match current {
            Some(current) => (current as i64 + i64::from(delta)).clamp(0, last),
            None if delta < 0 => last,
            None => 0,
        };
        self.selected = Some(visible[next as usize].clone());
        true
    }
}

/// The agent a new thread starts with. One that serves a chat (omp) runs as one, so its
/// model and thinking level can be set from the composer; any other runs in its terminal.
/// The dashboard shows the conversation as a chat either way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentChoice {
    pub profile_id: String,
}

impl AgentChoice {
    /// Where the last choice is kept (app state).
    pub const STATE_KEY: &'static str = "soprano-agents-thread-agent";

    /// The agents of the catalog a thread can start with.
    pub fn all() -> Vec<Self> {
        Self::for_profiles(&AgentCatalog::shared().all())
    }

    /// The agents among `profiles` a thread can start with: those that take the thread's
    /// first message as they start, through their chat session or on their command line. The
    /// shell is not an agent, and a custom terminal agent or one behind a launch script would
    /// start without the message.
    pub fn for_profiles(profiles: &[AgentProfile]) -> Vec<Self> {
        profiles
            .iter()
            .filter(|profile| profile.id != "terminal")
            .filter(|profile| chat_supports(&profile.id) || profile.takes_launch_prompt())
            .map(|profile| Self { profile_id: profile.id.clone() })
            .collect()
    }

    /// The agent's name; its id when the catalog no longer lists it.
    pub fn name(&self) -> String {
        AgentCatalog::shared().profile(&self.profile_id).map_or_else(|| self.profile_id.clone(), |p| p.name)
    }

    /// The choice a draft opens with: the last one made while it can still be made, else omp,
    /// else the first agent there is.
    pub fn initial(store: &StateStore) -> Option<Self> {
        let all = Self::all();
        let remembered = store
            .get::<String>(Self::STATE_KEY)
            .map(|profile_id| Self { profile_id })
            .filter(|choice| all.contains(choice));
        let omp = Self { profile_id: "omp".into() };
        remembered.or_else(|| all.contains(&omp).then_some(omp)).or_else(|| all.into_iter().next())
    }

    pub fn remember(&self, store: &StateStore) {
        store.set(Self::STATE_KEY, &self.profile_id);
    }
}

/// A setting of its agent the composer offers beside the message: the model, and how hard it
/// thinks. Agents that run as a chat have them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadOption {
    Model,
    Thinking,
}

impl ThreadOption {
    /// In the order the composer shows them and a new thread applies them: the model decides
    /// which thinking levels there are.
    pub const ALL: [Self; 2] = [Self::Model, Self::Thinking];

    /// Where the settings the last thread of each agent started with are kept (app state).
    pub const STATE_KEY: &'static str = "soprano-agents-thread-options";

    /// The agent's setting among `options`, when it offers a choice.
    pub fn of(self, options: &[AgentChatConfigOption]) -> Option<&AgentChatConfigOption> {
        let category = match self {
            Self::Model => MODEL_CATEGORY,
            Self::Thinking => THINKING_CATEGORY,
        };
        option_of(options, category)
    }

    /// What its chip shows: "Claude Opus 5.5", "High".
    pub fn label(self, option: &AgentChatConfigOption) -> String {
        match self {
            Self::Model => option.current_name().to_owned(),
            Self::Thinking => option_title(option.current_name()),
        }
    }

    /// The settings among `options` a new thread starts with, as (option id, value).
    pub fn opening(options: &[AgentChatConfigOption]) -> Vec<(String, String)> {
        Self::ALL
            .iter()
            .filter_map(|kind| kind.of(options))
            .map(|option| (option.id.clone(), option.current_value.clone()))
            .collect()
    }

    /// Sets the option `id` to `value` where the agent offers that. Returns whether it did.
    pub fn choose(options: &mut [AgentChatConfigOption], id: &str, value: &str) -> bool {
        let Some(option) = options.iter_mut().find(|option| option.id == id) else { return false };
        if !option.values.iter().any(|offered| offered.value == value) {
            return false;
        }
        option.current_value = value.to_owned();
        true
    }

    /// What the last thread of `profile_id` started with, as (option id, value).
    pub fn remembered(store: &StateStore, profile_id: &str) -> Vec<(String, String)> {
        store
            .get::<BTreeMap<String, Vec<(String, String)>>>(Self::STATE_KEY)
            .and_then(|mut all| all.remove(profile_id))
            .unwrap_or_default()
    }

    pub fn remember(store: &StateStore, profile_id: &str, opening: &[(String, String)]) {
        if opening.is_empty() {
            return;
        }
        let mut all: BTreeMap<String, Vec<(String, String)>> = store.get(Self::STATE_KEY).unwrap_or_default();
        all.insert(profile_id.to_owned(), opening.to_vec());
        store.set(Self::STATE_KEY, &all);
    }
}

/// A folder a new thread can work in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectChoice {
    pub name: String,
    pub path: String,
}

impl ProjectChoice {
    /// The folder at `path`, named after itself.
    pub fn at(path: impl Into<String>) -> Self {
        let path = path.into();
        let name = Path::new(&path)
            .file_name()
            .map_or_else(|| path.clone(), |name| name.to_string_lossy().into_owned());
        Self { name, path }
    }
}

/// Where a new thread's tab goes, under the draft's headline.
pub fn draft_destination(window_title: Option<&str>) -> String {
    match window_title {
        Some(title) => format!("Opens as a tab of “{title}”"),
        None => "Opens in a new window".to_owned(),
    }
}

/// What the composer asks for.
pub const PLACEHOLDER: &str = "Ask anything, @ to mention files";

/// Whether the newest turn is still going ("Working for", Thinking). An agent that waits on
/// the person shows its turn finished.
pub fn is_agent_working(status: Option<AgentStatus>) -> bool {
    matches!(status, Some(AgentStatus::Running | AgentStatus::Starting))
}

/// What the timeline says while it has no turn to show: that the agent is at work on a
/// message that has not reached its transcript yet, an invitation where the conversation can
/// be followed, else where to follow it.
pub fn timeline_empty_text(entry: &DashboardEntry, has_conversation: bool) -> String {
    let name = &entry.entry.profile_name;
    match entry.status() {
        AgentStatus::Starting if has_conversation || entry.entry.conversation.is_none() => {
            format!("{name} is starting…")
        }
        // Codex names its conversation only once its first turn has ended.
        AgentStatus::Running if has_conversation || entry.entry.conversation.is_none() => {
            format!("{name} is working…")
        }
        _ if has_conversation => "Send a message to start the conversation.".to_owned(),
        _ if entry.entry.conversation.is_none() => format!("{name} has not started a conversation yet."),
        _ => format!("{name}'s conversation cannot be read here. Open it in its window."),
    }
}

/// Messages go to a running, idle, waiting or failed agent that can take them.
pub fn can_reply(entry: Option<&DashboardEntry>, accepts_replies: bool) -> bool {
    accepts_replies
        && entry.is_some_and(|entry| {
            matches!(
                entry.entry.status,
                AgentStatus::Running | AgentStatus::Idle | AgentStatus::Waiting | AgentStatus::Error
            )
        })
}

/// How long an agent may be starting before the composer says to look at it: a CLI that asks
/// something first (whether to trust the folder, to log in) reports nothing until answered.
pub const SLOW_START: Duration = Duration::from_secs(20);

/// What the person should know before writing to the thread: why the composer cannot send,
/// or where what it sends ends up; empty otherwise.
pub fn composer_hint(entry: Option<&DashboardEntry>, accepts_replies: bool, now: SystemTime) -> &'static str {
    let Some(entry) = entry else { return "" };
    let approval = entry.waiting_reason == Some(AgentWaitingReason::Approval);
    match entry.entry.status {
        AgentStatus::Stopped => "Restart the agent to message it.",
        // Nothing runs for it yet: a thread of a restored workspace starts once it is shown.
        AgentStatus::Starting if !accepts_replies => "Open the agent in its window to start it.",
        AgentStatus::Starting if now.duration_since(entry.since).is_ok_and(|waited| waited >= SLOW_START) => {
            "Still starting. Open it in its window: it may be asking something there."
        }
        AgentStatus::Starting => "Waiting for the agent to become ready.",
        _ if !accepts_replies && entry.entry.is_chat => "Restart the agent to message it.",
        _ if !accepts_replies => "Open the agent in its window to start it.",
        // A terminal agent gets the message typed into whatever it shows, then Return.
        AgentStatus::Waiting if approval && !entry.entry.is_chat => {
            "Goes into its approval prompt as typed, then Return."
        }
        _ => "",
    }
}

/// The hint after a message the agent did not take.
pub const SEND_FAILED: &str = "Could not send to this agent.";

/// Which header controls work for the selected thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controls {
    /// The detailed work log (thinking, full commands and output).
    pub details: bool,
    pub open: bool,
    pub stop: bool,
    pub restart: bool,
    pub reply: bool,
}

impl Controls {
    pub fn new(entry: Option<&DashboardEntry>, has_conversation: bool, accepts_replies: bool) -> Self {
        let status = entry.map(|entry| entry.entry.status);
        let owns_tab = entry.is_some_and(|entry| entry.entry.owns_tab);
        Self {
            details: entry.is_some() && has_conversation,
            open: entry.is_some(),
            // An agent typed into a terminal lives in the person's shell: there is no tab of
            // its own to end or start again.
            stop: owns_tab && status.is_some_and(|status| status != AgentStatus::Stopped),
            restart: owns_tab && status.is_some_and(|status| status != AgentStatus::Starting),
            reply: can_reply(entry, accepts_replies),
        }
    }
}

/// Where the CLIs keep their transcripts and `~` folds to.
pub fn default_home() -> PathBuf {
    soprano_platform::paths::home_dir()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn entry(tab: &str, status: AgentStatus) -> DashboardEntry {
        DashboardEntry {
            entry: AgentDashboardEntry {
                pane_id: format!("pane-{tab}"),
                tab_id: tab.into(),
                tab_title: "Codex".into(),
                window_title: "Window 1".into(),
                profile_id: "codex".into(),
                profile_name: "Codex".into(),
                status,
                needs_attention: false,
                started_at: None,
                cwd: Some("/tmp/projects/storefront".into()),
                session_name: None,
                conversation: None,
                is_chat: false,
                owns_tab: true,
                branch: None,
                machine: None,
            },
            waiting_reason: None,
            project: "storefront".into(),
            since: SystemTime::UNIX_EPOCH,
        }
    }

    fn ids(list: &AgentList) -> Vec<String> {
        list.entries().map(|e| e.entry.tab_id.clone()).collect()
    }

    fn shown(list: &AgentList) -> Vec<String> {
        list.rows()
            .into_iter()
            .map(|row| match row {
                ListRow::Header { section, count, folded } => {
                    format!("{} {count}{}", section.title(), if folded { " ›" } else { "" })
                }
                ListRow::Card(entry) => format!("card {}", entry.entry.tab_id),
                ListRow::Slim(entry) => format!("slim {}", entry.entry.tab_id),
            })
            .collect()
    }

    #[test]
    fn a_thread_goes_by_its_agents_name_until_it_has_a_task() {
        let mut thread = entry("a", AgentStatus::Waiting);
        assert_eq!(thread.title(), "Codex");
        thread.entry.tab_title = "⠙ Fix the checkout total".into();
        assert_eq!(thread.title(), "Fix the checkout total");
    }

    #[test]
    fn a_thread_on_a_machine_names_it_ahead_of_its_folder_there() {
        let home = Path::new("/Users/me");
        let mut thread = entry("a", AgentStatus::Running);
        assert!(!thread.has_meta());
        thread.entry.machine = Some("vps".into());
        thread.entry.cwd = Some("/home/me/shop".into());
        assert!(thread.has_meta());
        assert_eq!(thread.abbreviated_path(home).as_deref(), Some("vps:/home/me/shop"));
        thread.entry.cwd = None;
        assert_eq!(thread.abbreviated_path(home).as_deref(), Some("vps"));
    }

    #[test]
    fn a_row_tooltip_names_the_task_agent_location_path_and_branch() {
        let mut thread = entry("a", AgentStatus::Waiting);
        let tooltip = thread.row_tooltip(Path::new("/Users/me"));
        assert!(tooltip.starts_with("Codex\nCodex\n"));
        assert!(tooltip.contains("/tmp/projects/storefront"));
        assert!(tooltip.ends_with("Double-click to open it in its window"));
        thread.entry.branch = Some("feat/refunds".into());
        assert!(thread.row_tooltip(Path::new("/Users/me")).contains("\n⎇ feat/refunds\n"));
    }

    #[test]
    fn a_working_thread_counts_its_time_and_an_idle_one_has_no_pill() {
        let since = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut working = entry("a", AgentStatus::Running);
        working.since = since;
        assert_eq!(
            working.pill().map(|pill| pill.text(since + Duration::from_secs(125))).as_deref(),
            Some("Working 2m")
        );
        let mut done = entry("b", AgentStatus::Waiting);
        done.waiting_reason = Some(AgentWaitingReason::TurnEnded);
        assert_eq!(done.pill().map(|pill| pill.label), Some("Done"));
        assert_eq!(entry("c", AgentStatus::Idle).pill(), None);
        assert_eq!(entry("d", AgentStatus::Stopped).pill().map(|pill| pill.label), Some("Stopped"));
    }

    #[test]
    fn threads_that_work_alone_or_sit_idle_step_back_unless_open_or_asking() {
        assert!(entry("a", AgentStatus::Running).is_receded(false));
        assert!(entry("a", AgentStatus::Idle).is_receded(false));
        assert!(!entry("a", AgentStatus::Idle).is_receded(true));
        assert!(!entry("a", AgentStatus::Waiting).is_receded(false));
        assert!(!entry("a", AgentStatus::Error).is_receded(false));
        let mut asking = entry("a", AgentStatus::Idle);
        asking.entry.needs_attention = true;
        assert!(!asking.is_receded(false));
    }

    #[test]
    fn status_changes_move_threads_into_urgency_order_and_keep_the_selection() {
        let mut list = AgentList::default();
        let running = |tab| entry(tab, AgentStatus::Running);
        assert!(list.update(vec![running("0"), running("1"), running("2")]));
        assert_eq!(ids(&list), ["0", "1", "2"]);
        assert_eq!(list.selected_id(), Some("pane-0:0"));

        let mut needs_you = running("2");
        needs_you.entry.status = AgentStatus::Waiting;
        assert!(!list.update(vec![running("0"), running("1"), needs_you, entry("3", AgentStatus::Starting)]));
        assert_eq!(ids(&list), ["2", "0", "1", "3"]);
        assert_eq!(shown(&list), ["Needs you 1", "card 2", "Working 3", "card 0", "card 1", "card 3"]);
        assert_eq!(list.selected_id(), Some("pane-0:0"));
    }

    #[test]
    fn the_selection_falls_to_the_first_thread_when_its_agent_goes_away() {
        let mut list = AgentList::default();
        list.update(vec![entry("0", AgentStatus::Running), entry("1", AgentStatus::Running)]);
        assert!(list.select("pane-1:1"));
        assert!(list.update(vec![entry("0", AgentStatus::Running)]));
        assert_eq!(list.selected_id(), Some("pane-0:0"));
        assert!(list.update(Vec::new()));
        assert_eq!(list.selected_id(), None);
        assert!(!list.select("pane-0:0"));
    }

    #[test]
    fn moving_the_selection_stops_at_both_ends() {
        let mut list = AgentList::default();
        assert!(!list.move_selection(1));
        list.update(vec![entry("0", AgentStatus::Running), entry("1", AgentStatus::Running)]);
        assert!(list.move_selection(1));
        assert_eq!(list.selected_id(), Some("pane-1:1"));
        list.move_selection(5);
        assert_eq!(list.selected_id(), Some("pane-1:1"));
        list.move_selection(-9);
        assert_eq!(list.selected_id(), Some("pane-0:0"));
    }

    #[test]
    fn stopped_threads_start_folded_on_one_line_each_and_a_fold_keeps_the_open_thread() {
        let mut list = AgentList::default();
        list.update(vec![
            entry("0", AgentStatus::Running),
            entry("1", AgentStatus::Stopped),
            entry("2", AgentStatus::Stopped),
        ]);
        assert_eq!(shown(&list), ["Working 1", "card 0", "Stopped 2 ›"]);
        // ↓ stays on the last thread the list shows.
        list.move_selection(1);
        assert_eq!(list.selected_id(), Some("pane-0:0"));

        list.toggle_fold(AgentDashboardSection::Stopped);
        assert_eq!(shown(&list), ["Working 1", "card 0", "Stopped 2", "slim 1", "slim 2"]);
        list.select("pane-2:2");
        assert_eq!(list.selected_row(), Some(4));
        list.toggle_fold(AgentDashboardSection::Stopped);
        assert_eq!(shown(&list), ["Working 1", "card 0", "Stopped 2 ›", "slim 2"]);

        list.toggle_fold(AgentDashboardSection::Working);
        assert_eq!(shown(&list), ["Working 1 ›", "Stopped 2 ›", "slim 2"]);
    }

    #[test]
    fn a_search_lists_its_matches_as_cards_without_headers_and_keeps_the_open_thread() {
        let mut list = AgentList::default();
        let mut payments = entry("1", AgentStatus::Stopped);
        payments.project = "payments".into();
        let mut branch = entry("2", AgentStatus::Waiting);
        branch.entry.branch = Some("feat/pay-later".into());
        list.update(vec![entry("0", AgentStatus::Running), payments, branch]);
        assert_eq!(list.selected_id(), Some("pane-2:2"));
        list.select("pane-0:0");

        list.set_query(" PAY ");
        assert!(list.is_searching());
        assert_eq!(shown(&list), ["card 2", "card 1"]);
        assert_eq!(list.selected_id(), Some("pane-0:0"));
        assert_eq!(list.selected_row(), None);
        // From the hidden open thread, ↓ lands on the first match and ↑ on the last.
        list.move_selection(1);
        assert_eq!(list.selected_id(), Some("pane-2:2"));
        list.select("pane-0:0");
        list.move_selection(-1);
        assert_eq!(list.selected_id(), Some("pane-1:1"));

        list.set_query("nothing like it");
        assert!(list.rows().is_empty());
        assert!(!list.move_selection(1));
        list.set_query("");
        assert_eq!(shown(&list), ["Needs you 1", "card 2", "Working 1", "card 0", "Stopped 1 ›", "slim 1"]);
    }

    #[test]
    fn a_thread_starts_with_any_built_in_agent() {
        let names: Vec<String> = AgentChoice::all().iter().map(AgentChoice::name).collect();
        assert_eq!(names, ["Codex", "Claude Code", "Open Code", "omp", "Antigravity", "Hermes"]);
    }

    #[test]
    fn agents_that_cannot_be_handed_a_first_message_are_not_offered() {
        use soprano_types::DefaultAgents;
        let custom = AgentProfile { id: "aider".into(), command: "aider".into(), ..DefaultAgents::codex() };
        let scripted_custom = AgentProfile {
            id: "custom-cli".into(),
            command: "custom-cli".into(),
            launch_script: Some("./start-custom.sh".into()),
            ..DefaultAgents::claude_code()
        };
        // Built-in chat-capable agents behind a script still serve their chat, which takes the
        // message itself.
        let scripted_omp = AgentProfile { launch_script: Some("./omp.sh".into()), ..DefaultAgents::omp() };
        let choices = AgentChoice::for_profiles(&[
            custom,
            scripted_custom,
            scripted_omp,
            DefaultAgents::terminal(),
            DefaultAgents::codex(),
        ]);
        assert_eq!(
            choices,
            [AgentChoice { profile_id: "omp".into() }, AgentChoice { profile_id: "codex".into() }]
        );
    }

    fn option(id: &str, category: &str, current: &str, values: &[&str]) -> AgentChatConfigOption {
        AgentChatConfigOption {
            id: id.into(),
            name: id.into(),
            category: Some(category.into()),
            current_value: current.into(),
            values: values
                .iter()
                .map(|value| soprano_chat::ConfigOptionValue {
                    value: (*value).into(),
                    name: value.rsplit('/').next().unwrap_or(value).into(),
                    detail: None,
                })
                .collect(),
        }
    }

    #[test]
    fn a_thread_offers_its_agents_model_and_thinking_level_and_starts_with_what_they_show() {
        let mut options = vec![
            option("mode", "mode", "default", &["default", "plan"]),
            option("thinking", "thought_level", "high", &["off", "low", "high"]),
            option("model", "model", "a/opus", &["a/opus", "a/haiku"]),
        ];
        let label = |kind: ThreadOption, options: &[AgentChatConfigOption]| {
            kind.of(options).map(|option| kind.label(option))
        };
        assert_eq!(label(ThreadOption::Model, &options).as_deref(), Some("opus"));
        assert_eq!(label(ThreadOption::Thinking, &options).as_deref(), Some("High"));

        assert!(ThreadOption::choose(&mut options, "model", "a/haiku"));
        // Not on offer: nothing changes.
        assert!(!ThreadOption::choose(&mut options, "model", "a/gone"));
        assert!(!ThreadOption::choose(&mut options, "speed", "fast"));
        // The model goes first; the mode is not the thread's to start with.
        assert_eq!(
            ThreadOption::opening(&options),
            [("model".to_owned(), "a/haiku".to_owned()), ("thinking".to_owned(), "high".to_owned())]
        );
        // A setting without a choice has no chip.
        assert_eq!(ThreadOption::Model.of(&[option("model", "model", "a/opus", &["a/opus"])]), None);
    }

    #[test]
    fn each_agent_remembers_what_its_last_thread_started_with() {
        let store = StateStore::in_memory();
        assert!(ThreadOption::remembered(&store, "omp").is_empty());
        let opening = vec![("model".to_owned(), "a/haiku".to_owned())];
        ThreadOption::remember(&store, "omp", &opening);
        // An agent without settings leaves the others' alone.
        ThreadOption::remember(&store, "codex", &[]);
        assert_eq!(ThreadOption::remembered(&store, "omp"), opening);
        assert!(ThreadOption::remembered(&store, "codex").is_empty());
    }

    #[test]
    fn a_draft_opens_with_omp_until_another_agent_is_remembered() {
        let store = StateStore::in_memory();
        assert_eq!(AgentChoice::initial(&store), Some(AgentChoice { profile_id: "omp".into() }));

        let codex = AgentChoice { profile_id: "codex".into() };
        codex.remember(&store);
        assert_eq!(AgentChoice::initial(&store), Some(codex));

        // A remembered agent that is gone gives way to the default, and so does what an
        // earlier build stored under the key.
        AgentChoice { profile_id: "retired".into() }.remember(&store);
        assert_eq!(AgentChoice::initial(&store).map(|choice| choice.name()).as_deref(), Some("omp"));
        store.set(AgentChoice::STATE_KEY, &("omp", true));
        assert_eq!(AgentChoice::initial(&store).map(|choice| choice.name()).as_deref(), Some("omp"));
    }

    #[test]
    fn the_draft_says_which_window_gets_the_tab() {
        assert_eq!(draft_destination(Some("storefront")), "Opens as a tab of “storefront”");
        assert_eq!(draft_destination(None), "Opens in a new window");
        assert_eq!(ProjectChoice::at("/tmp/projects/storefront").name, "storefront");
        assert_eq!(ProjectChoice::at("/").name, "/");
    }

    #[test]
    fn messages_need_an_agent_that_takes_them_and_is_not_starting_or_stopped() {
        for (status, can) in [
            (AgentStatus::Running, true),
            (AgentStatus::Idle, true),
            (AgentStatus::Waiting, true),
            (AgentStatus::Error, true),
            (AgentStatus::Starting, false),
            (AgentStatus::Stopped, false),
        ] {
            assert_eq!(can_reply(Some(&entry("a", status)), true), can, "{status:?}");
            assert!(!can_reply(Some(&entry("a", status)), false));
        }
        assert!(!can_reply(None, true));
    }

    #[test]
    fn the_composer_hint_explains_why_a_message_cannot_be_sent() {
        let thread = |status| entry("a", status);
        // `entry` has been in its status since the epoch.
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
        let hint = |entry: &DashboardEntry, accepts| composer_hint(Some(entry), accepts, now);
        assert_eq!(composer_hint(None, true, now), "");
        assert_eq!(hint(&thread(AgentStatus::Waiting), true), "");
        assert_eq!(hint(&thread(AgentStatus::Running), false), "Open the agent in its window to start it.");
        let mut chat = thread(AgentStatus::Running);
        chat.entry.is_chat = true;
        assert_eq!(hint(&chat, false), "Restart the agent to message it.");
        assert_eq!(hint(&thread(AgentStatus::Starting), true), "Waiting for the agent to become ready.");
        assert_eq!(hint(&thread(AgentStatus::Stopped), true), "Restart the agent to message it.");
    }

    #[test]
    fn a_thread_that_stays_starting_says_where_to_look() {
        let starting = entry("a", AgentStatus::Starting);
        // A CLI that asks whether to trust the folder reports nothing until it is answered.
        let later = SystemTime::UNIX_EPOCH + SLOW_START;
        assert_eq!(
            composer_hint(Some(&starting), true, later),
            "Still starting. Open it in its window: it may be asking something there."
        );
        // A thread of a restored workspace has not been started at all, chat or not; Restart
        // is not offered while it is starting.
        let mut chat = entry("a", AgentStatus::Starting);
        chat.entry.is_chat = true;
        for thread in [&starting, &chat] {
            assert_eq!(
                composer_hint(Some(thread), false, later),
                "Open the agent in its window to start it."
            );
        }
        assert!(!Controls::new(Some(&chat), false, false).restart);
    }

    #[test]
    fn a_reply_to_a_terminal_agent_that_asks_for_approval_says_where_it_goes() {
        let now = SystemTime::UNIX_EPOCH;
        let mut asking = entry("a", AgentStatus::Waiting);
        asking.waiting_reason = Some(AgentWaitingReason::Approval);
        assert_eq!(
            composer_hint(Some(&asking), true, now),
            "Goes into its approval prompt as typed, then Return."
        );
        // A chat's approval is answered in its own panel; a finished turn takes a message.
        asking.entry.is_chat = true;
        assert_eq!(composer_hint(Some(&asking), true, now), "");
        let mut done = entry("a", AgentStatus::Waiting);
        done.waiting_reason = Some(AgentWaitingReason::TurnEnded);
        assert_eq!(composer_hint(Some(&done), true, now), "");
    }

    #[test]
    fn an_empty_timeline_invites_a_message_or_says_where_the_conversation_is() {
        let mut thread = entry("a", AgentStatus::Idle);
        assert_eq!(timeline_empty_text(&thread, true), "Send a message to start the conversation.");
        assert_eq!(timeline_empty_text(&thread, false), "Codex has not started a conversation yet.");
        thread.entry.conversation = Some(soprano_types::AgentConversation::new("c1"));
        assert_eq!(
            timeline_empty_text(&thread, false),
            "Codex's conversation cannot be read here. Open it in its window."
        );
    }

    #[test]
    fn an_empty_timeline_of_an_agent_at_work_says_so_instead_of_asking_for_a_message() {
        // A new thread's first message is with the agent before its transcript shows it.
        assert_eq!(timeline_empty_text(&entry("a", AgentStatus::Starting), false), "Codex is starting…");
        assert_eq!(timeline_empty_text(&entry("a", AgentStatus::Starting), true), "Codex is starting…");
        assert_eq!(timeline_empty_text(&entry("a", AgentStatus::Running), true), "Codex is working…");
        // Codex names its conversation once its first turn has ended.
        assert_eq!(timeline_empty_text(&entry("a", AgentStatus::Running), false), "Codex is working…");
        let mut unreadable = entry("a", AgentStatus::Running);
        unreadable.entry.conversation = Some(soprano_types::AgentConversation::new("c1"));
        assert_eq!(
            timeline_empty_text(&unreadable, false),
            "Codex's conversation cannot be read here. Open it in its window."
        );
    }

    #[test]
    fn stop_needs_a_running_agent_and_restart_one_that_is_not_starting() {
        let stopped = Controls::new(Some(&entry("a", AgentStatus::Stopped)), false, true);
        assert!(!stopped.stop && stopped.restart && stopped.open && !stopped.reply && !stopped.details);
        let starting = Controls::new(Some(&entry("a", AgentStatus::Starting)), true, true);
        assert!(starting.stop && !starting.restart && starting.details);
        let none = Controls::new(None, true, true);
        assert!(!none.open && !none.stop && !none.restart && !none.details && !none.reply);
        // An agent typed into a terminal has no tab of its own to stop or start again.
        let mut typed = entry("a", AgentStatus::Running);
        typed.entry.owns_tab = false;
        let typed = Controls::new(Some(&typed), true, true);
        assert!(!typed.stop && !typed.restart && typed.open && typed.reply);
    }

    #[test]
    fn a_turn_is_still_going_while_its_agent_starts_or_runs() {
        assert!(is_agent_working(Some(AgentStatus::Starting)));
        assert!(!is_agent_working(Some(AgentStatus::Waiting)));
    }
}
