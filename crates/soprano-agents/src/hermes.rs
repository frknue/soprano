//! Hermes Agent's session store (`~/.hermes/state.db`, `~/.hermes/profiles/<name>/state.db`):
//! the lineage rules that tell a conversation from its compression continuations and its
//! subagent runs, the message decoder, and the dashboard's reader for one session.
//!
//! Hermes keeps every session of a profile in one SQLite database. A `sessions` row is one
//! segment of a conversation: when Hermes compresses the context it ends the segment with
//! `end_reason = 'compression'` and continues in a child row (`parent_session_id`) that is the
//! same conversation. Delegated subagents, `/branch` copies and resets are child rows too; they
//! carry a marker in `model_config` (`_delegate_from`, `_branched_from`, `_reset_from`) naming
//! their parent, and tool sessions have `source = 'tool'`. The `messages` table holds the rows of
//! every segment in id order; `active = 0` rows were rewound, except the `compacted = 1` rows,
//! which hold a tool result's original text after compaction shortened the live copy.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::types::ValueRef;
use rusqlite::{Connection, OpenFlags, Row as SqlRow, params_from_iter};
use serde_json::Value;

use crate::json::{Object, number_int, obj_at, parse_object, parse_value, str_at};
use crate::store::{AgentTranscriptReader, AgentTranscriptSource, TranscriptFollower};
use crate::timeline::{
    AgentTimeline, AgentTimelineItem, AgentToolCall, AgentToolResult, AgentTranscriptEntry, Date,
    IncrementalTimeline, TimelineItemKind, ToolCallState, char_count, date_from_millis, diff_excerpt,
    display_path, excerpt, first_line,
};

/// How long a read waits while Hermes holds a write lock.
pub(crate) const BUSY_TIMEOUT: Duration = Duration::from_millis(2_000);
/// Segments followed along one compression chain at most (Hermes caps its own walk at 1000).
const CHAIN_LIMIT: usize = 1_000;
/// End reasons after which a child that shares its parent's routing key is a reset (a new
/// conversation), for rows written before Hermes marked resets.
const RESET_END_REASONS: [&str; 6] =
    ["session_reset", "session_switch", "idle", "daily", "suspended", "resume_pending_expired"];

// MARK: - Locating the databases

/// Hermes' home folders: `~/.hermes`, then `HERMES_HOME` when it is set to another absolute path.
pub(crate) fn hermes_roots(home: &Path, environment: &HashMap<String, String>) -> Vec<PathBuf> {
    let mut roots = vec![home.join(".hermes")];
    if let Some(custom) = environment.get("HERMES_HOME").filter(|d| !d.is_empty()) {
        let custom = PathBuf::from(custom);
        if custom.is_absolute() && !roots.contains(&custom) {
            roots.push(custom);
        }
    }
    roots
}

/// Every Hermes session database: each root's `state.db` (the default profile), then
/// `profiles/<name>/state.db` sorted by name. Only files that exist.
pub fn hermes_database_paths(home: &Path, environment: &HashMap<String, String>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for root in hermes_roots(home, environment) {
        let mut candidates = vec![root.join("state.db")];
        if let Ok(entries) = std::fs::read_dir(root.join("profiles")) {
            let mut profiles: Vec<PathBuf> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path().join("state.db"))
                .collect();
            profiles.sort();
            candidates.extend(profiles);
        }
        for path in candidates {
            if path.is_file() && seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    paths
}

/// The database at `path` opened read-only (never `immutable`: Hermes writes it while it is
/// read), with a busy timeout for Hermes' write locks.
pub(crate) fn open_read_only(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let database =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .ok()?;
    let _ = database.busy_timeout(BUSY_TIMEOUT);
    Some(database)
}

pub(crate) fn table_columns(database: &Connection, table: &str) -> HashSet<String> {
    // Table names are fixed literals, never input.
    let Ok(mut statement) = database.prepare(&format!("PRAGMA table_info({table})")) else {
        return HashSet::new();
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(1)) else { return HashSet::new() };
    rows.flatten().collect()
}

/// `column` when the table has it, else `fallback` (older Hermes versions lack newer columns).
pub(crate) fn column_or<'a>(columns: &HashSet<String>, column: &'a str, fallback: &'a str) -> &'a str {
    if columns.contains(column) { column } else { fallback }
}

// MARK: - Sessions and their lineage

/// The columns of one `sessions` row the lineage rules and the history read.
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionRow {
    pub id: String,
    pub source: Option<String>,
    pub parent_id: Option<String>,
    pub end_reason: Option<String>,
    pub ended_at: Option<f64>,
    pub started_at: Option<f64>,
    pub last_activity_at: Option<f64>,
    pub model_config: Option<String>,
    pub session_key: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub model: Option<String>,
    pub title: Option<String>,
    pub hidden: bool,
    pub transcript_revision: i64,
}

impl SessionRow {
    fn marker(&self, key: &str) -> Option<String> {
        let config = parse_object(self.model_config.as_deref()?.as_bytes())?;
        match config.get(key)? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            other => Some(other.to_string()),
        }
    }

    fn is_tool(&self) -> bool {
        self.source.as_deref() == Some("tool")
    }

    /// A delegated subagent run: `source = 'subagent'` or a `_delegate_from` marker (Hermes'
    /// own rule for keeping them out of its pickers and search).
    pub fn is_subagent(&self) -> bool {
        self.source.as_deref() == Some("subagent") || self.marker("_delegate_from").is_some()
    }

    /// A branch, delegate or tool child of its parent; markers count only when they name the
    /// parent, since a compression continuation inherits `model_config` verbatim.
    fn is_explicit_fork(&self, include_reset: bool) -> bool {
        if self.is_tool() {
            return true;
        }
        let mut markers = vec![self.marker("_branched_from"), self.marker("_delegate_from")];
        if include_reset {
            markers.push(self.marker("_reset_from"));
        }
        match self.parent_id.as_deref() {
            Some(parent) => markers.iter().flatten().any(|m| m == parent),
            None => markers.iter().any(Option::is_some),
        }
    }

    fn is_reset_child_of(&self, parent: &SessionRow) -> bool {
        self.marker("_reset_from").is_some()
            || (parent.end_reason.as_deref().is_some_and(|r| RESET_END_REASONS.contains(&r))
                && self.session_key.as_deref().is_some_and(|k| !k.is_empty())
                && self.session_key == parent.session_key)
    }

    /// The row continues `parent` after a compression: the same conversation.
    pub fn is_compression_child_of(&self, parent: &SessionRow) -> bool {
        self.parent_id.as_deref() == Some(parent.id.as_str())
            && parent.end_reason.as_deref() == Some("compression")
            && !self.is_explicit_fork(true)
    }

    /// The step of Hermes' forward chain walk (`_CHAIN_STEP_SQL`): a child of a compression-ended
    /// parent without branch or delegate markers, not a reset and not a tool session.
    fn continues(&self, parent: &SessionRow) -> bool {
        parent.end_reason.as_deref() == Some("compression")
            && self.parent_id.as_deref() == Some(parent.id.as_str())
            && self.marker("_branched_from").is_none()
            && self.marker("_delegate_from").is_none()
            && !self.is_reset_child_of(parent)
            && !self.is_tool()
    }

    fn is_branch_child_of(&self, parent: &SessionRow) -> bool {
        self.marker("_branched_from").is_some()
            || (parent.end_reason.as_deref() == Some("branched")
                && matches!((self.started_at, parent.ended_at), (Some(s), Some(e)) if s >= e))
    }

    /// A conversation a person started and can resume: not a tool session, not a subagent run,
    /// not the continuation of another segment. Branches and resets are conversations of their
    /// own, as in Hermes' session picker.
    pub fn is_conversation(&self, parent: Option<&SessionRow>) -> bool {
        if self.is_tool() || self.is_subagent() || self.hidden {
            return false;
        }
        match parent {
            None => true,
            Some(parent) => {
                !self.is_compression_child_of(parent)
                    && (self.is_branch_child_of(parent) || self.is_reset_child_of(parent))
            }
        }
    }

    fn chain_rank(&self) -> (u8, i64, i64) {
        let state = if self.end_reason.as_deref() == Some("compression") {
            0
        } else if self.ended_at.is_none() {
            1
        } else {
            2
        };
        let last = self.last_activity_at.or(self.started_at).unwrap_or(0.0);
        (state, -(last * 1000.0) as i64, -(self.started_at.unwrap_or(0.0) * 1000.0) as i64)
    }
}

/// The sessions of one database, with their children.
pub(crate) struct SessionGraph {
    pub rows: HashMap<String, SessionRow>,
    children: HashMap<String, Vec<String>>,
}

impl SessionGraph {
    pub fn new(rows: Vec<SessionRow>) -> Self {
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for row in &rows {
            if let Some(parent) = row.parent_id.as_deref().filter(|p| !p.is_empty()) {
                children.entry(parent.to_owned()).or_default().push(row.id.clone());
            }
        }
        Self { rows: rows.into_iter().map(|r| (r.id.clone(), r)).collect(), children }
    }

    pub fn parent_of(&self, row: &SessionRow) -> Option<&SessionRow> {
        self.rows.get(row.parent_id.as_deref()?)
    }

    pub fn children_of(&self, id: &str) -> impl Iterator<Item = &SessionRow> {
        self.children.get(id).into_iter().flatten().filter_map(|c| self.rows.get(c))
    }

    /// The whole conversation `id` belongs to, root first through the live tip: back along
    /// verified compression edges, then forward the way Hermes resumes.
    pub fn chain(&self, id: &str) -> Vec<String> {
        let Some(start) = self.rows.get(id) else { return Vec::new() };
        let mut chain = vec![start.id.clone()];
        let mut seen: HashSet<String> = chain.iter().cloned().collect();
        let mut current = start;
        while chain.len() < CHAIN_LIMIT {
            let Some(parent) = self.parent_of(current) else { break };
            if !current.is_compression_child_of(parent) || !seen.insert(parent.id.clone()) {
                break;
            }
            chain.insert(0, parent.id.clone());
            current = parent;
        }
        let mut current = start;
        while chain.len() < CHAIN_LIMIT {
            let next = self
                .children_of(&current.id)
                .filter(|child| child.continues(current))
                .min_by_key(|child| (child.chain_rank(), std::cmp::Reverse(child.id.clone())));
            let Some(next) = next else { break };
            if !seen.insert(next.id.clone()) {
                break;
            }
            chain.push(next.id.clone());
            current = next;
        }
        chain
    }
}

/// Every `sessions` row, reading only the columns this database has.
pub(crate) fn load_sessions(database: &Connection) -> Option<Vec<SessionRow>> {
    load_sessions_where(database, "", &[])
}

/// The segments around `id` its compression chain needs (its compression ancestors, and the
/// children of every compression-ended segment after it), read row by row rather than the
/// whole table, since the dashboard reads this every second. `None` when `id` is not here.
pub(crate) fn load_lineage_with_columns(
    database: &Connection,
    id: &str,
    columns: &HashSet<String>,
) -> Option<SessionGraph> {
    let by_id = |id: &str| {
        load_sessions_where_with_columns(database, "WHERE id = ?", &[id.to_owned()], columns)?.pop()
    };
    let start = by_id(id)?;
    let mut rows: HashMap<String, SessionRow> = HashMap::new();
    rows.insert(start.id.clone(), start.clone());
    let mut current = start.clone();
    while rows.len() < CHAIN_LIMIT {
        let Some(parent_id) = current.parent_id.clone() else { break };
        if rows.contains_key(&parent_id) {
            break;
        }
        let Some(parent) = by_id(&parent_id) else { break };
        rows.insert(parent.id.clone(), parent.clone());
        if !current.is_compression_child_of(&parent) {
            break;
        }
        current = parent;
    }
    let mut current = start;
    let mut walked = HashSet::new();
    while walked.len() < CHAIN_LIMIT && walked.insert(current.id.clone()) {
        if current.end_reason.as_deref() != Some("compression") {
            break;
        }
        let children = load_sessions_where_with_columns(
            database,
            "WHERE parent_session_id = ?",
            &[current.id.clone()],
            columns,
        )
        .unwrap_or_default();
        let next = children
            .iter()
            .filter(|child| child.continues(&current))
            .min_by_key(|child| (child.chain_rank(), std::cmp::Reverse(child.id.clone())))
            .cloned();
        for child in children {
            rows.entry(child.id.clone()).or_insert(child);
        }
        let Some(next) = next else { break };
        current = next;
    }
    Some(SessionGraph::new(rows.into_values().collect()))
}

pub(crate) fn load_sessions_where(
    database: &Connection,
    filter: &str,
    arguments: &[String],
) -> Option<Vec<SessionRow>> {
    let columns = table_columns(database, "sessions");
    load_sessions_where_with_columns(database, filter, arguments, &columns)
}

pub(crate) fn load_sessions_where_with_columns(
    database: &Connection,
    filter: &str,
    arguments: &[String],
    columns: &HashSet<String>,
) -> Option<Vec<SessionRow>> {
    if !columns.contains("id") {
        return None;
    }
    let pick = |name: &'static str| column_or(columns, name, "NULL");
    let sql = format!(
        "SELECT id, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {} FROM sessions {filter}",
        pick("source"),
        pick("parent_session_id"),
        pick("end_reason"),
        pick("ended_at"),
        pick("started_at"),
        pick("last_activity_at"),
        pick("model_config"),
        pick("session_key"),
        pick("cwd"),
        pick("git_branch"),
        pick("model"),
        pick("title"),
        pick("hidden"),
        pick("transcript_revision"),
    );
    let mut statement = database.prepare(&sql).ok()?;
    let rows = statement
        .query_map(params_from_iter(arguments.iter()), |row| {
            Ok(SessionRow {
                id: text(row, 0).unwrap_or_default(),
                source: text(row, 1),
                parent_id: text(row, 2).filter(|p| !p.is_empty()),
                end_reason: text(row, 3),
                ended_at: real(row, 4),
                started_at: real(row, 5),
                last_activity_at: real(row, 6),
                model_config: text(row, 7),
                session_key: text(row, 8),
                cwd: text(row, 9).filter(|c| !c.is_empty()),
                git_branch: text(row, 10).filter(|b| !b.is_empty()),
                model: text(row, 11).filter(|m| !m.is_empty()),
                title: text(row, 12).filter(|t| !t.trim().is_empty()),
                hidden: int(row, 13) != 0,
                transcript_revision: int(row, 14),
            })
        })
        .ok()?;
    Some(rows.flatten().filter(|r| !r.id.is_empty()).collect())
}

// MARK: - Messages

/// One `messages` row reduced to what the timeline and the history read.
#[derive(Clone, Debug, Default)]
pub(crate) struct MessageRow {
    pub id: i64,
    pub role: String,
    pub content: Option<String>,
    pub tool_calls: Option<String>,
    pub tool_call_id: Option<String>,
    pub timestamp: Option<f64>,
    pub reasoning: Option<String>,
    pub active: bool,
    pub compressed_summary: bool,
    pub display_kind: Option<String>,
}

impl MessageRow {
    pub fn date(&self) -> Option<Date> {
        self.timestamp.and_then(|seconds| date_from_millis(seconds * 1000.0))
    }

    /// Hidden from every transcript view Hermes shows.
    pub fn is_hidden(&self) -> bool {
        self.display_kind.as_deref() == Some("hidden")
    }
}

/// The select list for [`MessageRow`], with `NULL`s or defaults for columns this database lacks.
pub(crate) fn message_columns(database: &Connection) -> Option<String> {
    let columns = table_columns(database, "messages");
    message_columns_from(&columns)
}

fn message_columns_from(columns: &HashSet<String>) -> Option<String> {
    if !["id", "session_id", "role"].iter().all(|c| columns.contains(*c)) {
        return None;
    }
    let pick = |name: &'static str, fallback: &'static str| column_or(columns, name, fallback);
    let reasoning = match (columns.contains("reasoning_content"), columns.contains("reasoning")) {
        (true, true) => "coalesce(nullif(reasoning_content, ''), reasoning)",
        (true, false) => "reasoning_content",
        (false, true) => "reasoning",
        (false, false) => "NULL",
    };
    // `compacted` (column 8) is selected for the column order only: an archived original comes
    // after the live copy it replaced, so its result lands last and wins.
    Some(format!(
        "id, role, {}, {}, {}, {}, {reasoning}, {}, {}, {}, {}",
        pick("content", "NULL"),
        pick("tool_calls", "NULL"),
        pick("tool_call_id", "NULL"),
        pick("timestamp", "NULL"),
        pick("active", "1"),
        pick("compacted", "0"),
        pick("_compressed_summary", "0"),
        pick("display_kind", "NULL"),
    ))
}

fn visible_rows_filter_from(columns: &HashSet<String>) -> String {
    match (columns.contains("active"), columns.contains("compacted")) {
        (true, true) => "(active = 1 OR (compacted = 1 AND role = 'tool'))".to_owned(),
        (true, false) => "active = 1".to_owned(),
        _ => "1".to_owned(),
    }
}

pub(crate) fn message_row(row: &SqlRow<'_>) -> MessageRow {
    message_row_at(row, 0)
}

fn message_row_at(row: &SqlRow<'_>, offset: usize) -> MessageRow {
    MessageRow {
        id: int(row, offset),
        role: text(row, offset + 1).unwrap_or_default(),
        content: text(row, offset + 2),
        tool_calls: text(row, offset + 3),
        tool_call_id: text(row, offset + 4).filter(|id| !id.is_empty()),
        timestamp: real(row, offset + 5),
        reasoning: text(row, offset + 6).filter(|r| !r.trim().is_empty()),
        active: int(row, offset + 7) != 0,
        compressed_summary: int(row, offset + 9) != 0,
        display_kind: text(row, offset + 10).filter(|k| !k.is_empty()),
    }
}

/// What a person typed: Hermes appends the files an `@file:` reference expands to under an
/// `--- Attached Context ---` line, which the prompt leaves out.
pub(crate) fn user_prompt_text(content: &str) -> Option<String> {
    let typed = content.split("\n--- Attached Context ---").next().unwrap_or(content).trim();
    (!typed.is_empty()).then(|| typed.to_owned())
}

/// Turns Hermes' message rows into timeline entries.
#[derive(Clone, Debug, Default)]
pub struct HermesMessageDecoder {
    /// The session's working directory, for showing paths relative to it.
    pub cwd: Option<String>,
}

impl HermesMessageDecoder {
    pub(crate) fn entry(&self, row: &MessageRow) -> AgentTranscriptEntry {
        let id = format!("hermes-{}", row.id);
        let timestamp = row.date();
        if row.is_hidden() {
            return AgentTranscriptEntry::default();
        }
        if row.compressed_summary {
            return AgentTranscriptEntry::with_items(vec![AgentTimelineItem::new(
                id,
                timestamp,
                TimelineItemKind::notice("Context compressed", false),
            )]);
        }
        match row.role.as_str() {
            "user" if row.active => {
                let Some(prompt) = row.content.as_deref().and_then(user_prompt_text) else {
                    return AgentTranscriptEntry::default();
                };
                AgentTranscriptEntry::with_items(vec![AgentTimelineItem::new(
                    id,
                    timestamp,
                    TimelineItemKind::Prompt(prompt),
                )])
            }
            "assistant" if row.active => self.assistant(row, &id, timestamp),
            "tool" => self.tool_result(row, timestamp),
            _ => AgentTranscriptEntry::default(),
        }
    }

    fn assistant(&self, row: &MessageRow, id: &str, timestamp: Option<Date>) -> AgentTranscriptEntry {
        let mut items = Vec::new();
        if let Some(reasoning) = row.reasoning.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
            items.push(AgentTimelineItem::new(
                format!("{id}#thinking"),
                timestamp,
                TimelineItemKind::Thinking(reasoning.to_owned()),
            ));
        }
        let content = row.content.as_deref().map(str::trim).filter(|c| !c.is_empty());
        if row.display_kind.as_deref() == Some("failed_turn") {
            items.push(AgentTimelineItem::new(
                format!("{id}#error"),
                timestamp,
                TimelineItemKind::notice(content.unwrap_or("The turn failed"), true),
            ));
        } else if let Some(reply) = content {
            items.push(AgentTimelineItem::new(
                format!("{id}#reply"),
                timestamp,
                TimelineItemKind::Reply(reply.to_owned()),
            ));
        }
        let calls = row.tool_calls.as_deref().and_then(|t| parse_value(t.as_bytes()));
        for (index, call) in calls.as_ref().and_then(Value::as_array).into_iter().flatten().enumerate() {
            let Some(call) = call.as_object() else { continue };
            let function = obj_at(call, "function");
            let Some(name) = function.and_then(|f| str_at(f, "name")).or_else(|| str_at(call, "name")) else {
                continue;
            };
            let call_id = str_at(call, "id")
                .or_else(|| str_at(call, "call_id"))
                .filter(|c| !c.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{id}#tool-{index}"));
            let arguments = function.and_then(|f| f.get("arguments")).or_else(|| call.get("arguments"));
            let arguments = match arguments {
                Some(Value::String(raw)) => parse_object(raw.as_bytes()).unwrap_or_default(),
                Some(Value::Object(object)) => object.clone(),
                _ => Object::new(),
            };
            let tool = describe_tool(name, &arguments, self.cwd.as_deref());
            items.push(AgentTimelineItem::new(call_id, timestamp, TimelineItemKind::Tool(tool)));
        }
        AgentTranscriptEntry::with_items(items)
    }

    fn tool_result(&self, row: &MessageRow, timestamp: Option<Date>) -> AgentTranscriptEntry {
        let mut entry = AgentTranscriptEntry::default();
        let Some(call_id) = row.tool_call_id.clone() else { return entry };
        entry.results.insert(call_id, tool_result(row.content.as_deref().unwrap_or(""), timestamp));
        entry
    }
}

/// A tool's result: Hermes stores most as JSON (`{"output": …, "exit_code": …, "error": …}`,
/// `{"success": false, …}`, `{"diff": …}` for `patch`), some as plain text.
fn tool_result(content: &str, finished_at: Option<Date>) -> AgentToolResult {
    let object = parse_object(content.as_bytes());
    let mut result = AgentToolResult::new(ToolCallState::Succeeded);
    result.finished_at = finished_at;
    let Some(object) = object else {
        let trimmed = content.trim_start();
        if trimmed.starts_with("Error:") || trimmed.starts_with("[Error") {
            result.state = ToolCallState::Failed;
        }
        result.output = excerpt(Some(content));
        return result;
    };
    let error = match object.get("error") {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Object(o)) => Some(Value::Object(o.clone()).to_string()),
        _ => None,
    };
    let exit_code = number_int(object.get("exit_code")).unwrap_or(0);
    let failed = error.is_some() || exit_code != 0 || object.get("success") == Some(&Value::Bool(false));
    if failed {
        result.state = ToolCallState::Failed;
    }
    if let Some(diff) = str_at(&object, "diff").filter(|d| !d.trim().is_empty()) {
        result.diff = diff_excerpt(Some(&without_file_headers(diff)));
    }
    let output = ["output", "content", "result", "message"]
        .iter()
        .find_map(|key| str_at(&object, key).filter(|s| !s.trim().is_empty()).map(str::to_owned));
    result.output = match (output, error) {
        (Some(output), Some(error)) => excerpt(Some(&format!("{output}\n{error}"))),
        (Some(output), None) => excerpt(Some(&output)),
        (None, Some(error)) => excerpt(Some(&error)),
        (None, None) if result.diff.is_some() => None,
        (None, None) => excerpt(Some(content)),
    };
    result
}

/// A unified diff without its `---` / `+++` file header lines.
fn without_file_headers(diff: &str) -> String {
    diff.split('\n')
        .filter(|line| !line.starts_with("--- ") && !line.starts_with("+++ "))
        .collect::<Vec<_>>()
        .join("\n")
}

fn argument<'a>(arguments: &'a Object, key: &str) -> Option<&'a str> {
    str_at(arguments, key).map(str::trim).filter(|s| !s.is_empty())
}

/// Hermes' tools under the labels the other decoders use, so the chat's work log groups them.
fn describe_tool(name: &str, arguments: &Object, cwd: Option<&str>) -> AgentToolCall {
    let path = || argument(arguments, "path").map(|p| display_path(p, cwd)).unwrap_or_default();
    match name {
        "terminal" => {
            let command = argument(arguments, "command").unwrap_or("");
            let summary = first_line(command);
            let detail = (command != summary).then(|| command.to_owned());
            AgentToolCall { detail, ..AgentToolCall::new("Bash", summary) }
        }
        "read_file" => AgentToolCall::new("Read", path()),
        "write_file" => {
            let diff = str_at(arguments, "content").and_then(|content| {
                let mut lines: Vec<&str> = content.split('\n').collect();
                if content.ends_with('\n') {
                    lines.pop();
                }
                diff_excerpt(Some(&lines.iter().map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n")))
            });
            AgentToolCall { diff, ..AgentToolCall::new("Write", path()) }
        }
        "patch" => {
            let summary = argument(arguments, "path")
                .map(|p| display_path(p, cwd))
                .or_else(|| {
                    argument(arguments, "patch").and_then(v4a_patch_path).map(|p| display_path(&p, cwd))
                })
                .unwrap_or_default();
            let diff = match (str_at(arguments, "old_string"), str_at(arguments, "new_string")) {
                (Some(old), Some(new)) => {
                    let lines: Vec<String> = old
                        .split('\n')
                        .map(|l| format!("-{l}"))
                        .chain(new.split('\n').map(|l| format!("+{l}")))
                        .collect();
                    diff_excerpt(Some(&lines.join("\n")))
                }
                _ => None,
            };
            AgentToolCall { diff, ..AgentToolCall::new("Edit", summary) }
        }
        "search_files" => {
            let pattern = argument(arguments, "pattern").unwrap_or("");
            let scope = argument(arguments, "path")
                .map(|p| format!(" in {}", display_path(p, cwd)))
                .unwrap_or_default();
            let label = if argument(arguments, "target") == Some("files") { "Glob" } else { "Grep" };
            AgentToolCall::new(label, first_line(&format!("{pattern}{scope}")))
        }
        "web_search" => {
            AgentToolCall::new("WebSearch", first_line(argument(arguments, "query").unwrap_or("")))
        }
        "web_extract" => {
            let urls: Vec<&str> = arguments
                .get("urls")
                .and_then(Value::as_array)
                .map(|urls| urls.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            AgentToolCall::new("WebFetch", first_line(&urls.join(", ")))
        }
        "delegate_task" => {
            let goal = argument(arguments, "goal").map(first_line).unwrap_or_else(|| {
                let count = arguments.get("tasks").and_then(Value::as_array).map_or(0, Vec::len);
                if count > 0 { format!("{count} tasks") } else { String::new() }
            });
            AgentToolCall::new("Task", goal)
        }
        "execute_code" => {
            let code = argument(arguments, "code").unwrap_or("");
            let summary = first_line(code);
            let detail = (code != summary).then(|| code.to_owned());
            AgentToolCall { detail, ..AgentToolCall::new(name, summary) }
        }
        _ => AgentToolCall::new(name, first_short_argument(arguments)),
    }
}

/// The file a V4A patch (`*** Update File: path`) touches first.
fn v4a_patch_path(patch: &str) -> Option<String> {
    patch.lines().find_map(|line| {
        ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
            .iter()
            .find_map(|prefix| line.strip_prefix(prefix))
            .map(|p| p.trim().to_owned())
    })
}

fn first_short_argument(arguments: &Object) -> String {
    let mut keys: Vec<&String> = arguments.keys().collect();
    keys.sort();
    keys.into_iter()
        .filter_map(|key| argument(arguments, key))
        .find(|value| char_count(value) <= 200 && !value.contains('\n'))
        .map(first_line)
        .unwrap_or_default()
}

// MARK: - The dashboard's reader

/// What a read compares to notice a change without loading messages.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Signature {
    chain: Vec<String>,
    revisions: Vec<i64>,
    newest_id: i64,
    visible_count: i64,
    cwd: Option<String>,
}

enum Outcome {
    Missing,
    Unchanged,
    Changed(AgentTimeline),
}

/// Follows one Hermes conversation in its profile's `state.db` for the Agent Dashboard. The
/// database is opened read-only and stays open; each read first compares the conversation's
/// segments, their `transcript_revision`s and its newest message id, and returns `None` when
/// nothing moved, then reads only the rows added since. A rewrite in place (a rewind, a
/// compaction) or a compression that continued the conversation in a new segment reloads it.
/// The conversation spans every segment of its compression chain, so a pane that recorded an
/// older segment's id still shows what Hermes writes now. Only the store's worker touches it.
/// Cached `PRAGMA table_info` schema derived once when a Hermes database is opened.
struct CachedSchema {
    sessions_columns: HashSet<String>,
    messages_select: Option<String>,
    visible_filter: String,
}

impl CachedSchema {
    fn inspect(database: &Connection) -> Self {
        let sessions_columns = table_columns(database, "sessions");
        let messages_columns = table_columns(database, "messages");
        let messages_select = message_columns_from(&messages_columns);
        let visible_filter = visible_rows_filter_from(&messages_columns);
        Self { sessions_columns, messages_select, visible_filter }
    }
}

pub struct HermesTranscriptReader {
    source: AgentTranscriptSource,
    home: PathBuf,
    environment: HashMap<String, String>,
    database: Option<Connection>,
    database_path: Option<PathBuf>,
    schema: Option<CachedSchema>,
    last_lookup: Option<Instant>,
    decoder: HermesMessageDecoder,
    signature: Option<Signature>,
    entries: BTreeMap<i64, AgentTranscriptEntry>,
    timeline: IncrementalTimeline,
    last_timeline: Option<AgentTimeline>,
}

impl HermesTranscriptReader {
    /// Messages read when a session is first opened; the first read grows this up to
    /// [`TranscriptFollower::ENTRY_LIMIT`] to reach [`TranscriptFollower::MINIMUM_PROMPTS`]
    /// prompts.
    pub const INITIAL_MESSAGES: usize = 600;

    pub fn new(source: AgentTranscriptSource, home: &Path) -> Self {
        let environment = std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        Self::with_environment(source, home, environment)
    }

    /// A reader that takes `HERMES_HOME` from `environment` instead of the process.
    pub fn with_environment(
        source: AgentTranscriptSource,
        home: &Path,
        environment: HashMap<String, String>,
    ) -> Self {
        Self {
            source,
            home: home.to_path_buf(),
            environment,
            database: None,
            database_path: None,
            schema: None,
            last_lookup: None,
            decoder: HermesMessageDecoder::default(),
            signature: None,
            entries: BTreeMap::new(),
            timeline: IncrementalTimeline::new(AgentTimeline::ITEM_LIMIT),
            last_timeline: None,
        }
    }

    /// The database a conversation is in: the reported `state.db`, else the default profile's,
    /// else any profile's that holds the session.
    pub fn locate_database(
        conversation_id: &str,
        reported: Option<&Path>,
        home: &Path,
        environment: &HashMap<String, String>,
    ) -> Option<PathBuf> {
        let mut seen = HashSet::new();
        let candidates =
            reported.map(Path::to_path_buf).into_iter().chain(hermes_database_paths(home, environment));
        for path in candidates {
            if !seen.insert(path.clone()) {
                continue;
            }
            if open_read_only(&path).is_some_and(|database| contains(&database, conversation_id)) {
                return Some(path);
            }
        }
        None
    }

    fn open_database(&mut self) -> bool {
        if self.database.is_some() {
            return true;
        }
        let now = Instant::now();
        if let Some(last) = self.last_lookup
            && now.duration_since(last) < TranscriptFollower::LOOKUP_INTERVAL
        {
            return false;
        }
        self.last_lookup = Some(now);
        let reported = self.source.path.as_deref().map(Path::new);
        let Some(path) =
            Self::locate_database(&self.source.conversation_id, reported, &self.home, &self.environment)
        else {
            return false;
        };
        let Some(database) = open_read_only(&path) else { return false };
        self.schema = Some(CachedSchema::inspect(&database));
        self.database = Some(database);
        self.database_path = Some(path);
        self.reset();
        true
    }

    fn close(&mut self) {
        self.database = None;
        self.database_path = None;
        self.schema = None;
        self.last_lookup = Some(Instant::now());
        self.reset();
    }

    fn reset(&mut self) {
        self.signature = None;
        self.entries.clear();
        self.timeline.clear();
        self.last_timeline = None;
    }

    fn read(&mut self, database: &Connection) -> Outcome {
        let Some(current) = self.read_signature(database) else { return Outcome::Missing };
        if Some(&current) == self.signature.as_ref() {
            return Outcome::Unchanged;
        }
        let previous = self.signature.replace(current.clone());
        self.decoder.cwd.clone_from(&current.cwd);
        let (columns, visible) = {
            let schema = self.schema.get_or_insert_with(|| CachedSchema::inspect(database));
            let Some(columns) = schema.messages_select.clone() else {
                self.signature = None;
                return Outcome::Unchanged;
            };
            (columns, schema.visible_filter.clone())
        };

        let incremental = previous.as_ref().filter(|previous| {
            previous.chain == current.chain
                && previous.revisions == current.revisions
                && previous.cwd == current.cwd
                && current.newest_id >= previous.newest_id
        });
        let appended_cleanly = match incremental {
            Some(previous) => match self.read_added(database, &current, previous, &columns, &visible) {
                Some(clean) => Some(clean),
                None => self.load_newest(database, &current.chain, &columns, &visible).then_some(false),
            },
            None => self.load_newest(database, &current.chain, &columns, &visible).then_some(false),
        };
        let Some(appended_cleanly) = appended_cleanly else {
            self.signature = None;
            return Outcome::Unchanged;
        };
        if !appended_cleanly {
            let refs: Vec<&AgentTranscriptEntry> = self.entries.values().collect();
            self.timeline.rebuild_refs(&refs);
        }
        if self.last_timeline.as_ref() == Some(self.timeline.timeline()) {
            return Outcome::Unchanged;
        }
        let timeline = self.timeline.snapshot();
        self.last_timeline = Some(timeline.clone());
        Outcome::Changed(timeline)
    }

    fn read_signature(&mut self, database: &Connection) -> Option<Signature> {
        let schema = self.schema.get_or_insert_with(|| CachedSchema::inspect(database));
        let graph =
            load_lineage_with_columns(database, &self.source.conversation_id, &schema.sessions_columns)?;
        let chain = graph.chain(&self.source.conversation_id);
        if chain.is_empty() {
            return None;
        }
        let revisions =
            chain.iter().map(|id| graph.rows.get(id).map_or(0, |r| r.transcript_revision)).collect();
        let cwd = chain.iter().rev().find_map(|id| graph.rows.get(id).and_then(|r| r.cwd.clone()));
        let visible = &schema.visible_filter;
        let sql = format!(
            "SELECT coalesce(max(id), 0), count(*) FROM messages WHERE session_id IN ({}) AND {visible}",
            placeholders(chain.len())
        );
        let (newest_id, visible_count) = database
            .query_row(&sql, params_from_iter(chain.iter()), |row| Ok((int(row, 0), int(row, 1))))
            .ok()?;
        Some(Signature { chain, revisions, newest_id, visible_count, cwd })
    }

    /// Reads the newest rows, more of them until enough prompts show.
    fn load_newest(&mut self, database: &Connection, chain: &[String], columns: &str, visible: &str) -> bool {
        let sql = format!(
            "SELECT {columns} FROM messages WHERE session_id IN ({}) AND {visible} ORDER BY id DESC LIMIT ?",
            placeholders(chain.len())
        );
        let mut limit = Self::INITIAL_MESSAGES;
        loop {
            let mut arguments: Vec<rusqlite::types::Value> =
                chain.iter().map(|id| rusqlite::types::Value::Text(id.clone())).collect();
            arguments.push(rusqlite::types::Value::Integer(limit as i64));
            let Some(rows) = query_rows(database, &sql, arguments) else { return false };
            self.entries = rows.iter().map(|row| (row.id, self.decoder.entry(row))).collect();
            let prompts: usize =
                self.entries.values().map(|e| e.items.iter().filter(|i| i.is_prompt()).count()).sum();
            if rows.len() < limit
                || prompts >= TranscriptFollower::MINIMUM_PROMPTS
                || limit >= TranscriptFollower::ENTRY_LIMIT
            {
                return true;
            }
            limit = (limit * 4).min(TranscriptFollower::ENTRY_LIMIT);
        }
    }

    /// Reads the rows added since `previous`. `None` when older rows changed as well (a rewind
    /// that did not bump the revision), which needs a full reload. `Some(true)` when the
    /// incremental timeline fast-path folded every appended entry without truncation;
    /// `Some(false)` when the caller should rebuild the timeline from `self.entries`.
    fn read_added(
        &mut self,
        database: &Connection,
        current: &Signature,
        previous: &Signature,
        columns: &str,
        visible: &str,
    ) -> Option<bool> {
        let sql = format!(
            "SELECT {columns} FROM messages WHERE session_id IN ({}) AND {visible} AND id > ? ORDER BY id",
            placeholders(current.chain.len())
        );
        let mut arguments: Vec<rusqlite::types::Value> =
            current.chain.iter().map(|id| rusqlite::types::Value::Text(id.clone())).collect();
        arguments.push(rusqlite::types::Value::Integer(previous.newest_id));
        let rows = query_rows(database, &sql, arguments)?;
        if previous.visible_count + rows.len() as i64 != current.visible_count {
            return None;
        }
        let mut incremental_ok = true;
        for row in &rows {
            let entry = self.decoder.entry(row);
            if incremental_ok && !self.timeline.try_append(&entry) {
                incremental_ok = false;
            }
            self.entries.insert(row.id, entry);
        }
        while self.entries.len() > TranscriptFollower::ENTRY_LIMIT {
            self.entries.pop_first();
            incremental_ok = false;
        }
        Some(incremental_ok)
    }
}

impl AgentTranscriptReader for HermesTranscriptReader {
    fn source(&self) -> &AgentTranscriptSource {
        &self.source
    }

    fn watched_path(&self) -> Option<PathBuf> {
        self.database_path.clone()
    }

    fn read_appended(&mut self) -> Option<AgentTimeline> {
        if !self.open_database() {
            return None;
        }
        let database = self.database.take()?;
        // One read transaction, so the signature and the rows agree.
        if database.execute_batch("BEGIN").is_err() {
            self.database = Some(database);
            return None;
        }
        let outcome = self.read(&database);
        let _ = database.execute_batch("COMMIT");
        self.database = Some(database);
        match outcome {
            Outcome::Missing => {
                self.close();
                None
            }
            Outcome::Unchanged => None,
            Outcome::Changed(timeline) => Some(timeline),
        }
    }
}

fn contains(database: &Connection, session_id: &str) -> bool {
    database.query_row("SELECT 1 FROM sessions WHERE id = ?", [session_id], |_| Ok(())).is_ok()
}

pub(crate) fn placeholders(count: usize) -> String {
    vec!["?"; count.max(1)].join(", ")
}

pub(crate) fn query_rows(
    database: &Connection,
    sql: &str,
    arguments: Vec<rusqlite::types::Value>,
) -> Option<Vec<MessageRow>> {
    let mut statement = database.prepare(sql).ok()?;
    let mut rows = statement.query(params_from_iter(arguments)).ok()?;
    let mut result = Vec::new();
    loop {
        match rows.next() {
            Ok(Some(row)) => result.push(message_row(row)),
            Ok(None) => return Some(result),
            Err(_) => return None,
        }
    }
}

/// Executes a batched message query whose column 0 is `session_id` followed by [`message_columns`].
pub(crate) fn query_rows_with_session_id(
    database: &Connection,
    sql: &str,
    arguments: Vec<rusqlite::types::Value>,
) -> Option<Vec<(String, MessageRow)>> {
    let mut statement = database.prepare(sql).ok()?;
    let mut rows = statement.query(params_from_iter(arguments)).ok()?;
    let mut result = Vec::new();
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                if let Some(session_id) = text(row, 0) {
                    result.push((session_id, message_row_at(row, 1)));
                }
            }
            Ok(None) => return Some(result),
            Err(_) => return None,
        }
    }
}

pub(crate) fn text(row: &SqlRow<'_>, column: usize) -> Option<String> {
    match row.get_ref(column).ok()? {
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Integer(v) => Some(v.to_string()),
        ValueRef::Real(v) => Some(v.to_string()),
        ValueRef::Null => None,
    }
}

pub(crate) fn real(row: &SqlRow<'_>, column: usize) -> Option<f64> {
    match row.get_ref(column).ok()? {
        ValueRef::Integer(v) => Some(v as f64),
        ValueRef::Real(v) => Some(v).filter(|v| v.is_finite()),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes).ok()?.trim().parse().ok(),
        _ => None,
    }
}

/// NULL and text that is not a number read as 0.
pub(crate) fn int(row: &SqlRow<'_>, column: usize) -> i64 {
    match row.get_ref(column) {
        Ok(ValueRef::Integer(v)) => v,
        Ok(ValueRef::Real(v)) => v as i64,
        Ok(ValueRef::Text(bytes)) => {
            std::str::from_utf8(bytes).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0)
        }
        _ => 0,
    }
}
