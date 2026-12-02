//! The subagent monitor over temporary homes holding each CLI's subagent data.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use soprano_agents::*;
use soprano_types::SubagentState;

const POLL: Duration = Duration::from_millis(50);
const PARENT: &str = "pane-1";

fn monitor(home: &Path) -> SubagentMonitor {
    SubagentMonitor::with_home(home.to_path_buf(), POLL)
}

fn track(monitor: &SubagentMonitor, format: AgentTranscriptFormat, id: &str, path: Option<&Path>) {
    let source = AgentTranscriptSource {
        format,
        conversation_id: id.into(),
        path: path.map(|p| p.to_string_lossy().into_owned()),
    };
    monitor.track(HashMap::from([(PARENT.to_owned(), source)]));
}

/// The parent's subagents once `ready` holds for them (or whatever they are after ten seconds).
fn wait_for(monitor: &SubagentMonitor, ready: impl Fn(&[SubagentSnapshot]) -> bool) -> Vec<SubagentSnapshot> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let subagents = monitor.subagents(PARENT, Utc::now());
        if ready(&subagents) || Instant::now() > deadline {
            return subagents;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn by_id<'a>(subagents: &'a [SubagentSnapshot], id: &str) -> &'a SubagentSnapshot {
    subagents.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("no subagent {id} in {subagents:#?}"))
}

fn ids(subagents: &[SubagentSnapshot]) -> Vec<&str> {
    subagents.iter().map(|s| s.id.as_str()).collect()
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, content).expect("write");
}

fn lines(records: &[&str]) -> String {
    records.iter().map(|r| format!("{r}\n")).collect()
}

fn set_modified(path: &Path, time: SystemTime) {
    std::fs::File::options().write(true).open(path).expect("open").set_modified(time).expect("set mtime");
}

fn exec(path: &Path, sql: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    rusqlite::Connection::open(path).expect("open").execute_batch(sql).expect("sql");
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn date(text: &str) -> Option<DateTime<Utc>> {
    parse_date(text)
}

// MARK: - Claude Code

/// `~/.claude/projects/-repo/<session>.jsonl` and its `subagents` folder.
struct Claude {
    subagents: PathBuf,
}

impl Claude {
    fn new(home: &Path, session: &str) -> Self {
        let project = home.join(".claude/projects/-repo");
        write(&project.join(format!("{session}.jsonl")), "");
        Self { subagents: project.join(session).join("subagents") }
    }

    fn subagent(&self, id: &str, meta: &str, records: &[&str]) -> PathBuf {
        write(&self.subagents.join(format!("agent-{id}.meta.json")), meta);
        let path = self.subagents.join(format!("agent-{id}.jsonl"));
        write(&path, &lines(records));
        path
    }
}

fn claude_prompt(id: &str, text: &str, at: &str) -> String {
    format!(
        r#"{{"parentUuid":null,"isSidechain":true,"agentId":"{id}","type":"user","uuid":"{id}-u1","timestamp":"{at}","message":{{"role":"user","content":"{text}"}}}}"#
    )
}

#[test]
fn a_claude_subagent_takes_its_name_and_type_from_its_meta_file_and_is_done_once_finished() {
    let home = tempfile::tempdir().expect("temp dir");
    let claude = Claude::new(home.path(), "session-1");
    claude.subagent(
        "a1",
        r#"{"agentType":"Explore","description":"Find the login bug","toolUseId":"toolu_1","finished":true}"#,
        &[&claude_prompt(
            "a1",
            "Look through src/auth for the bug.\\nReport back.",
            "2026-12-01T10:00:00.000Z",
        )],
    );
    claude.subagent(
        "a2",
        r#"{"agentType":"general-purpose","description":"Write the tests","toolUseId":"toolu_2"}"#,
        &[&claude_prompt("a2", "Write tests", "2026-12-01T10:05:00.000Z")],
    );
    // No meta file yet: named after its prompt.
    write(
        &claude.subagents.join("agent-a3.jsonl"),
        &lines(&[&claude_prompt("a3", "Check the docs", "2026-12-01T10:01:00.000Z")]),
    );
    write(&claude.subagents.join("agent-a1.prefix.json"), "{}");

    let monitor = monitor(home.path());
    // No reported path: the parent's transcript is located from its id.
    track(&monitor, AgentTranscriptFormat::ClaudeCode, "session-1", None);
    let subagents = wait_for(&monitor, |s| s.len() == 3);

    assert_eq!(ids(&subagents), ["a2", "a3", "a1"]);
    let done = by_id(&subagents, "a1");
    assert_eq!(done.name, "Find the login bug");
    assert_eq!(done.agent_type.as_deref(), Some("Explore"));
    assert_eq!(done.task.as_deref(), Some("Look through src/auth for the bug."));
    assert_eq!(done.state, SubagentState::Done);
    assert_eq!(done.started_at, date("2026-12-01T10:00:00.000Z"));
    assert!(done.finished_at.is_some());

    let running = by_id(&subagents, "a2");
    assert_eq!(
        (running.name.as_str(), running.agent_type.as_deref()),
        ("Write the tests", Some("general-purpose"))
    );
    assert_eq!(running.task.as_deref(), Some("Write tests"));
    assert_eq!((running.state, running.finished_at), (SubagentState::Running, None));

    let unnamed = by_id(&subagents, "a3");
    assert_eq!((unnamed.name.as_str(), unnamed.task.as_deref()), ("Check the docs", None));
}

#[test]
fn a_claude_subagent_decoder_keeps_the_sidechain_records_the_main_decoder_drops() {
    let record = r#"{"type":"assistant","uuid":"s1","parentUuid":null,"isSidechain":true,"agentId":"a1","message":{"role":"assistant","content":[{"type":"text","text":"Found it"}]}}"#;
    assert_eq!(ClaudeTranscriptDecoder::new().entry_for_line(record.as_bytes()), None);
    let entry = ClaudeTranscriptDecoder::subagent().entry_for_line(record.as_bytes()).expect("entry");
    assert_eq!(
        entry.items.iter().map(|i| i.kind.clone()).collect::<Vec<_>>(),
        [TimelineItemKind::Reply("Found it".into())]
    );
}

#[test]
fn a_tracked_claude_parent_shows_its_running_subagents_current_tool_and_steps() {
    let home = tempfile::tempdir().expect("temp dir");
    let claude = Claude::new(home.path(), "session-1");
    let started = Utc::now().to_rfc3339();
    claude.subagent(
        "a1",
        r#"{"agentType":"general-purpose","description":"Run the tests"}"#,
        &[
            &claude_prompt("a1", "Run the test suite", &started),
            &format!(
                r#"{{"type":"assistant","uuid":"r1","parentUuid":"a1-u1","isSidechain":true,"agentId":"a1","timestamp":"{started}","message":{{"role":"assistant","content":[{{"type":"text","text":"Running them now.\nMore later."}}]}}}}"#
            ),
            &format!(
                r#"{{"type":"assistant","uuid":"r2","parentUuid":"r1","isSidechain":true,"agentId":"a1","timestamp":"{started}","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"toolu_9","name":"Bash","input":{{"command":"cargo test"}}}}]}}}}"#
            ),
        ],
    );

    let monitor = monitor(home.path());
    let changes = Arc::new(AtomicUsize::new(0));
    {
        let changes = Arc::clone(&changes);
        monitor.set_on_change(move || {
            changes.fetch_add(1, Ordering::SeqCst);
        });
    }
    track(
        &monitor,
        AgentTranscriptFormat::ClaudeCode,
        "session-1",
        Some(&home.path().join(".claude/projects/-repo/session-1.jsonl")),
    );
    let subagents = wait_for(&monitor, |s| s.first().is_some_and(|s| s.activity.is_some()));

    let subagent = &subagents[0];
    assert_eq!(subagent.state, SubagentState::Running);
    let activity = subagent.activity.as_ref().expect("activity");
    assert_eq!(
        (activity.glyph.as_deref(), activity.title.as_str(), activity.code.as_deref(), activity.tone),
        (Some("▶"), "Bash", Some("cargo test"), ActivityTone::Working)
    );
    assert_eq!(
        subagent.steps.iter().map(AgentTimelineActivity::text).collect::<Vec<_>>(),
        ["Replied · Running them now.", "▶ Bash · cargo test"]
    );
    assert!(changes.load(Ordering::SeqCst) > 0);
}

#[test]
fn a_running_subagent_whose_transcript_went_quiet_for_half_an_hour_has_stopped() {
    let home = tempfile::tempdir().expect("temp dir");
    let claude = Claude::new(home.path(), "session-1");
    let path = claude.subagent(
        "a1",
        r#"{"agentType":"general-purpose","description":"Long gone"}"#,
        &[&claude_prompt("a1", "Do it", "2026-12-01T10:00:00.000Z")],
    );
    let quiet_since = SystemTime::now() - Duration::from_secs(31 * 60);
    set_modified(&path, quiet_since);

    let monitor = monitor(home.path());
    track(
        &monitor,
        AgentTranscriptFormat::ClaudeCode,
        "session-1",
        Some(&home.path().join(".claude/projects/-repo/session-1.jsonl")),
    );
    let subagents = wait_for(&monitor, |s| !s.is_empty());

    assert_eq!(subagents[0].state, SubagentState::Stopped);
    assert_eq!(subagents[0].finished_at, Some(DateTime::<Utc>::from(quiet_since)));
}

// MARK: - omp

#[test]
fn omp_subagents_run_while_locked_without_a_newer_report_finish_with_a_report_and_stop_without_one() {
    let home = tempfile::tempdir().expect("temp dir");
    let sessions = home.path().join(".omp/agent/sessions/-repo");
    let parent = sessions.join("2026-12-01T10-00-00-000Z_sess.jsonl");
    let header = format!(
        r#"{{"type":"session","version":3,"id":"child","timestamp":"2026-12-01T10:01:00.000Z","cwd":"/repo","parentSession":"{}"}}"#,
        parent.display()
    );
    let title = r#"{"type":"title","v":1,"title":"","pad":"    "}"#;
    write(
        &parent,
        &lines(&[
            r#"{"type":"session","version":3,"id":"sess","timestamp":"2026-12-01T10:00:00.000Z","cwd":"/repo"}"#,
            r##"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-01T10:00:30.000Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"t1","name":"task","arguments":{"agent":"task","tasks":[{"name":"Alpha","agent":"scout","task":"# Target\nMap the sidebar"},{"name":"Beta","task":"Fix the bug"},{"name":"Gamma","agent":"reviewer","task":"Review it"},{"name":"Delta","task":"Gone"}]}}]}}"##,
        ]),
    );
    let children = sessions.join("2026-12-01T10-00-00-000Z_sess");
    let transcript = |name: &str, more: &[&str]| {
        let mut records = vec![title, header.as_str()];
        records.extend_from_slice(more);
        write(&children.join(format!("{name}.jsonl")), &lines(&records));
    };
    let lock = |name: &str| write(&children.join(format!(".{name}.jsonl.lock.os")), "");
    transcript("Alpha", &[]);
    lock("Alpha");
    transcript("Beta", &[]);
    lock("Beta");
    write(&children.join("Beta.md"), "Fixed.");
    transcript("Gamma", &[]);
    transcript(
        "Delta",
        &[
            r#"{"type":"custom","customType":"session_exit","data":{"reason":"dispose"},"id":"x1","parentId":null,"timestamp":"2026-12-01T10:02:00.000Z"}"#,
        ],
    );
    lock("Delta");
    // Not subagents: a session without a parent, the change log, folders.
    write(
        &children.join("Notes.jsonl"),
        &lines(&[
            title,
            r#"{"type":"session","version":3,"id":"n","timestamp":"2026-12-01T10:00:00.000Z"}"#,
            "{}",
            "{}",
        ]),
    );
    write(&children.join("changes.jsonl"), &lines(&[r#"{"type":"change","agent":"Main"}"#]));
    write(&children.join("blobs/abc"), "blob");
    write(&children.join("Alpha/Nested.jsonl"), &lines(&[title, header.as_str()]));

    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::Omp, "sess", Some(&parent));
    let subagents = wait_for(&monitor, |s| s.len() == 4);

    let mut found = ids(&subagents);
    found.sort_unstable();
    assert_eq!(found, ["Alpha", "Beta", "Delta", "Gamma"]);
    assert_eq!(subagents[0].id, "Alpha");
    let alpha = by_id(&subagents, "Alpha");
    assert_eq!(alpha.state, SubagentState::Running);
    assert_eq!(
        (alpha.agent_type.as_deref(), alpha.task.as_deref()),
        (Some("scout"), Some("Map the sidebar"))
    );
    assert_eq!(alpha.started_at, date("2026-12-01T10:01:00.000Z"));
    let beta = by_id(&subagents, "Beta");
    assert_eq!((beta.state, beta.agent_type.as_deref()), (SubagentState::Done, Some("task")));
    assert!(beta.finished_at.is_some());
    assert_eq!(by_id(&subagents, "Gamma").state, SubagentState::Stopped);
    assert_eq!(by_id(&subagents, "Delta").state, SubagentState::Stopped);
}

#[test]
fn an_omp_subagent_that_answered_a_later_message_is_done_once_its_final_reply_is_written() {
    let home = tempfile::tempdir().expect("temp dir");
    let sessions = home.path().join(".omp/agent/sessions/-repo");
    let parent = sessions.join("2026-12-01T10-00-00-000Z_sess.jsonl");
    write(
        &parent,
        &lines(&[r#"{"type":"session","version":3,"id":"sess","timestamp":"2026-12-01T10:00:00.000Z"}"#]),
    );
    let children = sessions.join("2026-12-01T10-00-00-000Z_sess");
    let header = format!(
        r#"{{"type":"session","version":3,"id":"child","timestamp":"2026-12-01T10:01:00.000Z","parentSession":"{}"}}"#,
        parent.display()
    );
    let message = |id: &str, role: &str, text: &str, stop: Option<&str>| {
        let stop = stop.map_or(String::new(), |s| format!(r#","stopReason":"{s}""#));
        format!(
            r#"{{"type":"message","id":"{id}","parentId":null,"timestamp":"2026-12-01T10:30:00.000Z","message":{{"role":"{role}","content":[{{"type":"text","text":"{text}"}}]{stop}}}}}"#
        )
    };
    // Its report came from its first run; it then answered a message with a reply longer than
    // the first tail window, followed by bookkeeping.
    let long_reply = "All checked. ".repeat(10_000);
    let answered = [
        header.clone(),
        message("m1", "user", "Any news?", None),
        message("m2", "assistant", &long_reply, Some("stop")),
        r#"{"type":"model_usage","id":"u1","purpose":"task-completion-probe"}"#.to_owned(),
    ];
    let busy = [
        header.clone(),
        message("m1", "user", "Check again", None),
        r#"{"type":"message","id":"m2","parentId":null,"timestamp":"2026-12-01T10:30:00.000Z","message":{"role":"assistant","content":[{"type":"toolCall","id":"t1","name":"bash","arguments":{}}],"stopReason":"toolUse"}}"#.to_owned(),
    ];
    let an_hour_ago = SystemTime::now() - Duration::from_secs(60 * 60);
    for (name, records) in [("Answered", &answered[..]), ("Busy", &busy[..])] {
        let transcript = records.iter().map(String::as_str).collect::<Vec<_>>();
        write(&children.join(format!("{name}.jsonl")), &lines(&transcript));
        write(&children.join(format!(".{name}.jsonl.lock.os")), "");
        let report = children.join(format!("{name}.md"));
        write(&report, "First report.");
        set_modified(&report, an_hour_ago);
    }

    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::Omp, "sess", Some(&parent));
    let subagents = wait_for(&monitor, |s| s.len() == 2);

    assert_eq!(by_id(&subagents, "Answered").state, SubagentState::Done);
    assert_eq!(by_id(&subagents, "Busy").state, SubagentState::Running);
}

// MARK: - Codex

#[test]
fn codex_children_come_from_the_spawn_edges_with_their_state_from_the_rollout_tail() {
    let home = tempfile::tempdir().expect("temp dir");
    let codex = home.path().join(".codex");
    exec(&codex.join("state_3.sqlite"), "CREATE TABLE unrelated (id TEXT);");
    let database = codex.join("state_5.sqlite");
    let sessions = codex.join("sessions/2026/12/01");
    let rollout = |id: &str, events: &[&str]| -> PathBuf {
        let path = sessions.join(format!("rollout-2026-12-01T10-00-00-{id}.jsonl"));
        let mut records = vec![format!(
            r#"{{"timestamp":"2026-12-01T10:00:00.000Z","type":"session_meta","payload":{{"id":"{id}","cwd":"/repo"}}}}"#
        )];
        records.extend(events.iter().map(|event| {
            format!(r#"{{"timestamp":"2026-12-01T10:00:01.000Z","type":"event_msg","payload":{{"type":"{event}"}}}}"#)
        }));
        write(&path, &lines(&records.iter().map(String::as_str).collect::<Vec<_>>()));
        path
    };
    let working = rollout("child-1", &["task_started", "task_complete", "task_started"]);
    let finished = rollout("child-2", &["task_started", "task_complete"]);
    let aborted = rollout("child-3", &["task_started", "turn_aborted"]);
    let archived = sessions.join("rollout-2026-12-01T10-00-00-child-4.jsonl");
    write(&PathBuf::from(format!("{}.zst", archived.display())), "compressed");
    let now = now_ms();
    exec(
        &database,
        &format!(
            "CREATE TABLE thread_spawn_edges (parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL);
             CREATE TABLE threads (
                 id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
                 title TEXT NOT NULL, first_user_message TEXT NOT NULL DEFAULT '', agent_nickname TEXT, agent_role TEXT,
                 agent_path TEXT, created_at_ms INTEGER, updated_at_ms INTEGER
             );
             INSERT INTO threads VALUES ('parent-1', '/nowhere.jsonl', 0, 0, 'Parent', 'Build it', NULL, NULL, NULL, 1000, 1000);
             INSERT INTO threads VALUES ('child-1', '{}', 0, 0, 'Build it', 'Build it', 'Ampere', 'explorer', '/root/mechanics', {now}, {now});
             INSERT INTO threads VALUES ('child-2', '{}', 0, 0, '', 'Check the scope', 'Jason', NULL, '/root/scope', {}, {now});
             INSERT INTO threads VALUES ('child-3', '{}', 0, 0, '', '', 'Bacon', 'default', NULL, {}, {now});
             INSERT INTO threads VALUES ('child-4', '{}', 0, 0, '', '', NULL, NULL, '/root/archive', {}, {now});
             INSERT INTO thread_spawn_edges VALUES ('parent-1', 'child-1', 'open'), ('parent-1', 'child-2', 'open'),
                 ('parent-1', 'child-3', 'closed'), ('parent-1', 'child-4', 'open'), ('parent-2', 'child-5', 'open');",
            working.display(),
            finished.display(),
            now - 1_000,
            aborted.display(),
            now - 2_000,
            archived.display(),
            now - 3_000,
        ),
    );

    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::Codex, "parent-1", None);
    let subagents = wait_for(&monitor, |s| s.len() == 4);

    assert_eq!(ids(&subagents), ["child-1", "child-2", "child-3", "child-4"]);
    let ampere = by_id(&subagents, "child-1");
    assert_eq!((ampere.name.as_str(), ampere.agent_type.as_deref()), ("Ampere", Some("explorer")));
    // Its first message is the parent's, so the agent path names its task.
    assert_eq!((ampere.task.as_deref(), ampere.state), (Some("mechanics"), SubagentState::Running));
    let jason = by_id(&subagents, "child-2");
    assert_eq!((jason.task.as_deref(), jason.state), (Some("Check the scope"), SubagentState::Done));
    assert_eq!(by_id(&subagents, "child-3").state, SubagentState::Stopped);
    let archived = by_id(&subagents, "child-4");
    assert_eq!((archived.name.as_str(), archived.state), ("archive", SubagentState::Done));
}

#[test]
fn a_database_that_cannot_be_read_keeps_the_subagents_found_before() {
    let home = tempfile::tempdir().expect("temp dir");
    let database = home.path().join(".codex/state_5.sqlite");
    exec(
        &database,
        "CREATE TABLE thread_spawn_edges (parent_thread_id TEXT NOT NULL, child_thread_id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL);
         CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, agent_nickname TEXT);
         INSERT INTO threads VALUES ('child-1', '/nowhere/rollout.jsonl', 'Ampere');
         INSERT INTO thread_spawn_edges VALUES ('parent-1', 'child-1', 'closed');",
    );
    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::Codex, "parent-1", None);
    assert_eq!(ids(&wait_for(&monitor, |s| s.len() == 1)), ["child-1"]);

    std::fs::write(&database, b"not a database, as while it is being replaced").expect("garble");
    std::thread::sleep(POLL * 8);

    let subagents = monitor.subagents(PARENT, Utc::now());
    assert_eq!(
        subagents.iter().map(|s| (s.id.as_str(), s.name.as_str())).collect::<Vec<_>>(),
        [("child-1", "Ampere")]
    );
}

// MARK: - OpenCode

#[test]
fn opencode_child_sessions_run_while_busy_since_their_last_idle_and_end_as_their_idle_outcome_says() {
    let home = tempfile::tempdir().expect("temp dir");
    let database = home.path().join("opencode.db");
    let now = now_ms();
    let child = |id: &str, title: &str, agent: &str, busy: i64, idle: Option<i64>, outcome: Option<&str>| {
        format!(
            "INSERT INTO session_v2 VALUES ('{id}', 'ses_parent', '{title}', '{agent}', '/repo', {now}, {now}, {busy}, {}, {});",
            idle.map_or("NULL".to_owned(), |i| i.to_string()),
            outcome.map_or("NULL".to_owned(), |o| format!("'{o}'")),
        )
    };
    exec(
        &database,
        &format!(
            "CREATE TABLE session_v2 (
                 id TEXT PRIMARY KEY, parent_id TEXT, title TEXT, agent TEXT, directory TEXT NOT NULL,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, time_busy INTEGER, time_idle INTEGER, idle_outcome TEXT
             );
             INSERT INTO session_v2 VALUES ('ses_parent', NULL, 'Parent', 'build', '/repo', {now}, {now}, NULL, NULL, NULL);
             {}{}{}{}",
            child("ses_busy", "Say hello", "probe-qa", now, Some(now - 5_000), None),
            child("ses_done", "Write docs", "docs", now - 9_000, Some(now - 8_000), Some("succeeded")),
            child("ses_failed", "Break things", "chaos", now - 9_000, Some(now - 8_000), Some("failed")),
            child("ses_stopped", "Wait forever", "idle", now - 9_000, Some(now - 8_000), Some("interrupted")),
        ),
    );

    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::OpenCode, "ses_parent", Some(&database));
    let subagents = wait_for(&monitor, |s| s.len() == 4);

    let busy = by_id(&subagents, "ses_busy");
    assert_eq!(
        (busy.name.as_str(), busy.agent_type.as_deref(), busy.state),
        ("Say hello", Some("probe-qa"), SubagentState::Running)
    );
    assert_eq!(by_id(&subagents, "ses_done").state, SubagentState::Done);
    assert_eq!(by_id(&subagents, "ses_failed").state, SubagentState::Failed);
    assert_eq!(by_id(&subagents, "ses_stopped").state, SubagentState::Stopped);
    assert_eq!(subagents[0].id, "ses_busy");
}

// MARK: - Hermes

#[test]
fn hermes_delegated_children_run_until_they_have_an_end_time() {
    let home = tempfile::tempdir().expect("temp dir");
    let database = home.path().join("hermes/state.db");
    let now = Utc::now().timestamp() as f64;
    let delegated = r#"{"_delegate_from": "parent-1"}"#;
    exec(
        &database,
        &format!(
            "CREATE TABLE sessions (
                 id TEXT PRIMARY KEY, source TEXT NOT NULL, model_config TEXT, parent_session_id TEXT,
                 started_at REAL NOT NULL, ended_at REAL, end_reason TEXT, title TEXT, last_activity_at REAL
             );
             CREATE TABLE messages (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, timestamp REAL NOT NULL
             );
             INSERT INTO sessions VALUES ('parent-1', 'cli', NULL, NULL, {now}, NULL, NULL, 'Parent', {now});
             INSERT INTO sessions VALUES ('sub-1', 'subagent', '{delegated}', 'parent-1', {now}, NULL, NULL, 'Subagent: Map the code', {now});
             INSERT INTO sessions VALUES ('sub-2', 'subagent', '{delegated}', 'parent-1', {}, {}, 'agent_close', 'Subagent: Write it up', {});
             INSERT INTO sessions VALUES ('sub-3', 'subagent', '{delegated}', 'parent-1', {}, {}, 'error', NULL, {});
             INSERT INTO sessions VALUES ('branch-1', 'cli', '{{\"_branched_from\": \"parent-1\"}}', 'parent-1', {now}, NULL, NULL, 'Branch', {now});",
            now - 60.0,
            now - 30.0,
            now - 30.0,
            now - 90.0,
            now - 80.0,
            now - 80.0,
        ),
    );

    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::Hermes, "parent-1", Some(&database));
    let subagents = wait_for(&monitor, |s| s.len() == 3);

    assert_eq!(ids(&subagents), ["sub-1", "sub-2", "sub-3"]);
    let running = by_id(&subagents, "sub-1");
    assert_eq!(
        (running.name.as_str(), running.state, running.finished_at),
        ("Map the code", SubagentState::Running, None)
    );
    let done = by_id(&subagents, "sub-2");
    assert_eq!((done.name.as_str(), done.state), ("Write it up", SubagentState::Done));
    assert!(done.finished_at.is_some());
    let failed = by_id(&subagents, "sub-3");
    assert_eq!((failed.name.as_str(), failed.state), ("sub-3", SubagentState::Failed));
}

// MARK: - Antigravity

#[test]
fn an_antigravity_delegation_shows_from_its_parents_call_with_its_recorded_result_and_no_steps() {
    let home = tempfile::tempdir().expect("temp dir");
    let transcript =
        home.path().join(".gemini/antigravity-cli/brain/agy-1/.system_generated/logs/transcript.jsonl");
    let now = Utc::now().to_rfc3339();
    write(
        &transcript,
        &lines(&[
            &format!(
                r#"{{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"{now}","content":"<USER_REQUEST>Research it</USER_REQUEST>"}}"#
            ),
            &format!(
                r#"{{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","created_at":"{now}","tool_calls":[{{"id":"call-1","name":"invoke_subagent","args":{{"Role":"Researcher","TypeName":"research"}}}},{{"id":"call-2","name":"invoke_subagent","args":{{"Role":"Reviewer"}}}}]}}"#
            ),
            &format!(
                r#"{{"step_index":2,"type":"GENERIC","status":"DONE","tool_call_id":"call-1","created_at":"{now}","content":"Found three sources.\nDetails follow."}}"#
            ),
        ]),
    );
    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::Agy, "agy-1", Some(&transcript));

    let subagents = wait_for(&monitor, |s| s.len() == 2);
    let researcher = by_id(&subagents, "call-1");
    assert_eq!(researcher.name, "Researcher");
    assert_eq!(researcher.agent_type.as_deref(), Some("research"));
    assert_eq!(researcher.state, SubagentState::Done);
    assert_eq!(researcher.activity.as_ref().and_then(|a| a.detail.as_deref()), Some("Found three sources."));
    assert!(!researcher.steps_recorded);
    assert!(!researcher.has_transcript);
    assert!(researcher.steps.is_empty());

    let reviewer = by_id(&subagents, "call-2");
    assert_eq!(reviewer.state, SubagentState::Running);
    assert_eq!(reviewer.agent_type, None);
    assert!(!reviewer.steps_recorded);
}

#[test]
fn subagents_of_clis_that_keep_their_transcripts_report_their_steps_as_recorded() {
    let home = tempfile::tempdir().expect("temp dir");
    let claude = Claude::new(home.path(), "session-1");
    claude.subagent(
        "a1",
        r#"{"agentType":"Explore","description":"Find it","finished":true}"#,
        &[&claude_prompt("a1", "Find it.", "2026-12-01T10:00:00.000Z")],
    );
    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::ClaudeCode, "session-1", None);

    let subagents = wait_for(&monitor, |s| !s.is_empty());
    assert!(by_id(&subagents, "a1").steps_recorded);
    assert!(by_id(&subagents, "a1").has_transcript);
}

#[test]
fn pinning_a_finished_subagent_loads_its_full_timeline_even_after_recent_window() {
    let home = tempfile::tempdir().expect("temp dir");
    let claude = Claude::new(home.path(), "session-old");
    let path = claude.subagent(
        "old",
        r#"{"agentType":"Explore","description":"Audit layout","finished":true}"#,
        &[
            &claude_prompt("old", "Audit the layout crate.", "2026-12-01T08:00:00.000Z"),
            r#"{"parentUuid":"old-u1","isSidechain":true,"agentId":"old","type":"assistant","uuid":"old-a1","timestamp":"2026-12-01T08:00:05.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Layout looks clean."}]}}"#,
        ],
    );
    let old_mtime = SystemTime::now() - Duration::from_secs(3600);
    set_modified(&path, old_mtime);

    let monitor = monitor(home.path());
    track(&monitor, AgentTranscriptFormat::ClaudeCode, "session-old", None);

    let subagents = wait_for(&monitor, |s| !s.is_empty());
    let old = by_id(&subagents, "old");
    assert_eq!(old.state, SubagentState::Done);
    assert!(old.has_transcript);
    assert!(monitor.timeline(PARENT, "old").is_none(), "old finished subagent is not followed by default");

    monitor.pin(PARENT, Some("old"));
    let deadline = Instant::now() + Duration::from_secs(5);
    let timeline = loop {
        if let Some(timeline) = monitor.timeline(PARENT, "old") {
            break timeline;
        }
        assert!(Instant::now() <= deadline, "pinned subagent timeline never loaded");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        timeline.items.iter().any(
            |item| matches!(&item.kind, TimelineItemKind::Prompt(text) if text == "Audit the layout crate.")
        ),
        "expected prompt in timeline: {timeline:#?}"
    );
    assert!(
        timeline
            .items
            .iter()
            .any(|item| matches!(&item.kind, TimelineItemKind::Reply(text) if text == "Layout looks clean.")),
        "expected reply in timeline: {timeline:#?}"
    );

    monitor.pin(PARENT, None);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if monitor.timeline(PARENT, "old").is_none() {
            break;
        }
        assert!(Instant::now() <= deadline, "unpinned old subagent stayed followed");
        std::thread::sleep(Duration::from_millis(20));
    }
}
