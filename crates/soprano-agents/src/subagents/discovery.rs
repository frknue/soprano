//! Finding the subagents of one parent conversation in its CLI's own data, cheaply enough to
//! repeat every poll: directory listings, small metadata reads, file tails, and one SQLite query
//! per parent. What never changes (a transcript's first records) is read once and kept.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, params_from_iter};
use soprano_types::SubagentState;

use crate::agy::AgyTranscriptDecoder;
use crate::hermes::{
    HermesTranscriptReader, column_or, load_lineage_with_columns, load_sessions_where_with_columns,
    open_read_only, placeholders, real, table_columns, text,
};
use crate::json::{Object, bool_true, obj_at, objects, parse_object, str_at};
use crate::opencode_reader::opencode_database_candidates;
use crate::store::{
    AgentTranscriptLocator, AgentTranscriptReader, AgentTranscriptSource, TranscriptFollower,
};
use crate::timeline::{
    AgentTimelineItem, AgentTranscriptFormat, Date, TimelineItemKind, ToolCallState, date_from_millis,
    date_from_value, first_line,
};

/// A running subagent whose transcript or row has not changed for this long is taken as gone.
const STALE_AFTER: Duration = Duration::from_secs(30 * 60);
/// OpenCode 1.x keeps no busy marker: a child session updated this recently still runs.
const LEGACY_OPENCODE_ACTIVE: Duration = Duration::from_secs(2 * 60);
/// omp writes a run's last records around the time it writes its report; a transcript changed
/// within this long after the report belongs to that same run.
const OMP_REPORT_SLACK: Duration = Duration::from_secs(5);
/// Bytes read from the start of a Claude Code subagent's transcript, whose first record is its
/// whole prompt.
const CLAUDE_HEAD: u64 = 256 << 10;
/// Bytes read from the start of an omp transcript for its session header.
const OMP_HEAD: u64 = 64 << 10;
/// Windows the end of a transcript is searched in for the record that tells its state, widening
/// while only bookkeeping or a long final reply shows.
const TAIL_WINDOWS: [u64; 3] = [64 << 10, 1 << 20, 8 << 20];
/// Bytes of an omp parent transcript searched for `task` calls when it is first read.
const TASK_WINDOW: u64 = 8 << 20;

/// One subagent as its CLI's data shows it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Discovered {
    pub id: String,
    pub name: String,
    pub agent_type: Option<String>,
    pub task: Option<String>,
    pub state: SubagentState,
    pub started_at: Option<Date>,
    /// When it stopped running, as near as its data tells; `None` while it runs.
    pub finished_at: Option<Date>,
    /// Its transcript, when it can be followed.
    pub source: Option<AgentTranscriptSource>,
    /// How it ended as its parent recorded it (the first line of the result its call got), for
    /// a subagent whose own transcript is not kept (Antigravity).
    pub outcome: Option<String>,
}

/// Finds subagents for every tracked parent, keeping per parent what later polls reuse. Only the
/// monitor's worker uses it.
pub(super) struct Discovery {
    home: PathBuf,
    environment: HashMap<String, String>,
    parents: HashMap<String, ParentCache>,
}

impl Discovery {
    /// `environment` supplies `XDG_DATA_HOME` (OpenCode) and `HERMES_HOME` (Hermes).
    pub fn new(home: PathBuf, environment: HashMap<String, String>) -> Self {
        Self { home, environment, parents: HashMap::new() }
    }

    /// Forgets the parents `keep` rejects.
    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.parents.retain(|key, _| keep(key));
    }

    /// The subagents of `parent` (tracked under `key`) as of `now`; `None` when its database
    /// could not be read this time (locked, or a query failed), so the last list should stand.
    pub fn discover(
        &mut self,
        key: &str,
        parent: &AgentTranscriptSource,
        now: Date,
    ) -> Option<Vec<Discovered>> {
        let cache = self.parents.entry(key.to_owned()).or_default();
        if cache.source.as_ref() != Some(parent) {
            *cache = ParentCache { source: Some(parent.clone()), ..ParentCache::default() };
        }
        let (home, environment) = (self.home.as_path(), &self.environment);
        match parent.format {
            AgentTranscriptFormat::ClaudeCode => {
                Some(cache.transcript(parent, home).map(|path| claude(cache, &path, now)).unwrap_or_default())
            }
            AgentTranscriptFormat::Omp => {
                Some(cache.transcript(parent, home).map(|path| omp(cache, &path, now)).unwrap_or_default())
            }
            AgentTranscriptFormat::Codex => codex(cache, parent, home, now),
            AgentTranscriptFormat::OpenCode => opencode(cache, parent, home, environment, now),
            AgentTranscriptFormat::Hermes => hermes(cache, parent, home, environment, now),
            AgentTranscriptFormat::Agy => Some(agy(cache, parent, home, now)),
        }
    }
}

/// Persistent read-only SQLite connection paired with cached `PRAGMA table_info(...)` column
/// sets so 2-second subagent polls avoid reopening databases and re-querying table schemas.
struct CachedDb {
    path: PathBuf,
    connection: Connection,
    columns: HashMap<&'static str, HashSet<String>>,
}

impl CachedDb {
    fn open(path: &Path) -> Option<Self> {
        let connection = open_read_only(path)?;
        Some(Self { path: path.to_path_buf(), connection, columns: HashMap::new() })
    }

    fn table_columns(&mut self, table: &'static str) -> &HashSet<String> {
        self.columns.entry(table).or_insert_with(|| table_columns(&self.connection, table))
    }
}

/// What discovery keeps between polls for one parent.
#[derive(Default)]
struct ParentCache {
    /// The parent these caches belong to; a different source starts over.
    source: Option<AgentTranscriptSource>,
    /// The parent's transcript (JSON Lines CLIs) or database (OpenCode, Hermes), once found.
    location: Option<PathBuf>,
    last_lookup: Option<Instant>,
    /// Persistent read-only SQLite connection + cached table schemas (Codex, OpenCode, Hermes).
    db: Option<CachedDb>,
    /// OpenCode: the parent is a 1.x `session` row rather than a 2.x `session_v2` one.
    legacy_opencode: bool,
    /// First records of subagent transcripts, by path.
    heads: HashMap<PathBuf, Head>,
    /// Claude Code: parsed `.meta.json` files, by path, with the size and time they were read at.
    metas: HashMap<PathBuf, (u64, SystemTime, ClaudeMeta)>,
    /// Tail readings of subagent transcripts, by path, with the size and time they were read at.
    tails: HashMap<PathBuf, (u64, SystemTime, Tail)>,
    /// omp: the `task` calls of the parent transcript.
    tasks: TaskIndex,
    /// Antigravity: the parent transcript, followed for its `invoke_subagent` calls.
    agy: Option<AgyParent>,
}

/// An Antigravity parent: its transcript's follower and the subagents its last read showed.
struct AgyParent {
    follower: TranscriptFollower,
    found: Vec<Discovered>,
}

impl ParentCache {
    /// The parent's transcript: the reported path, else the one the locator finds (searched
    /// again at most every [`TranscriptFollower::LOOKUP_INTERVAL`]).
    fn transcript(&mut self, parent: &AgentTranscriptSource, home: &Path) -> Option<PathBuf> {
        if let Some(path) = &parent.path {
            return Some(PathBuf::from(path));
        }
        self.located(|| AgentTranscriptLocator::transcript_path(parent.format, &parent.conversation_id, home))
    }

    fn located(&mut self, find: impl FnOnce() -> Option<PathBuf>) -> Option<PathBuf> {
        if self.location.is_some() {
            return self.location.clone();
        }
        let now = Instant::now();
        if self.last_lookup.is_some_and(|last| now.duration_since(last) < TranscriptFollower::LOOKUP_INTERVAL)
        {
            return None;
        }
        self.last_lookup = Some(now);
        self.location = find();
        self.location.clone()
    }

    /// Searches for the database again on a later poll.
    fn lose_location(&mut self) {
        self.location = None;
        self.db = None;
    }

    /// Reuses an existing read-only connection for `path` (and its cached `PRAGMA table_info`
    /// sets), opening it only when first needed or when `path` changed.
    fn database(&mut self, path: &Path) -> Option<&mut CachedDb> {
        if self.db.as_ref().is_none_or(|db| db.path != path) {
            self.db = CachedDb::open(path);
        }
        self.db.as_mut()
    }

    /// The first records of `path`, read until they are complete and kept from then on.
    fn head(&mut self, path: &Path, read: fn(&Path) -> Option<Head>) -> Option<Head> {
        if let Some(head) = self.heads.get(path) {
            return Some(head.clone());
        }
        let head = read(path)?;
        self.heads.insert(path.to_path_buf(), head.clone());
        Some(head)
    }

    /// What the end of `path` shows, read again only when the file changed.
    fn tail(&mut self, path: &Path, read: fn(&Path) -> Tail) -> Tail {
        let Ok(metadata) = std::fs::metadata(path) else { return Tail::Unknown };
        let stamp = (metadata.len(), metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        if let Some((size, modified, tail)) = self.tails.get(path)
            && (*size, *modified) == stamp
        {
            return *tail;
        }
        let tail = read(path);
        self.tails.insert(path.to_path_buf(), (stamp.0, stamp.1, tail));
        tail
    }

    /// A Claude Code subagent's `.meta.json`, parsed again only when the file changed.
    fn claude_meta(&mut self, path: &Path) -> ClaudeMeta {
        let Ok(metadata) = std::fs::metadata(path) else { return ClaudeMeta::default() };
        let stamp = (metadata.len(), metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH));
        if let Some((size, modified, meta)) = self.metas.get(path)
            && (*size, *modified) == stamp
        {
            return meta.clone();
        }
        let meta = std::fs::read(path).ok().and_then(|bytes| parse_object(&bytes)).map_or_else(
            ClaudeMeta::default,
            |meta| ClaudeMeta {
                description: str_at(&meta, "description").map(first_line).filter(|d| !d.is_empty()),
                agent_type: non_empty(str_at(&meta, "agentType")),
                finished: bool_true(&meta, "finished"),
            },
        );
        self.metas.insert(path.to_path_buf(), (stamp.0, stamp.1, meta.clone()));
        meta
    }
}

/// What a transcript's first records say.
#[derive(Clone, Debug, Default)]
struct Head {
    started_at: Option<Date>,
    /// The first line of what the subagent was asked.
    prompt: Option<String>,
    /// omp: the session header names a parent session.
    has_parent: bool,
}

/// What the end of a transcript says about its run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tail {
    /// Codex: a turn started after the last one ended. omp: the last message is not a final
    /// reply.
    Working,
    /// Codex: the last turn completed. omp: the last message is a final reply (an assistant
    /// message that stopped for anything but a tool call).
    Finished,
    /// Codex: the last turn was aborted.
    Aborted,
    /// omp: the session was disposed.
    Exited,
    Unknown,
}

/// What a Claude Code subagent's `.meta.json` says.
#[derive(Clone, Debug, Default)]
struct ClaudeMeta {
    description: Option<String>,
    agent_type: Option<String>,
    finished: bool,
}

// MARK: - Claude Code

/// `<session>/subagents/agent-<id>.jsonl` next to the parent's `<session>.jsonl`, each with an
/// `agent-<id>.meta.json` (`agentType`, `description`, `finished`).
fn claude(cache: &mut ParentCache, transcript: &Path, now: Date) -> Vec<Discovered> {
    let Some(stem) = stem(transcript) else { return Vec::new() };
    let directory = transcript.with_file_name(stem).join("subagents");
    let Ok(entries) = std::fs::read_dir(&directory) else { return Vec::new() };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(id) = file_name.to_str().and_then(|n| n.strip_prefix("agent-")?.strip_suffix(".jsonl"))
        else {
            continue;
        };
        if id.is_empty() {
            continue;
        }
        let path = entry.path();
        let Some(written) = modified(&path) else { continue };
        let meta = cache.claude_meta(&directory.join(format!("agent-{id}.meta.json")));
        let head = cache.head(&path, claude_head).unwrap_or_default();
        let name = meta.description.or_else(|| head.prompt.clone()).unwrap_or_else(|| id.to_owned());
        let (state, finished_at) = if meta.finished {
            (SubagentState::Done, Some(written))
        } else {
            running_unless_stale(Some(written), now)
        };
        found.push(Discovered {
            id: id.to_owned(),
            agent_type: meta.agent_type,
            task: head.prompt.filter(|prompt| *prompt != name),
            name,
            state,
            started_at: head.started_at,
            finished_at,
            source: Some(followed(AgentTranscriptFormat::ClaudeCode, id, &path)),
            outcome: None,
        });
    }
    found
}

/// The subagent's first record: its prompt, and when it started.
fn claude_head(path: &Path) -> Option<Head> {
    let data = read_head(path, CLAUDE_HEAD)?;
    let Some(newline) = data.iter().position(|&b| b == b'\n') else {
        // A first record longer than the window leaves the start and the prompt unknown; a
        // shorter one is still being written.
        return (data.len() as u64 >= CLAUDE_HEAD).then(Head::default);
    };
    let record = parse_object(&data[..newline])?;
    let message = obj_at(&record, "message").filter(|_| str_at(&record, "type") == Some("user"));
    let prompt = message.and_then(|message| match message.get("content") {
        Some(serde_json::Value::String(text)) => task_line(text),
        content => objects(content)?
            .into_iter()
            .filter(|part| str_at(part, "type") == Some("text"))
            .find_map(|part| task_line(str_at(part, "text")?)),
    });
    Some(Head { started_at: date_from_value(record.get("timestamp")), prompt, has_parent: false })
}

// MARK: - omp

/// `<time>_<session>/<Name>.jsonl` next to the parent's `<time>_<session>.jsonl`, whose session
/// header names a parent session. `.<Name>.jsonl.lock.os` exists while the subagent is alive (it
/// stays after a run, so the agent can be messaged, and often after it was disposed) and
/// `<Name>.md` holds the report of its first finished run; a run answering a later message
/// ends with a final reply but writes no new report.
fn omp(cache: &mut ParentCache, transcript: &Path, now: Date) -> Vec<Discovered> {
    let Some(stem) = stem(transcript) else { return Vec::new() };
    let directory = transcript.with_file_name(stem);
    let Ok(entries) = std::fs::read_dir(&directory) else { return Vec::new() };
    let mut found = Vec::new();
    let mut indexed = false;
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(id) = file_name.to_str().and_then(|n| n.strip_suffix(".jsonl")) else { continue };
        if id.is_empty() || id.starts_with('.') || id == "changes" {
            continue;
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(head) = cache.head(&path, omp_head) else { continue };
        if !head.has_parent {
            continue;
        }
        let Some(written) = entry.metadata().and_then(|m| m.modified()).ok() else { continue };
        let report = std::fs::metadata(directory.join(format!("{id}.md"))).and_then(|m| m.modified()).ok();
        let alive = directory.join(format!(".{id}.jsonl.lock.os")).exists();
        let ran_after_report = report.is_none_or(|report| written > report + OMP_REPORT_SLACK);
        let tail = if alive && ran_after_report { cache.tail(&path, omp_tail) } else { Tail::Unknown };
        let (state, finished_at) = match tail {
            _ if !(alive && ran_after_report) => match report {
                Some(report) => (SubagentState::Done, Some(date(report))),
                None => (SubagentState::Stopped, Some(date(written))),
            },
            Tail::Working | Tail::Unknown | Tail::Aborted => running_unless_stale(Some(date(written)), now),
            Tail::Finished => (SubagentState::Done, Some(date(written))),
            Tail::Exited => match report {
                Some(report) => (SubagentState::Done, Some(date(report))),
                None => (SubagentState::Stopped, Some(date(written))),
            },
        };
        if !indexed {
            cache.tasks.update(transcript);
            indexed = true;
        }
        let task = cache.tasks.tasks.get(id).cloned().unwrap_or_default();
        found.push(Discovered {
            id: id.to_owned(),
            name: id.to_owned(),
            agent_type: task.agent,
            task: task.task.filter(|t| t != id),
            state,
            started_at: head.started_at,
            finished_at,
            source: Some(followed(AgentTranscriptFormat::Omp, id, &path)),
            outcome: None,
        });
    }
    found
}

/// The session header among the first records (a title record comes first).
fn omp_head(path: &Path) -> Option<Head> {
    let data = read_head(path, OMP_HEAD)?;
    let Some(last_newline) = data.iter().rposition(|&b| b == b'\n') else {
        return (data.len() as u64 >= OMP_HEAD).then(Head::default);
    };
    let lines: Vec<&[u8]> = data[..last_newline].split(|&b| b == b'\n').take(4).collect();
    for line in &lines {
        let Some(record) = parse_object(line) else { continue };
        if str_at(&record, "type") == Some("session") {
            return Some(Head {
                started_at: date_from_value(record.get("timestamp")),
                prompt: None,
                has_parent: str_at(&record, "parentSession").is_some_and(|p| !p.is_empty()),
            });
        }
    }
    // No header among the first records: not a session (or one still being started).
    (lines.len() >= 4).then(Head::default)
}

/// The last record that tells: `Exited` for the `session_exit` omp writes when it disposes the
/// agent, `Finished` for a final reply, `Working` for any other message. Bookkeeping records
/// after them (usage, probes) are passed over.
fn omp_tail(path: &Path) -> Tail {
    scan_tail(path, &[br#""type":"message""#, b"session_exit"], |record| match str_at(record, "type") {
        Some("custom") => (str_at(record, "customType") == Some("session_exit")).then_some(Tail::Exited),
        Some("message") => {
            let message = obj_at(record, "message")?;
            let final_reply = str_at(message, "role") == Some("assistant")
                && str_at(message, "stopReason").is_some_and(|reason| reason != "toolUse");
            Some(if final_reply { Tail::Finished } else { Tail::Working })
        }
        _ => None,
    })
}

#[derive(Clone, Debug, Default)]
struct TaskInfo {
    agent: Option<String>,
    task: Option<String>,
}

/// The `task` calls of an omp parent transcript by task name, read incrementally: the last
/// [`TASK_WINDOW`] bytes first, then only what the file gains.
#[derive(Default)]
struct TaskIndex {
    offset: u64,
    /// A trailing partial line kept for the next read.
    remainder: Vec<u8>,
    /// The read is inside a line whose start was not read; it is skipped to the next newline.
    skipping: bool,
    tasks: HashMap<String, TaskInfo>,
}

impl TaskIndex {
    fn update(&mut self, path: &Path) {
        let Ok(mut file) = File::open(path) else { return };
        let Ok(size) = file.seek(SeekFrom::End(0)) else { return };
        if size < self.offset {
            *self = Self::default();
        }
        if size == self.offset {
            return;
        }
        let start = if self.offset == 0 { size.saturating_sub(TASK_WINDOW) } else { self.offset };
        self.skipping |= self.offset == 0 && start > 0;
        self.offset = size;
        let mut data = std::mem::take(&mut self.remainder);
        data.extend_from_slice(&read_range(&mut file, start, size));
        let mut begin = 0;
        if self.skipping {
            let Some(newline) = data.iter().position(|&b| b == b'\n') else { return };
            begin = newline + 1;
            self.skipping = false;
        }
        let Some(last_newline) = data[begin..].iter().rposition(|&b| b == b'\n') else {
            self.keep_remainder(&data[begin..]);
            return;
        };
        let end = begin + last_newline;
        for line in data[begin..end].split(|&b| b == b'\n') {
            if contains(line, br#""name":"task""#) {
                self.index(line);
            }
        }
        self.keep_remainder(&data[end + 1..]);
    }

    /// Keeps a partial line for the next read, unless it grew past the window: such a line is
    /// skipped instead.
    fn keep_remainder(&mut self, partial: &[u8]) {
        if partial.len() as u64 > TASK_WINDOW {
            self.skipping = true;
        } else {
            self.remainder = partial.to_vec();
        }
    }

    /// `{"type":"toolCall","name":"task","arguments":{"agent"?,"tasks":[{"name","agent"?,"task"}]}}`.
    fn index(&mut self, line: &[u8]) {
        let Some(record) = parse_object(line) else { return };
        let Some(message) = obj_at(&record, "message") else { return };
        for part in objects(message.get("content")).unwrap_or_default() {
            if str_at(part, "type") != Some("toolCall") || str_at(part, "name") != Some("task") {
                continue;
            }
            let Some(arguments) = obj_at(part, "arguments") else { continue };
            let shared_agent = str_at(arguments, "agent");
            for task in objects(arguments.get("tasks")).unwrap_or_default() {
                let Some(name) = str_at(task, "name").or_else(|| str_at(task, "id")) else { continue };
                let info = TaskInfo {
                    agent: non_empty(str_at(task, "agent").or(shared_agent)),
                    task: str_at(task, "task").and_then(task_line),
                };
                self.tasks.insert(name.to_owned(), info);
            }
        }
    }
}

// MARK: - Codex

/// A child thread of `thread_spawn_edges` in `~/.codex/state_<N>.sqlite`.
struct CodexChild {
    id: String,
    open: bool,
    rollout: Option<String>,
    nickname: Option<String>,
    role: Option<String>,
    agent_path: Option<String>,
    title: Option<String>,
    first_message: Option<String>,
    parent_first_message: Option<String>,
    created_ms: Option<f64>,
    updated_ms: Option<f64>,
}

fn codex(
    cache: &mut ParentCache,
    parent: &AgentTranscriptSource,
    home: &Path,
    now: Date,
) -> Option<Vec<Discovered>> {
    let Some(path) = codex_state_database(home) else {
        cache.db = None;
        return Some(Vec::new());
    };
    let children = {
        let db = cache.database(&path)?;
        let columns = db.table_columns("threads").clone();
        codex_children(&db.connection, &columns, &parent.conversation_id)
    };
    let Some(children) = children else {
        cache.db = None;
        return None;
    };
    Some(children.into_iter().map(|child| codex_child(cache, child, now)).collect())
}

/// The newest `state_<N>.sqlite`.
fn codex_state_database(home: &Path) -> Option<PathBuf> {
    std::fs::read_dir(home.join(".codex"))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let version: u64 =
                name.to_str()?.strip_prefix("state_")?.strip_suffix(".sqlite")?.parse().ok()?;
            Some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

fn codex_children(
    database: &Connection,
    columns: &HashSet<String>,
    parent_id: &str,
) -> Option<Vec<CodexChild>> {
    let column = |name: &str| if columns.contains(name) { format!("t.{name}") } else { "NULL".to_owned() };
    let milliseconds = |name: &str| match (columns.contains(&format!("{name}_ms")), columns.contains(name)) {
        (true, true) => format!("coalesce(t.{name}_ms, t.{name} * 1000)"),
        (true, false) => format!("t.{name}_ms"),
        (false, true) => format!("t.{name} * 1000"),
        (false, false) => "NULL".to_owned(),
    };
    let (joins, parent_message) = if columns.contains("id") {
        (
            "LEFT JOIN threads t ON t.id = e.child_thread_id LEFT JOIN threads p ON p.id = e.parent_thread_id",
            if columns.contains("first_user_message") { "p.first_user_message" } else { "NULL" },
        )
    } else {
        ("", "NULL")
    };
    let sql = format!(
        "SELECT e.child_thread_id, e.status, {}, {}, {}, {}, {}, {}, {parent_message}, {}, {} \
         FROM thread_spawn_edges e {joins} WHERE e.parent_thread_id = ?",
        column("rollout_path"),
        column("agent_nickname"),
        column("agent_role"),
        column("agent_path"),
        column("title"),
        column("first_user_message"),
        milliseconds("created_at"),
        milliseconds("updated_at"),
    );
    let mut statement = database.prepare(&sql).ok()?;
    let rows = statement
        .query_map([parent_id], |row| {
            Ok(CodexChild {
                id: text(row, 0).unwrap_or_default(),
                open: text(row, 1).as_deref() == Some("open"),
                rollout: text(row, 2).filter(|p| !p.is_empty()),
                nickname: text(row, 3),
                role: text(row, 4),
                agent_path: text(row, 5),
                title: text(row, 6),
                first_message: text(row, 7),
                parent_first_message: text(row, 8),
                created_ms: real(row, 9),
                updated_ms: real(row, 10),
            })
        })
        .ok()?;
    let children = rows.collect::<Result<Vec<_>, _>>().ok()?;
    Some(children.into_iter().filter(|child| !child.id.is_empty()).collect())
}

fn codex_child(cache: &mut ParentCache, child: CodexChild, now: Date) -> Discovered {
    let rollout = child.rollout.as_deref().map(PathBuf::from);
    let transcript = rollout.as_ref().filter(|path| path.is_file()).cloned();
    // Codex compresses finished rollouts to `<rollout>.zst` and keeps the row's path; those are
    // listed but not followed.
    let archived = transcript.is_none()
        && rollout.is_some_and(|path| {
            let mut compressed = path.into_os_string();
            compressed.push(".zst");
            Path::new(&compressed).is_file()
        });
    let updated = child.updated_ms.and_then(date_from_millis);
    let last_activity = transcript.as_deref().and_then(modified).max(updated);
    let (state, finished_at) = match &transcript {
        Some(path) => match (child.open, cache.tail(path, codex_tail)) {
            (true, Tail::Working | Tail::Unknown) => running_unless_stale(last_activity, now),
            // Closed in the middle of a turn, or the turn was cut short.
            (false, Tail::Working) | (_, Tail::Aborted) => (SubagentState::Stopped, last_activity),
            _ => (SubagentState::Done, last_activity),
        },
        None if child.open && !archived => running_unless_stale(last_activity, now),
        None => (SubagentState::Done, last_activity),
    };
    let path_name = child
        .agent_path
        .as_deref()
        .and_then(|path| path.rsplit('/').next())
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned);
    let name = non_empty(child.nickname.as_deref())
        .or_else(|| path_name.clone())
        .or_else(|| child.title.as_deref().map(first_line).filter(|t| !t.is_empty()))
        .unwrap_or_else(|| child.id.clone());
    // Older children copy their parent's first message; it says nothing about the child.
    let message = child
        .first_message
        .as_deref()
        .filter(|message| child.parent_first_message.as_deref() != Some(*message))
        .and_then(task_line);
    let task = message.or(path_name).filter(|task| *task != name);
    Discovered {
        source: transcript.as_deref().map(|path| followed(AgentTranscriptFormat::Codex, &child.id, path)),
        agent_type: non_empty(child.role.as_deref()),
        id: child.id,
        name,
        task,
        state,
        started_at: child.created_ms.and_then(date_from_millis),
        finished_at,
        outcome: None,
    }
}

/// The latest turn event in the rollout's tail.
fn codex_tail(path: &Path) -> Tail {
    scan_tail(path, &[b"event_msg"], |record| {
        if str_at(record, "type") != Some("event_msg") {
            return None;
        }
        match obj_at(record, "payload").and_then(|payload| str_at(payload, "type")) {
            Some("task_started" | "turn_started") => Some(Tail::Working),
            Some("task_complete" | "turn_complete") => Some(Tail::Finished),
            Some("turn_aborted") => Some(Tail::Aborted),
            _ => None,
        }
    })
}

// MARK: - OpenCode

/// Child rows (`parent_id`) of the parent's session in OpenCode's database: `session_v2` in 2.x,
/// `session` in 1.x.
fn opencode(
    cache: &mut ParentCache,
    parent: &AgentTranscriptSource,
    home: &Path,
    environment: &HashMap<String, String>,
    now: Date,
) -> Option<Vec<Discovered>> {
    let id = parent.conversation_id.as_str();
    let mut legacy = cache.legacy_opencode;
    let located = cache.located(|| {
        let mut seen = HashSet::new();
        opencode_database_candidates(parent.path.as_deref(), home, environment)
            .into_iter()
            .filter(|path| seen.insert(path.clone()))
            .find(|path| {
                let Some(database) = open_read_only(path) else { return false };
                if holds(&database, "session_v2", id) {
                    legacy = false;
                } else if holds(&database, "session", id) {
                    legacy = true;
                } else {
                    return false;
                }
                true
            })
    });
    cache.legacy_opencode = legacy;
    let Some(path) = located else { return Some(Vec::new()) };
    let table = if legacy { "session" } else { "session_v2" };
    let database_path = path.to_string_lossy().into_owned();
    let result = (|| -> Option<Vec<Discovered>> {
        let db = cache.database(&path)?;
        let columns = db.table_columns(table).clone();
        let pick = |name: &'static str| column_or(&columns, name, "NULL");
        // Table names are fixed literals, never input.
        let sql = format!(
            "SELECT id, {}, {}, {}, {}, {}, {}, {} FROM {table} WHERE parent_id = ?",
            pick("title"),
            pick("agent"),
            pick("time_created"),
            pick("time_updated"),
            pick("time_busy"),
            pick("time_idle"),
            pick("idle_outcome"),
        );
        let tracks_busy = columns.contains("time_busy");
        let mut statement = db.connection.prepare(&sql).ok()?;
        let rows = statement.query_map([id], |row| {
            let id = text(row, 0).unwrap_or_default();
            let updated = real(row, 4).and_then(date_from_millis);
            let (busy, idle) = (real(row, 5), real(row, 6));
            let (state, finished_at) = if tracks_busy {
                if busy.is_some_and(|busy| idle.is_none_or(|idle| busy > idle)) {
                    running_unless_stale(updated.max(busy.and_then(date_from_millis)), now)
                } else {
                    let state = match text(row, 7).as_deref() {
                        Some("failed") => SubagentState::Failed,
                        Some("interrupted") => SubagentState::Stopped,
                        _ => SubagentState::Done,
                    };
                    (state, idle.and_then(date_from_millis).or(updated))
                }
            } else if updated.is_some_and(|updated| within(updated, now, LEGACY_OPENCODE_ACTIVE)) {
                (SubagentState::Running, None)
            } else {
                (SubagentState::Done, updated)
            };
            let title = text(row, 1).map(|title| first_line(&title)).filter(|title| !title.is_empty());
            Ok(Discovered {
                name: title.unwrap_or_else(|| id.clone()),
                agent_type: non_empty(text(row, 2).as_deref()),
                task: None,
                state,
                started_at: real(row, 3).and_then(date_from_millis),
                finished_at,
                outcome: None,
                source: Some(AgentTranscriptSource {
                    format: AgentTranscriptFormat::OpenCode,
                    conversation_id: id.clone(),
                    path: Some(database_path.clone()),
                }),
                id,
            })
        });
        let rows = rows.ok()?.collect::<Result<Vec<_>, _>>().ok()?;
        Some(rows.into_iter().filter(|child| !child.id.is_empty()).collect())
    })();
    if result.is_none() {
        cache.lose_location();
    }
    result
}

fn holds(database: &Connection, table: &str, id: &str) -> bool {
    // Table names are fixed literals, never input.
    database.query_row(&format!("SELECT 1 FROM {table} WHERE id = ?"), [id], |_| Ok(())).is_ok()
}

// MARK: - Hermes

/// Delegated child rows (`parent_session_id`) of every segment of the parent's conversation.
fn hermes(
    cache: &mut ParentCache,
    parent: &AgentTranscriptSource,
    home: &Path,
    environment: &HashMap<String, String>,
    now: Date,
) -> Option<Vec<Discovered>> {
    let id = parent.conversation_id.as_str();
    let reported = parent.path.as_deref().map(Path::new);
    let Some(path) =
        cache.located(|| HermesTranscriptReader::locate_database(id, reported, home, environment))
    else {
        return Some(Vec::new());
    };
    let database_path = path.to_string_lossy().into_owned();
    let queried = (|| -> Option<(Vec<crate::hermes::SessionRow>, HashMap<String, f64>)> {
        let db = cache.database(&path)?;
        let columns = db.table_columns("sessions").clone();
        let segments = load_lineage_with_columns(&db.connection, id, &columns)
            .map(|graph| graph.chain(id))
            .filter(|chain| !chain.is_empty())
            .unwrap_or_else(|| vec![id.to_owned()]);
        let filter = format!("WHERE parent_session_id IN ({})", placeholders(segments.len()));
        let children: Vec<_> =
            load_sessions_where_with_columns(&db.connection, &filter, &segments, &columns)?
                .into_iter()
                .filter(|row| row.is_subagent())
                .collect();
        let running: Vec<String> =
            children.iter().filter(|row| row.ended_at.is_none()).map(|row| row.id.clone()).collect();
        let newest_messages = newest_message_times(&db.connection, &running);
        Some((children, newest_messages))
    })();
    let Some((children, newest_messages)) = queried else {
        cache.lose_location();
        return None;
    };
    let seconds = |value: Option<f64>| value.and_then(|s| date_from_millis(s * 1_000.0));
    Some(
        children
            .into_iter()
            .map(|row| {
                let (state, finished_at) = if row.ended_at.is_none() {
                    let last = [row.last_activity_at, row.started_at, newest_messages.get(&row.id).copied()]
                        .into_iter()
                        .flatten()
                        .reduce(f64::max);
                    running_unless_stale(seconds(last), now)
                } else {
                    (hermes_end_state(row.end_reason.as_deref()), seconds(row.ended_at))
                };
                let name = row
                    .title
                    .as_deref()
                    .map(|title| first_line(title.trim().strip_prefix("Subagent:").unwrap_or(title)))
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| row.id.clone());
                Discovered {
                    source: Some(AgentTranscriptSource {
                        format: AgentTranscriptFormat::Hermes,
                        conversation_id: row.id.clone(),
                        path: Some(database_path.clone()),
                    }),
                    name,
                    agent_type: None,
                    task: None,
                    state,
                    started_at: seconds(row.started_at),
                    finished_at,
                    outcome: None,
                    id: row.id,
                }
            })
            .collect(),
    )
}

/// How a subagent row with an `end_reason` ended: errors and failures failed; interruptions,
/// cancellations and reaped orphans stopped without reporting; anything else (`agent_close`)
/// finished.
fn hermes_end_state(reason: Option<&str>) -> SubagentState {
    let reason = reason.unwrap_or("").to_ascii_lowercase();
    if reason.contains("error") || reason.contains("fail") {
        SubagentState::Failed
    } else if ["interrupt", "cancel", "abort", "orphan"].iter().any(|word| reason.contains(word)) {
        SubagentState::Stopped
    } else {
        SubagentState::Done
    }
}

/// The newest message time (epoch seconds) of each of `sessions`.
fn newest_message_times(database: &Connection, sessions: &[String]) -> HashMap<String, f64> {
    if sessions.is_empty() {
        return HashMap::new();
    }
    let sql = format!(
        "SELECT session_id, max(timestamp) FROM messages WHERE session_id IN ({}) GROUP BY session_id",
        placeholders(sessions.len())
    );
    let Ok(mut statement) = database.prepare(&sql) else { return HashMap::new() };
    let Ok(rows) = statement.query_map(params_from_iter(sessions), |row| Ok((text(row, 0), real(row, 1))))
    else {
        return HashMap::new();
    };
    rows.flatten().filter_map(|(id, time)| Some((id?, time?))).collect()
}

// MARK: - Antigravity

/// Antigravity keeps no transcript of a subagent's own: the parent's `invoke_subagent` calls
/// (role, type) and the results they got are all there is. A call without a result runs.
fn agy(cache: &mut ParentCache, parent: &AgentTranscriptSource, home: &Path, now: Date) -> Vec<Discovered> {
    let agy = cache.agy.get_or_insert_with(|| AgyParent {
        follower: TranscriptFollower::new(parent.clone(), home, || Box::new(AgyTranscriptDecoder::new())),
        found: Vec::new(),
    });
    if let Some(timeline) = agy.follower.read_appended() {
        agy.found = timeline.items.iter().filter_map(agy_subagent).collect();
    }
    let last_change = agy.follower.watched_path().as_deref().and_then(modified);
    agy.found
        .iter()
        .cloned()
        .map(|mut subagent| {
            if subagent.state.is_running() {
                (subagent.state, subagent.finished_at) =
                    running_unless_stale(last_change.or(subagent.started_at), now);
            }
            subagent
        })
        .collect()
}

fn agy_subagent(item: &AgentTimelineItem) -> Option<Discovered> {
    let TimelineItemKind::Tool(call) = &item.kind else { return None };
    if call.name != "Subagent" {
        return None;
    }
    let state = match call.state {
        ToolCallState::Running => SubagentState::Running,
        ToolCallState::Succeeded => SubagentState::Done,
        ToolCallState::Failed => SubagentState::Failed,
        ToolCallState::Interrupted => SubagentState::Stopped,
    };
    Some(Discovered {
        id: item.id.clone(),
        name: if call.summary.is_empty() { "Subagent".to_owned() } else { call.summary.clone() },
        agent_type: call.detail.clone(),
        task: None,
        state,
        started_at: item.timestamp,
        finished_at: if state.is_running() { None } else { call.finished_at.or(item.timestamp) },
        source: None,
        outcome: call.output.as_deref().map(first_line).filter(|line| !line.is_empty()),
    })
}

// MARK: - Shared helpers

/// Running, unless nothing it writes changed for [`STALE_AFTER`]: then it stopped at its last
/// change.
fn running_unless_stale(last_activity: Option<Date>, now: Date) -> (SubagentState, Option<Date>) {
    match last_activity {
        Some(last) if !within(last, now, STALE_AFTER) => (SubagentState::Stopped, Some(last)),
        _ => (SubagentState::Running, None),
    }
}

/// `then` lies at most `limit` before `now`; a time after `now` (clock skew) counts as within.
pub(super) fn within(then: Date, now: Date, limit: Duration) -> bool {
    (now - then).to_std().ok().is_none_or(|elapsed| elapsed <= limit)
}

fn followed(format: AgentTranscriptFormat, id: &str, path: &Path) -> AgentTranscriptSource {
    AgentTranscriptSource {
        format,
        conversation_id: id.to_owned(),
        path: Some(path.to_string_lossy().into_owned()),
    }
}

/// A JSON Lines file name without its `.jsonl`.
fn stem(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()?.strip_suffix(".jsonl").filter(|stem| !stem.is_empty())
}

fn date(time: SystemTime) -> Date {
    DateTime::<Utc>::from(time)
}

fn modified(path: &Path) -> Option<Date> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().map(date)
}

fn non_empty(value: Option<&str>) -> Option<String> {
    value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// What a prompt asks, in one line: its first line that is not a Markdown heading (`# Target`
/// says nothing), else its first line.
fn task_line(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .map(first_line)
        .unwrap_or_else(|| first_line(text.trim_start().trim_start_matches(['#', ' '])));
    (!line.is_empty()).then_some(line)
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The first `limit` bytes, or the whole file when it is shorter.
fn read_head(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path).ok()?.take(limit).read_to_end(&mut data).ok()?;
    Some(data)
}

/// Searches the end of `path` backwards for the newest line holding one of `needles` that
/// `decide` reads a state from, widening through [`TAIL_WINDOWS`] and reading each byte once.
fn scan_tail(path: &Path, needles: &[&[u8]], decide: impl Fn(&Object) -> Option<Tail>) -> Tail {
    let Ok(mut file) = File::open(path) else { return Tail::Unknown };
    let Ok(size) = file.seek(SeekFrom::End(0)) else { return Tail::Unknown };
    // Where the lines a narrower window already examined start.
    let mut examined = size;
    for window in TAIL_WINDOWS {
        let start = size.saturating_sub(window);
        if start >= examined {
            continue;
        }
        let data = read_range(&mut file, start, examined);
        let cut = start > 0;
        for line in complete_lines(&data, cut).into_iter().rev() {
            if !needles.iter().any(|needle| contains(line, needle)) {
                continue;
            }
            if let Some(tail) = parse_object(line).and_then(|record| decide(&record)) {
                return tail;
            }
        }
        if !cut {
            break;
        }
        // A window inside one long line examined nothing; the next one reads it again.
        if let Some(newline) = data.iter().position(|&b| b == b'\n') {
            examined = start + newline as u64 + 1;
        }
    }
    Tail::Unknown
}

fn read_range(file: &mut File, start: u64, end: u64) -> Vec<u8> {
    let mut data = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err()
        || file.take(end.saturating_sub(start)).read_to_end(&mut data).is_err()
    {
        return Vec::new();
    }
    data
}

/// The newline-terminated, non-empty lines of `data`; when `cut`, its first line started before
/// it and is left out.
fn complete_lines(data: &[u8], cut: bool) -> Vec<&[u8]> {
    let Some(last_newline) = data.iter().rposition(|&b| b == b'\n') else { return Vec::new() };
    let mut lines = data[..last_newline].split(|&b| b == b'\n');
    if cut {
        lines.next();
    }
    lines.filter(|line| !line.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Date {
        crate::timeline::parse_date(text).expect("date")
    }

    #[test]
    fn a_running_subagent_untouched_for_half_an_hour_stopped_at_its_last_change() {
        let now = at("2026-12-01T12:00:00Z");
        assert_eq!(
            running_unless_stale(Some(at("2026-12-01T11:45:00Z")), now),
            (SubagentState::Running, None)
        );
        let last = at("2026-12-01T11:29:00Z");
        assert_eq!(running_unless_stale(Some(last), now), (SubagentState::Stopped, Some(last)));
        assert_eq!(running_unless_stale(None, now), (SubagentState::Running, None));
    }

    #[test]
    fn a_task_line_skips_markdown_headings() {
        assert_eq!(task_line("# Target\n\nMap the sidebar\nmore").as_deref(), Some("Map the sidebar"));
        assert_eq!(task_line("## Only a heading").as_deref(), Some("Only a heading"));
        assert_eq!(task_line("  \n"), None);
    }

    #[test]
    fn hermes_end_reasons_tell_failed_and_stopped_runs_from_finished_ones() {
        assert_eq!(hermes_end_state(Some("agent_close")), SubagentState::Done);
        assert_eq!(hermes_end_state(Some("tool_error")), SubagentState::Failed);
        assert_eq!(hermes_end_state(Some("startup_orphan_reap")), SubagentState::Stopped);
        assert_eq!(hermes_end_state(None), SubagentState::Done);
    }
}
