//! Subagents: the helper agents an agent started (Claude Code's Agent/Task tool, Codex's
//! spawn_agent, omp's task, OpenCode's subagent tool, Hermes' delegation, Antigravity's
//! invoke_subagent), found from the parent conversation's own data on disk, and what each of
//! them is doing right now. Antigravity keeps no transcript of a subagent's own, so its
//! subagents come from the parent's calls and their results, without steps.

mod discovery;

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{self, AtomicBool};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use chrono::Utc;
use soprano_types::SubagentState;

use crate::activity::{ActivityTone, AgentTimelineActivity, glyph};
use crate::store::{AgentTranscriptSource, AgentTranscriptStore};
use crate::timeline::{
    AgentTimeline, AgentTimelineItem, AgentTranscriptFormat, Date, TimelineItemKind, ToolCallState,
    first_line,
};
use discovery::{Discovered, Discovery, within};

/// One subagent of a parent conversation, with what it is doing.
#[derive(Clone, Debug, PartialEq)]
pub struct SubagentSnapshot {
    /// Unique within the parent conversation: Claude's agentId, Codex's child thread id, omp's
    /// task id (file stem), OpenCode's child session id, Hermes' child session id, Antigravity's
    /// invoke_subagent call id.
    pub id: String,
    /// What it is called: omp's task name ("ThemeScout"), Codex's nickname ("Ampere"),
    /// Claude's description, OpenCode's/Hermes' title.
    pub name: String,
    /// The agent definition it runs ("scout", "general-purpose", "explorer"), when known.
    pub agent_type: Option<String>,
    /// What it was asked to do, first line, when known and different from `name`.
    pub task: Option<String>,
    pub state: SubagentState,
    pub started_at: Option<Date>,
    /// When it stopped running; `None` while it runs.
    pub finished_at: Option<Date>,
    /// What it is doing now (Running) or how it ended (its last reply), from its transcript.
    pub activity: Option<AgentTimelineActivity>,
    /// Its latest steps, oldest first, at most [`SubagentMonitor::STEP_LIMIT`]: tool calls,
    /// replies and notices as one-liners (glyph, title, code, detail; no elapsed).
    pub steps: Vec<AgentTimelineActivity>,
    /// Whether its CLI keeps the subagent's own steps at all. Antigravity records only the
    /// delegation and its result in the parent, so its subagents never have steps.
    pub steps_recorded: bool,
    /// Whether this subagent's own transcript is available to open and read.
    pub has_transcript: bool,
    /// Provider profile id (`"claude-code"`, `"codex"`, `"agy"`, `"omp"`, `"opencode"`, `"hermes"`),
    /// when known (always set for Soprano-orchestrated subagents).
    pub profile_id: Option<String>,
    /// Short model display name (e.g. `"Opus 5.6"`, `"GPT-5.4"`), when known.
    pub model: Option<String>,
    /// Git branch this subagent runs on (e.g. `"feat/carousel"`, `"main"`, or its worktree branch).
    pub branch: Option<String>,
    /// Isolated git worktree path if this subagent was launched with `isolation: "worktree"`.
    pub worktree_path: Option<String>,
    /// `true` when spawned and managed live by Soprano's cross-provider orchestrator (supports
    /// live streaming timeline, interactive follow-up replies, and cancellation).
    pub is_orchestrated: bool,
    /// Concise final reply or verdict preview once completed.
    pub summary: Option<String>,
    /// Failure summary when `state == SubagentState::Failed`.
    pub error: Option<String>,
    /// Context tokens used and total context window size, when reported.
    pub context_usage: Option<(i64, i64)>,
}

impl SubagentSnapshot {
    /// Canonical ordering for subagent lists: running first, then newest start first.
    pub fn sort(snapshots: &mut [Self]) {
        snapshots.sort_by(order);
    }
}

type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// Finds the subagents of followed parent conversations and follows their transcripts. One
/// worker thread rediscovers subagents every `poll` interval (directory listings and small
/// SQLite queries) and follows the transcripts of running and recently finished ones
/// incrementally. Dropping the monitor stops its threads.
pub struct SubagentMonitor {
    shared: Arc<Shared>,
    on_change: Arc<Mutex<Option<ChangeCallback>>>,
    commands: Sender<Command>,
    stopped: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    state: Mutex<State>,
    /// Follows the transcripts of running and recently finished subagents, keyed by
    /// [`follow_key`].
    store: AgentTranscriptStore,
}

#[derive(Default)]
struct State {
    parents: HashMap<String, AgentTranscriptSource>,
    /// When `Some`, only these parent keys are currently working (`Running`/`Starting`);
    /// when `None` (default), all tracked parents are treated as active for fast polling.
    active_parents: Option<std::collections::HashSet<String>>,
    /// Each tracked parent's subagents as of the last discovery.
    found: HashMap<String, Vec<Discovered>>,
    /// How subagents whose transcripts are no longer followed ended, by [`follow_key`].
    settled: HashMap<String, Summary>,
    /// Subagents currently open for inspection (parent id → subagent id): their transcripts stay
    /// followed even after [`SubagentMonitor::RECENT`].
    pinned: HashMap<String, String>,
}

/// What a subagent's transcript says, for its snapshot.
#[derive(Clone, Debug, Default)]
struct Summary {
    activity: Option<AgentTimelineActivity>,
    steps: Vec<AgentTimelineActivity>,
}

enum Command {
    Discover,
    SyncFollow,
    Stop,
}

impl SubagentMonitor {
    /// Steps kept per subagent in a snapshot.
    pub const STEP_LIMIT: usize = 8;
    /// Finished subagents' transcripts stay followed this long after they finished.
    pub const RECENT: Duration = Duration::from_secs(10 * 60);
    pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

    /// A monitor reading the CLIs' data under the user's home directory, polling at
    /// [`DEFAULT_POLL_INTERVAL`](Self::DEFAULT_POLL_INTERVAL).
    pub fn new() -> Self {
        Self::with_home(dirs::home_dir().unwrap_or_default(), Self::DEFAULT_POLL_INTERVAL)
    }

    /// A monitor reading the CLIs' data under `home`, rediscovering subagents (and reading their
    /// transcripts) every `poll`.
    pub fn with_home(home: PathBuf, poll: Duration) -> Self {
        let on_change: Arc<Mutex<Option<ChangeCallback>>> = Arc::default();
        // A subagent's transcript holds one prompt, often a long one: its 2 MB tail is enough.
        let mut store = AgentTranscriptStore::with_minimum_prompts(home.clone(), 0);
        store.start_polling(poll);
        {
            let on_change = Arc::clone(&on_change);
            store.set_on_change(move |_| notify(&on_change));
        }
        let shared = Arc::new(Shared { state: Mutex::default(), store });
        let (commands, receiver) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let worker = Worker {
            shared: Arc::clone(&shared),
            on_change: Arc::clone(&on_change),
            stopped: Arc::clone(&stopped),
            discovery: Discovery::new(home, environment()),
            poll,
            followed: HashMap::new(),
        };
        let worker = std::thread::Builder::new()
            .name("soprano-subagents".into())
            .spawn(move || worker.run(receiver))
            .ok();
        Self { shared, on_change, commands, stopped, worker }
    }

    /// Called (on the worker thread) whenever any parent's subagent list or a subagent's
    /// activity changed.
    pub fn set_on_change(&self, callback: impl Fn() + Send + Sync + 'static) {
        *lock(&self.on_change) = Some(Arc::new(callback));
    }

    /// Follows the subagents of `parents` (keyed by the caller's id, e.g. a pane id) and
    /// forgets every other parent.
    pub fn track(&self, parents: HashMap<String, AgentTranscriptSource>) {
        {
            let mut state = lock(&self.shared.state);
            if state.parents == parents {
                return;
            }
            let State { parents: current, found, pinned, .. } = &mut *state;
            found.retain(|key, _| parents.get(key).is_some_and(|source| current.get(key) == Some(source)));
            pinned.retain(|key, _| parents.get(key).is_some_and(|source| current.get(key) == Some(source)));
            *current = parents;
        }
        let _ = self.commands.send(Command::Discover);
    }

    /// Reports which tracked parent keys are currently working (`Running`/`Starting`). When no
    /// parent is active and no subagent is running, discovery backs off to reduce idle disk and
    /// SQLite polls, resuming full-rate polling immediately when any parent becomes active.
    pub fn set_active_parents(&self, active: std::collections::HashSet<String>) {
        let changed = {
            let mut state = lock(&self.shared.state);
            let next = Some(active);
            if state.active_parents == next {
                false
            } else {
                state.active_parents = next;
                true
            }
        };
        if changed {
            let _ = self.commands.send(Command::Discover);
        }
    }

    /// Keeps one subagent of `parent` followed while the UI inspects its full transcript, even
    /// if it finished longer than [`RECENT`](Self::RECENT) ago. Pass `None` to stop pinning.
    pub fn pin(&self, parent: &str, id: Option<&str>) {
        {
            let mut state = lock(&self.shared.state);
            if state.pinned.get(parent).map(String::as_str) == id {
                return;
            }
            match id {
                Some(id) => {
                    state.pinned.insert(parent.to_owned(), id.to_owned());
                }
                None => {
                    state.pinned.remove(parent);
                }
            }
        }
        let _ = self.commands.send(Command::SyncFollow);
    }

    /// The followed transcript timeline of `parent`'s subagent `id`, when available.
    pub fn timeline(&self, parent: &str, id: &str) -> Option<AgentTimeline> {
        self.shared.store.timeline(&follow_key(parent, id))
    }

    /// The subagents of `parent` as of the last discovery: running ones first, then the rest,
    /// each group newest start first. Activity lines are timed against `now`.
    pub fn subagents(&self, parent: &str, now: Date) -> Vec<SubagentSnapshot> {
        let state = lock(&self.shared.state);
        let Some(found) = state.found.get(parent) else { return Vec::new() };
        let steps_recorded = state.parents.get(parent).is_some_and(|source| records_steps(source.format));
        let mut snapshots: Vec<SubagentSnapshot> = found
            .iter()
            .map(|subagent| {
                let key = follow_key(parent, &subagent.id);
                let summary = self
                    .shared
                    .store
                    .with_timeline(&key, |timeline| Summary::of(timeline, subagent.state, now))
                    .or_else(|| state.settled.get(&key).cloned())
                    .unwrap_or_default();
                let profile_id = state.parents.get(parent).map(|source| match source.format {
                    AgentTranscriptFormat::ClaudeCode => "claude-code",
                    AgentTranscriptFormat::Codex => "codex",
                    AgentTranscriptFormat::Omp => "omp",
                    AgentTranscriptFormat::OpenCode => "opencode",
                    AgentTranscriptFormat::Hermes => "hermes",
                    AgentTranscriptFormat::Agy => "agy",
                });
                SubagentSnapshot {
                    id: subagent.id.clone(),
                    name: subagent.name.clone(),
                    agent_type: subagent.agent_type.clone(),
                    task: subagent.task.clone(),
                    state: subagent.state,
                    started_at: subagent.started_at,
                    finished_at: subagent.finished_at,
                    activity: summary.activity.or_else(|| outcome_activity(subagent)),
                    steps: summary.steps,
                    steps_recorded,
                    has_transcript: subagent.source.is_some(),
                    profile_id: profile_id.map(str::to_owned),
                    model: None,
                    branch: None,
                    worktree_path: None,
                    is_orchestrated: false,
                    summary: subagent.outcome.clone(),
                    error: (subagent.state == SubagentState::Failed)
                        .then(|| subagent.outcome.clone())
                        .flatten(),
                    context_usage: None,
                }
            })
            .collect();
        snapshots.sort_by(order);
        snapshots
    }
}

/// Whether a CLI keeps its subagents' own transcripts.
fn records_steps(format: AgentTranscriptFormat) -> bool {
    format != AgentTranscriptFormat::Agy
}

/// How a subagent without a transcript of its own ended, from the result its parent recorded.
fn outcome_activity(subagent: &Discovered) -> Option<AgentTimelineActivity> {
    let outcome = subagent.outcome.clone()?;
    match subagent.state {
        SubagentState::Running => None,
        SubagentState::Failed => Some(AgentTimelineActivity::new(outcome, ActivityTone::Failed)),
        SubagentState::Done | SubagentState::Stopped => Some(AgentTimelineActivity {
            detail: Some(outcome),
            ..AgentTimelineActivity::new("Replied", ActivityTone::Idle)
        }),
    }
}

impl Default for SubagentMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SubagentMonitor {
    /// Never blocks the caller (the UI thread) on a discovery in progress: the worker is told to
    /// stop and left to finish on its own, dropping the transcript store when it does.
    fn drop(&mut self) {
        self.stopped.store(true, atomic::Ordering::SeqCst);
        let _ = self.commands.send(Command::Stop);
        self.worker.take();
    }
}

/// Running first, then the rest; each group newest start first.
fn order(a: &SubagentSnapshot, b: &SubagentSnapshot) -> Ordering {
    b.state
        .is_running()
        .cmp(&a.state.is_running())
        .then_with(|| b.started_at.cmp(&a.started_at))
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.id.cmp(&b.id))
}

/// The store key of one parent's subagent.
fn follow_key(parent: &str, id: &str) -> String {
    format!("{parent}\u{1f}{id}")
}

impl Summary {
    fn of(timeline: &AgentTimeline, state: SubagentState, now: Date) -> Self {
        Self {
            activity: AgentTimelineActivity::current(Some(timeline), state.agent_status(), now),
            steps: steps(timeline),
        }
    }
}

/// The last [`SubagentMonitor::STEP_LIMIT`] tool calls, replies and notices, oldest first.
fn steps(timeline: &AgentTimeline) -> Vec<AgentTimelineActivity> {
    let mut steps: Vec<AgentTimelineActivity> =
        timeline.items.iter().rev().filter_map(step).take(SubagentMonitor::STEP_LIMIT).collect();
    steps.reverse();
    steps
}

fn step(item: &AgentTimelineItem) -> Option<AgentTimelineActivity> {
    match &item.kind {
        TimelineItemKind::Prompt(_) | TimelineItemKind::Thinking(_) => None,
        TimelineItemKind::Tool(call) => {
            let tone = match call.state {
                ToolCallState::Running => ActivityTone::Working,
                ToolCallState::Failed => ActivityTone::Failed,
                ToolCallState::Succeeded | ToolCallState::Interrupted => ActivityTone::Idle,
            };
            let code = first_line(&call.summary);
            Some(AgentTimelineActivity {
                glyph: Some(glyph(call.state).into()),
                code: (!code.is_empty()).then_some(code),
                ..AgentTimelineActivity::new(call.name.clone(), tone)
            })
        }
        TimelineItemKind::Reply(text) => {
            let line = first_line(text);
            (!line.is_empty()).then(|| AgentTimelineActivity {
                detail: Some(line),
                ..AgentTimelineActivity::new("Replied", ActivityTone::Idle)
            })
        }
        TimelineItemKind::Notice { text, is_error } => {
            let line = first_line(text);
            let tone = if *is_error { ActivityTone::Failed } else { ActivityTone::Idle };
            (!line.is_empty()).then(|| AgentTimelineActivity::new(line, tone))
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn notify(on_change: &Mutex<Option<ChangeCallback>>) {
    let callback = lock(on_change).clone();
    if let Some(callback) = callback {
        callback();
    }
}

/// The variables that move the CLIs' data: `XDG_DATA_HOME` (OpenCode) and `HERMES_HOME`.
fn environment() -> HashMap<String, String> {
    ["XDG_DATA_HOME", "HERMES_HOME"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), std::env::var_os(key)?.into_string().ok()?)))
        .collect()
}

struct Worker {
    shared: Arc<Shared>,
    on_change: Arc<Mutex<Option<ChangeCallback>>>,
    /// Set when the monitor is dropped; checked between parents.
    stopped: Arc<AtomicBool>,
    discovery: Discovery,
    poll: Duration,
    /// The transcripts the store follows, by [`follow_key`].
    followed: HashMap<String, AgentTranscriptSource>,
}

impl Worker {
    /// How long to wait before the next discovery pass: `None` means no parents are tracked
    /// (park indefinitely with zero wakeups); full `self.poll` while any parent or subagent is
    /// actively running; relaxed interval when all tracked parents and subagents are idle.
    fn next_poll_interval(&self) -> Option<Duration> {
        let state = lock(&self.shared.state);
        if state.parents.is_empty() {
            return None;
        }
        let any_running_subagent =
            state.found.values().any(|list| list.iter().any(|sub| sub.state.is_running()));
        let any_active_parent = match &state.active_parents {
            None => true,
            Some(active) => state.parents.keys().any(|key| active.contains(key)),
        };
        if any_active_parent || any_running_subagent || self.poll < Duration::from_secs(1) {
            Some(self.poll)
        } else {
            Some(self.poll.saturating_mul(8).max(Duration::from_secs(15)))
        }
    }

    fn run(mut self, receiver: Receiver<Command>) {
        loop {
            let received = match self.next_poll_interval() {
                Some(interval) => receiver.recv_timeout(interval),
                None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let mut needs_discover = match received {
                Ok(Command::Discover) | Err(RecvTimeoutError::Timeout) => true,
                Ok(Command::SyncFollow) => false,
                Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            };
            // Requests queued meanwhile are covered by this pass.
            loop {
                match receiver.try_recv() {
                    Ok(Command::Discover) => needs_discover = true,
                    Ok(Command::SyncFollow) => {}
                    Ok(Command::Stop) | Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => break,
                }
            }
            let keep_going = if needs_discover { self.discover() } else { self.sync_follow() };
            if !keep_going {
                return;
            }
        }
    }

    /// Rediscovers every tracked parent's subagents, follows the running, recently finished, and
    /// pinned ones, and reports a visible change. False once the monitor is dropped.
    fn discover(&mut self) -> bool {
        let parents = lock(&self.shared.state).parents.clone();
        self.discovery.retain(|key| parents.contains_key(key));
        let now = Utc::now();
        let mut found = HashMap::with_capacity(parents.len());
        for (key, source) in &parents {
            if self.stopped.load(atomic::Ordering::SeqCst) {
                return false;
            }
            // A parent whose database could not be read keeps its last list (and with it what
            // is followed and settled) until a later poll reads it.
            if let Some(subagents) = self.discovery.discover(key, source, now) {
                found.insert(key.clone(), subagents);
            }
        }

        let (changed, follow) = {
            let mut state = lock(&self.shared.state);
            let mut changed = false;
            for (key, subagents) in found {
                // A parent untracked or replaced meanwhile waits for the discovery `track` asked
                // for.
                if state.parents.get(&key) != parents.get(&key) {
                    continue;
                }
                if state.found.get(&key) != Some(&subagents) {
                    state.found.insert(key, subagents);
                    changed = true;
                }
            }
            let follow = self.reconcile_follow(&mut state, now);
            (changed, follow)
        };

        self.apply_follow(follow, changed)
    }

    /// Updates which subagent transcripts the store follows after a pin change, without
    /// re-running filesystem or SQLite discovery.
    fn sync_follow(&mut self) -> bool {
        let now = Utc::now();
        let follow = {
            let mut state = lock(&self.shared.state);
            self.reconcile_follow(&mut state, now)
        };
        self.apply_follow(follow, false)
    }

    fn reconcile_follow(&self, state: &mut State, now: Date) -> HashMap<String, AgentTranscriptSource> {
        let follow: HashMap<String, AgentTranscriptSource> = state
            .found
            .iter()
            .flat_map(|(parent, subagents)| {
                let pinned = state.pinned.get(parent).map(String::as_str);
                subagents
                    .iter()
                    .filter(move |subagent| follows(subagent, now) || pinned == Some(subagent.id.as_str()))
                    .filter_map(|subagent| Some((follow_key(parent, &subagent.id), subagent.source.clone()?)))
            })
            .collect();
        let states: HashMap<String, SubagentState> = state
            .found
            .iter()
            .flat_map(|(parent, subagents)| {
                subagents.iter().map(move |subagent| (follow_key(parent, &subagent.id), subagent.state))
            })
            .collect();
        // Keep how the subagents leaving the store ended, while their timelines are there.
        for key in self.followed.keys().filter(|key| !follow.contains_key(*key)) {
            let Some(&subagent_state) = states.get(key) else { continue };
            if let Some(summary) =
                self.shared.store.with_timeline(key, |timeline| Summary::of(timeline, subagent_state, now))
            {
                state.settled.insert(key.clone(), summary);
            }
        }
        state.settled.retain(|key, _| states.contains_key(key) && !follow.contains_key(key));
        follow
    }

    fn apply_follow(&mut self, follow: HashMap<String, AgentTranscriptSource>, changed: bool) -> bool {
        if follow != self.followed {
            self.shared.store.track(follow.clone());
            self.followed = follow;
        }
        if self.stopped.load(atomic::Ordering::SeqCst) {
            return false;
        }
        if changed {
            notify(&self.on_change);
        }
        true
    }
}

/// A subagent's transcript is followed while it runs and for [`SubagentMonitor::RECENT`] after
/// it finished.
fn follows(subagent: &Discovered, now: Date) -> bool {
    subagent.source.is_some()
        && (subagent.state.is_running()
            || subagent.finished_at.is_some_and(|finished| within(finished, now, SubagentMonitor::RECENT)))
}
