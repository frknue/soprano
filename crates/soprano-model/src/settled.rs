//! Lightweight settled thread records: finished agent conversations moved out of the live
//! workspace onto the Settled shelf, keeping zero running processes while remaining searchable,
//! readable from their on-disk transcript, and one message away from reopening.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use soprano_types::AgentConversation;

use crate::session::ReferenceDate;
use crate::terminal_title;

/// One finished agent thread on the Settled shelf.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettledThread {
    pub id: String,
    pub title: String,
    pub window_title: String,
    pub profile_id: String,
    pub profile_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_name: Option<String>,
    pub conversation: AgentConversation,
    /// Model, thinking level, and mode options captured at settlement so reopening restores them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chat_options: Vec<(String, String)>,
    #[serde(default)]
    pub was_chat: bool,
    pub settled_at: ReferenceDate,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

impl SettledThread {
    /// Display title using Soprano's standard terminal/agent title cleanup rules.
    pub fn display_title(&self) -> String {
        terminal_title::display(&self.title, self.cwd.as_deref(), Some(&self.profile_name))
    }

    /// Project folder name (or window title fallback) for headers and monograms.
    pub fn project(&self) -> String {
        if !self.window_title.trim().is_empty() {
            return self.window_title.clone();
        }
        self.cwd.as_deref().and_then(crate::file_url::last_segment).unwrap_or(&self.profile_name).to_owned()
    }

    /// When this thread was settled, as a `SystemTime`.
    pub fn settled_system_time(&self) -> SystemTime {
        self.settled_at.to_system_time().unwrap_or(UNIX_EPOCH)
    }

    /// `session ▸ project ▸ title`, for tooltips.
    pub fn location(&self) -> String {
        [self.session_name.clone(), Some(self.project()), Some(self.display_title())]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" ▸ ")
    }

    /// Case-insensitive search across title, project, agent name, branch, cwd, and last message.
    pub fn matches(&self, query: &str) -> bool {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return true;
        }
        [
            Some(self.display_title()),
            Some(self.window_title.clone()),
            Some(self.profile_name.clone()),
            self.branch.clone(),
            self.cwd.clone(),
            self.last_message.clone(),
        ]
        .into_iter()
        .flatten()
        .any(|text| text.to_lowercase().contains(&needle))
    }
}
