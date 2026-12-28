//! Folding an ACP session's `session/update`s into the chat's turns (`ACPTurnBuilder.swift`).

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

fn new_history_revision() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

use serde_json::Value;
use soprano_agents::{
    ApprovalDecision, ApprovalRequest, ChatThread, Date, FileChange, FileChangeKind, JsonValueExt, ToolCall,
    ToolCategory, Turn, TurnCommand, TurnItem, TurnItemKind, TurnItemStatus, TurnStatus, UserInputRequest,
    UserMessage, omp_edit_changes,
};

/// How a chat tab reads an agent's tool calls. omp's ACP mode sends its own tool names,
/// arguments and results, which say what each call is; any other agent is read from the
/// protocol's generic kind, title and content.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AcpToolStyle {
    Omp,
    Generic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkKind {
    Prompt,
    Reply,
    Thinking,
}

/// Upper bound on stored command output bytes per item (keeps the newest tail).
const MAX_COMMAND_OUTPUT_BYTES: usize = 128 * 1024;
/// Upper bound on stored tool output bytes per item (keeps the leading head).
const MAX_TOOL_OUTPUT_BYTES: usize = 128 * 1024;
/// Upper bound on stored unified diff bytes per file change (keeps the leading hunks/lines).
const MAX_FILE_DIFF_BYTES: usize = 128 * 1024;

/// What a tool call said about itself so far: the call carries the name and arguments, updates
/// carry the output.
#[derive(Clone, Debug, Default, PartialEq)]
struct Tool {
    name: Option<String>,
    kind: Option<String>,
    title: Option<String>,
    args: Value,
    /// Cached pretty-printed `input_text(&args)`, invalidated only when `rawInput` changes.
    formatted_input: Option<Option<String>>,
    raw_output: Option<Value>,
    content: Vec<Value>,
}

impl Tool {
    fn formatted_input(&mut self) -> Option<String> {
        if let Some(cached) = &self.formatted_input {
            return cached.clone();
        }
        let formatted = input_text(&self.args);
        self.formatted_input = Some(formatted.clone());
        formatted
    }
}

#[derive(Clone, Debug, PartialEq)]
struct OpenChunk {
    kind: ChunkKind,
    key: Option<String>,
    item_id: String,
}

/// Folds an Agent Client Protocol session's `session/update` notifications into the chat's
/// turns ([`ChatThread`]): each prompt starts a turn; streamed reply and thinking chunks join
/// per message into its items, tool calls update their item in place, approvals and questions
/// are recorded where they happened. Agents echo a prompt only while `session/load` replays
/// history: a replayed user message starts a turn, and replayed turns carry no times.
#[derive(Clone, Debug)]
pub struct AcpTurnBuilder {
    pub cwd: Option<String>,
    pub tool_style: AcpToolStyle,
    is_replaying: bool,
    thread: ChatThread,
    history_revision: u64,
    tools: HashMap<String, Tool>,
    /// The streamed item the next chunk of the same kind and message continues.
    open_chunk: Option<OpenChunk>,
    next_local_id: u64,
    /// The agent's own id of the prompt that started a turn, by turn id: where the agent can
    /// take the conversation back to.
    prompt_ids: HashMap<String, String>,
}

impl PartialEq for AcpTurnBuilder {
    fn eq(&self, other: &Self) -> bool {
        self.thread == other.thread && self.is_replaying == other.is_replaying
    }
}

impl AcpTurnBuilder {
    pub fn new(cwd: Option<String>, tool_style: AcpToolStyle) -> Self {
        Self {
            cwd,
            tool_style,
            is_replaying: false,
            thread: ChatThread::default(),
            history_revision: new_history_revision(),
            tools: HashMap::new(),
            open_chunk: None,
            next_local_id: 1,
            prompt_ids: HashMap::new(),
        }
    }

    pub fn thread(&self) -> &ChatThread {
        &self.thread
    }

    /// Identifies the immutable prefix before the last turn. Appending turns is
    /// safe for an incremental reader that always rebuilds its former last turn.
    /// Edits farther back, including late tool updates, invalidate that prefix.
    pub fn history_revision(&self) -> u64 {
        self.history_revision
    }

    pub fn is_replaying(&self) -> bool {
        self.is_replaying
    }

    /// Set while `session/load` replays history. Clearing it ends the last replayed turn.
    pub fn set_replaying(&mut self, replaying: bool) {
        let was = self.is_replaying;
        self.is_replaying = replaying;
        if was && !replaying {
            self.end_replayed_turn();
        }
    }

    // MARK: - Turns

    /// A prompt this chat sent: starts a turn.
    pub fn add_prompt(&mut self, text: &str, date: Date) {
        self.close_chunk(Some(date));
        let id = self.local_id("turn");
        let message_id = self.local_id("message");
        let mut turn = Turn::new(id, UserMessage::new(message_id, text, Some(date)));
        turn.started_at = Some(date);
        self.thread.turns.push(turn);
    }

    /// The agent named the prompt of the newest turn.
    pub fn set_prompt_id(&mut self, prompt_id: &str) {
        if let Some(turn) = self.thread.turns.last() {
            self.prompt_ids.insert(turn.id.clone(), prompt_id.to_owned());
        }
    }

    /// The agent's id of the prompt that started `turn_id`.
    pub fn prompt_id(&self, turn_id: &str) -> Option<&str> {
        self.prompt_ids.get(turn_id).map(String::as_str)
    }

    /// Drops `turn_id` and every turn after it, returning them oldest first.
    pub fn rewind_to(&mut self, turn_id: &str) -> Vec<Turn> {
        let Some(index) = self.thread.turns.iter().position(|turn| turn.id == turn_id) else {
            return Vec::new();
        };
        self.history_revision = new_history_revision();
        self.open_chunk = None;
        let removed = self.thread.turns.split_off(index);
        for turn in &removed {
            self.prompt_ids.remove(&turn.id);
            for item in &turn.items {
                self.tools.remove(&item.id);
            }
        }
        removed
    }

    /// A message steered into the running turn; a new turn when none runs. Returns the steer's
    /// id, for [`Self::remove_steer`].
    pub fn add_steer(&mut self, text: &str, date: Date) -> Option<String> {
        let Some(index) = self.active_turn_index() else {
            self.add_prompt(text, date);
            return None;
        };
        self.close_chunk(Some(date));
        let id = self.local_id("steer");
        self.thread.turns[index].steers.push(UserMessage::new(id.clone(), text, Some(date)));
        Some(id)
    }

    /// Takes back a steer the agent did not take into its turn.
    pub fn remove_steer(&mut self, id: &str) {
        self.history_revision = new_history_revision();
        for turn in &mut self.thread.turns {
            turn.steers.retain(|steer| steer.id != id);
        }
    }

    /// Stop was pressed: the turn says "Stopping…" until it ends.
    pub fn mark_stop_requested(&mut self, date: Date) {
        if let Some(index) = self.active_turn_index() {
            self.thread.turns[index].stop_requested_at = Some(date);
        }
    }

    /// Ends the running turn: what was still streaming is complete, tool calls still running
    /// were cut short, and a turn that did not end normally says why (`failure`, or the stop
    /// reason).
    pub fn finish_turn(&mut self, stop_reason: Option<&str>, failure: Option<&str>, date: Date) {
        self.close_chunk(Some(date));
        let Some(index) = self.active_turn_index() else { return };
        let turn = &mut self.thread.turns[index];
        for item in &mut turn.items {
            if item.status.is_active() {
                item.status = TurnItemStatus::Interrupted;
                item.completed_at = Some(date);
            }
            self.tools.remove(&item.id);
        }
        let reason = match stop_reason {
            Some("max_tokens") => Some("The reply reached the model's output limit."),
            Some("max_turn_requests") => Some("The turn reached its request limit."),
            Some("refusal") => Some("The model refused to continue."),
            _ => None,
        };
        if let Some(message) = failure.or(reason) {
            turn.status = TurnStatus::Failed;
            turn.failure_message = Some(message.to_owned());
        } else {
            turn.status = if stop_reason == Some("cancelled") {
                TurnStatus::Interrupted
            } else {
                TurnStatus::Completed
            };
        }
        turn.completed_at = Some(date);
        turn.stop_requested_at = None;
        mark_answer(turn);
    }

    /// A notice or error: in the running turn, else the last one, else before the first.
    /// Returns its id, for [`Self::replace_notice`] and [`Self::remove_item`].
    pub fn add_notice(&mut self, text: &str, is_error: bool, date: Option<Date>) -> String {
        self.close_chunk(date);
        let id = self.local_id("notice");
        let item = TurnItem {
            id: id.clone(),
            kind: notice_kind(text, is_error),
            status: TurnItemStatus::Completed,
            started_at: date,
            completed_at: date,
        };
        match self.thread.turns.last_mut() {
            Some(turn) => turn.items.push(item),
            None => self.thread.preamble.push(item),
        }
        id
    }

    /// Rewrites a notice where it stands: a progress notice that now says how it ended.
    pub fn replace_notice(&mut self, id: &str, text: &str, is_error: bool, date: Option<Date>) {
        self.history_revision = new_history_revision();
        let thread = &mut self.thread;
        let mut items = thread.preamble.iter_mut().chain(thread.turns.iter_mut().flat_map(|t| &mut t.items));
        if let Some(item) = items.find(|i| i.id == id) {
            item.kind = notice_kind(text, is_error);
            item.completed_at = date.or(item.completed_at);
        }
    }

    /// Takes an item out of the conversation: a progress notice for something that did not
    /// happen after all.
    pub fn remove_item(&mut self, id: &str) {
        self.history_revision = new_history_revision();
        self.thread.preamble.retain(|i| i.id != id);
        for turn in &mut self.thread.turns {
            turn.items.retain(|i| i.id != id);
        }
    }

    // MARK: - Approvals and questions

    pub fn add_approval(&mut self, request: ApprovalRequest, date: Date) {
        self.close_chunk(Some(date));
        let item = TurnItem {
            id: request.id.clone(),
            kind: TurnItemKind::Approval(request),
            status: TurnItemStatus::Pending,
            started_at: Some(date),
            completed_at: None,
        };
        self.append_to_active_turn(item, Some(date));
    }

    pub fn resolve_approval(&mut self, id: &str, decision: ApprovalDecision, date: Date) {
        self.update_item(id, |item| {
            let TurnItemKind::Approval(request) = &mut item.kind else { return };
            request.decision = Some(decision);
            item.status = if matches!(decision, ApprovalDecision::Decline | ApprovalDecision::Cancel) {
                TurnItemStatus::Declined
            } else {
                TurnItemStatus::Completed
            };
            item.completed_at = Some(date);
        });
    }

    pub fn add_user_input(&mut self, request: UserInputRequest, date: Date) {
        self.close_chunk(Some(date));
        let item = TurnItem {
            id: request.id.clone(),
            kind: TurnItemKind::UserInput(request),
            status: TurnItemStatus::Pending,
            started_at: Some(date),
            completed_at: None,
        };
        self.append_to_active_turn(item, Some(date));
    }

    /// Records the answers, or a dismissal when `answers` is `None`.
    pub fn resolve_user_input(
        &mut self,
        id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
        date: Date,
    ) {
        self.update_item(id, |item| {
            let TurnItemKind::UserInput(request) = &mut item.kind else { return };
            request.dismissed = answers.is_none();
            item.status =
                if answers.is_none() { TurnItemStatus::Declined } else { TurnItemStatus::Completed };
            request.answers = answers;
            item.completed_at = Some(date);
        });
    }

    // MARK: - Updates

    /// Applies one `update` object. False when it changes nothing visible.
    pub fn apply(&mut self, update: &Value, date: Date) -> bool {
        let timestamp = if self.is_replaying { None } else { Some(date) };
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("user_message_chunk") => self.append_chunk(ChunkKind::Prompt, update, timestamp),
            Some("agent_message_chunk") => self.append_chunk(ChunkKind::Reply, update, timestamp),
            Some("agent_thought_chunk") => self.append_chunk(ChunkKind::Thinking, update, timestamp),
            Some("tool_call") => self.start_tool(update, timestamp),
            Some("tool_call_update") => self.update_tool(update, timestamp),
            _ => false,
        }
    }

    // MARK: - Messages

    fn append_chunk(&mut self, kind: ChunkKind, update: &Value, date: Option<Date>) -> bool {
        let text = text_of(update.get("content"));
        if text.is_empty() {
            return false;
        }
        let key = update.get("messageId").and_then(Value::as_str).map(str::to_owned);

        if kind == ChunkKind::Prompt {
            let prompt_id = update.pointer("/_meta/promptId").and_then(Value::as_str);
            return self.append_user_chunk(&text, key, prompt_id, date);
        }
        if let Some(open) = self.open_chunk.clone()
            && open.kind == kind
            && open.key == key
            && self.append_text(&text, &open.item_id)
        {
            return true;
        }
        self.close_chunk(date);
        let id = self.local_id(if kind == ChunkKind::Reply { "reply" } else { "thinking" });
        let item_kind = if kind == ChunkKind::Reply {
            TurnItemKind::AssistantMessage { text, is_final: false }
        } else {
            TurnItemKind::Reasoning { text }
        };
        let item = TurnItem {
            id: id.clone(),
            kind: item_kind,
            status: TurnItemStatus::Running,
            started_at: date,
            completed_at: None,
        };
        self.append_to_active_turn(item, date);
        self.open_chunk = Some(OpenChunk { kind, key, item_id: id });
        true
    }

    /// A user message the agent sent: replayed history, or a message the agent itself added
    /// while working.
    fn append_user_chunk(
        &mut self,
        text: &str,
        key: Option<String>,
        prompt_id: Option<&str>,
        date: Option<Date>,
    ) -> bool {
        if let Some(open) = &self.open_chunk
            && open.kind == ChunkKind::Prompt
            && open.key == key
            && let Some(last) = self.thread.turns.last_mut()
        {
            if last.user_message.id == open.item_id {
                last.user_message.text.push_str(text);
                return true;
            }
            if let Some(steer) = last.steers.iter_mut().rev().find(|s| s.id == open.item_id) {
                steer.text.push_str(text);
                return true;
            }
        }
        self.close_chunk(date);
        let id = self.local_id("message");
        match self.active_turn_index().filter(|_| !self.is_replaying) {
            Some(index) => self.thread.turns[index].steers.push(UserMessage::new(id.clone(), text, date)),
            None => {
                self.end_replayed_turn();
                let turn_id = self.local_id("turn");
                let mut turn = Turn::new(turn_id, UserMessage::new(id.clone(), text, date));
                turn.started_at = date;
                self.thread.turns.push(turn);
                if let Some(prompt_id) = prompt_id {
                    self.set_prompt_id(prompt_id);
                }
            }
        }
        self.open_chunk = Some(OpenChunk { kind: ChunkKind::Prompt, key, item_id: id });
        true
    }

    fn append_text(&mut self, text: &str, id: &str) -> bool {
        let mut appended = false;
        self.update_item(id, |item| match &mut item.kind {
            TurnItemKind::AssistantMessage { text: existing, .. }
            | TurnItemKind::Reasoning { text: existing } => {
                existing.push_str(text);
                appended = true;
            }
            _ => {}
        });
        appended
    }

    /// The streamed message or thought is complete once anything else arrives.
    fn close_chunk(&mut self, date: Option<Date>) {
        let Some(open) = self.open_chunk.take() else { return };
        if open.kind == ChunkKind::Prompt {
            return;
        }
        self.update_item(&open.item_id, |item| {
            if item.status.is_active() {
                item.status = TurnItemStatus::Completed;
                item.completed_at = date;
            }
        });
    }

    // MARK: - Tool calls

    /// A stopped peer cannot send more updates. The visible tool results live
    /// in the thread independently of the raw protocol payloads.
    pub(crate) fn release_tool_payloads(&mut self) {
        self.tools = HashMap::new();
    }

    /// Number of active tool entries still holding raw protocol payloads.
    #[cfg(test)]
    pub(crate) fn retained_tool_count(&self) -> usize {
        self.tools.len()
    }

    /// A generic command's plain text already lives in its turn. Restore the
    /// block only for a later metadata-only update that needs the old output.
    /// Completed tools are evicted from `self.tools` to bound memory; if a late
    /// `tool_call_update` arrives for one, reconstruct a minimal `Tool` from the
    /// stored `TurnItem` so metadata or output changes still apply.
    fn take_tool(&mut self, id: &str, update: &Value) -> Option<Tool> {
        if let Some(mut tool) = self.tools.remove(id) {
            if self.tool_style == AcpToolStyle::Generic
                && tool.kind.as_deref() == Some("execute")
                && tool.content.is_empty()
                && !update.get("content").is_some_and(Value::is_array)
                && let Some(TurnItemKind::Command(command)) = self.item(id).map(|item| &item.kind)
                && !command.output.is_empty()
            {
                tool.content.push(serde_json::json!({
                    "type": "content", "content": {"type": "text", "text": command.output}
                }));
            }
            return Some(tool);
        }
        let item = self.item(id)?;
        let has_new_content = update.get("content").is_some_and(Value::is_array);
        let has_new_raw_output = update.get("rawOutput").is_some();
        let tool = match &item.kind {
            TurnItemKind::Command(command) => {
                let mut content = Vec::new();
                if self.tool_style == AcpToolStyle::Generic && !has_new_content && !command.output.is_empty()
                {
                    content.push(serde_json::json!({
                        "type": "content", "content": {"type": "text", "text": command.output}
                    }));
                }
                let raw_output = if has_new_raw_output {
                    None
                } else if self.tool_style == AcpToolStyle::Omp {
                    let mut map = serde_json::Map::new();
                    if !command.output.is_empty() {
                        map.insert("content".into(), Value::String(command.output.clone()));
                    }
                    if let Some(exit_code) = command.exit_code {
                        map.insert("details".into(), serde_json::json!({"exitCode": exit_code}));
                    }
                    (!map.is_empty()).then_some(Value::Object(map))
                } else {
                    command.exit_code.map(|exit_code| serde_json::json!({"exitCode": exit_code}))
                };
                Tool {
                    name: (self.tool_style == AcpToolStyle::Omp).then(|| "bash".to_owned()),
                    kind: Some("execute".to_owned()),
                    title: Some(command.command.clone()),
                    args: Value::Null,
                    formatted_input: Some(None),
                    raw_output,
                    content,
                }
            }
            TurnItemKind::ToolCall(call) => {
                let kind = match call.category {
                    ToolCategory::Read => "read",
                    ToolCategory::Search => "search",
                    ToolCategory::Subagent => "subagent",
                    ToolCategory::Other => call.name.as_str(),
                };
                let mut content = Vec::new();
                if self.tool_style == AcpToolStyle::Generic
                    && !has_new_content
                    && let Some(output) = &call.output
                    && !output.is_empty()
                {
                    content.push(serde_json::json!({
                        "type": "content", "content": {"type": "text", "text": output}
                    }));
                }
                let raw_output = if self.tool_style == AcpToolStyle::Omp && !has_new_raw_output {
                    call.output.as_ref().map(|o| serde_json::json!({"content": o}))
                } else {
                    None
                };
                Tool {
                    name: Some(call.name.clone()),
                    kind: Some(kind.to_owned()),
                    title: Some(call.title.clone()),
                    args: Value::Null,
                    formatted_input: Some(call.input.clone()),
                    raw_output,
                    content,
                }
            }
            TurnItemKind::WebSearch { query } => Tool {
                name: (self.tool_style == AcpToolStyle::Omp).then(|| "web_search".to_owned()),
                kind: Some("web_search".to_owned()),
                title: Some(query.clone()),
                args: Value::Null,
                formatted_input: Some(None),
                raw_output: None,
                content: Vec::new(),
            },
            TurnItemKind::FileChange(_) => Tool {
                name: (self.tool_style == AcpToolStyle::Omp).then(|| "edit".to_owned()),
                kind: Some("edit".to_owned()),
                title: None,
                args: Value::Null,
                formatted_input: Some(None),
                raw_output: None,
                content: Vec::new(),
            },
            _ => return None,
        };
        Some(tool)
    }

    fn store_tool(&mut self, id: &str, mut tool: Tool, status: TurnItemStatus) -> Option<TurnItemKind> {
        let kind = self.item_kind(&mut tool, status);
        if status.is_active() {
            if self.tool_style == AcpToolStyle::Generic
                && matches!(kind, Some(TurnItemKind::Command(_)))
                && let [block] = tool.content.as_slice()
                && block.get("type").and_then(Value::as_str) == Some("content")
                && block.pointer("/content/type").and_then(Value::as_str) == Some("text")
            {
                tool.content.clear();
            }
            self.tools.insert(id.to_owned(), tool);
        }
        kind
    }

    fn start_tool(&mut self, update: &Value, date: Option<Date>) -> bool {
        let Some(id) = update.get("toolCallId").and_then(Value::as_str).map(str::to_owned) else {
            return false;
        };
        self.close_chunk(date);
        let mut tool = self.take_tool(&id, update).unwrap_or_default();
        if let Some(name) = update.get("name").and_then(Value::as_str) {
            tool.name = Some(name.to_owned());
        }
        if let Some(kind) = update.get("kind").and_then(Value::as_str) {
            tool.kind = Some(kind.to_owned());
        }
        if let Some(title) = update.get("title").and_then(Value::non_empty_string) {
            tool.title = Some(title.to_owned());
        }
        merge_tool_payload(&mut tool, update);
        let status =
            status_of(update.get("status").and_then(Value::as_str)).unwrap_or(TurnItemStatus::Running);
        let Some(kind) = self.store_tool(&id, tool, status) else { return false };
        if self.item(&id).is_some() {
            self.update_item(&id, |item| {
                item.kind = kind;
                item.status = status;
            });
        } else {
            let item = TurnItem {
                id,
                kind,
                status,
                started_at: date,
                completed_at: if status.is_active() { None } else { date },
            };
            self.append_to_active_turn(item, date);
        }
        true
    }

    fn update_tool(&mut self, update: &Value, date: Option<Date>) -> bool {
        let Some(id) = update.get("toolCallId").and_then(Value::as_str).map(str::to_owned) else {
            return false;
        };
        let Some(current_status) = self.item(&id).map(|i| i.status) else { return false };
        let Some(mut tool) = self.take_tool(&id, update) else { return false };
        self.close_chunk(date);
        if let Some(title) = update.get("title").and_then(Value::non_empty_string) {
            tool.title = Some(title.to_owned());
        }
        merge_tool_payload(&mut tool, update);
        let status = status_of(update.get("status").and_then(Value::as_str)).unwrap_or(current_status);
        let Some(kind) = self.store_tool(&id, tool, status) else { return false };
        self.update_item(&id, |item| {
            item.kind = kind;
            item.status = status;
            if !status.is_active() {
                item.completed_at = date;
            }
        });
        true
    }

    /// The turn item a tool call reads as. `None` for calls the chat shows otherwise (omp's
    /// `ask`: its question).
    fn item_kind(&self, tool: &mut Tool, status: TurnItemStatus) -> Option<TurnItemKind> {
        if self.tool_style == AcpToolStyle::Omp
            && let Some(name) = tool.name.clone()
        {
            return self.omp_item_kind(&name, tool, status);
        }
        Some(self.generic_item_kind(tool))
    }

    /// omp's tools as Soprano Agents reads them (`OmpEventMapper.toolItem`).
    fn omp_item_kind(&self, name: &str, tool: &mut Tool, status: TurnItemStatus) -> Option<TurnItemKind> {
        let raw_output = content_text(tool.raw_output.as_ref().and_then(|o| o.get("content")));
        let path = tool.args.get("path").and_then(Value::non_empty_string).map(str::to_owned);
        Some(match name {
            "bash" => {
                let details = tool.raw_output.as_ref().and_then(|o| o.get("details"));
                let exit_code = details
                    .and_then(|d| d.get("exitCode"))
                    .and_then(JsonValueExt::int)
                    .or((status == TurnItemStatus::Completed).then_some(0));
                TurnItemKind::Command(TurnCommand::new(
                    tool.args
                        .get("command")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| tool.title.clone())
                        .unwrap_or_default(),
                    keep_output_tail(raw_output.unwrap_or_default(), MAX_COMMAND_OUTPUT_BYTES),
                    exit_code,
                ))
            }
            "write" | "edit" | "apply_patch" | "ast_edit" => {
                TurnItemKind::FileChange(self.omp_file_changes(name, tool, status))
            }
            "read" => TurnItemKind::ToolCall(ToolCall {
                name: name.to_owned(),
                category: ToolCategory::Read,
                title: format!("Read {}", self.relative(path.as_deref().unwrap_or(""))),
                input: tool.formatted_input(),
                output: raw_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
            }),
            "grep" | "glob" | "find" | "ast_grep" => {
                let pattern = ["pattern", "query", "pat"]
                    .iter()
                    .find_map(|k| tool.args.get(*k).and_then(Value::non_empty_string));
                let title = match pattern {
                    Some(pattern) => match path.as_deref() {
                        Some(path) => format!("Searched {pattern} in {}", self.relative(path)),
                        None => format!("Searched {pattern}"),
                    },
                    None => format!("Searched {}", self.relative(path.as_deref().unwrap_or("."))),
                };
                TurnItemKind::ToolCall(ToolCall {
                    name: name.to_owned(),
                    category: ToolCategory::Search,
                    title,
                    input: tool.formatted_input(),
                    output: raw_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
                })
            }
            "web_search" => TurnItemKind::WebSearch {
                query: tool
                    .args
                    .get("query")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| tool.title.clone())
                    .unwrap_or_default(),
            },
            "task" => {
                let names: Vec<&str> = tool
                    .args
                    .get("tasks")
                    .and_then(Value::as_array)
                    .map(|tasks| {
                        tasks.iter().filter_map(|t| t.get("name").and_then(Value::non_empty_string)).collect()
                    })
                    .unwrap_or_default();
                let label = tool.title.clone().or_else(|| (!names.is_empty()).then(|| names.join(", ")));
                TurnItemKind::ToolCall(ToolCall {
                    name: name.to_owned(),
                    category: ToolCategory::Subagent,
                    title: label.map_or_else(|| "Subagent".to_owned(), |l| format!("Subagent: {l}")),
                    input: tool.formatted_input(),
                    output: raw_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
                })
            }
            "todo" => TurnItemKind::ToolCall(ToolCall {
                name: name.to_owned(),
                category: ToolCategory::Other,
                title: "Updated tasks".into(),
                input: tool.formatted_input(),
                output: raw_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
            }),
            "ask" => return None,
            _ => TurnItemKind::ToolCall(ToolCall {
                name: name.to_owned(),
                category: ToolCategory::Other,
                title: tool.title.clone().unwrap_or_else(|| name.to_owned()),
                input: tool.formatted_input(),
                output: raw_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
            }),
        })
    }

    /// The files an omp edit or write touched: what its result reports, else (still running, or
    /// a write, which reports no diff) the code its arguments carry. A failed call changed
    /// nothing.
    fn omp_file_changes(&self, name: &str, tool: &Tool, status: TurnItemStatus) -> Vec<FileChange> {
        let mut changes =
            tool.raw_output.as_ref().map(|r| self.reported_changes(name, tool, r)).unwrap_or_default();
        if matches!(status, TurnItemStatus::Failed | TurnItemStatus::Declined)
            || changes.iter().any(|c| c.diff.is_some())
        {
            bound_file_changes(&mut changes);
            return changes;
        }
        let relative = |path: &str| self.relative(path);
        let mut preview = omp_edit_changes(name, &tool.args, &relative);
        let Some(first) = preview.first() else {
            bound_file_changes(&mut changes);
            return changes;
        };
        if preview.len() == 1 && changes.len() == 1 && !changes[0].path.is_empty() {
            let mut change = changes[0].clone();
            change.diff.clone_from(&first.diff);
            change.is_full_content = first.is_full_content;
            let mut one = vec![change];
            bound_file_changes(&mut one);
            return one;
        }
        bound_file_changes(&mut preview);
        preview
    }

    fn reported_changes(&self, name: &str, tool: &Tool, result: &Value) -> Vec<FileChange> {
        let details = result.get("details");
        if let Some(per_file) = details.and_then(|d| d.get("perFileResults")).and_then(Value::as_array)
            && !per_file.is_empty()
        {
            return per_file
                .iter()
                .filter_map(|file| {
                    let path = file.get("path").and_then(Value::non_empty_string)?;
                    Some(FileChange {
                        path: self.relative(path),
                        kind: change_kind(file.get("op").and_then(Value::as_str)),
                        move_path: file
                            .get("move")
                            .and_then(Value::non_empty_string)
                            .map(|m| self.relative(m)),
                        diff: file.get("diff").and_then(Value::non_empty_string).and_then(unified_diff),
                        is_full_content: None,
                    })
                })
                .collect();
        }
        let path = details
            .and_then(|d| {
                d.get("path")
                    .and_then(Value::non_empty_string)
                    .or_else(|| d.get("resolvedPath").and_then(Value::non_empty_string))
            })
            .map(str::to_owned)
            .or_else(|| argument_path(&tool.args));
        let Some(path) = path else { return Vec::new() };
        let mut kind = change_kind(details.and_then(|d| d.get("op")).and_then(Value::as_str));
        if name == "write" && details.and_then(|d| d.get("op")).is_none() {
            let text = content_text(result.get("content")).unwrap_or_default().to_lowercase();
            kind = if text.contains("created") || text.contains("new file") {
                FileChangeKind::Add
            } else {
                FileChangeKind::Update
            };
        }
        let move_path =
            details.and_then(|d| d.get("move")).and_then(Value::non_empty_string).map(|m| self.relative(m));
        vec![FileChange {
            path: self.relative(&path),
            kind: if move_path.is_none() { kind } else { FileChangeKind::Move },
            move_path,
            diff: details
                .and_then(|d| d.get("diff"))
                .and_then(Value::non_empty_string)
                .and_then(unified_diff),
            is_full_content: None,
        }]
    }

    /// Any other agent's tool call, from the protocol's kind, title and content.
    fn generic_item_kind(&self, tool: &mut Tool) -> TurnItemKind {
        let title = tool.title.clone().unwrap_or_default();
        let output = tool
            .content
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("content"))
            .map(|block| text_of(block.get("content")))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        let optional_output = (!output.is_empty()).then_some(output);
        match tool.kind.as_deref() {
            Some("execute") => {
                let exit_code =
                    tool.raw_output.as_ref().and_then(|o| o.get("exitCode")).and_then(JsonValueExt::int);
                TurnItemKind::Command(TurnCommand::new(
                    tool.args.get("command").and_then(Value::as_str).map(str::to_owned).unwrap_or(title),
                    keep_output_tail(optional_output.unwrap_or_default(), MAX_COMMAND_OUTPUT_BYTES),
                    exit_code,
                ))
            }
            Some("edit" | "delete" | "move") => {
                let mut changes = Vec::new();
                for block in &tool.content {
                    match block.get("type").and_then(Value::as_str) {
                        Some("diff") => {
                            let Some(path) = block.get("path").and_then(Value::non_empty_string) else {
                                continue;
                            };
                            let old = block.get("oldText").and_then(Value::as_str);
                            let new = block.get("newText").and_then(Value::as_str).unwrap_or("");
                            let kind = match old {
                                None => FileChangeKind::Add,
                                Some(_) if new.is_empty() => FileChangeKind::Delete,
                                Some(_) => FileChangeKind::Update,
                            };
                            changes.push(FileChange::with_diff(
                                self.relative(path),
                                kind,
                                acp_unified_diff(old.unwrap_or(""), new),
                            ));
                        }
                        Some("unified_diff") => {
                            let Some(path) = block.get("path").and_then(Value::non_empty_string) else {
                                continue;
                            };
                            let kind = change_kind(block.get("kind").and_then(Value::as_str));
                            let move_path = block
                                .get("movePath")
                                .and_then(Value::non_empty_string)
                                .map(|m| self.relative(m));
                            let diff =
                                block.get("diff").and_then(Value::non_empty_string).and_then(unified_diff);
                            changes.push(FileChange {
                                path: self.relative(path),
                                kind: if move_path.is_some() { FileChangeKind::Move } else { kind },
                                move_path,
                                diff,
                                is_full_content: None,
                            });
                        }
                        _ => {}
                    }
                }
                bound_file_changes(&mut changes);
                TurnItemKind::FileChange(changes)
            }
            Some("web_search") => TurnItemKind::WebSearch {
                query: tool.args.get("query").and_then(Value::as_str).map(str::to_owned).unwrap_or(title),
            },
            Some("read") => TurnItemKind::ToolCall(ToolCall {
                name: "read".into(),
                category: ToolCategory::Read,
                title: if title.is_empty() { "Read file".into() } else { title },
                input: None,
                output: optional_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
            }),
            Some("search") => TurnItemKind::ToolCall(ToolCall {
                name: "search".into(),
                category: ToolCategory::Search,
                title,
                input: None,
                output: optional_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
            }),
            Some("subagent") => TurnItemKind::ToolCall(ToolCall {
                name: tool.name.clone().unwrap_or_else(|| "subagent".into()),
                category: ToolCategory::Subagent,
                title: if title.is_empty() { "Subagent".into() } else { title },
                input: subagent_input(&tool.args),
                output: optional_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
            }),
            other => {
                let name = other.unwrap_or("tool").to_owned();
                let input = tool.formatted_input();
                TurnItemKind::ToolCall(ToolCall {
                    name,
                    category: ToolCategory::Other,
                    title,
                    input,
                    output: optional_output.map(|o| truncate_head(o, MAX_TOOL_OUTPUT_BYTES)),
                })
            }
        }
    }

    // MARK: - Helpers

    /// The turn new items go to: the running one; else the last; else a new turn with no
    /// message of its own (the agent started working by itself).
    fn append_to_active_turn(&mut self, item: TurnItem, date: Option<Date>) {
        if self.thread.turns.is_empty() {
            let id = self.local_id("turn");
            let message_id = self.local_id("message");
            let mut turn = Turn::new(id, UserMessage::new(message_id, "", date));
            turn.started_at = date;
            self.thread.turns.push(turn);
        }
        if let Some(turn) = self.thread.turns.last_mut() {
            turn.items.push(item);
        }
    }

    fn active_turn_index(&self) -> Option<usize> {
        let last = self.thread.turns.len().checked_sub(1)?;
        self.thread.turns[last].is_running().then_some(last)
    }

    fn item(&self, id: &str) -> Option<&TurnItem> {
        self.thread.turns.iter().rev().find_map(|turn| turn.items.iter().rev().find(|i| i.id == id))
    }

    fn update_item(&mut self, id: &str, change: impl FnOnce(&mut TurnItem)) {
        for (distance, turn) in self.thread.turns.iter_mut().rev().enumerate() {
            if let Some(item) = turn.items.iter_mut().rev().find(|i| i.id == id) {
                if distance != 0 {
                    self.history_revision = new_history_revision();
                }
                change(item);
                return;
            }
        }
    }

    /// A replayed turn has ended once the next one starts or the replay ends.
    fn end_replayed_turn(&mut self) {
        let Some(last) = self.thread.turns.last() else { return };
        if !last.is_running() || last.started_at.is_some() {
            return;
        }
        self.close_chunk(None);
        let Some(turn) = self.thread.turns.last_mut() else { return };
        for item in &mut turn.items {
            if item.status.is_active() {
                item.status = TurnItemStatus::Completed;
            }
            self.tools.remove(&item.id);
        }
        turn.status = TurnStatus::Completed;
        mark_answer(turn);
    }

    fn local_id(&mut self, prefix: &str) -> String {
        let id = format!("local-{prefix}-{}", self.next_local_id);
        self.next_local_id += 1;
        id
    }

    fn relative(&self, path: &str) -> String {
        relative_path(path, self.cwd.as_deref())
    }
}

fn merge_tool_payload(tool: &mut Tool, update: &Value) {
    if let Some(args) = update.get("rawInput")
        && tool.args != *args
    {
        tool.args = args.clone();
        tool.formatted_input = None;
    }
    if let Some(output) = update.get("rawOutput") {
        tool.raw_output = Some(output.clone());
    }
    if let Some(content) = update.get("content").and_then(Value::as_array) {
        tool.content.clone_from(content);
    }
}

fn keep_output_tail(mut output: String, max: usize) -> String {
    if output.len() <= max {
        return output;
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
    output
}

fn truncate_head(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(newline) = text[..cut].rfind('\n')
        && newline > 0
    {
        cut = newline;
    }
    text.truncate(cut);
    text
}

fn bound_file_changes(changes: &mut [FileChange]) {
    for change in changes {
        if let Some(diff) = change.diff.take() {
            change.diff = Some(truncate_head(diff, MAX_FILE_DIFF_BYTES));
        }
    }
}

/// The turn's answer: its last message, when no tool ran after it.
fn mark_answer(turn: &mut Turn) {
    for item in turn.items.iter_mut().rev() {
        match &mut item.kind {
            TurnItemKind::AssistantMessage { is_final, .. } => {
                *is_final = true;
                return;
            }
            TurnItemKind::Command(_)
            | TurnItemKind::FileChange(_)
            | TurnItemKind::ToolCall(_)
            | TurnItemKind::WebSearch { .. } => {
                return;
            }
            _ => {}
        }
    }
}

fn status_of(status: Option<&str>) -> Option<TurnItemStatus> {
    match status? {
        "pending" => Some(TurnItemStatus::Pending),
        "in_progress" => Some(TurnItemStatus::Running),
        "completed" => Some(TurnItemStatus::Completed),
        "failed" => Some(TurnItemStatus::Failed),
        // A call cut short (Claude's interrupted tools, Codex's interrupted subagent calls)
        // stops running and must not read as succeeded once a replay ends.
        "cancelled" => Some(TurnItemStatus::Interrupted),
        "declined" => Some(TurnItemStatus::Declined),
        _ => None,
    }
}

fn notice_kind(text: &str, is_error: bool) -> TurnItemKind {
    if is_error {
        TurnItemKind::Error { message: text.to_owned() }
    } else {
        TurnItemKind::Notice { text: text.to_owned() }
    }
}

fn change_kind(op: Option<&str>) -> FileChangeKind {
    match op {
        Some("create") => FileChangeKind::Add,
        Some("delete") => FileChangeKind::Delete,
        _ => FileChangeKind::Update,
    }
}

/// The text of one content block; an image only as a marker.
pub fn text_of(content: Option<&Value>) -> String {
    let Some(content) = content else { return String::new() };
    let string = |key: &str| content.get(key).and_then(Value::as_str);
    match string("type") {
        Some("text") => string("text").unwrap_or("").to_owned(),
        Some("image") => "[image]".into(),
        Some("resource_link") => {
            string("title").or_else(|| string("name")).or_else(|| string("uri")).unwrap_or("").to_owned()
        }
        Some("resource") => content
            .get("resource")
            .and_then(|r| r.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        _ => String::new(),
    }
}

/// `path` relative to `cwd` when inside it (`/tmp` and `/private/tmp` alike).
pub fn relative_path(path: &str, cwd: Option<&str>) -> String {
    let Some(cwd) = cwd.filter(|c| !c.is_empty()) else { return path.to_owned() };
    let bases = match cwd.strip_prefix("/private") {
        Some(rest) if cwd.starts_with("/private/") => vec![cwd.to_owned(), rest.to_owned()],
        _ => vec![cwd.to_owned(), format!("/private{cwd}")],
    };
    for base in bases {
        if path == base {
            return ".".into();
        }
        let prefix = if base.ends_with('/') { base } else { format!("{base}/") };
        if let Some(rest) = path.strip_prefix(&prefix) {
            return rest.to_owned();
        }
    }
    path.to_owned()
}

pub fn content_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(text) => Some(text.clone()),
        Value::Array(blocks) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect();
            (!texts.is_empty()).then(|| texts.join("\n"))
        }
        _ => None,
    }
}

/// What a subagent was asked: its agent type (`subagent_type`, `agent_type`) over its prompt.
fn subagent_input(args: &Value) -> Option<String> {
    let prompt = args.get("prompt").and_then(Value::non_empty_string);
    let agent_type = ["subagent_type", "agent_type"]
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::non_empty_string));
    match (agent_type, prompt) {
        (Some(agent), Some(prompt)) => Some(format!("Agent: {agent}\n\n{prompt}")),
        (Some(agent), None) => Some(format!("Agent: {agent}")),
        (None, Some(prompt)) => Some(prompt.to_owned()),
        (None, None) => None,
    }
}

/// Pretty-printed tool arguments as `JSONSerialization` writes them with `.prettyPrinted`,
/// `.sortedKeys` and `.withoutEscapingSlashes`: two-space indents, `"key" : value`, one array
/// element per line; integral numbers without a fraction. `None` for none.
pub fn input_text(args: &Value) -> Option<String> {
    match args {
        Value::Null => None,
        Value::Object(object) if object.is_empty() => None,
        other => {
            let mut text = String::new();
            write_pretty(other, 0, &mut text);
            Some(text)
        }
    }
}

fn write_pretty(value: &Value, depth: usize, out: &mut String) {
    let indent = |out: &mut String, depth: usize| out.push_str(&"  ".repeat(depth));
    match value {
        Value::Object(object) if object.is_empty() => out.push_str("{}"),
        Value::Array(values) if values.is_empty() => out.push_str("[]"),
        Value::Object(object) => {
            let mut keys: Vec<&String> = object.keys().collect();
            keys.sort();
            out.push_str("{\n");
            for (index, key) in keys.iter().enumerate() {
                indent(out, depth + 1);
                out.push_str(&Value::String((*key).clone()).to_string());
                out.push_str(" : ");
                write_pretty(&object[key.as_str()], depth + 1, out);
                out.push_str(if index + 1 < keys.len() { ",\n" } else { "\n" });
            }
            indent(out, depth);
            out.push('}');
        }
        Value::Array(values) => {
            out.push_str("[\n");
            for (index, element) in values.iter().enumerate() {
                indent(out, depth + 1);
                write_pretty(element, depth + 1, out);
                out.push_str(if index + 1 < values.len() { ",\n" } else { "\n" });
            }
            indent(out, depth);
            out.push(']');
        }
        // Swift hands integral doubles over as `Int`, so `2.0` reads `2`.
        Value::Number(number) => match number.as_f64() {
            Some(float) if number.is_f64() && float.fract() == 0.0 && float.abs() < 1e15 => {
                out.push_str(&(float as i64).to_string());
            }
            _ => out.push_str(&number.to_string()),
        },
        other => out.push_str(&other.to_string()),
    }
}

/// The file a write or edit call names: `path`, else the `[path#TAG]` header of a hashline
/// edit's `input`. Like Swift's `split(separator: "#", maxSplits: 1)`, empty pieces are skipped,
/// so `[#TAG]` names `TAG`.
pub fn argument_path(args: &Value) -> Option<String> {
    if let Some(path) = args.get("path").and_then(Value::non_empty_string) {
        return Some(path.to_owned());
    }
    let input = args.get("input").and_then(Value::as_str)?;
    let rest = input.strip_prefix('[')?;
    let close = rest.find(']')?;
    let header = rest[..close].trim_start_matches('#');
    let path = header.split('#').next().unwrap_or(header);
    (!path.is_empty()).then(|| path.to_owned())
}

/// omp's display diff (`-12|old`, `+12|new`, ` 12|context`, `...` between hunks) as unified
/// hunks; text already unified is kept.
pub fn unified_diff(diff: &str) -> Option<String> {
    if diff.starts_with("@@") || diff.starts_with("---") || diff.starts_with("diff ") {
        return Some(diff.to_owned());
    }
    struct Hunk {
        lines: Vec<String>,
        old_start: Option<i64>,
        new_start: Option<i64>,
        old_count: i64,
        new_count: i64,
    }
    impl Hunk {
        fn new() -> Self {
            Self { lines: Vec::new(), old_start: None, new_start: None, old_count: 0, new_count: 0 }
        }
        fn flush(&mut self, hunks: &mut Vec<String>) {
            if self.lines.is_empty() {
                return;
            }
            let old = self.old_start.or(self.new_start).unwrap_or(1);
            let new = self.new_start.or(self.old_start).unwrap_or(1);
            let header = format!(
                "@@ -{},{} +{},{} @@",
                if self.old_count == 0 { old - 1 } else { old },
                self.old_count,
                if self.new_count == 0 { new - 1 } else { new },
                self.new_count
            );
            let mut text = vec![header];
            text.append(&mut self.lines);
            hunks.push(text.join("\n"));
            *self = Self::new();
        }
    }
    let mut hunks = Vec::new();
    let mut hunk = Hunk::new();
    for line in diff.split('\n') {
        let Some(marker) = line.chars().next().filter(|m| matches!(m, '+' | '-' | ' ')) else {
            hunk.flush(&mut hunks);
            continue;
        };
        let Some(bar) = line.find('|') else {
            hunk.flush(&mut hunks);
            continue;
        };
        let number = line[1..bar].trim().parse::<i64>().ok();
        let text = &line[bar + 1..];
        match marker {
            '-' => {
                hunk.old_start = hunk.old_start.or(number);
                hunk.old_count += 1;
            }
            '+' => {
                hunk.new_start = hunk.new_start.or(number);
                hunk.new_count += 1;
            }
            _ => {
                hunk.old_start = hunk.old_start.or(number);
                hunk.new_start = hunk.new_start.or(number);
                hunk.old_count += 1;
                hunk.new_count += 1;
            }
        }
        hunk.lines.push(format!("{marker}{text}"));
    }
    hunk.flush(&mut hunks);
    (!hunks.is_empty()).then(|| hunks.join("\n"))
}

/// Lines of context [`acp_unified_diff`] keeps around the change.
pub const ACP_DIFF_CONTEXT: usize = 3;

/// A unified diff between two versions of a file's text, for agents that report an edit as old
/// and new text: one hunk around everything that changed, unchanged leading and trailing lines
/// trimmed down to [`ACP_DIFF_CONTEXT`]. `None` when nothing changed.
pub fn acp_unified_diff(old: &str, new: &str) -> Option<String> {
    if old == new {
        return None;
    }
    let old_lines = diff_lines(old);
    let new_lines = diff_lines(new);
    let mut prefix = 0;
    while prefix < old_lines.len() && prefix < new_lines.len() && old_lines[prefix] == new_lines[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < old_lines.len() - prefix
        && suffix < new_lines.len() - prefix
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let leading = prefix.min(ACP_DIFF_CONTEXT);
    let trailing = suffix.min(ACP_DIFF_CONTEXT);
    let old_start = prefix - leading;
    let old_end = old_lines.len() - suffix + trailing;
    let new_end = new_lines.len() - suffix + trailing;

    let mut result = vec![format!(
        "@@ -{},{} +{},{} @@",
        old_start + 1,
        old_end - old_start,
        old_start + 1,
        new_end - old_start
    )];
    result.extend(old_lines[old_start..prefix].iter().map(|l| format!(" {l}")));
    result.extend(old_lines[prefix..old_lines.len() - suffix].iter().map(|l| format!("-{l}")));
    result.extend(new_lines[prefix..new_lines.len() - suffix].iter().map(|l| format!("+{l}")));
    result.extend(old_lines[old_lines.len() - suffix..old_end].iter().map(|l| format!(" {l}")));
    Some(result.join("\n"))
}

fn diff_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if lines.last() == Some(&"") {
        lines.pop();
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    #[test]
    fn completed_tools_are_evicted_from_builder_and_large_outputs_are_bounded() {
        let mut builder = AcpTurnBuilder::new(Some("/repo".into()), AcpToolStyle::Omp);
        builder.add_prompt("Run big stuff", Utc::now());

        let big_cmd_output: String =
            (0..6000).map(|i| format!("line-{i:05}-xxxxxxxxxxxxxxxxxxxx\n")).collect();
        assert!(big_cmd_output.len() > MAX_COMMAND_OUTPUT_BYTES);
        builder.apply(
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "cmd-1",
                "name": "bash",
                "status": "in_progress",
                "rawInput": {"command": "cat huge.log"},
            }),
            Utc::now(),
        );
        assert_eq!(builder.retained_tool_count(), 1);
        builder.apply(
            &json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "cmd-1",
                "status": "completed",
                "rawOutput": {"content": big_cmd_output, "details": {"exitCode": 0}},
            }),
            Utc::now(),
        );
        assert_eq!(builder.retained_tool_count(), 0, "completed tool should be evicted");
        let TurnItemKind::Command(cmd) = &builder.thread().turns[0].items[0].kind else { panic!("command") };
        assert!(cmd.output.len() <= MAX_COMMAND_OUTPUT_BYTES);
        assert!(cmd.output.ends_with("line-05999-xxxxxxxxxxxxxxxxxxxx\n"));

        let big_read_output = "abcdefghij\n".repeat(20_000);
        assert!(big_read_output.len() > MAX_TOOL_OUTPUT_BYTES);
        builder.apply(
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "read-1",
                "name": "read",
                "status": "completed",
                "rawInput": {"path": "/repo/big.txt"},
                "rawOutput": {"content": big_read_output},
            }),
            Utc::now(),
        );
        assert_eq!(builder.retained_tool_count(), 0);
        let TurnItemKind::ToolCall(read) = &builder.thread().turns[0].items[1].kind else { panic!("read") };
        assert!(read.output.as_ref().expect("output").len() <= MAX_TOOL_OUTPUT_BYTES);

        let big_diff = format!("@@ -1,1 +1,20000 @@\n{}", "+added-line-0123456789\n".repeat(10_000));
        assert!(big_diff.len() > MAX_FILE_DIFF_BYTES);
        builder.apply(
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "edit-1",
                "name": "edit",
                "status": "completed",
                "rawInput": {"path": "/repo/big.rs"},
                "rawOutput": {"details": {"path": "/repo/big.rs", "diff": big_diff}},
            }),
            Utc::now(),
        );
        assert_eq!(builder.retained_tool_count(), 0);
        let TurnItemKind::FileChange(changes) = &builder.thread().turns[0].items[2].kind else {
            panic!("file change")
        };
        assert!(changes[0].diff.as_ref().expect("diff").len() <= MAX_FILE_DIFF_BYTES);
    }

    #[test]
    fn tool_formatted_input_is_cached_across_updates_and_invalidated_on_raw_input_change() {
        let mut tool = Tool {
            name: Some("read".into()),
            args: json!({"path": "/a.rs", "limit": 10}),
            ..Tool::default()
        };
        let first = tool.formatted_input();
        assert!(tool.formatted_input.is_some());
        // Updating output/content without changing rawInput keeps the cached formatted input.
        merge_tool_payload(&mut tool, &json!({"rawOutput": {"content": "hello"}}));
        assert_eq!(tool.formatted_input, Some(first.clone()));
        // Sending identical rawInput also keeps the cache warm.
        merge_tool_payload(&mut tool, &json!({"rawInput": {"path": "/a.rs", "limit": 10}}));
        assert_eq!(tool.formatted_input, Some(first));
        // Changing rawInput invalidates the cache.
        merge_tool_payload(&mut tool, &json!({"rawInput": {"path": "/b.rs"}}));
        assert_eq!(tool.formatted_input, None);
        assert!(tool.formatted_input().as_deref().unwrap_or("").contains("/b.rs"));
    }
}
