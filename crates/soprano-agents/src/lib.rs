//! soprano-agents: reading agent CLIs' own transcripts (Claude Code, Codex, omp, OpenCode,
//! Antigravity, Hermes) into one timeline, following them for the Agent Dashboard, the chat's
//! turn model, the dashboard's snapshot and grouping, session history, and the usage history
//! (omp, Antigravity, Hermes) for the statistics board. No UI; see
//! docs/rust-rewrite/PLAN.md.

pub mod activity;
pub mod agy;
pub mod chat_turns;
pub mod claude;
pub mod codex;
mod codex_segments;
pub mod dashboard;
pub mod hermes;
pub mod history;
pub mod json;
pub mod omp;
pub mod omp_edit_preview;
pub mod opencode;
pub mod opencode_reader;
pub mod store;
pub mod subagents;
pub mod timeline;
pub mod transcript_thread;
pub mod usage;

pub use activity::{ActivityTone, AgentTimelineActivity, activity_duration};
pub use agy::AgyTranscriptDecoder;
pub use chat_turns::{
    ApprovalDecision, ApprovalKind, ApprovalOption, ApprovalOptions, ApprovalRequest, ChangedFileStat,
    ChatThread, FileChange, FileChangeKind, ToolCall, ToolCategory, Turn, TurnCommand, TurnItem,
    TurnItemKind, TurnItemStatus, TurnStatus, UserInputOption, UserInputQuestion, UserInputRequest,
    UserMessage, diff_line_count, turn_duration_text,
};
pub use claude::ClaudeTranscriptDecoder;
pub use codex::CodexRolloutDecoder;
pub use dashboard::{
    AgentDashboardEntry, AgentDashboardSection, AgentDashboardSnapshot, DashboardEntryStatus,
};
pub use hermes::{HermesMessageDecoder, HermesTranscriptReader, hermes_database_paths};
pub use history::{
    AgentSessionIndex, AgentSessionSummary, HistoryMessageRole, HistoryProjectGroup, HistoryQuery,
    HistoryQueryResult, HistoryRefreshOutcome, HistoryScope, HistorySessionItem, HistorySort,
    HistoryTurnSnippet, extract_match_snippet, format_relative_age, query_sessions,
};
pub use json::{JsonValue, JsonValueExt};
pub use omp::OmpSessionDecoder;
pub use omp_edit_preview::omp_edit_changes;
pub use opencode::{OpenCodeMessageDecoder, PartRow};
pub use opencode_reader::OpenCodeTranscriptReader;
pub use store::{
    AgentTranscriptLocator, AgentTranscriptReader, AgentTranscriptSource, AgentTranscriptStore,
    TranscriptFollower,
};
pub use subagents::{SubagentMonitor, SubagentSnapshot};
pub use timeline::{
    AgentTimeline, AgentTimelineItem, AgentToolCall, AgentToolResult, AgentTranscriptDecoding,
    AgentTranscriptEntry, AgentTranscriptFormat, Date, TimelineItemKind, ToolCallState, date_from_millis,
    date_from_value, diff_excerpt, display_path, excerpt, first_line, first_line_limited, parse_date,
};
