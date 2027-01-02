//! The chat's timeline (`ChatTimelineView.swift`, `TimelineListView.swift`): the source's turns
//! in the centered chat lane, what is expanded, the "Working for" clock, following the newest
//! row and the "Scroll to end" pill. The Agent Dashboard shows terminal agents' transcripts
//! with it too.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::FollowMode;
use gpui::{
    App, ClickEvent, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, IntoElement, KeyDownEvent, ListAlignment, ListOffset, ListState, MouseDownEvent,
    MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollHandle, SharedString, Styled, Subscription,
    Task, Window, canvas, div, list, prelude::*, px,
};
use gpui_base::TextSelection;
use gpui_component::scroll::{Scrollbar, ScrollbarAxis, ScrollbarMode};
use soprano_agents::ChatThread;
use soprano_chat::RewindSupport;
use soprano_text::hunks::InlineDiff;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::menu::{ContextMenu, MenuItem};
use soprano_ui::{ActiveSopranoTheme, IconName, SopranoTheme, icon};

use crate::changed_file_tree::normalized_path;
use crate::rows::{
    ExpansionSet, FindHit, TimelineExpansion, TimelineRow, TimelineRowContent, find_hits,
    timeline_rows_with_dividers,
};
use crate::source::TimelineSource;
use crate::widgets::text_size;

/// `--chat-content-max-width` (46rem): timeline lane and composer.
pub const CHAT_MAX_WIDTH: f32 = 736.0;
/// The page gutter: 20, or 12 in a column too narrow to spare it (a chat tab in a split pane).
pub const GUTTER: f32 = 20.0;
pub const NARROW_GUTTER: f32 = 12.0;
/// Columns narrower than this take the narrow gutter.
pub const NARROW_WIDTH: f32 = 480.0;
/// `h-3 sm:h-4` top spacer.
pub const TOP_PADDING: f32 = 16.0;

/// The page gutter for a column `width` wide.
pub fn gutter(width: f32) -> f32 {
    if width < NARROW_WIDTH { NARROW_GUTTER } else { GUTTER }
}

/// The chat lane's width in a column `width` wide: the lane cap inside the page gutters.
pub fn lane_width(width: f32) -> f32 {
    lane_width_for(width, false)
}

/// The chat lane's width in a column `width` wide: inside the page gutters, capped at
/// [`CHAT_MAX_WIDTH`] unless `full_width` is set.
pub fn lane_width_for(width: f32, full_width: bool) -> f32 {
    let available = (width - gutter(width) * 2.0).max(0.0);
    if full_width { available } else { available.min(CHAT_MAX_WIDTH) }
}

/// What the timeline tells its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimelineEvent {
    /// The timeline started (`true`) or stopped following its newest row.
    FollowingChanged(bool),
    /// The person quoted this text of the conversation.
    QuoteRequested(String),
    /// The person asked to paste a command or snippet into the room's terminal without executing.
    PasteIntoTerminal(String),
    /// The person wants to edit this queued message.
    EditQueuedRequested(String),
}

/// The parsed diff of a file row and the text it came from (`InlineDiff.of`'s cache).
struct CachedDiff {
    diff: String,
    full_content: bool,
    value: Arc<InlineDiff>,
}

pub struct TimelineView {
    source: Rc<dyn TimelineSource>,
    agent_name: String,
    pub(crate) expansion: TimelineExpansion,
    pub(crate) rows: Vec<Arc<TimelineRow>>,
    live_prefix: Option<crate::rows::LivePrefix>,
    pub(crate) list: ListState,
    focus_handle: FocusHandle,
    bottom_inset: f32,
    /// Space at the top an overlay (the find bar) takes; the list starts below it.
    top_inset: f32,
    was_following: bool,
    /// A row opened while the timeline follows its end: once laid out, it is scrolled to the
    /// top if the opened content pushed its header out of view.
    pending_reveal: Option<String>,
    running: bool,
    /// The row whose Copy button shows its check for a moment.
    pub(crate) copied: Option<String>,
    copy_reset: Option<Task<()>>,
    pub(crate) menu: Option<(Entity<ContextMenu>, Subscription)>,
    /// The host has a composer that takes quotes and messages to edit.
    has_composer: bool,
    /// The host can receive "Paste into terminal" actions (true in main window, false in
    /// standalone Agent Dashboard where no room terminal sits beside the chat).
    pub(crate) can_paste_to_terminal: bool,
    /// A press in the timeline may be selecting text.
    selecting: bool,
    /// The selected text and where its "Quote" pill shows.
    quote_offer: Option<(String, Point<Pixels>)>,
    diffs: HashMap<String, CachedDiff>,
    /// Cached `path.is_file()` checks for message attachments so `render_message_attachments`
    /// never repeats synchronous `stat()` syscalls on every frame.
    attachment_exists: HashMap<PathBuf, bool>,
    /// Scroll positions of open diff bodies, by row id (a running write keeps its end in view).
    pub(crate) diff_scrolls: HashMap<String, ScrollHandle>,
    /// The list's size in window pixels, recorded in the frame's layout just before the list
    /// lays out its rows (they cannot ask the list while it measures them).
    pub(crate) viewport: gpui::Size<Pixels>,
    /// Active Find-in-Chat query, its matches (rows of the fully open timeline), and the active
    /// index into `find_hits`.
    find_query: String,
    find_hits: Vec<FindHit>,
    find_current: Option<usize>,
    /// Rows on screen tinted for Find: `true` for the active match. A match behind a closed
    /// fold or group tints that fold or group.
    find_marks: HashMap<usize, bool>,
    /// Last effective chat zoom used to measure list rows; changes invalidate cached heights.
    last_chat_zoom: f32,
    /// Last full-width layout mode used to measure list rows; changes invalidate cached heights.
    last_chat_full_width: bool,
    /// Last `source.commands_version()` rendered, so arriving slash commands repaint user bubbles.
    last_commands_version: u64,
    _activation: Subscription,
}

impl EventEmitter<TimelineEvent> for TimelineView {}

impl Focusable for TimelineView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TimelineView {
    pub fn new(
        source: Rc<dyn TimelineSource>,
        agent_name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(320.0));
        list.set_follow_mode(FollowMode::Tail);
        let entity = cx.weak_entity();
        // The list calls this while it holds its own state: take what it reports, never ask it.
        list.set_scroll_handler(move |event, _, cx| {
            let following = event.is_following_tail;
            if let Some(view) = entity.upgrade() {
                view.update(cx, |view, cx| {
                    view.withdraw_quote(cx);
                    view.set_following(following, cx)
                });
            }
        });
        let activation = cx.observe_window_activation(window, |_, _, cx| cx.notify());
        let last_commands_version = source.commands_version();
        let mut view = Self {
            source,
            agent_name: agent_name.into(),
            expansion: TimelineExpansion::default(),
            rows: Vec::new(),
            live_prefix: None,
            list,
            focus_handle: cx.focus_handle(),
            bottom_inset: 0.0,
            top_inset: 0.0,
            was_following: true,
            pending_reveal: None,
            running: false,
            copied: None,
            copy_reset: None,
            menu: None,
            has_composer: false,
            can_paste_to_terminal: false,
            selecting: false,
            quote_offer: None,
            diffs: HashMap::new(),
            attachment_exists: HashMap::new(),
            diff_scrolls: HashMap::new(),
            viewport: gpui::Size::default(),
            find_query: String::new(),
            find_hits: Vec::new(),
            find_current: None,
            find_marks: HashMap::new(),
            last_chat_zoom: cx.soprano_theme().chat_zoom(),
            last_chat_full_width: cx.soprano_theme().chat_full_width(),
            last_commands_version,
            _activation: activation,
        };
        view.reload(true, cx);
        view
    }

    pub fn agent_name(&self) -> &str {
        &self.agent_name
    }

    pub fn set_agent_name(&mut self, name: impl Into<String>, cx: &mut Context<Self>) {
        self.agent_name = name.into();
        self.reload(false, cx);
    }

    /// The host has a composer next to this timeline: selected text can be quoted into it, and
    /// messages come back to it to be edited ([`TimelineEvent`]).
    pub fn set_has_composer(&mut self, has_composer: bool) {
        self.has_composer = has_composer;
    }

    /// Sets whether "Paste into terminal" buttons and selection pills are offered.
    pub fn set_can_paste_to_terminal(&mut self, enabled: bool) {
        self.can_paste_to_terminal = enabled;
    }

    /// The rows on screen, in order.
    pub fn rows(&self) -> &[Arc<TimelineRow>] {
        &self.rows
    }

    /// Cached `path.is_file()` check for message attachments so rendering avoids repeated
    /// synchronous `stat()` syscalls per frame.
    pub(crate) fn attachment_exists(&mut self, path: &Path) -> bool {
        if let Some(&exists) = self.attachment_exists.get(path) {
            return exists;
        }
        if self.attachment_exists.len() >= 1024 {
            self.attachment_exists.clear();
        }
        let exists = path.is_file();
        self.attachment_exists.insert(path.to_path_buf(), exists);
        exists
    }

    pub fn expansion(&self) -> &TimelineExpansion {
        &self.expansion
    }

    /// Space at the bottom the floating composer covers; the timeline pads its end by it.
    pub fn set_bottom_inset(&mut self, inset: Pixels, cx: &mut Context<Self>) {
        let inset = f32::from(inset);
        if (inset - self.bottom_inset).abs() > 0.5 {
            self.bottom_inset = inset;
            cx.notify();
        }
    }

    /// Space at the top an overlay covers (the find bar while it is open): the list starts
    /// below it, so nothing it shows sits under the overlay.
    pub fn set_top_inset(&mut self, inset: Pixels, cx: &mut Context<Self>) {
        let inset = f32::from(inset);
        if (inset - self.top_inset).abs() > 0.5 {
            self.top_inset = inset;
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn top_inset(&self) -> f32 {
        self.top_inset
    }

    /// The chat pump can reuse earlier turns. Explicit changes to expansion,
    /// handoffs and searches go through a full reload and invalidate this prefix.
    /// Returns `true` when rows or running state actually changed.
    pub(crate) fn refresh_session(
        &mut self,
        source: &crate::source::SessionSource,
        cx: &mut Context<Self>,
    ) -> bool {
        let commands_version = source.commands_version();
        let commands_changed = commands_version != self.last_commands_version;
        self.last_commands_version = commands_version;
        if self.find_query.is_empty()
            && let Some((start, rows, running)) = source.updated_rows(&mut self.live_prefix, &self.expansion)
        {
            let rows_changed = self.set_rows(start, rows);
            let running_changed = running != self.running;
            self.running = running;
            if rows_changed || running_changed || commands_changed {
                self.scrolled(cx);
                cx.notify();
                return true;
            }
            return false;
        }
        let current_match_id = self.current_find_row_id();
        let thread = self.source.thread();
        let empty = self.source.empty_timeline_text(&self.agent_name);
        let dividers = self.source.dividers();
        let rows = timeline_rows_with_dividers(&thread, &empty, &self.expansion, &dividers);
        self.live_prefix = None;
        let rows_changed = self.set_rows(0, rows);
        let running = thread.is_running();
        let running_changed = running != self.running;
        self.running = running;
        if !self.find_query.is_empty() {
            self.recompute_find_matches(&thread, current_match_id.as_deref());
        }
        if rows_changed || running_changed || commands_changed {
            self.scrolled(cx);
            cx.notify();
            return true;
        }
        false
    }

    /// Re-reads the source. `scroll_to_end` follows the newest row again.
    pub fn reload(&mut self, scroll_to_end: bool, cx: &mut Context<Self>) {
        self.last_commands_version = self.source.commands_version();
        let current_match_id = self.current_find_row_id();
        let thread = self.source.thread();
        let empty = self.source.empty_timeline_text(&self.agent_name);
        let dividers = self.source.dividers();
        let rows = timeline_rows_with_dividers(&thread, &empty, &self.expansion, &dividers);
        self.live_prefix = None;
        self.set_rows(0, rows);
        if !self.find_query.is_empty() {
            self.recompute_find_matches(&thread, current_match_id.as_deref());
        }
        if scroll_to_end {
            self.list.set_follow_mode(FollowMode::Tail);
        }
        self.running = thread.is_running();
        self.scrolled(cx);
        cx.notify();
    }

    // MARK: Find in Chat

    /// Sets the active Find-in-Chat query, updates matching rows, and shows the active match.
    pub fn set_find_query(&mut self, query: &str, cx: &mut Context<Self>) {
        let current_match_id = self.current_find_row_id();
        self.find_query = query.to_owned();
        let thread = self.source.thread();
        self.recompute_find_matches(&thread, current_match_id.as_deref());
        if let Some(match_ix) = self.find_current {
            self.scroll_to_find_match(match_ix, cx);
        } else {
            cx.notify();
        }
    }

    fn current_find_row_id(&self) -> Option<String> {
        self.find_current.and_then(|ix| self.find_hits.get(ix)).map(|hit| hit.row_id.clone())
    }

    /// Moves to the next (`forward == true`) or previous match, wrapping around.
    pub fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let total = self.find_hits.len();
        if total == 0 {
            return;
        }
        let next = match self.find_current {
            Some(current) if forward => (current + 1) % total,
            Some(current) => (current + total - 1) % total,
            None if forward => 0,
            None => total - 1,
        };
        self.find_current = Some(next);
        self.scroll_to_find_match(next, cx);
    }

    /// Clears the active Find-in-Chat query and highlights.
    pub fn clear_find(&mut self, cx: &mut Context<Self>) {
        if self.find_query.is_empty() && self.find_hits.is_empty() {
            return;
        }
        self.find_query.clear();
        self.find_hits.clear();
        self.find_current = None;
        self.find_marks.clear();
        cx.notify();
    }

    /// `(current_1_based, total_matches)` for the find bar counter.
    pub fn find_summary(&self) -> (usize, usize) {
        let total = self.find_hits.len();
        if total == 0 {
            return (0, 0);
        }
        (self.find_current.map_or(0, |ix| ix + 1), total)
    }

    /// `Some(true)` for the active match, `Some(false)` for another match, `None` otherwise.
    pub(crate) fn row_find_state(&self, row_index: usize) -> Option<bool> {
        self.find_marks.get(&row_index).copied()
    }

    fn recompute_find_matches(&mut self, thread: &ChatThread, preserve_row_id: Option<&str>) {
        let plain: Vec<TimelineRow> = self.rows.iter().map(|r| (**r).clone()).collect();
        self.find_hits = find_hits(thread, &self.expansion, &plain, &self.find_query);
        self.find_current = if self.find_hits.is_empty() {
            None
        } else {
            preserve_row_id.and_then(|id| self.find_hits.iter().position(|hit| hit.row_id == id)).or(Some(0))
        };
        self.refresh_find_marks();
    }

    /// Tints each match's row, or the closed fold or group that hides it.
    fn refresh_find_marks(&mut self) {
        self.find_marks.clear();
        for (index, hit) in self.find_hits.iter().enumerate() {
            let shown = self.rows.iter().position(|row| row.id == hit.row_id).or_else(|| {
                hit.reveal.iter().find_map(|(set, id)| match set {
                    ExpansionSet::Turns => self.rows.iter().position(|row| row.id == format!("fold:{id}")),
                    ExpansionSet::Groups => self.rows.iter().position(|row| match &row.content {
                        TimelineRowContent::WorkGroup(model) => &model.group_id == id,
                        TimelineRowContent::LiveWork(model) => &model.group_id == id,
                        _ => false,
                    }),
                    _ => None,
                })
            });
            if let Some(row) = shown {
                *self.find_marks.entry(row).or_default() |= self.find_current == Some(index);
            }
        }
    }

    /// Shows match `match_ix`: opens what hides it, then scrolls it below the top of the lane
    /// unless its row already shows.
    fn scroll_to_find_match(&mut self, match_ix: usize, cx: &mut Context<Self>) {
        let Some(hit) = self.find_hits.get(match_ix).cloned() else { return };
        // Before anything opens: a row's bounds are gone once it is re-measured.
        let was_shown =
            self.rows.iter().position(|row| row.id == hit.row_id).is_some_and(|ix| self.header_shown(ix, cx));
        let mut opened = false;
        for (set, id) in &hit.reveal {
            opened |= self.expansion.open(*set, id);
        }
        if opened {
            self.reload(false, cx);
        } else {
            self.refresh_find_marks();
        }
        if let Some(index) = self.rows.iter().position(|row| row.id == hit.row_id) {
            self.keep_in_view(index, was_shown, cx);
        }
        cx.notify();
    }

    /// Replaces the rows, re-measuring only the ones that changed.
    ///
    /// A row that kept its id (a streaming answer, a group whose summary grew, an opened fold)
    /// is re-measured in place, which keeps the list's scroll anchor: splicing it would reset an
    /// anchor inside it to the row's top, so reading a streaming answer scrolled up would snap to
    /// its first line on every chunk. Only rows that came or went are spliced.
    fn set_rows(&mut self, start: usize, rows: Vec<TimelineRow>) -> bool {
        let mut spacing_changed = false;
        if start > 0 {
            let previous = &mut self.rows[start - 1];
            let spacing = crate::rows::spacing_after(previous, rows.first());
            if spacing != previous.bottom_spacing {
                Arc::make_mut(previous).bottom_spacing = spacing;
                self.list.remeasure_items(start - 1..start);
                spacing_changed = true;
            }
        }
        let old = &self.rows[start..];
        let prefix = old.iter().zip(&rows).take_while(|(a, b)| a.as_ref() == *b).count();
        let max_suffix = old.len().min(rows.len()) - prefix;
        let suffix = old
            .iter()
            .rev()
            .zip(rows.iter().rev())
            .take(max_suffix)
            .take_while(|(a, b)| a.as_ref() == *b)
            .count();
        let (old_end, new_end) = (old.len() - suffix, rows.len() - suffix);
        if old_end == prefix && new_end == prefix {
            return spacing_changed;
        }
        let (old_changed, new_changed) = (&old[prefix..old_end], &rows[prefix..new_end]);
        let same_head = old_changed.iter().zip(new_changed).take_while(|(a, b)| a.id == b.id).count();
        let max_tail = old_changed.len().min(new_changed.len()) - same_head;
        let same_tail = old_changed
            .iter()
            .rev()
            .zip(new_changed.iter().rev())
            .take(max_tail)
            .take_while(|(a, b)| a.id == b.id)
            .count();
        let spliced = start + prefix + same_head..start + old_end - same_tail;
        let inserted = new_end - same_tail - (prefix + same_head);
        // The top row by id, should the splice take it: a row that only moved keeps its place.
        let top = self.list.logical_scroll_top();
        let saved_top = (!self.list.is_following_tail() && spliced.contains(&top.item_ix))
            .then(|| self.rows.get(top.item_ix).map(|row| (row.id.clone(), top.offset_in_item)))
            .flatten();
        if same_head > 0 {
            self.list.remeasure_items(start + prefix..start + prefix + same_head);
        }
        if !spliced.is_empty() || inserted > 0 {
            self.list.splice(spliced, inserted);
        }
        if same_tail > 0 {
            let start = start + prefix + same_head + inserted;
            self.list.remeasure_items(start..start + same_tail);
        }
        let removed = old_end - same_tail > prefix + same_head;
        // Preserve unchanged suffix `Arc<TimelineRow>` handles instead of reallocating them.
        let preserved_suffix: Vec<Arc<TimelineRow>> =
            if suffix > 0 { self.rows[self.rows.len() - suffix..].to_vec() } else { Vec::new() };
        self.rows.truncate(start + prefix);
        self.rows.extend(rows.into_iter().skip(prefix).take(new_end - prefix).map(Arc::new));
        self.rows.extend(preserved_suffix);
        if let Some((id, offset_in_item)) = saved_top
            && let Some(item_ix) = self.rows.iter().position(|row| row.id == id)
        {
            self.list.scroll_to(ListOffset { item_ix, offset_in_item });
        }
        if removed && !self.diff_scrolls.is_empty() {
            let live: std::collections::HashSet<&str> = self.rows.iter().map(|r| r.id.as_str()).collect();
            self.diff_scrolls.retain(|key, _| key.split('|').next().is_some_and(|id| live.contains(id)));
        }
        true
    }

    /// Whether the timeline sticks to its newest row as rows arrive.
    pub fn is_following(&self) -> bool {
        self.list.is_following_tail()
    }

    /// The detailed work log (folds, groups and diffs open by default) or the minimal one.
    /// What the person toggled is read against the default, so switching drops it.
    pub fn is_detailed(&self) -> bool {
        self.expansion.detailed
    }

    pub fn set_detailed(&mut self, detailed: bool, cx: &mut Context<Self>) {
        if detailed == self.expansion.detailed {
            return;
        }
        self.expansion.detailed = detailed;
        self.expansion.turns.clear();
        self.expansion.groups.clear();
        self.expansion.diffs.clear();
        self.reload(false, cx);
    }

    /// Scrolls by `delta` as the person would: leaving the end stops following.
    pub fn scroll_by(&mut self, delta: Pixels, cx: &mut Context<Self>) {
        self.list.scroll_by(delta);
        self.scrolled(cx);
        cx.notify();
    }

    fn viewport_height(&self) -> f32 {
        f32::from(self.viewport.height)
    }

    /// The visible height a page scroll moves by. Asked without an `App` (the dashboard's
    /// keys), so it scales its margins by the chat zoom of the last frame.
    pub fn page_height(&self) -> Pixels {
        let cz = |designed: f32| designed * self.last_chat_zoom;
        px((self.viewport_height() - self.bottom_inset - cz(40.0)).max(cz(48.0)))
    }

    /// Scrolls the next (`direction` > 0) or previous message the person sent to the top. Past
    /// the last message it follows the newest row; before the first it goes to the top.
    pub fn jump_to_message(&mut self, direction: i32, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top();
        let messages = self.rows.iter().enumerate().filter(|(_, r)| r.is_turn_message()).map(|(i, _)| i);
        let target = if direction > 0 {
            messages.clone().find(|&i| i > top.item_ix)
        } else {
            messages.rev().find(|&i| i < top.item_ix || (i == top.item_ix && top.offset_in_item > px(8.0)))
        };
        match target {
            Some(index) => self.list.scroll_to(ListOffset { item_ix: index, offset_in_item: px(0.0) }),
            None if direction > 0 => {
                self.jump_to_latest(cx);
                return;
            }
            None => self.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.0) }),
        }
        if target.is_some() || direction <= 0 {
            self.list.pause_following_tail();
        }
        self.scrolled(cx);
        cx.notify();
    }

    /// Follows the newest row again (the "Scroll to end" pill, End, `G`).
    pub fn jump_to_latest(&mut self, cx: &mut Context<Self>) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.list.scroll_to_end();
        self.scrolled(cx);
        cx.notify();
    }

    fn scrolled(&mut self, cx: &mut Context<Self>) {
        let following = self.is_following();
        self.set_following(following, cx);
    }

    /// Records whether the timeline follows its end and tells the host when that changed.
    /// Never reads the list (the list's scroll callback lands here).
    fn set_following(&mut self, following: bool, cx: &mut Context<Self>) {
        if following != self.was_following {
            self.was_following = following;
            cx.emit(TimelineEvent::FollowingChanged(following));
            cx.notify();
        }
    }

    /// Whether row `index`'s header shows: laid out at the last frame, 8 px inside the lane
    /// above the composer. Ask before a reload changes the row: re-measured rows have no bounds.
    fn header_shown(&self, index: usize, cx: &App) -> bool {
        header_in_lane(&self.list, index, self.bottom_inset, cx.soprano_theme())
    }

    /// Keeps row `index`'s header in view after it opened. A header that showed before stays
    /// where it is (a following timeline checks again once the opened row is laid out, as its
    /// content may push the header off the top); otherwise the row goes to the top and the
    /// timeline stops following.
    fn keep_in_view(&mut self, index: usize, was_shown: bool, cx: &mut Context<Self>) {
        if was_shown {
            if self.is_following() {
                self.pending_reveal = self.rows.get(index).map(|row| row.id.clone());
            }
            return;
        }
        self.scroll_row_to_top(index, cx);
    }

    fn scroll_row_to_top(&mut self, index: usize, cx: &mut Context<Self>) {
        self.list.scroll_to(ListOffset { item_ix: index, offset_in_item: px(0.0) });
        self.list.pause_following_tail();
        self.scrolled(cx);
    }

    /// Parsed and highlighted diffs can be regenerated from the original rows.
    /// Keep expansion, selection and scroll state across tab switches.
    pub(crate) fn release_diff_cache(&mut self) {
        self.diffs = HashMap::new();
    }

    /// Stops the clock (the tab is closing).
    pub fn close(&mut self) {
        self.running = false;
        self.copy_reset = None;
        self.menu = None;
    }

    // MARK: Expansion

    pub(crate) fn toggle(&mut self, set: ExpansionSet, id: &str, cx: &mut Context<Self>) {
        // Rows above the toggled one do not change, so its index holds across the reload.
        let was_shown = self.toggled_row(set, id, false).is_some_and(|index| self.header_shown(index, cx));
        self.expansion.toggle(set, id);
        self.reload(false, cx);
        // A following timeline keeps its end in view; keep an opened row's header in view instead.
        if let Some(index) = self.toggled_row(set, id, true) {
            self.keep_in_view(index, was_shown, cx);
        }
    }

    /// The row toggling `id` in `set` opens or closes; with `opened`, only once it is open.
    fn toggled_row(&self, set: ExpansionSet, id: &str, opened: bool) -> Option<usize> {
        self.rows.iter().position(|row| {
            let (matches, expanded) = match (&row.content, set) {
                (TimelineRowContent::Fold(m), ExpansionSet::Turns) => (m.turn_id == id, m.expanded),
                (TimelineRowContent::WorkGroup(m), ExpansionSet::Groups) => (m.group_id == id, m.expanded),
                (TimelineRowContent::LiveWork(m), ExpansionSet::Groups) => (m.group_id == id, m.expanded),
                (TimelineRowContent::WorkEntry(m), ExpansionSet::Entries) => (m.entry.id == id, m.expanded),
                (TimelineRowContent::FileDiff(m), ExpansionSet::Diffs) => (m.id == id, m.expanded),
                (TimelineRowContent::User(m), ExpansionSet::Messages) => (m.message.id == id, m.expanded),
                (TimelineRowContent::ChangedFiles(m), ExpansionSet::ChangedFiles) => {
                    (m.turn_id == id, m.expanded)
                }
                _ => (false, false),
            };
            matches && (expanded || !opened)
        })
    }

    pub(crate) fn set_closed_folders(
        &mut self,
        turn_id: &str,
        paths: std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        self.expansion.closed_folders.insert(turn_id.to_owned(), paths);
        self.reload(false, cx);
    }

    /// Opens the turn's fold and the work group holding the file's diff, opens the diff and
    /// scrolls to it. `path` is a changed-files card's path, normalized like the card's tree.
    /// Nothing changes when the turn has no diff of that file.
    pub fn reveal_diff(&mut self, turn_id: &str, path: &str, cx: &mut Context<Self>) {
        let path = normalized_path(path);
        // Opened on a copy: a file without a diff row leaves the turn as it was.
        let mut expansion = self.expansion.clone();
        expansion.set(ExpansionSet::Turns, turn_id, true);
        let thread = self.source.thread();
        let empty = self.source.empty_timeline_text(&self.agent_name);
        let dividers = self.source.dividers();
        let message_row =
            thread.turns.iter().find(|t| t.id == turn_id).map(|t| format!("user:{}", t.user_message.id));
        let fold_row = format!("fold:{turn_id}");
        for _ in 0..2 {
            let rows = timeline_rows_with_dividers(&thread, &empty, &expansion, &dividers);
            let Some(start) =
                rows.iter().position(|r| Some(&r.id) == message_row.as_ref() || r.id == fold_row)
            else {
                break;
            };
            // The turn's rows run until the next turn's message.
            let end = rows[start + 1..]
                .iter()
                .position(TimelineRow::is_turn_message)
                .map_or(rows.len(), |i| start + 1 + i);
            if let Some(row) = rows[start..end].iter().find(|row| {
                matches!(&row.content, TimelineRowContent::FileDiff(model)
                    if normalized_path(model.shown_path()) == path)
            }) {
                if let TimelineRowContent::FileDiff(model) = &row.content {
                    expansion.set(ExpansionSet::Diffs, &model.id.clone(), true);
                }
                let id = row.id.clone();
                // A diff already on screen sits under an open fold and group: nothing above it
                // changes, so its index holds across the reload.
                let was_shown = self
                    .rows
                    .iter()
                    .position(|r| r.id == id)
                    .is_some_and(|index| self.header_shown(index, cx));
                self.expansion = expansion;
                self.reload(false, cx);
                if let Some(index) = self.rows.iter().position(|r| r.id == id) {
                    self.keep_in_view(index, was_shown, cx);
                }
                return;
            }
            // The diff sits in a closed group: open the turn's groups and look again.
            for row in &rows[start..end] {
                if let TimelineRowContent::WorkGroup(model) = &row.content
                    && !model.expanded
                {
                    expansion.set(ExpansionSet::Groups, &model.group_id.clone(), true);
                }
            }
        }
    }

    // MARK: Source actions

    pub(crate) fn respond(&mut self, option_id: &str, cx: &mut Context<Self>) {
        self.source.choose_permission_option(option_id);
        self.reload(false, cx);
    }

    pub(crate) fn can_send_queued_now(&self) -> bool {
        self.source.can_send_queued_now()
    }

    pub(crate) fn send_queued_now(&mut self, id: &str, cx: &mut Context<Self>) {
        self.source.send_queued_prompt_now(id);
        self.reload(false, cx);
    }

    pub(crate) fn remove_queued(&mut self, id: &str, cx: &mut Context<Self>) {
        self.source.remove_queued_prompt(id);
        self.reload(false, cx);
    }

    pub(crate) fn can_edit_queued(&self) -> bool {
        self.has_composer && self.source.can_edit_queued()
    }

    pub(crate) fn editing_queued(&self) -> Option<String> {
        self.source.editing_queued()
    }

    pub(crate) fn known_commands(&self) -> Arc<HashSet<String>> {
        self.source.known_commands()
    }

    /// What going back to before `turn_id`'s message can undo; `None` while it is not offered.
    pub(crate) fn rewind_support(&self, turn_id: &str) -> Option<RewindSupport> {
        self.source.rewind_support(turn_id).filter(|_| self.has_composer)
    }

    pub(crate) fn rewind_to(&mut self, turn_id: &str, restore_files: bool, cx: &mut Context<Self>) {
        self.source.rewind_to(turn_id, restore_files);
        self.reload(true, cx);
    }

    /// The menu of "Edit from here": it says what goes, and with an agent that can, offers to
    /// put the files back too.
    pub(crate) fn show_rewind_menu(
        &mut self,
        position: Point<Pixels>,
        turn_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(support) = self.rewind_support(turn_id) else { return };
        let item = |label: &str, restore_files: bool| {
            let (entity, turn_id) = (cx.weak_entity(), turn_id.to_owned());
            MenuItem::new(label.to_owned()).on_select(move |_, cx| {
                entity.update(cx, |view, cx| view.rewind_to(&turn_id, restore_files, cx)).ok();
            })
        };
        let mut items = vec![
            MenuItem::header("Removes this message and all after it"),
            item(if support.files { "Edit and keep the files" } else { "Edit from here" }, false),
        ];
        if support.files {
            items.push(item("Edit and restore the files", true));
        }
        self.open_menu(position, items, Some(270.0), window, cx);
    }

    fn open_menu(
        &mut self,
        position: Point<Pixels>,
        items: Vec<MenuItem>,
        width: Option<f32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu = ContextMenu::new(position, items, window, cx);
        if let Some(width) = width {
            menu.update(cx, |menu, _| menu.set_width(width));
        }
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    // MARK: Quoting

    /// The button came up after a press in the timeline: text it selected can be quoted.
    fn pointer_up(&mut self, pointer: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.selecting) || !self.has_composer {
            return;
        }
        // The selection has its end only once every listener saw the event.
        cx.defer_in(window, move |this, window, cx| {
            let text = TextSelection::selected_text(window, cx).trim().to_owned();
            if text.is_empty() {
                return;
            }
            let t = cx.soprano_theme();
            this.quote_offer = Some((text, soprano_ui::beside_pointer(pointer, t.chat_zoom_factor(), t)));
            cx.notify();
        });
    }

    fn withdraw_quote(&mut self, cx: &mut Context<Self>) {
        if self.quote_offer.take().is_some() {
            cx.notify();
        }
    }

    /// The "Quote" and "To terminal" pills beside the selected text.
    fn render_quote_offer(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (_, position) = self.quote_offer.as_ref()?;
        let t = cx.soprano_theme();
        let quote_pill = soprano_ui::floating_pill(
            "timeline-quote",
            IconName::TextQuote,
            "Quote",
            t.chat_zoom_factor(),
            t,
        )
        .debug_selector(|| "timeline-quote".into())
        .cursor_pointer()
        .tooltip(soprano_ui::tooltip("Quote the selected text in your message"))
        .on_click(cx.listener(|this, _, window, cx| {
            let Some((text, _)) = this.quote_offer.take() else { return };
            TextSelection::clear(window, cx);
            cx.emit(TimelineEvent::QuoteRequested(text));
            cx.notify();
        }));
        let mut bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(t.cz(4.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.withdraw_quote(cx)))
            .child(quote_pill);
        if self.can_paste_to_terminal {
            let term_pill = soprano_ui::floating_pill(
                "timeline-paste-terminal",
                IconName::Terminal,
                "To terminal",
                t.chat_zoom_factor(),
                t,
            )
            .cursor_pointer()
            .tooltip(soprano_ui::tooltip("Paste selection into room terminal (does not run)"))
            .on_click(cx.listener(|this, _, window, cx| {
                let Some((text, _)) = this.quote_offer.take() else { return };
                TextSelection::clear(window, cx);
                cx.emit(TimelineEvent::PasteIntoTerminal(text));
                cx.notify();
            }));
            bar = bar.child(term_pill);
        }
        Some(soprano_ui::floating(*position, bar))
    }

    /// Copies `text` and shows the row's Copy button as a check for a moment.
    pub(crate) fn copy(&mut self, row_id: &str, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = Some(row_id.to_owned());
        self.copy_reset = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1_200)).await;
            this.update(cx, |this, cx| {
                this.copied = None;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// The "More" menu of an approval's other answers.
    pub(crate) fn show_more_menu(
        &mut self,
        event: &ClickEvent,
        options: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.weak_entity();
        let items = options
            .into_iter()
            .map(|(id, name)| {
                let entity = entity.clone();
                MenuItem::new(name).on_select(move |_, cx| {
                    if let Some(view) = entity.upgrade() {
                        view.update(cx, |view, cx| view.respond(&id, cx));
                    }
                })
            })
            .collect();
        self.open_menu(event.position(), items, None, window, cx);
    }

    /// The parsed diff of file row `id`, parsed once per text and colored once open.
    pub(crate) fn inline_diff(
        &mut self,
        id: &str,
        change: &soprano_agents::FileChange,
        highlighted: bool,
    ) -> Option<Arc<InlineDiff>> {
        let diff = change.diff.as_deref().filter(|d| !d.is_empty())?;
        let full_content = change.is_full_content == Some(true);
        if let Some(cached) = self.diffs.get(id)
            && cached.full_content == full_content
            && cached.diff == diff
            && (!highlighted || cached.value.is_highlighted())
        {
            return Some(cached.value.clone());
        }
        let mut value = match self.diffs.remove(id) {
            Some(cached) if cached.full_content == full_content && cached.diff == diff => {
                Arc::try_unwrap(cached.value).unwrap_or_else(|shared| (*shared).clone())
            }
            _ => InlineDiff::new(diff, change.move_path.as_deref().unwrap_or(&change.path), full_content),
        };
        if highlighted {
            value.highlight();
        }
        if self.diffs.len() >= 512 {
            self.diffs.clear();
        }
        let value = Arc::new(value);
        self.diffs
            .insert(id.to_owned(), CachedDiff { diff: diff.to_owned(), full_content, value: value.clone() });
        Some(value)
    }

    // MARK: Keys

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let t = cx.soprano_theme();
        let step = t.cz(48.0);
        let page = (px(self.viewport_height() - self.bottom_inset) - t.cz(60.0)).max(t.cz(40.0));
        match event.keystroke.key.as_str() {
            "down" if !modifiers.shift => self.scroll_by(step, cx),
            "up" if !modifiers.shift => self.scroll_by(-step, cx),
            "pagedown" => self.scroll_by(page, cx),
            "space" => self.scroll_by(if modifiers.shift { -page } else { page }, cx),
            "pageup" => self.scroll_by(-page, cx),
            "home" => {
                self.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.0) });
                self.scrolled(cx);
                cx.notify();
            }
            "end" => self.jump_to_latest(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_pill(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        let fill = if t.is_dark() { t.popover } else { t.background };
        div()
            .id("timeline-scroll-to-end")
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(self.bottom_inset) - t.cz(6.0))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("timeline-scroll-to-end-pill")
                    .h(t.cz(26.0))
                    .pl(t.cz(10.0))
                    .pr(t.cz(12.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(4.0))
                    .rounded(t.cz(13.0))
                    .border_1()
                    .border_color(t.border)
                    .bg(fill)
                    .hover(|s| s.bg(t.raised))
                    .shadow_md()
                    .cursor_pointer()
                    .tooltip(soprano_ui::tooltip("Jump to latest"))
                    .on_click(cx.listener(|this, _, _, cx| this.jump_to_latest(cx)))
                    .child(icon(IconName::ChevronDown).size(11.0 * t.chat_zoom_factor()).color(t.foreground))
                    .child(
                        div()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child("Scroll to end"),
                    ),
            )
    }
}

impl Render for TimelineView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.running && window.is_window_active() {
            soprano_ui::live_time::tick_while_visible(("timeline-time", cx.entity_id()), window, cx);
        }
        let t = cx.soprano_theme().clone();
        let chat_zoom = t.chat_zoom();
        let chat_full_width = t.chat_full_width();
        if (chat_zoom - self.last_chat_zoom).abs() > f32::EPSILON
            || chat_full_width != self.last_chat_full_width
        {
            self.last_chat_zoom = chat_zoom;
            self.last_chat_full_width = chat_full_width;
            // Every height changed; remeasuring keeps the row in view where splicing would
            // reset the anchor to the first row.
            self.list.remeasure();
        }
        let shows_pill = !self.is_following() && !self.rows.is_empty();
        let bottom = self.bottom_inset;
        let entity = cx.weak_entity();
        // Runs in the frame's layout just before the list lays out its rows, which size the lane
        // from the viewport: the current size, not the last frame's (zero on the first).
        let measure_viewport = {
            let entity = entity.clone();
            canvas(
                move |bounds, _, cx| {
                    entity.update(cx, |this, _| this.viewport = bounds.size).ok();
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full()
        };
        // Runs once the list has laid out. The list re-attaches to its end during layout (a
        // wheel-up on a short chat, paging to the end, a scrollbar drag) without telling
        // anyone, and an opened row's content may have pushed its header off the top. A notify
        // while drawing is dropped, so the fix-up is deferred to just after the frame.
        let after_layout = {
            let list = self.list.clone();
            let was_following = self.was_following;
            let pending = self.pending_reveal.take();
            let reveal_ix = pending.as_ref().and_then(|id| self.rows.iter().position(|row| &row.id == id));
            let bottom_inset = self.bottom_inset;
            canvas(
                move |_, _, cx| {
                    let reveal = pending.filter(|_| {
                        reveal_ix
                            .is_some_and(|ix| !header_in_lane(&list, ix, bottom_inset, cx.soprano_theme()))
                    });
                    if reveal.is_none() && list.is_following_tail() == was_following {
                        return;
                    }
                    cx.defer(move |cx| {
                        entity
                            .update(cx, |this, cx| {
                                match reveal.and_then(|id| this.rows.iter().position(|row| row.id == id)) {
                                    Some(index) => this.scroll_row_to_top(index, cx),
                                    None => this.scrolled(cx),
                                }
                                cx.notify();
                            })
                            .ok();
                    });
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        };
        div()
            .id("agent-chat-timeline")
            .key_context("ChatTimeline")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::key_down))
            .capture_any_mouse_down(cx.listener(|this, event: &MouseDownEvent, _, _| {
                this.selecting = event.button == gpui::MouseButton::Left;
            }))
            // Wherever the drag ends, also past the timeline's edges.
            .capture_any_mouse_up(cx.listener(|this, event: &MouseUpEvent, window, cx| {
                this.pointer_up(event.position, window, cx)
            }))
            .on_mouse_up_out(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &MouseUpEvent, window, cx| {
                    this.pointer_up(event.position, window, cx)
                }),
            )
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                }),
            )
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(t.background)
            .when(self.top_inset > 0.0, |view| view.child(div().flex_none().h(px(self.top_inset))))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(measure_viewport)
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(|this, index, window, cx| this.render_row(index, window, cx)),
                        )
                        .size_full()
                        .pt(t.cz(TOP_PADDING))
                        .pb(px(bottom)),
                    )
                    .child(after_layout)
                    // Herdr's overlay scrollbar: a 6 px thumb shown while scrolling.
                    .child(
                        div().absolute().inset_0().child(
                            Scrollbar::new(&self.list)
                                .id("agent-chat-timeline-scrollbar")
                                .axis(ScrollbarAxis::Vertical)
                                .viewport_from_layout()
                                .mode(ScrollbarMode::Scrolling),
                        ),
                    ),
            )
            .when(shows_pill, |view| view.child(self.render_pill(cx)))
            .when_some(self.menu.as_ref().map(|(menu, _)| menu.clone()), |view, menu| view.child(menu))
            .children(self.render_quote_offer(cx))
    }
}

/// Whether row `index` of `list` has its header (24 px) in the lane: 8 px below the top and
/// above the bottom inset, as laid out at the last frame.
fn header_in_lane(list: &ListState, index: usize, bottom_inset: f32, t: &SopranoTheme) -> bool {
    let Some(bounds) = list.bounds_for_item(index) else { return false };
    let viewport = list.viewport_bounds();
    // `bounds_for_item` leaves out the list's top padding, below which the list paints rows.
    let top = bounds.top() + t.cz(TOP_PADDING);
    top >= viewport.top() + t.cz(8.0) && top + t.cz(24.0) <= viewport.bottom() - px(bottom_inset) - t.cz(8.0)
}

impl TimelineView {
    /// Height of the empty state in window pixels: the visible lane above the composer.
    pub(crate) fn empty_height(&self, zoom: f32) -> f32 {
        (self.viewport_height() - self.bottom_inset - TOP_PADDING * zoom).max(20.0 * zoom)
    }

    pub(crate) fn row_group(id: &str) -> SharedString {
        SharedString::from(format!("row-{id}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lane_keeps_the_gutters_and_caps_at_the_chat_width() {
        assert_eq!(gutter(479.0), NARROW_GUTTER);
        assert_eq!(gutter(480.0), GUTTER);
        assert_eq!(lane_width(1200.0), CHAT_MAX_WIDTH);
        assert_eq!(lane_width_for(1200.0, true), 1200.0 - GUTTER * 2.0);
        assert_eq!(lane_width(600.0), 560.0);
        assert_eq!(lane_width_for(600.0, true), 560.0);
        assert_eq!(lane_width(400.0), 376.0);
        assert_eq!(lane_width(10.0), 0.0);
        assert_eq!(lane_width_for(10.0, true), 0.0);
    }
}
