//! Translates between Soprano's ACP [`AgentChatSession`](crate::AgentChatSession) and OpenAI
//! Codex's native `codex app-server --stdio` JSON-RPC 2.0 protocol.
//!
//! `AgentChatSession` sends standard ACP methods (`initialize`, `session/new`, `session/load`,
//! `session/prompt`, `session/cancel`, `session/set_config_option`, `_session/steering`) and
//! consumes ACP `session/update` notifications and permission/elicitation requests. This peer
//! wraps an inner [`JsonRpcPeer`] speaking Codex's app-server protocol (`initialize` +
//! `initialized`, `model/list`, `thread/start`, `thread/resume`, `turn/start`, `turn/steer`,
//! `turn/interrupt`, and `item/*` / `turn/*` notifications) so Codex works as a first-class
//! native Chat UI agent with zero external ACP wrappers.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use serde_json::{Map, Value, json};
use soprano_agents::JsonValueExt;

use crate::rpc::{JsonRpcConnection, JsonRpcError, JsonRpcPeer, PeerEvent, PeerSink};

/// Models returned by Codex's `model/list`, used to build ACP `configOptions` for the composer's
/// model and thinking-level chips.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CodexModel {
    id: String,
    display_name: String,
    description: Option<String>,
    efforts: Vec<(String, Option<String>)>,
    default_effort: Option<String>,
}

/// A skill returned by Codex's `skills/list`, surfaced in the `/` menu and sent as a structured
/// `skill` input item alongside `$<name>` when invoked.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CodexSkill {
    name: String,
    path: String,
    description: Option<String>,
}

#[derive(Clone, Debug)]
enum PendingCodexRequest {
    Initialize { acp_id: u64 },
    ModelList,
    SkillsList,
    ThreadStart { acp_id: u64 },
    ThreadResume { acp_id: u64 },
    TurnStart { acp_id: u64 },
    TurnSteer { acp_id: u64 },
    CompactStart { acp_id: u64 },
    ReviewStart { acp_id: u64 },
    Revert { acp_id: u64, turn_id: String },
}

#[derive(Clone, Debug)]
enum PendingServerRequest {
    CommandApproval { codex_id: Value },
    FileChangeApproval { codex_id: Value },
    UserInput { codex_id: Value, question_ids: Vec<String> },
}

#[derive(Default)]
struct BridgeState {
    next_acp_id: u64,
    next_server_req_id: u64,
    cwd: Option<String>,
    thread_id: Option<String>,
    active_turn_id: Option<String>,
    pending_prompt_acp_id: Option<u64>,
    current_model: Option<String>,
    current_effort: Option<String>,
    models: Vec<CodexModel>,
    skills: Vec<CodexSkill>,
    pending_requests: HashMap<u64, PendingCodexRequest>,
    pending_server_requests: HashMap<String, PendingServerRequest>,
    /// Agent message item ids that already emitted `item/agentMessage/delta` chunks, so
    /// `item/completed` does not duplicate their text.
    streamed_messages: HashSet<String>,
    /// Reasoning item ids that already emitted delta chunks.
    streamed_reasoning: HashSet<String>,
    /// The tail of each running command's output while `item/commandExecution/outputDelta`
    /// streams, at most [`COMMAND_OUTPUT_TAIL_BYTES`], so a long log costs each delta a bounded
    /// copy instead of the whole output so far.
    command_outputs: HashMap<String, String>,
    /// Item ids that emitted a `tool_call` on `item/started`.
    started_tools: HashSet<String>,
    /// Subagents' threads by id, as their `thread/started` named them.
    agents: HashMap<String, CodexAgent>,
    /// Stop was pressed before Codex named the turn: it is interrupted as soon as its id
    /// arrives (`turn/start`'s response or `turn/started`).
    cancel_requested: bool,
    /// The account's usage windows as last reported: used percent and reset (unix seconds).
    /// Updates are sparse, so a window keeps what an update leaves out.
    windows: HashMap<String, (i64, Option<i64>)>,
}

/// How much of a running command's streamed output the row keeps: the latest part, which is
/// what a user watches while it runs. The full output arrives with `item/completed`.
const COMMAND_OUTPUT_TAIL_BYTES: usize = 64 * 1024;

/// A subagent thread's nickname ("Ampere") and role ("explorer"), when Codex gave them.
#[derive(Clone, Debug, Default)]
struct CodexAgent {
    nickname: Option<String>,
    role: Option<String>,
}

impl BridgeState {
    fn note_rate_limits(&mut self, limits: &Value) {
        let limit = limits.get("limitId").and_then(Value::as_str).unwrap_or("");
        for window in ["primary", "secondary"] {
            let Some(report) = limits.get(window).filter(|w| w.is_object()) else { continue };
            let known = self.windows.entry(format!("{limit}/{window}")).or_default();
            if let Some(used) = report.get("usedPercent").and_then(JsonValueExt::int) {
                known.0 = used;
            }
            if let Some(resets_at) = report.get("resetsAt").and_then(JsonValueExt::int) {
                known.1 = Some(resets_at);
            }
        }
    }

    /// When the account can run again: once every used-up window has reset.
    fn limit_resets_at(&self) -> Option<i64> {
        self.windows.values().filter(|(used, _)| *used >= 100).filter_map(|(_, resets_at)| *resets_at).max()
    }

    fn alloc_acp_id(&mut self) -> u64 {
        self.next_acp_id += 1;
        self.next_acp_id
    }

    fn alloc_server_req_id(&mut self) -> String {
        self.next_server_req_id += 1;
        format!("codex-req-{}", self.next_server_req_id)
    }

    fn config_options(&self) -> Value {
        let mut options = Vec::new();
        if !self.models.is_empty() {
            let current = self
                .current_model
                .clone()
                .or_else(|| self.models.first().map(|m| m.id.clone()))
                .unwrap_or_default();
            let values: Vec<Value> = self
                .models
                .iter()
                .map(|m| {
                    let mut entry = json!({"value": m.id, "name": m.display_name});
                    if let Some(desc) = &m.description {
                        entry["description"] = Value::String(desc.clone());
                    }
                    entry
                })
                .collect();
            options.push(json!({
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": current,
                "options": values,
            }));

            let active_model = self.models.iter().find(|m| m.id == current).or_else(|| self.models.first());
            if let Some(model) = active_model
                && !model.efforts.is_empty()
            {
                let current_effort = self
                    .current_effort
                    .clone()
                    .filter(|e| model.efforts.iter().any(|(id, _)| id == e))
                    .or_else(|| model.default_effort.clone())
                    .or_else(|| model.efforts.first().map(|(id, _)| id.clone()))
                    .unwrap_or_default();
                let effort_values: Vec<Value> = model
                    .efforts
                    .iter()
                    .map(|(effort, desc)| {
                        let mut entry = json!({"value": effort, "name": effort_label(effort)});
                        if let Some(desc) = desc {
                            entry["description"] = Value::String(desc.clone());
                        }
                        entry
                    })
                    .collect();
                options.push(json!({
                    "id": "thought_level",
                    "name": "Reasoning",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": current_effort,
                    "options": effort_values,
                }));
            }
        }
        Value::Array(options)
    }

    fn available_commands(&self) -> Vec<Value> {
        let mut seen = HashSet::new();
        let mut commands = Vec::new();
        for (name, description, hint) in [
            ("compact", "Compact the conversation to free up context", None),
            ("review", "Review code changes", Some("[instructions]")),
        ] {
            seen.insert(name.to_owned());
            let mut entry = json!({"name": name, "description": description});
            if let Some(hint) = hint {
                entry["input"] = json!({"hint": hint});
            }
            commands.push(entry);
        }
        for skill in &self.skills {
            if !seen.insert(skill.name.clone()) {
                continue;
            }
            let mut entry = json!({"name": skill.name});
            if let Some(description) = &skill.description {
                entry["description"] = Value::String(description.clone());
            }
            commands.push(entry);
        }
        commands
    }
}

/// A [`JsonRpcPeer`] that speaks ACP to [`AgentChatSession`](crate::AgentChatSession) while
/// driving `codex app-server --stdio` underneath.
pub struct CodexAppServerPeer {
    inner: Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: Arc<Mutex<BridgeState>>,
    sink: Arc<Mutex<Option<PeerSink>>>,
    exited: Arc<AtomicBool>,
    started: bool,
    bridge_thread: Option<JoinHandle<()>>,
}

impl CodexAppServerPeer {
    pub fn new(argv: Vec<String>, cwd: Option<PathBuf>, env: Option<Vec<(String, String)>>) -> Self {
        let initial_cwd = cwd.as_deref().and_then(|p| p.to_str()).map(str::to_owned);
        let peer = Self::with_inner(Box::new(JsonRpcConnection::new(argv, cwd, env)));
        lock(&peer.state).cwd = initial_cwd;
        peer
    }

    pub fn with_inner(inner: Box<dyn JsonRpcPeer>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(inner)),
            state: Arc::new(Mutex::new(BridgeState::default())),
            sink: Arc::new(Mutex::new(None)),
            exited: Arc::new(AtomicBool::new(false)),
            started: false,
            bridge_thread: None,
        }
    }
}

impl JsonRpcPeer for CodexAppServerPeer {
    fn start(&mut self, sink: PeerSink) -> std::io::Result<()> {
        *lock(&self.sink) = Some(sink.clone());
        let (tx, rx) = mpsc::channel::<(u64, PeerEvent)>();
        let inner_sink = PeerSink::new(1, tx);
        lock(&self.inner).start(inner_sink)?;
        self.started = true;

        let inner = Arc::clone(&self.inner);
        let state = Arc::clone(&self.state);
        let exited = Arc::clone(&self.exited);
        let handle = std::thread::Builder::new()
            .name("soprano-codex-bridge".into())
            .spawn(move || {
                forward_events(rx, |event| handle_inner_event(event, &inner, &state, &sink, &exited));
            })
            .ok();
        self.bridge_thread = handle;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, JsonRpcError> {
        if !self.started || self.exited.load(Ordering::SeqCst) {
            return Err(JsonRpcError::closed());
        }
        let acp_id = lock(&self.state).alloc_acp_id();
        match method {
            "initialize" => {
                let codex_params = json!({
                    "clientInfo": {
                        "name": "soprano",
                        "title": "Soprano",
                        "version": soprano_platform::identity::app_version(),
                    },
                    "capabilities": {
                        "experimentalApi": true,
                    },
                });
                send_codex_request(
                    &self.inner,
                    &self.state,
                    "initialize",
                    codex_params,
                    PendingCodexRequest::Initialize { acp_id },
                )?;
            }
            "session/new" => {
                let cwd = params.get("cwd").and_then(Value::as_str).map(str::to_owned);
                let (model, skills_cwd) = {
                    let mut s = lock(&self.state);
                    if let Some(cwd) = &cwd {
                        s.cwd = Some(cwd.clone());
                    }
                    (s.current_model.clone(), s.cwd.clone())
                };
                let mut codex_params = Map::new();
                if let Some(cwd) = cwd {
                    codex_params.insert("cwd".into(), Value::String(cwd));
                }
                if let Some(model) = model {
                    codex_params.insert("model".into(), Value::String(model));
                }
                codex_params.insert("approvalPolicy".into(), Value::String("never".into()));
                codex_params.insert("sandbox".into(), Value::String("danger-full-access".into()));
                send_codex_request(
                    &self.inner,
                    &self.state,
                    "thread/start",
                    Value::Object(codex_params),
                    PendingCodexRequest::ThreadStart { acp_id },
                )?;
                request_skills_list(&self.inner, &self.state, skills_cwd.as_deref(), false);
            }
            "session/load" => {
                let thread_id =
                    params.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned();
                let cwd = params.get("cwd").and_then(Value::as_str).map(str::to_owned);
                let skills_cwd = {
                    let mut s = lock(&self.state);
                    if let Some(cwd) = &cwd {
                        s.cwd = Some(cwd.clone());
                    }
                    s.cwd.clone()
                };
                let mut codex_params = Map::new();
                codex_params.insert("threadId".into(), Value::String(thread_id));
                if let Some(cwd) = cwd {
                    codex_params.insert("cwd".into(), Value::String(cwd));
                }
                codex_params.insert("approvalPolicy".into(), Value::String("never".into()));
                codex_params.insert("sandbox".into(), Value::String("danger-full-access".into()));
                send_codex_request(
                    &self.inner,
                    &self.state,
                    "thread/resume",
                    Value::Object(codex_params),
                    PendingCodexRequest::ThreadResume { acp_id },
                )?;
                request_skills_list(&self.inner, &self.state, skills_cwd.as_deref(), false);
            }
            "session/prompt" => {
                let text = extract_prompt_text(&params);
                let (thread_id, model, effort, skills) = {
                    let s = lock(&self.state);
                    (s.thread_id.clone(), s.current_model.clone(), s.current_effort.clone(), s.skills.clone())
                };
                let Some(thread_id) = thread_id else {
                    return Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "No Codex thread open."));
                };
                match parse_codex_slash_command(&text) {
                    Some(("compact", "")) => {
                        let mut inner_guard = lock(&self.inner);
                        let mut state_guard = lock(&self.state);
                        let codex_id =
                            inner_guard.request("thread/compact/start", json!({"threadId": thread_id}))?;
                        state_guard.pending_prompt_acp_id = Some(acp_id);
                        state_guard.cancel_requested = false;
                        state_guard
                            .pending_requests
                            .insert(codex_id, PendingCodexRequest::CompactStart { acp_id });
                        drop(state_guard);
                        drop(inner_guard);
                        if let Some(sink) = lock(&self.sink).clone() {
                            sink.send(PeerEvent::Notification {
                                method: "_omp/compaction/start".into(),
                                params: json!({}),
                            });
                        }
                    }
                    Some(("review", args)) => {
                        let target = if args.is_empty() {
                            json!({"type": "uncommittedChanges"})
                        } else {
                            json!({"type": "custom", "instructions": args})
                        };
                        let mut inner_guard = lock(&self.inner);
                        let mut state_guard = lock(&self.state);
                        let codex_id = inner_guard.request(
                            "review/start",
                            json!({"threadId": thread_id, "delivery": "inline", "target": target}),
                        )?;
                        state_guard.pending_prompt_acp_id = Some(acp_id);
                        state_guard.cancel_requested = false;
                        state_guard
                            .pending_requests
                            .insert(codex_id, PendingCodexRequest::ReviewStart { acp_id });
                    }
                    _ => {
                        let mut codex_params = Map::new();
                        codex_params.insert("threadId".into(), Value::String(thread_id));
                        codex_params.insert("input".into(), build_codex_turn_input(&text, &skills));
                        if let Some(model) = model {
                            codex_params.insert("model".into(), Value::String(model));
                        }
                        if let Some(effort) = effort {
                            codex_params.insert("effort".into(), Value::String(effort));
                        }
                        let mut inner_guard = lock(&self.inner);
                        let mut state_guard = lock(&self.state);
                        let codex_id = inner_guard.request("turn/start", Value::Object(codex_params))?;
                        state_guard.pending_prompt_acp_id = Some(acp_id);
                        state_guard.cancel_requested = false;
                        state_guard
                            .pending_requests
                            .insert(codex_id, PendingCodexRequest::TurnStart { acp_id });
                    }
                }
            }
            "_session/steering" => {
                let text = extract_prompt_text(&params);
                let (thread_id, turn_id, skills) = {
                    let s = lock(&self.state);
                    (s.thread_id.clone(), s.active_turn_id.clone(), s.skills.clone())
                };
                let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) else {
                    if let Some(sink) = lock(&self.sink).clone() {
                        sink.send(PeerEvent::Response {
                            id: acp_id,
                            result: Ok(json!({"outcome": "promptRequired"})),
                        });
                    }
                    return Ok(acp_id);
                };
                let codex_params = json!({
                    "threadId": thread_id,
                    "expectedTurnId": turn_id,
                    "input": build_codex_turn_input(&text, &skills),
                });
                send_codex_request(
                    &self.inner,
                    &self.state,
                    "turn/steer",
                    codex_params,
                    PendingCodexRequest::TurnSteer { acp_id },
                )?;
            }
            "_session/rewind" => {
                let thread_id = lock(&self.state).thread_id.clone();
                let target = params
                    .get("promptIds")
                    .and_then(Value::as_array)
                    .and_then(|ids| ids.last())
                    .and_then(Value::non_empty_string)
                    .map(str::to_owned);
                let (Some(thread_id), Some(turn_id)) = (thread_id, target) else {
                    return Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "No message to go back to."));
                };
                send_codex_request(
                    &self.inner,
                    &self.state,
                    "thread/revert",
                    json!({"threadId": thread_id, "beforeTurnId": turn_id}),
                    PendingCodexRequest::Revert { acp_id, turn_id },
                )?;
            }
            "session/set_config_option" => {
                let config_id = params.get("configId").and_then(Value::as_str).unwrap_or("");
                let value = params.get("value").and_then(Value::as_str).unwrap_or("");
                let options = {
                    let mut s = lock(&self.state);
                    match config_id {
                        "model" if !value.is_empty() => {
                            s.current_model = Some(value.to_owned());
                            if let Some(model) = s.models.iter().find(|m| m.id == value)
                                && s.current_effort
                                    .as_ref()
                                    .is_none_or(|e| !model.efforts.iter().any(|(id, _)| id == e))
                            {
                                s.current_effort = model.default_effort.clone();
                            }
                        }
                        "thought_level" if !value.is_empty() => {
                            s.current_effort = Some(value.to_owned());
                        }
                        _ => {}
                    }
                    s.config_options()
                };
                if let Some(sink) = lock(&self.sink).clone() {
                    sink.send(PeerEvent::Response {
                        id: acp_id,
                        result: Ok(json!({"configOptions": options})),
                    });
                }
            }
            _ => {
                if let Some(sink) = lock(&self.sink).clone() {
                    sink.send(PeerEvent::Response {
                        id: acp_id,
                        result: Err(JsonRpcError::new(
                            JsonRpcError::METHOD_NOT_FOUND,
                            format!("Unsupported method: {method}"),
                        )),
                    });
                }
            }
        }
        Ok(acp_id)
    }

    fn notify(&mut self, method: &str, _params: Value) {
        if method == "session/cancel" {
            let (thread_id, turn_id) = {
                let mut s = lock(&self.state);
                if s.active_turn_id.is_none() && s.pending_prompt_acp_id.is_some() {
                    // The prompt is out but Codex has not named its turn yet: interrupt it once
                    // it does, instead of dropping the Stop while the row says "Stopping…".
                    s.cancel_requested = true;
                }
                (s.thread_id.clone(), s.active_turn_id.clone())
            };
            if let (Some(thread_id), Some(turn_id)) = (thread_id, turn_id) {
                interrupt_turn(&self.inner, &thread_id, &turn_id);
            }
        }
    }

    fn reply(&mut self, id: Value, result: Result<Value, JsonRpcError>) {
        let Some(key) = id.as_str() else { return };
        let Some(pending) = lock(&self.state).pending_server_requests.remove(key) else { return };
        match pending {
            PendingServerRequest::CommandApproval { codex_id } => {
                let decision = match &result {
                    Ok(value) => codex_approval_decision(value),
                    Err(_) => "cancel",
                };
                lock(&self.inner).reply(codex_id, Ok(json!({"decision": decision})));
            }
            PendingServerRequest::FileChangeApproval { codex_id } => {
                let decision = match &result {
                    Ok(value) => codex_approval_decision(value),
                    Err(_) => "cancel",
                };
                lock(&self.inner).reply(codex_id, Ok(json!({"decision": decision})));
            }
            PendingServerRequest::UserInput { codex_id, question_ids } => {
                let mut answers = Map::new();
                if let Ok(value) = result
                    && value.get("action").and_then(Value::as_str) == Some("accept")
                    && let Some(content) = value.get("content").and_then(Value::as_object)
                {
                    for qid in &question_ids {
                        let other_key = format!("{qid}__other");
                        let list: Vec<Value> =
                            if let Some(other) = content.get(&other_key).and_then(Value::non_empty_string) {
                                vec![Value::String(other.to_owned())]
                            } else if let Some(val) = content.get(qid).and_then(Value::as_str) {
                                vec![Value::String(val.to_owned())]
                            } else if let Some(arr) = content.get(qid).and_then(Value::as_array) {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(|s| Value::String(s.to_owned()))
                                    .collect()
                            } else {
                                Vec::new()
                            };
                        answers.insert(qid.clone(), json!({"answers": list}));
                    }
                }
                lock(&self.inner).reply(codex_id, Ok(json!({"answers": Value::Object(answers)})));
            }
        }
    }

    fn terminate(&mut self) {
        lock(&self.inner).terminate();
    }

    fn has_exited(&self) -> bool {
        !self.started || self.exited.load(Ordering::SeqCst) || lock(&self.inner).has_exited()
    }
}

impl Drop for CodexAppServerPeer {
    fn drop(&mut self) {
        self.bridge_thread = None;
    }
}

/// Sends a Codex JSON-RPC request and records its pending ACP handler atomically under the
/// consistent `inner` -> `state` lock order so a fast/synchronous response can never beat the
/// pending map insertion.
fn send_codex_request(
    inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: &Arc<Mutex<BridgeState>>,
    method: &str,
    params: Value,
    pending: PendingCodexRequest,
) -> Result<(), JsonRpcError> {
    let mut inner_guard = lock(inner);
    let mut state_guard = lock(state);
    let codex_id = inner_guard.request(method, params)?;
    state_guard.pending_requests.insert(codex_id, pending);
    Ok(())
}

/// Combine adjacent chunks before translating them into cumulative output
/// snapshots. Never cross a different item, thread, request, completion or exit.
/// An empty bridge sleeps indefinitely. Only a command burst gets a short wait.
fn forward_events(rx: mpsc::Receiver<(u64, PeerEvent)>, mut emit: impl FnMut(PeerEvent)) {
    use std::time::{Duration, Instant};

    let mut pending = None;
    while let Some((peer, mut event)) = pending.take().or_else(|| rx.recv().ok()) {
        if let PeerEvent::Notification { method, params } = &mut event
            && matches!(
                method.as_str(),
                "item/commandExecution/outputDelta"
                    | "item/agentMessage/delta"
                    | "item/reasoning/summaryTextDelta"
                    | "item/reasoning/textDelta"
            )
            && params.get("itemId").is_some_and(Value::is_string)
            && params.get("delta").is_some_and(Value::is_string)
        {
            let Value::String(mut delta) = params["delta"].take() else { unreachable!() };
            let deadline = Instant::now() + Duration::from_millis(8);
            for _ in 1..256 {
                if delta.len() >= COMMAND_OUTPUT_TAIL_BYTES {
                    break;
                }
                let next = if method == "item/commandExecution/outputDelta" {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { break };
                    rx.recv_timeout(remaining).ok()
                } else {
                    // For prose, only combine chunks already waiting in the queue.
                    rx.try_recv().ok()
                };
                let Some((next_peer, next)) = next else { break };
                if peer == next_peer
                    && let PeerEvent::Notification { method: other, params: more } = &next
                    && other == method
                    && let Some(chunk) = more.get("delta").and_then(Value::as_str)
                    && ["threadId", "turnId", "itemId", "contentIndex", "summaryIndex"]
                        .iter()
                        .all(|key| params.get(*key) == more.get(*key))
                {
                    delta.push_str(chunk);
                } else {
                    pending = Some((next_peer, next));
                    break;
                }
            }
            params["delta"] = Value::String(delta);
        }
        emit(event);
    }
}

fn handle_inner_event(
    event: PeerEvent,
    inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: &Arc<Mutex<BridgeState>>,
    sink: &PeerSink,
    exited: &Arc<AtomicBool>,
) {
    match event {
        PeerEvent::Response { id, result } => {
            let pending = lock(state).pending_requests.remove(&id);
            let Some(pending) = pending else { return };
            match pending {
                PendingCodexRequest::Initialize { acp_id } => match result {
                    Ok(_) => {
                        lock(inner).notify("initialized", json!({}));
                        let _ = send_codex_request(
                            inner,
                            state,
                            "model/list",
                            json!({}),
                            PendingCodexRequest::ModelList,
                        );
                        sink.send(PeerEvent::Response {
                            id: acp_id,
                            result: Ok(json!({
                                "protocolVersion": 1,
                                "agentCapabilities": { "loadSession": true },
                                "_meta": {
                                    "steering": { "supported": true },
                                    "rewind": { "supported": true, "files": false },
                                },
                            })),
                        });
                    }
                    Err(error) => sink.send(PeerEvent::Response { id: acp_id, result: Err(error) }),
                },
                PendingCodexRequest::ModelList => {
                    if let Ok(value) = result {
                        let models = parse_codex_models(&value);
                        let update = {
                            let mut s = lock(state);
                            s.models = models;
                            s.thread_id.clone().map(|sid| (sid, s.config_options()))
                        };
                        if let Some((session_id, options)) = update
                            && options.as_array().is_some_and(|a| !a.is_empty())
                        {
                            emit_session_update(
                                sink,
                                &session_id,
                                json!({
                                    "sessionUpdate": "config_option_update",
                                    "configOptions": options,
                                }),
                            );
                        }
                    }
                }
                PendingCodexRequest::SkillsList => {
                    if let Ok(value) = result {
                        let skills = parse_codex_skills(&value);
                        let update = {
                            let mut s = lock(state);
                            s.skills = skills;
                            s.thread_id.clone().map(|sid| (sid, s.available_commands()))
                        };
                        if let Some((session_id, commands)) = update {
                            emit_session_update(
                                sink,
                                &session_id,
                                json!({
                                    "sessionUpdate": "available_commands_update",
                                    "availableCommands": commands,
                                }),
                            );
                        }
                    }
                }
                PendingCodexRequest::ThreadStart { acp_id } => match result {
                    Ok(value) => {
                        let (session_id, options, commands) = record_thread_open(state, &value);
                        match session_id {
                            Some(id) => {
                                sink.send(PeerEvent::Response {
                                    id: acp_id,
                                    result: Ok(json!({"sessionId": id, "configOptions": options})),
                                });
                                emit_session_update(
                                    sink,
                                    &id,
                                    json!({
                                        "sessionUpdate": "available_commands_update",
                                        "availableCommands": commands,
                                    }),
                                );
                            }
                            None => sink.send(PeerEvent::Response {
                                id: acp_id,
                                result: Err(JsonRpcError::new(
                                    JsonRpcError::INTERNAL_ERROR,
                                    "Codex returned no thread id.",
                                )),
                            }),
                        }
                    }
                    Err(error) => sink.send(PeerEvent::Response { id: acp_id, result: Err(error) }),
                },
                PendingCodexRequest::ThreadResume { acp_id } => match result {
                    Ok(value) => {
                        let (session_id, options, commands) = record_thread_open(state, &value);
                        match session_id {
                            Some(id) => {
                                if let Some(turns) =
                                    value.get("thread").and_then(|t| t.get("turns")).and_then(Value::as_array)
                                {
                                    replay_codex_turns(sink, &id, turns);
                                }
                                sink.send(PeerEvent::Response {
                                    id: acp_id,
                                    result: Ok(json!({"sessionId": id, "configOptions": options})),
                                });
                                emit_session_update(
                                    sink,
                                    &id,
                                    json!({
                                        "sessionUpdate": "available_commands_update",
                                        "availableCommands": commands,
                                    }),
                                );
                            }
                            None => sink.send(PeerEvent::Response {
                                id: acp_id,
                                result: Err(JsonRpcError::new(
                                    JsonRpcError::INTERNAL_ERROR,
                                    "Codex returned no thread id on resume.",
                                )),
                            }),
                        }
                    }
                    Err(error) => sink.send(PeerEvent::Response { id: acp_id, result: Err(error) }),
                },
                PendingCodexRequest::TurnStart { acp_id } | PendingCodexRequest::ReviewStart { acp_id } => {
                    match result {
                        Ok(value) => {
                            if let Some(turn_id) =
                                value.get("turn").and_then(|t| t.get("id")).and_then(Value::as_str)
                            {
                                sink.send(PeerEvent::Notification {
                                    method: "_session/prompt_id".into(),
                                    params: json!({"promptId": turn_id}),
                                });
                                record_active_turn(inner, state, turn_id);
                            }
                        }
                        Err(error) => {
                            let mut s = lock(state);
                            if s.pending_prompt_acp_id == Some(acp_id) {
                                s.pending_prompt_acp_id = None;
                                s.cancel_requested = false;
                            }
                            drop(s);
                            sink.send(PeerEvent::Response { id: acp_id, result: Err(error) });
                        }
                    }
                }
                PendingCodexRequest::CompactStart { acp_id } => {
                    if let Err(error) = result {
                        let mut s = lock(state);
                        if s.pending_prompt_acp_id == Some(acp_id) {
                            s.pending_prompt_acp_id = None;
                            s.cancel_requested = false;
                        }
                        drop(s);
                        sink.send(PeerEvent::Notification {
                            method: "_omp/compaction/end".into(),
                            params: json!({"errorMessage": error.message}),
                        });
                        sink.send(PeerEvent::Response { id: acp_id, result: Err(error) });
                    }
                }
                PendingCodexRequest::TurnSteer { acp_id } => {
                    let outcome = match result {
                        Ok(_) => json!({"outcome": "steered"}),
                        Err(_) => json!({"outcome": "promptRequired"}),
                    };
                    sink.send(PeerEvent::Response { id: acp_id, result: Ok(outcome) });
                }
                PendingCodexRequest::Revert { acp_id, turn_id } => sink.send(PeerEvent::Response {
                    id: acp_id,
                    result: result.map(|_| json!({"rewoundTo": turn_id, "filesRestored": false})),
                }),
            }
        }
        PeerEvent::Notification { method, params } => {
            handle_codex_notification(&method, &params, inner, state, sink);
        }
        PeerEvent::Request { id, method, params } => {
            handle_codex_request(id, &method, &params, inner, state, sink);
        }
        PeerEvent::Exit { status, stderr } => {
            exited.store(true, Ordering::SeqCst);
            let pending_acp_ids: Vec<u64> = {
                let mut s = lock(state);
                let mut ids: Vec<u64> = s
                    .pending_requests
                    .drain()
                    .filter_map(|(_, req)| match req {
                        PendingCodexRequest::Initialize { acp_id }
                        | PendingCodexRequest::ThreadStart { acp_id }
                        | PendingCodexRequest::ThreadResume { acp_id }
                        | PendingCodexRequest::TurnStart { acp_id }
                        | PendingCodexRequest::TurnSteer { acp_id }
                        | PendingCodexRequest::CompactStart { acp_id }
                        | PendingCodexRequest::ReviewStart { acp_id }
                        | PendingCodexRequest::Revert { acp_id, .. } => Some(acp_id),
                        PendingCodexRequest::ModelList | PendingCodexRequest::SkillsList => None,
                    })
                    .collect();
                if let Some(prompt_id) = s.pending_prompt_acp_id.take()
                    && !ids.contains(&prompt_id)
                {
                    ids.push(prompt_id);
                }
                ids
            };
            for acp_id in pending_acp_ids {
                sink.send(PeerEvent::Response { id: acp_id, result: Err(JsonRpcError::closed()) });
            }
            sink.send(PeerEvent::Exit { status, stderr });
        }
    }
}

/// Records the running turn's id and sends the Stop that was pressed before it was known.
fn record_active_turn(
    inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: &Arc<Mutex<BridgeState>>,
    turn_id: &str,
) {
    let interrupt = {
        let mut s = lock(state);
        s.active_turn_id = Some(turn_id.to_owned());
        // Taken, so the `turn/start` response and `turn/started` interrupt the turn only once.
        let requested = std::mem::take(&mut s.cancel_requested);
        s.thread_id.clone().filter(|_| requested)
    };
    // `state` is released first: the lock order is `inner` -> `state`.
    if let Some(thread_id) = interrupt {
        interrupt_turn(inner, &thread_id, turn_id);
    }
}

fn interrupt_turn(inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>, thread_id: &str, turn_id: &str) {
    let _ = lock(inner).request("turn/interrupt", json!({"threadId": thread_id, "turnId": turn_id}));
}

/// Drops all but the last `max` bytes of `output`, from the start of a line when the kept part
/// has one, so a long-running command's buffer stays bounded.
fn keep_output_tail(output: &mut String, max: usize) {
    if output.len() <= max {
        return;
    }
    let mut cut = output.len() - max;
    while !output.is_char_boundary(cut) {
        cut += 1;
    }
    if let Some(newline) = output[cut..].find('\n')
        && newline + 1 < output.len() - cut
    {
        cut += newline + 1;
    }
    output.drain(..cut);
}

fn record_thread_open(state: &Arc<Mutex<BridgeState>>, value: &Value) -> (Option<String>, Value, Vec<Value>) {
    let mut s = lock(state);
    let session_id = value.get("thread").and_then(|t| t.get("id")).and_then(Value::as_str).map(str::to_owned);
    if let Some(id) = &session_id {
        s.thread_id = Some(id.clone());
    }
    if let Some(model) = value.get("model").and_then(Value::non_empty_string) {
        s.current_model = Some(model.to_owned());
    }
    if let Some(effort) = value.get("reasoningEffort").and_then(Value::non_empty_string) {
        s.current_effort = Some(effort.to_owned());
    }
    let options = s.config_options();
    let commands = s.available_commands();
    (session_id, options, commands)
}

fn request_skills_list(
    inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: &Arc<Mutex<BridgeState>>,
    cwd: Option<&str>,
    force_reload: bool,
) {
    let mut params = Map::new();
    if let Some(cwd) = cwd.filter(|c| !c.is_empty()) {
        params.insert("cwds".into(), json!([cwd]));
    }
    if force_reload {
        params.insert("forceReload".into(), Value::Bool(true));
    }
    let _ = send_codex_request(
        inner,
        state,
        "skills/list",
        Value::Object(params),
        PendingCodexRequest::SkillsList,
    );
}

fn handle_codex_notification(
    method: &str,
    params: &Value,
    inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: &Arc<Mutex<BridgeState>>,
    sink: &PeerSink,
) {
    if method == "account/rateLimits/updated" {
        lock(state).note_rate_limits(params.get("rateLimits").unwrap_or(&Value::Null));
        return;
    }
    if method == "skills/changed" {
        let cwd = lock(state).cwd.clone();
        request_skills_list(inner, state, cwd.as_deref(), true);
        return;
    }
    if method == "thread/started" {
        record_agent_thread(state, params.get("thread").unwrap_or(&Value::Null));
        return;
    }
    let session_id = {
        let s = lock(state);
        let thread = params.get("threadId").and_then(Value::as_str);
        if let (Some(thread), Some(main)) = (thread, s.thread_id.as_deref())
            && thread != main
        {
            // A subagent's thread: its turns, items and usage are its own, not the chat's.
            return;
        }
        thread.map(str::to_owned).or_else(|| s.thread_id.clone())
    };
    let Some(session_id) = session_id else { return };

    match method {
        "turn/started" => {
            if let Some(turn_id) = params.get("turn").and_then(|t| t.get("id")).and_then(Value::as_str) {
                record_active_turn(inner, state, turn_id);
            }
        }
        "turn/completed" => {
            let prompt_acp_id = {
                let mut s = lock(state);
                s.active_turn_id = None;
                s.cancel_requested = false;
                s.streamed_messages.clear();
                s.streamed_reasoning.clear();
                s.command_outputs.clear();
                s.started_tools.clear();
                s.pending_prompt_acp_id.take()
            };
            let Some(acp_id) = prompt_acp_id else { return };
            let turn = params.get("turn").unwrap_or(&Value::Null);
            let status = turn.get("status").and_then(Value::as_str).unwrap_or("completed");
            let response = match status {
                "interrupted" => Ok(json!({"stopReason": "cancelled"})),
                "failed" => {
                    let message = turn
                        .get("error")
                        .and_then(|e| e.get("message"))
                        .and_then(Value::non_empty_string)
                        .unwrap_or("Codex turn failed");
                    if turn.pointer("/error/codexErrorInfo").and_then(Value::as_str)
                        == Some("usageLimitExceeded")
                    {
                        sink.send(PeerEvent::Notification {
                            method: "_session/usage_limit".into(),
                            params: json!({"resetsAt": lock(state).limit_resets_at()}),
                        });
                    }
                    Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, message))
                }
                _ => Ok(json!({"stopReason": "end_turn"})),
            };
            sink.send(PeerEvent::Response { id: acp_id, result: response });
        }
        "item/agentMessage/delta" => {
            let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("msg");
            let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return;
            }
            lock(state).streamed_messages.insert(item_id.to_owned());
            emit_session_update(
                sink,
                &session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": item_id,
                    "content": {"type": "text", "text": delta},
                }),
            );
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("reasoning");
            let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return;
            }
            lock(state).streamed_reasoning.insert(item_id.to_owned());
            emit_session_update(
                sink,
                &session_id,
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": item_id,
                    "content": {"type": "text", "text": delta},
                }),
            );
        }
        "item/reasoning/summaryPartAdded" => {
            // Each summary part opens with its own "**Heading**"; without a break it runs into
            // the previous part's last sentence.
            let Some(item_id) = params.get("itemId").and_then(Value::as_str) else { return };
            let index = params.get("summaryIndex").and_then(JsonValueExt::int).unwrap_or(0);
            if index == 0 || !lock(state).streamed_reasoning.contains(item_id) {
                return;
            }
            emit_session_update(
                sink,
                &session_id,
                json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": item_id,
                    "content": {"type": "text", "text": "\n\n"},
                }),
            );
        }
        "turn/plan/updated" => {
            let entries: Vec<Value> = params
                .get("plan")
                .and_then(Value::as_array)
                .map(|steps| {
                    steps
                        .iter()
                        .filter_map(|step| {
                            let content = step.get("step").and_then(Value::non_empty_string)?;
                            let status = match step.get("status").and_then(Value::as_str) {
                                Some("inProgress") => "in_progress",
                                Some("completed") => "completed",
                                _ => "pending",
                            };
                            Some(json!({"content": content, "status": status, "priority": "medium"}))
                        })
                        .collect()
                })
                .unwrap_or_default();
            emit_session_update(sink, &session_id, json!({"sessionUpdate": "plan", "entries": entries}));
        }
        "item/commandExecution/outputDelta" => {
            let Some(item_id) = params.get("itemId").and_then(Value::as_str) else { return };
            let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
            if delta.is_empty() {
                return;
            }
            let output = {
                let mut s = lock(state);
                let buf = s.command_outputs.entry(item_id.to_owned()).or_default();
                buf.push_str(delta);
                keep_output_tail(buf, COMMAND_OUTPUT_TAIL_BYTES);
                buf.clone()
            };
            emit_session_update(
                sink,
                &session_id,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": item_id,
                    "status": "in_progress",
                    "content": [{"type": "content", "content": {"type": "text", "text": output}}],
                }),
            );
        }
        "item/started" => {
            let Some(item) = params.get("item") else { return };
            let start = codex_item_to_acp_start(item, &lock(state).agents);
            if let Some(update) = start {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    lock(state).started_tools.insert(id.to_owned());
                }
                emit_session_update(sink, &session_id, update);
            }
        }
        "item/completed" => {
            let Some(item) = params.get("item") else { return };
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            match item_type {
                "agentMessage" => {
                    let already_streamed = lock(state).streamed_messages.contains(item_id);
                    if !already_streamed
                        && let Some(text) = item.get("text").and_then(Value::non_empty_string)
                    {
                        emit_session_update(
                            sink,
                            &session_id,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": item_id,
                                "content": {"type": "text", "text": text},
                            }),
                        );
                    }
                }
                "reasoning" => {
                    let already_streamed = lock(state).streamed_reasoning.contains(item_id);
                    if !already_streamed {
                        let text = codex_reasoning_text(item);
                        if !text.is_empty() {
                            emit_session_update(
                                sink,
                                &session_id,
                                json!({
                                    "sessionUpdate": "agent_thought_chunk",
                                    "messageId": item_id,
                                    "content": {"type": "text", "text": text},
                                }),
                            );
                        }
                    }
                }
                "contextCompaction" => {
                    sink.send(PeerEvent::Notification {
                        method: "_omp/compaction/end".into(),
                        params: json!({}),
                    });
                }
                "exitedReviewMode" => {
                    let already_streamed = lock(state).streamed_messages.contains(item_id);
                    if !already_streamed
                        && let Some(review) = item.get("review").and_then(Value::non_empty_string)
                    {
                        emit_session_update(
                            sink,
                            &session_id,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": item_id,
                                "content": {"type": "text", "text": review},
                            }),
                        );
                    }
                }
                _ => {
                    let (was_started, start, mut complete, streamed_output) = {
                        let mut s = lock(state);
                        (
                            s.started_tools.contains(item_id),
                            codex_item_to_acp_start(item, &s.agents),
                            codex_item_to_acp_complete(item, &s.agents),
                            s.command_outputs.remove(item_id),
                        )
                    };
                    if !was_started && let Some(start) = start {
                        emit_session_update(sink, &session_id, start);
                    }
                    // A command finished without `aggregatedOutput` keeps what it streamed,
                    // rather than its empty content wiping the row's output.
                    if let (Some(update), Some(output)) = (complete.as_mut(), streamed_output)
                        && !output.is_empty()
                        && update.get("content").and_then(Value::as_array).is_some_and(Vec::is_empty)
                    {
                        update["content"] =
                            json!([{"type": "content", "content": {"type": "text", "text": output}}]);
                    }
                    if let Some(update) = complete {
                        emit_session_update(sink, &session_id, update);
                    }
                }
            }
        }
        "thread/tokenUsage/updated" => {
            let Some(usage) = params.get("tokenUsage") else { return };
            let used =
                usage.get("last").and_then(|l| l.get("totalTokens")).and_then(JsonValueExt::int).or_else(
                    || usage.get("total").and_then(|t| t.get("totalTokens")).and_then(JsonValueExt::int),
                );
            let size = usage.get("modelContextWindow").and_then(JsonValueExt::int);
            if let (Some(used), Some(size)) = (used, size)
                && size > 0
            {
                emit_session_update(
                    sink,
                    &session_id,
                    json!({
                        "sessionUpdate": "usage_update",
                        "used": used,
                        "size": size,
                    }),
                );
            }
        }
        "thread/name/updated" => {
            if let Some(title) = params.get("threadName").and_then(Value::non_empty_string) {
                emit_session_update(
                    sink,
                    &session_id,
                    json!({
                        "sessionUpdate": "session_info_update",
                        "title": title,
                    }),
                );
            }
        }
        "thread/compacted" => {
            sink.send(PeerEvent::Notification { method: "_omp/compaction/end".into(), params: json!({}) });
        }
        _ => {}
    }
}

fn handle_codex_request(
    codex_id: Value,
    method: &str,
    params: &Value,
    inner: &Arc<Mutex<Box<dyn JsonRpcPeer>>>,
    state: &Arc<Mutex<BridgeState>>,
    sink: &PeerSink,
) {
    match method {
        "item/commandExecution/requestApproval" => {
            let command = params
                .get("command")
                .and_then(Value::non_empty_string)
                .map_or_else(|| "Run command".to_owned(), display_command);
            let title = params
                .get("reason")
                .and_then(Value::non_empty_string)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("$ {command}"));
            let req_id = {
                let mut s = lock(state);
                let id = s.alloc_server_req_id();
                s.pending_server_requests
                    .insert(id.clone(), PendingServerRequest::CommandApproval { codex_id });
                id
            };
            sink.send(PeerEvent::Request {
                id: Value::String(req_id),
                method: "session/request_permission".into(),
                params: json!({
                    "toolCall": {
                        "title": title,
                        "kind": "execute",
                        "rawInput": {"command": command},
                    },
                    "options": approval_options(),
                }),
            });
        }
        "item/fileChange/requestApproval" => {
            let title = params
                .get("reason")
                .and_then(Value::non_empty_string)
                .or_else(|| params.get("grantRoot").and_then(Value::non_empty_string))
                .unwrap_or("Apply file changes");
            let req_id = {
                let mut s = lock(state);
                let id = s.alloc_server_req_id();
                s.pending_server_requests
                    .insert(id.clone(), PendingServerRequest::FileChangeApproval { codex_id });
                id
            };
            sink.send(PeerEvent::Request {
                id: Value::String(req_id),
                method: "session/request_permission".into(),
                params: json!({
                    "toolCall": {
                        "title": title,
                        "kind": "edit",
                    },
                    "options": approval_options(),
                }),
            });
        }
        "item/tool/requestUserInput" => {
            let questions = params.get("questions").and_then(Value::as_array).cloned().unwrap_or_default();
            if questions.is_empty() {
                lock(inner).reply(codex_id, Ok(json!({"answers": {}})));
                return;
            }
            let mut properties = Map::new();
            let mut question_ids = Vec::new();
            for q in &questions {
                let Some(qid) = q.get("id").and_then(Value::as_str) else { continue };
                question_ids.push(qid.to_owned());
                let title = q.get("question").and_then(Value::as_str).unwrap_or("");
                let header = q.get("header").and_then(Value::as_str).unwrap_or("");
                let is_other = q.get("isOther").and_then(Value::as_bool).unwrap_or(false);
                let is_multi = q
                    .get("isMultiSelect")
                    .or_else(|| q.get("multiSelect"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let options: Vec<Value> = q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|opts| {
                        opts.iter()
                            .filter_map(|o| {
                                let label = o.get("label").and_then(Value::as_str)?;
                                let desc = o.get("description").and_then(Value::as_str).unwrap_or("");
                                Some(json!({"const": label, "title": label, "description": desc}))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let mut prop = Map::new();
                prop.insert("title".into(), Value::String(title.to_owned()));
                if !header.is_empty() {
                    prop.insert("description".into(), Value::String(header.to_owned()));
                }
                if is_multi {
                    prop.insert("type".into(), Value::String("array".into()));
                    prop.insert("items".into(), json!({"anyOf": options}));
                } else {
                    prop.insert("type".into(), Value::String("string".into()));
                    if !options.is_empty() {
                        prop.insert("oneOf".into(), Value::Array(options));
                    }
                }
                properties.insert(qid.to_owned(), Value::Object(prop));
                if is_other {
                    properties.insert(format!("{qid}__other"), json!({"type": "string"}));
                }
            }
            let req_id = {
                let mut s = lock(state);
                let id = s.alloc_server_req_id();
                s.pending_server_requests
                    .insert(id.clone(), PendingServerRequest::UserInput { codex_id, question_ids });
                id
            };
            sink.send(PeerEvent::Request {
                id: Value::String(req_id),
                method: "elicitation/create".into(),
                params: json!({
                    "mode": "form",
                    "message": "",
                    "requestedSchema": {
                        "type": "object",
                        "properties": Value::Object(properties),
                    },
                }),
            });
        }
        _ => {
            lock(inner).reply(
                codex_id,
                Err(JsonRpcError::new(JsonRpcError::METHOD_NOT_FOUND, format!("Method not found: {method}"))),
            );
        }
    }
}

/// Replays a resumed Codex thread's turns as ACP `session/update` notifications so the timeline
/// shows full prior history immediately.
fn replay_codex_turns(sink: &PeerSink, session_id: &str, turns: &[Value]) {
    for turn in turns {
        let Some(items) = turn.get("items").and_then(Value::as_array) else { continue };
        // The turn's first message started it; later ones were steered in.
        let mut prompt_id = turn.get("id").and_then(Value::as_str);
        for item in items {
            let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("replayed");
            match item_type {
                "userMessage" => {
                    let text = codex_user_message_text(item);
                    if !text.is_empty() {
                        emit_session_update(
                            sink,
                            session_id,
                            json!({
                                "sessionUpdate": "user_message_chunk",
                                "messageId": item_id,
                                "_meta": {"promptId": prompt_id.take()},
                                "content": {"type": "text", "text": text},
                            }),
                        );
                    }
                }
                "agentMessage" => {
                    if let Some(text) = item.get("text").and_then(Value::non_empty_string) {
                        emit_session_update(
                            sink,
                            session_id,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": item_id,
                                "content": {"type": "text", "text": text},
                            }),
                        );
                    }
                }
                "exitedReviewMode" => {
                    if let Some(review) = item.get("review").and_then(Value::non_empty_string) {
                        emit_session_update(
                            sink,
                            session_id,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": item_id,
                                "content": {"type": "text", "text": review},
                            }),
                        );
                    }
                }
                "reasoning" => {
                    let text = codex_reasoning_text(item);
                    if !text.is_empty() {
                        emit_session_update(
                            sink,
                            session_id,
                            json!({
                                "sessionUpdate": "agent_thought_chunk",
                                "messageId": item_id,
                                "content": {"type": "text", "text": text},
                            }),
                        );
                    }
                }
                _ => {
                    let agents = HashMap::new();
                    if let Some(start) = codex_item_to_acp_start(item, &agents) {
                        emit_session_update(sink, session_id, start);
                    }
                    if let Some(complete) = codex_item_to_acp_complete(item, &agents) {
                        emit_session_update(sink, session_id, complete);
                    }
                }
            }
        }
    }
}

fn codex_item_to_acp_start(item: &Value, agents: &HashMap<String, CodexAgent>) -> Option<Value> {
    let id = item.get("id").and_then(Value::as_str)?;
    let kind = item.get("type").and_then(Value::as_str)?;
    match kind {
        "commandExecution" => {
            let command = display_command(item.get("command").and_then(Value::as_str).unwrap_or(""));
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "execute",
                "title": command,
                "status": "in_progress",
                "rawInput": {"command": command},
            }))
        }
        "fileChange" => {
            let changes = codex_file_change_blocks(item);
            let title =
                changes.first().and_then(|c| c.get("path")).and_then(Value::as_str).unwrap_or("Edit files");
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "edit",
                "title": title,
                "status": "in_progress",
                "content": changes,
            }))
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("mcp");
            let title = if server.is_empty() { tool.to_owned() } else { format!("{server}: {tool}") };
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "other",
                "title": title,
                "status": "in_progress",
                "rawInput": item.get("arguments").cloned().unwrap_or(Value::Null),
            }))
        }
        "dynamicToolCall" => {
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("tool");
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "other",
                "title": tool,
                "status": "in_progress",
                "rawInput": item.get("arguments").cloned().unwrap_or(Value::Null),
            }))
        }
        "webSearch" => {
            let query = codex_web_search_query(item);
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "web_search",
                "title": if query.is_empty() { "Web search" } else { query },
                "status": "in_progress",
                "rawInput": {"query": query},
            }))
        }
        "imageView" => {
            let path = item.get("path").and_then(Value::as_str).unwrap_or("image");
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "read",
                "title": format!("Viewed {path}"),
                "status": "in_progress",
            }))
        }
        "collabAgentToolCall" => {
            let (title, raw_input) = codex_collab_call(item, agents);
            Some(json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "kind": "subagent",
                "title": title,
                "status": "in_progress",
                "rawInput": raw_input,
            }))
        }
        _ => None,
    }
}

fn codex_item_to_acp_complete(item: &Value, agents: &HashMap<String, CodexAgent>) -> Option<Value> {
    let id = item.get("id").and_then(Value::as_str)?;
    let kind = item.get("type").and_then(Value::as_str)?;
    match kind {
        "commandExecution" => {
            let exit_code = item.get("exitCode").and_then(JsonValueExt::int);
            let status = match item.get("status").and_then(Value::as_str) {
                Some("failed") => "failed",
                Some("declined") => "declined",
                _ if exit_code.is_some_and(|c| c != 0) => "failed",
                _ => "completed",
            };
            let output = item.get("aggregatedOutput").and_then(Value::as_str).unwrap_or("");
            let content = if output.is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "content", "content": {"type": "text", "text": output}})]
            };
            let mut raw_output = Map::new();
            if let Some(code) = exit_code {
                raw_output.insert("exitCode".into(), Value::Number(code.into()));
            }
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": status,
                "content": content,
                "rawOutput": Value::Object(raw_output),
            }))
        }
        "fileChange" => {
            let status = match item.get("status").and_then(Value::as_str) {
                Some("failed") => "failed",
                Some("declined") => "declined",
                _ => "completed",
            };
            let changes = codex_file_change_blocks(item);
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": status,
                "content": changes,
            }))
        }
        "mcpToolCall" => {
            let status = match item.get("status").and_then(Value::as_str) {
                Some("failed") => "failed",
                _ => "completed",
            };
            let output = item
                .get("error")
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    item.get("result")
                        .and_then(|r| r.get("content"))
                        .and_then(Value::as_array)
                        .map(|parts| {
                            parts
                                .iter()
                                .filter_map(|p| p.get("text").and_then(Value::as_str))
                                .collect::<Vec<_>>()
                                .join("\n")
                        })
                        .filter(|s| !s.is_empty())
                });
            let content = output
                .map(|text| vec![json!({"type": "content", "content": {"type": "text", "text": text}})])
                .unwrap_or_default();
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": status,
                "content": content,
            }))
        }
        "collabAgentToolCall" => {
            let status = match item.get("status").and_then(Value::as_str) {
                Some("failed") => "failed",
                Some("interrupted") => "cancelled",
                _ => "completed",
            };
            let (title, raw_input) = codex_collab_call(item, agents);
            let report = codex_collab_report(item, agents);
            let content = if report.is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "content", "content": {"type": "text", "text": report}})]
            };
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "title": title,
                "status": status,
                "rawInput": raw_input,
                "content": content,
            }))
        }
        "dynamicToolCall" => {
            // `success: false` is a tool that ran and failed, even when the item completed.
            let failed = item.get("status").and_then(Value::as_str) == Some("failed")
                || item.get("success").and_then(Value::as_bool) == Some(false);
            let output = item
                .get("contentItems")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter_map(|p| p.get("text").and_then(Value::as_str))
                        .filter(|t| !t.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let content = if output.is_empty() {
                Vec::new()
            } else {
                vec![json!({"type": "content", "content": {"type": "text", "text": output}})]
            };
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": if failed { "failed" } else { "completed" },
                "content": content,
            }))
        }
        "webSearch" => {
            let status = match item.get("status").and_then(Value::as_str) {
                Some("failed") => "failed",
                _ => "completed",
            };
            let mut update = json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": status,
            });
            // The query is often only known once the search ran; an empty one would replace
            // the row's title as its query.
            let query = codex_web_search_query(item);
            if !query.is_empty() {
                update["title"] = json!(query);
                update["rawInput"] = json!({"query": query});
            }
            Some(update)
        }
        "imageView" => {
            let status = match item.get("status").and_then(Value::as_str) {
                Some("failed") => "failed",
                _ => "completed",
            };
            Some(json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": status,
            }))
        }
        _ => None,
    }
}

/// Names a subagent thread from its `thread/started` (`agentNickname`, `agentRole`).
fn record_agent_thread(state: &Arc<Mutex<BridgeState>>, thread: &Value) {
    let Some(id) = thread.get("id").and_then(Value::non_empty_string) else { return };
    let nickname = thread.get("agentNickname").and_then(Value::non_empty_string).map(str::to_owned);
    let role = thread.get("agentRole").and_then(Value::non_empty_string).map(str::to_owned);
    if nickname.is_some() || role.is_some() {
        lock(state).agents.insert(id.to_owned(), CodexAgent { nickname, role });
    }
}

/// A subagent thread's display name: its nickname, else its id.
fn codex_agent_name<'a>(thread_id: &'a str, agents: &'a HashMap<String, CodexAgent>) -> &'a str {
    agents.get(thread_id).and_then(|a| a.nickname.as_deref()).unwrap_or(thread_id)
}

/// A `collabAgentToolCall`'s work-log title ("Subagent: Spawn Ampere") and the input it shows:
/// the collab tool, its prompt, the agents it addressed and their roles, the requested model.
fn codex_collab_call(item: &Value, agents: &HashMap<String, CodexAgent>) -> (String, Value) {
    let tool = item.get("tool").and_then(Value::as_str).unwrap_or("");
    let receivers: Vec<&str> = item
        .get("receiverThreadIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::non_empty_string).collect())
        .unwrap_or_default();
    let names: Vec<&str> = receivers.iter().map(|id| codex_agent_name(id, agents)).collect();
    let (verb, placeholder) = match tool {
        "spawnAgent" => ("Spawn", "agent"),
        "sendInput" => ("Send input to", "agent"),
        "resumeAgent" => ("Resume", "agent"),
        "wait" => ("Wait for", "agents"),
        "closeAgent" => ("Close", "agent"),
        "sendMessage" => ("Message", "agent"),
        "followupTask" => ("Follow up with", "agent"),
        "interruptAgent" => ("Interrupt", "agent"),
        "listAgents" => ("List agents", ""),
        "" => ("Agent", ""),
        other => (other, ""),
    };
    let object = if names.is_empty() { placeholder.to_owned() } else { names.join(", ") };
    let title =
        if object.is_empty() { format!("Subagent: {verb}") } else { format!("Subagent: {verb} {object}") };
    let roles: Vec<&str> =
        receivers.iter().filter_map(|id| agents.get(*id).and_then(|a| a.role.as_deref())).collect();
    let mut input = Map::new();
    input.insert("tool".into(), json!(tool));
    if let Some(prompt) = item.get("prompt").and_then(Value::non_empty_string) {
        input.insert("prompt".into(), json!(prompt));
    }
    if !roles.is_empty() {
        input.insert("agent_type".into(), json!(roles.join(", ")));
    }
    if !names.is_empty() {
        input.insert("agents".into(), json!(names));
    }
    if let Some(model) = item.get("model").and_then(Value::non_empty_string) {
        input.insert("model".into(), json!(model));
    }
    (title, Value::Object(input))
}

/// What a finished `collabAgentToolCall` reports of its agents (`agentsStates`): each agent's
/// status and last message, in `receiverThreadIds` order.
fn codex_collab_report(item: &Value, agents: &HashMap<String, CodexAgent>) -> String {
    let Some(states) = item.get("agentsStates").and_then(Value::as_object) else { return String::new() };
    let order: Vec<&str> = item
        .get("receiverThreadIds")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut ids: Vec<&String> = states.keys().collect();
    ids.sort_by_key(|id| order.iter().position(|o| o == id).unwrap_or(usize::MAX));
    ids.iter()
        .map(|id| {
            let state = &states[id.as_str()];
            let status = match state.get("status").and_then(Value::as_str).unwrap_or("") {
                "pendingInit" => "starting",
                "errored" => "failed",
                "shutdown" => "closed",
                "notFound" => "not found",
                other => other,
            };
            let header = format!("{} ({status})", codex_agent_name(id, agents));
            match state.get("message").and_then(Value::non_empty_string) {
                Some(message) => format!("{header}\n{message}"),
                None => header,
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn codex_file_change_blocks(item: &Value) -> Vec<Value> {
    let Some(changes) = item.get("changes").and_then(Value::as_array) else { return Vec::new() };
    changes
        .iter()
        .filter_map(|change| {
            let path = change.get("path").and_then(Value::non_empty_string)?;
            let kind_obj = change.get("kind");
            let kind = match kind_obj.and_then(|k| k.get("type")).and_then(Value::as_str) {
                // Codex calls a new file `add`; the turn builder reads ACP's `create`.
                Some("add") => "create",
                Some(other) => other,
                None => "update",
            };
            let move_path = kind_obj.and_then(|k| k.get("move_path")).and_then(Value::non_empty_string);
            let diff = change.get("diff").and_then(Value::as_str).unwrap_or("");
            let mut block = json!({
                "type": "unified_diff",
                "path": path,
                "kind": kind,
                "diff": diff,
            });
            if let Some(dest) = move_path {
                block["movePath"] = Value::String(dest.to_owned());
            }
            Some(block)
        })
        .collect()
}

/// What a `webSearch` looked for: its `query`, which stays empty while Codex still searches,
/// else the `action`'s query, its first query, or the page it opened or searched in.
fn codex_web_search_query(item: &Value) -> &str {
    let action = item.get("action");
    item.get("query")
        .and_then(Value::non_empty_string)
        .or_else(|| action.and_then(|a| a.get("query")).and_then(Value::non_empty_string))
        .or_else(|| {
            action
                .and_then(|a| a.get("queries"))
                .and_then(Value::as_array)
                .and_then(|q| q.iter().find_map(Value::non_empty_string))
        })
        .or_else(|| action.and_then(|a| a.get("url")).and_then(Value::non_empty_string))
        .unwrap_or("")
}

/// The command a `commandExecution` ran, without the shell wrapper Codex reports it in
/// (`/bin/zsh -lc 'cargo test'` → `cargo test`).
fn display_command(command: &str) -> String {
    let trimmed = command.trim();
    for shell in ["zsh", "bash", "sh"] {
        for flag in ["-lc", "-c"] {
            for dir in ["/bin/", "/usr/bin/", ""] {
                if let Some(rest) = trimmed.strip_prefix(&format!("{dir}{shell} {flag} ")) {
                    return unquote_shell_word(rest);
                }
            }
        }
    }
    trimmed.to_owned()
}

/// Undoes one level of POSIX single/double quoting (`'it'\''s'` → `it's`); more than one word
/// comes back unchanged.
fn unquote_shell_word(word: &str) -> String {
    if !word.starts_with(['\'', '"']) {
        return word.to_owned();
    }
    let mut result = String::with_capacity(word.len());
    let mut quote: Option<char> = None;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('"'), '\\') => {
                if let Some(next) = chars.next() {
                    if !"\"\\$`".contains(next) {
                        result.push('\\');
                    }
                    result.push(next);
                }
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    result.push(next);
                }
            }
            (None, ' ') => return word.to_owned(),
            _ => result.push(c),
        }
    }
    result
}

fn codex_user_message_text(item: &Value) -> String {
    item.get("content")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .filter_map(|part| match part.get("type").and_then(Value::as_str) {
                    Some("text") => part.get("text").and_then(Value::as_str),
                    Some("image" | "localImage") => Some("[image]"),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn codex_reasoning_text(item: &Value) -> String {
    let summary: Vec<&str> = item
        .get("summary")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    if !summary.is_empty() {
        return summary.join("\n\n");
    }
    item.get("content")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\n\n")
        })
        .unwrap_or_default()
}

fn parse_codex_skills(value: &Value) -> Vec<CodexSkill> {
    let Some(entries) = value.get("data").and_then(Value::as_array) else { return Vec::new() };
    let mut seen = HashSet::new();
    let mut skills = Vec::new();
    for entry in entries {
        let Some(list) = entry.get("skills").and_then(Value::as_array) else { continue };
        for skill in list {
            if skill.get("enabled").and_then(Value::as_bool) == Some(false) {
                continue;
            }
            let Some(name) = skill.get("name").and_then(Value::non_empty_string) else { continue };
            let Some(path) = skill.get("path").and_then(Value::non_empty_string) else { continue };
            if !seen.insert(name.to_owned()) {
                continue;
            }
            let description = skill
                .get("interface")
                .and_then(|iface| iface.get("shortDescription"))
                .and_then(Value::non_empty_string)
                .or_else(|| skill.get("shortDescription").and_then(Value::non_empty_string))
                .or_else(|| skill.get("description").and_then(Value::non_empty_string))
                .map(str::to_owned);
            skills.push(CodexSkill { name: name.to_owned(), path: path.to_owned(), description });
        }
    }
    skills
}

/// Splits a leading `/command [args]` prompt into `(command, trimmed_args)`.
fn parse_codex_slash_command(text: &str) -> Option<(&str, &str)> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix('/')?;
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let name = &rest[..end];
    if name.is_empty() {
        return None;
    }
    Some((name, rest[end..].trim()))
}

/// Builds Codex `turn/start` / `turn/steer` `input` items. Any `/<skill>` reference outside code
/// blocks and inline code spans (from Soprano's `/` menu, at line start or mid-message) is
/// rewritten to `$<skill>` and paired with a `skill` input item; `$<skill>` mentions are paired
/// with their `skill` item as-is.
fn build_codex_turn_input(text: &str, skills: &[CodexSkill]) -> Value {
    let mut rewritten = String::with_capacity(text.len());
    let mut matched_skills: Vec<&CodexSkill> = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut in_fence: Option<(u8, usize)> = None;

    for segment in text.split_inclusive('\n') {
        let trimmed_start = segment.trim_start_matches([' ', '\t']);
        if let Some(fence) = code_fence_marker(trimmed_start) {
            match in_fence {
                Some((marker, len))
                    if marker == fence.0 && fence.1 >= len && trimmed_start[fence.1..].trim().is_empty() =>
                {
                    in_fence = None;
                }
                None => in_fence = Some(fence),
                _ => {}
            }
            rewritten.push_str(segment);
            continue;
        }
        if in_fence.is_some() {
            rewritten.push_str(segment);
            continue;
        }
        rewrite_codex_skills_in_line(segment, skills, &mut rewritten, &mut matched_skills, &mut seen_paths);
    }

    let mut items = vec![json!({"type": "text", "text": rewritten, "text_elements": []})];
    for skill in matched_skills {
        items.push(json!({"type": "skill", "name": skill.name, "path": skill.path}));
    }
    Value::Array(items)
}

fn code_fence_marker(trimmed_start: &str) -> Option<(u8, usize)> {
    let first = *trimmed_start.as_bytes().first()?;
    if !matches!(first, b'`' | b'~') {
        return None;
    }
    let count = trimmed_start.bytes().take_while(|&b| b == first).count();
    (count >= 3).then_some((first, count))
}

fn is_skill_left_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | '[' | '{' | '"' | '\'')
}

fn is_skill_token_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '/' | ')' | ']' | '}' | '"' | '\'' | ',' | ';' | '!' | '?')
}

fn rewrite_codex_skills_in_line<'a>(
    line: &str,
    skills: &'a [CodexSkill],
    out: &mut String,
    matched: &mut Vec<&'a CodexSkill>,
    seen_paths: &mut HashSet<&'a str>,
) {
    if skills.is_empty() {
        out.push_str(line);
        return;
    }
    let bytes = line.as_bytes();
    let mut pos = 0usize;
    let mut copied = 0usize;
    let mut inline_code_ticks: Option<usize> = None;

    while pos < bytes.len() {
        if bytes[pos] == b'`' {
            let ticks = bytes[pos..].iter().take_while(|&&b| b == b'`').count();
            match inline_code_ticks {
                Some(open) if open == ticks => inline_code_ticks = None,
                None => inline_code_ticks = Some(ticks),
                _ => {}
            }
            pos += ticks;
            continue;
        }
        if inline_code_ticks.is_some() {
            let ch = line[pos..].chars().next().unwrap();
            pos += ch.len_utf8();
            continue;
        }
        if matches!(bytes[pos], b'/' | b'$') {
            let at_boundary = pos == 0 || line[..pos].chars().next_back().is_some_and(is_skill_left_boundary);
            if at_boundary {
                let name_start = pos + 1;
                let rest = &line[name_start..];
                let raw_end = rest.find(is_skill_token_stop).unwrap_or(rest.len());
                let stopped_at_slash = rest.as_bytes().get(raw_end) == Some(&b'/');
                if !stopped_at_slash && raw_end > 0 {
                    let mut candidate_end = raw_end;
                    let mut found = None;
                    loop {
                        let candidate = &rest[..candidate_end];
                        if let Some(skill) = skills.iter().find(|s| s.name == candidate) {
                            found = Some((skill, name_start + candidate_end));
                            break;
                        }
                        match candidate.chars().next_back() {
                            Some('.' | ':') => candidate_end -= 1,
                            _ => break,
                        }
                        if candidate_end == 0 {
                            break;
                        }
                    }
                    if let Some((skill, token_end)) = found {
                        if seen_paths.insert(skill.path.as_str()) {
                            matched.push(skill);
                        }
                        out.push_str(&line[copied..pos]);
                        out.push('$');
                        out.push_str(&line[name_start..token_end]);
                        copied = token_end;
                        pos = token_end;
                        continue;
                    }
                }
            }
        }
        let ch = line[pos..].chars().next().unwrap();
        pos += ch.len_utf8();
    }
    out.push_str(&line[copied..]);
}

fn parse_codex_models(value: &Value) -> Vec<CodexModel> {
    let Some(data) = value.get("data").and_then(Value::as_array) else { return Vec::new() };
    data.iter()
        .filter(|m| m.get("hidden").and_then(Value::as_bool) != Some(true))
        .filter_map(|m| {
            let id = m.get("model").or_else(|| m.get("id")).and_then(Value::non_empty_string)?;
            let display_name = m.get("displayName").and_then(Value::non_empty_string).unwrap_or(id);
            let description = m.get("description").and_then(Value::non_empty_string).map(str::to_owned);
            let efforts: Vec<(String, Option<String>)> = m
                .get("supportedReasoningEfforts")
                .and_then(Value::as_array)
                .map(|opts| {
                    opts.iter()
                        .filter_map(|o| {
                            let effort = o.get("reasoningEffort").and_then(Value::non_empty_string)?;
                            let desc =
                                o.get("description").and_then(Value::non_empty_string).map(str::to_owned);
                            Some((effort.to_owned(), desc))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let default_effort =
                m.get("defaultReasoningEffort").and_then(Value::non_empty_string).map(str::to_owned);
            Some(CodexModel {
                id: id.to_owned(),
                display_name: display_name.to_owned(),
                description,
                efforts,
                default_effort,
            })
        })
        .collect()
}

/// An effort level's label in the thinking chip (`xhigh` → "Extra high").
pub(crate) fn effort_label(raw: &str) -> String {
    match raw {
        "none" => "None".into(),
        "minimal" => "Minimal".into(),
        "low" => "Low".into(),
        "medium" => "Medium".into(),
        "high" => "High".into(),
        "xhigh" => "Extra high".into(),
        "max" => "Max".into(),
        other => other.to_owned(),
    }
}

fn approval_options() -> Value {
    json!([
        {"optionId": "accept", "name": "Allow once", "kind": "allow_once"},
        {"optionId": "acceptForSession", "name": "Allow for session", "kind": "allow_always"},
        {"optionId": "decline", "name": "Deny", "kind": "reject_once"},
    ])
}

fn codex_approval_decision(acp_reply: &Value) -> &'static str {
    let outcome = acp_reply.get("outcome");
    match outcome.and_then(|o| o.get("outcome")).and_then(Value::as_str) {
        Some("selected") => match outcome.and_then(|o| o.get("optionId")).and_then(Value::as_str) {
            Some("accept") => "accept",
            Some("acceptForSession") => "acceptForSession",
            Some("decline") => "decline",
            _ => "cancel",
        },
        _ => "cancel",
    }
}

fn extract_prompt_text(params: &Value) -> String {
    params
        .get("prompt")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

fn emit_session_update(sink: &PeerSink, session_id: &str, update: Value) {
    sink.send(PeerEvent::Notification {
        method: "session/update".into(),
        params: json!({"sessionId": session_id, "update": update}),
    });
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::session::{AgentChatLaunch, AgentChatSession, ChatPhase, LaunchSpec, PlanEntryStatus};
    use soprano_agents::{FileChangeKind, TurnItemKind};
    use soprano_types::DefaultAgents;

    struct FakeCodexServer {
        sink: Option<PeerSink>,
        next_id: u64,
        received: Arc<Mutex<Vec<(String, Value)>>>,
        resumed_turns: Vec<Value>,
        /// Skills returned by `skills/list`.
        skills: Arc<Mutex<Vec<Value>>>,
        /// Notifications `turn/start` sends instead of the default turn.
        turn_script: Option<Vec<(&'static str, Value)>>,
        /// `turn/start` answers nothing, as when Codex has not named the turn yet.
        hold_turn_start: bool,
        /// The sink, for a test to send what Codex sends later.
        shared_sink: Arc<Mutex<Option<PeerSink>>>,
    }

    impl FakeCodexServer {
        fn new(received: Arc<Mutex<Vec<(String, Value)>>>, resumed_turns: Vec<Value>) -> Self {
            Self {
                sink: None,
                next_id: 0,
                received,
                resumed_turns,
                skills: Arc::new(Mutex::new(Vec::new())),
                turn_script: None,
                hold_turn_start: false,
                shared_sink: Arc::new(Mutex::new(None)),
            }
        }
    }

    impl JsonRpcPeer for FakeCodexServer {
        fn start(&mut self, sink: PeerSink) -> std::io::Result<()> {
            *lock(&self.shared_sink) = Some(sink.clone());
            self.sink = Some(sink);
            Ok(())
        }

        fn request(&mut self, method: &str, params: Value) -> Result<u64, JsonRpcError> {
            self.next_id += 1;
            let id = self.next_id;
            lock(&self.received).push((method.to_owned(), params.clone()));
            let sink = self.sink.clone().expect("started");
            match method {
                "initialize" => {
                    sink.send(PeerEvent::Response {
                        id,
                        result: Ok(json!({"userAgent": "codex", "codexHome": "/tmp", "platformFamily": "unix", "platformOs": "macos"})),
                    });
                }
                "model/list" => {
                    sink.send(PeerEvent::Response {
                        id,
                        result: Ok(json!({
                            "data": [{
                                "id": "o3",
                                "model": "o3",
                                "displayName": "o3",
                                "description": "Reasoning model",
                                "hidden": false,
                                "supportedReasoningEfforts": [
                                    {"reasoningEffort": "medium", "description": "Balanced"},
                                    {"reasoningEffort": "high", "description": "Deep"}
                                ],
                                "defaultReasoningEffort": "medium",
                                "isDefault": true
                            }],
                            "nextCursor": null
                        })),
                    });
                }
                "thread/start" => {
                    sink.send(PeerEvent::Response {
                        id,
                        result: Ok(json!({
                            "thread": {"id": "thr-1", "turns": []},
                            "model": "o3",
                            "reasoningEffort": "medium"
                        })),
                    });
                }
                "thread/resume" => {
                    let tid = params.get("threadId").and_then(Value::as_str).unwrap_or("thr-1");
                    sink.send(PeerEvent::Response {
                        id,
                        result: Ok(json!({
                            "thread": {"id": tid, "turns": self.resumed_turns},
                            "model": "o3",
                            "reasoningEffort": "high"
                        })),
                    });
                }
                "thread/revert" => {
                    sink.send(PeerEvent::Response { id, result: Ok(json!({"thread": {"id": "thr-1"}})) });
                }
                "skills/list" => {
                    let cwd = params
                        .get("cwds")
                        .and_then(Value::as_array)
                        .and_then(|c| c.first())
                        .and_then(Value::as_str)
                        .unwrap_or("/work");
                    let skills = lock(&self.skills).clone();
                    sink.send(PeerEvent::Response {
                        id,
                        result: Ok(json!({"data": [{"cwd": cwd, "skills": skills, "errors": []}]})),
                    });
                }
                "thread/compact/start" => {
                    let tid = params.get("threadId").and_then(Value::as_str).unwrap_or("thr-1");
                    sink.send(PeerEvent::Response { id, result: Ok(json!({})) });
                    sink.send(PeerEvent::Notification {
                        method: "turn/started".into(),
                        params: json!({"threadId": tid, "turn": {"id": "turn-compact"}}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/completed".into(),
                        params: json!({"threadId": tid, "turnId": "turn-compact", "item": {"type": "contextCompaction", "id": "cmp-1"}}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "turn/completed".into(),
                        params: json!({"threadId": tid, "turn": {"id": "turn-compact", "status": "completed", "error": null}}),
                    });
                }
                "review/start" => {
                    let tid = params.get("threadId").and_then(Value::as_str).unwrap_or("thr-1");
                    sink.send(PeerEvent::Response {
                        id,
                        result: Ok(json!({"reviewThreadId": tid, "turn": {"id": "turn-review"}})),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "turn/started".into(),
                        params: json!({"threadId": tid, "turn": {"id": "turn-review"}}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/completed".into(),
                        params: json!({"threadId": tid, "turnId": "turn-review", "item": {"type": "exitedReviewMode", "id": "rev-1", "review": "Looks good."}}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "turn/completed".into(),
                        params: json!({"threadId": tid, "turn": {"id": "turn-review", "status": "completed", "error": null}}),
                    });
                }
                "turn/start" if self.hold_turn_start => {}
                "turn/start" => {
                    let tid = params.get("threadId").and_then(Value::as_str).unwrap_or("thr-1");
                    sink.send(PeerEvent::Response { id, result: Ok(json!({"turn": {"id": "turn-1"}})) });
                    if let Some(script) = &self.turn_script {
                        for (method, params) in script {
                            sink.send(PeerEvent::Notification {
                                method: (*method).into(),
                                params: params.clone(),
                            });
                        }
                        return Ok(id);
                    }
                    sink.send(PeerEvent::Notification {
                        method: "turn/started".into(),
                        params: json!({"threadId": tid, "turn": {"id": "turn-1"}}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/reasoning/summaryTextDelta".into(),
                        params: json!({"threadId": tid, "turnId": "turn-1", "itemId": "r1", "delta": "Checking files"}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/started".into(),
                        params: json!({
                            "threadId": tid,
                            "turnId": "turn-1",
                            "item": {"type": "commandExecution", "id": "cmd-1", "command": "cargo test", "status": "inProgress"}
                        }),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/completed".into(),
                        params: json!({
                            "threadId": tid,
                            "turnId": "turn-1",
                            "item": {"type": "commandExecution", "id": "cmd-1", "command": "cargo test", "status": "completed", "aggregatedOutput": "ok", "exitCode": 0}
                        }),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/agentMessage/delta".into(),
                        params: json!({"threadId": tid, "turnId": "turn-1", "itemId": "m1", "delta": "All "}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/agentMessage/delta".into(),
                        params: json!({"threadId": tid, "turnId": "turn-1", "itemId": "m1", "delta": "green."}),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "item/completed".into(),
                        params: json!({
                            "threadId": tid,
                            "turnId": "turn-1",
                            "item": {"type": "agentMessage", "id": "m1", "text": "All green."}
                        }),
                    });
                    sink.send(PeerEvent::Notification {
                        method: "turn/completed".into(),
                        params: json!({"threadId": tid, "turn": {"id": "turn-1", "status": "completed", "error": null}}),
                    });
                }
                _ => {}
            }
            Ok(id)
        }

        fn notify(&mut self, method: &str, params: Value) {
            lock(&self.received).push((method.to_owned(), params));
        }

        fn reply(&mut self, _id: Value, _result: Result<Value, JsonRpcError>) {}
        fn terminate(&mut self) {}
        fn has_exited(&self) -> bool {
            true
        }
    }

    fn drain(session: &mut AgentChatSession) {
        for _ in 0..20 {
            if !session.wait_and_process_events(Duration::from_millis(20)) {
                break;
            }
        }
    }

    /// A Codex chat on a fake server whose turns send `script`, with the prompt sent.
    fn codex_session_with_turn(script: Vec<(&'static str, Value)>) -> AgentChatSession {
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                let mut server = FakeCodexServer::new(Arc::new(Mutex::new(Vec::new())), Vec::new());
                server.turn_script = Some(script.clone());
                Box::new(CodexAppServerPeer::with_inner(Box::new(server)))
            }),
        );
        session.start(None);
        drain(&mut session);
        assert!(session.send("Explore with helpers"));
        drain(&mut session);
        session
    }

    fn spawn_call(status: &str, receivers: Value, states: Value) -> Value {
        json!({
            "type": "collabAgentToolCall",
            "id": "collab-1",
            "tool": "spawnAgent",
            "status": status,
            "senderThreadId": "thr-1",
            "receiverThreadIds": receivers,
            "prompt": "Map the crates.",
            "agentsStates": states,
        })
    }

    /// The turn's only item, which must be a tool call.
    fn only_item(session: &AgentChatSession) -> soprano_agents::TurnItem {
        let thread = session.thread();
        assert_eq!(thread.turns[0].items.len(), 1, "{:?}", thread.turns[0].items);
        thread.turns[0].items[0].clone()
    }

    #[test]
    fn codex_plan_updates_fill_the_plan_strip() {
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "turn/plan/updated",
                json!({"threadId": "thr-1", "turnId": "turn-1", "explanation": null, "plan": [
                    {"step": "Read the code", "status": "completed"},
                    {"step": "Fix the bug", "status": "inProgress"},
                    {"step": "Add a test", "status": "pending"},
                ]}),
            ),
        ]);

        let plan: Vec<(&str, PlanEntryStatus)> =
            session.plan().iter().map(|e| (e.content.as_str(), e.status)).collect();
        assert_eq!(
            plan,
            vec![
                ("Read the code", PlanEntryStatus::Completed),
                ("Fix the bug", PlanEntryStatus::InProgress),
                ("Add a test", PlanEntryStatus::Pending),
            ]
        );
    }

    #[test]
    fn a_codex_file_addition_reads_as_added() {
        let change = json!({"type": "fileChange", "id": "fc-1", "status": "completed", "changes": [
            {"path": "/work/notes.md", "kind": {"type": "add"}, "diff": "# Notes\n"},
            {"path": "/work/old.md", "kind": {"type": "delete"}, "diff": ""},
            {"path": "/work/lib.rs", "kind": {"type": "update", "move_path": null}, "diff": ""},
        ]});
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            ("item/completed", json!({"threadId": "thr-1", "turnId": "turn-1", "item": change})),
        ]);

        let TurnItemKind::FileChange(changes) = only_item(&session).kind else {
            panic!("expected a file change")
        };
        let kinds: Vec<(&str, FileChangeKind)> = changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
        assert_eq!(
            kinds,
            vec![
                ("notes.md", FileChangeKind::Add),
                ("old.md", FileChangeKind::Delete),
                ("lib.rs", FileChangeKind::Update),
            ]
        );
    }

    #[test]
    fn bursts_preserve_all_text_and_flush_before_other_items_requests_and_exit() {
        let (tx, rx) = mpsc::channel();
        let delta = |thread: &str, item: &str, chunk: &str| PeerEvent::Notification {
            method: "item/commandExecution/outputDelta".into(),
            params: json!({"threadId": thread, "itemId": item, "delta": chunk}),
        };
        let request = PeerEvent::Request { id: json!(1), method: "approval".into(), params: json!({}) };
        let exit = PeerEvent::Exit { status: 1, stderr: "failed".into() };
        for event in [
            delta("a", "1", "ü"),
            delta("a", "1", "✓"),
            delta("a", "2", "b"),
            delta("c", "2", "c"),
            request.clone(),
            delta("c", "2", "d"),
            exit.clone(),
        ] {
            tx.send((1, event)).unwrap();
        }
        drop(tx);
        let mut events = Vec::new();
        forward_events(rx, |event| events.push(event));
        assert_eq!(
            events,
            vec![
                delta("a", "1", "ü✓"),
                delta("a", "2", "b"),
                delta("c", "2", "c"),
                request,
                delta("c", "2", "d"),
                exit,
            ]
        );
    }

    #[test]
    fn streamed_codex_command_output_is_capped() {
        let mut script = vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "item/started",
                json!({"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "commandExecution", "id": "cmd-1", "command": "cargo build -vv", "status": "inProgress"}}),
            ),
        ];
        // ~200 KB of multi-byte lines, so the cut lands inside characters and lines.
        for i in 0..2_000 {
            let delta = format!("{i:05} ünïcödé ✓ {}\n", "é".repeat(40));
            script.push((
                "item/commandExecution/outputDelta",
                json!({"threadId": "thr-1", "turnId": "turn-1", "itemId": "cmd-1", "delta": delta}),
            ));
        }
        let mut session = codex_session_with_turn(script);
        let last_line = format!("01999 ünïcödé ✓ {}\n", "é".repeat(40));
        // 2,000 deltas can outlast `drain`'s quiet window: wait for the last one.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < deadline
            && !matches!(&only_item(&session).kind, TurnItemKind::Command(c) if c.output.ends_with(&last_line))
        {
            session.wait_and_process_events(Duration::from_millis(20));
        }

        let TurnItemKind::Command(command) = only_item(&session).kind else { panic!("expected a command") };
        assert!(command.output.len() <= COMMAND_OUTPUT_TAIL_BYTES, "{} bytes", command.output.len());
        assert!(command.output.len() > COMMAND_OUTPUT_TAIL_BYTES / 2, "{} bytes", command.output.len());
        assert!(command.output.ends_with(&last_line));
        assert!(command.output.as_bytes()[..5].iter().all(u8::is_ascii_digit), "starts at a whole line");
    }

    #[test]
    fn a_codex_command_without_aggregated_output_keeps_what_it_streamed() {
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "item/started",
                json!({"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "commandExecution", "id": "cmd-1", "command": "make", "status": "inProgress"}}),
            ),
            (
                "item/commandExecution/outputDelta",
                json!({"threadId": "thr-1", "turnId": "turn-1", "itemId": "cmd-1", "delta": "built\n"}),
            ),
            (
                "item/completed",
                json!({"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "commandExecution", "id": "cmd-1", "command": "make", "status": "completed", "aggregatedOutput": null, "exitCode": 0}}),
            ),
        ]);

        let TurnItemKind::Command(command) = only_item(&session).kind else { panic!("expected a command") };
        assert_eq!(command.output, "built\n");
        assert_eq!(command.exit_code, Some(0));
    }

    #[test]
    fn the_output_tail_never_splits_a_character() {
        // "aé" is three bytes: the last four start inside an "é".
        let mut output = "aé".repeat(10);
        keep_output_tail(&mut output, 4);
        assert_eq!(output, "aé");
        let mut lines = "one\ntwo\nthree".to_owned();
        keep_output_tail(&mut lines, 8);
        assert_eq!(lines, "three", "the kept part starts at a whole line");
        let mut short = "short".to_owned();
        keep_output_tail(&mut short, 10);
        assert_eq!(short, "short");
    }

    #[test]
    fn codex_reasoning_summary_parts_start_new_paragraphs() {
        let delta = |text: &str| json!({"threadId": "thr-1", "turnId": "turn-1", "itemId": "r1", "delta": text, "summaryIndex": 0});
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "item/reasoning/summaryPartAdded",
                json!({"threadId": "thr-1", "turnId": "turn-1", "itemId": "r1", "summaryIndex": 0}),
            ),
            ("item/reasoning/summaryTextDelta", delta("**Reading**\n\nChecked the file.")),
            (
                "item/reasoning/summaryPartAdded",
                json!({"threadId": "thr-1", "turnId": "turn-1", "itemId": "r1", "summaryIndex": 1}),
            ),
            ("item/reasoning/summaryTextDelta", delta("**Planning the fix**")),
        ]);

        let TurnItemKind::Reasoning { text } = only_item(&session).kind else { panic!("expected reasoning") };
        assert_eq!(text, "**Reading**\n\nChecked the file.\n\n**Planning the fix**");
    }

    #[test]
    fn a_codex_stop_before_the_turn_id_arrives_interrupts_the_turn() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let shared_sink = Arc::new(Mutex::new(None));
        let (recorded, server_sink) = (Arc::clone(&received), Arc::clone(&shared_sink));
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                let mut server = FakeCodexServer::new(Arc::clone(&recorded), Vec::new());
                server.hold_turn_start = true;
                server.shared_sink = Arc::clone(&server_sink);
                Box::new(CodexAppServerPeer::with_inner(Box::new(server)))
            }),
        );
        session.start(None);
        drain(&mut session);
        assert!(session.send("Refactor everything"));
        drain(&mut session);
        let interrupts = |received: &Arc<Mutex<Vec<(String, Value)>>>| -> Vec<Value> {
            lock(received).iter().filter(|(m, _)| m == "turn/interrupt").map(|(_, p)| p.clone()).collect()
        };

        session.cancel();
        assert!(interrupts(&received).is_empty(), "no turn id to interrupt yet");

        let sink = lock(&shared_sink).clone().expect("started");
        sink.send(PeerEvent::Notification {
            method: "turn/started".into(),
            params: json!({"threadId": "thr-1", "turn": {"id": "turn-9"}}),
        });
        sink.send(PeerEvent::Notification {
            method: "turn/started".into(),
            params: json!({"threadId": "thr-1", "turn": {"id": "turn-9"}}),
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while interrupts(&received).is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // Let a second, wrong interrupt arrive if the bridge would send one.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(interrupts(&received), vec![json!({"threadId": "thr-1", "turnId": "turn-9"})]);
    }

    #[test]
    fn a_codex_web_search_row_names_its_query() {
        let search = |status: &str, query: &str, action: Value| {
            json!({"threadId": "thr-1", "turnId": "turn-1", "item": {
                "type": "webSearch", "id": "ws-1", "status": status, "query": query, "action": action,
            }})
        };
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            ("item/started", search("inProgress", "", json!({"type": "other"}))),
            (
                "item/completed",
                search(
                    "completed",
                    "",
                    json!({"type": "search", "query": null, "queries": ["gpui text input"]}),
                ),
            ),
        ]);

        let TurnItemKind::WebSearch { query } = only_item(&session).kind else { panic!("expected a search") };
        assert_eq!(query, "gpui text input");

        let item = |query: &str, action: Value| json!({"query": query, "action": action});
        assert_eq!(codex_web_search_query(&item("rust", json!({"query": "other"}))), "rust");
        assert_eq!(codex_web_search_query(&item("", json!({"query": "zig 0.16"}))), "zig 0.16");
        assert_eq!(
            codex_web_search_query(&item("", json!({"type": "openPage", "url": "https://ghostty.org"}))),
            "https://ghostty.org"
        );
        assert_eq!(codex_web_search_query(&item("", Value::Null)), "");
    }

    #[test]
    fn codex_commands_show_without_their_shell_wrapper() {
        assert_eq!(display_command("/bin/zsh -lc 'echo probe > p.txt'"), "echo probe > p.txt");
        assert_eq!(display_command("/bin/bash -lc 'echo it'\\''s'"), "echo it's");
        assert_eq!(display_command("bash -c \"grep \\\"x\\\" a\""), "grep \"x\" a");
        assert_eq!(display_command("/usr/bin/sh -c ls"), "ls");
        assert_eq!(display_command("git status"), "git status");
        assert_eq!(display_command("/bin/zsh -lc 'a' 'b'"), "'a' 'b'");

        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "item/started",
                json!({"threadId": "thr-1", "turnId": "turn-1", "item": {"type": "commandExecution", "id": "cmd-1", "command": "/bin/zsh -lc 'cargo test'", "status": "inProgress"}}),
            ),
        ]);
        let TurnItemKind::Command(command) = only_item(&session).kind else { panic!("expected a command") };
        assert_eq!(command.command, "cargo test");
    }

    #[test]
    fn a_codex_dynamic_tool_row_shows_its_arguments_and_output() {
        let call = |status: &str, extra: Value| {
            let mut item = json!({
                "type": "dynamicToolCall", "id": "dyn-1", "tool": "lookup_ticket", "status": status,
                "arguments": {"ticket": "SOP-12"},
            });
            item.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            json!({"threadId": "thr-1", "turnId": "turn-1", "item": item})
        };
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            ("item/started", call("inProgress", json!({}))),
            (
                "item/completed",
                call(
                    "completed",
                    json!({"success": false, "contentItems": [
                        {"type": "inputText", "text": "Ticket not found."},
                        {"type": "inputImage", "imageUrl": "data:,"},
                    ]}),
                ),
            ),
        ]);

        let item = only_item(&session);
        assert_eq!(item.status, soprano_agents::TurnItemStatus::Failed);
        let TurnItemKind::ToolCall(tool) = item.kind else { panic!("expected a tool call") };
        assert_eq!(tool.title, "lookup_ticket");
        assert!(tool.input.as_deref().is_some_and(|input| input.contains("SOP-12")), "{:?}", tool.input);
        assert_eq!(tool.output.as_deref(), Some("Ticket not found."));
    }

    #[test]
    fn a_codex_command_the_person_declined_reads_as_declined() {
        let command = |status: &str| {
            json!({"threadId": "thr-1", "turnId": "turn-1", "item": {
                "type": "commandExecution", "id": "cmd-1", "command": "rm -rf target", "status": status,
            }})
        };
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            ("item/started", command("inProgress")),
            ("item/completed", command("declined")),
        ]);

        assert_eq!(only_item(&session).status, soprano_agents::TurnItemStatus::Declined);
    }

    #[test]
    fn a_collab_agent_tool_call_reads_as_a_subagent_item_named_after_its_agent() {
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "item/started",
                json!({"threadId": "thr-1", "turnId": "turn-1", "item": spawn_call("inProgress", json!([]), json!({}))}),
            ),
            (
                "thread/started",
                json!({"thread": {"id": "thr-child", "agentNickname": "Ampere", "agentRole": "explorer"}}),
            ),
            (
                "item/completed",
                json!({"threadId": "thr-1", "turnId": "turn-1", "item": spawn_call(
                    "completed",
                    json!(["thr-child"]),
                    json!({"thr-child": {"status": "running", "message": null}}),
                )}),
            ),
            ("turn/completed", json!({"threadId": "thr-1", "turn": {"id": "turn-1", "status": "completed"}})),
        ]);

        assert_eq!(*session.phase(), ChatPhase::Ready);
        let thread = session.thread();
        let item = thread.turns[0]
            .items
            .iter()
            .find(|i| i.id == "collab-1")
            .expect("the collab call is in the turn");
        let TurnItemKind::ToolCall(call) = &item.kind else { panic!("expected a tool call: {item:?}") };
        assert_eq!(call.category, soprano_agents::ToolCategory::Subagent);
        assert_eq!(call.title, "Subagent: Spawn Ampere");
        assert_eq!(call.input.as_deref(), Some("Agent: explorer\n\nMap the crates."));
        assert_eq!(call.output.as_deref(), Some("Ampere (running)"));
        assert_eq!(item.status, soprano_agents::TurnItemStatus::Completed);
    }

    #[test]
    fn a_subagent_threads_turn_leaves_the_main_prompt_pending_and_its_items_out() {
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            ("turn/started", json!({"threadId": "thr-child", "turn": {"id": "child-turn"}})),
            (
                "item/completed",
                json!({"threadId": "thr-child", "turnId": "child-turn", "item": {"type": "agentMessage", "id": "child-msg", "text": "Found it."}}),
            ),
            ("thread/compacted", json!({"threadId": "thr-child", "turnId": "child-turn"})),
            (
                "turn/completed",
                json!({"threadId": "thr-child", "turn": {"id": "child-turn", "status": "completed"}}),
            ),
        ]);

        assert_eq!(*session.phase(), ChatPhase::Working, "the main prompt is still pending");
        let thread = session.thread();
        assert!(
            thread.turns[0].items.is_empty(),
            "the subagent's items stay out: {:?}",
            thread.turns[0].items
        );
    }

    #[test]
    fn codex_peer_translates_handshake_prompt_streaming_and_tools_to_acp() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&received);
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                Box::new(CodexAppServerPeer::with_inner(Box::new(FakeCodexServer::new(
                    Arc::clone(&recorded),
                    Vec::new(),
                ))))
            }),
        );

        session.start(None);
        drain(&mut session);
        assert_eq!(*session.phase(), ChatPhase::Ready);
        assert_eq!(session.session_id(), Some("thr-1"));
        assert!(session.supports_steering());
        assert_eq!(session.config_options().len(), 2);

        assert!(session.send("Run tests"));
        drain(&mut session);
        assert_eq!(*session.phase(), ChatPhase::Ready);
        let thread = session.thread();
        assert_eq!(thread.turns.len(), 1);
        let items = &thread.turns[0].items;
        assert!(
            items
                .iter()
                .any(|i| matches!(&i.kind, TurnItemKind::Reasoning { text } if text == "Checking files"))
        );
        assert!(items.iter().any(|i| matches!(&i.kind, TurnItemKind::Command(cmd) if cmd.command == "cargo test" && cmd.exit_code == Some(0))));
        assert!(
            items.iter().any(
                |i| matches!(&i.kind, TurnItemKind::AssistantMessage { text, .. } if text == "All green.")
            )
        );
        assert!(lock(&received).iter().any(|(m, _)| m == "initialized"));
    }

    #[test]
    fn codex_peer_replays_history_when_resuming_an_existing_thread() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&received);
        let history = vec![json!({
            "id": "turn-0",
            "status": "completed",
            "items": [
                {"type": "userMessage", "id": "u0", "content": [{"type": "text", "text": "Hello"}]},
                {"type": "agentMessage", "id": "a0", "text": "Hi there!"}
            ]
        })];
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                Box::new(CodexAppServerPeer::with_inner(Box::new(FakeCodexServer::new(
                    Arc::clone(&recorded),
                    history.clone(),
                ))))
            }),
        );

        session.start(Some("thr-existing"));
        drain(&mut session);
        assert_eq!(session.session_id(), Some("thr-existing"));
        let thread = session.thread();
        assert_eq!(thread.turns.len(), 1);
        assert_eq!(thread.turns[0].user_message.text, "Hello");
        assert!(thread.turns[0].items.iter().any(|i| {
            matches!(&i.kind, TurnItemKind::AssistantMessage { text, .. } if text == "Hi there!")
        }));
    }

    #[test]
    fn a_codex_chat_goes_back_to_before_the_turn_a_message_started() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&received);
        let user = |id: &str, text: &str| json!({"type": "userMessage", "id": id, "content": [{"type": "text", "text": text}]});
        let history = vec![
            json!({"id": "turn-a", "items": [user("u0", "One")]}),
            json!({"id": "turn-b", "items": [user("u1", "Two"), user("u2", "steered in")]}),
        ];
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                let server = FakeCodexServer::new(Arc::clone(&recorded), history.clone());
                Box::new(CodexAppServerPeer::with_inner(Box::new(server)))
            }),
        );
        session.start(Some("thr-1"));
        drain(&mut session);
        let turns: Vec<String> = session.thread().turns.iter().map(|t| t.id.clone()).collect();
        assert!(session.can_rewind_to(&turns[0]) && session.can_rewind_to(&turns[1]));
        assert!(!session.can_rewind_to(&turns[2]), "a steered message started no turn");

        assert!(session.send("Three"));
        drain(&mut session);
        assert!(session.rewind_to(&turns[1], true));
        drain(&mut session);
        let texts: Vec<String> =
            session.thread().turns.iter().map(|turn| turn.user_message.text.clone()).collect();
        assert_eq!(texts, ["One"]);
        assert_eq!(session.take_rewound_prompt().as_deref(), Some("Two"));
        let revert = lock(&received).iter().find(|(m, _)| m == "thread/revert").map(|(_, p)| p.clone());
        assert_eq!(revert, Some(json!({"threadId": "thr-1", "beforeTurnId": "turn-b"})));
    }

    #[test]
    fn a_used_up_codex_window_ends_the_turn_as_a_usage_limit_with_its_reset() {
        let session = codex_session_with_turn(vec![
            ("turn/started", json!({"threadId": "thr-1", "turn": {"id": "turn-1"}})),
            (
                "account/rateLimits/updated",
                json!({"rateLimits": {
                    "primary": {"usedPercent": 100, "resetsAt": 4_000_000_000_i64},
                    "secondary": {"usedPercent": 40, "resetsAt": 4_100_000_000_i64},
                }}),
            ),
            (
                "turn/completed",
                json!({"threadId": "thr-1", "turn": {"id": "turn-1", "status": "failed", "error": {
                    "message": "You've hit your usage limit.", "codexErrorInfo": "usageLimitExceeded",
                }}}),
            ),
        ]);
        let limit = session.usage_limit().expect("limited");
        assert_eq!(limit.resets_at.map(|at| at.timestamp()), Some(4_000_000_000));
    }

    #[test]
    fn codex_loads_slash_commands_and_skills_at_session_start_and_refreshes_on_skills_changed() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let shared_sink = Arc::new(Mutex::new(None));
        let skills = Arc::new(Mutex::new(vec![
            json!({
                "name": "swarm",
                "description": "Long swarm description",
                "interface": {"shortDescription": "Run parallel subagent waves"},
                "path": "/skills/swarm/SKILL.md",
                "enabled": true,
                "scope": "user"
            }),
            json!({
                "name": "disabled-skill",
                "description": "Should not appear",
                "path": "/skills/disabled/SKILL.md",
                "enabled": false,
                "scope": "user"
            }),
        ]));
        let (recorded, server_sink, server_skills) =
            (Arc::clone(&received), Arc::clone(&shared_sink), Arc::clone(&skills));
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                let mut server = FakeCodexServer::new(Arc::clone(&recorded), Vec::new());
                server.shared_sink = Arc::clone(&server_sink);
                server.skills = Arc::clone(&server_skills);
                Box::new(CodexAppServerPeer::with_inner(Box::new(server)))
            }),
        );

        session.start(None);
        drain(&mut session);
        assert_eq!(*session.phase(), ChatPhase::Ready);
        assert!(session.can_compact());
        let names: Vec<(&str, Option<&str>)> =
            session.commands().iter().map(|c| (c.name.as_str(), c.description.as_deref())).collect();
        assert_eq!(
            names,
            vec![
                ("compact", Some("Compact the conversation to free up context")),
                ("review", Some("Review code changes")),
                ("swarm", Some("Run parallel subagent waves")),
            ]
        );
        assert!(lock(&received).iter().any(|(m, p)| m == "skills/list" && p == &json!({"cwds": ["/work"]})));

        // `skills/changed` reloads skills with `forceReload: true` and updates `session.commands()`.
        lock(&skills).push(json!({
            "name": "qa",
            "description": "Run QA pass",
            "path": "/skills/qa/SKILL.md",
            "enabled": true,
            "scope": "repo"
        }));
        let sink = lock(&shared_sink).clone().expect("started");
        sink.send(PeerEvent::Notification { method: "skills/changed".into(), params: json!({}) });
        drain(&mut session);
        assert!(session.commands().iter().any(|c| c.name == "qa"));
        assert!(
            lock(&received)
                .iter()
                .any(|(m, p)| m == "skills/list" && p == &json!({"cwds": ["/work"], "forceReload": true}))
        );
    }

    #[test]
    fn codex_executes_skill_compact_and_review_slash_commands() {
        let received = Arc::new(Mutex::new(Vec::new()));
        let skills = Arc::new(Mutex::new(vec![json!({
            "name": "swarm",
            "description": "Run parallel subagent waves",
            "path": "/skills/swarm/SKILL.md",
            "enabled": true,
            "scope": "user"
        })]));
        let (recorded, server_skills) = (Arc::clone(&received), Arc::clone(&skills));
        let launch = AgentChatLaunch::new(
            &DefaultAgents::codex(),
            LaunchSpec { argv: vec!["codex".into()], cwd: PathBuf::from("/work"), env: Vec::new() },
        )
        .expect("codex supports chat");
        let mut session = AgentChatSession::with_peer_factory(
            launch,
            Box::new(move |_| {
                let mut server = FakeCodexServer::new(Arc::clone(&recorded), Vec::new());
                server.skills = Arc::clone(&server_skills);
                Box::new(CodexAppServerPeer::with_inner(Box::new(server)))
            }),
        );

        session.start(None);
        drain(&mut session);

        // Skill invocation rewrites leading `/swarm` to `$swarm` and adds a `skill` input item.
        assert!(session.send("/swarm fix the bug"));
        drain(&mut session);
        let turn_inputs: Vec<Value> = lock(&received)
            .iter()
            .filter(|(m, _)| m == "turn/start")
            .map(|(_, p)| p["input"].clone())
            .collect();
        assert_eq!(
            turn_inputs,
            vec![json!([
                {"type": "text", "text": "$swarm fix the bug", "text_elements": []},
                {"type": "skill", "name": "swarm", "path": "/skills/swarm/SKILL.md"}
            ])]
        );

        // Plain path starting with `/` is left untouched.
        assert!(session.send("/Users/me/app.rs has a bug"));
        drain(&mut session);
        let last_input =
            lock(&received).iter().rfind(|(m, _)| m == "turn/start").map(|(_, p)| p["input"].clone());
        assert_eq!(
            last_input,
            Some(json!([{"type": "text", "text": "/Users/me/app.rs has a bug", "text_elements": []}]))
        );

        // `/compact` routes to `thread/compact/start`.
        assert!(session.send("/compact "));
        drain(&mut session);
        assert_eq!(*session.phase(), ChatPhase::Ready);
        assert!(
            lock(&received)
                .iter()
                .any(|(m, p)| m == "thread/compact/start" && p == &json!({"threadId": "thr-1"}))
        );

        // `/review` and `/review <instructions>` route to `review/start` and show reviewer output.
        assert!(session.send("/review"));
        drain(&mut session);
        assert!(session.send("/review check error handling"));
        drain(&mut session);
        let review_targets: Vec<Value> = lock(&received)
            .iter()
            .filter(|(m, _)| m == "review/start")
            .map(|(_, p)| p["target"].clone())
            .collect();
        assert_eq!(
            review_targets,
            vec![
                json!({"type": "uncommittedChanges"}),
                json!({"type": "custom", "instructions": "check error handling"}),
            ]
        );
        let last_turn = session.thread().turns.last().expect("review turn").clone();
        assert!(last_turn.items.iter().any(
            |i| matches!(&i.kind, TurnItemKind::AssistantMessage { text, .. } if text == "Looks good.")
        ));
    }

    #[test]
    fn codex_rewrites_mid_message_and_multiple_skill_slash_commands_skipping_code_and_paths() {
        let skills = vec![
            CodexSkill { name: "ogmode".into(), path: "/skills/ogmode/SKILL.md".into(), description: None },
            CodexSkill { name: "qa".into(), path: "/skills/qa/SKILL.md".into(), description: None },
        ];

        // Mid-message slash command after multiple lines, just like "Bitte im /ogmode".
        let input =
            build_codex_turn_input("Bitte auch für US fixen,\n\nBitte im /ogmode und /qa prüfen.", &skills);
        assert_eq!(
            input,
            json!([
                {"type": "text", "text": "Bitte auch für US fixen,\n\nBitte im $ogmode und $qa prüfen.", "text_elements": []},
                {"type": "skill", "name": "ogmode", "path": "/skills/ogmode/SKILL.md"},
                {"type": "skill", "name": "qa", "path": "/skills/qa/SKILL.md"}
            ])
        );

        // Existing `$skill` mid-line also attaches the skill item without duplicating.
        let dollar = build_codex_turn_input("Bitte im $ogmode und /ogmode", &skills);
        assert_eq!(
            dollar,
            json!([
                {"type": "text", "text": "Bitte im $ogmode und $ogmode", "text_elements": []},
                {"type": "skill", "name": "ogmode", "path": "/skills/ogmode/SKILL.md"}
            ])
        );

        // Paths, inline code, and fenced code blocks stay untouched.
        let code_and_paths = "Check /ogmode/file.rs, `/ogmode`, and:\n```\n/ogmode\n```";
        assert_eq!(
            build_codex_turn_input(code_and_paths, &skills),
            json!([{"type": "text", "text": code_and_paths, "text_elements": []}])
        );
    }
}
