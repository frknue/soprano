//! Runtime state of an agent attached to a pane tab (`Models/AgentInstance.swift`). The status
//! types themselves live in `soprano-types`.

use std::time::SystemTime;

use soprano_types::{AgentConversation, AgentLaunch, AgentStatus, AgentWaitingReason};

/// Runtime state of a running agent process.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentInstance {
    pub id: String,
    pub profile_id: String,
    pub status: AgentStatus,
    pub started_at: Option<SystemTime>,
    pub exit_code: Option<i32>,
    pub process_id: Option<i32>,
    pub restart_count: u32,
    pub needs_attention: bool,
    pub conversation: Option<AgentConversation>,
    /// The model and thinking level its chat is on, as (option id, value): agents reopen a
    /// conversation on their defaults, so the chat applies them again.
    pub chat_options: Vec<(String, String)>,
    /// What its CLI was started with when launched with a first message (e.g. a dashboard thread):
    /// the first prompt and model. Never persisted — a restored agent resumes its conversation and
    /// must not get its prompt a second time.
    pub launch: Option<AgentLaunch>,
    /// Why a `Waiting` agent waits; `None` in every other status.
    pub waiting_reason: Option<AgentWaitingReason>,
    /// The last thing the agent said in an event, in full (capped).
    pub last_message: Option<String>,
    /// True once the conversation has real history (a turn ran, it was restored/resumed from an
    /// existing conversation, or a CLI hook reported an active conversation), so untouched
    /// newly initialized ACP sessions do not create empty settled rows.
    pub has_conversation_activity: bool,
}

impl AgentInstance {
    /// A freshly starting agent.
    pub fn new(id: impl Into<String>, profile_id: impl Into<String>) -> Self {
        Self::with_launch(id, profile_id, None)
    }

    /// A freshly starting agent launched with an initial prompt/options.
    pub fn with_launch(
        id: impl Into<String>,
        profile_id: impl Into<String>,
        launch: Option<AgentLaunch>,
    ) -> Self {
        let has_prompt = launch.as_ref().is_some_and(|l| !l.prompt.trim().is_empty());
        Self {
            id: id.into(),
            profile_id: profile_id.into(),
            status: AgentStatus::Starting,
            started_at: Some(SystemTime::now()),
            exit_code: None,
            process_id: None,
            restart_count: 0,
            needs_attention: false,
            conversation: None,
            chat_options: Vec::new(),
            launch,
            waiting_reason: None,
            last_message: None,
            has_conversation_activity: has_prompt,
        }
    }
}
