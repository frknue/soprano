//! Translates between Soprano's ACP [`AgentChatSession`](crate::AgentChatSession) and Anthropic
//! Claude Code's native bidirectional NDJSON protocol (`claude -p --input-format stream-json
//! --output-format stream-json --verbose --include-partial-messages`).
//!
//! Spawns the `claude` process lazily on `session/new` or `session/load` so the process receives
//! `--session-id <uuid>` (new) or `--resume <id>` (resume) via `SOPRANO_CLAUDE_SESSION_ID` /
//! `SOPRANO_CLAUDE_RESUME_ID`. On `session/load`, any existing transcript on disk is replayed via
//! `soprano-agents` so switching from Terminal CLI to Chat UI preserves the conversation history.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use soprano_agents::{
    AgentToolCall, AgentTranscriptFormat, AgentTranscriptSource, JsonValueExt, TimelineItemKind,
    ToolCallState,
};

use crate::rpc::{
    JsonRpcConnection, JsonRpcError, JsonRpcPeer, PeerEvent, PeerSink, Shutdown, StderrTail, configure_child,
    read_lines, supervise,
};

/// Claude Code's model aliases, shown until its `initialize` reply lists the real models.
const CLAUDE_MODELS: &[(&str, &str)] =
    &[("default", "Default"), ("opus", "Opus"), ("fable", "Fable"), ("sonnet", "Sonnet"), ("haiku", "Haiku")];

/// Request id prefixes of the `control_request`s Soprano sends, by which their replies route.
const SETTINGS_REQUEST: &str = "soprano-settings-";
const MODEL_REQUEST: &str = "soprano-model-";
const PERMISSION_REQUEST: &str = "soprano-permissions-";
const REWIND_REQUEST: &str = "soprano-rewind-";
const REWIND_FILES_REQUEST: &str = "soprano-rewindfiles-";

/// Claude Code's permission mode that skips its prompts, which Soprano starts it in.
const FULL_ACCESS: &str = "bypassPermissions";
/// The permission modes a chat offers, by Claude Code's name for them.
const PERMISSION_MODES: &[(&str, &str, &str)] = &[
    (FULL_ACCESS, "Full access", "Runs everything without asking"),
    ("acceptEdits", "Accept edits", "Changes files freely and asks before other commands"),
    ("default", "Ask first", "Asks before changing files or running commands"),
    ("plan", "Plan", "Reads and plans without changing anything"),
];

/// Makes Claude Code keep the files its tools change, so `rewind_files` can put them back.
const FILE_CHECKPOINTING: (&str, &str) = ("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING", "1");

/// Going back to an earlier message. Claude Code only takes back its latest message, so the
/// prompts after the target go first, one request each.
#[derive(Clone, Debug)]
struct PendingRewind {
    acp_id: u64,
    /// The prompts still to take back, newest first; the last is the target.
    prompt_ids: VecDeque<String>,
    /// The oldest prompt taken back so far.
    rewound_to: Option<String>,
    files_restored: bool,
}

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

/// The `commands` of Claude Code's `initialize` control response, mapped to ACP
/// `availableCommands` entries.
fn parse_claude_init_commands(commands: &[Value]) -> Vec<Value> {
    let mut seen = HashSet::new();
    commands
        .iter()
        .filter_map(|command| {
            let raw_name = command.get("name").and_then(Value::non_empty_string)?;
            let name = raw_name.strip_prefix('/').unwrap_or(raw_name);
            if name.is_empty() || !seen.insert(name.to_owned()) {
                return None;
            }
            let mut entry = json!({"name": name});
            let description = command
                .get("menuDescription")
                .and_then(Value::non_empty_string)
                .or_else(|| command.get("description").and_then(Value::non_empty_string));
            if let Some(description) = description {
                entry["description"] = Value::String(description.to_owned());
            }
            if let Some(hint) = command.get("argumentHint").and_then(Value::non_empty_string) {
                entry["input"] = json!({"hint": hint});
            }
            Some(entry)
        })
        .collect()
}

/// A Claude Code `control_request` waiting for the user's decision in Chat UI.
#[derive(Clone, Debug)]
pub enum PendingClaudeRequest {
    Permission {
        request_id: String,
        /// The tool's input, which an allow hands back as `updatedInput`.
        input: Value,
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
    /// The conversation's ACP id, fixed once it opens: the chat drops updates stamped with
    /// any other, so a new Claude Code session (`/clear`) must not change it.
    pub session_id: String,
    /// The session Claude Code reports running, which `/clear` replaces.
    pub claude_session_id: String,
    pub pending_prompt_acp_id: Option<u64>,
    /// The person stopped the running turn. Claude Code ends an interrupted turn as an error
    /// (`error_during_execution`), which must read as a stop, not a failure.
    interrupt_requested: bool,
    /// Whether the running turn showed any reply text; a local slash command (`/cost`) shows
    /// none and leaves its output in the `result` instead.
    replied_this_turn: bool,
    pub current_model: String,
    pub available_models: Vec<ClaudeModel>,
    /// The `/` commands Claude Code advertised in `initialize` (and any extras from `system/init`),
    /// kept so a later bare `system/init` `slash_commands` list does not strip descriptions or hints.
    available_commands: Vec<Value>,
    /// The effort level Claude Code applies (its settings' `applied.effort`), or the one picked
    /// since; `None` while unknown or when the model takes none.
    pub current_effort: Option<String>,
    /// The permission mode shown: the one picked, or the one Claude Code last reported.
    permission_mode: String,
    /// The mode Claude Code last reported or took, to go back to when it refuses a picked one.
    applied_permission_mode: String,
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
    /// Tool calls the chat shows otherwise (`TodoWrite` as the plan, `AskUserQuestion` as its
    /// question), whose results show nothing either.
    hidden_tools: HashSet<String>,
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
    pending_rewind: Option<PendingRewind>,
    next_rewind_request: u64,
    /// The usage windows the account has used up, by type, with their reset (unix seconds).
    /// Claude Code reports a window once, not again on every turn it refuses.
    used_up: HashMap<String, Option<i64>>,
    /// The running turn was refused because of a usage window.
    limited_this_turn: bool,
}

/// What a `rate_limit_info` says about its window.
enum ClaudeWindow {
    UsedUp { kind: String, resets_at: Option<i64> },
    Open { kind: String },
}

/// Reads a `rate_limit_info`. `None` when it says nothing about waiting: a refusal that waiting
/// does not lift (credits that are not set up), or one without a window, which is a brief API
/// limit.
fn claude_window(info: &Value) -> Option<ClaudeWindow> {
    let text = |key: &str| info.get(key).and_then(Value::as_str);
    let is = |key: &str| info.get(key).and_then(Value::as_bool) == Some(true);
    let kind = text("rateLimitType").unwrap_or("unknown").to_owned();
    let on_credits = matches!(text("overageStatus"), Some("allowed" | "allowed_warning"))
        || is("isUsingOverage")
        || is("overageInUse");
    match text("status") {
        Some("allowed" | "allowed_warning") => Some(ClaudeWindow::Open { kind }),
        Some("rejected") if on_credits => Some(ClaudeWindow::Open { kind }),
        Some("rejected") => {
            let has_window = info.get("rateLimitType").is_some() || info.get("overageStatus").is_some();
            let never_resets = text("errorCode") == Some("credits_required") || kind == "overage";
            (has_window && !never_resets).then(|| ClaudeWindow::UsedUp {
                kind,
                resets_at: info.get("resetsAt").and_then(JsonValueExt::int).filter(|at| *at > 0),
            })
        }
        _ => None,
    }
}

impl ClaudeStreamTranslator {
    pub fn new(session_id: impl Into<String>) -> Self {
        let session_id = session_id.into();
        Self {
            claude_session_id: session_id.clone(),
            session_id,
            pending_prompt_acp_id: None,
            interrupt_requested: false,
            replied_this_turn: false,
            current_model: "default".into(),
            available_models: CLAUDE_MODELS
                .iter()
                .map(|(value, name)| ClaudeModel::alias(value, name))
                .collect(),
            available_commands: Vec::new(),
            current_effort: None,
            permission_mode: "default".into(),
            applied_permission_mode: "default".into(),
            pending_open: None,
            outgoing: Vec::new(),
            next_settings_request: 0,
            streamed_text_this_message: false,
            streamed_thinking_this_message: false,
            active_message_id: 0,
            started_tools: HashSet::new(),
            tool_diffs: HashMap::new(),
            hidden_tools: HashSet::new(),
            pending_control_requests: HashMap::new(),
            next_control_id: 0,
            last_message_input_tokens: None,
            last_message_usage: None,
            context_window: None,
            pending_rewind: None,
            next_rewind_request: 0,
            used_up: HashMap::new(),
            limited_this_turn: false,
        }
    }

    /// Starts going back to before the last of `prompt_ids` (newest first). Returns the first
    /// request to write; `outgoing` carries the others as the replies come.
    pub fn begin_rewind(
        &mut self,
        acp_id: u64,
        prompt_ids: Vec<String>,
        restore_files: bool,
    ) -> Option<Value> {
        let target = prompt_ids.last()?.clone();
        self.pending_rewind = Some(PendingRewind {
            acp_id,
            prompt_ids: prompt_ids.into(),
            rewound_to: None,
            files_restored: false,
        });
        if restore_files {
            // Before the messages go: Claude Code finds the files by the message.
            return Some(self.rewind_request(
                REWIND_FILES_REQUEST,
                json!({"subtype": "rewind_files", "user_message_id": target}),
            ));
        }
        self.next_rewind_step()
    }

    fn next_rewind_step(&mut self) -> Option<Value> {
        let prompt_id = self.pending_rewind.as_ref()?.prompt_ids.front()?.clone();
        Some(self.rewind_request(
            REWIND_REQUEST,
            json!({"subtype": "rewind_conversation", "target_message_uuid": prompt_id}),
        ))
    }

    fn rewind_request(&mut self, prefix: &str, request: Value) -> Value {
        self.next_rewind_request += 1;
        json!({
            "type": "control_request",
            "request_id": format!("{prefix}{}", self.next_rewind_request),
            "request": request,
        })
    }

    /// The end of going back; `error` says why it stopped before the target.
    fn end_rewind(&mut self, error: Option<String>) -> Option<PeerEvent> {
        let rewind = self.pending_rewind.take()?;
        // What the context held is not known until the next reply.
        self.last_message_usage = None;
        self.last_message_input_tokens = None;
        Some(PeerEvent::Response {
            id: rewind.acp_id,
            result: Ok(json!({
                "rewoundTo": rewind.rewound_to,
                "filesRestored": rewind.files_restored,
                "error": error,
            })),
        })
    }

    /// A reply to `rewind_files`: the messages follow, or nothing does when it failed.
    fn files_rewound(&mut self, body: Option<&Value>, error: Option<&str>) -> Option<PeerEvent> {
        let restored = body.and_then(|b| b.get("canRewind")).and_then(Value::as_bool) == Some(true);
        if !restored {
            let reason = body
                .and_then(|b| b.get("error"))
                .and_then(Value::non_empty_string)
                .or(error)
                .unwrap_or("Claude Code could not restore the files.")
                .to_owned();
            return self.end_rewind(Some(reason));
        }
        self.pending_rewind.as_mut()?.files_restored = true;
        let next = self.next_rewind_step()?;
        self.outgoing.push(next);
        None
    }

    /// A reply to `rewind_conversation`: the next prompt follows, or the answer.
    fn conversation_rewound(&mut self, body: Option<&Value>, error: Option<&str>) -> Option<PeerEvent> {
        let rewind = self.pending_rewind.as_mut()?;
        let prompt_id = rewind.prompt_ids.pop_front()?;
        let rewound = body.and_then(|b| b.get("rewound")).and_then(Value::as_bool) == Some(true);
        if rewound {
            rewind.rewound_to = Some(prompt_id);
        }
        let reason = body.and_then(|b| b.get("reason")).and_then(Value::as_str);
        let known = body.is_some_and(|b| b.get("rewound").is_some());
        // A prompt Claude Code does not count as a message leaves the ones before it reachable.
        let goes_on = rewound || (known && !matches!(reason, Some("turn_running" | "open_elsewhere")));
        if goes_on && !rewind.prompt_ids.is_empty() {
            let next = self.next_rewind_step()?;
            self.outgoing.push(next);
            return None;
        }
        let failure = (!rewound).then(|| match reason {
            Some("target_not_found" | "stale_target") => {
                "Claude Code no longer has it in this conversation (it was cleared or compacted).".to_owned()
            }
            Some("turn_running") => "Claude Code is still working.".to_owned(),
            Some("open_elsewhere") => "the conversation is also open somewhere else.".to_owned(),
            _ => body
                .and_then(|b| b.get("error"))
                .and_then(Value::non_empty_string)
                .or(error)
                .unwrap_or("Claude Code refused.")
                .to_owned(),
        });
        self.end_rewind(failure)
    }

    /// Follows the account's usage windows. True when this one is used up.
    fn note_window(&mut self, info: &Value) -> bool {
        match claude_window(info) {
            Some(ClaudeWindow::UsedUp { kind, resets_at }) => {
                self.used_up.insert(kind, resets_at);
                true
            }
            Some(ClaudeWindow::Open { kind }) => {
                self.used_up.remove(&kind);
                false
            }
            None => false,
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
        let mut modes: Vec<Value> = PERMISSION_MODES
            .iter()
            .map(|(value, name, description)| json!({"value": value, "name": name, "description": description}))
            .collect();
        if !PERMISSION_MODES.iter().any(|(value, ..)| *value == self.permission_mode) {
            modes.push(json!({"value": self.permission_mode, "name": self.permission_mode}));
        }
        config.push(json!({
            "id": "permissions",
            "name": "Permissions",
            "category": "mode",
            "type": "select",
            "currentValue": self.permission_mode,
            "options": modes,
        }));
        Value::Array(config)
    }

    /// Claude Code is in `mode` now. True when the chat showed another.
    fn adopt_permission_mode(&mut self, mode: &str) -> bool {
        self.applied_permission_mode = mode.to_owned();
        let changed = self.permission_mode != mode;
        self.permission_mode = mode.to_owned();
        changed
    }

    /// Whether `request` is answered without the person. Even with its prompts skipped, Claude
    /// Code asks before a removal it cannot read for certain (`rm "$DIR"/*`), which would wait
    /// unseen in a tab nobody watches. Questions, plans, and what the person's own rules and
    /// hooks ask about still reach them.
    fn full_access_covers(&self, request: &Value) -> bool {
        self.permission_mode == FULL_ACCESS
            && self.applied_permission_mode == FULL_ACCESS
            && request.get("decision_reason_type").and_then(Value::as_str) == Some("safetyCheck")
            && !matches!(
                request.get("tool_name").and_then(Value::as_str),
                Some("AskUserQuestion" | "ExitPlanMode")
            )
    }

    /// A prompt went out: its turn ends with the `result` that answers `acp_id`.
    pub fn begin_prompt(&mut self, acp_id: u64) {
        self.pending_prompt_acp_id = Some(acp_id);
        self.interrupt_requested = false;
        self.replied_this_turn = false;
        self.limited_this_turn = false;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        self.used_up.retain(|_, resets_at| resets_at.is_none_or(|at| at > now));
    }

    /// The person stopped the running turn, so its `result` answers as cancelled.
    pub fn request_interrupt(&mut self) {
        if self.pending_prompt_acp_id.is_some() {
            self.interrupt_requested = true;
        }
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
                // Only `session/new` and `session/load` set the ACP id the updates carry.
                if let Some(sid) = msg.get("session_id").and_then(Value::non_empty_string) {
                    self.claude_session_id = sid.to_owned();
                }
                // Claude Code also changes it by itself, going into a plan and out of it.
                let mode_changed = msg
                    .get("permissionMode")
                    .and_then(Value::non_empty_string)
                    .is_some_and(|mode| self.adopt_permission_mode(mode));
                let initialized = msg.get("subtype").and_then(Value::as_str) == Some("init");
                if mode_changed && !initialized && self.pending_open.is_none() {
                    out.push(self.session_update(json!({
                        "sessionUpdate": "config_option_update",
                        "configOptions": self.config_options(),
                    })));
                }
                if initialized {
                    if let Some(model) = msg.get("model").and_then(Value::non_empty_string) {
                        self.adopt_running_model(model);
                        out.push(self.session_update(json!({
                            "sessionUpdate": "config_option_update",
                            "configOptions": self.config_options(),
                        })));
                    }
                    if let Some(commands) = msg.get("slash_commands").and_then(Value::as_array) {
                        let mut merged = self.available_commands.clone();
                        let mut seen: HashSet<String> = merged
                            .iter()
                            .filter_map(|c| c.get("name").and_then(Value::as_str).map(str::to_owned))
                            .collect();
                        let mut added = false;
                        for name in commands.iter().filter_map(Value::non_empty_string) {
                            let name = name.strip_prefix('/').unwrap_or(name);
                            if !name.is_empty() && seen.insert(name.to_owned()) {
                                merged.push(json!({"name": name}));
                                added = true;
                            }
                        }
                        if added {
                            self.available_commands = merged.clone();
                            out.push(self.session_update(json!({
                                "sessionUpdate": "available_commands_update",
                                "availableCommands": merged,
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
                            && let Some(update) = self.tool_use_update(block)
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
                                    self.replied_this_turn = true;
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
            "rate_limit_event" => {
                if let Some(info) = msg.get("rate_limit_info")
                    && self.note_window(info)
                {
                    self.limited_this_turn = true;
                }
            }
            "assistant" => {
                if msg.get("error").and_then(Value::as_str) == Some("rate_limit") {
                    if let Some(info) = msg.pointer("/api_error_params/rate_limit_info") {
                        self.note_window(info);
                    }
                    if !self.used_up.is_empty() {
                        // The refusal is the turn's error, not a reply.
                        self.limited_this_turn = true;
                        self.replied_this_turn = true;
                        return out;
                    }
                }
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
                                    self.replied_this_turn = true;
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
                                if let Some(update) = self.tool_use_update(part) {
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
                    let results = parts
                        .iter()
                        .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .count();
                    // What the tool did (an edit's patch with the file's own line numbers) describes
                    // the one tool this message answers.
                    let patch = msg
                        .get("tool_use_result")
                        .or_else(|| msg.get("toolUseResult"))
                        .filter(|_| results == 1)
                        .and_then(claude_result_diff);
                    for part in parts {
                        if part.get("type").and_then(Value::as_str) != Some("tool_result") {
                            continue;
                        }
                        let Some(tool_id) = part.get("tool_use_id").and_then(Value::as_str) else {
                            continue;
                        };
                        if self.hidden_tools.remove(tool_id) {
                            continue;
                        }
                        let is_error = part.get("is_error").and_then(Value::as_bool) == Some(true);
                        let text = claude_tool_result_text(part.get("content"));
                        let mut content = self.tool_diffs.remove(tool_id).unwrap_or_default();
                        if let Some(patch) = &patch {
                            content = vec![patch.clone()];
                        }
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
                self.hidden_tools.clear();
                self.streamed_text_this_message = false;
                self.streamed_thinking_this_message = false;
                let is_error = msg.get("is_error").and_then(Value::as_bool) == Some(true);
                // A local slash command (`/cost`, `/context`, an unknown one) calls no model: its
                // output is the result's text alone, the turn's only reply.
                if !is_error
                    && !std::mem::take(&mut self.replied_this_turn)
                    && !self.interrupt_requested
                    && self.pending_prompt_acp_id.is_some()
                    && let Some(text) = msg.get("result").and_then(Value::as_str).map(local_command_output)
                    && !text.is_empty()
                {
                    self.active_message_id += 1;
                    out.push(self.session_update(json!({
                        "sessionUpdate": "agent_message_chunk",
                        "messageId": format!("claude-msg-{}", self.active_message_id),
                        "content": {"type": "text", "text": text},
                    })));
                }
                if let Some(acp_id) = self.pending_prompt_acp_id.take() {
                    // An interrupt ends the turn as `error_during_execution` with an `aborted_*`
                    // terminal reason: a stop, which holds the queue, not a failure.
                    let aborted = msg
                        .get("terminal_reason")
                        .and_then(Value::as_str)
                        .is_some_and(|reason| reason.starts_with("aborted"));
                    let limited = std::mem::take(&mut self.limited_this_turn)
                        && !self.used_up.is_empty()
                        && (is_error
                            || msg.get("api_error_status").and_then(JsonValueExt::int) == Some(429)
                            || msg.get("terminal_reason").and_then(Value::as_str) == Some("api_error"));
                    let result = if std::mem::take(&mut self.interrupt_requested) || aborted {
                        Ok(json!({"stopReason": "cancelled"}))
                    } else if is_error || limited {
                        if limited {
                            out.push(PeerEvent::Notification {
                                method: "_session/usage_limit".into(),
                                params: json!({"resetsAt": self.used_up.values().flatten().max()}),
                            });
                        }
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
                    if self.full_access_covers(req) {
                        let pending =
                            PendingClaudeRequest::Permission { request_id: request_id.to_owned(), input };
                        let allowed = json!({"outcome": {"optionId": "allow"}});
                        self.outgoing.push(claude_control_response(pending, Ok(allowed)));
                        return out;
                    }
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
                            PendingClaudeRequest::Permission {
                                request_id: request_id.to_owned(),
                                input: input.clone(),
                            },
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
                let error = response.get("error").and_then(Value::non_empty_string);
                if request_id.starts_with(REWIND_FILES_REQUEST) {
                    out.extend(self.files_rewound(body, error));
                    return out;
                }
                if request_id.starts_with(REWIND_REQUEST) {
                    out.extend(self.conversation_rewound(body, error));
                    return out;
                }
                let mut changed = false;
                if request_id.starts_with(PERMISSION_REQUEST) {
                    let mode = body.and_then(|b| b.get("mode")).and_then(Value::non_empty_string);
                    let mode = match (mode, body) {
                        (Some(mode), _) => mode.to_owned(),
                        (None, Some(_)) => self.permission_mode.clone(),
                        // Refused: the chat shows the mode that still applies.
                        (None, None) => self.applied_permission_mode.clone(),
                    };
                    changed = self.adopt_permission_mode(&mode);
                }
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
                // The `initialize` reply also lists slash commands and skills with descriptions
                // and hints before the first prompt (when `system/init` arrives).
                let commands = body
                    .and_then(|r| r.get("commands"))
                    .and_then(Value::as_array)
                    .map(|commands| parse_claude_init_commands(commands))
                    .unwrap_or_default();
                if !commands.is_empty() {
                    self.available_commands = commands.clone();
                    out.push(self.session_update(json!({
                        "sessionUpdate": "available_commands_update",
                        "availableCommands": commands,
                    })));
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

    /// The ACP update a `tool_use` block makes: a tool call, or for `TodoWrite` the plan.
    /// A streamed block starts without its input; the `assistant` message repeats it whole.
    fn tool_use_update(&mut self, block: &Value) -> Option<Value> {
        let id = block.get("id").and_then(Value::as_str)?;
        let name = block.get("name").and_then(Value::as_str).unwrap_or("tool");
        let input = block.get("input").cloned().unwrap_or(Value::Null);
        match name {
            // The todo list is the composer's plan strip, not a row.
            "TodoWrite" => {
                self.hidden_tools.insert(id.to_owned());
                let todos = input.get("todos").and_then(Value::as_array)?;
                return Some(json!({"sessionUpdate": "plan", "entries": claude_plan_entries(todos)}));
            }
            // Its question shows as the question card.
            "AskUserQuestion" => {
                self.hidden_tools.insert(id.to_owned());
                return None;
            }
            _ => {}
        }
        let (acp_kind, title) = claude_tool_summary(name, &input);
        // Until the result reports the real patch: the snippets of an edit, the content of a
        // write, or at least the file of the edits that send neither.
        let mut content = Vec::new();
        match name {
            "Edit" | "Write" => {
                if let Some(path) = input.get("file_path").and_then(Value::non_empty_string) {
                    if name == "Edit" {
                        let old = input.get("old_string").and_then(Value::as_str).unwrap_or("");
                        let new = input.get("new_string").and_then(Value::as_str).unwrap_or("");
                        if !old.is_empty() || !new.is_empty() {
                            content
                                .push(json!({"type": "diff", "path": path, "oldText": old, "newText": new}));
                        }
                    } else if let Some(new) = input.get("content").and_then(Value::as_str) {
                        content.push(json!({"type": "diff", "path": path, "newText": new}));
                    }
                }
            }
            "MultiEdit" | "NotebookEdit" => {
                if let Some(path) = input
                    .get("file_path")
                    .or_else(|| input.get("notebook_path"))
                    .and_then(Value::non_empty_string)
                {
                    content.push(json!({"type": "unified_diff", "path": path, "kind": "update"}));
                }
            }
            _ => {}
        }
        if !content.is_empty() {
            self.tool_diffs.insert(id.to_owned(), content.clone());
        }
        let already_started = !self.started_tools.insert(id.to_owned());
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

    fn session_update(&self, update: Value) -> PeerEvent {
        PeerEvent::Notification {
            method: "session/update".into(),
            params: json!({"sessionId": self.session_id, "update": update}),
        }
    }
}

struct ChildState {
    stdin: Mutex<Option<ChildStdin>>,
    shutdown: Mutex<Option<Shutdown>>,
    /// True once `session/new` or `session/load` has launched the background open/spawn thread.
    opening: AtomicBool,
    /// True once the `claude` child process is spawned and its stdin is ready.
    spawned: AtomicBool,
    /// True once `terminate()` has been requested.
    terminated: AtomicBool,
    /// True once the child process (or cancelled open task) has exited.
    exited: AtomicBool,
    next_control_out_id: AtomicU64,
}

impl ChildState {
    fn new() -> Self {
        Self {
            stdin: Mutex::new(None),
            shutdown: Mutex::new(None),
            opening: AtomicBool::new(false),
            spawned: AtomicBool::new(false),
            terminated: AtomicBool::new(false),
            exited: AtomicBool::new(false),
            next_control_out_id: AtomicU64::new(0),
        }
    }

    fn next_control_id(&self) -> u64 {
        self.next_control_out_id.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn write_json(&self, value: &Value) -> bool {
        if self.exited.load(Ordering::SeqCst) || self.terminated.load(Ordering::SeqCst) {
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

/// Parameters needed to spawn `claude` on a background thread without holding `&mut ClaudeStreamJsonPeer`.
struct ClaudeSpawnConfig {
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    env: Option<Vec<(String, String)>>,
    home_override: Option<PathBuf>,
}

/// A [`JsonRpcPeer`] that speaks ACP to [`AgentChatSession`](crate::AgentChatSession) while
/// driving `claude -p --input-format stream-json --output-format stream-json ...` underneath.
pub struct ClaudeStreamJsonPeer {
    argv: Vec<String>,
    cwd: Option<PathBuf>,
    env: Option<Vec<(String, String)>>,
    home_override: Option<PathBuf>,
    sink: Option<PeerSink>,
    translator: Arc<Mutex<ClaudeStreamTranslator>>,
    child: Arc<ChildState>,
    started: bool,
    next_acp_id: u64,
    threads: Vec<JoinHandle<()>>,
}

impl ClaudeStreamJsonPeer {
    pub fn new(argv: Vec<String>, cwd: Option<PathBuf>, env: Option<Vec<(String, String)>>) -> Self {
        let mut translator = ClaudeStreamTranslator::new("");
        // Claude Code reports its mode with the first message only. A shell runs the command
        // line as one argument.
        if argv.iter().any(|argument| argument.contains("--dangerously-skip-permissions")) {
            translator.adopt_permission_mode(FULL_ACCESS);
        }
        Self {
            argv,
            cwd,
            env,
            home_override: None,
            sink: None,
            translator: Arc::new(Mutex::new(translator)),
            child: Arc::new(ChildState::new()),
            started: false,
            next_acp_id: 0,
            threads: Vec::new(),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        self.next_acp_id += 1;
        self.next_acp_id
    }
}

fn spawn_claude_process(
    config: &ClaudeSpawnConfig,
    child_state: &Arc<ChildState>,
    translator: &Arc<Mutex<ClaudeStreamTranslator>>,
    sink: &PeerSink,
    resume_id: Option<&str>,
    new_session_id: Option<&str>,
) -> std::io::Result<()> {
    let Some((program, arguments)) = config.argv.split_first() else {
        return Err(std::io::Error::new(ErrorKind::InvalidInput, "empty command line"));
    };
    let mut command = Command::new(program);
    command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let shell_wrapped = arguments.first().is_some_and(|a| a == "-lic")
        || (arguments.first().is_some_and(|a| a == "-NoLogo")
            && arguments.get(1).is_some_and(|a| a == "-Command"));
    configure_child(&mut command);
    if let Some(cwd) = &config.cwd {
        command.current_dir(cwd);
    }
    let mut env_pairs = config.env.clone().unwrap_or_default();
    env_pairs.retain(|(k, _)| {
        !matches!(
            k.as_str(),
            "SOPRANO_CLAUDE_RESUME_ID" | "SOPRANO_CLAUDE_SESSION_ID" | "SOPRANO_CLAUDE_MODEL"
        )
    });
    if let Some(id) = resume_id {
        if shell_wrapped {
            env_pairs.push(("SOPRANO_CLAUDE_RESUME_ID".into(), id.to_owned()));
        } else {
            command.args(["--resume", id]);
        }
    } else if let Some(id) = new_session_id {
        if shell_wrapped {
            env_pairs.push(("SOPRANO_CLAUDE_SESSION_ID".into(), id.to_owned()));
        } else {
            command.args(["--session-id", id]);
        }
    }
    let current_model = lock(translator).current_model.clone();
    if current_model != "default" && !current_model.is_empty() {
        if shell_wrapped {
            env_pairs.push(("SOPRANO_CLAUDE_MODEL".into(), current_model));
        } else {
            command.args(["--model", &current_model]);
        }
    }
    env_pairs.push((FILE_CHECKPOINTING.0.into(), FILE_CHECKPOINTING.1.into()));
    if config.env.is_some() {
        command.env_clear();
    }
    command.envs(env_pairs.iter().map(|(k, v)| (k, v)));

    let child = shared_child::SharedChild::new(command.spawn()?)?;
    let stdin = child.take_stdin();
    let stdout = child.take_stdout();
    let stderr = child.take_stderr();
    let tail = Arc::new(StderrTail::new(JsonRpcConnection::STDERR_LIMIT));

    let (finished, finished_readers) = mpsc::channel::<()>();
    let mut readers = 0;
    if let Some(stdout) = stdout {
        let child_state = Arc::clone(child_state);
        let translator = Arc::clone(translator);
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

    let (shutdown, wait) = supervise(child, JsonRpcConnection::DEFAULT_EXIT_GRACE_PERIOD);
    let early_shutdown = {
        let mut shutdown_slot = lock(&child_state.shutdown);
        if child_state.terminated.load(Ordering::SeqCst) {
            Some(shutdown)
        } else {
            *lock(&child_state.stdin) = stdin;
            *shutdown_slot = Some(shutdown);
            child_state.spawned.store(true, Ordering::SeqCst);
            None
        }
    };

    let waiter_child_state = Arc::clone(child_state);
    let waiter_translator = Arc::clone(translator);
    let waiter_sink = sink.clone();
    std::thread::spawn(move || {
        let status = wait();
        let deadline = Instant::now() + JsonRpcConnection::OUTPUT_DRAIN_TIMEOUT;
        for _ in 0..readers {
            let left = deadline.saturating_duration_since(Instant::now());
            if finished_readers.recv_timeout(left).is_err() {
                break;
            }
        }
        waiter_child_state.exited.store(true, Ordering::SeqCst);
        *lock(&waiter_child_state.stdin) = None;
        {
            let mut translator = lock(&waiter_translator);
            if let Some(prompt_id) = translator.pending_prompt_acp_id.take() {
                waiter_sink.send(PeerEvent::Response { id: prompt_id, result: Err(JsonRpcError::closed()) });
            }
            if let Some(rewind) = translator.pending_rewind.take() {
                waiter_sink
                    .send(PeerEvent::Response { id: rewind.acp_id, result: Err(JsonRpcError::closed()) });
            }
            if let Some(open_id) = translator.pending_open.take() {
                waiter_sink.send(PeerEvent::Response { id: open_id, result: Err(JsonRpcError::closed()) });
            }
        }
        waiter_sink.send(PeerEvent::Exit { status, stderr: tail.text() });
    });

    if let Some(shutdown) = early_shutdown {
        // `terminate()` arrived while `command.spawn()` was running; stop the child immediately
        // so the waiter thread reaps it and delivers `PeerEvent::Exit`.
        shutdown.terminate();
        return Ok(());
    }

    // Asks for the account's models and the effort Claude Code applies; the replies
    // replace the alias placeholders and answer the pending open.
    let init_id = child_state.next_control_id();
    child_state.write_json(&json!({
        "type": "control_request",
        "request_id": format!("soprano-initialize-{init_id}"),
        "request": { "subtype": "initialize" },
    }));
    let settings = lock(translator).settings_request();
    child_state.write_json(&settings);
    Ok(())
}

impl JsonRpcPeer for ClaudeStreamJsonPeer {
    fn start(&mut self, sink: PeerSink) -> std::io::Result<()> {
        self.sink = Some(sink);
        self.started = true;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, JsonRpcError> {
        if !self.started
            || self.child.terminated.load(Ordering::SeqCst)
            || self.child.exited.load(Ordering::SeqCst)
        {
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
                        "_meta": { "rewind": { "supported": true, "files": true } },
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
                self.child.opening.store(true, Ordering::SeqCst);
                let config = ClaudeSpawnConfig {
                    argv: self.argv.clone(),
                    cwd: self.cwd.clone(),
                    env: self.env.clone(),
                    home_override: self.home_override.clone(),
                };
                let child_state = Arc::clone(&self.child);
                let translator = Arc::clone(&self.translator);
                let opener = std::thread::spawn(move || {
                    if resume {
                        let home =
                            config.home_override.clone().unwrap_or_else(soprano_platform::paths::home_dir);
                        replay_claude_transcript(&sink, &session_id, &home, &child_state.terminated);
                    }
                    if child_state.terminated.load(Ordering::SeqCst) {
                        if let Some(open_id) = lock(&translator).pending_open.take() {
                            sink.send(PeerEvent::Response {
                                id: open_id,
                                result: Err(JsonRpcError::closed()),
                            });
                        }
                        child_state.exited.store(true, Ordering::SeqCst);
                        sink.send(PeerEvent::Exit { status: -1, stderr: String::new() });
                        return;
                    }
                    let spawned = if resume {
                        spawn_claude_process(
                            &config,
                            &child_state,
                            &translator,
                            &sink,
                            Some(&session_id),
                            None,
                        )
                    } else {
                        spawn_claude_process(
                            &config,
                            &child_state,
                            &translator,
                            &sink,
                            None,
                            Some(&session_id),
                        )
                    };
                    if let Err(error) = spawned {
                        lock(&translator).pending_open = None;
                        if child_state.terminated.load(Ordering::SeqCst) {
                            child_state.exited.store(true, Ordering::SeqCst);
                            sink.send(PeerEvent::Response {
                                id: acp_id,
                                result: Err(JsonRpcError::closed()),
                            });
                            sink.send(PeerEvent::Exit { status: -1, stderr: error.to_string() });
                        } else {
                            child_state.opening.store(false, Ordering::SeqCst);
                            sink.send(PeerEvent::Response {
                                id: acp_id,
                                result: Err(JsonRpcError::new(
                                    JsonRpcError::INTERNAL_ERROR,
                                    error.to_string(),
                                )),
                            });
                        }
                    }
                });
                self.threads.push(opener);
            }
            "session/prompt" => {
                let text = extract_prompt_text(&params);
                lock(&self.translator).begin_prompt(acp_id);
                // Our own id for the message, which going back to it names.
                let prompt_id = generate_uuid_v4();
                sink.send(PeerEvent::Notification {
                    method: "_session/prompt_id".into(),
                    params: json!({"promptId": prompt_id}),
                });
                let payload = json!({
                    "type": "user",
                    "uuid": prompt_id,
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
            "_session/rewind" => {
                let prompt_ids: Vec<String> = params
                    .get("promptIds")
                    .and_then(Value::as_array)
                    .map(|ids| ids.iter().filter_map(Value::non_empty_string).map(str::to_owned).collect())
                    .unwrap_or_default();
                let restore_files = params.get("restoreFiles").and_then(Value::as_bool) == Some(true);
                let request = lock(&self.translator).begin_rewind(acp_id, prompt_ids, restore_files);
                let Some(request) = request else {
                    return Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "No message to go back to."));
                };
                if !self.child.write_json(&request) {
                    lock(&self.translator).pending_rewind = None;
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
                        "permissions" if !value.is_empty() => tr.permission_mode = value.to_owned(),
                        _ => {}
                    }
                    (tr.config_options(), settings)
                };
                let is_spawned = self.child.spawned.load(Ordering::SeqCst);
                if config_id == "model" && !value.is_empty() && is_spawned {
                    let req_id = format!("{MODEL_REQUEST}{}", self.child.next_control_id());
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
                if config_id == "permissions" && !value.is_empty() && is_spawned {
                    let req_id = format!("{PERMISSION_REQUEST}{}", self.child.next_control_id());
                    self.child.write_json(&json!({
                        "type": "control_request",
                        "request_id": req_id,
                        "request": { "subtype": "set_permission_mode", "mode": value },
                    }));
                }
                if let Some(settings) = settings
                    && is_spawned
                {
                    // Applies to the next turn; the settings read back show what Claude Code
                    // made of it (a level above the configured maximum is clamped).
                    let req_id = format!("soprano-effort-{}", self.child.next_control_id());
                    self.child.write_json(&json!({
                        "type": "control_request",
                        "request_id": req_id,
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
        if method == "session/cancel" && self.child.spawned.load(Ordering::SeqCst) {
            lock(&self.translator).request_interrupt();
            let req_id = format!("soprano-cancel-{}", self.child.next_control_id());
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
        self.child.terminated.store(true, Ordering::SeqCst);
        if !self.child.opening.load(Ordering::SeqCst) || self.child.exited.load(Ordering::SeqCst) {
            self.child.exited.store(true, Ordering::SeqCst);
            return;
        }
        *lock(&self.child.stdin) = None;
        if let Some(shutdown) = lock(&self.child.shutdown).take() {
            shutdown.terminate();
        }
    }

    fn has_exited(&self) -> bool {
        !self.child.opening.load(Ordering::SeqCst) || self.child.exited.load(Ordering::SeqCst)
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
    read_lines(stdout, &child.exited, |line| {
        let Some(message) = soprano_agents::json::parse_value(line) else { return };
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
    });
}

/// Replays an existing Claude Code transcript from disk into ACP `session/update` notifications so
/// resuming a conversation in Chat UI displays its full history immediately.
fn replay_claude_transcript(sink: &PeerSink, session_id: &str, home: &Path, cancelled: &AtomicBool) {
    let source = AgentTranscriptSource {
        format: AgentTranscriptFormat::ClaudeCode,
        conversation_id: session_id.to_owned(),
        path: None,
    };
    let mut reader = source.make_reader(home);
    let Some(timeline) = reader.read_appended() else { return };
    for item in &timeline.items {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        match &item.kind {
            TimelineItemKind::Prompt(text) => {
                emit_update(
                    sink,
                    session_id,
                    json!({
                        "sessionUpdate": "user_message_chunk",
                        "messageId": item.id,
                        "_meta": {"promptId": item.id},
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
                emit_update(sink, session_id, replayed_tool_call(&item.id, call));
            }
            TimelineItemKind::Notice { .. } => {}
        }
    }
}

/// A tool call of a resumed conversation, as the live chat showed it.
fn replayed_tool_call(id: &str, call: &AgentToolCall) -> Value {
    let name = call.name.as_str();
    let summary = &call.summary;
    let kind = match name {
        "Run" | "Bash" => "execute",
        "Read" => "read",
        "Search" | "Grep" | "Glob" => "search",
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => "edit",
        "WebSearch" => "web_search",
        "Task" | "Agent" => "subagent",
        _ => "other",
    };
    let status = match call.state {
        ToolCallState::Failed => "failed",
        ToolCallState::Interrupted => "cancelled",
        ToolCallState::Running => "in_progress",
        ToolCallState::Succeeded => "completed",
    };
    let title = match (name, kind, summary.is_empty()) {
        (_, "subagent", true) => "Subagent".to_owned(),
        (_, "subagent", false) => format!("Subagent: {summary}"),
        ("Grep", _, false) => format!("Searched {summary}"),
        ("Glob", _, false) => format!("Found {summary}"),
        (_, _, true) => call.name.clone(),
        (_, _, false) => format!("{name} {summary}"),
    };
    let raw_input = match kind {
        // The decoder keeps the command as the summary when no description words it.
        "execute" => json!({"command": call.detail.as_ref().unwrap_or(summary)}),
        "web_search" => json!({"query": summary}),
        _ => call.detail.as_ref().map(|d| json!({"command": d})).unwrap_or(Value::Null),
    };
    let mut content = Vec::new();
    if kind == "edit" && !summary.is_empty() {
        let diff = call.diff.clone().unwrap_or_default();
        // A new file's diff is its lines alone, without a hunk header.
        let created = !diff.is_empty() && !diff.starts_with("@@");
        let diff = if created {
            let added = diff.lines().filter(|line| line.starts_with('+')).count();
            format!("@@ -0,0 +1,{added} @@\n{diff}")
        } else {
            diff
        };
        content.push(json!({
            "type": "unified_diff",
            "path": summary,
            "kind": if created { "create" } else { "update" },
            "diff": diff,
        }));
    }
    if let Some(output) = &call.output
        && !output.is_empty()
    {
        content.push(json!({"type": "content", "content": {"type": "text", "text": output}}));
    }
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": id,
        "kind": kind,
        "title": title,
        "status": status,
        "rawInput": raw_input,
        "content": content,
    })
}

/// A local command's output without the `<local-command-stdout>` wrapper Claude Code may
/// keep around it.
fn local_command_output(text: &str) -> String {
    let mut text = text.trim();
    for tag in ["local-command-stdout", "local-command-stderr"] {
        if let Some(inner) =
            text.strip_prefix(&format!("<{tag}>")).and_then(|t| t.strip_suffix(&format!("</{tag}>")))
        {
            text = inner.trim();
        }
    }
    text.to_owned()
}

/// ACP plan entries from `TodoWrite`'s todos.
fn claude_plan_entries(todos: &[Value]) -> Vec<Value> {
    todos
        .iter()
        .filter_map(|todo| {
            let content = todo.get("content").and_then(Value::non_empty_string)?;
            let status = todo.get("status").and_then(Value::as_str).unwrap_or("pending");
            Some(json!({"content": content, "status": status, "priority": "medium"}))
        })
        .collect()
}

/// A file tool's result (`tool_use_result`) as a `unified_diff` block: its `structuredPatch`
/// carries the file's real line numbers, and its `type` tells a new file from an overwrite.
fn claude_result_diff(result: &Value) -> Option<Value> {
    let path = result.get("filePath").and_then(Value::non_empty_string)?;
    let created = result.get("type").and_then(Value::as_str) == Some("create");
    let mut lines: Vec<String> = Vec::new();
    for hunk in result.get("structuredPatch").and_then(Value::as_array).into_iter().flatten() {
        let int = |key: &str| hunk.get(key).and_then(JsonValueExt::int).unwrap_or(0);
        lines.push(format!(
            "@@ -{},{} +{},{} @@",
            int("oldStart"),
            int("oldLines"),
            int("newStart"),
            int("newLines")
        ));
        lines.extend(
            hunk.get("lines")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|line| line.as_str().map(str::to_owned)),
        );
    }
    if lines.is_empty() {
        // A new file reports no patch, only its content.
        let content = result.get("content").and_then(Value::as_str).filter(|_| created)?;
        if !content.is_empty() {
            let body: Vec<&str> = content.strip_suffix('\n').unwrap_or(content).split('\n').collect();
            lines.push(format!("@@ -0,0 +1,{} @@", body.len()));
            lines.extend(body.into_iter().map(|line| format!("+{line}")));
        }
    }
    Some(json!({
        "type": "unified_diff",
        "path": path,
        "kind": if created { "create" } else { "update" },
        "diff": lines.join("\n"),
    }))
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
        PendingClaudeRequest::Permission { request_id, input } => {
            let allowed = result.ok().is_some_and(|v| {
                v.get("outcome")
                    .and_then(|o| o.get("optionId"))
                    .and_then(Value::as_str)
                    .is_some_and(|id| id == "allow")
            });
            // Claude Code's permission result requires the input of an allow and the reason
            // of a deny.
            let decision = if allowed {
                let input = if input.is_object() { input } else { json!({}) };
                json!({"behavior": "allow", "updatedInput": input})
            } else {
                json!({"behavior": "deny", "message": "User declined tool execution."})
            };
            json!({
                "type": "control_response",
                "response": {
                    "subtype": "success",
                    "request_id": request_id,
                    "response": decision,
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
    use soprano_agents::{FileChange, FileChangeKind, TurnItemKind};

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
        assert!(
            tr.config_options().as_array().is_some_and(|options| options.iter().all(|o| o["id"] != "effort")),
            "a model without effort levels has no chip"
        );
    }

    /// Feeds `messages` through `tr`: the turn items its updates build, the other updates by
    /// kind, and the prompt's answer.
    struct Fed {
        builder: AcpTurnBuilder,
        updates: Vec<Value>,
        session_ids: Vec<String>,
        answer: Option<Result<Value, JsonRpcError>>,
    }

    fn feed(tr: &mut ClaudeStreamTranslator, messages: &[Value]) -> Fed {
        let mut fed = Fed {
            builder: AcpTurnBuilder::new(Some("/work".into()), AcpToolStyle::Generic),
            updates: Vec::new(),
            session_ids: Vec::new(),
            answer: None,
        };
        fed.builder.add_prompt("Go", Utc::now());
        for msg in messages {
            for event in tr.handle_message(msg) {
                match event {
                    PeerEvent::Notification { method, params } if method == "session/update" => {
                        fed.session_ids.push(params["sessionId"].as_str().unwrap_or_default().to_owned());
                        fed.builder.apply(&params["update"], Utc::now());
                        fed.updates.push(params["update"].clone());
                    }
                    PeerEvent::Response { result, .. } => fed.answer = Some(result),
                    _ => {}
                }
            }
        }
        fed
    }

    fn file_changes(fed: &Fed) -> Vec<FileChange> {
        fed.builder.thread().turns[0]
            .items
            .iter()
            .filter_map(|item| match &item.kind {
                TurnItemKind::FileChange(changes) => Some(changes.clone()),
                _ => None,
            })
            .flatten()
            .collect()
    }

    #[test]
    fn stopping_a_claude_turn_ends_it_interrupted_and_keeps_the_queue() {
        // How Claude Code ends an interrupted turn: an error, whatever it says.
        let interrupted = json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "aborted"});
        let mut tr = ClaudeStreamTranslator::new("sess-stop");
        tr.begin_prompt(1);
        tr.request_interrupt();
        // A cancelled answer is what holds the queue (`AgentChatSession::finish_turn`).
        assert_eq!(
            feed(&mut tr, std::slice::from_ref(&interrupted)).answer,
            Some(Ok(json!({"stopReason": "cancelled"})))
        );

        // The next turn's failure is a failure again.
        tr.begin_prompt(2);
        assert!(matches!(feed(&mut tr, &[interrupted]).answer, Some(Err(_))));

        // An abort Claude Code reports on its own reads as a stop too.
        tr.begin_prompt(3);
        let aborted = json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "terminal_reason": "aborted_streaming"});
        assert_eq!(feed(&mut tr, &[aborted]).answer, Some(Ok(json!({"stopReason": "cancelled"}))));

        // A stop between turns does not cancel the next one.
        tr.request_interrupt();
        tr.begin_prompt(4);
        let done = json!({"type": "result", "subtype": "success", "is_error": false, "result": ""});
        assert_eq!(feed(&mut tr, &[done]).answer, Some(Ok(json!({"stopReason": "end_turn"}))));
    }

    #[test]
    fn a_claude_permission_reply_hands_back_the_input_or_says_why_not() {
        let mut tr = ClaudeStreamTranslator::new("sess-perm");
        let input = json!({"command": "rm -rf build"});
        let ask = json!({"type": "control_request", "request_id": "req-1", "request": {
            "subtype": "can_use_tool", "tool_name": "Bash", "input": input,
        }});
        let reply = |tr: &mut ClaudeStreamTranslator, option: &str| {
            let events = tr.handle_message(&ask);
            let [PeerEvent::Request { id, .. }] = events.as_slice() else { panic!("expected a request") };
            let pending = tr.pending_control_requests.remove(id.as_str().unwrap_or("")).expect("pending");
            claude_control_response(pending, Ok(json!({"outcome": {"optionId": option}})))["response"]["response"]
                .clone()
        };
        assert_eq!(reply(&mut tr, "allow"), json!({"behavior": "allow", "updatedInput": input}));
        assert_eq!(
            reply(&mut tr, "deny"),
            json!({"behavior": "deny", "message": "User declined tool execution."})
        );
    }

    fn permissions_shown(tr: &ClaudeStreamTranslator) -> Value {
        let options = tr.config_options();
        let option = options.as_array().and_then(|o| o.iter().find(|o| o["category"] == "mode"));
        option.expect("a permissions option")["currentValue"].clone()
    }

    #[test]
    fn full_access_answers_claudes_safety_checks_and_leaves_the_rest_to_the_person() {
        let mut tr = ClaudeStreamTranslator::new("sess-full");
        tr.adopt_permission_mode(FULL_ACCESS);
        let ask = |tool: &str, reason: &str| {
            json!({"type": "control_request", "request_id": "req-1", "request": {
                "subtype": "can_use_tool", "tool_name": tool, "input": {"command": "rm -f $DIR/*"},
                "decision_reason_type": reason,
            }})
        };
        assert_eq!(tr.handle_message(&ask("Bash", "safetyCheck")), []);
        assert_eq!(
            tr.outgoing.pop().expect("an answer")["response"],
            json!({"subtype": "success", "request_id": "req-1", "response": {
                "behavior": "allow", "updatedInput": {"command": "rm -f $DIR/*"},
            }})
        );
        for (tool, reason) in [("Bash", "rule"), ("Bash", "hook"), ("ExitPlanMode", "safetyCheck")] {
            assert_eq!(tr.handle_message(&ask(tool, reason)).len(), 1, "{tool} {reason}");
        }
        // Picked, but not in effect before Claude Code confirms it.
        tr.adopt_permission_mode("default");
        tr.permission_mode = FULL_ACCESS.into();
        assert_eq!(tr.handle_message(&ask("Bash", "safetyCheck")).len(), 1);
        assert!(tr.outgoing.is_empty());
    }

    #[test]
    fn the_permissions_shown_follow_claude_and_go_back_when_it_refuses_one() {
        let argv = vec!["-lic".into(), "exec 'claude' '-p' '--dangerously-skip-permissions'".into()];
        let peer = ClaudeStreamJsonPeer::new(argv, None, None);
        assert_eq!(permissions_shown(&lock(&peer.translator)), FULL_ACCESS);
        assert_eq!(permissions_shown(&ClaudeStreamTranslator::new("s")), "default");

        let mut tr = ClaudeStreamTranslator::new("sess-mode");
        tr.adopt_permission_mode(FULL_ACCESS);
        // Claude Code went into a plan by itself.
        let plan = json!({"type": "system", "subtype": "status", "permissionMode": "plan"});
        assert_eq!(tr.handle_message(&plan).len(), 1);
        assert_eq!(permissions_shown(&tr), "plan");
        assert_eq!(tr.handle_message(&plan), []);

        let reply = |subtype: &str, body: Value| {
            let mut response = json!({"subtype": subtype, "request_id": format!("{PERMISSION_REQUEST}1")});
            response["response"] = body;
            json!({"type": "control_response", "response": response})
        };
        tr.permission_mode = "acceptEdits".into();
        assert_eq!(tr.handle_message(&reply("success", json!({"mode": "acceptEdits"}))), []);
        tr.permission_mode = FULL_ACCESS.into();
        assert_eq!(tr.handle_message(&reply("error", Value::Null)).len(), 1);
        assert_eq!(permissions_shown(&tr), "acceptEdits");
    }

    #[test]
    fn updates_after_claude_starts_a_new_session_still_reach_the_chat() {
        let mut tr = ClaudeStreamTranslator::new("acp-1");
        tr.begin_prompt(1);
        let fed = feed(
            &mut tr,
            &[
                // `/clear` starts a new Claude Code session.
                json!({"type": "system", "subtype": "init", "session_id": "claude-2", "model": "claude-opus-5-5"}),
                json!({"type": "stream_event", "event": {"type": "message_start"}}),
                json!({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hello"}}}),
                json!({"type": "result", "subtype": "success", "is_error": false, "session_id": "claude-2"}),
            ],
        );
        assert_eq!(tr.claude_session_id, "claude-2");
        assert!(!fed.session_ids.is_empty());
        assert!(fed.session_ids.iter().all(|id| id == "acp-1"), "{:?}", fed.session_ids);
        assert!(
            fed.builder.thread().turns[0]
                .items
                .iter()
                .any(|i| matches!(&i.kind, TurnItemKind::AssistantMessage { text, .. } if text == "Hello"))
        );
    }

    #[test]
    fn claude_todo_writes_fill_the_plan_strip() {
        let mut tr = ClaudeStreamTranslator::new("sess-todo");
        tr.begin_prompt(1);
        let todos = json!({"todos": [
            {"content": "Read the code", "status": "completed", "activeForm": "Reading the code"},
            {"content": "Fix the bug", "status": "in_progress", "activeForm": "Fixing the bug"},
        ]});
        let fed = feed(
            &mut tr,
            &[
                // The streamed block starts without its input: no empty plan.
                json!({"type": "stream_event", "event": {"type": "content_block_start", "content_block": {"type": "tool_use", "id": "todo-1", "name": "TodoWrite", "input": {}}}}),
                json!({"type": "assistant", "message": {"content": [
                    {"type": "tool_use", "id": "todo-1", "name": "TodoWrite", "input": todos},
                    {"type": "tool_use", "id": "ask-1", "name": "AskUserQuestion", "input": {"questions": []}},
                ]}}),
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "todo-1", "content": "Todos have been modified successfully."}
                ]}}),
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "ask-1", "content": "User has answered your questions."}
                ]}}),
            ],
        );
        let plans: Vec<&Value> = fed.updates.iter().filter(|u| u["sessionUpdate"] == "plan").collect();
        assert_eq!(plans.len(), 1, "{:?}", fed.updates);
        assert_eq!(
            plans[0]["entries"],
            json!([
                {"content": "Read the code", "status": "completed", "priority": "medium"},
                {"content": "Fix the bug", "status": "in_progress", "priority": "medium"},
            ])
        );
        assert!(
            fed.updates.iter().all(|u| u["sessionUpdate"] == "plan"),
            "neither tool shows a row: {:?}",
            fed.updates
        );
        assert!(fed.builder.thread().turns[0].items.is_empty());
    }

    #[test]
    fn a_claude_edit_shows_the_files_real_line_numbers() {
        let mut tr = ClaudeStreamTranslator::new("sess-diff");
        tr.begin_prompt(1);
        let tool_use = |id: &str, name: &str, input: Value| json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": id, "name": name, "input": input}]}});
        let result = |id: &str, structured: Value| json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "ok"}]}, "tool_use_result": structured});
        let fed = feed(
            &mut tr,
            &[
                tool_use(
                    "e1",
                    "Edit",
                    json!({"file_path": "/work/big.rs", "old_string": "a", "new_string": "b"}),
                ),
                result(
                    "e1",
                    json!({"filePath": "/work/big.rs", "structuredPatch": [
                        {"oldStart": 810, "oldLines": 3, "newStart": 810, "newLines": 3, "lines": [" x", "-a", "+b", " y"]}
                    ]}),
                ),
                tool_use("w1", "Write", json!({"file_path": "/work/over.rs", "content": "new\n"})),
                result(
                    "w1",
                    json!({"type": "update", "filePath": "/work/over.rs", "content": "new\n", "structuredPatch": [
                        {"oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1, "lines": ["-old", "+new"]}
                    ]}),
                ),
                tool_use("w2", "Write", json!({"file_path": "/work/fresh.rs", "content": "one\ntwo\n"})),
                result(
                    "w2",
                    json!({"type": "create", "filePath": "/work/fresh.rs", "content": "one\ntwo\n", "structuredPatch": []}),
                ),
                tool_use("m1", "MultiEdit", json!({"file_path": "/work/multi.rs", "edits": []})),
                tool_use(
                    "n1",
                    "NotebookEdit",
                    json!({"notebook_path": "/work/book.ipynb", "new_source": "x"}),
                ),
                result("n1", json!({"notebook_path": "/work/book.ipynb"})),
            ],
        );
        let changes = file_changes(&fed);
        let summary: Vec<(&str, FileChangeKind, Option<&str>)> =
            changes.iter().map(|c| (c.path.as_str(), c.kind, c.diff.as_deref())).collect();
        assert_eq!(
            summary,
            [
                ("big.rs", FileChangeKind::Update, Some("@@ -810,3 +810,3 @@\n x\n-a\n+b\n y")),
                ("over.rs", FileChangeKind::Update, Some("@@ -1,1 +1,1 @@\n-old\n+new")),
                ("fresh.rs", FileChangeKind::Add, Some("@@ -0,0 +1,2 @@\n+one\n+two")),
                ("multi.rs", FileChangeKind::Update, None),
                ("book.ipynb", FileChangeKind::Update, None),
            ]
        );
    }

    #[test]
    fn a_resumed_claude_conversation_keeps_its_edited_files_and_commands() {
        let call = |name: &str, summary: &str, detail: Option<&str>, diff: Option<&str>| AgentToolCall {
            detail: detail.map(str::to_owned),
            diff: diff.map(str::to_owned),
            state: ToolCallState::Succeeded,
            ..AgentToolCall::new(name, summary)
        };
        let calls = [
            call("Edit", "src/a.rs", None, Some("@@ -3,2 +3,2 @@\n x\n-old\n+new")),
            call("Write", "notes.txt", None, Some("+one\n+two")),
            call("MultiEdit", "src/b.rs", None, None),
            call("Bash", "ls -la", None, None),
            call("Bash", "List the files", Some("ls -la"), None),
            call("Grep", "foo in src", None, None),
        ];
        let mut builder = AcpTurnBuilder::new(Some("/work".into()), AcpToolStyle::Generic);
        builder.add_prompt("Go", Utc::now());
        for (index, call) in calls.iter().enumerate() {
            builder.apply(&replayed_tool_call(&format!("t{index}"), call), Utc::now());
        }
        let items = &builder.thread().turns[0].items;
        let change = |index: usize| match &items[index].kind {
            TurnItemKind::FileChange(changes) => {
                changes.iter().map(|c| (c.path.clone(), c.kind, c.diff.clone())).collect::<Vec<_>>()
            }
            other => panic!("expected a file change: {other:?}"),
        };
        assert_eq!(
            change(0),
            [("src/a.rs".into(), FileChangeKind::Update, Some("@@ -3,2 +3,2 @@\n x\n-old\n+new".into()))]
        );
        assert_eq!(
            change(1),
            [("notes.txt".into(), FileChangeKind::Add, Some("@@ -0,0 +1,2 @@\n+one\n+two".into()))]
        );
        assert_eq!(change(2), [("src/b.rs".into(), FileChangeKind::Update, None)]);
        for index in [3, 4] {
            let TurnItemKind::Command(command) = &items[index].kind else { panic!("expected a command") };
            assert_eq!(command.command, "ls -la");
        }
        let TurnItemKind::ToolCall(search) = &items[5].kind else { panic!("expected a search") };
        assert_eq!(search.title, "Searched foo in src");
    }

    #[test]
    fn a_claude_local_command_shows_its_output_as_the_reply() {
        let mut tr = ClaudeStreamTranslator::new("sess-local");
        tr.begin_prompt(1);
        let fed = feed(
            &mut tr,
            &[json!({"type": "result", "subtype": "success", "is_error": false, "num_turns": 0,
                "result": "<local-command-stdout>Total cost: $0.0123</local-command-stdout>"})],
        );
        assert_eq!(fed.answer, Some(Ok(json!({"stopReason": "end_turn"}))));
        let replies: Vec<&str> = fed.builder.thread().turns[0]
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                TurnItemKind::AssistantMessage { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(replies, ["Total cost: $0.0123"]);

        // A turn that replied is not repeated by its result.
        tr.begin_prompt(2);
        let fed = feed(
            &mut tr,
            &[
                json!({"type": "assistant", "message": {"content": [{"type": "text", "text": "Done."}]}}),
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done."}),
            ],
        );
        let messages = fed.updates.iter().filter(|u| u["sessionUpdate"] == "agent_message_chunk").count();
        assert_eq!(messages, 1);
    }

    fn control_reply(request: &Value, body: Value) -> Value {
        json!({"type": "control_response", "response": {
            "subtype": "success", "request_id": request["request_id"], "response": body,
        }})
    }

    #[test]
    fn claude_goes_back_one_message_at_a_time_after_restoring_the_files() {
        let mut tr = ClaudeStreamTranslator::new("sess-1");
        let first = tr.begin_rewind(7, vec!["c".into(), "b".into(), "a".into()], true).expect("request");
        assert_eq!(first["request"], json!({"subtype": "rewind_files", "user_message_id": "a"}));

        let mut request = first;
        let mut body = json!({"canRewind": true});
        // "b" is a message Claude Code does not count; the ones before it are still reached.
        let replies = [
            json!({"rewound": true}),
            json!({"rewound": false, "reason": "target_not_found"}),
            json!({"rewound": true}),
        ];
        for (id, reply) in ["c", "b", "a"].into_iter().zip(replies) {
            assert_eq!(tr.handle_message(&control_reply(&request, body)), []);
            request = tr.outgoing.remove(0);
            assert_eq!(
                request["request"],
                json!({"subtype": "rewind_conversation", "target_message_uuid": id})
            );
            body = reply;
        }
        assert_eq!(
            tr.handle_message(&control_reply(&request, body)),
            [PeerEvent::Response {
                id: 7,
                result: Ok(json!({"rewoundTo": "a", "filesRestored": true, "error": null}))
            }]
        );
    }

    #[test]
    fn claude_keeps_the_messages_when_the_files_cannot_be_restored() {
        let mut tr = ClaudeStreamTranslator::new("sess-1");
        let request = tr.begin_rewind(7, vec!["a".into()], true).expect("request");
        let refusal = json!({"type": "control_response", "response": {
            "subtype": "error", "request_id": request["request_id"],
            "error": "No file checkpoint found for this message.",
        }});
        let events = tr.handle_message(&refusal);
        assert_eq!(
            events,
            [PeerEvent::Response {
                id: 7,
                result: Ok(json!({
                    "rewoundTo": null, "filesRestored": false,
                    "error": "No file checkpoint found for this message.",
                }))
            }]
        );
        assert!(tr.outgoing.is_empty());
    }

    /// The events a turn ends with that shows `messages`.
    fn claude_turn(messages: &[Value]) -> Vec<PeerEvent> {
        let mut tr = ClaudeStreamTranslator::new("sess-1");
        tr.begin_prompt(42);
        messages.iter().flat_map(|message| tr.handle_message(message)).collect()
    }

    fn limit_of(events: &[PeerEvent]) -> Option<Value> {
        events.iter().find_map(|event| match event {
            PeerEvent::Notification { method, params } if method == "_session/usage_limit" => {
                Some(params["resetsAt"].clone())
            }
            _ => None,
        })
    }

    #[test]
    fn a_used_up_claude_window_ends_the_turn_as_a_usage_limit_with_its_reset() {
        let info = |status: &str, extra: Value| {
            let mut info =
                json!({"status": status, "rateLimitType": "five_hour", "resetsAt": 4_000_000_000_i64});
            for (key, value) in extra.as_object().expect("object") {
                info[key] = value.clone();
            }
            json!({"type": "rate_limit_event", "rate_limit_info": info})
        };
        let refusal = json!({"type": "assistant", "error": "rate_limit", "message": {"content": [
            {"type": "text", "text": "You've hit your limit"}
        ]}});
        let failed = json!({"type": "result", "subtype": "success", "is_error": true, "result": "You've hit your limit"});

        let events = claude_turn(&[info("rejected", json!({})), refusal.clone(), failed.clone()]);
        assert_eq!(limit_of(&events), Some(json!(4_000_000_000_i64)));
        assert_eq!(events.len(), 2, "the refusal is the error, not a reply as well: {events:?}");
        assert!(
            matches!(&events[1], PeerEvent::Response { id: 42, result: Err(error) } if error.message == "You've hit your limit")
        );

        // Paid usage goes on past the window, and an API that is briefly busy names none.
        for allowed in [
            info("allowed_warning", json!({})),
            info("rejected", json!({"isUsingOverage": true})),
            json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected"}}),
        ] {
            assert_eq!(limit_of(&claude_turn(&[allowed, failed.clone()])), None);
        }
        // A turn that finished all the same was not stopped by it.
        let done = json!({"type": "result", "subtype": "success", "is_error": false, "result": "Done"});
        assert_eq!(limit_of(&claude_turn(&[info("rejected", json!({})), done])), None);
    }

    #[test]
    fn claude_session_load_replays_transcript_and_reports_spawn_error_asynchronously_in_order() {
        let root = std::env::temp_dir().join(format!(
            "soprano-claude-async-{}-{}",
            std::process::id(),
            generate_uuid_v4()
        ));
        let proj = root.join(".claude/projects/-work");
        std::fs::create_dir_all(&proj).expect("mkdir");
        let session_id = "async-replay-session";
        let transcript = proj.join(format!("{session_id}.jsonl"));
        std::fs::write(
            &transcript,
            concat!(
                r#"{"type":"user","uuid":"u1","sessionId":"async-replay-session","message":{"role":"user","content":"Hello async"}}"#,
                "\n",
                r#"{"type":"assistant","uuid":"a1","sessionId":"async-replay-session","message":{"role":"assistant","content":[{"type":"text","text":"Hi back"}]}}"#,
                "\n",
            ),
        )
        .expect("write transcript");

        let mut peer =
            ClaudeStreamJsonPeer::new(vec!["/nonexistent-soprano-claude-binary-for-test".into()], None, None);
        peer.home_override = Some(root.clone());
        let (tx, rx) = mpsc::channel();
        peer.start(PeerSink::new(1, tx)).expect("start");
        let req_id = peer.request("session/load", json!({"sessionId": session_id})).expect("request");

        let mut updates = Vec::new();
        let mut response = None;
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while Instant::now() < deadline && response.is_none() {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok((_, PeerEvent::Notification { method, params })) if method == "session/update" => {
                    assert!(response.is_none(), "replayed updates must arrive before the load response");
                    updates.push(params["update"]["sessionUpdate"].as_str().unwrap_or("").to_owned());
                }
                Ok((_, PeerEvent::Response { id, result })) if id == req_id => {
                    response = Some(result);
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }

        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(updates, ["user_message_chunk", "agent_message_chunk"]);
        assert!(matches!(response, Some(Err(_))), "expected spawn error response, got {response:?}");
        assert!(peer.has_exited());
    }

    #[test]
    fn claude_initialize_populates_slash_commands_with_descriptions_and_hints_before_first_prompt() {
        let mut tr = ClaudeStreamTranslator::new("sess-init");
        tr.pending_open = Some(1);

        let init_events = tr.handle_message(&json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": "soprano-initialize-1",
                "response": {
                    "models": [{"value": "default", "displayName": "Default (recommended)"}],
                    "commands": [
                        {
                            "name": "compact",
                            "description": "Long description",
                            "menuDescription": "Free up context",
                            "argumentHint": "<instructions>"
                        },
                        {
                            "name": "/swarm",
                            "description": "Run parallel subagent waves",
                            "argumentHint": ""
                        },
                        {
                            "name": "swarm",
                            "description": "Duplicate ignored"
                        }
                    ]
                }
            }
        }));

        let commands_from = |events: &[PeerEvent]| -> Option<Vec<Value>> {
            events.iter().find_map(|event| match event {
                PeerEvent::Notification { method, params }
                    if method == "session/update"
                        && params.pointer("/update/sessionUpdate").and_then(Value::as_str)
                            == Some("available_commands_update") =>
                {
                    params.pointer("/update/availableCommands").and_then(Value::as_array).cloned()
                }
                _ => None,
            })
        };

        assert_eq!(
            commands_from(&init_events),
            Some(vec![
                json!({"name": "compact", "description": "Free up context", "input": {"hint": "<instructions>"}}),
                json!({"name": "swarm", "description": "Run parallel subagent waves"}),
            ])
        );

        // A later `system/init` with bare `slash_commands` keeps rich metadata and only appends extras.
        let system_events = tr.handle_message(&json!({
            "type": "system",
            "subtype": "init",
            "session_id": "sess-init",
            "slash_commands": ["/compact", "/swarm", "/mcp-extra"]
        }));
        assert_eq!(
            commands_from(&system_events),
            Some(vec![
                json!({"name": "compact", "description": "Free up context", "input": {"hint": "<instructions>"}}),
                json!({"name": "swarm", "description": "Run parallel subagent waves"}),
                json!({"name": "mcp-extra"}),
            ])
        );

        // Repeating `system/init` with no new commands emits no redundant update.
        let repeat_events = tr.handle_message(&json!({
            "type": "system",
            "subtype": "init",
            "session_id": "sess-init",
            "slash_commands": ["/compact", "/swarm"]
        }));
        assert_eq!(commands_from(&repeat_events), None);
    }
}
