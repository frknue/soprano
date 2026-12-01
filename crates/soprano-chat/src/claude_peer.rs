//! Translates between Soprano's ACP [`AgentChatSession`](crate::AgentChatSession) and Anthropic
//! Claude Code's native bidirectional NDJSON protocol (`claude -p --input-format stream-json
//! --output-format stream-json --verbose --include-partial-messages`).
//!
//! Spawns the `claude` process lazily on `session/new` or `session/load` so the process receives
//! `--session-id <uuid>` (new) or `--resume <id>` (resume) via `SOPRANO_CLAUDE_SESSION_ID` /
//! `SOPRANO_CLAUDE_RESUME_ID`. On `session/load`, any existing transcript on disk is replayed via
//! `soprano-agents` so switching from Terminal CLI to Chat UI preserves the conversation history.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use soprano_agents::{
    AgentTranscriptFormat, AgentTranscriptSource, JsonValueExt, TimelineItemKind, ToolCallState,
};

use crate::rpc::{
    JsonRpcConnection, JsonRpcError, JsonRpcPeer, LineSplitter, PeerEvent, PeerSink, StderrTail,
    child_exit_code, configure_child, kill_child, terminate_child,
};

/// Claude Code's model aliases, shown until its `initialize` reply lists the real models.
const CLAUDE_MODELS: &[(&str, &str)] =
    &[("default", "Default"), ("opus", "Opus"), ("fable", "Fable"), ("sonnet", "Sonnet"), ("haiku", "Haiku")];

/// Request id prefixes of the `control_request`s Soprano sends, by which their replies route.
const SETTINGS_REQUEST: &str = "soprano-settings-";
const MODEL_REQUEST: &str = "soprano-model-";

/// A model Claude Code offers, as its `initialize` reply lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaudeModel {
    /// What `--model` and `set_model` take: an alias (`opus`) or a model id.
    pub value: String,
    /// Claude Code's own label ("Opus 5.5", "Default (recommended)").
    pub name: String,
    pub description: Option<String>,
    /// The model id the value runs (`opus` → `claude-opus-5-5`), when reported.
    pub resolved: Option<String>,
    /// The effort levels the model takes (`low` … `max`); empty when it has none.
    pub efforts: Vec<String>,
}

impl ClaudeModel {
    fn alias(value: &str, name: &str) -> Self {
        Self {
            value: value.into(),
            name: name.into(),
            description: None,
            resolved: None,
            efforts: Vec::new(),
        }
    }

    fn runs(&self, model: &str) -> bool {
        self.value == model || self.resolved.as_deref() == Some(model)
    }
}

/// The `models` of Claude Code's `initialize` control response.
fn parse_claude_models(models: &[Value]) -> Vec<ClaudeModel> {
    models
        .iter()
        .filter_map(|model| {
            let value = model.get("value").and_then(Value::non_empty_string)?;
            let efforts = model
                .get("supportedEffortLevels")
                .and_then(Value::as_array)
                .filter(|_| model.get("supportsEffort").and_then(Value::as_bool) == Some(true))
                .map(|levels| levels.iter().filter_map(Value::non_empty_string).map(str::to_owned).collect())
                .unwrap_or_default();
            Some(ClaudeModel {
                value: value.to_owned(),
                name: model.get("displayName").and_then(Value::non_empty_string).unwrap_or(value).to_owned(),
                description: model.get("description").and_then(Value::non_empty_string).map(str::to_owned),
                resolved: model.get("resolvedModel").and_then(Value::non_empty_string).map(str::to_owned),
                efforts,
            })
        })
        .collect()
}

/// A Claude Code `control_request` waiting for the user's decision in Chat UI.
#[derive(Clone, Debug)]
pub enum PendingClaudeRequest {
    Permission {
        request_id: String,
    },
    Question {
        request_id: String,
        original_input: Value,
        /// `(field_key, question_text)` for each asked question.
        questions: Vec<(String, String)>,
    },
}

/// Stateful translator from Claude Code `stream-json` stdout objects into ACP [`PeerEvent`]s.
/// Separated from process I/O so unit tests can exercise every message type deterministically.
pub struct ClaudeStreamTranslator {
    pub session_id: String,
    pub pending_prompt_acp_id: Option<u64>,
    pub current_model: String,
    pub available_models: Vec<ClaudeModel>,
    /// The effort level Claude Code applies (its settings' `applied.effort`), or the one picked
    /// since; `None` while unknown or when the model takes none.
    pub current_effort: Option<String>,
    /// The `session/new` or `session/load` request answered once Claude Code reports its
    /// models and settings, so the conversation opens with the real models and effort levels.
    pub pending_open: Option<u64>,
    /// `control_request`s a reply calls for, written to Claude Code by the stdout reader.
    pub outgoing: Vec<Value>,
    next_settings_request: u64,
    /// Content block indices currently being streamed via `stream_event`.
    streamed_text_this_message: bool,
    streamed_thinking_this_message: bool,
    active_message_id: u64,
    /// Tool call ids already started so `assistant` updates rather than duplicates them.
    started_tools: HashSet<String>,
    /// Diff blocks attached to file-edit tool calls so `tool_result` updates preserve them.
    tool_diffs: HashMap<String, Vec<Value>>,
    /// Pending `control_request`s awaiting an ACP reply (`acp_req_id` -> pending request).
    pub pending_control_requests: HashMap<String, PendingClaudeRequest>,
    next_control_id: u64,
    /// Input token count of the latest top-level `message_start` (used with `message_delta`).
    last_message_input_tokens: Option<i64>,
    /// Context occupancy (`input + cache_read + cache_creation + output`) of the latest
    /// top-level assistant API call in the current turn. Unlike `result.usage`, which sums
    /// every API call and subagent in the turn, this reflects the actual context window fill.
    last_message_usage: Option<i64>,
    /// Latest known context window size for `current_model` (from `result.modelUsage`).
    context_window: Option<i64>,
}

impl ClaudeStreamTranslator {
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            pending_prompt_acp_id: None,
            current_model: "default".into(),
            available_models: CLAUDE_MODELS
                .iter()
                .map(|(value, name)| ClaudeModel::alias(value, name))
                .collect(),
            current_effort: None,
            pending_open: None,
            outgoing: Vec::new(),
            next_settings_request: 0,
            streamed_text_this_message: false,
            streamed_thinking_this_message: false,
            active_message_id: 0,
            started_tools: HashSet::new(),
            tool_diffs: HashMap::new(),
            pending_control_requests: HashMap::new(),
            next_control_id: 0,
            last_message_input_tokens: None,
            last_message_usage: None,
            context_window: None,
        }
    }

    pub fn config_options(&self) -> Value {
        let mut options: Vec<Value> = self
            .available_models
            .iter()
            .map(|model| {
                let mut entry = json!({"value": model.value, "name": model.name});
                if let Some(description) = &model.description {
                    entry["description"] = Value::String(description.clone());
                }
                entry
            })
            .collect();
        if !self.available_models.iter().any(|model| model.value == self.current_model) {
            options.insert(0, json!({"value": self.current_model, "name": self.current_model}));
        }
        let mut config = vec![json!({
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": self.current_model,
            "options": options,
        })];
        let efforts = self
            .available_models
            .iter()
            .find(|m| m.value == self.current_model)
            .or_else(|| self.available_models.iter().find(|m| m.runs(&self.current_model)))
            .map(|m| m.efforts.as_slice())
            .unwrap_or_default();
        if let Some(effort) = &self.current_effort
            && !efforts.is_empty()
        {
            let values: Vec<Value> = efforts
                .iter()
                .map(|level| json!({"value": level, "name": crate::codex_peer::effort_label(level)}))
                .collect();
            config.push(json!({
                "id": "effort",
                "name": "Effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": effort,
                "options": values,
            }));
        }
        Value::Array(config)
    }

    /// A `get_settings` request: its reply carries the effort Claude Code applies.
    pub fn settings_request(&mut self) -> Value {
        self.next_settings_request += 1;
        json!({
            "type": "control_request",
            "request_id": format!("{SETTINGS_REQUEST}{}", self.next_settings_request),
            "request": { "subtype": "get_settings" },
        })
    }

    /// Follows the model Claude Code reports running (`claude-opus-5-5`): the picked value
    /// stays when it runs that model, else the listed value that does, else the raw id.
    fn adopt_running_model(&mut self, model: &str) {
        if self.available_models.iter().any(|m| m.value == self.current_model && m.runs(model)) {
            return;
        }
        let value = self
            .available_models
            .iter()
            .find(|m| m.value == model)
            .or_else(|| self.available_models.iter().find(|m| m.runs(model)))
            .map_or(model, |m| m.value.as_str())
            .to_owned();
        if self.current_model != value {
            self.current_model = value;
            self.context_window = None;
        }
    }

    /// The model id the current value runs, for matching `result.modelUsage` keys.
    fn running_model(&self) -> &str {
        self.available_models
            .iter()
            .find(|m| m.value == self.current_model)
            .and_then(|m| m.resolved.as_deref())
            .unwrap_or(&self.current_model)
    }

    /// Translates one parsed NDJSON object from Claude Code's stdout into zero or more ACP
    /// [`PeerEvent`]s.
    pub fn handle_message(&mut self, msg: &Value) -> Vec<PeerEvent> {
        let mut out = Vec::new();
        let Some(kind) = msg.get("type").and_then(Value::as_str) else { return out };
        // A subagent's own stream (its replies, thinking, tools and their results) belongs to
        // the subagent, not the parent's turn: the parent shows the Agent call and its result.
        if matches!(kind, "stream_event" | "assistant" | "user") && is_subagent_message(msg) {
            return out;
        }
        match kind {
            "system" => {
                if let Some(sid) = msg.get("session_id").and_then(Value::non_empty_string) {
                    self.session_id = sid.to_owned();
                }
                if msg.get("subtype").and_then(Value::as_str) == Some("init") {
                    if let Some(model) = msg.get("model").and_then(Value::non_empty_string) {
                        self.adopt_running_model(model);
                        out.push(self.session_update(json!({
                            "sessionUpdate": "config_option_update",
                            "configOptions": self.config_options(),
                        })));
                    }
                    if let Some(commands) = msg.get("slash_commands").and_then(Value::as_array) {
                        let available: Vec<Value> = commands
                            .iter()
                            .filter_map(Value::non_empty_string)
                            .map(|name| {
                                json!({
                                    "name": name.strip_prefix('/').unwrap_or(name),
                                })
                            })
                            .collect();
                        if !available.is_empty() {
                            out.push(self.session_update(json!({
                                "sessionUpdate": "available_commands_update",
                                "availableCommands": available,
                            })));
                        }
                    }
                } else if msg.get("subtype").and_then(Value::as_str) == Some("compact_boundary") {
                    self.last_message_input_tokens = None;
                    self.last_message_usage = None;
                    out.push(PeerEvent::Notification {
                        method: "_omp/compaction/end".into(),
                        params: json!({}),
                    });
                }
            }
            "stream_event" => {
                let Some(event) = msg.get("event") else { return out };
                match event.get("type").and_then(Value::as_str) {
                    Some("message_start") => {
                        self.active_message_id += 1;
                        self.streamed_text_this_message = false;
                        self.streamed_thinking_this_message = false;
                        if let Some(usage) = event.get("message").and_then(|m| m.get("usage")) {
                            let input = claude_usage_input_tokens(usage);
                            let output = usage.get("output_tokens").and_then(JsonValueExt::int).unwrap_or(0);
                            if input > 0 {
                                self.last_message_input_tokens = Some(input);
                                self.last_message_usage = Some(input + output);
                            }
                        }
                    }
                    Some("message_delta") => {
                        if let Some(usage) = event.get("usage") {
                            let input = claude_usage_input_tokens(usage);
                            if input > 0 {
                                self.last_message_input_tokens = Some(input);
                            }
                            let output = usage.get("output_tokens").and_then(JsonValueExt::int).unwrap_or(0);
                            if let Some(base_input) = self.last_message_input_tokens
                                && output > 0
                            {
                                self.last_message_usage = Some(base_input + output);
                            }
                        }
                    }
                    Some("content_block_start") => {
                        if let Some(block) = event.get("content_block")
                            && block.get("type").and_then(Value::as_str) == Some("tool_use")
                            && let Some(update) =
                                claude_tool_use_to_acp(block, &mut self.started_tools, &mut self.tool_diffs)
                        {
                            out.push(self.session_update(update));
                        }
                    }
                    Some("content_block_delta") => {
                        let Some(delta) = event.get("delta") else { return out };
                        let message_id = format!("claude-msg-{}", self.active_message_id);
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(text) = delta.get("text").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    self.streamed_text_this_message = true;
                                    out.push(self.session_update(json!({
                                        "sessionUpdate": "agent_message_chunk",
                                        "messageId": message_id,
                                        "content": {"type": "text", "text": text},
                                    })));
                                }
                            }
                            Some("thinking_delta") => {
                                if let Some(text) = delta.get("thinking").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    self.streamed_thinking_this_message = true;
                                    out.push(self.session_update(json!({
                                        "sessionUpdate": "agent_thought_chunk",
                                        "messageId": message_id,
                                        "content": {"type": "text", "text": text},
                                    })));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                if let Some(parts) =
                    msg.get("message").and_then(|m| m.get("content")).and_then(Value::as_array)
                {
                    let message_id = format!("claude-msg-{}", self.active_message_id);
                    for part in parts {
                        match part.get("type").and_then(Value::as_str) {
                            Some("text") if !self.streamed_text_this_message => {
                                if let Some(text) = part.get("text").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    out.push(self.session_update(json!({
                                        "sessionUpdate": "agent_message_chunk",
                                        "messageId": message_id,
                                        "content": {"type": "text", "text": text},
                                    })));
                                }
                            }
                            Some("thinking") if !self.streamed_thinking_this_message => {
                                if let Some(text) = part.get("thinking").and_then(Value::as_str)
                                    && !text.is_empty()
                                {
                                    out.push(self.session_update(json!({
                                        "sessionUpdate": "agent_thought_chunk",
                                        "messageId": message_id,
                                        "content": {"type": "text", "text": text},
                                    })));
                                }
                            }
                            Some("tool_use") => {
                                if let Some(update) = claude_tool_use_to_acp(
                                    part,
                                    &mut self.started_tools,
                                    &mut self.tool_diffs,
                                ) {
                                    out.push(self.session_update(update));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(used) =
                    msg.get("message").and_then(|m| m.get("usage")).and_then(claude_usage_total)
                {
                    self.last_message_usage = Some(used);
                    if let Some(size) = self.context_window {
                        out.push(self.session_update(json!({
                            "sessionUpdate": "usage_update",
                            "used": used,
                            "size": size,
                        })));
                    }
                }
                self.streamed_text_this_message = false;
                self.streamed_thinking_this_message = false;
            }
            "user" => {
                if let Some(parts) =
                    msg.get("message").and_then(|m| m.get("content")).and_then(Value::as_array)
                {
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) != Some("tool_result") {
                            continue;
                        }
                        let Some(tool_id) = part.get("tool_use_id").and_then(Value::as_str) else {
                            continue;
                        };
                        let is_error = part.get("is_error").and_then(Value::as_bool) == Some(true);
                        let text = claude_tool_result_text(part.get("content"));
                        let mut content = self.tool_diffs.remove(tool_id).unwrap_or_default();
                        if let Some(t) = text {
                            content.push(json!({"type": "content", "content": {"type": "text", "text": t}}));
                        }
                        out.push(self.session_update(json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": tool_id,
                            "status": if is_error { "failed" } else { "completed" },
                            "content": content,
                        })));
                    }
                }
            }
            "result" => {
                if let Some(window) = extract_claude_context_window(msg, self.running_model()) {
                    self.context_window = Some(window);
                }
                let used = self.last_message_usage.take().or_else(|| {
                    // `result.usage` sums every API call across a multi-step turn; only fall back
                    // to it when no per-message usage arrived and the turn made at most one call.
                    let turns = msg.get("num_turns").and_then(JsonValueExt::int).unwrap_or(1);
                    (turns <= 1).then(|| msg.get("usage").and_then(claude_usage_total)).flatten()
                });
                self.last_message_input_tokens = None;
                if let Some(used) = used {
                    let size = self.context_window.unwrap_or(200_000);
                    out.push(self.session_update(json!({
                        "sessionUpdate": "usage_update",
                        "used": used,
                        "size": size,
                    })));
                }
                self.started_tools.clear();
                self.tool_diffs.clear();
                self.streamed_text_this_message = false;
                self.streamed_thinking_this_message = false;
                if let Some(acp_id) = self.pending_prompt_acp_id.take() {
                    let is_error = msg.get("is_error").and_then(Value::as_bool) == Some(true);
                    let subtype = msg.get("subtype").and_then(Value::as_str).unwrap_or("");
                    let result = if is_error {
                        let message = msg
                            .get("result")
                            .and_then(Value::non_empty_string)
                            .or_else(|| {
                                msg.get("errors")
                                    .and_then(Value::as_array)
                                    .and_then(|a| a.first())
                                    .and_then(Value::non_empty_string)
                            })
                            .unwrap_or("Claude Code turn failed");
                        Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, message))
                    } else if subtype == "interrupted" {
                        Ok(json!({"stopReason": "cancelled"}))
                    } else {
                        Ok(json!({"stopReason": "end_turn"}))
                    };
                    out.push(PeerEvent::Response { id: acp_id, result });
                }
            }
            "control_request" => {
                let Some(request_id) = msg.get("request_id").and_then(Value::as_str) else { return out };
                let Some(req) = msg.get("request") else { return out };
                if req.get("subtype").and_then(Value::as_str) == Some("can_use_tool") {
                    let tool_name = req.get("tool_name").and_then(Value::as_str).unwrap_or("Tool");
                    let input = req.get("input").cloned().unwrap_or(Value::Null);
                    self.next_control_id += 1;
                    let acp_req_id = format!("claude-ctrl-{}", self.next_control_id);
                    if tool_name == "AskUserQuestion"
                        && let Some((params, questions)) = claude_ask_user_question_to_elicitation(&input)
                    {
                        self.pending_control_requests.insert(
                            acp_req_id.clone(),
                            PendingClaudeRequest::Question {
                                request_id: request_id.to_owned(),
                                original_input: input,
                                questions,
                            },
                        );
                        out.push(PeerEvent::Request {
                            id: Value::String(acp_req_id),
                            method: "elicitation/create".into(),
                            params,
                        });
                    } else {
                        let (acp_kind, title) = claude_tool_summary(tool_name, &input);
                        self.pending_control_requests.insert(
                            acp_req_id.clone(),
                            PendingClaudeRequest::Permission { request_id: request_id.to_owned() },
                        );
                        out.push(PeerEvent::Request {
                            id: Value::String(acp_req_id),
                            method: "session/request_permission".into(),
                            params: json!({
                                "toolCall": {
                                    "title": title,
                                    "kind": acp_kind,
                                    "rawInput": input,
                                },
                                "options": [
                                    {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                                    {"optionId": "deny", "name": "Deny", "kind": "reject_once"},
                                ],
                            }),
                        });
                    }
                }
            }
            "control_response" => {
                let Some(response) = msg.get("response") else { return out };
                let request_id = response.get("request_id").and_then(Value::as_str).unwrap_or("");
                if request_id.starts_with(MODEL_REQUEST) {
                    // `set_model` lands after requests sent behind it: the effort the new model
                    // applies is read once it has.
                    let request = self.settings_request();
                    self.outgoing.push(request);
                    return out;
                }
                let body = response
                    .get("response")
                    .filter(|_| response.get("subtype").and_then(Value::as_str) == Some("success"));
                let mut changed = false;
                // The `initialize` reply lists the account's models with Claude Code's labels.
                let models = body
                    .and_then(|r| r.get("models"))
                    .and_then(Value::as_array)
                    .map(|models| parse_claude_models(models))
                    .unwrap_or_default();
                if !models.is_empty() {
                    self.available_models = models;
                    if !self.available_models.iter().any(|m| m.value == self.current_model) {
                        let current = self.current_model.clone();
                        self.adopt_running_model(&current);
                    }
                    changed = true;
                }
                if request_id.starts_with(SETTINGS_REQUEST) {
                    let effort = body
                        .and_then(|r| r.get("applied"))
                        .and_then(|applied| applied.get("effort"))
                        .and_then(Value::non_empty_string)
                        .map(str::to_owned);
                    if effort != self.current_effort {
                        self.current_effort = effort;
                        changed = true;
                    }
                    // Answered even when Claude Code cannot report its settings.
                    if let Some(id) = self.pending_open.take() {
                        out.push(PeerEvent::Response {
                            id,
                            result: Ok(
                                json!({"sessionId": self.session_id, "configOptions": self.config_options()}),
                            ),
                        });
                        return out;
                    }
                }
                if changed && self.pending_open.is_none() {
                    out.push(self.session_update(json!({
                        "sessionUpdate": "config_option_update",
                        "configOptions": self.config_options(),
                    })));
                }
            }
            _ => {}
        }
        out
    }

    fn session_update(&self, update: Value) -> PeerEvent {
        PeerEvent::Notification {
            method: "session/update".into(),
            params: json!({"sessionId": self.session_id, "update": update}),
        }
    }
}

struct ChildState {
    stdin: Mutex<Option<ChildStdin>>,
    exited: AtomicBool,
    terminate_requested: Mutex<Option<Instant>>,
}

impl ChildState {
    fn write_json(&self, value: &Value) -> bool {
        if self.exited.load(Ordering::SeqCst) {
            return false;
        }
        let Ok(mut line) = serde_json::to_vec(value) else { return false };
        line.push(b'\n');
        if let Some(stdin) = lock(&self.stdin).as_mut() {
            return stdin.write_all(&line).and_then(|()| stdin.flush()).is_ok();
        }
        false
    }
}

/// A [`JsonRpcPeer`] that speaks ACP to [`AgentChatSession`](crate::AgentChatSession) while
/// driving `claude -p --input-format stream-json --output-format stream-json ...` underneath.
pub struct ClaudeStreamJsonPeer {
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    env: Option<Vec<(String, String)>>,
    sink: Option<PeerSink>,
    translator: Arc<Mutex<ClaudeStreamTranslator>>,
    child: Arc<ChildState>,
    started: bool,
    spawned: bool,
    next_acp_id: u64,
    next_control_out_id: u64,
    threads: Vec<JoinHandle<()>>,
}

impl ClaudeStreamJsonPeer {
    pub fn new(argv: Vec<String>, cwd: Option<PathBuf>, env: Option<Vec<(String, String)>>) -> Self {
        Self {
            argv,
            cwd,
            env,
            sink: None,
            translator: Arc::new(Mutex::new(ClaudeStreamTranslator::new(""))),
            child: Arc::new(ChildState {
                stdin: Mutex::new(None),
                exited: AtomicBool::new(false),
                terminate_requested: Mutex::new(None),
            }),
            started: false,
            spawned: false,
            next_acp_id: 0,
            next_control_out_id: 0,
            threads: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        self.next_acp_id += 1;
        self.next_acp_id
    }

    fn spawn_claude(&mut self, resume_id: Option<&str>, new_session_id: Option<&str>) -> std::io::Result<()> {
        let Some((program, arguments)) = self.argv.split_first() else {
            return Err(std::io::Error::new(ErrorKind::InvalidInput, "empty command line"));
        };
        let mut command = Command::new(program);
        command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        configure_child(&mut command);
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        let mut env_pairs = self.env.clone().unwrap_or_default();
        env_pairs.retain(|(k, _)| {
            !matches!(
                k.as_str(),
                "SOPRANO_CLAUDE_RESUME_ID" | "SOPRANO_CLAUDE_SESSION_ID" | "SOPRANO_CLAUDE_MODEL"
            )
        });
        if let Some(id) = resume_id {
            env_pairs.push(("SOPRANO_CLAUDE_RESUME_ID".into(), id.to_owned()));
        } else if let Some(id) = new_session_id {
            env_pairs.push(("SOPRANO_CLAUDE_SESSION_ID".into(), id.to_owned()));
        }
        let current_model = lock(&self.translator).current_model.clone();
        if current_model != "default" && !current_model.is_empty() {
            env_pairs.push(("SOPRANO_CLAUDE_MODEL".into(), current_model));
        }
        if self.env.is_some() {
            command.env_clear();
        }
        command.envs(env_pairs.iter().map(|(k, v)| (k, v)));

        let mut child = command.spawn()?;
        self.spawned = true;
        *lock(&self.child.stdin) = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let tail = Arc::new(StderrTail::new(JsonRpcConnection::STDERR_LIMIT));
        let sink = self.sink.clone().expect("started");

        let (finished, finished_readers) = mpsc::channel::<()>();
        let mut readers = 0;
        if let Some(stdout) = stdout {
            let child_state = Arc::clone(&self.child);
            let translator = Arc::clone(&self.translator);
            let sink = sink.clone();
            let finished = finished.clone();
            readers += 1;
            std::thread::spawn(move || {
                read_claude_stdout(stdout, &child_state, &translator, &sink);
                let _ = finished.send(());
            });
        }
        if let Some(mut stderr) = stderr {
            let tail = Arc::clone(&tail);
            let finished = finished.clone();
            readers += 1;
            std::thread::spawn(move || {
                let mut buffer = [0u8; 4096];
                loop {
                    match stderr.read(&mut buffer) {
                        Ok(0) => break,
                        Ok(count) => tail.append(&buffer[..count]),
                        Err(error) if error.kind() == ErrorKind::Interrupted => {}
                        Err(_) => break,
                    }
                }
                let _ = finished.send(());
            });
        }
        drop(finished);

        let child_state = Arc::clone(&self.child);
        let translator = Arc::clone(&self.translator);
        let waiter = std::thread::spawn(move || {
            let status =
                wait_claude_child(&mut child, &child_state, JsonRpcConnection::DEFAULT_EXIT_GRACE_PERIOD);
            let deadline = Instant::now() + JsonRpcConnection::OUTPUT_DRAIN_TIMEOUT;
            for _ in 0..readers {
                let left = deadline.saturating_duration_since(Instant::now());
                if finished_readers.recv_timeout(left).is_err() {
                    break;
                }
            }
            child_state.exited.store(true, Ordering::SeqCst);
            *lock(&child_state.stdin) = None;
            {
                let mut translator = lock(&translator);
                if let Some(prompt_id) = translator.pending_prompt_acp_id.take() {
                    sink.send(PeerEvent::Response { id: prompt_id, result: Err(JsonRpcError::closed()) });
                }
                if let Some(open_id) = translator.pending_open.take() {
                    sink.send(PeerEvent::Response { id: open_id, result: Err(JsonRpcError::closed()) });
                }
            }
            sink.send(PeerEvent::Exit { status, stderr: tail.text() });
        });
        self.threads.push(waiter);
        // Asks for the account's models and the effort Claude Code applies; the replies
        // replace the alias placeholders and answer the pending open.
        self.next_control_out_id += 1;
        self.child.write_json(&json!({
            "type": "control_request",
            "request_id": format!("soprano-initialize-{}", self.next_control_out_id),
            "request": { "subtype": "initialize" },
        }));
        let settings = lock(&self.translator).settings_request();
        self.child.write_json(&settings);
        Ok(())
    }
}

impl JsonRpcPeer for ClaudeStreamJsonPeer {
    fn start(&mut self, sink: PeerSink) -> std::io::Result<()> {
        self.sink = Some(sink);
        self.started = true;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, JsonRpcError> {
        if !self.started || self.child.exited.load(Ordering::SeqCst) {
            return Err(JsonRpcError::closed());
        }
        let acp_id = self.alloc_id();
        let Some(sink) = self.sink.clone() else {
            return Err(JsonRpcError::closed());
        };
        match method {
            "initialize" => {
                sink.send(PeerEvent::Response {
                    id: acp_id,
                    result: Ok(json!({
                        "protocolVersion": 1,
                        "agentCapabilities": { "loadSession": true },
                    })),
                });
            }
            "session/new" | "session/load" => {
                let resume = method == "session/load";
                let session_id = if resume {
                    params.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_owned()
                } else {
                    generate_uuid_v4()
                };
                {
                    let mut tr = lock(&self.translator);
                    tr.session_id = session_id.clone();
                    tr.pending_open = Some(acp_id);
                }
                if resume && let Some(home) = soprano_platform::paths::home_dir().to_str().map(Path::new) {
                    replay_claude_transcript(&sink, &session_id, home);
                }
                let spawned = if resume {
                    self.spawn_claude(Some(&session_id), None)
                } else {
                    self.spawn_claude(None, Some(&session_id))
                };
                if let Err(error) = spawned {
                    lock(&self.translator).pending_open = None;
                    sink.send(PeerEvent::Response {
                        id: acp_id,
                        result: Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, error.to_string())),
                    });
                }
            }
            "session/prompt" => {
                let text = extract_prompt_text(&params);
                lock(&self.translator).pending_prompt_acp_id = Some(acp_id);
                let payload = json!({
                    "type": "user",
                    "message": {
                        "role": "user",
                        "content": text,
                    }
                });
                if !self.child.write_json(&payload) {
                    lock(&self.translator).pending_prompt_acp_id = None;
                    return Err(JsonRpcError::closed());
                }
            }
            "session/set_config_option" => {
                let config_id = params.get("configId").and_then(Value::as_str).unwrap_or("");
                let value = params.get("value").and_then(Value::as_str).unwrap_or("");
                let (options, settings) = {
                    let mut tr = lock(&self.translator);
                    let mut settings = None;
                    match config_id {
                        "model" if !value.is_empty() && tr.current_model != value => {
                            tr.current_model = value.to_owned();
                            tr.context_window = None;
                        }
                        "effort" if !value.is_empty() => {
                            tr.current_effort = Some(value.to_owned());
                            settings = Some(tr.settings_request());
                        }
                        _ => {}
                    }
                    (tr.config_options(), settings)
                };
                if config_id == "model" && !value.is_empty() && self.spawned {
                    self.next_control_out_id += 1;
                    let req_id = format!("{MODEL_REQUEST}{}", self.next_control_out_id);
                    let model_value =
                        if value == "default" { Value::Null } else { Value::String(value.to_owned()) };
                    self.child.write_json(&json!({
                        "type": "control_request",
                        "request_id": req_id,
                        "request": {
                            "subtype": "set_model",
                            "model": model_value,
                        }
                    }));
                }
                if let Some(settings) = settings
                    && self.spawned
                {
                    // Applies to the next turn; the settings read back show what Claude Code
                    // made of it (a level above the configured maximum is clamped).
                    self.next_control_out_id += 1;
                    self.child.write_json(&json!({
                        "type": "control_request",
                        "request_id": format!("soprano-effort-{}", self.next_control_out_id),
                        "request": {
                            "subtype": "apply_flag_settings",
                            "settings": { "effortLevel": value },
                        }
                    }));
                    self.child.write_json(&settings);
                }
                sink.send(PeerEvent::Response { id: acp_id, result: Ok(json!({"configOptions": options})) });
            }
            _ => {
                sink.send(PeerEvent::Response {
                    id: acp_id,
                    result: Err(JsonRpcError::new(
                        JsonRpcError::METHOD_NOT_FOUND,
                        format!("Unsupported method: {method}"),
                    )),
                });
            }
        }
        Ok(acp_id)
    }

    fn notify(&mut self, method: &str, _params: Value) {
        if method == "session/cancel" && self.spawned {
            self.next_control_out_id += 1;
            let req_id = format!("soprano-cancel-{}", self.next_control_out_id);
            self.child.write_json(&json!({
                "type": "control_request",
                "request_id": req_id,
                "request": { "subtype": "interrupt" },
            }));
        }
    }

    fn reply(&mut self, id: Value, result: Result<Value, JsonRpcError>) {
        let Some(acp_req_id) = id.as_str() else { return };
        let Some(pending) = lock(&self.translator).pending_control_requests.remove(acp_req_id) else {
            return;
        };
        let payload = claude_control_response(pending, result);
        self.child.write_json(&payload);
    }

    fn terminate(&mut self) {
        if !self.spawned || self.child.exited.load(Ordering::SeqCst) {
            self.child.exited.store(true, Ordering::SeqCst);
            return;
        }
        *lock(&self.child.stdin) = None;
        let mut requested = lock(&self.child.terminate_requested);
        if requested.is_none() {
            *requested = Some(Instant::now());
        }
    }

    fn has_exited(&self) -> bool {
        !self.spawned || self.child.exited.load(Ordering::SeqCst)
    }
}

impl Drop for ClaudeStreamJsonPeer {
    fn drop(&mut self) {
        self.threads.clear();
    }
}

fn read_claude_stdout(
    stdout: impl Read,
    child: &ChildState,
    translator: &Arc<Mutex<ClaudeStreamTranslator>>,
    sink: &PeerSink,
) {
    let mut reader = BufReader::new(stdout);
    let mut splitter = LineSplitter::default();
    loop {
        let chunk = match reader.fill_buf() {
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Ok([]) | Err(_) => return,
            Ok(chunk) => chunk.to_vec(),
        };
        reader.consume(chunk.len());
        for line in splitter.append(&chunk) {
            if child.exited.load(Ordering::SeqCst) {
                return;
            }
            let Some(message) = soprano_agents::json::parse_value(&line) else { continue };
            let (events, outgoing) = {
                let mut translator = lock(translator);
                let events = translator.handle_message(&message);
                (events, std::mem::take(&mut translator.outgoing))
            };
            for request in &outgoing {
                child.write_json(request);
            }
            for event in events {
                sink.send(event);
            }
        }
    }
}

fn wait_claude_child(child: &mut Child, state: &ChildState, grace: Duration) -> i32 {
    let mut signalled = false;
    let mut killed = false;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return child_exit_code(status),
            Ok(None) => {}
            Err(_) => return -1,
        }
        let requested = *lock(&state.terminate_requested);
        if let Some(at) = requested {
            if !signalled {
                signalled = true;
                terminate_child(child);
            } else if !killed && at.elapsed() >= grace {
                killed = true;
                kill_child(child);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Replays an existing Claude Code transcript from disk into ACP `session/update` notifications so
/// resuming a conversation in Chat UI displays its full history immediately.
fn replay_claude_transcript(sink: &PeerSink, session_id: &str, home: &Path) {
    let source = AgentTranscriptSource {
        format: AgentTranscriptFormat::ClaudeCode,
        conversation_id: session_id.to_owned(),
        path: None,
    };
    let mut reader = source.make_reader(home);
    let Some(timeline) = reader.read_appended() else { return };
    for item in &timeline.items {
        match &item.kind {
            TimelineItemKind::Prompt(text) => {
                emit_update(
                    sink,
                    session_id,
                    json!({
                        "sessionUpdate": "user_message_chunk",
                        "messageId": item.id,
                        "content": {"type": "text", "text": text},
                    }),
                );
            }
            TimelineItemKind::Reply(text) => {
                emit_update(
                    sink,
                    session_id,
                    json!({
                        "sessionUpdate": "agent_message_chunk",
                        "messageId": item.id,
                        "content": {"type": "text", "text": text},
                    }),
                );
            }
            TimelineItemKind::Thinking(text) => {
                emit_update(
                    sink,
                    session_id,
                    json!({
                        "sessionUpdate": "agent_thought_chunk",
                        "messageId": item.id,
                        "content": {"type": "text", "text": text},
                    }),
                );
            }
            TimelineItemKind::Tool(call) => {
                let kind = match call.name.as_str() {
                    "Run" | "Bash" => "execute",
                    "Read" => "read",
                    "Search" | "Grep" | "Glob" => "search",
                    "Edit" | "Write" => "edit",
                    "Task" | "Agent" => "subagent",
                    _ => "other",
                };
                let status = match call.state {
                    ToolCallState::Failed => "failed",
                    ToolCallState::Interrupted => "cancelled",
                    ToolCallState::Running => "in_progress",
                    ToolCallState::Succeeded => "completed",
                };
                let title = match (kind, call.summary.is_empty()) {
                    ("subagent", true) => "Subagent".to_owned(),
                    ("subagent", false) => format!("Subagent: {}", call.summary),
                    (_, true) => call.name.clone(),
                    (_, false) => format!("{} {}", call.name, call.summary),
                };
                let mut content = Vec::new();
                if let Some(output) = &call.output
                    && !output.is_empty()
                {
                    content.push(json!({"type": "content", "content": {"type": "text", "text": output}}));
                }
                emit_update(
                    sink,
                    session_id,
                    json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": item.id,
                        "kind": kind,
                        "title": title,
                        "status": status,
                        "rawInput": call.detail.as_ref().map(|d| json!({"command": d})).unwrap_or(Value::Null),
                        "content": content,
                    }),
                );
            }
            TimelineItemKind::Notice { .. } => {}
        }
    }
}

fn claude_tool_use_to_acp(
    block: &Value,
    started_tools: &mut HashSet<String>,
    tool_diffs: &mut HashMap<String, Vec<Value>>,
) -> Option<Value> {
    let id = block.get("id").and_then(Value::as_str)?;
    let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
    let input = block.get("input").cloned().unwrap_or(Value::Null);
    let (acp_kind, title) = claude_tool_summary(name, &input);
    let mut content = Vec::new();
    if matches!(name, "Edit" | "Write")
        && let Some(path) = input.get("file_path").and_then(Value::non_empty_string)
    {
        if name == "Edit" {
            let old = input.get("old_string").and_then(Value::as_str).unwrap_or("");
            let new = input.get("new_string").and_then(Value::as_str).unwrap_or("");
            if !old.is_empty() || !new.is_empty() {
                content.push(json!({"type": "diff", "path": path, "oldText": old, "newText": new}));
            }
        } else if let Some(new) = input.get("content").and_then(Value::as_str) {
            content.push(json!({"type": "diff", "path": path, "newText": new}));
        }
    }
    if !content.is_empty() {
        tool_diffs.insert(id.to_owned(), content.clone());
    }
    let already_started = !started_tools.insert(id.to_owned());
    let mut update = json!({
        "sessionUpdate": if already_started { "tool_call_update" } else { "tool_call" },
        "toolCallId": id,
        "kind": acp_kind,
        "title": title,
        "status": "in_progress",
        "rawInput": input,
    });
    if !content.is_empty() {
        update["content"] = Value::Array(content);
    }
    Some(update)
}

fn claude_tool_summary(name: &str, input: &Value) -> (&'static str, String) {
    match name {
        "Bash" => {
            let cmd = input.get("command").and_then(Value::non_empty_string).unwrap_or("bash");
            ("execute", cmd.to_owned())
        }
        "Read" => {
            let path = input.get("file_path").and_then(Value::non_empty_string).unwrap_or("file");
            ("read", format!("Read {path}"))
        }
        "Edit" | "MultiEdit" | "NotebookEdit" => {
            let path = input
                .get("file_path")
                .or_else(|| input.get("notebook_path"))
                .and_then(Value::non_empty_string)
                .unwrap_or("file");
            ("edit", format!("Edit {path}"))
        }
        "Write" => {
            let path = input.get("file_path").and_then(Value::non_empty_string).unwrap_or("file");
            ("edit", format!("Write {path}"))
        }
        "Grep" => {
            let pattern = input.get("pattern").and_then(Value::non_empty_string).unwrap_or("");
            let path = input.get("path").and_then(Value::non_empty_string);
            let title = match (pattern.is_empty(), path) {
                (false, Some(p)) => format!("Searched {pattern} in {p}"),
                (false, None) => format!("Searched {pattern}"),
                (true, Some(p)) => format!("Searched {p}"),
                (true, None) => "Searched".into(),
            };
            ("search", title)
        }
        "Glob" => {
            let pattern = input.get("pattern").and_then(Value::non_empty_string).unwrap_or("*");
            ("search", format!("Found {pattern}"))
        }
        "WebSearch" => {
            let query = input.get("query").and_then(Value::non_empty_string).unwrap_or("Web search");
            ("web_search", query.to_owned())
        }
        "Agent" | "Task" => {
            let label = input
                .get("description")
                .and_then(Value::non_empty_string)
                .or_else(|| input.get("subagent_type").and_then(Value::non_empty_string));
            ("subagent", label.map_or_else(|| "Subagent".to_owned(), |l| format!("Subagent: {l}")))
        }
        other => ("other", other.to_owned()),
    }
}

fn claude_tool_result_text(content: Option<&Value>) -> Option<String> {
    let content = content?;
    if let Some(text) = content.as_str() {
        return (!text.is_empty()).then(|| text.to_owned());
    }
    let parts = content.as_array()?;
    let joined: Vec<&str> = parts
        .iter()
        .filter_map(|p| {
            if p.get("type").and_then(Value::as_str) == Some("text") {
                p.get("text").and_then(Value::as_str)
            } else {
                None
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    (!joined.is_empty()).then(|| joined.join("\n"))
}

fn is_subagent_message(msg: &Value) -> bool {
    msg.get("parent_tool_use_id").and_then(Value::non_empty_string).is_some()
        || msg.get("isSidechain").and_then(Value::as_bool) == Some(true)
}

fn claude_usage_input_tokens(usage: &Value) -> i64 {
    let input = usage.get("input_tokens").and_then(JsonValueExt::int).unwrap_or(0);
    let cache_read = usage.get("cache_read_input_tokens").and_then(JsonValueExt::int).unwrap_or(0);
    let cache_create = usage.get("cache_creation_input_tokens").and_then(JsonValueExt::int).unwrap_or(0);
    input + cache_read + cache_create
}

fn claude_usage_total(usage: &Value) -> Option<i64> {
    let output = usage.get("output_tokens").and_then(JsonValueExt::int).unwrap_or(0);
    let total = claude_usage_input_tokens(usage) + output;
    (total > 0).then_some(total)
}

fn extract_claude_context_window(msg: &Value, current_model: &str) -> Option<i64> {
    let models = msg.get("modelUsage").and_then(Value::as_object)?;
    let window_of = |v: &Value| v.get("contextWindow").and_then(JsonValueExt::int).filter(|&w| w > 0);
    if let Some(exact) = models.get(current_model).and_then(window_of) {
        return Some(exact);
    }
    let needle = current_model.to_ascii_lowercase();
    if !needle.is_empty()
        && needle != "default"
        && let Some(matched) = models
            .iter()
            .find(|(key, _)| key.to_ascii_lowercase().contains(&needle))
            .and_then(|(_, value)| window_of(value))
    {
        return Some(matched);
    }
    models.values().filter_map(window_of).max()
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

fn claude_ask_user_question_to_elicitation(input: &Value) -> Option<(Value, Vec<(String, String)>)> {
    let raw_questions = input.get("questions").and_then(Value::as_array)?;
    if raw_questions.is_empty() {
        return None;
    }
    let mut properties = Map::new();
    let mut questions = Vec::new();
    for (index, q) in raw_questions.iter().enumerate() {
        let Some(question_text) = q.get("question").and_then(Value::non_empty_string) else { continue };
        let key = format!("q{index}");
        questions.push((key.clone(), question_text.to_owned()));
        let header = q.get("header").and_then(Value::non_empty_string);
        let multi = q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false);
        let options: Vec<Value> = q
            .get("options")
            .and_then(Value::as_array)
            .map(|opts| {
                opts.iter()
                    .filter_map(|o| {
                        let label = o.get("label").and_then(Value::non_empty_string)?;
                        let mut item = Map::new();
                        item.insert("const".into(), Value::String(label.to_owned()));
                        item.insert("title".into(), Value::String(label.to_owned()));
                        if let Some(desc) = o.get("description").and_then(Value::non_empty_string) {
                            item.insert("description".into(), Value::String(desc.to_owned()));
                        }
                        Some(Value::Object(item))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut prop = Map::new();
        prop.insert("title".into(), Value::String(question_text.to_owned()));
        if let Some(header) = header {
            prop.insert("description".into(), Value::String(header.to_owned()));
        }
        if multi {
            prop.insert("type".into(), Value::String("array".into()));
            prop.insert("items".into(), json!({"anyOf": options}));
        } else {
            prop.insert("type".into(), Value::String("string".into()));
            if !options.is_empty() {
                prop.insert("oneOf".into(), Value::Array(options));
            }
        }
        properties.insert(key.clone(), Value::Object(prop));
        properties.insert(format!("{key}__other"), json!({"type": "string"}));
    }
    if questions.is_empty() {
        return None;
    }
    let params = json!({
        "mode": "form",
        "message": "",
        "requestedSchema": {
            "type": "object",
            "properties": Value::Object(properties),
        },
    });
    Some((params, questions))
}

fn claude_control_response(pending: PendingClaudeRequest, result: Result<Value, JsonRpcError>) -> Value {
    match pending {
        PendingClaudeRequest::Permission { request_id } => {
            let allowed = result.ok().is_some_and(|v| {
                v.get("outcome")
                    .and_then(|o| o.get("optionId"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == "allow")
            });
            let behavior = if allowed { "allow" } else { "deny" };
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": {
                        "behavior": behavior,
                    },
                }
            })
        }
        PendingClaudeRequest::Question { request_id, original_input, questions } => {
            if let Ok(value) = result
                && value.get("action").and_then(Value::as_str) == Some("accept")
                && let Some(content) = value.get("content").and_then(Value::as_object)
            {
                let mut answers = Map::new();
                for (key, question_text) in &questions {
                    let other_key = format!("{key}__other");
                    let answer =
                        if let Some(other) = content.get(&other_key).and_then(Value::non_empty_string) {
                            other.to_owned()
                        } else if let Some(val) = content.get(key).and_then(Value::as_str) {
                            val.to_owned()
                        } else if let Some(arr) = content.get(key).and_then(Value::as_array) {
                            arr.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
                        } else {
                            String::new()
                        };
                    answers.insert(question_text.clone(), Value::String(answer));
                }
                let mut updated = original_input.as_object().cloned().unwrap_or_default();
                updated.insert("answers".into(), Value::Object(answers));
                json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": {
                            "behavior": "allow",
                            "updatedInput": Value::Object(updated),
                        },
                    }
                })
            } else {
                json!({
                    "type": "control_response",
                    "response": {
                        "subtype": "success",
                        "request_id": request_id,
                        "response": {
                            "behavior": "deny",
                            "message": "User dismissed the question",
                        },
                    }
                })
            }
        }
    }
}

fn emit_update(sink: &PeerSink, session_id: &str, update: Value) {
    sink.send(PeerEvent::Notification {
        method: "session/update".into(),
        params: json!({"sessionId": session_id, "update": update}),
    });
}

/// Generates an RFC 4122 v4 UUID without extra crate dependencies.
fn generate_uuid_v4() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed) as u128;
    let pid = std::process::id() as u128;
    // Mix time, pid, and sequence using SplitMix64-style finalizers.
    let mut hi =
        (nanos as u64) ^ (pid as u64).rotate_left(17) ^ (seq as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hi = (hi ^ (hi >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    hi = (hi ^ (hi >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    hi ^= hi >> 31;
    let mut lo =
        ((nanos >> 64) as u64) ^ (seq as u64).rotate_left(31) ^ hi.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    lo = (lo ^ (lo >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    lo = (lo ^ (lo >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    lo ^= lo >> 31;

    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0f) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // variant 1
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::turn_builder::{AcpToolStyle, AcpTurnBuilder};
    use chrono::Utc;
    use soprano_agents::TurnItemKind;

    #[test]
    fn claude_translator_folds_streaming_text_thinking_tools_and_result_into_acp() {
        let mut tr = ClaudeStreamTranslator::new("sess-1");
        tr.pending_prompt_acp_id = Some(42);
        let mut builder = AcpTurnBuilder::new(Some("/work".into()), AcpToolStyle::Generic);
        builder.add_prompt("Fix bug", Utc::now());

        let messages = [
            json!({"type": "system", "subtype": "init", "session_id": "sess-1", "model": "claude-sonnet-4-6", "slash_commands": ["/compact", "/clear"]}),
            json!({"type": "stream_event", "event": {"type": "message_start"}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "thinking_delta", "thinking": "Inspecting"}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Done!"}}}),
            json!({"type": "assistant", "message": {"content": [
                {"type": "thinking", "thinking": "Inspecting"},
                {"type": "text", "text": "Done!"},
                {"type": "tool_use", "id": "tu-1", "name": "Edit", "input": {"file_path": "/work/a.rs", "old_string": "old", "new_string": "new"}}
            ]}}),
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "tu-1", "content": "Updated a.rs", "is_error": false}
            ]}}),
            json!({"type": "result", "subtype": "success", "is_error": false, "usage": {"input_tokens": 500, "output_tokens": 100}}),
        ];

        let mut prompt_reply = None;
        let mut saw_commands = false;
        let mut saw_usage = false;
        for msg in &messages {
            for event in tr.handle_message(msg) {
                match event {
                    PeerEvent::Notification { method, params } if method == "session/update" => {
                        let update = params.get("update").expect("update");
                        match update.get("sessionUpdate").and_then(Value::as_str) {
                            Some("available_commands_update") => saw_commands = true,
                            Some("usage_update") => saw_usage = true,
                            _ => {
                                builder.apply(update, Utc::now());
                            }
                        }
                    }
                    PeerEvent::Response { id: 42, result } => prompt_reply = Some(result),
                    _ => {}
                }
            }
        }

        assert!(saw_commands);
        assert!(saw_usage);
        assert_eq!(prompt_reply, Some(Ok(json!({"stopReason": "end_turn"}))));
        let items = &builder.thread().turns[0].items;
        // Text & thinking were streamed, so `assistant` must not duplicate them.
        assert!(
            items.iter().any(|i| matches!(&i.kind, TurnItemKind::Reasoning { text } if text == "Inspecting"))
        );
        assert!(
            items
                .iter()
                .any(|i| matches!(&i.kind, TurnItemKind::AssistantMessage { text, .. } if text == "Done!"))
        );
        assert!(items.iter().any(|i| matches!(&i.kind, TurnItemKind::FileChange(changes) if changes.len() == 1 && changes[0].path == "a.rs")));
    }

    #[test]
    fn a_subagents_own_messages_stay_out_of_the_parent_turn_while_its_agent_call_completes() {
        let mut tr = ClaudeStreamTranslator::new("sess-sub");
        tr.pending_prompt_acp_id = Some(7);
        let mut builder = AcpTurnBuilder::new(Some("/work".into()), AcpToolStyle::Generic);
        builder.add_prompt("Look around", Utc::now());
        let agent_input = json!({
            "description": "Map the repo",
            "subagent_type": "Explore",
            "prompt": "List the crates and what they do.",
        });
        let messages = [
            json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": "agent-1", "name": "Agent", "input": agent_input}
            ]}}),
            json!({"type": "stream_event", "parent_tool_use_id": "agent-1", "event": {"type": "message_start"}}),
            json!({"type": "stream_event", "parent_tool_use_id": "agent-1", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Scanning"}}}),
            json!({"type": "assistant", "parent_tool_use_id": "agent-1", "message": {"content": [
                {"type": "thinking", "thinking": "Where to start"},
                {"type": "text", "text": "Scanning"},
                {"type": "tool_use", "id": "sub-tool", "name": "Bash", "input": {"command": "ls"}}
            ]}}),
            json!({"type": "user", "parent_tool_use_id": "agent-1", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "sub-tool", "content": "crates"}
            ]}}),
            json!({"type": "user", "message": {"content": [
                {"type": "tool_result", "tool_use_id": "agent-1", "content": [{"type": "text", "text": "Five crates."}]}
            ]}}),
            json!({"type": "result", "subtype": "success", "is_error": false}),
        ];
        for msg in &messages {
            for event in tr.handle_message(msg) {
                if let PeerEvent::Notification { method, params } = event
                    && method == "session/update"
                {
                    builder.apply(&params["update"], Utc::now());
                }
            }
        }

        let items = &builder.thread().turns[0].items;
        assert_eq!(items.len(), 1, "only the Agent call joins the parent turn: {items:?}");
        let TurnItemKind::ToolCall(call) = &items[0].kind else { panic!("expected a tool call: {items:?}") };
        assert_eq!(call.category, soprano_agents::ToolCategory::Subagent);
        assert_eq!(call.title, "Subagent: Map the repo");
        assert_eq!(call.input.as_deref(), Some("Agent: Explore\n\nList the crates and what they do."));
        assert_eq!(call.output.as_deref(), Some("Five crates."));
        assert_eq!(items[0].status, soprano_agents::TurnItemStatus::Completed);
    }

    #[test]
    fn claude_context_usage_uses_last_top_level_call_not_cumulative_result_sum() {
        let mut tr = ClaudeStreamTranslator::new("sess-usage");
        let messages = [
            json!({"type": "system", "subtype": "init", "session_id": "sess-usage", "model": "claude-fable-5-2"}),
            // Step 1 of a multi-tool turn: 160k in context.
            json!({"type": "assistant", "message": {
                "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}],
                "usage": {"input_tokens": 500, "cache_read_input_tokens": 150_000, "cache_creation_input_tokens": 9_000, "output_tokens": 500}
            }}),
            // A subagent call with its own smaller context must not overwrite the main thread's usage.
            json!({"type": "assistant", "parent_tool_use_id": "t1", "message": {
                "content": [{"type": "text", "text": "subagent"}],
                "usage": {"input_tokens": 100, "cache_read_input_tokens": 12_000, "output_tokens": 200}
            }}),
            // Step 2 (final call of the turn): 180k in context.
            json!({"type": "assistant", "message": {
                "content": [{"type": "text", "text": "All done."}],
                "usage": {"input_tokens": 400, "cache_read_input_tokens": 175_000, "cache_creation_input_tokens": 4_000, "output_tokens": 600}
            }}),
            // Result reports cumulative usage across 10 tool round-trips (1.8M > 1M window!)
            // plus two models in modelUsage (primary 1M and a 200k haiku helper).
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "num_turns": 10,
                "usage": {"input_tokens": 5_000, "cache_read_input_tokens": 1_750_000, "cache_creation_input_tokens": 20_000, "output_tokens": 5_000},
                "modelUsage": {
                    "claude-haiku-4-5-20251001": {"contextWindow": 200_000},
                    "claude-fable-5-2": {"contextWindow": 1_000_000}
                }
            }),
        ];

        let mut usages = Vec::new();
        for msg in &messages {
            for event in tr.handle_message(msg) {
                if let PeerEvent::Notification { method, params } = event
                    && method == "session/update"
                    && let Some(update) = params.get("update")
                    && update.get("sessionUpdate").and_then(Value::as_str) == Some("usage_update")
                {
                    usages.push((
                        update.get("used").and_then(JsonValueExt::int).expect("used"),
                        update.get("size").and_then(JsonValueExt::int).expect("size"),
                    ));
                }
            }
        }
        assert_eq!(usages, vec![(180_000, 1_000_000)]);
    }

    #[test]
    fn initialize_reply_lists_claude_codes_models_and_init_keeps_the_picked_alias() {
        let mut tr = ClaudeStreamTranslator::new("sess-models");
        let models = |events: Vec<PeerEvent>| -> (String, Vec<(String, String)>) {
            let Some(PeerEvent::Notification { params, .. }) = events.into_iter().last() else {
                panic!("expected a config update")
            };
            let option = &params["update"]["configOptions"][0];
            let values = option["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| (o["value"].as_str().unwrap_or("").into(), o["name"].as_str().unwrap_or("").into()))
                .collect();
            (option["currentValue"].as_str().unwrap_or_default().to_owned(), values)
        };
        let reply = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "soprano-initialize-1", "response": {"models": [
            {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)", "description": "Opus 5.5 · Best for everyday, complex tasks"},
            {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5"},
            {"value": "fable", "resolvedModel": "claude-fable-5-2", "displayName": "Fable 5.2"},
            {"value": "sonnet", "resolvedModel": "claude-sonnet-5-5", "displayName": "Sonnet 5.5"}
        ]}}});
        let (_, listed) = models(tr.handle_message(&reply));
        assert_eq!(
            listed.iter().map(|(value, name)| (value.as_str(), name.as_str())).collect::<Vec<_>>(),
            [
                ("default", "Default (recommended)"),
                ("opus", "Opus 5.5"),
                ("fable", "Fable 5.2"),
                ("sonnet", "Sonnet 5.5")
            ]
        );

        let init = json!({"type": "system", "subtype": "init", "session_id": "sess-models", "model": "claude-opus-5-5"});
        assert_eq!(models(tr.handle_message(&init)).0, "default");

        tr.current_model = "sonnet".into();
        let fable = json!({"type": "system", "subtype": "init", "session_id": "sess-models", "model": "claude-fable-5-2"});
        let (current, listed) = models(tr.handle_message(&fable));
        assert_eq!(current, "fable");
        assert_eq!(listed.len(), 4, "a resolved model id adds no raw entry");
    }

    #[test]
    fn uuid_v4_has_standard_format_and_is_unique() {
        let a = generate_uuid_v4();
        let b = generate_uuid_v4();
        assert_eq!(a.len(), 36);
        assert_ne!(a, b);
        assert_eq!(&a[14..15], "4");
    }

    #[test]
    fn claude_ask_user_question_translates_to_elicitation_and_replies_with_updated_input() {
        let mut tr = ClaudeStreamTranslator::new("sess-1");
        let control = json!({
            "type": "control_request",
            "request_id": "req-9",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "AskUserQuestion",
                "input": {
                    "questions": [
                        {
                            "header": "Storage",
                            "question": "Which database?",
                            "multiSelect": false,
                            "options": [
                                {"label": "SQLite", "description": "Embedded file"},
                                {"label": "Postgres", "description": "Server"}
                            ]
                        },
                        {
                            "header": "Targets",
                            "question": "Which OSes?",
                            "multiSelect": true,
                            "options": [
                                {"label": "macOS"},
                                {"label": "Linux"}
                            ]
                        }
                    ]
                }
            }
        });
        let events = tr.handle_message(&control);
        assert_eq!(events.len(), 1);
        let PeerEvent::Request { id, method, params } = &events[0] else { panic!("expected request") };
        assert_eq!(method, "elicitation/create");
        let question = crate::AgentChatQuestion::new(
            params["message"].as_str().unwrap_or(""),
            &params["requestedSchema"],
        )
        .expect("parsed question");
        assert_eq!(question.fields.len(), 2);
        assert_eq!(question.fields[0].choices[0].label, "SQLite");
        assert_eq!(question.fields[0].choices[0].detail.as_deref(), Some("Embedded file"));
        assert!(question.fields[1].allows_multiple);

        let pending = tr.pending_control_requests.remove(id.as_str().unwrap()).expect("pending");
        let response = claude_control_response(
            pending,
            Ok(json!({
                "action": "accept",
                "content": {
                    "q0": "SQLite",
                    "q1": ["macOS", "Linux"]
                }
            })),
        );
        assert_eq!(response["response"]["request_id"], "req-9");
        assert_eq!(response["response"]["response"]["behavior"], "allow");
        assert_eq!(
            response["response"]["response"]["updatedInput"]["answers"],
            json!({
                "Which database?": "SQLite",
                "Which OSes?": "macOS, Linux"
            })
        );
    }

    #[test]
    fn the_open_waits_for_claude_codes_settings_and_offers_the_models_effort_levels() {
        let mut tr = ClaudeStreamTranslator::new("sess-effort");
        tr.pending_open = Some(7);
        let initialize = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "soprano-initialize-1", "response": {"models": [
            {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default", "supportsEffort": true, "supportedEffortLevels": ["low", "high", "max"]},
            {"value": "haiku", "resolvedModel": "claude-haiku-4-5", "displayName": "Haiku"}
        ]}}});
        assert!(tr.handle_message(&initialize).is_empty(), "nothing shows before the conversation opens");

        let settings = |effort: &str| json!({"type": "control_response", "response": {"subtype": "success", "request_id": "soprano-settings-1", "response": {"applied": {"model": "claude-opus-5-5", "effort": effort}}}});
        let events = tr.handle_message(&settings("high"));
        let [PeerEvent::Response { id: 7, result: Ok(opened) }] = events.as_slice() else {
            panic!("expected the open answer, got {events:?}")
        };
        let effort = &opened["configOptions"][1];
        assert_eq!(effort["category"], "thought_level");
        assert_eq!(effort["currentValue"], "high");
        let levels: Vec<&str> =
            effort["options"].as_array().into_iter().flatten().filter_map(|o| o["name"].as_str()).collect();
        assert_eq!(levels, ["Low", "High", "Max"]);

        // A model switch reads the settings again once Claude Code has made it.
        let switched = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "soprano-model-3"}});
        assert!(tr.handle_message(&switched).is_empty());
        assert_eq!(tr.outgoing.pop().map(|r| r["request"]["subtype"].clone()), Some(json!("get_settings")));

        let events = tr.handle_message(&settings("max"));
        let [PeerEvent::Notification { params, .. }] = events.as_slice() else {
            panic!("expected a config update")
        };
        assert_eq!(params["update"]["configOptions"][1]["currentValue"], "max");

        tr.current_model = "haiku".into();
        assert_eq!(
            tr.config_options().as_array().map(Vec::len),
            Some(1),
            "a model without effort levels has no chip"
        );
    }
}
