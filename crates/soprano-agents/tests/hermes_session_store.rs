//! Hermes Agent's `state.db`: the dashboard's reader, the session history and the usage
//! statistics, over synthetic databases with the subset of Hermes' schema they read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use soprano_agents::usage::{
    CombinedUsageStatistics, HermesUsageStatistics, UsageGranularity, UsageStatisticsService,
};
use soprano_agents::*;
use soprano_types::AgentConversation;

const SCHEMA: &str = "
    CREATE TABLE sessions (
        id TEXT PRIMARY KEY, source TEXT NOT NULL, model TEXT, model_config TEXT,
        parent_session_id TEXT, session_key TEXT, started_at REAL NOT NULL, ended_at REAL,
        end_reason TEXT, api_call_count INTEGER DEFAULT 0, input_tokens INTEGER DEFAULT 0,
        output_tokens INTEGER DEFAULT 0, cache_read_tokens INTEGER DEFAULT 0,
        cache_write_tokens INTEGER DEFAULT 0, cwd TEXT, git_branch TEXT, billing_provider TEXT,
        estimated_cost_usd REAL, actual_cost_usd REAL, title TEXT, last_activity_at REAL,
        hidden INTEGER NOT NULL DEFAULT 0, archived INTEGER NOT NULL DEFAULT 0,
        transcript_revision INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE messages (
        id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, role TEXT NOT NULL,
        content TEXT, tool_call_id TEXT, tool_calls TEXT, tool_name TEXT, timestamp REAL NOT NULL,
        finish_reason TEXT, reasoning TEXT, reasoning_content TEXT,
        _compressed_summary INTEGER NOT NULL DEFAULT 0, active INTEGER NOT NULL DEFAULT 1,
        compacted INTEGER NOT NULL DEFAULT 0, display_kind TEXT
    );
    CREATE TABLE session_model_usage (
        session_id TEXT NOT NULL, model TEXT NOT NULL, billing_provider TEXT NOT NULL DEFAULT '',
        billing_base_url TEXT NOT NULL DEFAULT '', billing_mode TEXT NOT NULL DEFAULT '',
        task TEXT NOT NULL DEFAULT '', api_call_count INTEGER NOT NULL DEFAULT 0,
        input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0, cache_write_tokens INTEGER NOT NULL DEFAULT 0,
        reasoning_tokens INTEGER NOT NULL DEFAULT 0, estimated_cost_usd REAL NOT NULL DEFAULT 0,
        actual_cost_usd REAL NOT NULL DEFAULT 0, cost_status TEXT, first_seen REAL, last_seen REAL,
        PRIMARY KEY (session_id, model, billing_provider, billing_base_url, billing_mode, task)
    );
";

/// 2026-10-01T00:00:00Z.
const T0: f64 = 1_790_812_800.0;

fn exec(path: &Path, sql: &str) {
    let connection = rusqlite::Connection::open(path).expect("open");
    connection.execute_batch(sql).expect("sql");
}

/// A Hermes database at `path` (WAL mode, as Hermes keeps it).
fn database(path: &Path) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    exec(path, &format!("PRAGMA journal_mode = WAL; {SCHEMA}"));
}

fn session(id: &str, cwd: Option<&str>, extra: &str) -> String {
    let cwd = cwd.map_or("NULL".to_owned(), |c| format!("'{c}'"));
    format!("INSERT INTO sessions (id, source, started_at, cwd) VALUES ('{id}', 'cli', {T0}, {cwd}); {extra}")
}

fn message(session: &str, role: &str, content: &str, at: f64) -> String {
    format!(
        "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('{session}', '{role}', '{}', {at});",
        content.replace('\'', "''")
    )
}

fn tool_calls(session: &str, calls: &str, at: f64) -> String {
    format!(
        "INSERT INTO messages (session_id, role, content, tool_calls, timestamp) VALUES ('{session}', 'assistant', '', '{}', {at});",
        calls.replace('\'', "''")
    )
}

fn tool_result(session: &str, call_id: &str, content: &str, at: f64) -> String {
    format!(
        "INSERT INTO messages (session_id, role, content, tool_call_id, timestamp) VALUES ('{session}', 'tool', '{}', '{call_id}', {at});",
        content.replace('\'', "''")
    )
}

fn reader(home: &Path, id: &str, database: Option<&Path>) -> HermesTranscriptReader {
    let conversation = AgentConversation {
        id: id.into(),
        cwd: None,
        transcript_path: database.map(|p| p.to_string_lossy().into_owned()),
    };
    let source = AgentTranscriptSource::new("hermes", Some(&conversation)).expect("source");
    HermesTranscriptReader::with_environment(source, home, HashMap::new())
}

fn kinds(timeline: &AgentTimeline) -> Vec<TimelineItemKind> {
    timeline.items.iter().map(|i| i.kind.clone()).collect()
}

#[test]
fn hermes_is_a_transcript_format_read_from_its_session_database() {
    assert_eq!(AgentTranscriptFormat::from_profile_id("hermes"), Some(AgentTranscriptFormat::Hermes));
    assert!(AgentTranscriptFormat::ALL.contains(&AgentTranscriptFormat::Hermes));
}

#[test]
fn a_session_reads_as_prompts_thinking_replies_and_tool_calls_paired_with_their_results() {
    let home = tempfile::tempdir().expect("home");
    let db = home.path().join(".hermes/state.db");
    database(&db);
    let calls = r#"[{"id":"call_1","call_id":"call_1","type":"function","function":{"name":"terminal","arguments":"{\"command\": \"cargo test\"}"}},
        {"id":"call_2","type":"function","function":{"name":"patch","arguments":"{\"path\": \"/repo/src/lib.rs\", \"old_string\": \"a\", \"new_string\": \"b\"}"}}]"#;
    exec(
        &db,
        &[
            session("local-1", Some("/repo"), ""),
            message("local-1", "user", "Run the tests\n--- Attached Context ---\n\nfile body", T0 + 1.0),
            format!(
                "INSERT INTO messages (session_id, role, content, reasoning_content, timestamp) VALUES ('local-1', 'assistant', 'Running them now.', 'Should run cargo.', {});",
                T0 + 2.0
            ),
            tool_calls("local-1", calls, T0 + 3.0),
            tool_result("local-1", "call_1", r#"{"output": "test result: ok", "exit_code": 0, "error": null}"#, T0 + 4.0),
            tool_result("local-1", "call_2", r#"{"success": false, "error": "old_string not found"}"#, T0 + 5.0),
            // A rewound row never shows.
            "INSERT INTO messages (session_id, role, content, timestamp, active) VALUES ('local-1', 'assistant', 'rewound', 9, 0);".into(),
        ]
        .concat(),
    );

    let mut reader = reader(home.path(), "local-1", Some(&db));
    let timeline = reader.read_appended().expect("timeline");
    let items = kinds(&timeline);
    assert_eq!(items[0], TimelineItemKind::Prompt("Run the tests".into()));
    assert_eq!(items[1], TimelineItemKind::Thinking("Should run cargo.".into()));
    assert_eq!(items[2], TimelineItemKind::Reply("Running them now.".into()));
    assert_eq!(items.len(), 5);
    let bash = timeline.items[3].tool_call().expect("terminal call");
    assert_eq!((bash.name.as_str(), bash.summary.as_str()), ("Bash", "cargo test"));
    assert_eq!(bash.state, ToolCallState::Succeeded);
    assert_eq!(bash.output.as_deref(), Some("test result: ok"));
    let edit = timeline.items[4].tool_call().expect("patch call");
    assert_eq!((edit.name.as_str(), edit.summary.as_str()), ("Edit", "src/lib.rs"));
    assert_eq!(edit.state, ToolCallState::Failed);
    assert_eq!(edit.output.as_deref(), Some("old_string not found"));
    assert_eq!(edit.diff.as_deref(), Some("-a\n+b"));
    assert_eq!(reader.watched_path(), Some(db.clone()));
}

#[test]
fn new_messages_are_read_incrementally_and_a_rewrite_reloads_the_session() {
    let home = tempfile::tempdir().expect("home");
    let db = home.path().join(".hermes/state.db");
    database(&db);
    exec(&db, &[session("local-2", Some("/repo"), ""), message("local-2", "user", "first", T0)].concat());
    let calls = r#"[{"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"path\": \"/repo/README.md\"}"}}]"#;

    let mut reader = reader(home.path(), "local-2", Some(&db));
    assert_eq!(reader.read_appended().map(|t| t.items.len()), Some(1));
    assert_eq!(reader.read_appended(), None, "nothing changed");

    exec(&db, &tool_calls("local-2", calls, T0 + 1.0));
    let timeline = reader.read_appended().expect("the call");
    let call = timeline.items[1].tool_call().expect("call");
    assert_eq!(
        (call.name.as_str(), call.summary.as_str(), call.state),
        ("Read", "README.md", ToolCallState::Running)
    );

    exec(&db, &tool_result("local-2", "c1", "# Readme", T0 + 2.0));
    let timeline = reader.read_appended().expect("the result");
    assert_eq!(timeline.items[1].tool_call().map(|c| c.state), Some(ToolCallState::Succeeded));

    exec(&db, &message("local-2", "user", "second", T0 + 3.0));
    assert_eq!(
        kinds(&reader.read_appended().expect("prompt")).last(),
        Some(&TimelineItemKind::Prompt("second".into()))
    );

    // A rewind marks rows inactive and bumps the revision: the session reloads without them.
    exec(&db, "UPDATE messages SET active = 0 WHERE id > 1; UPDATE sessions SET transcript_revision = 1;");
    let timeline = reader.read_appended().expect("reloaded");
    assert_eq!(kinds(&timeline), vec![TimelineItemKind::Prompt("first".into())]);
}

#[test]
fn a_conversation_continued_after_compression_shows_every_segment_from_either_id() {
    let home = tempfile::tempdir().expect("home");
    let db = home.path().join(".hermes/state.db");
    database(&db);
    exec(
        &db,
        &[
            session("seg-1", Some("/repo"), "UPDATE sessions SET end_reason = 'compression', ended_at = 1 WHERE id = 'seg-1';"),
            "INSERT INTO sessions (id, source, started_at, cwd, parent_session_id) VALUES ('seg-2', 'cli', 2, '/repo', 'seg-1');".into(),
            // A subagent the first segment delegated to is not part of the conversation.
            r#"INSERT INTO sessions (id, source, started_at, cwd, parent_session_id, model_config) VALUES ('sub-1', 'subagent', 2, '/repo', 'seg-1', '{"_delegate_from": "seg-1"}');"#.into(),
            message("seg-1", "user", "before", T0),
            message("sub-1", "user", "subagent work", T0 + 1.0),
            "INSERT INTO messages (session_id, role, content, timestamp, _compressed_summary) VALUES ('seg-2', 'user', 'summary of before', 3, 1);".into(),
            message("seg-2", "user", "after", T0 + 2.0),
        ]
        .concat(),
    );

    for id in ["seg-1", "seg-2"] {
        let timeline = reader(home.path(), id, Some(&db)).read_appended().expect("timeline");
        assert_eq!(
            kinds(&timeline),
            vec![
                TimelineItemKind::Prompt("before".into()),
                TimelineItemKind::notice("Context compressed", false),
                TimelineItemKind::Prompt("after".into()),
            ],
            "read from {id}"
        );
    }

    exec(&db, &message("seg-2", "assistant", "done", T0 + 4.0));
    let mut follower = reader(home.path(), "seg-1", Some(&db));
    assert_eq!(
        kinds(&follower.read_appended().expect("timeline")).last(),
        Some(&TimelineItemKind::Reply("done".into()))
    );
}

#[test]
fn the_locator_finds_a_session_in_the_default_database_or_the_profile_that_holds_it() {
    let home = tempfile::tempdir().expect("home");
    let default_db = home.path().join(".hermes/state.db");
    let profile_db = home.path().join(".hermes/profiles/work/state.db");
    database(&default_db);
    database(&profile_db);
    exec(&default_db, &session("local-default", Some("/repo"), ""));
    exec(&profile_db, &session("local-work", Some("/repo"), ""));

    let locate = |id| AgentTranscriptLocator::transcript_path(AgentTranscriptFormat::Hermes, id, home.path());
    assert_eq!(locate("local-default"), Some(default_db.clone()));
    assert_eq!(locate("local-work"), Some(profile_db.clone()));
    assert_eq!(locate("local-missing"), None);
    assert_eq!(
        hermes_database_paths(home.path(), &HashMap::new()),
        vec![default_db.clone(), profile_db.clone()]
    );

    // A reported database that does not hold the session falls back to the search.
    exec(&profile_db, &message("local-work", "user", "hello", T0));
    let timeline = reader(home.path(), "local-work", Some(&default_db)).read_appended().expect("timeline");
    assert_eq!(kinds(&timeline), vec![TimelineItemKind::Prompt("hello".into())]);
}

fn history_fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let home = tempfile::tempdir().expect("home");
    let default_db = home.path().join(".hermes/state.db");
    let profile_db = home.path().join(".hermes/profiles/work/state.db");
    database(&default_db);
    database(&profile_db);
    exec(
        &default_db,
        &[
            // A titled conversation compressed once: listed once, under its tip.
            session(
                "conv-root",
                Some("/repo"),
                "UPDATE sessions SET title = 'Fix the build', end_reason = 'compression', ended_at = 1,
                 model = 'anthropic/claude-opus-5', git_branch = 'main' WHERE id = 'conv-root';",
            ),
            format!(
                "INSERT INTO sessions (id, source, started_at, cwd, parent_session_id, last_activity_at) VALUES ('conv-tip', 'cli', {}, '/repo', 'conv-root', {});",
                T0 + 10.0,
                T0 + 100.0
            ),
            message("conv-root", "user", "Fix the build please", T0 + 1.0),
            message("conv-root", "assistant", "Looking at it.", T0 + 2.0),
            message("conv-tip", "user", "And run the tests", T0 + 11.0),
            message("conv-tip", "assistant", "All green.", T0 + 12.0),
            // Untitled: named after its first prompt.
            session("untitled", Some("/repo"), ""),
            message("untitled", "user", "What does this repo do?", T0 + 5.0),
            // Left out: no folder, a tool session, a subagent run, a hidden Bot Mode chat.
            session("no-cwd", None, ""),
            message("no-cwd", "user", "telegram chat", T0),
            "INSERT INTO sessions (id, source, started_at, cwd) VALUES ('tool-1', 'tool', 1, '/repo');".into(),
            message("tool-1", "user", "tool run", T0),
            r#"INSERT INTO sessions (id, source, started_at, cwd, parent_session_id, model_config) VALUES ('sub-1', 'subagent', 1, '/repo', 'conv-root', '{"_delegate_from": "conv-root"}');"#.into(),
            message("sub-1", "user", "subagent task", T0),
            "INSERT INTO sessions (id, source, started_at, cwd, hidden) VALUES ('hidden-1', 'local', 1, '/repo', 1);".into(),
            message("hidden-1", "user", "bot chat", T0),
        ]
        .concat(),
    );
    exec(
        &profile_db,
        &[session("work-1", Some("/work"), ""), message("work-1", "user", "Profile task", T0)].concat(),
    );
    (home, default_db, profile_db)
}

#[test]
fn history_lists_one_entry_per_hermes_conversation_that_ran_in_a_folder() {
    let (home, default_db, profile_db) = history_fixture();
    let mut index = AgentSessionIndex::new(home.path().to_path_buf(), HashMap::new(), None);
    let outcome = index.refresh();
    let sessions: HashMap<&str, &AgentSessionSummary> = outcome
        .sessions
        .iter()
        .filter(|s| s.format == AgentTranscriptFormat::Hermes)
        .map(|s| (s.id.as_str(), s))
        .collect();
    let mut ids: Vec<&str> = sessions.keys().copied().collect();
    ids.sort();
    assert_eq!(ids, ["conv-tip", "untitled", "work-1"]);

    let conversation = sessions["conv-tip"];
    assert_eq!(conversation.profile_id, "hermes");
    assert_eq!(conversation.title, "Fix the build");
    assert_eq!(conversation.cwd.as_deref(), Some("/repo"));
    assert_eq!(conversation.git_branch.as_deref(), Some("main"));
    assert_eq!(conversation.model.as_deref(), Some("claude-opus-5"));
    assert_eq!(conversation.message_count, 4);
    assert_eq!(conversation.first_prompt.as_deref(), Some("Fix the build please"));
    assert_eq!(conversation.last_message_text.as_deref(), Some("All green."));
    assert_eq!(conversation.subagent_count, 1);
    assert_eq!(conversation.created_at.map(|d| d.timestamp()), Some(T0 as i64));
    assert_eq!(conversation.updated_at.timestamp(), T0 as i64 + 100);
    assert_eq!(conversation.transcript_path.as_deref(), Some(default_db.as_path()));
    assert_eq!(sessions["untitled"].title, "What does this repo do?");
    assert_eq!(sessions["work-1"].transcript_path.as_deref(), Some(profile_db.as_path()));

    // One database is one cached source, however many sessions it holds.
    assert_eq!(index.refresh().reparsed_files, 0);
    exec(&default_db, &message("untitled", "assistant", "It multiplexes terminals.", T0 + 6.0));
    let again = index.refresh();
    assert_eq!(again.reparsed_files, 1);
    let untitled = again.sessions.iter().find(|s| s.id == "untitled").expect("untitled");
    assert_eq!(untitled.last_message_text.as_deref(), Some("It multiplexes terminals."));
}

#[test]
fn a_hermes_history_entry_resumes_in_the_profile_its_database_belongs_to() {
    let (home, default_db, profile_db) = history_fixture();
    let sessions = AgentSessionIndex::new(home.path().to_path_buf(), HashMap::new(), None).refresh().sessions;
    let find = |id: &str| sessions.iter().find(|s| s.id == id).expect("session").clone();

    let work = find("work-1");
    assert_eq!(work.resume_command(), "hermes -p work --resume work-1");
    assert_eq!(work.short_agent_label(), "Hermes");
    assert_eq!(AgentSessionSummary::full_agent_label(AgentTranscriptFormat::Hermes), "Hermes");
    let conversation = work.conversation();
    assert_eq!(conversation.cwd.as_deref(), Some("/work"));
    assert_eq!(conversation.transcript_path.as_deref(), Some(profile_db.to_string_lossy().as_ref()));
    assert!(Path::new(conversation.transcript_path.as_deref().unwrap()).is_absolute());
    assert_eq!(conversation.resume_arguments("hermes", &[]), ["-p", "work", "--resume", "work-1"]);

    let default = find("conv-tip");
    assert_eq!(default.resume_command(), "hermes --resume conv-tip");
    let conversation = default.conversation();
    assert_eq!(conversation.transcript_path.as_deref(), Some(default_db.to_string_lossy().as_ref()));
    assert_eq!(conversation.resume_arguments("hermes", &[]), ["--resume", "conv-tip"]);
}

#[test]
fn usage_sums_each_model_with_the_cost_hermes_recorded() {
    let home = tempfile::tempdir().expect("home");
    let temp = tempfile::tempdir().expect("temp");
    let project = home.path().join("git/app");
    std::fs::create_dir_all(&project).expect("project");
    let db = home.path().join(".hermes/state.db");
    database(&db);
    let cwd = project.to_string_lossy();
    exec(
        &db,
        &[
            session("s1", Some(&cwd), "UPDATE sessions SET billing_provider = 'anthropic' WHERE id = 's1';"),
            session("s2", Some(&cwd), ""),
            format!(
                "INSERT INTO session_model_usage (session_id, model, billing_provider, api_call_count, input_tokens, output_tokens, cache_read_tokens, estimated_cost_usd, actual_cost_usd, first_seen, last_seen)
                 VALUES ('s1', 'anthropic/claude-opus-5', 'anthropic', 3, 1000, 200, 5000, 0.30, 0.25, {T0}, {});
                 INSERT INTO session_model_usage (session_id, model, billing_provider, task, api_call_count, input_tokens, output_tokens, estimated_cost_usd, first_seen, last_seen)
                 VALUES ('s2', 'anthropic/claude-opus-5', 'anthropic', 'cache_warm', 1, 100, 0, 0.05, {T0}, {});
                 INSERT INTO session_model_usage (session_id, model, billing_provider, api_call_count, input_tokens, output_tokens, first_seen, last_seen)
                 VALUES ('s2', 'local-model', '', 2, 50, 10, {T0}, {});",
                T0 + 60.0,
                T0 + 120.0,
                T0 + 180.0
            ),
        ]
        .concat(),
    );

    let statistics = HermesUsageStatistics::with_databases(vec![db], home.path().into(), temp.path().into());
    statistics.sync().expect("nothing to sync");
    let groups = statistics.groups(None, UsageGranularity::Day).expect("groups");
    let opus: Vec<_> = groups.iter().filter(|g| g.model == "claude-opus-5").collect();
    assert_eq!(opus.len(), 1);
    let opus = opus[0];
    assert_eq!(
        (opus.provider.as_str(), opus.agent.as_str(), opus.folder.as_str()),
        ("anthropic", "hermes", "-git-app")
    );
    assert_eq!(opus.totals.requests, 4);
    assert_eq!(opus.totals.input_tokens, 1_100);
    assert_eq!(opus.totals.output_tokens, 200);
    assert_eq!(opus.totals.cache_read_tokens, 5_000);
    // The actual cost where the provider reported one, else Hermes' estimate.
    assert!((opus.totals.cost() - 0.30).abs() < 1e-9);
    assert_eq!(opus.totals.unpriced_requests, 0);

    let local = groups.iter().find(|g| g.model == "local-model").expect("local model");
    assert_eq!(local.provider, "hermes");
    assert_eq!((local.totals.requests, local.totals.unpriced_requests), (2, 2));
    assert_eq!(local.totals.cost(), 0.0);

    let since = chrono::DateTime::from_timestamp(T0 as i64 + 150, 0);
    let recent = statistics.groups(since, UsageGranularity::Hour).expect("groups");
    assert_eq!(recent.iter().map(|g| g.model.as_str()).collect::<Vec<_>>(), ["local-model"]);

    let combined = CombinedUsageStatistics::new(vec![Arc::new(statistics)]);
    assert_eq!(combined.groups(None, UsageGranularity::Day).expect("groups").len(), 2);
}

#[test]
fn usage_falls_back_to_session_totals_in_databases_without_model_usage() {
    let home = tempfile::tempdir().expect("home");
    let db = home.path().join(".hermes/profiles/old/state.db");
    std::fs::create_dir_all(db.parent().unwrap()).expect("mkdir");
    exec(
        &db,
        &format!(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT, model TEXT, started_at REAL, cwd TEXT,
                input_tokens INTEGER, output_tokens INTEGER, estimated_cost_usd REAL, billing_provider TEXT);
             INSERT INTO sessions VALUES ('old-1', 'cli', 'openai/gpt-6', {T0}, NULL, 400, 100, 0.02, 'openai');
             INSERT INTO sessions VALUES ('old-2', 'cli', 'openai/gpt-6', {T0}, NULL, 0, 0, 0, 'openai');"
        ),
    );

    let temp = tempfile::tempdir().expect("temp");
    let statistics =
        HermesUsageStatistics::with_environment(home.path().into(), temp.path().into(), HashMap::new());
    let groups = statistics.groups(None, UsageGranularity::Day).expect("groups");
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(
        (group.provider.as_str(), group.model.as_str(), group.folder.as_str()),
        ("openai", "gpt-6", "-")
    );
    assert_eq!((group.totals.requests, group.totals.input_tokens, group.totals.output_tokens), (1, 400, 100));
    assert!((group.totals.cost() - 0.02).abs() < 1e-9);
}
