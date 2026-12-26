//! The chat's floating composer (`ChatComposerView.swift`, `ComposerEditor.swift`): the plan,
//! the approval or question the agent waits on, the editor, the model / thinking / permissions
//! chips, the context meter and the round send / stop button; the `/` command menu floats above
//! it.
//!
//! ```text
//! ┌ surface r16 ─────────────────────────────────────────────────────────────┐
//! │ [plan: Plan 2 of 5 done · current step                              ⌄]  │
//! │ [approval: Command approval · detail        Decline  Approve  …]         │
//! │ [question: header chip · question · options]                             │
//! │ Ask anything                                                             │
//! │                     π Claude Opus 5.5 · anthropic  High  🔒 Default ◔ (↑)│
//! └──────────────────────────────────────────────────────────────────────────┘
//! ```

use std::cell::Cell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    App, Bounds, ClipboardEntry, ClipboardItem, Context, Entity, EventEmitter, ExternalPaths, FocusHandle,
    Focusable, IntoElement, KeyDownEvent, ModifiersChangedEvent, ParentElement, PathPromptOptions, Pixels,
    Render, Styled, Subscription, Task, Window, canvas, div, prelude::*, px,
};
use gpui_component::Sizable as _;
use gpui_component::input::{
    Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, Textarea, TextareaState,
};
use soprano_agents::{ApprovalOptions, UserInputRequest};
use soprano_chat::{AgentChatPermission, AgentChatQuestion, ChatInteraction, ChatPhase};
use soprano_ui::ActiveSopranoTheme;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::keycaps::KeyPlatform;

use crate::attachments::{self, Attachment};
use crate::branch_switcher::{BranchSwitcher, BranchSwitcherEvent};

use crate::composer_logic::{
    AnswerDraft, AvailableChatAgent, ComposerHistory, ComposerPrimaryAction, ContextMeterReading,
    MODE_CATEGORY, MODEL_CATEGORY, SlashToken, THINKING_CATEGORY, chip_compaction, matching_commands,
    option_of, placeholder,
};
use crate::dictation::{Dictation, DictationEvent, spaced_transcript};
use crate::keys;
use crate::mentions::{
    BranchTrigger, ComposerContextInfo, MENTION_ROW_LIMIT, MentionMenu, MentionToken, list_project_files,
    matching_files, render_composer_context_bar,
};
use crate::popovers::{Popover, PopoverKind};
use crate::source::SharedSession;
use crate::timeline_view::CHAT_MAX_WIDTH;
use crate::widgets::text_size;

/// The editor's line height: 14 px with relaxed leading (1.625).
pub const EDITOR_LINE_HEIGHT: f32 = 23.0;
/// The editor grows to this many lines, then scrolls (208 px).
pub const EDITOR_MAX_LINES: usize = 9;
/// The editor's own inset (gpui-component's extra-small input padding), which the composer's
/// 16 px body inset already accounts for.
const EDITOR_INSET_X: f32 = 4.0;
/// How long the context bar's checkout and branch are trusted before a refresh reads them
/// again (a branch switched in a terminal shows up within this).
const CONTEXT_INFO_TTL: Duration = Duration::from_secs(5);

/// What the composer tells the chat.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerEvent {
    /// A message went out (or was queued): the timeline follows its end again.
    Submitted,
    /// The person asked to start the stopped agent again.
    RestartRequested,
    /// The person picked another agent (and optionally `(option_id, model_value)` on it).
    SwitchAgent { profile_id: String, model: Option<(String, String)> },
    /// The editor took (`true`) or lost the keyboard.
    FocusChanged(bool),
}

/// The `/` menu while it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SlashMenu {
    pub token: SlashToken,
    pub highlighted: Option<usize>,
    /// The highlighted command's text, which keeps it highlighted when the list changes.
    pub highlighted_insert: Option<String>,
}

pub struct ComposerView {
    pub(crate) session: SharedSession,
    pub(crate) agent_name: String,
    /// Available chat-capable agents for the agent chip and cross-agent model search.
    pub(crate) available_agents: Vec<AvailableChatAgent>,
    pub(crate) editor: Entity<TextareaState>,
    history: ComposerHistory,
    /// Answers drafted per question set.
    answers: HashMap<String, AnswerDraft>,
    /// The question set the editor is answering, if any.
    pub(crate) question_request_id: Option<String>,
    /// The composer's own text while the editor answers a question.
    stashed_text: Option<String>,
    /// Each question set gets its own draft id, so a new one starts over.
    question_count: usize,
    shown_question: Option<AgentChatQuestion>,
    auto_advance: Option<Task<()>>,
    pub(crate) plan_expanded: bool,
    alternate_held: bool,
    pub(crate) popover: Option<Popover>,
    /// What had the keyboard right after the popover opened (its list or search).
    pub(crate) popover_focus: Option<FocusHandle>,
    /// The git branch switcher popover anchored above the context bar's branch chip.
    pub(crate) branch_switcher: Option<(Entity<BranchSwitcher>, Subscription)>,
    /// Bounds of the context bar's `[GitBranch] <name>` trigger in the last frame.
    branch_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The approval panel's "More" menu.
    pub(crate) more_menu: Option<(Entity<soprano_ui::menu::ContextMenu>, Subscription)>,
    pub(crate) slash: Option<SlashMenu>,
    /// The `/` menu's scroll position (the highlight stays in view).
    pub(crate) slash_scroll: gpui::ScrollHandle,
    /// Escape (or text the composer set) hid the menu until the caret leaves the token.
    slash_dismissed: bool,
    /// The `@` file-mention menu while it shows.
    pub(crate) mention: Option<MentionMenu>,
    /// The `@` menu's scroll position (the highlight stays in view).
    pub(crate) mention_scroll: gpui::ScrollHandle,
    /// Escape (or text the composer set) hid the `@` menu until the caret leaves the token.
    mention_dismissed: bool,
    /// Indexed relative paths under the session's `cwd` for `@` autocomplete.
    project_files: Vec<String>,
    project_files_root: Option<PathBuf>,
    project_files_loaded_at: Option<Instant>,
    file_index_task: Option<Task<()>>,
    /// Optional remote machine label for the context bar under the composer.
    remote_machine: Option<String>,
    /// Cached host, folder, checkout kind, and git branch shown beneath the composer card.
    pub(crate) context_info: ComposerContextInfo,
    /// The folder `context_info` describes and when it was read.
    context_read: Option<(PathBuf, Instant)>,
    /// The placeholder the editor shows now.
    shown_placeholder: String,
    /// The editor's text was set by the composer, not typed.
    setting_text: bool,
    /// Where the chips and the meter sit, for the popovers they open.
    pub(crate) anchors: Rc<Anchors>,
    /// Where a pasted image is kept as a file for the agent to read.
    attachments_dir: PathBuf,
    /// The files and pasted images the composer's message brings along.
    pub(crate) attachments: Vec<Attachment>,
    /// Why the last pasted image is not among them.
    pub(crate) attach_error: Option<String>,
    /// The microphone beside the send button.
    pub(crate) dictation: Entity<Dictation>,
    width: f32,
    _subscriptions: Vec<Subscription>,
}

impl Drop for ComposerView {
    fn drop(&mut self) {
        self.attachments.drain(..).for_each(Attachment::discard);
    }
}

/// Bounds of the footer controls in the last frame.
#[derive(Default)]
pub(crate) struct Anchors {
    pub surface: Cell<Bounds<Pixels>>,
    pub agent: Cell<Bounds<Pixels>>,
    pub model: Cell<Bounds<Pixels>>,
    pub traits: Cell<Bounds<Pixels>>,
    pub permissions: Cell<Bounds<Pixels>>,
    pub meter: Cell<Bounds<Pixels>>,
}

impl EventEmitter<ComposerEvent> for ComposerView {}

impl Focusable for ComposerView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl ComposerView {
    pub fn new(
        session: SharedSession,
        agent_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let agent_name = agent_name.into();
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, EDITOR_MAX_LINES)
                .placeholder("Ask anything, @ to mention files, / for commands")
        });
        let subscription =
            cx.subscribe_in(&editor, window, |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.text_changed(window, cx),
                InputEvent::Focus => cx.emit(ComposerEvent::FocusChanged(true)),
                InputEvent::Blur => {
                    this.slash = None;
                    this.mention = None;
                    // ⌘ released while another view has the keyboard never reaches the composer.
                    this.alternate_held = false;
                    cx.emit(ComposerEvent::FocusChanged(false));
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {}
            });
        // ⌘ released in another app (⌘-Tab away) never reaches the window either.
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.set_alternate_held(false, cx);
            }
        });
        let dictation = cx.new(|_| Dictation::new(true));
        let dictated =
            cx.subscribe_in(&dictation, window, |this, _, event: &DictationEvent, window, cx| match event {
                DictationEvent::Started => this.focus_editor(window, cx),
                DictationEvent::Transcript { text, send } => {
                    let range = this.editor.read(cx).selected_range();
                    let insert = spaced_transcript(&this.text(cx), &range, text);
                    this.replace_range(range, &insert, window, cx);
                    if let Some(alternate) = send {
                        this.submit(*alternate, window, cx);
                    }
                }
            });
        // Its error shows in the footer.
        let dictation_changed = cx.observe(&dictation, |_, _, cx| cx.notify());
        let cwd = session.borrow().launch.spec.cwd.clone();
        let context_info = ComposerContextInfo::from_cwd(&cwd, None);
        let mut view = Self {
            session,
            agent_name,
            available_agents: Vec::new(),
            editor,
            history: ComposerHistory::default(),
            answers: HashMap::new(),
            question_request_id: None,
            stashed_text: None,
            question_count: 0,
            shown_question: None,
            auto_advance: None,
            plan_expanded: false,
            alternate_held: false,
            popover: None,
            popover_focus: None,
            branch_switcher: None,
            branch_bounds: Rc::new(Cell::new(Bounds::default())),
            more_menu: None,
            slash: None,
            slash_scroll: gpui::ScrollHandle::new(),
            slash_dismissed: false,
            mention: None,
            mention_scroll: gpui::ScrollHandle::new(),
            mention_dismissed: false,
            project_files: Vec::new(),
            project_files_root: None,
            project_files_loaded_at: None,
            file_index_task: None,
            remote_machine: None,
            context_info,
            context_read: Some((cwd, Instant::now())),
            shown_placeholder: String::new(),
            setting_text: false,
            anchors: Rc::new(Anchors::default()),
            attachments_dir: std::env::temp_dir().join("soprano-attachments"),
            attachments: Vec::new(),
            attach_error: None,
            dictation,
            width: CHAT_MAX_WIDTH,
            _subscriptions: vec![subscription, activation, dictated, dictation_changed],
        };
        view.refresh(window, cx);
        view
    }

    /// Ends what floats above the composer (the tab is closing).
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.popover = None;
        self.branch_switcher = None;
        self.slash = None;
        self.mention = None;
        self.file_index_task = None;
        self.auto_advance = None;
        self.dictation.update(cx, |dictation, cx| dictation.cancel(cx));
        self.attachments.drain(..).for_each(Attachment::discard);
        self.attach_error = None;
        cx.notify();
    }

    /// The composer's voice input.
    pub fn dictation(&self) -> &Entity<Dictation> {
        &self.dictation
    }

    /// Sets the chat-capable agents offered by the composer's agent chip and cross-agent
    /// model search.
    pub fn set_available_agents(&mut self, agents: Vec<AvailableChatAgent>, cx: &mut Context<Self>) {
        if self.available_agents == agents {
            return;
        }
        self.available_agents = agents;
        cx.notify();
    }

    /// Updates the displayed agent name after an in-place agent switch, refreshing placeholders
    /// and history. A model picker stays open on the new agent, whose effort levels it now
    /// lists; any other settings popover closes.
    pub fn set_agent_name(&mut self, name: impl Into<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.agent_name = name.into();
        // Out of `refresh`'s way: the new session only starts after this and would close it.
        let model_picker = self.popover.take().filter(|p| p.kind == PopoverKind::Model);
        self.popover_focus = None;
        self.slash = None;
        self.question_request_id = None;
        self.shown_question = None;
        self.plan_expanded = false;
        self.history = ComposerHistory::default();
        self.refresh_context_info();
        self.refresh(window, cx);
        if let Some(picker) = model_picker {
            self.popover = Some(picker);
            self.show_current_agent_in_model_picker(window, cx);
        }
    }

    /// Whether the person can switch agents right now (multiple available agents, not mid-turn).
    pub(crate) fn can_switch_agent(&self) -> bool {
        self.available_agents.len() > 1 && *self.session.borrow().phase() != ChatPhase::Working
    }

    /// Emits a request to switch the chat tab to `profile_id` (optionally opening on `model`).
    pub(crate) fn request_switch_agent(
        &mut self,
        profile_id: String,
        model: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_popover(cx);
        self.focus_editor(window, cx);
        if self.session.borrow().launch.profile_id == profile_id {
            if let Some((option_id, value)) = model {
                self.set_option(&option_id, &value, window, cx);
            }
            return;
        }
        if !self.can_switch_agent() {
            return;
        }
        cx.emit(ComposerEvent::SwitchAgent { profile_id, model });
    }

    /// Sets the remote machine label shown in the context bar under the composer (`None` = local
    /// machine name).
    pub fn set_machine_name(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        self.remote_machine = machine;
        self.refresh_context_info();
        cx.notify();
    }

    /// Populates the `@` file-mention candidate list directly (also used in tests).
    pub fn set_project_files(&mut self, files: Vec<String>, cx: &mut Context<Self>) {
        self.project_files = files;
        self.project_files_root = Some(self.session.borrow().launch.spec.cwd.clone());
        self.project_files_loaded_at = Some(Instant::now());
        cx.notify();
    }

    fn refresh_context_info(&mut self) {
        let cwd = self.session.borrow().launch.spec.cwd.clone();
        self.context_info = ComposerContextInfo::from_cwd(&cwd, self.remote_machine.as_deref());
        self.context_read = Some((cwd, Instant::now()));
    }

    /// Reads the checkout and branch again once they may have changed: another folder, or
    /// [`CONTEXT_INFO_TTL`] after the last read. A refresh runs on every streamed update, too
    /// often to walk the folder and read `HEAD` each time.
    fn refresh_stale_context_info(&mut self) {
        let fresh = self.context_read.as_ref().is_some_and(|(cwd, at)| {
            *cwd == self.session.borrow().launch.spec.cwd && at.elapsed() < CONTEXT_INFO_TTL
        });
        if !fresh {
            self.refresh_context_info();
        }
    }

    /// Opens the OS file dialog to attach one or more files/images (`+` button).
    pub(crate) fn open_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_attach() {
            return;
        }
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = receiver.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.attach_files(paths, cx);
                    this.focus_editor(window, cx);
                });
            }
        })
        .detach();
    }

    /// Where images pasted into the composer are kept as files for the agent to read.
    pub fn set_attachments_dir(&mut self, folder: impl Into<PathBuf>) {
        self.attachments_dir = folder.into();
    }

    /// The files and pasted images the composer's message brings along.
    pub fn attachments(&self) -> &[Attachment] {
        &self.attachments
    }

    pub fn can_attach(&self) -> bool {
        !self.is_stopped() && self.question_request_id.is_none()
    }

    /// Adds files to the message, each once (a drop onto the chat or composer, copied files
    /// pasted into it).
    pub fn attach_files(&mut self, paths: impl IntoIterator<Item = PathBuf>, cx: &mut Context<Self>) {
        if !self.can_attach() {
            return;
        }
        for path in paths {
            if !self.attachments.iter().any(|attachment| attachment.path == path) {
                self.attachments.push(Attachment::file(path));
            }
        }
        self.attach_error = None;
        cx.notify();
    }

    /// Adds a pasted image (`bytes` in the format `extension` names) to the message, kept as
    /// a file in the attachments folder.
    pub fn attach_image(&mut self, extension: &str, bytes: &[u8], cx: &mut Context<Self>) {
        if !self.can_attach() {
            return;
        }
        let stored =
            attachments::store_pasted_image(&self.attachments_dir, extension, bytes, SystemTime::now());
        self.attach_error = match stored {
            Ok(attachment) => {
                self.attachments.push(attachment);
                None
            }
            Err(error) => Some(format!("Could not keep the pasted image: {error}")),
        };
        cx.notify();
    }

    /// Takes one attachment out of the message again (its ✕).
    pub fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index).discard();
            self.attach_error = None;
            cx.notify();
        }
    }

    /// A paste into the composer: copied files, or a copied image, become attachments. False
    /// leaves the paste to the editor, which inserts the clipboard's text.
    pub(crate) fn paste(&mut self, clipboard: &ClipboardItem, cx: &mut Context<Self>) -> bool {
        if !self.can_attach() {
            return false;
        }
        let entries = clipboard.entries();
        let files = entries.iter().find_map(|entry| match entry {
            ClipboardEntry::ExternalPaths(paths) if !paths.paths().is_empty() => Some(paths.paths()),
            _ => None,
        });
        if let Some(files) = files {
            self.attach_files(files.iter().cloned(), cx);
            return true;
        }
        let image = entries.iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(image),
            _ => None,
        });
        match image {
            // An image copied along with text (a table cell, a web selection) pastes as text.
            Some(image) if clipboard.text().is_none() => {
                self.attach_image(image.format.extension(), &image.bytes, cx);
                true
            }
            _ => false,
        }
    }

    pub fn focus_editor(&self, window: &mut Window, cx: &mut App) {
        self.editor.update(cx, |editor, cx| editor.focus(window, cx));
    }

    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).value().to_string()
    }

    /// Replaces the editor's text, the caret at its end. Text the composer sets never opens the
    /// `/` menu.
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.setting_text = true;
        self.editor.update(cx, |editor, cx| {
            editor.set_value(text.to_owned(), window, cx);
            editor.set_selected_range(text.len()..text.len(), cx);
        });
        self.text_changed(window, cx);
        self.setting_text = false;
    }

    // MARK: Reading

    fn permission(&self) -> Option<AgentChatPermission> {
        match self.session.borrow().interaction() {
            Some(ChatInteraction::Permission(permission)) => Some(permission.clone()),
            _ => None,
        }
    }

    pub(crate) fn question(&self) -> Option<AgentChatQuestion> {
        match self.session.borrow().interaction() {
            Some(ChatInteraction::Question(question)) => Some(question.clone()),
            _ => None,
        }
    }

    /// The question set as the composer asks it.
    pub(crate) fn pending_input(&self) -> Option<UserInputRequest> {
        self.question().map(|q| q.user_input_request(&format!("question-{}", self.question_count)))
    }

    /// The draft of the question set the editor answers.
    pub(crate) fn draft(&self) -> Option<(UserInputRequest, AnswerDraft)> {
        let request = self.pending_input()?;
        if self.question_request_id.as_deref() != Some(request.id.as_str()) {
            return None;
        }
        let draft = self.answers.get(&request.id)?.clone();
        Some((request, draft))
    }

    fn has_content(&self, cx: &App) -> bool {
        if self.question_request_id.is_some() {
            !self.text(cx).trim().is_empty()
        } else {
            attachments::message_text(&self.text(cx), &self.attachments).is_some()
        }
    }

    fn is_stopped(&self) -> bool {
        matches!(self.session.borrow().phase(), ChatPhase::Stopped(_))
    }

    fn is_working(&self) -> bool {
        *self.session.borrow().phase() == ChatPhase::Working
    }

    /// Stop was pressed and the agent has not ended the turn yet.
    pub(crate) fn is_stopping(&self) -> bool {
        // The builder's thread, borrowed: `thread()` copies the whole conversation.
        let session = self.session.borrow();
        session.builder().thread().active_turn().is_some_and(|t| t.stop_requested_at.is_some())
    }

    /// What the round button does now.
    pub(crate) fn primary_action(&self, cx: &App) -> ComposerPrimaryAction {
        let session = self.session.borrow();
        ComposerPrimaryAction::resolve(
            matches!(session.phase(), ChatPhase::Stopped(_)),
            *session.phase() == ChatPhase::Working,
            // A recording becomes the message, or a part of it.
            self.has_content(cx) || self.dictation.read(cx).is_active(),
            matches!(session.interaction(), Some(ChatInteraction::Permission(_))),
            session.supports_steering(),
            self.alternate_held,
        )
    }

    pub(crate) fn context_reading(&self) -> Option<ContextMeterReading> {
        ContextMeterReading::new(self.session.borrow().context_usage())
    }

    /// How far the footer's chips give way: in question mode the answer pill (and Previous)
    /// take part of the footer, so the chips get only what is left.
    pub(crate) fn chip_compaction(&self) -> u8 {
        let reserve = match self.draft() {
            Some((_, draft)) if draft.index > 0 => 230.0,
            Some(_) => 140.0,
            None => 0.0,
        };
        chip_compaction((self.width - reserve).max(0.0))
    }

    /// Shows the placeholder that says what Return does, short enough for the composer.
    fn sync_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let question = self.draft().and_then(|(request, draft)| draft.current_question(&request).cloned());
        let text = placeholder(
            question.as_ref(),
            self.is_stopped(),
            self.permission().is_some(),
            &self.agent_name,
            self.width,
            KeyPlatform::current(),
        );
        if text != self.shown_placeholder {
            self.shown_placeholder = text.clone();
            self.editor.update(cx, |editor, cx| editor.set_placeholder(text, window, cx));
        }
    }

    /// The `@` menu's file list for this folder has not arrived yet.
    pub(crate) fn indexing_files(&self) -> bool {
        self.file_index_task.is_some()
            && self.project_files_root.as_ref() != Some(&self.session.borrow().launch.spec.cwd)
    }

    // MARK: Refresh

    /// Re-reads the session.
    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_question(window, cx);
        self.sync_placeholder(window, cx);
        if self.permission().is_some() || self.question_request_id.is_some() {
            self.slash = None;
            self.mention = None;
        }
        // The settings can't change once the agent stopped; switching agents locks while working.
        let close_for_state = match self.popover.as_ref().map(|p| p.kind) {
            Some(PopoverKind::Context) | None => false,
            Some(PopoverKind::Agent) => !self.can_switch_agent(),
            Some(PopoverKind::Model | PopoverKind::Traits | PopoverKind::Permissions) => {
                !self.session.borrow().is_running()
            }
        };
        if close_for_state {
            self.popover = None;
            // The picker had the keyboard: the editor takes it back, where Return restarts.
            if self.popover_focus.take().is_some_and(|focus| focus.is_focused(window)) {
                self.focus_editor(window, cx);
            }
        }
        let can_switch = self.can_switch_agent();
        if let Some(popover) = self.popover.as_mut()
            && popover.kind == PopoverKind::Model
            && !can_switch
        {
            popover.browsed_agent = None;
        }
        self.refresh_stale_context_info();
        cx.notify();
    }

    /// Enters, follows or leaves question mode as the agent's questions come and go.
    fn update_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(question) = self.question() else {
            self.shown_question = None;
            if self.question_request_id.take().is_some() {
                let stashed = self.stashed_text.take().unwrap_or_default();
                self.set_text(&stashed, window, cx);
            }
            return;
        };
        if self.shown_question.as_ref() != Some(&question) {
            self.shown_question = Some(question);
            self.question_count += 1;
        }
        let Some(request) = self.pending_input() else { return };
        if self.question_request_id.as_deref() != Some(request.id.as_str()) {
            if self.question_request_id.is_none() {
                self.stashed_text = Some(self.text(cx));
            }
            self.question_request_id = Some(request.id.clone());
            let selections =
                self.shown_question.as_ref().map(AgentChatQuestion::preselected).unwrap_or_default();
            let draft = self
                .answers
                .entry(request.id.clone())
                .or_insert_with(|| AnswerDraft { selections, ..AnswerDraft::default() })
                .clone();
            let custom = draft
                .current_question(&request)
                .and_then(|q| draft.custom.get(&q.id).cloned())
                .unwrap_or_default();
            self.set_text(&custom, window, cx);
        }
    }

    // MARK: Editing

    fn text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.text(cx);
        if let Some(current) = self.history.current()
            && text != current
        {
            self.history = ComposerHistory::default();
        }
        if let Some((request, mut draft)) = self.draft()
            && let Some(question) = draft.current_question(&request)
        {
            draft.custom.insert(question.id.clone(), text);
            self.answers.insert(request.id.clone(), draft);
        }
        if self.setting_text {
            self.slash_dismissed = true;
            self.mention_dismissed = true;
        }
        self.sync_slash_menu(window, cx);
        self.sync_mention_menu(window, cx);
        cx.notify();
    }

    /// Refreshes the cached list of project files on a background thread when stale or missing.
    fn ensure_project_files(&mut self, cx: &mut Context<Self>) {
        let cwd = self.session.borrow().launch.spec.cwd.clone();
        let fresh = self.project_files_root.as_ref() == Some(&cwd)
            && self.project_files_loaded_at.is_some_and(|at| at.elapsed() < Duration::from_secs(10));
        if fresh || self.file_index_task.is_some() {
            return;
        }
        let target_cwd = cwd.clone();
        self.file_index_task = Some(cx.spawn(async move |this, cx| {
            let files = cx.background_executor().spawn(async move { list_project_files(&target_cwd) }).await;
            let _ = this.update(cx, |this, cx| {
                this.project_files = files;
                this.project_files_root = Some(cwd);
                this.project_files_loaded_at = Some(Instant::now());
                this.file_index_task = None;
                cx.notify();
            });
        }));
    }

    /// Opens, filters or closes the `@` file-mention menu for the token at the caret.
    pub(crate) fn sync_mention_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let editor = self.editor.read(cx);
            (editor.value().to_string(), editor.selected_range())
        };
        let token = (self.slash.is_none()
            && self.question_request_id.is_none()
            && self.permission().is_none()
            && selection.is_empty())
        .then(|| MentionToken::at(&text, selection.start))
        .flatten();
        let Some(token) = token else {
            self.mention_dismissed = false;
            self.mention = None;
            return;
        };
        let focused = self.editor.focus_handle(cx).is_focused(window);
        if self.mention_dismissed || !focused {
            self.mention = None;
            return;
        }
        self.ensure_project_files(cx);
        let matches: Vec<String> = matching_files(&self.project_files, &token.query, MENTION_ROW_LIMIT)
            .into_iter()
            .map(str::to_owned)
            .collect();
        let kept = match &self.mention {
            Some(menu) if menu.token == token => menu.highlighted_path.clone(),
            _ => None,
        };
        if self.mention.as_ref().is_none_or(|menu| menu.token != token) {
            self.popover = None;
        }
        let highlighted = kept
            .and_then(|path| matches.iter().position(|candidate| candidate == &path))
            .or((!matches.is_empty()).then_some(0));
        let changed =
            self.mention.as_ref().is_none_or(|menu| menu.token != token || menu.highlighted != highlighted);
        self.mention = Some(MentionMenu {
            token,
            highlighted,
            highlighted_path: highlighted.and_then(|h| matches.get(h)).cloned(),
        });
        if changed && let Some(index) = highlighted {
            self.mention_scroll.scroll_to_item(index);
        }
    }

    /// Replaces the typed `@` token with `@<path> `, keeping what follows it.
    pub(crate) fn insert_mention(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.mention.take() else { return };
        let text = self.text(cx);
        let (range, insert) = menu.token.replacement(path, &text);
        self.mention_dismissed = true;
        self.replace_range(range, &insert, window, cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    pub(crate) fn dismiss_mention_menu(&mut self, cx: &mut Context<Self>) {
        self.mention_dismissed = true;
        self.mention = None;
        cx.notify();
    }

    pub(crate) fn shown_mentions(&self) -> Vec<String> {
        match &self.mention {
            Some(menu) => matching_files(&self.project_files, &menu.token.query, MENTION_ROW_LIMIT)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            None => Vec::new(),
        }
    }

    pub(crate) fn move_mention_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.shown_mentions().len();
        if count == 0 {
            return;
        }
        let current = self.mention.as_ref().and_then(|m| m.highlighted);
        let current = current.map_or(if delta > 0 { -1 } else { count as isize }, |h| h as isize);
        self.set_mention_highlight((current + delta).clamp(0, count as isize - 1) as usize, cx);
    }

    pub(crate) fn set_mention_highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        let path = self.shown_mentions().get(index).cloned();
        if let Some(menu) = self.mention.as_mut() {
            menu.highlighted = Some(index);
            menu.highlighted_path = path;
            self.mention_scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    pub(crate) fn choose_highlighted_mention(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let mentions = self.shown_mentions();
        let Some(path) = self.mention.as_ref().and_then(|m| m.highlighted).and_then(|h| mentions.get(h))
        else {
            return false;
        };
        self.insert_mention(path, window, cx);
        true
    }

    /// Opens, filters or closes the `/` menu for the token at the caret.
    pub(crate) fn sync_slash_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (text, selection) = {
            let editor = self.editor.read(cx);
            (editor.value().to_string(), editor.selected_range())
        };
        let token =
            (self.question_request_id.is_none() && self.permission().is_none() && selection.is_empty())
                .then(|| SlashToken::at(&text, selection.start))
                .flatten();
        let Some(token) = token else {
            self.slash_dismissed = false;
            self.slash = None;
            return;
        };
        let focused = self.editor.focus_handle(cx).is_focused(window);
        if self.slash_dismissed || !focused {
            self.slash = None;
            return;
        }
        let matches = matching_commands(self.session.borrow().commands(), &token.query);
        let kept = match &self.slash {
            Some(menu) if menu.token == token => menu.highlighted_insert.clone(),
            _ => None,
        };
        if self.slash.as_ref().is_none_or(|menu| menu.token != token) {
            self.popover = None;
        }
        // Re-listing keeps the highlighted command where it still shows, else the first row.
        let highlighted = kept
            .and_then(|text| matches.iter().position(|c| c.insert_text() == text))
            .or((!matches.is_empty()).then_some(0));
        let changed =
            self.slash.as_ref().is_none_or(|menu| menu.token != token || menu.highlighted != highlighted);
        self.slash = Some(SlashMenu {
            token,
            highlighted,
            highlighted_insert: highlighted.and_then(|h| matches.get(h)).map(|c| c.insert_text()),
        });
        if changed && let Some(index) = highlighted {
            self.slash_scroll.scroll_to_item(index);
        }
    }

    /// Replaces the typed token with the command's text, keeping what follows it.
    pub(crate) fn insert_command(&mut self, insert_text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.slash.take() else { return };
        let text = self.text(cx);
        let (range, insert) = menu.token.replacement(insert_text, &text);
        self.slash_dismissed = true;
        self.replace_range(range, &insert, window, cx);
        self.focus_editor(window, cx);
        cx.notify();
    }

    /// Replaces `range` of the editor's text with `insert`, the caret after it, as one edit ⌘Z
    /// takes back (`set_value` would drop the editor's undo history).
    fn replace_range(
        &mut self,
        range: std::ops::Range<usize>,
        insert: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let end = range.end.min(self.text(cx).len());
        self.editor.update(cx, |editor, cx| {
            editor.set_selected_range(range.start..end, cx);
            editor.replace(insert.to_owned(), window, cx);
        });
    }

    /// Escape, or Return/Tab with nothing to pick: hide the menu until the caret leaves the token.
    pub(crate) fn dismiss_slash_menu(&mut self, cx: &mut Context<Self>) {
        self.slash_dismissed = true;
        self.slash = None;
        cx.notify();
    }

    fn recall_history(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.question_request_id.is_some() {
            return false;
        }
        let text = self.text(cx);
        if up {
            if !(text.is_empty() || Some(text.as_str()) == self.history.current()) {
                return false;
            }
            // Keep a stable snapshot only while browsing. Streaming updates
            // need neither a scan of all turns nor a second copy of each prompt.
            if self.history.position().is_none() {
                let session = self.session.borrow();
                self.history = ComposerHistory::new(ComposerHistory::entries_of(session.builder().thread()));
            }
            return match self.history.older() {
                Some(entry) => {
                    self.set_text(&entry, window, cx);
                    true
                }
                None => self.history.position().is_some(),
            };
        }
        if self.history.position().is_none() || Some(text.as_str()) != self.history.current() {
            return false;
        }
        match self.history.newer() {
            Some(entry) => {
                if self.history.position().is_none() {
                    self.history = ComposerHistory::default();
                }
                self.set_text(&entry, window, cx);
                true
            }
            None => false,
        }
    }

    // MARK: Sending

    /// The round button was clicked while it showed `action` (Stop in question mode too).
    pub(crate) fn primary_clicked(
        &mut self,
        action: ComposerPrimaryAction,
        alternate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action == ComposerPrimaryAction::Stop {
            self.session.borrow_mut().cancel();
            cx.notify();
            return;
        }
        self.submit(alternate, window, cx);
    }

    /// Return / the send button. `alternate` (⌘) steers instead of queueing while a turn runs.
    pub fn submit(&mut self, alternate: bool, window: &mut Window, cx: &mut Context<Self>) {
        // What is being said belongs to the message: it goes out once the transcript is in.
        if self.dictation.read(cx).is_active() {
            self.dictation.update(cx, |dictation, cx| dictation.finish(Some(alternate), cx));
            return;
        }
        if self.is_stopped() {
            cx.emit(ComposerEvent::RestartRequested);
            return;
        }
        if self.question_request_id.is_some() {
            self.advance_question(window, cx);
            return;
        }
        let Some(text) = attachments::message_text(&self.text(cx), &self.attachments) else {
            return;
        };
        let sent = {
            let declinable = self.permission().is_some_and(|p| p.options.decline_option().is_some());
            let mut session = self.session.borrow_mut();
            if !declinable && alternate && *session.phase() == ChatPhase::Working {
                session.steer(&text)
            } else {
                // A pending approval is declined and the message redirects the turn.
                session.reply(&text)
            }
        };
        if !sent {
            return;
        }
        // Sent: the files stay for the agent to read.
        self.attachments.clear();
        self.attach_error = None;
        self.set_text("", window, cx);
        self.history = ComposerHistory::default();
        cx.emit(ComposerEvent::Submitted);
        cx.notify();
    }

    /// Escape: closes the `/` or `@` menu or a popover, else discards a recording, else stops the
    /// running turn.
    pub(crate) fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        if self.slash.is_some() {
            self.dismiss_slash_menu(cx);
            return true;
        }
        if self.mention.is_some() {
            self.dismiss_mention_menu(cx);
            return true;
        }
        if self.popover.is_some() {
            self.close_popover(cx);
            return true;
        }
        if self.branch_switcher.is_some() {
            // A running checkout keeps the switcher until git answers.
            if !self.branch_switching(cx) {
                self.branch_switcher = None;
                cx.notify();
            }
            return true;
        }
        if self.dictation.update(cx, |dictation, cx| dictation.cancel(cx)) {
            return true;
        }
        if !self.is_working() {
            return false;
        }
        self.session.borrow_mut().cancel();
        cx.notify();
        true
    }

    // MARK: Questions

    pub(crate) fn toggle_option(&mut self, option_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((request, mut draft)) = self.draft() else { return };
        let Some(moves_on) = draft.toggle_option(option_index, &request) else { return };
        self.answers.insert(request.id.clone(), draft);
        self.set_text("", window, cx);
        self.refresh(window, cx);
        if !moves_on {
            return;
        }
        let request_id = request.id.clone();
        self.auto_advance = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(200)).await;
            this.update_in(cx, |this, window, cx| {
                // A later question set keeps its own question.
                if this.pending_input().map(|r| r.id) == Some(request_id) {
                    this.advance_question(window, cx);
                }
            })
            .ok();
        }));
    }

    fn move_question(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((request, mut draft)) = self.draft() else { return };
        let Some(next) = draft.index.checked_add_signed(delta).filter(|n| *n < request.questions.len())
        else {
            return;
        };
        if let Some(question) = draft.current_question(&request) {
            draft.custom.insert(question.id.clone(), self.text(cx));
        }
        draft.index = next;
        let custom = draft.custom.get(&request.questions[next].id).cloned().unwrap_or_default();
        self.answers.insert(request.id.clone(), draft);
        self.set_text(&custom, window, cx);
        self.refresh(window, cx);
    }

    pub(crate) fn previous_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_advance = None;
        self.move_question(-1, window, cx);
    }

    /// "Next question", or "Submit answers" on the last one.
    pub(crate) fn advance_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_advance = None;
        let (Some(question), Some((request, draft))) = (self.question(), self.draft()) else { return };
        if !draft.is_last(&request) {
            if !draft.answer(draft.index, &request).is_empty() {
                self.move_question(1, window, cx);
            }
            return;
        }
        if !draft.is_complete(&request) {
            return;
        }
        let content = question.content(&draft.result(&request));
        self.session.borrow_mut().answer_question(content);
        self.refresh(window, cx);
    }

    pub(crate) fn decline_question(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().decline_question();
        self.refresh(window, cx);
    }

    pub(crate) fn choose_permission(&mut self, option_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().choose_permission_option(option_id);
        self.refresh(window, cx);
    }

    // MARK: Settings

    pub fn toggle_popover(&mut self, kind: PopoverKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.popover.as_ref().is_some_and(|p| p.kind == kind) {
            self.close_popover(cx);
            self.focus_editor(window, cx);
            return;
        }
        // Agent switching works whenever idle/stopped/errored and multiple agents exist; settings
        // change only while the agent runs; the context card always opens.
        if kind == PopoverKind::Agent {
            if !self.can_switch_agent() {
                return;
            }
        } else if kind != PopoverKind::Context && !self.session.borrow().is_running() {
            return;
        }
        let category = match kind {
            PopoverKind::Model => Some(MODEL_CATEGORY),
            PopoverKind::Traits => Some(THINKING_CATEGORY),
            PopoverKind::Permissions => Some(MODE_CATEGORY),
            PopoverKind::Agent | PopoverKind::Context => None,
        };
        if let Some(category) = category
            && option_of(self.session.borrow().config_options(), category).is_none()
        {
            return;
        }
        // The branch switcher stays up until its checkout answers.
        if self.branch_switching(cx) {
            return;
        }
        self.slash = None;
        self.mention = None;
        self.branch_switcher = None;
        self.popover = Some(Popover::new(kind, self, window, cx));
        self.popover_focus = window.focused(cx);
        cx.notify();
    }

    /// Whether something floating over the composer takes the keys: a settings popover (the
    /// model picker's ⌘1–⌘9), the `/` or `@` menu, or the branch switcher.
    pub(crate) fn captures_keys(&self) -> bool {
        self.popover.is_some()
            || self.slash.is_some()
            || self.mention.is_some()
            || self.branch_switcher.is_some()
    }

    /// Whether the branch switcher is open with a checkout running: it is not dismissed then,
    /// or the checkout's result (the new branch, or why git refused) would be lost.
    pub(crate) fn branch_switching(&self, cx: &App) -> bool {
        self.branch_switcher.as_ref().is_some_and(|(switcher, _)| switcher.read(cx).is_switching())
    }

    pub(crate) fn toggle_branch_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.branch_switching(cx) {
            return;
        }
        if self.branch_switcher.take().is_some() {
            self.focus_editor(window, cx);
            cx.notify();
            return;
        }
        if self.remote_machine.is_some() || self.context_info.branch.is_none() {
            return;
        }
        self.popover = None;
        self.slash = None;
        self.mention = None;
        let cwd = self.session.borrow().launch.spec.cwd.clone();
        let anchor = self.branch_bounds.get();
        let switcher = cx.new(|cx| BranchSwitcher::new(cwd, anchor, true, window, cx));
        // The card follows the chip through a resize or a zoom change.
        switcher.update(cx, |switcher, _| switcher.set_anchor_cell(self.branch_bounds.clone()));
        let subscription =
            cx.subscribe_in(&switcher, window, |this, _, event: &BranchSwitcherEvent, window, cx| {
                this.branch_switcher = None;
                if matches!(event, BranchSwitcherEvent::Switched(_)) {
                    this.refresh_context_info();
                }
                this.focus_editor(window, cx);
                cx.notify();
            });
        self.branch_switcher = Some((switcher, subscription));
        cx.notify();
    }

    pub(crate) fn close_popover(&mut self, cx: &mut Context<Self>) {
        if self.popover.take().is_some() {
            cx.notify();
        }
    }

    /// Sets one of the agent's settings and closes its menu.
    pub(crate) fn set_option(&mut self, id: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().set_config_option(id, value);
        self.popover = None;
        self.focus_editor(window, cx);
        cx.notify();
    }

    pub(crate) fn compact(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session.borrow_mut().compact();
        self.popover = None;
        self.focus_editor(window, cx);
        cx.emit(ComposerEvent::Submitted);
        cx.notify();
    }

    // MARK: Keys

    fn on_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            // ⇧Return adds a newline.
            return;
        }
        cx.stop_propagation();
        if !action.secondary && self.slash.is_some() {
            if !self.choose_highlighted_command(window, cx) {
                self.dismiss_slash_menu(cx);
            }
            return;
        }
        if !action.secondary && self.mention.is_some() {
            if !self.choose_highlighted_mention(window, cx) {
                self.dismiss_mention_menu(cx);
            }
            return;
        }
        self.submit(action.secondary, window, cx);
    }

    fn on_tab(&mut self, _: &IndentInline, window: &mut Window, cx: &mut Context<Self>) {
        if self.slash.is_some() {
            cx.stop_propagation();
            if !self.choose_highlighted_command(window, cx) {
                self.dismiss_slash_menu(cx);
            }
            return;
        }
        if self.mention.is_some() {
            cx.stop_propagation();
            if !self.choose_highlighted_mention(window, cx) {
                self.dismiss_mention_menu(cx);
            }
        }
    }

    fn on_move(&mut self, up: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.slash.is_some() {
            self.move_slash_highlight(if up { -1 } else { 1 }, cx);
            cx.stop_propagation();
            return;
        }
        if self.mention.is_some() {
            self.move_mention_highlight(if up { -1 } else { 1 }, cx);
            cx.stop_propagation();
            return;
        }
        if self.recall_history(up, window, cx) {
            cx.stop_propagation();
        }
    }

    fn on_escape(&mut self, _: &Escape, _window: &mut Window, cx: &mut Context<Self>) {
        if self.escape(cx) {
            cx.stop_propagation();
        }
    }

    /// ⌘Return off the Mac (Ctrl+Shift+Enter), ⌥Return and digits picking a question's options.
    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.key == "enter" && keys::is_command(&keystroke.modifiers) {
            cx.stop_propagation();
            self.submit(true, window, cx);
            return;
        }
        let m = &keystroke.modifiers;
        if keystroke.key == "enter" && m.alt && !m.platform && !m.control {
            // ⌥Return adds a line like ⇧Return; the editor binds no action to it.
            cx.stop_propagation();
            self.editor.update(cx, |editor, cx| editor.insert("\n", window, cx));
            return;
        }
        if !keys::is_plain(&keystroke.modifiers) {
            return;
        }
        if let Some(digit) = self.option_digit(&keystroke.key, cx) {
            cx.stop_propagation();
            self.toggle_option(digit - 1, window, cx);
        }
    }

    /// The question option a typed `key` picks: 1–9 while a question waits and nothing is typed.
    fn option_digit(&self, key: &str, cx: &App) -> Option<usize> {
        if self.question_request_id.is_none() || !self.text(cx).is_empty() {
            return None;
        }
        key.parse::<usize>().ok().filter(|digit| (1..=9).contains(digit))
    }

    /// Text typed while the conversation had the keyboard: the editor takes the keyboard and the
    /// text, except a digit that picks a question's option, as it would in the editor.
    pub(crate) fn type_forwarded(&mut self, typed: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_editor(window, cx);
        if let Some(digit) = self.option_digit(typed, cx) {
            self.toggle_option(digit - 1, window, cx);
            return;
        }
        self.editor.update(cx, |editor, cx| editor.insert(typed.to_owned(), window, cx));
    }

    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.set_alternate_held(keys::holds_command(&event.modifiers), cx);
    }

    #[cfg(test)]
    pub(crate) fn alternate_held(&self) -> bool {
        self.alternate_held
    }

    /// Whether ⌘ is held, which turns the round button's queue into steer. The composer hears
    /// modifier changes only while it has the keyboard; the chat around it reports the rest.
    pub(crate) fn set_alternate_held(&mut self, held: bool, cx: &mut Context<Self>) {
        if held != self.alternate_held {
            self.alternate_held = held;
            cx.notify();
        }
    }

    pub(crate) fn shown_commands(&self) -> Vec<soprano_chat::AgentChatCommand> {
        match &self.slash {
            Some(menu) => matching_commands(self.session.borrow().commands(), &menu.token.query),
            None => Vec::new(),
        }
    }

    pub(crate) fn move_slash_highlight(&mut self, delta: isize, cx: &mut Context<Self>) {
        let count = self.shown_commands().len();
        if count == 0 {
            return;
        }
        let current = self.slash.as_ref().and_then(|m| m.highlighted);
        let current = current.map_or(if delta > 0 { -1 } else { count as isize }, |h| h as isize);
        self.set_slash_highlight((current + delta).clamp(0, count as isize - 1) as usize, cx);
    }

    /// Highlights row `index` of the `/` menu and keeps it in view.
    pub(crate) fn set_slash_highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        let insert = self.shown_commands().get(index).map(|c| c.insert_text());
        if let Some(menu) = self.slash.as_mut() {
            menu.highlighted = Some(index);
            menu.highlighted_insert = insert;
            self.slash_scroll.scroll_to_item(index);
            cx.notify();
        }
    }

    /// Picks the highlighted command; false when nothing is highlighted.
    pub(crate) fn choose_highlighted_command(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let commands = self.shown_commands();
        let Some(command) = self.slash.as_ref().and_then(|m| m.highlighted).and_then(|h| commands.get(h))
        else {
            return false;
        };
        let insert = command.insert_text();
        self.insert_command(&insert, window, cx);
        true
    }
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_slash_menu(window, cx);
        self.sync_mention_menu(window, cx);
        // The width arrives without a window (`set_width`): the placeholder follows it here.
        self.sync_placeholder(window, cx);
        let t = cx.soprano_theme().clone();
        let can_attach = self.can_attach();
        let has_attachments = self.question_request_id.is_none() && !self.attachments.is_empty();
        let has_panel = self.permission().is_some() || self.question_request_id.is_some() || has_attachments;
        let anchors = self.anchors.clone();
        let composer = cx.entity().downgrade();
        let accent = t.accent;
        // Extra-small: the editor's own inset is 4 px across and none down, so typed text lines up
        // with the panels above it at the body's 16 px.
        let editor = Textarea::new(&self.editor)
            .xsmall()
            .appearance(false)
            .bordered(false)
            .font_family(UI_FONT_FAMILY)
            .text_size(t.cz(text_size::BODY))
            .line_height(t.cz(EDITOR_LINE_HEIGHT))
            .on_paste(move |clipboard, _, cx| {
                composer.update(cx, |this, cx| this.paste(clipboard, cx)).unwrap_or(false)
            });
        div()
            .id("chat-composer")
            .key_context("ChatComposer")
            .relative()
            .w_full()
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .child(
                canvas(move |bounds, _, _| anchors.surface.set(bounds), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .id("chat-composer-card")
                    .debug_selector(|| "chat-composer-card".into())
                    .w_full()
                    .rounded(t.cz(16.0))
                    .border_1()
                    .border_color(t.foreground.opacity(if t.is_dark() { 0.05 } else { 0.08 }))
                    // Opaque: without a blur behind it, the conversation would read through
                    // the card and run into what is typed.
                    .bg(t.popover)
                    .when(!t.is_dark(), |surface| surface.shadow_sm())
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .when(can_attach, |card| {
                        card.drag_over::<ExternalPaths>(move |card, _, _, _| card.border_color(accent))
                            .on_drop(cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                                this.attach_files(dropped.paths().iter().cloned(), cx);
                                this.focus_editor(window, cx);
                                cx.emit(ComposerEvent::FocusChanged(true));
                            }))
                    })
                    .children(self.render_plan(cx))
                    .children(self.render_approval(cx))
                    .children(self.render_question(cx))
                    .children(self.render_attachments(cx))
                    .child(
                        div()
                            .px(t.cz(16.0) - px(EDITOR_INSET_X))
                            .pt(t.cz(if has_panel { 10.0 } else { 16.0 }))
                            .pb(t.cz(8.0))
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::BODY))
                            .line_height(t.cz(EDITOR_LINE_HEIGHT))
                            .text_color(t.foreground)
                            .capture_action(cx.listener(Self::on_enter))
                            .capture_action(cx.listener(Self::on_tab))
                            .capture_action(
                                cx.listener(|this, _: &MoveUp, window, cx| this.on_move(true, window, cx)),
                            )
                            .capture_action(
                                cx.listener(|this, _: &MoveDown, window, cx| this.on_move(false, window, cx)),
                            )
                            .capture_action(cx.listener(Self::on_escape))
                            .capture_key_down(cx.listener(Self::on_key_down))
                            .child(editor),
                    )
                    .child(self.render_footer(window, cx)),
            )
            .children(render_composer_context_bar(
                "chat-composer-context",
                &self.context_info,
                |v| t.cz(v),
                t.chat_zoom_factor(),
                &t,
                (self.remote_machine.is_none() && self.context_info.branch.is_some()).then(|| {
                    let entity = cx.entity().downgrade();
                    BranchTrigger {
                        bounds: self.branch_bounds.clone(),
                        open: self.branch_switcher.is_some(),
                        on_click: Rc::new(move |window, cx| {
                            let _ = entity.update(cx, |this, cx| this.toggle_branch_switcher(window, cx));
                        }),
                    }
                }),
            ))
            .children(self.render_slash_menu(cx))
            .children(self.render_mention_menu(cx))
            .children(self.render_popover(window, cx))
            .children(self.branch_switcher.as_ref().map(|(switcher, _)| switcher.clone()))
    }
}

impl ComposerView {
    /// Lays the composer out for `width` (the chips give way in a narrow composer).
    pub(crate) fn set_width(&mut self, width: f32) {
        self.width = width;
    }
}
