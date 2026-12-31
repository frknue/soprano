//! The chat's turns as the rows the timeline shows (`TimelineRows.swift`, ported from Soprano
//! Agents): user messages, "Working for" / "Worked for …" folds, answers, work groups and
//! entries, a diff row per changed file, approvals, errors, notices, changed-files cards and
//! queued messages.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use soprano_agents::{
    ApprovalRequest, ChangedFileStat, ChatThread, Date, FileChange, FileChangeKind, Turn, TurnItem,
    TurnItemKind, TurnItemStatus, TurnStatus, UserMessage, turn_duration_text,
};
use soprano_ui::IconName;

use crate::attachments::{Attachment, split_message_attachments};
use crate::changed_file_tree::{self, ChangedFileTreeRow};
use crate::work_log::{self, WorkLogEntry, WorkLogKind};

/// What the person opened or closed in the timeline. Ids are turn, group and item ids.
///
/// `turns`, `groups` and `diffs` hold what the person toggled away from the work log's default:
/// closed in the minimal work log (the default), open in the detailed one (`detailed`). Read
/// them through [`is_turn_open`](Self::is_turn_open) and friends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimelineExpansion {
    /// Finished turns whose "Worked for …" fold was toggled.
    pub turns: HashSet<String>,
    /// Work groups (and live work rows) that were toggled.
    pub groups: HashSet<String>,
    /// Work entries showing their output.
    pub entries: HashSet<String>,
    /// Long user messages shown in full.
    pub messages: HashSet<String>,
    /// Changed-files cards shown open (collapsed by default), keyed by turn id.
    pub changed_files: HashSet<String>,
    /// Changed-files cards: turn id → closed folder paths.
    pub closed_folders: HashMap<String, HashSet<String>>,
    /// File diffs ([`FileDiffRowModel::id`]) that were toggled.
    pub diffs: HashSet<String>,
    /// The detailed work log: folds, work groups and file diffs open by default.
    pub detailed: bool,
}

/// The sets read against the work log's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpansionSet {
    Turns,
    Groups,
    Entries,
    Messages,
    ChangedFiles,
    Diffs,
}

impl TimelineExpansion {
    pub fn minimal() -> Self {
        Self::default()
    }

    pub fn detailed() -> Self {
        Self { detailed: true, ..Self::default() }
    }

    pub fn is_turn_open(&self, turn_id: &str) -> bool {
        self.turns.contains(turn_id) != self.detailed
    }

    pub fn is_group_open(&self, group_id: &str) -> bool {
        self.groups.contains(group_id) != self.detailed
    }

    pub fn is_diff_open(&self, diff_id: &str) -> bool {
        self.diffs.contains(diff_id) != self.detailed
    }

    pub fn set_mut(&mut self, set: ExpansionSet) -> &mut HashSet<String> {
        match set {
            ExpansionSet::Turns => &mut self.turns,
            ExpansionSet::Groups => &mut self.groups,
            ExpansionSet::Entries => &mut self.entries,
            ExpansionSet::Messages => &mut self.messages,
            ExpansionSet::ChangedFiles => &mut self.changed_files,
            ExpansionSet::Diffs => &mut self.diffs,
        }
    }

    /// Flips `id` in `set`.
    pub fn toggle(&mut self, set: ExpansionSet, id: &str) {
        let ids = self.set_mut(set);
        if !ids.remove(id) {
            ids.insert(id.to_owned());
        }
    }

    /// Opens or closes `id` in a set read against the default (`Turns`, `Groups`, `Diffs`).
    pub fn set(&mut self, set: ExpansionSet, id: &str, open: bool) {
        let detailed = self.detailed;
        let ids = self.set_mut(set);
        if open != detailed {
            ids.insert(id.to_owned());
        } else {
            ids.remove(id);
        }
    }

    /// Opens `id` in any set; `true` when it was closed.
    pub fn open(&mut self, set: ExpansionSet, id: &str) -> bool {
        match set {
            // Entries, messages and changed-files cards are open while listed, whatever the
            // work log's default.
            ExpansionSet::Entries | ExpansionSet::Messages | ExpansionSet::ChangedFiles => {
                self.set_mut(set).insert(id.to_owned())
            }
            ExpansionSet::Turns | ExpansionSet::Groups | ExpansionSet::Diffs => {
                let was_open = match set {
                    ExpansionSet::Turns => self.is_turn_open(id),
                    ExpansionSet::Groups => self.is_group_open(id),
                    _ => self.is_diff_open(id),
                };
                self.set(set, id, true);
                !was_open
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserRowModel {
    pub message: UserMessage,
    /// The turn this message started; `None` for steers.
    pub turn_id: Option<String>,
    pub expanded: bool,
    /// Pre-parsed body when trailing attachment paths were split off (`None` = use `message.text`).
    pub(crate) parsed_body: Option<Arc<str>>,
    /// Pre-parsed attachments extracted from trailing path lines once when the row is built.
    pub(crate) parsed_attachments: Arc<[Attachment]>,
}

impl UserRowModel {
    pub(crate) fn new(message: UserMessage, turn_id: Option<String>, expanded: bool) -> Self {
        let (body, attachments) = split_message_attachments(&message.text);
        let parsed_body = (!attachments.is_empty()).then(|| Arc::<str>::from(body));
        let parsed_attachments = Arc::<[Attachment]>::from(attachments);
        Self { message, turn_id, expanded, parsed_body, parsed_attachments }
    }

    pub(crate) fn body(&self) -> &str {
        self.parsed_body.as_deref().unwrap_or(&self.message.text)
    }

    pub(crate) fn attachments(&self) -> &[Attachment] {
        &self.parsed_attachments
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoldRowModel {
    pub turn_id: String,
    pub label: String,
    pub date: Option<Date>,
    pub expanded: bool,
}

/// Precomputed changed-file tree built once per [`ChangedFilesModel`] instead of rebuilding
/// and sorting on every frame in `render_card`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CachedChangedFileTree {
    pub rows: Vec<ChangedFileTreeRow>,
    pub directory_paths: HashSet<String>,
    pub has_directories: bool,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Clone, Debug)]
pub struct ChangedFilesModel {
    pub turn_id: String,
    pub files: Vec<ChangedFileStat>,
    pub expanded: bool,
    pub closed_folders: HashSet<String>,
    pub(crate) tree: Arc<CachedChangedFileTree>,
}

impl PartialEq for ChangedFilesModel {
    fn eq(&self, other: &Self) -> bool {
        self.turn_id == other.turn_id
            && self.files == other.files
            && self.expanded == other.expanded
            && self.closed_folders == other.closed_folders
    }
}

impl Eq for ChangedFilesModel {}

impl ChangedFilesModel {
    pub fn new(
        turn_id: String,
        files: Vec<ChangedFileStat>,
        expanded: bool,
        closed_folders: HashSet<String>,
    ) -> Self {
        let additions = files.iter().map(|f| f.additions).sum();
        let deletions = files.iter().map(|f| f.deletions).sum();
        let (rows, directory_paths, has_directories) = if expanded {
            let nodes = changed_file_tree::build(&files);
            let rows = changed_file_tree::rows(&nodes, &closed_folders);
            let directory_paths: HashSet<String> =
                changed_file_tree::directory_paths(&nodes).into_iter().collect();
            let has_directories = !directory_paths.is_empty();
            (rows, directory_paths, has_directories)
        } else {
            (Vec::new(), HashSet::new(), false)
        };
        let tree =
            Arc::new(CachedChangedFileTree { rows, directory_paths, has_directories, additions, deletions });
        Self { turn_id, files, expanded, closed_folders, tree }
    }

    pub fn additions(&self) -> usize {
        self.tree.additions
    }

    pub fn deletions(&self) -> usize {
        self.tree.deletions
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistantRowModel {
    pub item_id: String,
    pub text: String,
    pub is_streaming: bool,
    /// A complete answer, or the finished turn's last message: copy button and timestamp below it.
    pub show_meta: bool,
    pub date: Option<Date>,
    pub changed_files: Option<ChangedFilesModel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkGroupRowModel {
    pub group_id: String,
    pub summary: String,
    pub icon: IconName,
    pub failed: bool,
    pub expanded: bool,
    pub date: Option<Date>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkEntryRowModel {
    pub entry: WorkLogEntry,
    /// Part of an expanded group (no own vertical padding).
    pub grouped: bool,
    pub expanded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveWorkRowModel {
    pub group_id: String,
    pub entry: WorkLogEntry,
    /// Latest reasoning line, shown above the live row (up to 4 lines).
    pub thought: Option<String>,
    pub expanded: bool,
    /// A tool is still running (or the last one succeeded): the label shimmers.
    pub active: bool,
}

/// One file an edit or write touched: a header line ("Edited Sources/App.swift  +12 −3") that
/// opens its diff. A running call shows the code as the model writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDiffRowModel {
    /// The item id and the file's index in it: the row's expansion key.
    pub id: String,
    pub change: FileChange,
    pub status: TurnItemStatus,
    pub date: Option<Date>,
    pub expanded: bool,
    /// Part of an expanded group (no own vertical padding).
    pub grouped: bool,
}

impl FileDiffRowModel {
    pub fn is_active(&self) -> bool {
        self.status.is_active()
    }

    pub fn can_expand(&self) -> bool {
        self.change.diff.as_deref().is_some_and(|d| !d.is_empty())
    }

    /// The path the diff shows: the destination of a move.
    pub fn shown_path(&self) -> &str {
        self.change.move_path.as_deref().unwrap_or(&self.change.path)
    }

    /// "Editing App.swift", "Wrote App.swift", "Edit failed: App.swift".
    pub fn label(&self) -> String {
        let path = match &self.change.move_path {
            Some(destination) => format!("{} → {destination}", self.change.path),
            None => self.change.path.clone(),
        };
        let wrote = self.change.is_full_content == Some(true);
        let verb = match (self.status, self.change.kind) {
            (TurnItemStatus::Pending | TurnItemStatus::Running, FileChangeKind::Add) => "Writing",
            (TurnItemStatus::Pending | TurnItemStatus::Running, _) => {
                if wrote {
                    "Writing"
                } else {
                    "Editing"
                }
            }
            (TurnItemStatus::Failed, _) => {
                if wrote {
                    "Write failed:"
                } else {
                    "Edit failed:"
                }
            }
            (TurnItemStatus::Declined, _) => "Declined",
            (TurnItemStatus::Interrupted, _) => {
                if wrote {
                    "Stopped writing"
                } else {
                    "Stopped editing"
                }
            }
            (TurnItemStatus::Completed, FileChangeKind::Add) => "Created",
            (TurnItemStatus::Completed, FileChangeKind::Delete) => "Deleted",
            (TurnItemStatus::Completed, FileChangeKind::Move) => "Moved",
            (TurnItemStatus::Completed, FileChangeKind::Update) => {
                if wrote {
                    "Wrote"
                } else {
                    "Edited"
                }
            }
        };
        format!("{verb} {path}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineRowContent {
    User(UserRowModel),
    Fold(FoldRowModel),
    Working {
        started_at: Option<Date>,
        stopping: bool,
    },
    Assistant(AssistantRowModel),
    WorkGroup(WorkGroupRowModel),
    WorkEntry(WorkEntryRowModel),
    FileDiff(FileDiffRowModel),
    LiveWork(LiveWorkRowModel),
    Thinking,
    Approval(ApprovalRequest),
    Error {
        message: String,
        date: Option<Date>,
    },
    Notice {
        text: String,
    },
    ChangedFiles(ChangedFilesModel),
    Queued(UserMessage),
    /// The empty chat: what it says while the agent starts or waits for the first message.
    Empty(String),
}

impl TimelineRowContent {
    /// Rows of the work log: adjacent ones sit flush.
    pub fn is_work_log(&self) -> bool {
        matches!(
            self,
            Self::WorkGroup(_)
                | Self::WorkEntry(_)
                | Self::FileDiff(_)
                | Self::LiveWork(_)
                | Self::Thinking
                | Self::Approval(_)
        )
    }
}

/// One row of the timeline: a stable id (reuse, scroll anchoring) and its content.
#[derive(Clone, Debug, PartialEq)]
pub struct TimelineRow {
    pub id: String,
    pub content: TimelineRowContent,
    /// Space under the row, per row kind.
    pub bottom_spacing: f32,
}

impl TimelineRow {
    fn new(id: String, content: TimelineRowContent) -> Self {
        Self { id, content, bottom_spacing: 0.0 }
    }

    /// A message that started a turn (the dashboard's `[` / `]` jump between them).
    pub fn is_turn_message(&self) -> bool {
        matches!(&self.content, TimelineRowContent::User(model) if model.turn_id.is_some())
    }

    /// Whether this row's visible text matches `needle_lower` (already lowercased, non-empty).
    pub fn matches_query(&self, needle_lower: &str) -> bool {
        let has = |text: &str| text.to_lowercase().contains(needle_lower);
        let opt = |text: Option<&str>| text.is_some_and(has);
        match &self.content {
            TimelineRowContent::User(model) => has(&model.message.text),
            TimelineRowContent::Assistant(model) => {
                has(&model.text)
                    || model.changed_files.as_ref().is_some_and(|cf| cf.files.iter().any(|f| has(&f.path)))
            }
            TimelineRowContent::WorkGroup(model) => has(&model.summary),
            TimelineRowContent::WorkEntry(model) => {
                has(&model.entry.label)
                    || opt(model.entry.detail.as_deref())
                    || opt(model.entry.body.as_deref())
                    || model.entry.changed_files.iter().any(|p| has(p))
            }
            TimelineRowContent::FileDiff(model) => {
                has(&model.change.path)
                    || opt(model.change.move_path.as_deref())
                    || opt(model.change.diff.as_deref())
            }
            TimelineRowContent::LiveWork(model) => {
                has(&model.entry.label) || opt(model.entry.detail.as_deref()) || opt(model.thought.as_deref())
            }
            TimelineRowContent::Approval(req) => has(&req.detail) || opt(req.reason.as_deref()),
            TimelineRowContent::Error { message, .. } => has(message),
            TimelineRowContent::Notice { text } => has(text),
            TimelineRowContent::ChangedFiles(model) => model.files.iter().any(|f| has(&f.path)),
            TimelineRowContent::Queued(message) => has(&message.text),
            TimelineRowContent::Fold(_)
            | TimelineRowContent::Working { .. }
            | TimelineRowContent::Thinking
            | TimelineRowContent::Empty(_) => false,
        }
    }
}

/// Indices into `rows` matching `query` (case-insensitive substring match). Empty for blank queries.
pub fn find_matching_rows(rows: &[TimelineRow], query: &str) -> Vec<usize> {
    let Some(needle) = find_needle(query) else { return Vec::new() };
    rows.iter().enumerate().filter_map(|(index, row)| row.matches_query(&needle).then_some(index)).collect()
}

fn find_needle(query: &str) -> Option<String> {
    let trimmed = query.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
}

/// One Find-in-Chat match: a row of the fully open timeline and what has to open for its match
/// to show in the timeline as the person left it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FindHit {
    pub row_id: String,
    /// In order: the turn's fold, the work group, then the entry, diff or message itself.
    pub reveal: Vec<(ExpansionSet, String)>,
}

/// The rows matching `query` in the timeline with every fold, group, entry, diff and message
/// open, so work behind a closed "Worked for …" fold or group is found too. `shown` are the rows
/// on screen under `expansion`.
pub fn find_hits(
    thread: &ChatThread,
    expansion: &TimelineExpansion,
    shown: &[TimelineRow],
    query: &str,
) -> Vec<FindHit> {
    let Some(needle) = find_needle(query) else { return Vec::new() };
    // A running turn's last group in the minimal work log is its live row, never a header.
    let live_rows: HashMap<&str, &str> = shown
        .iter()
        .filter_map(|row| match &row.content {
            TimelineRowContent::LiveWork(model) => Some((model.group_id.as_str(), row.id.as_str())),
            _ => None,
        })
        .collect();
    let shown: HashSet<&str> = shown.iter().map(|row| row.id.as_str()).collect();
    // Entries, messages and changed-files cards only change how a row draws, not which rows
    // there are.
    let open = TimelineExpansion {
        changed_files: expansion.changed_files.clone(),
        closed_folders: expansion.closed_folders.clone(),
        ..TimelineExpansion::detailed()
    };
    let mut hits = Vec::new();
    let mut add = |row: &TimelineRow, structure: Vec<(ExpansionSet, String)>| {
        if !row.matches_query(&needle) {
            return;
        }
        let row_id = match &row.content {
            TimelineRowContent::WorkGroup(model) if !shown.contains(row.id.as_str()) => {
                live_rows.get(model.group_id.as_str()).map_or(row.id.as_str(), |live| *live)
            }
            _ => row.id.as_str(),
        };
        let mut reveal = if shown.contains(row_id) { Vec::new() } else { structure };
        reveal.extend(hidden_match(row, &needle, expansion));
        hits.push(FindHit { row_id: row_id.to_owned(), reveal });
    };
    for row in &preamble_rows(thread) {
        add(row, Vec::new());
    }
    for turn in &thread.turns {
        let mut rows = Vec::new();
        TurnRows::new(turn, &open, &mut rows).append();
        let fold_closed =
            !expansion.is_turn_open(&turn.id) && shown.contains(format!("fold:{}", turn.id).as_str());
        let mut group: Option<&str> = None;
        for row in &rows {
            // The group a step belongs to: the header above a grouped step; a lone step is a
            // group of one, shown as the live row while its turn runs in the minimal work log.
            let step_group = match &row.content {
                TimelineRowContent::WorkGroup(model) => {
                    group = Some(&model.group_id);
                    None
                }
                TimelineRowContent::WorkEntry(WorkEntryRowModel { grouped: true, .. })
                | TimelineRowContent::FileDiff(FileDiffRowModel { grouped: true, .. }) => {
                    group.map(str::to_owned)
                }
                TimelineRowContent::WorkEntry(model) => {
                    group = None;
                    Some(format!("group:{}", model.entry.id))
                }
                TimelineRowContent::FileDiff(model) => {
                    group = None;
                    model.id.rsplit_once(':').map(|(item, _)| format!("group:{item}"))
                }
                _ => {
                    group = None;
                    None
                }
            };
            let mut structure = Vec::new();
            if fold_closed {
                structure.push((ExpansionSet::Turns, turn.id.clone()));
            }
            if let Some(group_id) = step_group.filter(|id| !expansion.is_group_open(id)) {
                structure.push((ExpansionSet::Groups, group_id));
            }
            add(row, structure);
        }
    }
    for row in &queued_rows(&thread.queue) {
        add(row, Vec::new());
    }
    hits
}

/// What to open when `row` matches only in text its closed state hides: a step's output, a
/// diff's code, the folded end of a long message.
fn hidden_match(
    row: &TimelineRow,
    needle: &str,
    expansion: &TimelineExpansion,
) -> Option<(ExpansionSet, String)> {
    let has = |text: &str| text.to_lowercase().contains(needle);
    let opt = |text: Option<&str>| text.is_some_and(has);
    match &row.content {
        TimelineRowContent::WorkEntry(model) => {
            let entry = &model.entry;
            let header = has(&entry.label)
                || opt(entry.detail.as_deref())
                || entry.changed_files.iter().any(|p| has(p));
            (!header && !expansion.entries.contains(&entry.id) && opt(entry.body.as_deref()))
                .then(|| (ExpansionSet::Entries, entry.id.clone()))
        }
        TimelineRowContent::FileDiff(model) => {
            let header = has(&model.change.path) || opt(model.change.move_path.as_deref());
            (!header && !expansion.is_diff_open(&model.id) && opt(model.change.diff.as_deref()))
                .then(|| (ExpansionSet::Diffs, model.id.clone()))
        }
        TimelineRowContent::User(model) => {
            let id = &model.message.id;
            (!expansion.messages.contains(id) && match_below_fold(&model.message.text, needle))
                .then(|| (ExpansionSet::Messages, id.clone()))
        }
        TimelineRowContent::Assistant(model) => model.changed_files.as_ref().and_then(|cf| {
            let matches_files = cf.files.iter().any(|f| has(&f.path));
            (!has(&model.text) && matches_files && !expansion.changed_files.contains(&cf.turn_id))
                .then(|| (ExpansionSet::ChangedFiles, cf.turn_id.clone()))
        }),
        TimelineRowContent::ChangedFiles(model) => (!expansion.changed_files.contains(&model.turn_id))
            .then(|| (ExpansionSet::ChangedFiles, model.turn_id.clone())),
        _ => None,
    }
}

/// Whether the first match of `needle` sits where a long message's bubble cuts off (176 px,
/// about seven lines) rather than in the part it always shows.
fn match_below_fold(text: &str, needle: &str) -> bool {
    let lower = text.to_lowercase();
    lower.find(needle).is_some_and(|at| at > 400 || lower[..at].matches('\n').count() >= 6)
}

/// Fold label: "Worked for 3m 12s", "You stopped after 12s"; "Worked" for a replayed turn.
pub fn fold_label(turn: &Turn) -> String {
    let interrupted = turn.status == TurnStatus::Interrupted;
    let Some(seconds) = turn.started_at.and_then(|start| turn.duration_seconds(start)) else {
        return if interrupted { "You stopped".into() } else { "Worked".into() };
    };
    let duration = turn_duration_text(seconds);
    if interrupted { format!("You stopped after {duration}") } else { format!("Worked for {duration}") }
}

/// Thread → timeline rows:
///
/// - Each turn: the user message, then "Working for" while it runs ("Stopping…" once Stop was
///   pressed, without "Thinking"), or a "Worked for …" fold when it finished (it hides
///   commentary and work, never an answer or a card).
/// - Consecutive tool items form a work group: one summary row ("Read 2 files and ran 1
///   command"), or a single entry row when the group holds one tool call. A file change shows
///   as one diff row per file.
/// - By default (the minimal work log) folds, groups and diffs start closed and a running turn's
///   trailing group collapses to one live row; clicking any of them opens it. The detailed work
///   log opens folds, groups and diffs by default; a running turn's trailing group then shows
///   like any open group, its running step shimmering.
/// - "Thinking" ends a running turn that shows no live tool, waits on nobody and has not just
///   answered.
/// - The turn's answer carries the changed-files card, computed from its edits.
/// - Steers sit at the time they were sent; queued messages close the thread.
pub fn timeline_rows(
    thread: &ChatThread,
    empty_text: &str,
    expansion: &TimelineExpansion,
) -> Vec<TimelineRow> {
    timeline_rows_with_dividers(thread, empty_text, expansion, &[])
}

/// [`timeline_rows`] with optional handoff divider notices placed after the specified 1-based
/// turn counts (`(turn_count, label)`).
pub fn timeline_rows_with_dividers(
    thread: &ChatThread,
    empty_text: &str,
    expansion: &TimelineExpansion,
    dividers: &[(usize, String)],
) -> Vec<TimelineRow> {
    let mut rows = preamble_rows(thread);
    if thread.turns.is_empty() && thread.queue.is_empty() && rows.is_empty() {
        if empty_text.is_empty() {
            return Vec::new();
        }
        return vec![TimelineRow::new("empty".into(), TimelineRowContent::Empty(empty_text.to_owned()))];
    }
    for (index, turn) in thread.turns.iter().enumerate() {
        TurnRows::new(turn, expansion, &mut rows).append();
        let completed = index + 1;
        for (div_ix, (after, label)) in dividers.iter().enumerate() {
            if *after == completed {
                rows.push(divider(*after, div_ix, label));
            }
        }
    }
    rows.extend(queued_rows(&thread.queue));
    apply_spacing(&mut rows);
    rows
}

/// Everything before this turn has already been laid out. A live update rebuilds
/// the former last turn (which may just have finished), newer turns and the queue.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LivePrefix {
    revision: u64,
    turn: usize,
    row: usize,
}

/// The session's current rows starting at the returned absolute row index.
/// Handoffs replace the builder, giving the new session its own history revision.
pub(crate) fn live_rows(
    prefix: &mut Option<LivePrefix>,
    thread: &ChatThread,
    revision: u64,
    archived: &[crate::source::ArchivedSegment],
    queue: &[UserMessage],
    expansion: &TimelineExpansion,
) -> (usize, Vec<TimelineRow>) {
    let (start, first, mut rows) = match *prefix {
        Some(prev) if prev.revision == revision && prev.turn < thread.turns.len() => {
            (prev.row, prev.turn, Vec::new())
        }
        _ => {
            let mut rows = preamble_rows(thread);
            let mut after = 0;
            for (index, segment) in archived.iter().enumerate() {
                for turn in &segment.turns {
                    TurnRows::new(turn, expansion, &mut rows).append();
                }
                after += segment.turns.len();
                rows.push(divider(after, index, &segment.divider_label));
            }
            (0, 0, rows)
        }
    };
    *prefix = None;
    for (offset, turn) in thread.turns[first..].iter().enumerate() {
        *prefix = Some(LivePrefix { revision, turn: first + offset, row: start + rows.len() });
        TurnRows::new(turn, expansion, &mut rows).append();
    }
    rows.extend(queued_rows(queue));
    apply_spacing(&mut rows);
    (start, rows)
}

fn divider(after: usize, index: usize, label: &str) -> TimelineRow {
    TimelineRow::new(
        format!("handoff-divider:{after}:{index}"),
        TimelineRowContent::Notice { text: label.to_owned() },
    )
}

/// Errors and notices before the first turn.
fn preamble_rows(thread: &ChatThread) -> Vec<TimelineRow> {
    thread
        .preamble
        .iter()
        .filter_map(|item| match &item.kind {
            TurnItemKind::Error { message } => Some(TimelineRow::new(
                format!("error:{}", item.id),
                TimelineRowContent::Error { message: message.clone(), date: item.started_at },
            )),
            TurnItemKind::Notice { text } => Some(TimelineRow::new(
                format!("notice:{}", item.id),
                TimelineRowContent::Notice { text: text.clone() },
            )),
            _ => None,
        })
        .collect()
}

fn queued_rows(queue: &[UserMessage]) -> Vec<TimelineRow> {
    queue
        .iter()
        .map(|queued| {
            TimelineRow::new(format!("queued:{}", queued.id), TimelineRowContent::Queued(queued.clone()))
        })
        .collect()
}

enum Piece<'a> {
    Item(&'a TurnItem),
    Steer(&'a UserMessage),
}

/// Building one turn's rows; the Swift nested `flushGroup` closure's state.
struct TurnRows<'a> {
    turn: &'a Turn,
    expansion: &'a TimelineExpansion,
    rows: &'a mut Vec<TimelineRow>,
    is_running: bool,
    group: Vec<WorkLogEntry>,
    has_live_activity: bool,
}

impl<'a> TurnRows<'a> {
    fn new(turn: &'a Turn, expansion: &'a TimelineExpansion, rows: &'a mut Vec<TimelineRow>) -> Self {
        Self {
            turn,
            expansion,
            rows,
            is_running: turn.is_running(),
            group: Vec::new(),
            has_live_activity: false,
        }
    }

    fn push(&mut self, id: String, content: TimelineRowContent) {
        self.rows.push(TimelineRow::new(id, content));
    }

    fn append(mut self) {
        let turn = self.turn;
        let expansion = self.expansion;
        let is_running = self.is_running;
        if !turn.user_message.text.is_empty() {
            self.push(
                format!("user:{}", turn.user_message.id),
                TimelineRowContent::User(UserRowModel::new(
                    turn.user_message.clone(),
                    Some(turn.id.clone()),
                    expansion.messages.contains(&turn.user_message.id),
                )),
            );
        }

        let terminal_id = turn
            .items
            .iter()
            .rev()
            .find(|i| matches!(i.kind, TurnItemKind::AssistantMessage { .. }))
            .map(|i| i.id.clone());
        let terminal_index = terminal_id
            .as_ref()
            .and_then(|id| turn.items.iter().position(|i| &i.id == id))
            .unwrap_or(turn.items.len());

        // Which items the closed fold hides.
        let mut hidden: HashSet<&str> = HashSet::new();
        if !is_running && turn.status != TurnStatus::Failed {
            for (index, item) in turn.items.iter().enumerate() {
                if hides_in_fold(item, index, terminal_index, terminal_id.as_deref()) {
                    hidden.insert(&item.id);
                }
            }
        }
        let fold_open = expansion.is_turn_open(&turn.id);
        if is_running {
            self.push(
                format!("working:{}", turn.id),
                TimelineRowContent::Working {
                    started_at: turn.started_at,
                    stopping: turn.stop_requested_at.is_some(),
                },
            );
        } else if !hidden.is_empty() {
            self.push(
                format!("fold:{}", turn.id),
                TimelineRowContent::Fold(FoldRowModel {
                    turn_id: turn.id.clone(),
                    label: fold_label(turn),
                    date: turn.started_at,
                    expanded: fold_open,
                }),
            );
        }

        let files = if is_running { Vec::new() } else { turn.changed_files() };
        let changed_files = (!files.is_empty()).then(|| {
            ChangedFilesModel::new(
                turn.id.clone(),
                files,
                expansion.changed_files.contains(&turn.id),
                expansion.closed_folders.get(&turn.id).cloned().unwrap_or_default(),
            )
        });
        let mut placed_changed_files = false;

        let shown: Vec<&TurnItem> =
            turn.items.iter().filter(|i| fold_open || !hidden.contains(i.id.as_str())).collect();
        let mut waits_on_user = false;
        let mut answered = false;

        for piece in interleave(&shown, &turn.steers) {
            match piece {
                Piece::Steer(message) => {
                    self.flush_group(false);
                    answered = false;
                    self.push(
                        format!("user:{}", message.id),
                        TimelineRowContent::User(UserRowModel::new(
                            message.clone(),
                            None,
                            expansion.messages.contains(&message.id),
                        )),
                    );
                }
                Piece::Item(item) => {
                    answered = false;
                    match &item.kind {
                        TurnItemKind::AssistantMessage { text, is_final } => {
                            self.flush_group(false);
                            answered = *is_final;
                            let is_terminal = Some(&item.id) == terminal_id.as_ref() && !is_running;
                            let mut card = None;
                            if is_terminal && changed_files.is_some() {
                                card = changed_files.clone();
                                placed_changed_files = true;
                            }
                            self.push(
                                format!("assistant:{}", item.id),
                                TimelineRowContent::Assistant(AssistantRowModel {
                                    item_id: item.id.clone(),
                                    text: text.clone(),
                                    is_streaming: item.status.is_active() && is_running,
                                    show_meta: is_terminal || (*is_final && !item.status.is_active()),
                                    date: item.completed_at.or(item.started_at),
                                    changed_files: card,
                                }),
                            );
                        }
                        TurnItemKind::Error { message } => {
                            self.flush_group(false);
                            self.push(
                                format!("error:{}", item.id),
                                TimelineRowContent::Error { message: message.clone(), date: item.started_at },
                            );
                        }
                        TurnItemKind::Notice { text } => {
                            self.flush_group(false);
                            self.push(
                                format!("notice:{}", item.id),
                                TimelineRowContent::Notice { text: text.clone() },
                            );
                        }
                        TurnItemKind::Approval(request) if request.decision.is_none() => {
                            self.flush_group(false);
                            if is_running {
                                waits_on_user = true;
                            }
                            self.push(
                                format!("approval:{}", item.id),
                                TimelineRowContent::Approval(request.clone()),
                            );
                        }
                        TurnItemKind::UserInput(request) => {
                            self.flush_group(false);
                            if is_running && request.answers.is_none() && !request.dismissed {
                                waits_on_user = true;
                            }
                            if let Some(entry) = work_log::entry(item) {
                                let expanded = expansion.entries.contains(&item.id);
                                self.push(
                                    format!("entry:{}", item.id),
                                    TimelineRowContent::WorkEntry(WorkEntryRowModel {
                                        entry,
                                        grouped: false,
                                        expanded,
                                    }),
                                );
                            }
                        }
                        _ => {
                            if let Some(entry) = work_log::entry(item)
                                && entry.is_visible()
                            {
                                self.group.push(entry);
                            }
                        }
                    }
                }
            }
        }
        self.flush_group(true);

        if turn.status == TurnStatus::Failed
            && let Some(failure) = &turn.failure_message
        {
            self.push(
                format!("failure:{}", turn.id),
                TimelineRowContent::Error {
                    message: failure.clone(),
                    date: turn.completed_at.or(turn.started_at),
                },
            );
        }
        if let Some(changed_files) = changed_files
            && !placed_changed_files
        {
            self.push(format!("files:{}", turn.id), TimelineRowContent::ChangedFiles(changed_files));
        }
        if is_running
            && !self.has_live_activity
            && !waits_on_user
            && !answered
            && turn.stop_requested_at.is_none()
        {
            self.push(format!("thinking:{}", turn.id), TimelineRowContent::Thinking);
        }
    }

    fn flush_group(&mut self, trailing: bool) {
        if self.group.is_empty() {
            return;
        }
        let group = std::mem::take(&mut self.group);
        let expansion = self.expansion;
        let group_id = format!("group:{}", group[0].id);
        let expanded = expansion.is_group_open(&group_id);
        if trailing
            && self.is_running
            && let Some(last) = group.last()
            && !last.is_failed()
        {
            let running = group.iter().rev().find(|e| e.is_active());
            let current = running.unwrap_or(last);
            let detailed = expanded && expansion.detailed;
            // The minimal live row shimmers with the last step too; the detailed steps shimmer
            // only while one runs, else "Thinking" shows the turn is alive.
            let active = running.is_some() || (!detailed && last.status == TurnItemStatus::Completed);
            self.has_live_activity = self.has_live_activity || active;
            if !detailed {
                let thought = group
                    .iter()
                    .rev()
                    .find(|e| {
                        e.kind == WorkLogKind::Reasoning && e.detail.as_deref().is_some_and(|d| !d.is_empty())
                    })
                    .and_then(|e| e.detail.clone());
                let id = format!("live:{}", self.turn.id);
                self.push(
                    id,
                    TimelineRowContent::LiveWork(LiveWorkRowModel {
                        group_id,
                        entry: current.clone(),
                        thought,
                        expanded,
                        active,
                    }),
                );
                if expanded {
                    self.append_entries(&group, true);
                }
                return;
            }
        }
        if group.len() == 1 && group[0].is_tool_like() {
            let entry = &group[0];
            if !entry.file_changes.is_empty() {
                self.append_diffs(entry, false);
                return;
            }
            let expanded = expansion.entries.contains(&entry.id);
            self.push(
                format!("entry:{}", entry.id),
                TimelineRowContent::WorkEntry(WorkEntryRowModel {
                    entry: entry.clone(),
                    grouped: false,
                    expanded,
                }),
            );
            return;
        }
        let failed = group.iter().rev().find(|e| e.is_tool_like()).is_some_and(WorkLogEntry::is_failed);
        self.push(
            group_id.clone(),
            TimelineRowContent::WorkGroup(WorkGroupRowModel {
                group_id,
                summary: work_log::summary(&group),
                icon: work_log::summary_icon(&group),
                failed,
                expanded,
                date: group[0].started_at,
            }),
        );
        if expanded {
            self.append_entries(&group, true);
        }
    }

    /// The steps of a work group: a diff row per changed file, an entry row for everything else.
    fn append_entries(&mut self, entries: &[WorkLogEntry], grouped: bool) {
        for entry in entries {
            if !entry.file_changes.is_empty() {
                self.append_diffs(entry, grouped);
                continue;
            }
            let expanded = self.expansion.entries.contains(&entry.id);
            self.push(
                format!("entry:{}", entry.id),
                TimelineRowContent::WorkEntry(WorkEntryRowModel { entry: entry.clone(), grouped, expanded }),
            );
        }
    }

    fn append_diffs(&mut self, entry: &WorkLogEntry, grouped: bool) {
        for (index, change) in entry.file_changes.iter().enumerate() {
            let id = format!("{}:{index}", entry.id);
            let expanded = self.expansion.is_diff_open(&id);
            self.push(
                format!("diff:{id}"),
                TimelineRowContent::FileDiff(FileDiffRowModel {
                    id,
                    change: change.clone(),
                    status: entry.status,
                    date: entry.started_at,
                    expanded,
                    grouped,
                }),
            );
        }
    }
}

/// The closed fold hides commentary and finished work; it keeps every final answer, the last
/// message, errors, notices, questions, pending approvals and failed work after the last message.
fn hides_in_fold(item: &TurnItem, index: usize, terminal_index: usize, terminal_id: Option<&str>) -> bool {
    match &item.kind {
        TurnItemKind::AssistantMessage { is_final, .. } => !is_final && Some(item.id.as_str()) != terminal_id,
        TurnItemKind::Error { .. } | TurnItemKind::Notice { .. } | TurnItemKind::UserInput(_) => false,
        TurnItemKind::Approval(request) => request.decision.is_some(),
        TurnItemKind::Reasoning { .. }
        | TurnItemKind::Command(_)
        | TurnItemKind::FileChange(_)
        | TurnItemKind::ToolCall(_)
        | TurnItemKind::WebSearch { .. } => {
            if index > terminal_index && item.status == TurnItemStatus::Failed {
                return false;
            }
            work_log::entry(item).is_some_and(|e| e.is_visible())
        }
    }
}

/// Items in order with each steer placed before the first item that started after it.
fn interleave<'a>(items: &[&'a TurnItem], steers: &'a [UserMessage]) -> Vec<Piece<'a>> {
    let mut remaining: Vec<&UserMessage> = steers.iter().collect();
    remaining.sort_by_key(|s| s.created_at);
    let mut remaining = remaining.into_iter().peekable();
    let mut pieces = Vec::new();
    for item in items {
        while let Some(steer) = remaining.next_if(|s| s.created_at <= item.started_at) {
            pieces.push(Piece::Steer(steer));
        }
        pieces.push(Piece::Item(item));
    }
    pieces.extend(remaining.map(Piece::Steer));
    pieces
}

/// Row padding: user messages and cards 16, assistant prose 8 (16 under its meta row), folds 6,
/// work-log rows 8 unless the next row continues the log (then flush; an expanded group's
/// entries end with 4).
fn apply_spacing(rows: &mut [TimelineRow]) {
    for index in 0..rows.len() {
        rows[index].bottom_spacing = spacing_after(&rows[index], rows.get(index + 1));
    }
}

pub(crate) fn spacing_after(row: &TimelineRow, next: Option<&TimelineRow>) -> f32 {
    let continues = next.is_some_and(|next| next.content.is_work_log());
    match &row.content {
        TimelineRowContent::User(_) | TimelineRowContent::ChangedFiles(_) => 16.0,
        TimelineRowContent::Fold(_) | TimelineRowContent::Working { .. } => 6.0,
        TimelineRowContent::Assistant(model) => {
            if model.show_meta {
                16.0
            } else {
                8.0
            }
        }
        TimelineRowContent::WorkGroup(WorkGroupRowModel { expanded, .. })
        | TimelineRowContent::LiveWork(LiveWorkRowModel { expanded, .. }) => {
            if continues || *expanded {
                0.0
            } else {
                8.0
            }
        }
        TimelineRowContent::WorkEntry(WorkEntryRowModel { grouped, .. })
        | TimelineRowContent::FileDiff(FileDiffRowModel { grouped, .. }) => {
            if continues {
                0.0
            } else if *grouped {
                4.0
            } else {
                8.0
            }
        }
        TimelineRowContent::Thinking | TimelineRowContent::Approval(_) => {
            if continues {
                0.0
            } else {
                8.0
            }
        }
        TimelineRowContent::Error { .. }
        | TimelineRowContent::Notice { .. }
        | TimelineRowContent::Queued(_) => 8.0,
        TimelineRowContent::Empty(_) => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone, Utc};
    use serde_json::{Value, json};
    use soprano_agents::{
        AgentTimeline, AgentTimelineItem, AgentToolCall, ApprovalKind, ApprovalOption, TimelineItemKind,
        ToolCallState, TurnCommand,
    };
    use soprano_chat::{AcpToolStyle, AcpTurnBuilder};

    use super::*;

    fn now() -> Date {
        Utc.timestamp_opt(1_000, 0).single().expect("date")
    }

    fn at(seconds: i64) -> Date {
        now() + chrono::Duration::seconds(seconds)
    }

    fn update(json: &str) -> Value {
        serde_json::from_str(json).expect("update json")
    }

    fn ids(rows: &[TimelineRow]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    #[test]
    fn an_empty_thread_shows_the_empty_text() {
        let rows = timeline_rows(&ChatThread::default(), "Starting omp…", &TimelineExpansion::default());
        assert_eq!(
            rows,
            [TimelineRow::new("empty".into(), TimelineRowContent::Empty("Starting omp…".into()))]
        );
        let blank = timeline_rows(&ChatThread::default(), "", &TimelineExpansion::default());
        assert!(blank.is_empty());
    }

    #[test]
    fn ending_a_turn_labels_its_fold_by_how_it_ended() {
        let mut builder = AcpTurnBuilder::new(None, AcpToolStyle::Omp);
        builder.add_prompt("Sleep", now());
        builder.apply(
            &update(
                r#"{"sessionUpdate":"tool_call","toolCallId":"t1","name":"bash","title":"$ sleep 60","status":"pending","rawInput":{"command":"sleep 60"}}"#,
            ),
            now(),
        );
        builder.mark_stop_requested(now());
        builder.finish_turn(Some("cancelled"), None, at(12));
        assert_eq!(fold_label(&builder.thread().turns[0]), "You stopped after 12s");

        builder.add_prompt("Answer", now());
        builder.apply(
            &update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Done."}}"#),
            now(),
        );
        builder.finish_turn(Some("end_turn"), None, at(72));
        assert_eq!(fold_label(&builder.thread().turns[1]), "Worked for 1m 12s");
    }

    #[test]
    fn a_replayed_turn_without_times_folds_as_worked() {
        let mut builder = AcpTurnBuilder::new(None, AcpToolStyle::Omp);
        builder.set_replaying(true);
        for json in [
            r#"{"sessionUpdate":"user_message_chunk","messageId":"u2","content":{"type":"text","text":"Run it"}}"#,
            r#"{"sessionUpdate":"tool_call","toolCallId":"t1","name":"bash","title":"$ make","status":"completed","rawInput":{"command":"make"},"rawOutput":{"content":[{"type":"text","text":"ok"}],"details":{"exitCode":0}}}"#,
            r#"{"sessionUpdate":"agent_message_chunk","messageId":"a2","content":{"type":"text","text":"Built."}}"#,
        ] {
            builder.apply(&update(json), now());
        }
        builder.set_replaying(false);
        assert_eq!(fold_label(&builder.thread().turns[0]), "Worked");
    }

    #[test]
    fn the_timeline_shows_a_finished_turns_work_behind_its_fold_and_the_answer_with_its_files() {
        let mut builder = AcpTurnBuilder::new(Some("/r".into()), AcpToolStyle::Omp);
        builder.add_prompt("Fix", now());
        builder.apply(
            &update(
                r#"{"sessionUpdate":"tool_call","toolCallId":"t1","name":"edit","status":"completed","rawInput":{"path":"/r/a.swift"},"rawOutput":{"details":{"diff":"+1|x","path":"/r/a.swift"}}}"#,
            ),
            now(),
        );
        builder.apply(
            &update(r#"{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Fixed."}}"#),
            now(),
        );
        builder.finish_turn(Some("end_turn"), None, at(52));
        let thread = builder.thread();
        let rows = timeline_rows(thread, "", &TimelineExpansion::default());
        assert_eq!(rows[0].id, format!("user:{}", thread.turns[0].user_message.id));
        let TimelineRowContent::Fold(fold) = &rows[1].content else { panic!("no fold") };
        assert_eq!(fold.label, "Worked for 52s");
        let TimelineRowContent::Assistant(answer) = &rows[2].content else { panic!("no answer") };
        let card = answer.changed_files.as_ref().expect("changed files card");
        assert_eq!(card.files, vec![ChangedFileStat { path: "a.swift".into(), additions: 1, deletions: 0 }]);
        assert!(!card.expanded, "changed-files card starts collapsed by default");
        assert_eq!(rows.len(), 3);
        // In the detailed work log, the edit shows as its file's diff row while the summary
        // card stays collapsed until opened.
        let open = timeline_rows(thread, "", &TimelineExpansion::detailed());
        assert!(open.iter().any(|r| matches!(r.content, TimelineRowContent::FileDiff(_))));
        let detailed_card = open.iter().find_map(|r| match &r.content {
            TimelineRowContent::Assistant(a) => a.changed_files.as_ref(),
            _ => None,
        });
        assert_eq!(detailed_card.map(|c| c.expanded), Some(false));

        // Toggling Expanded opens the card and populates its file tree rows.
        let mut expanded = TimelineExpansion::default();
        expanded.toggle(ExpansionSet::ChangedFiles, &thread.turns[0].id);
        let opened_rows = timeline_rows(thread, "", &expanded);
        let TimelineRowContent::Assistant(opened_answer) = &opened_rows[2].content else {
            panic!("no answer")
        };
        let opened_card = opened_answer.changed_files.as_ref().expect("opened card");
        assert!(opened_card.expanded);
        assert_eq!(opened_card.tree.rows.len(), 1);

        // Find-in-Chat matching a changed filename reveals the collapsed card.
        let hits = find_hits(thread, &TimelineExpansion::default(), &rows, "a.swift");
        let answer_hit = hits.iter().find(|h| h.row_id == rows[2].id).expect("answer card hit");
        assert!(answer_hit.reveal.contains(&(ExpansionSet::ChangedFiles, thread.turns[0].id.clone())));
    }

    fn transcript_item(id: &str, seconds: i64, kind: TimelineItemKind) -> AgentTimelineItem {
        AgentTimelineItem::new(id, Some(at(seconds)), kind)
    }

    #[test]
    fn each_prompt_starts_a_turn_and_a_finished_turn_folds_behind_worked_for() {
        let mut call = AgentToolCall::new("Bash", "swift build");
        call.state = ToolCallState::Succeeded;
        call.output = Some("ok".into());
        call.finished_at = Some(at(40));
        let timeline = AgentTimeline::new(vec![
            transcript_item("p1", 0, TimelineItemKind::Prompt("Fix the build".into())),
            transcript_item("r1", 5, TimelineItemKind::Reply("Looking at it.".into())),
            transcript_item("c1", 10, TimelineItemKind::Tool(call)),
            transcript_item("r2", 72, TimelineItemKind::Reply("Fixed.".into())),
            transcript_item("p2", 100, TimelineItemKind::Prompt("Now the tests".into())),
            transcript_item("t2", 103, TimelineItemKind::Thinking("Running the suite.".into())),
        ]);
        let thread = ChatThread::from_transcript(&timeline, true);
        let rows = timeline_rows(&thread, "", &TimelineExpansion::minimal());
        let fold = rows.iter().find(|r| r.id == "fold:p1").expect("fold");
        let TimelineRowContent::Fold(model) = &fold.content else { panic!("not a fold") };
        assert_eq!(model.label, "Worked for 1m 12s");
        assert!(rows.iter().any(|r| r.id == "working:p2"));
    }

    #[test]
    fn work_before_the_first_kept_prompt_opens_a_turn_without_a_message() {
        let timeline = AgentTimeline::new(vec![
            transcript_item(
                "n1",
                0,
                TimelineItemKind::Notice { text: "Context compacted".into(), is_error: false },
            ),
            transcript_item("r0", 1, TimelineItemKind::Reply("…and that finishes the refactor.".into())),
            transcript_item("p1", 5, TimelineItemKind::Prompt("Ship it".into())),
        ]);
        let thread = ChatThread::from_transcript(&timeline, false);
        let rows = timeline_rows(&thread, "", &TimelineExpansion::default());
        assert!(!rows.iter().any(|r| r.id == "user:transcript-head"));
        assert!(rows.iter().any(|r| r.id == "assistant:r0"));
        assert_eq!(rows[0].id, "notice:n1");
    }

    fn running_turn(items: Vec<TurnItem>) -> ChatThread {
        let mut turn = Turn::new("turn", UserMessage::new("m", "Go", Some(now())));
        turn.started_at = Some(now());
        turn.items = items;
        ChatThread { preamble: Vec::new(), turns: vec![turn], queue: Vec::new() }
    }

    fn command(id: &str, status: TurnItemStatus) -> TurnItem {
        let mut item = TurnItem::with_status(
            id,
            TurnItemKind::Command(TurnCommand::new("cargo test", "", None)),
            status,
        );
        item.started_at = Some(now());
        item
    }

    #[test]
    fn a_running_turn_says_working_and_thinking_until_a_tool_runs() {
        let thread = running_turn(Vec::new());
        assert_eq!(
            ids(&timeline_rows(&thread, "", &TimelineExpansion::default())),
            ["user:m", "working:turn", "thinking:turn"]
        );

        // The default minimal log shows the running tool as the live row instead of "Thinking".
        let thread = running_turn(vec![command("c1", TurnItemStatus::Running)]);
        let rows = timeline_rows(&thread, "", &TimelineExpansion::default());
        assert_eq!(ids(&rows), ["user:m", "working:turn", "live:turn"]);
        let TimelineRowContent::LiveWork(live) = &rows[2].content else { panic!("no live row") };
        assert!(live.active);
        assert_eq!(work_log::live_label(&live.entry), "Running cargo");

        // The detailed log lists the running step like any open group.
        let rows = timeline_rows(&thread, "", &TimelineExpansion::detailed());
        assert_eq!(ids(&rows), ["user:m", "working:turn", "entry:c1"]);
    }

    #[test]
    fn a_stop_request_says_stopping_without_thinking() {
        let mut thread = running_turn(Vec::new());
        thread.turns[0].stop_requested_at = Some(now());
        let rows = timeline_rows(&thread, "", &TimelineExpansion::default());
        assert_eq!(ids(&rows), ["user:m", "working:turn"]);
        assert_eq!(rows[1].content, TimelineRowContent::Working { started_at: Some(now()), stopping: true });
    }

    #[test]
    fn a_pending_approval_waits_on_the_person_instead_of_thinking() {
        let request = ApprovalRequest {
            id: "a1".into(),
            kind: ApprovalKind::Command,
            detail: "rm -rf build".into(),
            reason: None,
            options: vec![ApprovalOption::new("o1", "Allow", "allow_once")],
            decision: None,
        };
        let thread = running_turn(vec![TurnItem::new("a1", TurnItemKind::Approval(request.clone()))]);
        let rows = timeline_rows(&thread, "", &TimelineExpansion::default());
        assert_eq!(ids(&rows), ["user:m", "working:turn", "approval:a1"]);
        assert_eq!(rows[2].content, TimelineRowContent::Approval(request));
    }

    #[test]
    fn steers_sit_where_they_were_sent_and_queued_messages_close_the_thread() {
        let mut first = command("c1", TurnItemStatus::Completed);
        first.started_at = Some(at(1));
        let mut second = command("c2", TurnItemStatus::Completed);
        second.started_at = Some(at(5));
        let mut thread = running_turn(vec![first, second]);
        thread.turns[0].steers = vec![UserMessage::new("s1", "Keep the tests", Some(at(3)))];
        thread.queue = vec![UserMessage::new("q1", "Later", Some(at(6)))];
        let rows = timeline_rows(&thread, "", &TimelineExpansion::detailed());
        // The detailed log's finished last step leaves the turn "Thinking".
        assert_eq!(
            ids(&rows),
            ["user:m", "working:turn", "entry:c1", "user:s1", "entry:c2", "thinking:turn", "queued:q1"]
        );
        assert!(!rows[3].is_turn_message());
        assert!(rows[0].is_turn_message());
    }

    #[test]
    fn spacing_keeps_the_work_log_flush_and_spaces_messages_and_cards() {
        let thread = running_turn(vec![
            command("c1", TurnItemStatus::Completed),
            command("c2", TurnItemStatus::Running),
        ]);
        let compact = timeline_rows(&thread, "", &TimelineExpansion::default());
        let compact_spacing: Vec<(&str, f32)> =
            compact.iter().map(|r| (r.id.as_str(), r.bottom_spacing)).collect();
        assert_eq!(compact_spacing, [("user:m", 16.0), ("working:turn", 6.0), ("live:turn", 8.0)]);

        let rows = timeline_rows(&thread, "", &TimelineExpansion::detailed());
        let spacing: Vec<(&str, f32)> = rows.iter().map(|r| (r.id.as_str(), r.bottom_spacing)).collect();
        assert_eq!(
            spacing,
            [
                ("user:m", 16.0),
                ("working:turn", 6.0),
                ("group:c1", 0.0),
                ("entry:c1", 0.0),
                ("entry:c2", 4.0)
            ]
        );
    }

    #[test]
    fn a_diff_rows_label_names_how_the_file_changed() {
        let model = |status, kind, full: Option<bool>| FileDiffRowModel {
            id: "e:0".into(),
            change: FileChange { is_full_content: full, ..FileChange::new("App.swift", kind) },
            status,
            date: None,
            expanded: false,
            grouped: false,
        };
        assert_eq!(model(TurnItemStatus::Running, FileChangeKind::Update, None).label(), "Editing App.swift");
        assert_eq!(
            model(TurnItemStatus::Completed, FileChangeKind::Update, Some(true)).label(),
            "Wrote App.swift"
        );
        assert_eq!(
            model(TurnItemStatus::Failed, FileChangeKind::Update, None).label(),
            "Edit failed: App.swift"
        );
        assert_eq!(model(TurnItemStatus::Completed, FileChangeKind::Add, None).label(), "Created App.swift");
        let mut moved = model(TurnItemStatus::Completed, FileChangeKind::Move, None);
        moved.change.move_path = Some("B.swift".into());
        assert_eq!(moved.label(), "Moved App.swift → B.swift");
        assert_eq!(moved.shown_path(), "B.swift");
    }

    #[test]
    fn expansion_is_read_against_the_work_log_default() {
        let mut compact = TimelineExpansion::default();
        assert!(!compact.detailed);
        assert!(!compact.is_turn_open("t"));
        assert!(!compact.is_group_open("g"));
        assert!(!compact.is_diff_open("d"));
        compact.toggle(ExpansionSet::Groups, "g");
        assert!(compact.is_group_open("g"));
        compact.set(ExpansionSet::Diffs, "d", true);
        assert!(compact.is_diff_open("d"));

        let mut detailed = TimelineExpansion::detailed();
        assert!(detailed.is_group_open("g"));
        detailed.toggle(ExpansionSet::Groups, "g");
        assert!(!detailed.is_group_open("g"));
        detailed.set(ExpansionSet::Groups, "g", true);
        assert!(detailed.is_group_open("g"));
        let _ = json!(null);
    }

    #[test]
    fn a_running_turn_keeps_earlier_groups_and_live_work_compact_until_opened() {
        let commentary = TurnItem::with_status(
            "a1",
            TurnItemKind::AssistantMessage { text: "Checking records.".into(), is_final: false },
            TurnItemStatus::Completed,
        );
        let thread = running_turn(vec![
            command("c1", TurnItemStatus::Completed),
            command("c2", TurnItemStatus::Completed),
            commentary,
            command("c3", TurnItemStatus::Completed),
            command("c4", TurnItemStatus::Running),
        ]);
        let mut expansion = TimelineExpansion::default();
        let rows = timeline_rows(&thread, "", &expansion);
        assert_eq!(ids(&rows), ["user:m", "working:turn", "group:c1", "assistant:a1", "live:turn"]);
        assert!(matches!(&rows[2].content, TimelineRowContent::WorkGroup(g) if !g.expanded));
        assert!(matches!(&rows[4].content, TimelineRowContent::LiveWork(l) if !l.expanded));

        // Clicking an earlier group expands its entries without opening the live group.
        expansion.toggle(ExpansionSet::Groups, "group:c1");
        let rows = timeline_rows(&thread, "", &expansion);
        assert_eq!(
            ids(&rows),
            ["user:m", "working:turn", "group:c1", "entry:c1", "entry:c2", "assistant:a1", "live:turn"]
        );

        // Clicking the live row expands the running group's entries too.
        expansion.toggle(ExpansionSet::Groups, "group:c3");
        let rows = timeline_rows(&thread, "", &expansion);
        assert_eq!(
            ids(&rows),
            [
                "user:m",
                "working:turn",
                "group:c1",
                "entry:c1",
                "entry:c2",
                "assistant:a1",
                "live:turn",
                "entry:c3",
                "entry:c4",
            ]
        );
    }

    #[test]
    fn find_matching_rows_matches_messages_replies_commands_and_diffs_case_insensitively() {
        let mut thread = ChatThread::default();
        let mut turn = Turn::new("t1", UserMessage::new("u1", "Fix the Login bug", Some(at(1))));
        turn.status = TurnStatus::Completed;
        turn.items = vec![
            command("c1", TurnItemStatus::Completed),
            TurnItem {
                id: "a1".into(),
                kind: TurnItemKind::AssistantMessage {
                    text: "Patched authentication in login.rs".into(),
                    is_final: true,
                },
                status: TurnItemStatus::Completed,
                started_at: Some(at(2)),
                completed_at: Some(at(3)),
            },
        ];
        thread.turns.push(turn);
        let rows = timeline_rows(&thread, "", &TimelineExpansion::default());
        assert!(find_matching_rows(&rows, "   ").is_empty());
        let login_matches = find_matching_rows(&rows, "LOGIN");
        assert_eq!(login_matches.len(), 2);
        assert!(matches!(rows[login_matches[0]].content, TimelineRowContent::User(_)));
        assert!(matches!(rows[login_matches[1]].content, TimelineRowContent::Assistant(_)));
    }

    #[test]
    fn every_find_hit_shows_once_what_hides_it_opens() {
        let mut first = command("c1", TurnItemStatus::Completed);
        first.started_at = Some(at(1));
        let mut second = command("c2", TurnItemStatus::Completed);
        second.started_at = Some(at(2));
        let answer = TurnItem {
            id: "a1".into(),
            kind: TurnItemKind::AssistantMessage { text: "Ran the tests.".into(), is_final: true },
            status: TurnItemStatus::Completed,
            started_at: Some(at(3)),
            completed_at: Some(at(4)),
        };
        let running = running_turn(vec![first.clone(), second.clone()]);
        let mut finished = running_turn(vec![first, second, answer]);
        finished.turns[0].status = TurnStatus::Completed;
        for thread in [running, finished] {
            for base in [TimelineExpansion::minimal(), TimelineExpansion::detailed()] {
                let shown = timeline_rows(&thread, "", &base);
                let hits = find_hits(&thread, &base, &shown, "ran");
                assert!(!hits.is_empty());
                for hit in hits {
                    let mut expansion = base.clone();
                    for (set, id) in &hit.reveal {
                        expansion.open(*set, id);
                    }
                    let rows = timeline_rows(&thread, "", &expansion);
                    assert!(rows.iter().any(|r| r.id == hit.row_id), "{hit:?} in {:?}", ids(&rows));
                }
            }
        }
    }
}
