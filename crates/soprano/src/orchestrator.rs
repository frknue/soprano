//! Cross-provider agent orchestrator: spawns and manages live [`AgentChatSession`] subagents
//! across any installed provider (`claude-code`, `codex`, `agy`, `omp`, `opencode`, `hermes`),
//! with optional git worktree isolation, live timeline/composer inspection, follow-up messaging,
//! and completion notifications back to the parent thread.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use chrono::Utc;
use gpui::{App, AppContext as _, Context, EventEmitter, Task};
use serde_json::{Value, json};
use soprano_agents::activity::{ActivityTone, AgentTimelineActivity, glyph};
use soprano_agents::timeline::{Date, ToolCallState, first_line};
use soprano_agents::{ChatThread, SubagentSnapshot, TurnItemKind, TurnItemStatus};
use soprano_chat::{AgentChatEvent, AgentChatLaunch, AgentChatSession, ChatPhase};
use soprano_chat_ui::composer_logic::{AvailableChatAgent, MODEL_CATEGORY, THINKING_CATEGORY, option_of};
use soprano_chat_ui::source::{SessionSource, SharedSession};
use soprano_git::worktree::{WorktreeInfo, branch_name, create_worktree};
use soprano_ipc::Response;
use soprano_types::{AgentCatalog, AgentStatus, SubagentState};

/// Maximum number of finished (done/failed/stopped) orchestrated tasks retained in memory.
/// Oldest finished tasks are evicted once this cap is exceeded so `SharedSession` / `ChatThread`
/// memory stays bounded. Running tasks are never evicted.
pub const MAX_FINISHED_TASKS: usize = 64;

/// Minimum interval between non-urgent metadata notifications from [`Orchestrator`] so rapid
/// token streaming does not cascade 60 Hz chrome redraws.
const SNAPSHOT_NOTIFY_THROTTLE: Duration = Duration::from_millis(250);

/// Result of handling an IPC orchestrator request: synchronous for reads/control actions,
/// async for `delegate_task` so git worktree creation runs off the UI thread.
pub enum OrchestratorIpcReply {
    Ready(Response),
    Pending(Task<Response>),
}

/// Workspace isolation mode for a delegated subagent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum IsolationMode {
    /// Runs directly in the parent thread's working directory.
    #[default]
    Shared,
    /// Runs in a dedicated linked git worktree on a new branch created from HEAD.
    Worktree,
}

impl IsolationMode {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).map(str::to_lowercase).as_deref() {
            None | Some("") | Some("shared") => Ok(Self::Shared),
            Some("worktree") => Ok(Self::Worktree),
            Some(other) => Err(format!("Unknown isolation mode {other:?}; expected 'shared' or 'worktree'.")),
        }
    }
}

/// Parameters for launching an orchestrated subagent.
#[derive(Clone, Debug)]
pub struct DelegateRequest {
    pub parent_pane_id: Option<String>,
    pub parent_tab_id: String,
    pub task: String,
    pub title: Option<String>,
    pub role: Option<String>,
    pub profile_id: String,
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub isolation: IsolationMode,
    /// When true (MCP async delegation), Soprano delivers a completion wake-up to the parent
    /// chat session once the child finishes.
    pub notify_parent_on_complete: bool,
}

/// Events emitted by [`Orchestrator`] for `MainView` to act on.
#[derive(Clone, Debug)]
pub enum OrchestratorEvent {
    /// An async orchestrated subagent finished or failed and wants to wake its parent thread.
    TaskCompleted {
        parent_pane_id: Option<String>,
        parent_tab_id: String,
        task_id: String,
        title: String,
        state: SubagentState,
        duration_secs: u64,
        summary: Option<String>,
        error: Option<String>,
    },
}

/// Live state of one orchestrated subagent.
struct OrchestratedTask {
    id: String,
    parent_pane_id: Option<String>,
    parent_tab_id: String,
    title: String,
    role: Option<String>,
    task_prompt: String,
    profile_id: String,
    agent_name: String,
    requested_model: Option<String>,
    #[allow(dead_code)]
    requested_thinking: Option<String>,
    cwd: PathBuf,
    branch: Option<String>,
    worktree: Option<WorktreeInfo>,
    state: SubagentState,
    started_at: Date,
    finished_at: Option<Date>,
    session: SharedSession,
    source: Rc<SessionSource>,
    summary: Option<String>,
    error: Option<String>,
    has_seen_working: bool,
    notify_parent_on_complete: bool,
    completion_emitted: bool,
    /// Cached snapshot rebuilt only when the task's metadata changes, so `SubagentFeed::by_tab`
    /// never recomputes `thread_steps` over every retained task on every render.
    cached_snapshot: SubagentSnapshot,
    /// Last time `cx.notify()` was emitted for this task's metadata updates.
    last_notified: Instant,
    /// Set when snapshot-visible metadata changed within the throttle window.
    pending_notify: bool,
    /// One-shot trailing timer flushing `pending_notify` once the throttle window elapses.
    trailing_notify: Option<Task<()>>,
    _pump: Task<()>,
}

/// App-wide manager of orchestrated cross-provider subagents.
pub struct Orchestrator {
    tasks: HashMap<String, OrchestratedTask>,
    /// Insertion order so lists and lookups stay deterministic.
    order: Vec<String>,
    /// Incremented whenever a parent tab starts a fresh session, closes, or returns to a plain
    /// terminal, so in-flight async delegations for the previous session are dropped.
    parent_generations: HashMap<String, u64>,
    /// Incremented when a workspace restore clears all tasks.
    global_generation: u64,
    next_id: u64,
    worktrees_base: PathBuf,
}

impl EventEmitter<OrchestratorEvent> for Orchestrator {}

impl Orchestrator {
    pub fn new(worktrees_base: PathBuf) -> Self {
        Self {
            tasks: HashMap::new(),
            order: Vec::new(),
            parent_generations: HashMap::new(),
            global_generation: 0,
            next_id: 1,
            worktrees_base,
        }
    }

    /// Resolves provider aliases (`claude` → `claude-code`, `gemini`/`antigravity` → `agy`, etc.).
    pub fn resolve_profile_id(raw: &str) -> Option<String> {
        let key = raw.trim().to_lowercase();
        let canonical = match key.as_str() {
            "claude" | "claude-code" | "claude_code" | "anthropic" => "claude-code",
            "codex" | "openai" => "codex",
            "agy" | "antigravity" | "gemini" => "agy",
            "omp" | "oh-my-pi" => "omp",
            "opencode" | "open-code" | "open_code" => "opencode",
            "hermes" => "hermes",
            other => other,
        };
        soprano_launch::ChatLaunch::supports(canonical).then(|| canonical.to_owned())
    }

    /// Spawns a live orchestrated child [`AgentChatSession`] and returns a task resolving to its
    /// task id. Git worktree creation (and branch lookup) runs on `cx.background_spawn` so large
    /// repositories never stall the GPUI UI thread.
    pub fn delegate(
        &mut self,
        request: DelegateRequest,
        launch: AgentChatLaunch,
        opening_options: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) -> Task<Result<String, String>> {
        let task_prompt = request.task.trim().to_owned();
        if task_prompt.is_empty() {
            return Task::ready(Err("delegate_task requires a non-empty 'task' prompt.".into()));
        }

        let task_id = format!("orch-{}", self.next_id);
        self.next_id += 1;

        let base_cwd = PathBuf::from(launch.working_directory());
        let worktrees_base = self.worktrees_base.clone();
        let isolation = request.isolation;
        let title_for_wt = request.title.clone();
        let task_id_for_wt = task_id.clone();
        let expected_parent_gen = self.parent_generations.get(&request.parent_tab_id).copied().unwrap_or(0);
        let expected_global_gen = self.global_generation;

        cx.spawn(async move |this, cx| {
            let (effective_cwd, branch, worktree) = match isolation {
                IsolationMode::Shared => {
                    let cwd_bg = base_cwd.clone();
                    let b = cx.background_spawn(async move { branch_name(&cwd_bg) }).await;
                    (base_cwd, b, None)
                }
                IsolationMode::Worktree => {
                    let cwd_bg = base_cwd.clone();
                    let info = cx
                        .background_spawn(async move {
                            create_worktree(
                                &cwd_bg,
                                &worktrees_base,
                                &task_id_for_wt,
                                title_for_wt.as_deref(),
                            )
                        })
                        .await?;
                    let path = info.path.clone();
                    let b = Some(info.branch.clone());
                    (path, b, Some(info))
                }
            };
            this.update(cx, |orch, cx| {
                if orch.global_generation != expected_global_gen
                    || orch.parent_generations.get(&request.parent_tab_id).copied().unwrap_or(0)
                        != expected_parent_gen
                {
                    return Err("Parent session changed before subagent started.".to_owned());
                }
                orch.finish_delegate(
                    task_id,
                    task_prompt,
                    request,
                    launch,
                    opening_options,
                    effective_cwd,
                    branch,
                    worktree,
                    cx,
                )
            })
            .map_err(|_| "Orchestrator is no longer available.".to_owned())?
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_delegate(
        &mut self,
        task_id: String,
        task_prompt: String,
        request: DelegateRequest,
        mut launch: AgentChatLaunch,
        opening_options: Vec<(String, String)>,
        effective_cwd: PathBuf,
        branch: Option<String>,
        worktree: Option<WorktreeInfo>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        launch.spec.cwd = effective_cwd.clone();

        let title = request
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                let first = first_line(&task_prompt);
                if first.chars().count() > 64 {
                    let truncated: String = first.chars().take(63).collect();
                    format!("{truncated}…")
                } else {
                    first
                }
            });

        let mut session = AgentChatSession::new(launch);
        if !opening_options.is_empty() {
            session.set_opening_options(opening_options);
        }

        let (wake, woken) = async_channel::bounded::<()>(1);
        let reported: Rc<RefCell<Vec<AgentChatEvent>>> = Rc::new(RefCell::new(Vec::new()));
        {
            let on_change = wake.clone();
            session.set_on_change(move || {
                let _ = on_change.try_send(());
            });
            let on_event = wake.clone();
            let events = reported.clone();
            session.set_on_event(move |event| {
                events.borrow_mut().push(event.clone());
                let _ = on_event.try_send(());
            });
            let waker = wake.clone();
            session.set_waker(move || {
                let _ = waker.try_send(());
            });
        }

        let agent_name = session.launch.agent_name.clone();
        session.start(None);
        session.send(&task_prompt);

        let shared: SharedSession = Rc::new(RefCell::new(session));
        let source = Rc::new(SessionSource::new(shared.clone()));

        let id_for_pump = task_id.clone();
        let pump = cx.spawn(async move |this, cx| {
            while woken.recv().await.is_ok() {
                let Ok(keep_going) = this.update(cx, |orch, cx| orch.pump_task(&id_for_pump, &reported, cx))
                else {
                    break;
                };
                if !keep_going {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(16)).await;
            }
        });

        let started_at = Utc::now();
        let mut task = OrchestratedTask {
            id: task_id.clone(),
            parent_pane_id: request.parent_pane_id,
            parent_tab_id: request.parent_tab_id,
            title,
            role: request.role,
            task_prompt,
            profile_id: request.profile_id,
            agent_name,
            requested_model: request.model,
            requested_thinking: request.thinking,
            cwd: effective_cwd,
            branch,
            worktree,
            state: SubagentState::Running,
            started_at,
            finished_at: None,
            session: shared,
            source,
            summary: None,
            error: None,
            has_seen_working: false,
            notify_parent_on_complete: request.notify_parent_on_complete,
            completion_emitted: false,
            cached_snapshot: SubagentSnapshot {
                id: String::new(),
                name: String::new(),
                agent_type: None,
                task: None,
                state: SubagentState::Running,
                started_at: Some(started_at),
                finished_at: None,
                activity: None,
                steps: Vec::new(),
                steps_recorded: true,
                has_transcript: true,
                profile_id: None,
                model: None,
                branch: None,
                worktree_path: None,
                is_orchestrated: true,
                summary: None,
                error: None,
                context_usage: None,
            },
            last_notified: Instant::now(),
            pending_notify: false,
            trailing_notify: None,
            _pump: pump,
        };
        task.cached_snapshot = compute_task_snapshot(&task);

        self.tasks.insert(task_id.clone(), task);
        self.order.push(task_id.clone());
        self.prune_finished_tasks();
        cx.notify();
        Ok(task_id)
    }

    fn flush_pending_notify(&mut self, task_id: &str, cx: &mut Context<Self>) {
        let Some(task) = self.tasks.get_mut(task_id) else {
            return;
        };
        task.trailing_notify = None;
        if task.pending_notify {
            task.pending_notify = false;
            task.last_notified = Instant::now();
            cx.notify();
        }
    }

    /// Evicts the oldest finished (done/failed/stopped) tasks once finished count exceeds
    /// [`MAX_FINISHED_TASKS`]. Running tasks are never evicted.
    fn prune_finished_tasks(&mut self) {
        let finished_count = self.tasks.values().filter(|t| !t.state.is_running()).count();
        if finished_count <= MAX_FINISHED_TASKS {
            return;
        }
        let excess = finished_count - MAX_FINISHED_TASKS;
        let mut finished: Vec<(Option<Date>, usize, String)> = self
            .order
            .iter()
            .enumerate()
            .filter_map(|(idx, id)| {
                let task = self.tasks.get(id)?;
                (!task.state.is_running()).then(|| (task.finished_at, idx, id.clone()))
            })
            .collect();
        finished.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let evict: std::collections::HashSet<String> =
            finished.into_iter().take(excess).map(|(_, _, id)| id).collect();
        for id in &evict {
            self.tasks.remove(id);
        }
        self.order.retain(|id| !evict.contains(id));
    }

    fn pump_task(
        &mut self,
        task_id: &str,
        reported: &Rc<RefCell<Vec<AgentChatEvent>>>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(task) = self.tasks.get_mut(task_id) else {
            return false;
        };
        {
            let mut session = task.session.borrow_mut();
            session.process_events();
        }
        let events: Vec<AgentChatEvent> = reported.borrow_mut().drain(..).collect();

        let (phase, latest_reply, has_turns) = {
            let session = task.session.borrow();
            let thread = session.builder().thread();
            let reply = last_assistant_reply(thread);
            (session.phase().clone(), reply, !thread.turns.is_empty())
        };

        let was_running = task.state.is_running();

        for event in &events {
            if let AgentChatEvent::Status { status, message, .. } = event {
                match status {
                    AgentStatus::Running => {
                        task.has_seen_working = true;
                        task.state = SubagentState::Running;
                        task.finished_at = None;
                        task.error = None;
                    }
                    AgentStatus::Error => {
                        task.state = SubagentState::Failed;
                        task.finished_at.get_or_insert_with(Utc::now);
                        if let Some(msg) = message {
                            task.error = Some(msg.clone());
                        }
                    }
                    AgentStatus::Waiting | AgentStatus::Idle if task.has_seen_working => {
                        task.state = SubagentState::Done;
                        task.finished_at.get_or_insert_with(Utc::now);
                    }
                    _ => {}
                }
            }
        }

        match &phase {
            ChatPhase::Working => {
                task.has_seen_working = true;
                task.state = SubagentState::Running;
                task.finished_at = None;
            }
            ChatPhase::Ready if task.has_seen_working || has_turns => {
                if task.state == SubagentState::Running {
                    task.state = SubagentState::Done;
                    task.finished_at.get_or_insert_with(Utc::now);
                }
            }
            ChatPhase::Stopped(Some(reason)) => {
                task.state = SubagentState::Failed;
                task.finished_at.get_or_insert_with(Utc::now);
                task.error = Some(reason.clone());
            }
            ChatPhase::Stopped(None) if task.state == SubagentState::Running => {
                task.state =
                    if latest_reply.is_some() { SubagentState::Done } else { SubagentState::Stopped };
                task.finished_at.get_or_insert_with(Utc::now);
            }
            _ => {}
        }

        if let Some(reply) = latest_reply {
            task.summary = Some(reply);
        }

        let next_snapshot = compute_task_snapshot(task);
        let urgent = next_snapshot.state != task.cached_snapshot.state
            || next_snapshot.finished_at != task.cached_snapshot.finished_at
            || next_snapshot.error != task.cached_snapshot.error;
        let metadata_changed = urgent || next_snapshot != task.cached_snapshot;
        if metadata_changed {
            task.cached_snapshot = next_snapshot;
        }

        let just_finished = was_running && !task.state.is_running();

        if !task.state.is_running() && task.notify_parent_on_complete && !task.completion_emitted {
            task.completion_emitted = true;
            let duration_secs = task
                .finished_at
                .unwrap_or_else(Utc::now)
                .signed_duration_since(task.started_at)
                .num_seconds()
                .max(0) as u64;
            cx.emit(OrchestratorEvent::TaskCompleted {
                parent_pane_id: task.parent_pane_id.clone(),
                parent_tab_id: task.parent_tab_id.clone(),
                task_id: task.id.clone(),
                title: task.title.clone(),
                state: task.state,
                duration_secs,
                summary: task.summary.clone(),
                error: task.error.clone(),
            });
        }

        let now = Instant::now();
        let should_notify = if urgent {
            task.last_notified = now;
            task.pending_notify = false;
            task.trailing_notify = None;
            true
        } else if metadata_changed {
            let elapsed = now.duration_since(task.last_notified);
            if elapsed >= SNAPSHOT_NOTIFY_THROTTLE {
                task.last_notified = now;
                task.pending_notify = false;
                task.trailing_notify = None;
                true
            } else {
                task.pending_notify = true;
                if task.trailing_notify.is_none() {
                    let wait = SNAPSHOT_NOTIFY_THROTTLE.saturating_sub(elapsed);
                    let id = task.id.clone();
                    task.trailing_notify = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |orch, cx| orch.flush_pending_notify(&id, cx));
                    }));
                }
                false
            }
        } else {
            false
        };

        if just_finished {
            self.prune_finished_tasks();
        }
        if should_notify {
            cx.notify();
        }
        true
    }

    /// Sends a follow-up message to an existing orchestrated subagent (restarting its process if
    /// it had stopped).
    pub fn send_follow_up(
        &mut self,
        task_id: &str,
        message: &str,
        notify_parent: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let message = message.trim();
        if message.is_empty() {
            return Err("Message cannot be empty.".into());
        }
        let task = self.tasks.get_mut(task_id).ok_or_else(|| format!("Unknown taskId {task_id:?}."))?;
        {
            let mut session = task.session.borrow_mut();
            if !session.is_running() {
                session.restart(None);
            }
            if !session.send(message) {
                return Err(format!("Could not deliver message to task {task_id}."));
            }
        }
        task.state = SubagentState::Running;
        task.finished_at = None;
        task.error = None;
        task.has_seen_working = false;
        task.notify_parent_on_complete = notify_parent;
        task.completion_emitted = false;
        task.cached_snapshot = compute_task_snapshot(task);
        task.last_notified = Instant::now();
        task.pending_notify = false;
        task.trailing_notify = None;
        cx.notify();
        Ok(())
    }

    /// Interrupts and stops a running orchestrated subagent.
    pub fn cancel(&mut self, task_id: &str, cx: &mut Context<Self>) -> Result<(), String> {
        let task = self.tasks.get_mut(task_id).ok_or_else(|| format!("Unknown taskId {task_id:?}."))?;
        {
            let mut session = task.session.borrow_mut();
            session.cancel();
            session.stop();
        }
        task.state = SubagentState::Stopped;
        task.finished_at.get_or_insert_with(Utc::now);
        task.completion_emitted = true;
        task.cached_snapshot = compute_task_snapshot(task);
        task.last_notified = Instant::now();
        task.pending_notify = false;
        task.trailing_notify = None;
        self.prune_finished_tasks();
        cx.notify();
        Ok(())
    }

    /// Stops and removes every orchestrated subagent owned by `parent_tab_id` (for example when
    /// the tab starts a new chat session, returns to a plain terminal, or closes) and invalidates
    /// any in-flight delegation for that parent.
    pub fn clear_parent(&mut self, parent_tab_id: &str, cx: &mut Context<Self>) {
        let generation = self.parent_generations.entry(parent_tab_id.to_owned()).or_insert(0);
        *generation = generation.wrapping_add(1);
        let doomed: Vec<String> = self
            .order
            .iter()
            .filter(|id| self.tasks.get(*id).is_some_and(|t| t.parent_tab_id == parent_tab_id))
            .cloned()
            .collect();
        if doomed.is_empty() {
            return;
        }
        let doomed_set: HashSet<&str> = doomed.iter().map(String::as_str).collect();
        self.order.retain(|id| !doomed_set.contains(id.as_str()));
        for id in doomed {
            if let Some(task) = self.tasks.remove(&id) {
                let mut session = task.session.borrow_mut();
                session.cancel();
                session.stop();
            }
        }
        cx.notify();
    }

    /// Stops and removes orchestrated subagents whose parent tab no longer exists in the
    /// workspace (keeping `"global"` tasks started outside any tab).
    pub fn retain_parents(&mut self, live_tab_ids: &HashSet<String>, cx: &mut Context<Self>) {
        let doomed: Vec<(String, String)> = self
            .order
            .iter()
            .filter_map(|id| {
                let task = self.tasks.get(id)?;
                (task.parent_tab_id != "global" && !live_tab_ids.contains(&task.parent_tab_id))
                    .then(|| (id.clone(), task.parent_tab_id.clone()))
            })
            .collect();
        if doomed.is_empty() {
            return;
        }
        let doomed_ids: HashSet<&str> = doomed.iter().map(|(id, _)| id.as_str()).collect();
        self.order.retain(|id| !doomed_ids.contains(id.as_str()));
        for (id, parent_tab_id) in doomed {
            let generation = self.parent_generations.entry(parent_tab_id).or_insert(0);
            *generation = generation.wrapping_add(1);
            if let Some(task) = self.tasks.remove(&id) {
                let mut session = task.session.borrow_mut();
                session.cancel();
                session.stop();
            }
        }
        cx.notify();
    }

    /// Stops and removes every orchestrated subagent (for example when restoring a workspace
    /// snapshot whose saved tab ids could collide with tabs from the previous workspace).
    pub fn clear_all(&mut self, cx: &mut Context<Self>) {
        self.global_generation = self.global_generation.wrapping_add(1);
        self.parent_generations.clear();
        if self.tasks.is_empty() {
            return;
        }
        self.order.clear();
        for (_, task) in self.tasks.drain() {
            let mut session = task.session.borrow_mut();
            session.cancel();
            session.stop();
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn insert_test_task(
        &mut self,
        id: &str,
        parent_tab_id: &str,
        state: SubagentState,
        cx: &mut Context<Self>,
    ) {
        let profile = AgentCatalog::shared().profile("claude-code").expect("profile");
        let launch = AgentChatLaunch::new(
            &profile,
            soprano_chat::LaunchSpec {
                argv: vec!["true".into()],
                cwd: std::env::temp_dir(),
                env: Vec::new(),
            },
        )
        .expect("launch");
        let session: SharedSession = Rc::new(RefCell::new(AgentChatSession::new(launch)));
        let source = Rc::new(SessionSource::new(session.clone()));
        let started_at = Utc::now();
        let finished_at = (!state.is_running()).then_some(started_at);
        let mut task = OrchestratedTask {
            id: id.to_owned(),
            parent_pane_id: None,
            parent_tab_id: parent_tab_id.to_owned(),
            title: id.to_owned(),
            role: Some("test".into()),
            task_prompt: "prompt".into(),
            profile_id: "claude-code".into(),
            agent_name: "Claude Code".into(),
            requested_model: None,
            requested_thinking: None,
            cwd: std::env::temp_dir(),
            branch: None,
            worktree: None,
            state,
            started_at,
            finished_at,
            session,
            source,
            summary: Some("Verdict: PASS".into()),
            error: None,
            has_seen_working: true,
            notify_parent_on_complete: false,
            completion_emitted: true,
            cached_snapshot: SubagentSnapshot {
                id: id.to_owned(),
                name: String::new(),
                agent_type: None,
                task: None,
                state,
                started_at: Some(started_at),
                finished_at,
                activity: None,
                steps: Vec::new(),
                steps_recorded: true,
                has_transcript: true,
                profile_id: Some("claude-code".into()),
                model: None,
                branch: None,
                worktree_path: None,
                is_orchestrated: true,
                summary: None,
                error: None,
                context_usage: None,
            },
            last_notified: Instant::now(),
            pending_notify: false,
            trailing_notify: None,
            _pump: cx.spawn(async move |_, _| {}),
        };
        task.cached_snapshot = compute_task_snapshot(&task);
        self.tasks.insert(id.to_owned(), task);
        self.order.push(id.to_owned());
        cx.notify();
    }

    /// The live [`SharedSession`] of an orchestrated subagent, for interactive UI inspection.
    pub fn session(&self, task_id: &str) -> Option<SharedSession> {
        self.tasks.get(task_id).map(|t| t.session.clone())
    }

    /// The live [`SessionSource`] of an orchestrated subagent, for rendering its [`TimelineView`].
    pub fn source(&self, task_id: &str) -> Option<Rc<SessionSource>> {
        self.tasks.get(task_id).map(|t| t.source.clone())
    }

    /// Snapshots of all orchestrated subagents spawned by `parent_tab_id`.
    pub fn subagents(&self, parent_tab_id: &str) -> Vec<SubagentSnapshot> {
        let mut snapshots: Vec<SubagentSnapshot> = self
            .order
            .iter()
            .filter_map(|id| self.tasks.get(id))
            .filter(|task| task.parent_tab_id == parent_tab_id)
            .map(|task| task.cached_snapshot.clone())
            .collect();
        SubagentSnapshot::sort(&mut snapshots);
        snapshots
    }

    /// All orchestrated subagents grouped by `parent_tab_id`.
    pub fn by_parent(&self) -> HashMap<String, Vec<SubagentSnapshot>> {
        let mut map: HashMap<String, Vec<SubagentSnapshot>> = HashMap::new();
        for id in &self.order {
            let Some(task) = self.tasks.get(id) else { continue };
            map.entry(task.parent_tab_id.clone()).or_default().push(task.cached_snapshot.clone());
        }
        for list in map.values_mut() {
            SubagentSnapshot::sort(list);
        }
        map
    }

    /// Returns JSON status payload for `task_status`.
    pub fn task_status_json(&self, task_id: &str) -> Result<Value, String> {
        let task = self.tasks.get(task_id).ok_or_else(|| format!("Unknown taskId {task_id:?}."))?;
        Ok(task_to_json(task, true))
    }

    /// Returns JSON list payload for `task_list`.
    pub fn task_list_json(&self, parent_tab_id: Option<&str>) -> Value {
        let mut done = 0usize;
        let mut running = 0usize;
        let mut failed = 0usize;
        let mut stopped = 0usize;
        let tasks: Vec<Value> = self
            .order
            .iter()
            .filter_map(|id| self.tasks.get(id))
            .filter(|task| parent_tab_id.is_none_or(|tab| task.parent_tab_id == tab))
            .map(|task| {
                match task.state {
                    SubagentState::Running => running += 1,
                    SubagentState::Done => done += 1,
                    SubagentState::Failed => failed += 1,
                    SubagentState::Stopped => stopped += 1,
                }
                task_to_json(task, false)
            })
            .collect();
        json!({
            "counts": {
                "total": tasks.len(),
                "running": running,
                "done": done,
                "failed": failed,
                "stopped": stopped,
            },
            "tasks": tasks,
        })
    }

    /// Builds JSON payload for `orchestrator_capabilities`.
    pub fn capabilities_json(
        available_agents: &[AvailableChatAgent],
        search: Option<&str>,
        parent_cwd: Option<&str>,
    ) -> Value {
        let needle = search.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        let providers: Vec<Value> = available_agents
            .iter()
            .filter_map(|agent| {
                let models: Vec<Value> = agent
                    .models
                    .iter()
                    .filter(|m| {
                        let Some(needle) = needle.as_deref() else { return true };
                        m.name.to_lowercase().contains(needle)
                            || m.value.to_lowercase().contains(needle)
                            || agent.name.to_lowercase().contains(needle)
                            || agent.profile_id.to_lowercase().contains(needle)
                    })
                    .take(40)
                    .map(|m| {
                        json!({
                            "id": m.value,
                            "name": m.name,
                            "detail": m.detail,
                        })
                    })
                    .collect();
                if needle.is_some()
                    && models.is_empty()
                    && !agent.name.to_lowercase().contains(needle.as_deref().unwrap_or(""))
                    && !agent.profile_id.to_lowercase().contains(needle.as_deref().unwrap_or(""))
                {
                    return None;
                }
                Some(json!({
                    "provider": agent.profile_id,
                    "name": agent.name,
                    "modelOptionId": agent.model_option_id.as_deref().unwrap_or(MODEL_CATEGORY),
                    "models": models,
                }))
            })
            .collect();

        let git_worktree_supported = parent_cwd
            .map(Path::new)
            .is_some_and(|p| soprano_git::branch::repository_root(&p.to_string_lossy()).is_some());

        json!({
            "providers": providers,
            "isolationModes": ["shared", "worktree"],
            "gitWorktreeAvailable": git_worktree_supported,
            "roles": ["implementation", "research", "review", "design", "test", "general"],
        })
    }

    /// Resolves opening `(option_id, value)` pairs for `model` and `thinking` against discovered
    /// agent models.
    pub fn resolve_opening_options(
        available_agents: &[AvailableChatAgent],
        profile_id: &str,
        model: Option<&str>,
        thinking: Option<&str>,
    ) -> Vec<(String, String)> {
        let mut options = Vec::new();
        if let Some(requested_model) = model.map(str::trim).filter(|s| !s.is_empty()) {
            let agent = available_agents.iter().find(|a| a.profile_id == profile_id);
            let option_id =
                agent.and_then(|a| a.model_option_id.as_deref()).unwrap_or(MODEL_CATEGORY).to_owned();
            let resolved_value = agent
                .and_then(|a| {
                    let needle = requested_model.to_lowercase();
                    a.models
                        .iter()
                        .find(|m| m.value.eq_ignore_ascii_case(requested_model))
                        .or_else(|| a.models.iter().find(|m| m.name.eq_ignore_ascii_case(requested_model)))
                        .or_else(|| {
                            a.models.iter().find(|m| {
                                m.value.to_lowercase().contains(&needle)
                                    || m.name.to_lowercase().contains(&needle)
                            })
                        })
                        .map(|m| m.value.clone())
                })
                .unwrap_or_else(|| requested_model.to_owned());
            options.push((option_id, resolved_value));
        }
        if let Some(thinking) = thinking.map(str::trim).filter(|s| !s.is_empty()) {
            options.push((THINKING_CATEGORY.to_owned(), thinking.to_lowercase()));
        }
        options
    }

    /// Formats a concise completion wake-up message delivered to the parent chat session when an
    /// async delegated subagent finishes.
    pub fn format_completion_notification(
        task_id: &str,
        title: &str,
        state: SubagentState,
        duration_secs: u64,
        summary: Option<&str>,
        error: Option<&str>,
    ) -> String {
        let status_word = match state {
            SubagentState::Done => "done",
            SubagentState::Failed => "failed",
            SubagentState::Stopped => "stopped",
            SubagentState::Running => "running",
        };
        let duration = format_duration_short(duration_secs);
        let mut text = format!(
            "[Soprano Orchestrator] Subagent \"{title}\" ({task_id}) finished with status: {status_word} ({duration})."
        );
        if let Some(err) = error.filter(|e| !e.trim().is_empty()) {
            text.push_str(&format!("\nError: {err}"));
        }
        if let Some(summary) = summary.filter(|s| !s.trim().is_empty()) {
            let excerpt: String = summary.chars().take(1200).collect();
            text.push_str(&format!("\n\nResult:\n{excerpt}"));
            if summary.chars().count() > 1200 {
                text.push_str("\n… (call `task_status` with this taskId for the full output)");
            }
        } else if state == SubagentState::Done {
            text.push_str(" Call `task_status` to inspect details.");
        }
        text
    }

    /// Handles an incoming `Request::Orchestrator` from Soprano's IPC server.
    #[allow(clippy::too_many_arguments)]
    pub fn handle_ipc(
        &mut self,
        action: &str,
        arguments_json: &str,
        parent_pane_id: Option<String>,
        parent_tab_id: Option<String>,
        parent_cwd: Option<String>,
        parent_profile_id: Option<String>,
        available_agents: &[AvailableChatAgent],
        make_launch: impl FnOnce(&soprano_types::AgentProfile, Option<&str>, &App) -> Option<AgentChatLaunch>,
        cx: &mut Context<Self>,
    ) -> OrchestratorIpcReply {
        let args: Value = match serde_json::from_str(arguments_json) {
            Ok(v) => v,
            Err(error) => {
                return OrchestratorIpcReply::Ready(Response::failure(format!(
                    "Invalid JSON arguments: {error}"
                )));
            }
        };
        match action {
            "orchestrator_capabilities" => {
                let search = args.get("search").and_then(Value::as_str);
                let payload = Self::capabilities_json(available_agents, search, parent_cwd.as_deref());
                OrchestratorIpcReply::Ready(Response::success(payload.to_string()))
            }
            "delegate_task" => {
                let Some(task) = args.get("task").and_then(Value::as_str).map(str::to_owned) else {
                    return OrchestratorIpcReply::Ready(Response::failure(
                        "delegate_task requires a 'task' string.",
                    ));
                };
                let title = args.get("title").and_then(Value::as_str).map(str::to_owned);
                let role = args.get("role").and_then(Value::as_str).map(str::to_owned);
                let model = args.get("model").and_then(Value::as_str).map(str::to_owned);
                let thinking = args.get("thinking").and_then(Value::as_str).map(str::to_owned);
                let isolation = match IsolationMode::parse(args.get("isolation").and_then(Value::as_str)) {
                    Ok(mode) => mode,
                    Err(err) => return OrchestratorIpcReply::Ready(Response::failure(err)),
                };
                let requested_provider = args
                    .get("provider")
                    .and_then(Value::as_str)
                    .or(parent_profile_id.as_deref())
                    .unwrap_or("claude-code");
                let Some(profile_id) = Self::resolve_profile_id(requested_provider) else {
                    return OrchestratorIpcReply::Ready(Response::failure(format!(
                        "Unsupported provider {requested_provider:?}. Supported: claude-code, codex, agy, omp, opencode, hermes."
                    )));
                };
                let Some(profile) = AgentCatalog::shared().profile(&profile_id) else {
                    return OrchestratorIpcReply::Ready(Response::failure(format!(
                        "Unknown agent profile {profile_id:?}."
                    )));
                };
                let Some(launch) = make_launch(&profile, parent_cwd.as_deref(), cx) else {
                    return OrchestratorIpcReply::Ready(Response::failure(format!(
                        "Could not prepare chat launch for {profile_id}."
                    )));
                };
                let opening_options = Self::resolve_opening_options(
                    available_agents,
                    &profile_id,
                    model.as_deref(),
                    thinking.as_deref(),
                );
                let is_wait = args.get("mode").and_then(Value::as_str) == Some("wait");
                let request = DelegateRequest {
                    parent_pane_id,
                    parent_tab_id: parent_tab_id.unwrap_or_else(|| "global".into()),
                    task,
                    title,
                    role,
                    profile_id,
                    model,
                    thinking,
                    isolation,
                    // For `mode: "wait"`, the MCP helper receives the result directly.
                    notify_parent_on_complete: !is_wait,
                };
                let delegate_task = self.delegate(request, launch, opening_options, cx);
                OrchestratorIpcReply::Pending(cx.spawn(async move |this, cx| {
                    match delegate_task.await {
                        Ok(task_id) => this
                            .read_with(cx, |orch, _| match orch.task_status_json(&task_id) {
                                Ok(payload) => Response::success(payload.to_string()),
                                Err(err) => Response::failure(err),
                            })
                            .unwrap_or_else(|_| Response::failure("Orchestrator is no longer available.")),
                        Err(err) => Response::failure(err),
                    }
                }))
            }
            "task_status" => {
                let Some(task_id) = args.get("taskId").and_then(Value::as_str) else {
                    return OrchestratorIpcReply::Ready(Response::failure(
                        "task_status requires a 'taskId' string.",
                    ));
                };
                OrchestratorIpcReply::Ready(match self.task_status_json(task_id) {
                    Ok(payload) => Response::success(payload.to_string()),
                    Err(err) => Response::failure(err),
                })
            }
            "task_list" => {
                let payload = self.task_list_json(parent_tab_id.as_deref());
                OrchestratorIpcReply::Ready(Response::success(payload.to_string()))
            }
            "task_send" => {
                let Some(task_id) = args.get("taskId").and_then(Value::as_str) else {
                    return OrchestratorIpcReply::Ready(Response::failure(
                        "task_send requires a 'taskId' string.",
                    ));
                };
                let Some(message) = args.get("message").and_then(Value::as_str) else {
                    return OrchestratorIpcReply::Ready(Response::failure(
                        "task_send requires a 'message' string.",
                    ));
                };
                let is_wait = args.get("mode").and_then(Value::as_str) == Some("wait");
                OrchestratorIpcReply::Ready(match self.send_follow_up(task_id, message, !is_wait, cx) {
                    Ok(()) => match self.task_status_json(task_id) {
                        Ok(payload) => Response::success(payload.to_string()),
                        Err(err) => Response::failure(err),
                    },
                    Err(err) => Response::failure(err),
                })
            }
            "task_cancel" => {
                let Some(task_id) = args.get("taskId").and_then(Value::as_str) else {
                    return OrchestratorIpcReply::Ready(Response::failure(
                        "task_cancel requires a 'taskId' string.",
                    ));
                };
                OrchestratorIpcReply::Ready(match self.cancel(task_id, cx) {
                    Ok(()) => match self.task_status_json(task_id) {
                        Ok(payload) => Response::success(payload.to_string()),
                        Err(err) => Response::failure(err),
                    },
                    Err(err) => Response::failure(err),
                })
            }
            other => OrchestratorIpcReply::Ready(Response::failure(format!(
                "Unknown orchestrator action {other:?}."
            ))),
        }
    }
}

fn task_model_display(task: &OrchestratedTask) -> Option<String> {
    let session = task.session.borrow();
    if let Some(option) = option_of(session.config_options(), MODEL_CATEGORY) {
        let name = option.current_name().trim();
        if !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    task.requested_model.clone().or_else(|| Some(task.agent_name.clone()))
}

fn compute_task_snapshot(task: &OrchestratedTask) -> SubagentSnapshot {
    let (steps, current_activity, context_usage) = {
        let session = task.session.borrow();
        let thread = session.builder().thread();
        let steps = thread_steps(thread);
        let activity = live_activity(thread, task);
        (steps, activity, session.context_usage())
    };
    SubagentSnapshot {
        id: task.id.clone(),
        name: task.title.clone(),
        agent_type: task.role.clone(),
        task: Some(first_line(&task.task_prompt)).filter(|line| line != &task.title),
        state: task.state,
        started_at: Some(task.started_at),
        finished_at: task.finished_at,
        activity: current_activity,
        steps,
        steps_recorded: true,
        has_transcript: true,
        profile_id: Some(task.profile_id.clone()),
        model: task_model_display(task),
        branch: task.branch.clone(),
        worktree_path: task.worktree.as_ref().map(|w| w.path.to_string_lossy().into_owned()),
        is_orchestrated: true,
        summary: task.summary.as_deref().map(first_line).filter(|s| !s.is_empty()),
        error: task.error.clone(),
        context_usage,
    }
}

fn task_to_json(task: &OrchestratedTask, include_full_summary: bool) -> Value {
    let status = match task.state {
        SubagentState::Running => "running",
        SubagentState::Done => "done",
        SubagentState::Failed => "failed",
        SubagentState::Stopped => "stopped",
    };
    let end = task.finished_at.unwrap_or_else(Utc::now);
    let duration_secs = end.signed_duration_since(task.started_at).num_seconds().max(0) as u64;
    let snapshot = &task.cached_snapshot;
    let mut obj = json!({
        "taskId": task.id,
        "title": task.title,
        "role": task.role,
        "status": status,
        "provider": task.profile_id,
        "agentName": task.agent_name,
        "model": snapshot.model,
        "branch": task.branch,
        "cwd": task.cwd.to_string_lossy(),
        "worktreePath": snapshot.worktree_path,
        "durationSeconds": duration_secs,
        "duration": format_duration_short(duration_secs),
        "startedAt": task.started_at.to_rfc3339(),
        "finishedAt": task.finished_at.map(|d| d.to_rfc3339()),
        "activity": snapshot.activity.as_ref().map(|a| a.title.clone()),
        "error": task.error,
    });
    if include_full_summary {
        obj["summary"] = task.summary.clone().map(Value::String).unwrap_or(Value::Null);
        obj["steps"] = Value::Array(
            snapshot
                .steps
                .iter()
                .map(|s| {
                    json!({
                        "title": s.title,
                        "code": s.code,
                        "detail": s.detail,
                    })
                })
                .collect(),
        );
    } else {
        obj["summaryPreview"] = snapshot.summary.clone().map(Value::String).unwrap_or(Value::Null);
    }
    obj
}

fn last_assistant_reply(thread: &ChatThread) -> Option<String> {
    for turn in thread.turns.iter().rev() {
        for item in turn.items.iter().rev() {
            if let TurnItemKind::AssistantMessage { text, .. } = &item.kind {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    None
}

fn tool_state(status: TurnItemStatus) -> ToolCallState {
    match status {
        TurnItemStatus::Pending | TurnItemStatus::Running => ToolCallState::Running,
        TurnItemStatus::Failed | TurnItemStatus::Declined => ToolCallState::Failed,
        TurnItemStatus::Interrupted => ToolCallState::Interrupted,
        TurnItemStatus::Completed => ToolCallState::Succeeded,
    }
}

fn thread_steps(thread: &ChatThread) -> Vec<AgentTimelineActivity> {
    let mut out = Vec::new();
    for turn in thread.turns.iter().rev() {
        for item in turn.items.iter().rev() {
            let state = tool_state(item.status);
            let tone = match state {
                ToolCallState::Running => ActivityTone::Working,
                ToolCallState::Failed => ActivityTone::Failed,
                ToolCallState::Succeeded | ToolCallState::Interrupted => ActivityTone::Idle,
            };
            let step = match &item.kind {
                TurnItemKind::ToolCall(call) => {
                    let code = first_line(&call.title);
                    Some(AgentTimelineActivity {
                        glyph: Some(glyph(state).into()),
                        code: (!code.is_empty() && code != call.name).then_some(code),
                        ..AgentTimelineActivity::new(call.name.clone(), tone)
                    })
                }
                TurnItemKind::Command(cmd) => {
                    let code = first_line(&cmd.command);
                    Some(AgentTimelineActivity {
                        glyph: Some(glyph(state).into()),
                        code: (!code.is_empty()).then_some(code),
                        ..AgentTimelineActivity::new("Shell", tone)
                    })
                }
                TurnItemKind::FileChange(files) => {
                    let code = files.first().map(|f| first_line(&f.path)).unwrap_or_default();
                    Some(AgentTimelineActivity {
                        glyph: Some(glyph(state).into()),
                        code: (!code.is_empty()).then_some(code),
                        ..AgentTimelineActivity::new("Edit", tone)
                    })
                }
                TurnItemKind::AssistantMessage { text, .. } => {
                    let line = first_line(text);
                    (!line.is_empty()).then(|| AgentTimelineActivity {
                        detail: Some(line),
                        ..AgentTimelineActivity::new("Replied", ActivityTone::Idle)
                    })
                }
                TurnItemKind::Error { message } => {
                    let line = first_line(message);
                    (!line.is_empty()).then(|| AgentTimelineActivity::new(line, ActivityTone::Failed))
                }
                TurnItemKind::Notice { text } => {
                    let line = first_line(text);
                    (!line.is_empty()).then(|| AgentTimelineActivity::new(line, ActivityTone::Idle))
                }
                _ => None,
            };
            if let Some(step) = step {
                out.push(step);
                if out.len() >= soprano_agents::SubagentMonitor::STEP_LIMIT {
                    out.reverse();
                    return out;
                }
            }
        }
    }
    out.reverse();
    out
}

fn live_activity(thread: &ChatThread, task: &OrchestratedTask) -> Option<AgentTimelineActivity> {
    if let Some(err) = &task.error
        && task.state == SubagentState::Failed
    {
        return Some(AgentTimelineActivity::new(first_line(err), ActivityTone::Failed));
    }
    if task.state.is_running() {
        for turn in thread.turns.iter().rev() {
            for item in turn.items.iter().rev() {
                if !item.status.is_active() {
                    continue;
                }
                match &item.kind {
                    TurnItemKind::ToolCall(call) => {
                        let code = first_line(&call.title);
                        return Some(AgentTimelineActivity {
                            glyph: Some(glyph(ToolCallState::Running).into()),
                            code: (!code.is_empty() && code != call.name).then_some(code),
                            ..AgentTimelineActivity::new(call.name.clone(), ActivityTone::Working)
                        });
                    }
                    TurnItemKind::Command(cmd) => {
                        let code = first_line(&cmd.command);
                        return Some(AgentTimelineActivity {
                            glyph: Some(glyph(ToolCallState::Running).into()),
                            code: (!code.is_empty()).then_some(code),
                            ..AgentTimelineActivity::new("Shell", ActivityTone::Working)
                        });
                    }
                    _ => {}
                }
            }
        }
        return Some(AgentTimelineActivity::new("Working…", ActivityTone::Working));
    }
    if let Some(summary) = &task.summary {
        let line = first_line(summary);
        if !line.is_empty() {
            return Some(AgentTimelineActivity {
                detail: Some(line),
                ..AgentTimelineActivity::new("Replied", ActivityTone::Idle)
            });
        }
    }
    None
}

/// Formats seconds as `42s`, `19m`, or `1h 04m`.
pub fn format_duration_short(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

/// Helper to read the app's orchestrator worktrees directory.
pub fn default_worktrees_dir() -> PathBuf {
    soprano_platform::paths::data_dir(&soprano_platform::AppIdentity::current())
        .join("orchestrator-worktrees")
}

#[cfg(test)]
mod tests {
    use super::*;
    use soprano_chat::ConfigOptionValue;

    #[test]
    fn resolves_provider_aliases_and_rejects_unknown_ones() {
        assert_eq!(Orchestrator::resolve_profile_id("claude"), Some("claude-code".into()));
        assert_eq!(Orchestrator::resolve_profile_id("Claude-Code"), Some("claude-code".into()));
        assert_eq!(Orchestrator::resolve_profile_id("codex"), Some("codex".into()));
        assert_eq!(Orchestrator::resolve_profile_id("gemini"), Some("agy".into()));
        assert_eq!(Orchestrator::resolve_profile_id("antigravity"), Some("agy".into()));
        assert_eq!(Orchestrator::resolve_profile_id("omp"), Some("omp".into()));
        assert_eq!(Orchestrator::resolve_profile_id("opencode"), Some("opencode".into()));
        assert_eq!(Orchestrator::resolve_profile_id("hermes"), Some("hermes".into()));
        assert_eq!(Orchestrator::resolve_profile_id("terminal"), None);
    }

    #[test]
    fn resolves_model_and_thinking_opening_options_from_catalog() {
        let agents = vec![AvailableChatAgent {
            profile_id: "claude-code".into(),
            name: "Claude Code".into(),
            model_option_id: Some("model".into()),
            models: vec![ConfigOptionValue {
                value: "claude-opus-5-6".into(),
                name: "Opus 5.6".into(),
                detail: None,
            }],
        }];
        let opts =
            Orchestrator::resolve_opening_options(&agents, "claude-code", Some("opus 5.6"), Some("High"));
        assert_eq!(
            opts,
            vec![("model".into(), "claude-opus-5-6".into()), ("thought_level".into(), "high".into())]
        );
    }

    #[test]
    fn formats_durations_and_completion_notifications_cleanly() {
        assert_eq!(format_duration_short(12), "12s");
        assert_eq!(format_duration_short(19 * 60 + 5), "19m");
        assert_eq!(format_duration_short(3600 + 4 * 60), "1h 04m");
        let msg = Orchestrator::format_completion_notification(
            "orch-3",
            "Review PR #4",
            SubagentState::Done,
            125,
            Some("PASS WITH NOTES"),
            None,
        );
        assert!(msg.contains("Review PR #4"));
        assert!(msg.contains("orch-3"));
        assert!(msg.contains("2m"));
        assert!(msg.contains("PASS WITH NOTES"));
    }

    #[gpui::test]
    fn prune_finished_tasks_evicts_oldest_finished_beyond_cap_and_keeps_running(
        cx: &mut gpui::TestAppContext,
    ) {
        let orch = cx.new(|_| Orchestrator::new(std::env::temp_dir().join("soprano-orch-prune-test")));
        orch.update(cx, |orch, cx| {
            let base_time = Utc::now();
            let make_task =
                |id: String, state: SubagentState, offset_secs: i64, cx: &mut Context<Orchestrator>| {
                    let profile = AgentCatalog::shared().profile("claude-code").expect("profile");
                    let launch = AgentChatLaunch::new(
                        &profile,
                        soprano_chat::LaunchSpec {
                            argv: vec!["true".into()],
                            cwd: std::env::temp_dir(),
                            env: Vec::new(),
                        },
                    )
                    .expect("launch");
                    let session: SharedSession = Rc::new(RefCell::new(AgentChatSession::new(launch)));
                    let source = Rc::new(SessionSource::new(session.clone()));
                    let started_at = base_time + chrono::Duration::seconds(offset_secs);
                    let finished_at =
                        (!state.is_running()).then_some(started_at + chrono::Duration::seconds(1));
                    let mut task = OrchestratedTask {
                        id: id.clone(),
                        parent_pane_id: None,
                        parent_tab_id: "tab-1".into(),
                        title: id.clone(),
                        role: None,
                        task_prompt: "prompt".into(),
                        profile_id: "claude-code".into(),
                        agent_name: "Claude Code".into(),
                        requested_model: None,
                        requested_thinking: None,
                        cwd: std::env::temp_dir(),
                        branch: None,
                        worktree: None,
                        state,
                        started_at,
                        finished_at,
                        session,
                        source,
                        summary: None,
                        error: None,
                        has_seen_working: true,
                        notify_parent_on_complete: false,
                        completion_emitted: true,
                        cached_snapshot: SubagentSnapshot {
                            id,
                            name: String::new(),
                            agent_type: None,
                            task: None,
                            state,
                            started_at: Some(started_at),
                            finished_at,
                            activity: None,
                            steps: Vec::new(),
                            steps_recorded: true,
                            has_transcript: true,
                            profile_id: Some("claude-code".into()),
                            model: None,
                            branch: None,
                            worktree_path: None,
                            is_orchestrated: true,
                            summary: None,
                            error: None,
                            context_usage: None,
                        },
                        last_notified: Instant::now(),
                        pending_notify: false,
                        trailing_notify: None,
                        _pump: cx.spawn(async move |_, _| {}),
                    };
                    task.cached_snapshot = compute_task_snapshot(&task);
                    task
                };

            // Add 2 running tasks + (MAX_FINISHED_TASKS + 5) finished tasks.
            for i in 0..2 {
                let id = format!("run-{i}");
                let task = make_task(id.clone(), SubagentState::Running, i as i64, cx);
                orch.tasks.insert(id.clone(), task);
                orch.order.push(id);
            }
            for i in 0..(MAX_FINISHED_TASKS + 5) {
                let id = format!("done-{i}");
                let task = make_task(id.clone(), SubagentState::Done, (10 + i) as i64, cx);
                orch.tasks.insert(id.clone(), task);
                orch.order.push(id);
            }
            orch.prune_finished_tasks();

            assert_eq!(orch.tasks.len(), MAX_FINISHED_TASKS + 2);
            assert_eq!(orch.order.len(), MAX_FINISHED_TASKS + 2);
            assert!(orch.tasks.contains_key("run-0"));
            assert!(orch.tasks.contains_key("run-1"));
            for i in 0..5 {
                assert!(!orch.tasks.contains_key(&format!("done-{i}")), "oldest done-{i} should be evicted");
            }
            for i in 5..(MAX_FINISHED_TASKS + 5) {
                assert!(orch.tasks.contains_key(&format!("done-{i}")), "newer done-{i} should be retained");
            }
        });
    }

    #[gpui::test]
    fn clear_parent_removes_only_that_parents_tasks_and_bumps_generation(cx: &mut gpui::TestAppContext) {
        let orch = cx.new(|_| Orchestrator::new(std::env::temp_dir().join("soprano-orch-clear-test")));
        orch.update(cx, |orch, cx| {
            orch.insert_test_task("orch-1", "tab-a", SubagentState::Done, cx);
            orch.insert_test_task("orch-2", "tab-a", SubagentState::Running, cx);
            orch.insert_test_task("orch-3", "tab-b", SubagentState::Done, cx);

            orch.clear_parent("tab-a", cx);

            assert!(orch.subagents("tab-a").is_empty());
            assert_eq!(orch.subagents("tab-b").len(), 1);
            assert_eq!(orch.subagents("tab-b")[0].id, "orch-3");
            assert_eq!(orch.parent_generations.get("tab-a").copied(), Some(1));
        });
    }

    #[gpui::test]
    fn retain_parents_drops_closed_tabs_and_keeps_live_and_global(cx: &mut gpui::TestAppContext) {
        let orch = cx.new(|_| Orchestrator::new(std::env::temp_dir().join("soprano-orch-retain-test")));
        orch.update(cx, |orch, cx| {
            orch.insert_test_task("orch-live", "tab-live", SubagentState::Done, cx);
            orch.insert_test_task("orch-closed", "tab-closed", SubagentState::Done, cx);
            orch.insert_test_task("orch-global", "global", SubagentState::Done, cx);

            let live = HashSet::from(["tab-live".to_owned()]);
            orch.retain_parents(&live, cx);

            assert_eq!(orch.subagents("tab-live").len(), 1);
            assert!(orch.subagents("tab-closed").is_empty());
            assert_eq!(orch.subagents("global").len(), 1);

            orch.clear_all(cx);
            assert!(orch.subagents("tab-live").is_empty());
            assert!(orch.subagents("global").is_empty());
            assert_eq!(orch.global_generation, 1);
        });
    }
}
