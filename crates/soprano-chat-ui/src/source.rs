//! What a timeline shows and answers to (`ChatTimelineSource`): a chat tab's
//! [`AgentChatSession`], or the Agent Dashboard's read-only view of a terminal agent's
//! transcript ([`TranscriptSource`]).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use soprano_agents::{ChatThread, Turn, TurnItem, TurnItemKind, UserMessage};
use soprano_chat::{AgentChatSession, ChatInteraction, ChatPhase, RewindSupport, build_handoff_context};

pub trait TimelineSource: 'static {
    fn thread(&self) -> ChatThread;
    /// What the timeline says while the conversation has no turns.
    fn empty_timeline_text(&self, agent_name: &str) -> String;
    /// Handoff dividers placed after the given 1-based turn count (`(turn_count, label)`).
    fn dividers(&self) -> Vec<(usize, String)> {
        Vec::new()
    }
    /// A queued message can be steered into the running turn.
    fn can_send_queued_now(&self) -> bool {
        false
    }
    fn choose_permission_option(&self, _option_id: &str) {}
    fn send_queued_prompt_now(&self, _id: &str) {}
    fn remove_queued_prompt(&self, _id: &str) {}
    /// A queued message's text can come back to the composer.
    fn can_edit_queued(&self) -> bool {
        false
    }
    /// The queued message whose text is in the composer.
    fn editing_queued(&self) -> Option<String> {
        None
    }
    /// The conversation can go back to before `turn_id`'s message now, and what that can undo.
    fn rewind_support(&self, _turn_id: &str) -> Option<RewindSupport> {
        None
    }
    /// Goes back to before `turn_id`'s message, whose text the composer then gets.
    fn rewind_to(&self, _turn_id: &str, _restore_files: bool) {}
    /// Known slash command / skill names (without leading `/`) rendered as inline badges in
    /// user messages.
    fn known_commands(&self) -> Arc<HashSet<String>> {
        Arc::new(HashSet::new())
    }
    /// Monotonic version bumped whenever [`Self::known_commands`] changes.
    fn commands_version(&self) -> u64 {
        0
    }
}

/// The chat tab's session as the timeline reads it.
pub type SharedSession = Rc<RefCell<AgentChatSession>>;

/// Earlier turns from a previous agent in the same chat tab, kept visible above a divider.
#[derive(Clone, Debug)]
pub struct ArchivedSegment {
    pub agent_name: String,
    pub turns: Vec<Turn>,
    pub divider_label: String,
}

type CommandsCache = Option<((u64, usize), Arc<HashSet<String>>)>;

/// [`TimelineSource`] over a chat tab's live session plus any archived segments from prior agents.
pub struct SessionSource {
    session: SharedSession,
    archived: RefCell<Vec<ArchivedSegment>>,
    /// Command names seen before agent switches so archived user messages keep their badges.
    archived_commands: RefCell<HashSet<String>>,
    /// Cached union of live + archived command names, keyed by `(commands_version, archived_len)`.
    commands_cache: RefCell<CommandsCache>,
}

impl SessionSource {
    pub fn new(session: SharedSession) -> Self {
        Self {
            session,
            archived: RefCell::new(Vec::new()),
            archived_commands: RefCell::new(HashSet::new()),
            commands_cache: RefCell::new(None),
        }
    }

    /// Build the changed rows directly from borrowed turns. The empty state
    /// uses the ordinary timeline path, including any archived segments.
    pub(crate) fn updated_rows(
        &self,
        prefix: &mut Option<crate::rows::LivePrefix>,
        expansion: &crate::rows::TimelineExpansion,
    ) -> Option<(usize, Vec<crate::rows::TimelineRow>, bool)> {
        let session = self.session.borrow();
        let builder = session.builder();
        let thread = builder.thread();
        if thread.turns.is_empty() {
            return None;
        }
        let (start, rows) = crate::rows::live_rows(
            prefix,
            thread,
            builder.history_revision(),
            &self.archived.borrow(),
            session.queued_messages(),
            expansion,
        );
        Some((start, rows, thread.is_running()))
    }

    /// Snapshots the live session's turns (if any) into an archived segment before swapping to
    /// `new_agent_name`. When the live session has no turns yet but earlier archived segments
    /// exist, updates the latest divider label instead of stacking empty dividers.
    pub fn archive_current(&self, old_agent_name: &str, new_agent_name: &str) {
        let divider_label = format!("Switched to {new_agent_name}");
        let (live_turns, live_commands): (Vec<Turn>, Vec<String>) = {
            let session = self.session.borrow();
            (session.thread().turns, session.commands().iter().map(|c| c.name.clone()).collect())
        };
        if !live_commands.is_empty() {
            self.archived_commands.borrow_mut().extend(live_commands);
            *self.commands_cache.borrow_mut() = None;
        }
        let mut archived = self.archived.borrow_mut();
        if live_turns.is_empty() {
            if let Some(last) = archived.last_mut() {
                last.divider_label = divider_label;
            }
            return;
        }
        let seg_index = archived.len() + 1;
        let prefixed: Vec<Turn> =
            live_turns.into_iter().map(|turn| prefix_turn(turn, &format!("seg-{seg_index}"))).collect();
        archived.push(ArchivedSegment {
            agent_name: old_agent_name.to_owned(),
            turns: prefixed,
            divider_label,
        });
    }

    /// Compact context summary across all archived segments, for the new agent's first prompt.
    pub fn handoff_context(&self) -> Option<String> {
        let archived = self.archived.borrow();
        let refs: Vec<(&str, &[Turn])> =
            archived.iter().map(|seg| (seg.agent_name.as_str(), seg.turns.as_slice())).collect();
        build_handoff_context(&refs)
    }

    pub fn has_archived_turns(&self) -> bool {
        !self.archived.borrow().is_empty()
    }
}

fn prefix_turn(mut turn: Turn, prefix: &str) -> Turn {
    turn.id = format!("{prefix}:{}", turn.id);
    turn.user_message = prefix_user_message(turn.user_message, prefix);
    for steer in &mut turn.steers {
        steer.id = format!("{prefix}:{}", steer.id);
    }
    for item in &mut turn.items {
        prefix_item(item, prefix);
    }
    turn
}

fn prefix_user_message(mut message: UserMessage, prefix: &str) -> UserMessage {
    message.id = format!("{prefix}:{}", message.id);
    message
}

fn prefix_item(item: &mut TurnItem, prefix: &str) {
    item.id = format!("{prefix}:{}", item.id);
    match &mut item.kind {
        TurnItemKind::Approval(req) => req.id = format!("{prefix}:{}", req.id),
        TurnItemKind::UserInput(req) => req.id = format!("{prefix}:{}", req.id),
        _ => {}
    }
}

impl TimelineSource for SessionSource {
    fn thread(&self) -> ChatThread {
        let live = self.session.borrow().thread();
        let archived = self.archived.borrow();
        if archived.is_empty() {
            return live;
        }
        let mut turns =
            Vec::with_capacity(archived.iter().map(|s| s.turns.len()).sum::<usize>() + live.turns.len());
        for segment in archived.iter() {
            turns.extend(segment.turns.iter().cloned());
        }
        turns.extend(live.turns);
        ChatThread { preamble: live.preamble, turns, queue: live.queue }
    }

    fn dividers(&self) -> Vec<(usize, String)> {
        let archived = self.archived.borrow();
        let mut result = Vec::with_capacity(archived.len());
        let mut count = 0usize;
        for segment in archived.iter() {
            count += segment.turns.len();
            result.push((count, segment.divider_label.clone()));
        }
        result
    }

    fn empty_timeline_text(&self, agent_name: &str) -> String {
        session_empty_text(*self.session.borrow().phase() == ChatPhase::Starting, agent_name)
    }

    fn can_send_queued_now(&self) -> bool {
        let session = self.session.borrow();
        *session.phase() == ChatPhase::Working && session.supports_steering()
    }

    fn choose_permission_option(&self, option_id: &str) {
        self.session.borrow_mut().choose_permission_option(option_id);
    }

    fn send_queued_prompt_now(&self, id: &str) {
        self.session.borrow_mut().send_queued_prompt_now(id);
    }

    fn remove_queued_prompt(&self, id: &str) {
        self.session.borrow_mut().remove_queued_prompt(id);
    }

    fn can_edit_queued(&self) -> bool {
        // The composer answers the agent's question first.
        !matches!(self.session.borrow().interaction(), Some(ChatInteraction::Question(_)))
    }

    fn editing_queued(&self) -> Option<String> {
        self.session.borrow().editing_queued().map(str::to_owned)
    }

    fn rewind_support(&self, turn_id: &str) -> Option<RewindSupport> {
        let session = self.session.borrow();
        session.rewind_support().filter(|_| session.can_rewind_to(turn_id))
    }

    fn rewind_to(&self, turn_id: &str, restore_files: bool) {
        self.session.borrow_mut().rewind_to(turn_id, restore_files);
    }

    fn known_commands(&self) -> Arc<HashSet<String>> {
        let key = (self.session.borrow().commands_version(), self.archived_commands.borrow().len());
        if let Some((cached_key, cached)) = self.commands_cache.borrow().as_ref()
            && *cached_key == key
        {
            return Arc::clone(cached);
        }
        let mut set = self.archived_commands.borrow().clone();
        for command in self.session.borrow().commands() {
            set.insert(command.name.clone());
        }
        let arc = Arc::new(set);
        *self.commands_cache.borrow_mut() = Some((key, Arc::clone(&arc)));
        arc
    }

    fn commands_version(&self) -> u64 {
        let live = self.session.borrow().commands_version();
        let archived = self.archived_commands.borrow().len() as u64;
        live.wrapping_add(archived.rotate_left(32))
    }
}

/// A new or idle chat tab stays visually clean above the composer rather than showing a
/// centered placeholder splash while starting or before the first message.
pub fn session_empty_text(_starting: bool, _agent_name: &str) -> String {
    String::new()
}

/// A read-only thread (the dashboard's `DashTranscriptSource`): no approvals and no queue.
#[derive(Default)]
pub struct TranscriptSource {
    thread: RefCell<ChatThread>,
    empty_text: RefCell<String>,
}

impl TranscriptSource {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// Replaces what the timeline shows; reload the timeline afterwards.
    pub fn set(&self, thread: ChatThread, empty_text: impl Into<String>) {
        *self.thread.borrow_mut() = thread;
        *self.empty_text.borrow_mut() = empty_text.into();
    }
}

impl TimelineSource for TranscriptSource {
    fn thread(&self) -> ChatThread {
        self.thread.borrow().clone()
    }

    fn empty_timeline_text(&self, _agent_name: &str) -> String {
        self.empty_text.borrow().clone()
    }
}
