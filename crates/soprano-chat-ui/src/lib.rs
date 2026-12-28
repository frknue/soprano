//! soprano-chat-ui: Soprano's chat in GPUI — the timeline of turns (also the Agent Dashboard's
//! transcript view) and the chat tab with its floating composer. See docs/rust-rewrite/PLAN.md.
//!
//! - [`TimelineView`]: the turns of any [`TimelineSource`] (a chat session, or a terminal
//!   agent's transcript through [`TranscriptSource`]).
//! - [`ChatView`]: a chat tab — timeline plus [`ComposerView`] over an `AgentChatSession`.
//! - [`ActivityLine`]: what an agent is doing right now, in one line.
//! - [`SubagentsPanel`]: the chat's Subagents section above the composer.
//!
//! Windows showing these need gpui-component's `Root` (text selection, inputs) and
//! `soprano_ui::init`.

pub mod activity;
pub mod attachments;
pub mod branch_switcher;
pub mod changed_file_tree;
pub mod chat_view;
pub mod composer;
pub mod composer_logic;
mod composer_parts;
pub mod dictation;
pub mod format;
pub mod keys;
pub mod mentions;
pub mod model_picker;
pub mod notes;
mod popovers;
mod row_views;
pub mod rows;
pub mod source;
pub mod subagent_drawer;
pub mod subagents;
pub mod timeline_view;
#[cfg(test)]
mod view_tests;
#[cfg(test)]
mod view_tests_composer;
#[cfg(test)]
mod view_tests_editing;
#[cfg(test)]
mod view_tests_panels;
#[cfg(test)]
mod view_tests_rows;
#[cfg(test)]
mod view_tests_timeline;
pub mod widgets;
pub mod work_log;

pub use activity::{ActivityLine, activity_parts};
pub use attachments::Attachment;
pub use branch_switcher::{BranchSwitcher, BranchSwitcherEvent};
pub use chat_view::{ChatView, ChatViewEvent};
pub use composer::{ComposerEvent, ComposerView};
pub use composer_logic::{AvailableChatAgent, ModelChoice};
pub use composer_parts::agent_glyph;
pub use model_picker::{ModelPicker, ModelPickerContext, ModelPickerEvent};
pub use notes::{ComposerNote, NoteSubject};
pub use popovers::PopoverKind;
pub use rows::{
    TimelineExpansion, TimelineRow, TimelineRowContent, find_matching_rows, fold_label, timeline_rows,
    timeline_rows_with_dividers,
};
pub use source::{ArchivedSegment, SessionSource, SharedSession, TimelineSource, TranscriptSource};
pub use subagent_drawer::{DEFAULT_DRAWER_WIDTH, SubagentDrawer, SubagentDrawerEvent};
pub use subagents::{SubagentsPanel, SubagentsPanelEvent};
pub use timeline_view::{TimelineEvent, TimelineView};
