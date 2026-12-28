//! One file's git diff, read-only (port of `Views/DiffPaneView.swift` with the rows of
//! `Views/Surfaces/SurfaceDiffRows.swift`): a subheader with the scope ("Changes" / "Staged
//! changes"), `+N -N`, previous/next change (⇧F7 / F7), the stacked | split toggle (remembered
//! in `soprano-diff-side-by-side`), line wrapping and Open File; the file's sticky header with
//! its path, Copy path and counts; the changes with three lines of context, longer unmodified
//! runs folded behind "N unmodified lines" strips that open on a click. Lines select by
//! pressing and dragging (⇧-click extends); ⌘C copies them, ⌘A selects all, Esc clears, a
//! right click offers Copy / Copy Line / Copy File Path. With a chat to send them to, selected
//! lines can be commented on ([`crate::comment`]). The diff reloads when the file or git's
//! state changes, and when the app becomes active again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyBinding, ListAlignment, ListOffset, ListState, MouseButton,
    MouseDownEvent, ParentElement, Pixels, Point, Render, ScrollDelta, ScrollEvent, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, TouchPhase, Window, actions, canvas, div, list,
    prelude::FluentBuilder, px,
};
use soprano_files::{BackgroundWatch, FileSystemWatcher};
use soprano_git::changes::{GitDiffLineKind, GitDiffRowKind};
use soprano_platform::state::StateStore;
use soprano_text::diff::{
    DiffContent, DiffDocument, DiffFold, DiffList, DiffListLayout, DiffListRow, DiffLoadResult, DiffLocation,
    DiffSelection, DiffSide, END_HEIGHT, FileChange, HEADER_HEIGHT, LINE_HEIGHT, LOADING_MESSAGE,
    LOADING_MESSAGE_DELAY_MS, RELOAD_DELAY_MS, SIDE_BY_SIDE_STATE_KEY, SUBHEADER_HEIGHT, code_width,
    load_diff,
};
use soprano_ui::button::IconButton;
use soprano_ui::fonts::size;
use soprano_ui::menu::{ContextMenu, MenuItem};
use soprano_ui::{ActiveSopranoTheme, IconName, icon};

use crate::colors::SurfaceColors;
use crate::comment::{CommentsOnLines, LineComment, LineCommenter, open_comment_box, render_commenter};
use crate::rich::diff::{
    DIFF_FONT_SIZE, DiffFoldRow, DiffLineRow, DiffRowLayout, DiffSplitRow, DiffStat, digit_width,
};
use crate::surface::{SurfaceMessage, toolbar_button};

/// How often a drag selection past the list's edge scrolls.
const DRAG_SCROLL_INTERVAL: Duration = Duration::from_millis(50);

/// The key context of a diff view.
pub const DIFF_CONTEXT: &str = "SopranoDiff";

/// Line wrapping, app-wide for the session (Agents' `DiffViewOptions.wrap`, on by default).
static WRAPS_LINES: AtomicBool = AtomicBool::new(true);

actions!(
    soprano_diff,
    [
        /// F7: the next change.
        NextChange,
        /// ⇧F7: the previous change.
        PreviousChange,
        /// ⌘C: the selected lines.
        CopyLines,
        /// ⌘A: every line.
        SelectAllLines,
        /// Esc: drop the selection.
        ClearSelection,
    ]
);

/// The diff view's key bindings; the app binds them once (`cx.bind_keys(key_bindings(cx))`).
pub fn key_bindings(cx: &App) -> Vec<KeyBinding> {
    let table: [(&str, Box<dyn gpui::Action>); 5] = [
        ("f7", Box::new(NextChange)),
        ("shift-f7", Box::new(PreviousChange)),
        ("secondary-c", Box::new(CopyLines)),
        ("secondary-a", Box::new(SelectAllLines)),
        ("escape", Box::new(ClearSelection)),
    ];
    table.into_iter().filter_map(|(keys, action)| crate::keys::bind(keys, action, DIFF_CONTEXT, cx)).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffEvent {
    /// Open File: show the working-tree file in the editor.
    OpenFile(PathBuf),
    /// The person commented on lines: put it in the chat's composer.
    CommentAdded(LineComment),
    /// The view was clicked or took the keyboard: focus its pane.
    FocusRequested,
}

/// The subheader's scope pill.
pub fn scope_title(staged: bool) -> &'static str {
    if staged { "Staged changes" } else { "Changes" }
}

pub struct DiffView {
    file: PathBuf,
    staged: bool,
    state: StateStore,
    focus: FocusHandle,
    document: Option<Box<DiffDocument>>,
    /// Cached `DiffSide` (including `StyledLine`) per `(line_index, old_side)` for the current
    /// `document`, avoiding rebuilding styled spans on every render frame.
    side_cache: HashMap<(usize, bool), DiffSide>,
    list: DiffList,
    layout: DiffListLayout,
    collapsed: bool,
    expanded: HashSet<isize>,
    selection: Option<DiffSelection>,
    message: Option<String>,
    file_exists: bool,
    location: Option<DiffLocation>,
    external_git_directory: Option<PathBuf>,
    watch_task: Option<Task<()>>,
    watcher: BackgroundWatch<FileSystemWatcher>,
    shown: bool,
    was_hidden: bool,
    has_loaded: bool,
    load_generation: u64,
    load_in_flight: bool,
    reload_pending: bool,
    reload_task: Option<Task<()>>,
    list_state: ListState,
    text_offset: f32,
    number_width: f32,
    path_copied: Option<Task<()>>,
    menu: Option<(Entity<ContextMenu>, Subscription)>,
    dragging: bool,
    /// Line wrapping of this view (new views start with the last choice).
    wrap: bool,
    /// The digit advance of the diff font and the zoom, from the last render.
    column_width: f32,
    zoom: f32,
    /// A trackpad gesture keeps the axis it started on (true: sideways).
    gesture_horizontal: Option<bool>,
    /// Where a drag selection's pointer is, and the loop scrolling while it is past an edge.
    drag_point: Option<Point<Pixels>>,
    drag_scrolling: bool,
    drag_scroll: Option<Task<()>>,
    commenter: LineCommenter,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DiffEvent> for DiffView {}

impl CommentsOnLines for DiffView {
    fn commenter(&mut self) -> &mut LineCommenter {
        &mut self.commenter
    }

    fn lines_to_comment(&self, _: &App) -> Option<LineComment> {
        let (selection, document) = (self.selection?, self.document.as_deref()?);
        let lines: Vec<_> =
            selection.rows().filter_map(|row| self.list.line(row, selection.old_side, document)).collect();
        // The new file's numbers where the selection has any: that is the file on disk.
        let new_numbers = || lines.iter().filter_map(|line| line.new_number);
        let old_numbers = || lines.iter().filter_map(|line| line.old_number);
        let before_change =
            selection.old_side && self.layout == DiffListLayout::Split || new_numbers().next().is_none();
        let (first, last) = if before_change {
            (old_numbers().min()?, old_numbers().max()?)
        } else {
            (new_numbers().min()?, new_numbers().max()?)
        };
        let code = lines
            .iter()
            .map(|line| {
                let marker = match line.kind {
                    GitDiffLineKind::Added => '+',
                    GitDiffLineKind::Removed => '-',
                    _ => ' ',
                };
                format!("{marker}{}", line.text)
            })
            .collect::<Vec<_>>()
            .join("\n");
        Some(LineComment {
            path: self.file.clone(),
            lines: first..=last,
            before_change,
            code,
            is_diff: true,
            comment: String::new(),
        })
    }

    fn comment_added(&mut self, comment: LineComment, cx: &mut Context<Self>) {
        self.set_selection(None, cx);
        cx.emit(DiffEvent::CommentAdded(comment));
    }

    fn focus_after_comment(&self) -> FocusHandle {
        self.focus.clone()
    }
}

impl Focusable for DiffView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DiffView {
    /// The diff of `file`, staged or in the working tree. The layout starts as the last one
    /// chosen (`soprano-diff-side-by-side` in `state`).
    pub fn new(
        file: impl Into<PathBuf>,
        staged: bool,
        state: StateStore,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let file = file.into();
        let layout = if state.get::<bool>(SIDE_BY_SIDE_STATE_KEY).unwrap_or(false) {
            DiffListLayout::Split
        } else {
            DiffListLayout::Unified
        };
        let activation = cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if window.is_window_active() && this.shown && this.has_loaded {
                this.schedule_reload(true, cx);
            }
        });
        let file_exists = file.exists();
        let mut view = Self {
            file,
            staged,
            state,
            focus: cx.focus_handle(),
            document: None,
            side_cache: HashMap::new(),
            list: DiffList::default(),
            layout,
            collapsed: false,
            expanded: HashSet::new(),
            selection: None,
            message: None,
            file_exists,
            location: None,
            external_git_directory: None,
            watch_task: None,
            watcher: BackgroundWatch::default(),
            shown: true,
            was_hidden: false,
            has_loaded: false,
            load_generation: 0,
            load_in_flight: false,
            reload_pending: false,
            reload_task: None,
            list_state: ListState::new(0, ListAlignment::Top, px(400.0)),
            text_offset: 0.0,
            number_width: 40.0,
            path_copied: None,
            menu: None,
            dragging: false,
            wrap: WRAPS_LINES.load(Ordering::Relaxed),
            column_width: DIFF_FONT_SIZE * 0.6,
            zoom: 1.0,
            gesture_horizontal: None,
            drag_point: None,
            drag_scrolling: false,
            drag_scroll: None,
            commenter: LineCommenter::default(),
            _subscriptions: vec![activation],
        };
        view.load(cx);
        view
    }

    pub fn file(&self) -> &Path {
        &self.file
    }

    pub fn staged(&self) -> bool {
        self.staged
    }

    pub fn layout(&self) -> DiffListLayout {
        self.layout
    }

    pub fn document(&self) -> Option<&DiffDocument> {
        self.document.as_deref()
    }

    pub fn list(&self) -> &DiffList {
        &self.list
    }

    /// The note shown instead of lines ("No changes", "Binary file changed…", …).
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    pub fn selection(&self) -> Option<DiffSelection> {
        self.selection
    }

    /// Inactive tabs stop watching and catch up when shown again (Swift's window moves).
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        if !shown {
            self.watch_task = None;
            self.watcher.stop();
            self.was_hidden = true;
            return;
        }
        self.start_watching(cx);
        if std::mem::take(&mut self.was_hidden) {
            self.schedule_reload(true, cx);
        }
    }

    // MARK: - Loading

    /// Reloads after a quiet spell, never with two reads in flight.
    fn schedule_reload(&mut self, immediately: bool, cx: &mut Context<Self>) {
        if self.load_in_flight {
            self.reload_pending = true;
            return;
        }
        self.reload_task = Some(cx.spawn(async move |this, cx| {
            if !immediately {
                cx.background_executor().timer(Duration::from_millis(RELOAD_DELAY_MS)).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.reload_task = None;
                this.load(cx);
            });
        }));
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.load_in_flight {
            self.reload_pending = true;
            return;
        }
        self.load_in_flight = true;
        self.load_generation += 1;
        let generation = self.load_generation;
        let (path, staged) = (soprano_platform::paths::normalize(&self.file), self.staged);
        if !self.has_loaded {
            // A quick first read shows the diff straight away; a slow one says so.
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(LOADING_MESSAGE_DELAY_MS)).await;
                let _ = this.update(cx, |this, cx| {
                    if !this.has_loaded && this.load_in_flight {
                        this.message = Some(LOADING_MESSAGE.into());
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { load_diff(&path, staged) }).await;
            let _ = this.update(cx, |this, cx| this.finish_load(result, generation, cx));
        })
        .detach();
    }

    fn finish_load(&mut self, result: DiffLoadResult, generation: u64, cx: &mut Context<Self>) {
        self.load_in_flight = false;
        if generation != self.load_generation {
            return;
        }
        self.has_loaded = true;
        self.file_exists = result.file_exists;
        self.update_location(result.location, cx);
        match result.content {
            DiffContent::Message(text) => {
                self.document = None;
                self.side_cache.clear();
                self.list = DiffList::default();
                self.message = Some(text);
                self.list_state.reset(0);
            }
            DiffContent::Text(document) => {
                self.message = None;
                let changed = self
                    .document
                    .as_ref()
                    .is_none_or(|current| current.lines != document.lines || current.path != document.path);
                if changed {
                    let keep = self.document.is_some().then(|| self.list_state.logical_scroll_top());
                    self.document = Some(document);
                    self.side_cache.clear();
                    self.rebuild_list();
                    if let Some(top) = keep {
                        self.list_state.scroll_to(top);
                    }
                }
            }
        }
        cx.notify();
        if std::mem::take(&mut self.reload_pending) {
            self.schedule_reload(false, cx);
        }
    }

    fn rebuild_list(&mut self) {
        self.list = self
            .document
            .as_deref()
            .map(|document| DiffList::build(document, self.layout, self.collapsed, &self.expanded))
            .unwrap_or_default();
        self.selection = None;
        self.list_state.reset(self.list.rows.len());
    }

    // MARK: - Watching

    fn update_location(&mut self, location: Option<DiffLocation>, cx: &mut Context<Self>) {
        if location == self.location {
            return;
        }
        self.external_git_directory = location
            .as_ref()
            .and_then(|location| soprano_files::root::external_git_directory(&location.root));
        self.location = location;
        self.watch_task = None;
        self.watcher.stop();
        if self.shown {
            self.start_watching(cx);
        }
    }

    fn start_watching(&mut self, cx: &mut Context<Self>) {
        if self.watch_task.is_some() {
            return;
        }
        let Some(location) = self.location.clone() else { return };
        let external = self.external_git_directory.clone();
        let (sender, receiver) = async_channel::unbounded::<(Vec<PathBuf>, bool)>();
        self.watcher.watch_tree(location.watched_paths(external.as_deref()), move |paths, needs_rescan| {
            let _ = sender.try_send((paths, needs_rescan));
        });
        let started_at = Instant::now();
        let task = cx.spawn(async move |this, cx| {
            let mut skipped_initial_rescan = false;
            while let Ok((paths, needs_rescan)) = receiver.recv().await {
                // `watch_tree` emits one synthetic empty rescan right after registration.
                // Suppress it when we just finished the initial load so opening a diff
                // does not immediately spawn a duplicate `git diff`.
                if !skipped_initial_rescan
                    && paths.is_empty()
                    && needs_rescan
                    && started_at.elapsed() < Duration::from_secs(2)
                {
                    skipped_initial_rescan = true;
                    continue;
                }
                skipped_initial_rescan = true;
                // Only the file itself and git's own state can change its diff.
                let relevant = location.needs_reload(&paths, needs_rescan, external.as_deref());
                if relevant && this.update(cx, |this, cx| this.schedule_reload(false, cx)).is_err() {
                    break;
                }
            }
        });
        self.watch_task = Some(task);
    }

    // MARK: - Selection

    /// Whether an x in the list falls on the old (left) side of a split row.
    fn is_old_side(&self, x: Pixels) -> bool {
        let bounds = self.list_state.viewport_bounds();
        self.layout == DiffListLayout::Split && x < bounds.left() + (bounds.size.width / 2.0).floor()
    }

    /// A press on a line: selects it, or with ⇧ extends the selection to it.
    pub fn begin_selection(&mut self, row: usize, old_side: bool, extending: bool, cx: &mut Context<Self>) {
        let next = match self.selection {
            Some(mut current) if extending => {
                current.head = row;
                current
            }
            _ => DiffSelection { anchor: row, head: row, old_side },
        };
        self.set_selection(Some(next), cx);
    }

    pub fn extend_selection(&mut self, row: usize, cx: &mut Context<Self>) {
        if let Some(mut current) = self.selection
            && row < self.list.rows.len()
        {
            current.head = row;
            self.set_selection(Some(current), cx);
        }
    }

    fn set_selection(&mut self, selection: Option<DiffSelection>, cx: &mut Context<Self>) {
        if selection != self.selection {
            self.selection = selection;
            cx.notify();
        }
    }

    /// The agent whose chat takes comments on this diff's lines; `None` offers none.
    pub fn set_comment_target(&mut self, target: Option<SharedString>, cx: &mut Context<Self>) {
        if self.commenter.set_target(target) {
            cx.notify();
        }
    }

    /// The selected lines as the file has them, one per line.
    pub fn selected_text(&self) -> Option<String> {
        let (selection, document) = (self.selection?, self.document.as_deref()?);
        Some(self.list.text(&selection, document))
    }

    fn copy_lines(&mut self, _: &CopyLines, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text().filter(|text| !text.is_empty()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn select_all_lines(&mut self, _: &SelectAllLines, _: &mut Window, cx: &mut Context<Self>) {
        let old_side = self.selection.is_some_and(|selection| selection.old_side);
        let selection = self.list.select_all(old_side);
        self.set_selection(selection, cx);
    }

    fn clear_selection(&mut self, _: &ClearSelection, _: &mut Window, cx: &mut Context<Self>) {
        self.commenter.withdraw();
        if self.selected_text().is_some_and(|text| !text.is_empty()) {
            self.set_selection(None, cx);
        } else {
            cx.propagate();
        }
    }

    /// Right click: Comment (on the selection when it was clicked, else on the clicked line),
    /// Copy (with a selection), Copy Line (the clicked line, on the clicked side), Copy File
    /// Path.
    fn context_menu(
        &mut self,
        row: Option<usize>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(document) = self.document.as_deref() else { return };
        let mut items = Vec::new();
        let clicked_side = self.is_old_side(position.x);
        if self.commenter.target().is_some()
            && let Some(row) = row.filter(|row| self.list.line(*row, clicked_side, document).is_some())
        {
            let selected = self
                .selection
                .is_some_and(|s| s.rows().contains(&row) && (s.old_side == clicked_side || !self.is_split()));
            let view = cx.weak_entity();
            items.push(MenuItem::new("Comment…").icon(IconName::MessageSquarePlus).on_select(
                move |window, cx| {
                    let view = view.clone();
                    // The menu gives the keyboard back as it closes; the comment box takes it then.
                    window.defer(cx, move |window, cx| {
                        view.update(cx, |this, cx| {
                            if !selected {
                                this.begin_selection(row, clicked_side, false, cx);
                            }
                            open_comment_box(this, position, window, cx);
                        })
                        .ok();
                    });
                },
            ));
        }
        if let Some(text) = self.selected_text().filter(|text| !text.is_empty()) {
            items.push(
                MenuItem::new("Copy")
                    .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))),
            );
        }
        let old_side = self.is_old_side(position.x);
        let line = row.and_then(|row| self.list.line(row, old_side, document)).map(|line| line.text.clone());
        items.push(MenuItem::new("Copy Line").disabled(line.is_none()).on_select(move |_, cx| {
            if let Some(line) = &line {
                cx.write_to_clipboard(ClipboardItem::new_string(line.clone()));
            }
        }));
        let path = self.file.to_string_lossy().into_owned();
        items.push(
            MenuItem::new("Copy File Path")
                .on_select(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(path.clone()))),
        );
        let menu = ContextMenu::new(position, items, window, cx);
        let subscription = cx.subscribe(&menu, |this: &mut Self, _, _: &gpui::DismissEvent, cx| {
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, subscription));
        cx.notify();
    }

    fn is_split(&self) -> bool {
        self.layout == DiffListLayout::Split
    }

    // MARK: - Dragging

    /// The pointer moved with the button down, anywhere in the window: the selection follows
    /// it, and the list scrolls while it is above or below the list.
    fn drag_move(&mut self, event: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.dragging || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        self.drag_point = Some(event.position);
        if let Some(row) = self.row_at(event.position.y) {
            self.extend_selection(row, cx);
        }
        if !self.drag_scrolling && self.edge_distance() != 0.0 {
            self.drag_scrolling = true;
            self.drag_scroll = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(DRAG_SCROLL_INTERVAL).await;
                    let keep = this.update(cx, |this, cx| this.drag_scroll_tick(cx)).unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            }));
        }
    }

    /// How far the drag's pointer is above (negative) or below the list.
    fn edge_distance(&self) -> f32 {
        let Some(point) = self.drag_point else { return 0.0 };
        let viewport = self.list_state.viewport_bounds();
        crate::editor::layout::edge_scroll(point.y.into(), viewport.top().into(), viewport.bottom().into())
    }

    /// One step of scrolling while the drag is past an edge: scrolls by the distance past it
    /// and extends the selection to the row now at that edge. False ends the loop.
    fn drag_scroll_tick(&mut self, cx: &mut Context<Self>) -> bool {
        let distance = self.edge_distance();
        if !self.dragging || distance == 0.0 {
            self.drag_scrolling = false;
            return false;
        }
        self.list_state.scroll_by(px(distance));
        let viewport = self.list_state.viewport_bounds();
        let edge = if distance < 0.0 { viewport.top() + px(1.0) } else { viewport.bottom() - px(1.0) };
        if let Some(row) = self.row_at(edge) {
            self.extend_selection(row, cx);
        }
        cx.notify();
        true
    }

    /// The button came up at `pointer`: a selection it made can be commented on there.
    fn drag_end(&mut self, pointer: Point<Pixels>, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.dragging) && self.lines_to_comment(cx).is_some() {
            self.commenter.offer(pointer, cx.soprano_theme());
            cx.notify();
        }
        self.drag_point = None;
        self.drag_scrolling = false;
        self.drag_scroll = None;
    }

    // MARK: - Navigation

    /// The list row at window y, from what the list laid out last.
    fn row_at(&self, y: Pixels) -> Option<usize> {
        let top = self.list_state.logical_scroll_top().item_ix;
        (top..self.list.rows.len())
            .map_while(|ix| self.list_state.bounds_for_item(ix).map(|bounds| (ix, bounds)))
            .find(|(_, bounds)| bounds.top() <= y && y < bounds.bottom())
            .map(|(ix, _)| ix)
    }

    /// The list row a third of the way down the visible area, where change navigation reads
    /// from and puts its target.
    fn anchor_row(&self) -> usize {
        let viewport = self.list_state.viewport_bounds();
        let y = viewport.top() + viewport.size.height / 3.0;
        self.row_at(y).unwrap_or_else(|| {
            if self.list_state.logical_scroll_top().item_ix > 0 { self.list.rows.len() } else { 0 }
        })
    }

    /// Moves to the next or previous change relative to the row a third of the way down.
    pub fn navigate(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.document.is_none() || self.list.change_rows.is_empty() {
            return;
        }
        let anchor = self.anchor_row();
        let target = if forward { self.list.next_change(anchor) } else { self.list.previous_change(anchor) };
        let Some(target) = target else { return };
        self.scroll_to_row(target, self.list_state.viewport_bounds().size.height / 3.0);
        cx.notify();
    }

    /// A row's height: as drawn when the list laid it out, else as the row computes it
    /// (wrapped lines by their columns). The file header is drawn above the list.
    fn row_height(&self, row: usize) -> Pixels {
        if let Some(bounds) = self.list_state.bounds_for_item(row) {
            return bounds.size.height;
        }
        let designed = match (self.list.rows.get(row), self.document.as_deref()) {
            (Some(DiffListRow::Header) | None, _) => 0.0,
            (Some(_), Some(document)) if self.wrap => {
                let row_width = f32::from(self.list_state.viewport_bounds().size.width) / self.zoom;
                let width = code_width(row_width, self.layout, self.number_width);
                self.list.wrapped_height(row, document, width, self.column_width)
            }
            (Some(other), _) => other.height(),
        };
        px(designed * self.zoom)
    }

    /// The scroll that puts `row`'s top `above` below the top of the list.
    fn offset_for_row(&self, row: usize, above: Pixels) -> ListOffset {
        let mut remaining = above;
        let mut ix = row;
        while ix > 0 && remaining > px(0.0) {
            ix -= 1;
            let height = self.row_height(ix);
            if height >= remaining {
                return ListOffset { item_ix: ix, offset_in_item: height - remaining };
            }
            remaining -= height;
        }
        ListOffset { item_ix: ix, offset_in_item: px(0.0) }
    }

    /// Scrolls so `row` sits `above` below the top of the list (Swift: `rect(ofRow:).minY -
    /// height / 3`).
    fn scroll_to_row(&self, row: usize, above: Pixels) {
        self.list_state.scroll_to(self.offset_for_row(row, above));
    }

    fn next_change(&mut self, _: &NextChange, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(true, cx);
    }

    fn previous_change(&mut self, _: &PreviousChange, _: &mut Window, cx: &mut Context<Self>) {
        self.navigate(false, cx);
    }

    /// Runs `change` and scrolls back to the file line that was at the top.
    fn preserving_top_line(&mut self, change: impl FnOnce(&mut Self)) {
        let top = self.list_state.logical_scroll_top().item_ix;
        let line = self.document.as_deref().and_then(|document| {
            (top..self.list.rows.len()).find_map(|row| self.list.anchor_line(row, document))
        });
        change(self);
        if let (Some(line), Some(document)) = (line, self.document.as_deref())
            && let Some(row) = self.list.row_for_line(line, document)
        {
            self.list_state.scroll_to(ListOffset { item_ix: row, offset_in_item: px(0.0) });
        }
    }

    /// Stacked ↔ split; the choice is remembered for new diff views.
    pub fn set_layout(&mut self, layout: DiffListLayout, cx: &mut Context<Self>) {
        if layout == self.layout {
            return;
        }
        self.layout = layout;
        self.state.set(SIDE_BY_SIDE_STATE_KEY, &(layout == DiffListLayout::Split));
        self.text_offset = 0.0;
        self.preserving_top_line(Self::rebuild_list);
        cx.notify();
    }

    pub fn toggle_layout(&mut self, cx: &mut Context<Self>) {
        let next = if self.layout == DiffListLayout::Unified {
            DiffListLayout::Split
        } else {
            DiffListLayout::Unified
        };
        self.set_layout(next, cx);
    }

    /// Whether this view wraps long lines.
    pub fn wraps_lines(&self) -> bool {
        self.wrap
    }

    /// Wrapping on or off for this view; new views start with the last choice.
    pub fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        WRAPS_LINES.store(self.wrap, Ordering::Relaxed);
        self.text_offset = 0.0;
        self.preserving_top_line(|this| this.list_state.remeasure());
        cx.notify();
    }

    fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        self.rebuild_list();
        self.list_state.scroll_to(ListOffset::default());
        cx.notify();
    }

    fn expand(&mut self, fold: &DiffFold, cx: &mut Context<Self>) {
        let top = self.list_state.logical_scroll_top();
        self.expanded.insert(fold.id);
        self.rebuild_list();
        // The first shown line takes the strip's place on screen.
        self.list_state.scroll_to(top);
        cx.notify();
    }

    fn copy_path(&mut self, cx: &mut Context<Self>) {
        if let Some(document) = self.document.as_deref() {
            cx.write_to_clipboard(ClipboardItem::new_string(document.path.clone()));
        }
        self.path_copied = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1500)).await;
            let _ = this.update(cx, |this, cx| {
                this.path_copied = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    // MARK: - Horizontal text scroll (no wrap)

    /// A scroll over the list. A trackpad gesture keeps the axis it started on; a sideways
    /// one scrolls the code text (when lines don't wrap) and never the list. True when the
    /// event is taken here (the list must not scroll).
    pub fn scroll_gesture(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) -> bool {
        if event.touch_phase == TouchPhase::Started {
            self.gesture_horizontal = None;
        }
        let delta = event.delta.pixel_delta(px(LINE_HEIGHT));
        let precise = matches!(event.delta, ScrollDelta::Pixels(_));
        let sideways = delta.x.abs() > delta.y.abs();
        let horizontal = match self.gesture_horizontal {
            Some(locked) if precise => locked,
            _ if delta.x == px(0.0) && delta.y == px(0.0) => return false,
            _ => {
                if precise {
                    self.gesture_horizontal = Some(sideways);
                }
                sideways
            }
        };
        if horizontal {
            self.scroll_text(delta.x, cx);
        }
        horizontal
    }

    fn scroll_text(&mut self, dx: Pixels, cx: &mut Context<Self>) {
        if self.wrap {
            return;
        }
        let Some(document) = self.document.as_deref() else { return };
        let row_width = f32::from(self.list_state.viewport_bounds().size.width) / self.zoom;
        let limit = ((document.max_columns + 1) as f32 * self.column_width
            - code_width(row_width, self.layout, self.number_width))
        .ceil()
        .max(0.0);
        let next = (self.text_offset - f32::from(dx) / self.zoom).clamp(0.0, limit);
        if next != self.text_offset {
            self.text_offset = next;
            cx.notify();
        }
    }

    // MARK: - Rows

    /// What a layout row draws on one side; `None` for a filler. Cached per `(line_index, old_side)`.
    fn cached_side(
        cache: &mut HashMap<(usize, bool), DiffSide>,
        document: &DiffDocument,
        row: &soprano_git::changes::GitDiffRow,
        old_side: bool,
    ) -> Option<DiffSide> {
        let index = row.line_index?;
        if row.kind == GitDiffRowKind::Filler {
            return None;
        }
        if let Some(cached) = cache.get(&(index, old_side)) {
            return Some(cached.clone());
        }
        let side = document.side(row, old_side)?;
        cache.insert((index, old_side), side.clone());
        Some(side)
    }

    fn render_row(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let (Some(document), Some(row)) = (self.document.as_deref(), self.list.rows.get(index)) else {
            return div().into_any_element();
        };
        let layout =
            DiffRowLayout { number_width: self.number_width, wrap: self.wrap, text_offset: self.text_offset };
        let selected = self.selection.filter(|selection| selection.rows().contains(&index));
        let element = match row {
            DiffListRow::Header => return div().into_any_element(),
            DiffListRow::End => return div().h(cx.soprano_theme().z(END_HEIGHT)).into_any_element(),
            DiffListRow::Fold(fold) => {
                let fold_clone = fold.clone();
                return DiffFoldRow::new(("diff-fold", index), fold.clone(), self.number_width)
                    .on_expand(cx.listener(move |this, _, _, cx| this.expand(&fold_clone, cx)))
                    .into_any_element();
            }
            DiffListRow::Line(ix) => {
                let layout_row = &document.unified.rows[*ix];
                let Some(side) = Self::cached_side(
                    &mut self.side_cache,
                    document,
                    layout_row,
                    layout_row.kind == GitDiffRowKind::Removed,
                ) else {
                    return div().into_any_element();
                };
                DiffLineRow::new(("diff-line", index), side, layout)
                    .selected(selected.is_some())
                    .into_any_element()
            }
            DiffListRow::Pair(ix) => DiffSplitRow::new(
                ("diff-pair", index),
                Self::cached_side(&mut self.side_cache, document, &document.old.rows[*ix], true),
                Self::cached_side(&mut self.side_cache, document, &document.new.rows[*ix], false),
                layout,
            )
            .selected_side(selected.map(|selection| selection.old_side))
            .into_any_element(),
        };
        div()
            .id(("diff-row", index))
            .w_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.emit(DiffEvent::FocusRequested);
                    this.focus.focus(window, cx);
                    this.dragging = true;
                    let old_side = this.is_old_side(event.position.x);
                    this.begin_selection(index, old_side, event.modifiers.shift, cx);
                }),
            )
            .child(element)
            .into_any_element()
    }

    fn render_subheader(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme().clone();
        let z = |value: f32| theme.z(value);
        let has_changes = !self.list.change_rows.is_empty();
        let wrap = self.wrap;
        let wrap_label = if wrap { "Disable line wrapping" } else { "Enable line wrapping" };
        let file = self.file.clone();
        div()
            .flex_shrink_0()
            .mt(z(8.0))
            .ml(z(16.0))
            .mr(z(12.0))
            .h(z(SUBHEADER_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap(z(2.0))
            .child(
                div()
                    .h(z(24.0))
                    .px(z(8.0))
                    .flex()
                    .items_center()
                    .rounded(z(8.0))
                    .bg(theme.raised)
                    .when(!theme.is_dark(), |pill| pill.border_1().border_color(theme.border.opacity(0.7)))
                    .text_size(z(size::SMALL))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .child(scope_title(self.staged)),
            )
            .child(div().flex_1())
            .when_some(self.document.as_deref(), |row, document| {
                row.child(div().mr(z(6.0)).child(DiffStat::new(document.additions, document.deletions, 10.0)))
            })
            .child(toolbar_button(
                "diff-previous",
                IconName::ChevronUp,
                "Previous Change (⇧F7)",
                has_changes,
                cx.listener(|this, _, _, cx| this.navigate(false, cx)),
            ))
            .child(toolbar_button(
                "diff-next",
                IconName::ChevronDown,
                "Next Change (F7)",
                has_changes,
                cx.listener(|this, _, _, cx| this.navigate(true, cx)),
            ))
            .child(
                div()
                    .ml(z(4.0))
                    .mr(z(4.0))
                    .p(z(2.0))
                    .rounded(z(8.0))
                    .bg(theme.foreground.opacity(if theme.is_dark() { 0.06 } else { 0.05 }))
                    .flex()
                    .flex_row()
                    .child(
                        IconButton::new("diff-stacked", IconName::Rows2)
                            .icon_size(13.0)
                            .selected(self.layout == DiffListLayout::Unified)
                            .tooltip("Stacked diff view")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_layout(DiffListLayout::Unified, cx)),
                            ),
                    )
                    .child(
                        IconButton::new("diff-split", IconName::Columns2)
                            .icon_size(13.0)
                            .selected(self.layout == DiffListLayout::Split)
                            .tooltip("Split diff view")
                            .on_click(
                                cx.listener(|this, _, _, cx| this.set_layout(DiffListLayout::Split, cx)),
                            ),
                    ),
            )
            .child(
                IconButton::new("diff-wrap", IconName::TextWrap)
                    .icon_size(14.0)
                    .selected(wrap)
                    .tooltip(wrap_label)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_wrap(cx))),
            )
            .child(toolbar_button(
                "diff-open-file",
                IconName::FileText,
                "Open File",
                self.file_exists,
                cx.listener(move |_, _, _, cx| cx.emit(DiffEvent::OpenFile(file.clone()))),
            ))
    }

    fn render_file_header(&self, document: &DiffDocument, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme().clone();
        let colors = SurfaceColors::of(cx);
        let z = |value: f32| theme.z(value);
        let (glyph, tint) = match document.change {
            FileChange::Added => (IconName::SquarePlus, colors.diff_add_foreground),
            FileChange::Deleted => (IconName::SquareMinus, colors.diff_delete_foreground),
            FileChange::Modified => (IconName::SquareDot, mix(colors.info, colors.muted, 0.5)),
        };
        let (folder, name) = match document.path.rfind('/') {
            Some(slash) => (document.path[..=slash].to_string(), document.path[slash + 1..].to_string()),
            None => (String::new(), document.path.clone()),
        };
        let scrolled = self.list_state.logical_scroll_top() != ListOffset::default();
        div()
            .id("diff-file-header")
            .flex_shrink_0()
            .w_full()
            .h(z(HEADER_HEIGHT))
            .pl(z(8.0))
            .pr(z(14.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(z(6.0))
            .bg(theme.background)
            .when(scrolled, |header| header.border_b_1().border_color(theme.border))
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                if event.click_count() == 1 {
                    this.toggle_collapsed(cx);
                }
            }))
            .child(
                IconButton::new(
                    "diff-collapse",
                    if self.collapsed { IconName::ChevronRight } else { IconName::ChevronDown },
                )
                .icon_size(11.0)
                .tooltip(if self.collapsed { "Expand diff" } else { "Collapse diff" })
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_collapsed(cx);
                })),
            )
            .child(icon(glyph).size(12.0 * theme.zoom()).color(tint))
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .flex()
                    .flex_row()
                    .items_center()
                    .text_size(z(size::ROW))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child(div().text_color(colors.muted).child(folder))
                    .child(div().text_color(colors.foreground).child(name))
                    .when(self.staged, |title| {
                        title.child(
                            div()
                                .text_size(z(size::SMALL))
                                .font_weight(gpui::FontWeight::NORMAL)
                                .text_color(colors.muted)
                                .child("\u{a0}\u{a0}Staged"),
                        )
                    }),
            )
            .child(
                IconButton::new(
                    "diff-copy-path",
                    if self.path_copied.is_some() { IconName::Check } else { IconName::Copy },
                )
                .icon_size(10.0)
                .tooltip("Copy path")
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.copy_path(cx);
                })),
            )
            .child(div().flex_1())
            .child(DiffStat::new(document.additions, document.deletions, size::SMALL).mute_zero(true))
    }
}

impl DiffView {
    /// Follows a drag selection's pointer anywhere in the window (also past the list's
    /// edges), until the button comes up.
    fn drag_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.on_mouse_event({
                    let entity = entity.clone();
                    move |event: &gpui::MouseMoveEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble {
                            entity.update(cx, |this, cx| this.drag_move(event, cx));
                        }
                    }
                });
                window.on_mouse_event({
                    let entity = entity.clone();
                    move |event: &gpui::MouseUpEvent, phase, _, cx| {
                        if phase == gpui::DispatchPhase::Bubble && event.button == MouseButton::Left {
                            entity.update(cx, |this, cx| this.drag_end(event.position, cx));
                        }
                    }
                });
                // Before the list sees a scroll: a sideways gesture stays sideways.
                window.on_mouse_event(move |event: &ScrollEvent, phase, _, cx| {
                    if phase != gpui::DispatchPhase::Capture {
                        return;
                    }
                    let over = entity.read(cx).list_state.viewport_bounds().contains(&event.position);
                    if over && entity.update(cx, |this, cx| this.scroll_gesture(event, cx)) {
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .size_0()
    }
}

/// `a` mixed toward `b` by `t`, in RGB.
fn mix(a: gpui::Hsla, b: gpui::Hsla, t: f32) -> gpui::Hsla {
    let (a, b) = (a.to_rgb(), b.to_rgb());
    gpui::Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme().clone();
        if let Some(document) = self.document.as_deref() {
            self.number_width = crate::rich::diff::number_width(document.max_line, window);
            self.column_width = digit_width(DIFF_FONT_SIZE, window);
            self.zoom = theme.zoom();
        }
        let background = theme.background;
        let body: AnyElement = match self.document.as_deref() {
            Some(document) => {
                let header = self.render_file_header(document, cx).into_any_element();
                let rows = list(self.list_state.clone(), cx.processor(Self::render_row)).size_full();
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(
                        div()
                            .id("diff-list")
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            // Anywhere in the list (lines, folds, the space below): the menu.
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                    let row = this.row_at(event.position.y);
                                    this.context_menu(row, event.position, window, cx);
                                }),
                            )
                            .relative()
                            .child(rows)
                            .child(self.drag_tracker(cx)),
                    )
                    .into_any_element()
            }
            None => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .when_some(self.message.clone(), |area, text| {
                    area.child(SurfaceMessage::new(SharedString::from(text)))
                })
                .into_any_element(),
        };
        div()
            .id("soprano-diff")
            .key_context(DIFF_CONTEXT)
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(background)
            .on_action(cx.listener(Self::next_change))
            .on_action(cx.listener(Self::previous_change))
            .on_action(cx.listener(Self::copy_lines))
            .on_action(cx.listener(Self::select_all_lines))
            .on_action(cx.listener(Self::clear_selection))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(DiffEvent::FocusRequested)))
            .on_scroll(cx.listener(|this, _: &ScrollEvent, _, cx| {
                if this.commenter.withdraw() {
                    cx.notify();
                }
            }))
            .child(self.render_subheader(cx))
            .child(div().h(theme.z(8.0)).flex_shrink_0())
            .child(body)
            .when_some(self.menu.as_ref().map(|(menu, _)| menu.clone()), |root, menu| root.child(menu))
            .children(render_commenter(self, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use soprano_ui::menu::MenuItem;

    fn setup(cx: &mut TestAppContext) {
        // Real file watchers wake tasks from outside the test scheduler.
        cx.executor().allow_parking();
        cx.update(|cx| {
            soprano_ui::init_for_tests(cx);
            cx.bind_keys(key_bindings(cx));
        });
    }

    fn git(root: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(root)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn staged_and_working_diffs_have_their_own_scope_titles() {
        assert_eq!(scope_title(true), "Staged changes");
        assert_eq!(scope_title(false), "Changes");
    }

    #[gpui::test]
    async fn a_file_outside_any_repository_says_so(cx: &mut TestAppContext) {
        setup(cx);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("loose.txt");
        std::fs::write(&path, "x\n").unwrap();
        let state = StateStore::in_memory();
        let (view, cx) =
            cx.add_window_view(|window, cx| DiffView::new(path.clone(), false, state.clone(), window, cx));
        cx.run_until_parked();
        let message = view.read_with(cx, |view, _| view.message().map(str::to_string));
        assert!(matches!(
            message.as_deref(),
            Some("This file is not in a Git repository.") | Some("Git is not installed.")
        ));
        assert!(view.read_with(cx, |view, _| view.document().is_none()));
    }

    #[gpui::test]
    async fn the_layout_choice_is_remembered_for_new_diff_views(cx: &mut TestAppContext) {
        setup(cx);
        if soprano_git::reader::executable().is_none() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        let path = root.path().join("a.txt");
        let original: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &original).unwrap();
        git(root.path(), &["add", "."]);
        git(root.path(), &["commit", "-q", "-m", "one"]);
        std::fs::write(&path, original.replace("line 3\n", "line three\n").replace("line 25\n", "")).unwrap();

        let state = StateStore::in_memory();
        let (view, cx) =
            cx.add_window_view(|window, cx| DiffView::new(path.clone(), false, state.clone(), window, cx));
        cx.run_until_parked();
        let (additions, deletions) = view
            .read_with(cx, |view, _| view.document().map(|d| (d.additions, d.deletions)).unwrap_or_default());
        assert_eq!((additions, deletions), (1, 2));
        assert_eq!(view.read_with(cx, |view, _| view.list().change_rows.len()), 2);
        assert_eq!(view.read_with(cx, |view, _| view.layout()), DiffListLayout::Unified);

        view.update(cx, |view, cx| view.toggle_layout(cx));
        assert_eq!(state.get::<bool>(SIDE_BY_SIDE_STATE_KEY), Some(true));
        let second_state = state.clone();
        let (second, cx) = cx.add_window_view(|window, cx| {
            DiffView::new(path.clone(), false, second_state.clone(), window, cx)
        });
        assert_eq!(second.read_with(cx, |view, _| view.layout()), DiffListLayout::Split);

        // Selecting the changed line and copying it gives the file's text.
        cx.run_until_parked();
        let row = second.read_with(cx, |view, _| view.list().change_rows[0]);
        second.update(cx, |view, cx| view.begin_selection(row, false, false, cx));
        assert_eq!(second.read_with(cx, |view, _| view.selected_text()), Some("line three".to_string()));
        second.update(cx, |view, cx| view.begin_selection(row, true, false, cx));
        assert_eq!(second.read_with(cx, |view, _| view.selected_text()), Some("line 3".to_string()));
    }

    #[gpui::test]
    async fn a_drag_selection_past_the_bottom_keeps_scrolling_the_list(cx: &mut TestAppContext) {
        setup(cx);
        if soprano_git::reader::executable().is_none() {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        let path = root.path().join("a.txt");
        let original: String = (1..=400).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &original).unwrap();
        git(root.path(), &["add", "."]);
        git(root.path(), &["commit", "-q", "-m", "one"]);
        // Every line changed: one long run of rows, nothing folded.
        std::fs::write(&path, original.replace("line", "row")).unwrap();
        let state = StateStore::in_memory();
        let (view, cx) =
            cx.add_window_view(|window, cx| DiffView::new(path.clone(), false, state.clone(), window, cx));
        cx.run_until_parked();
        let (viewport, first_row) = view.read_with(cx, |view, _| {
            let first = view.list.rows.iter().position(DiffListRow::is_line).expect("line rows");
            (view.list_state.viewport_bounds(), first)
        });
        let row_bounds =
            view.read_with(cx, |view, _| view.list_state.bounds_for_item(first_row)).expect("drawn");
        let start = gpui::point(row_bounds.left() + px(40.0), row_bounds.center().y);
        cx.simulate_mouse_down(start, MouseButton::Left, Default::default());
        let below = gpui::point(start.x, viewport.bottom() + px(60.0));
        cx.simulate_mouse_move(below, MouseButton::Left, Default::default());
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        let (top, selection) =
            view.read_with(cx, |view, _| (view.list_state.logical_scroll_top().item_ix, view.selection));
        assert!(top > 0, "the list scrolled");
        let selection = selection.expect("a selection");
        assert_eq!(selection.anchor, first_row);
        assert!(selection.head > first_row + 10, "the selection followed: {selection:?}");
        cx.simulate_mouse_up(below, MouseButton::Left, Default::default());
        let after = view.read_with(cx, |view, _| view.list_state.logical_scroll_top());
        cx.executor().advance_clock(Duration::from_millis(600));
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |view, _| view.list_state.logical_scroll_top()), after);
    }

    fn repository_with_changes(lines: usize) -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        git(root.path(), &["init", "-q"]);
        let path = root.path().join("a.txt");
        let original: String = (1..=lines).map(|n| format!("line {n}\n")).collect();
        std::fs::write(&path, &original).unwrap();
        git(root.path(), &["add", "."]);
        git(root.path(), &["commit", "-q", "-m", "one"]);
        std::fs::write(&path, original.replace("line 5\n", "five\n").replace("line 90\n", "ninety\n"))
            .unwrap();
        (root, path)
    }

    /// The diff in a window whose root lets text fields work.
    fn open_in_root(path: &Path, cx: &mut TestAppContext) -> (Entity<DiffView>, gpui::VisualTestContext) {
        let slot: std::rc::Rc<std::cell::RefCell<Option<Entity<DiffView>>>> = Default::default();
        let (stash, path) = (slot.clone(), path.to_path_buf());
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let view = cx.new(|cx| DiffView::new(path, false, StateStore::in_memory(), window, cx));
            *stash.borrow_mut() = Some(view.clone());
            gpui_component::Root::new(view, window, cx)
        });
        cx.run_until_parked();
        let view = slot.borrow().clone().expect("the diff");
        (view, cx.clone())
    }

    #[gpui::test]
    async fn selected_lines_take_a_comment_for_the_chat(cx: &mut TestAppContext) {
        setup(cx);
        if soprano_git::reader::executable().is_none() {
            return;
        }
        let (_root, path) = repository_with_changes(120);
        let (view, mut cx) = open_in_root(&path, cx);
        let cx = &mut cx;
        let events: std::rc::Rc<std::cell::RefCell<Vec<DiffEvent>>> = Default::default();
        let seen = events.clone();
        cx.update(|_, cx| {
            cx.subscribe(&view, move |_, event: &DiffEvent, _| seen.borrow_mut().push(event.clone())).detach()
        });
        let row = view.read_with(cx, |view, _| view.list.change_rows[0]);
        let select = |cx: &mut gpui::VisualTestContext| {
            let bounds = |row: usize, cx: &mut gpui::VisualTestContext| {
                view.read_with(cx, |view, _| view.list_state.bounds_for_item(row)).expect("drawn")
            };
            let (first, second) = (bounds(row, cx).center(), bounds(row + 1, cx).center());
            cx.simulate_mouse_down(first, MouseButton::Left, Default::default());
            cx.simulate_mouse_move(second, MouseButton::Left, Default::default());
            cx.simulate_mouse_up(second, MouseButton::Left, Default::default());
            cx.run_until_parked();
        };
        // Without a chat nothing is offered.
        select(cx);
        assert!(cx.debug_bounds("line-comment-offer").is_none());

        view.update(cx, |view, cx| view.set_comment_target(Some("Codex".into()), cx));
        select(cx);
        let pill = cx.debug_bounds("line-comment-offer").expect("the pill");
        cx.simulate_click(pill.center(), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("line-comment-box").is_some());
        cx.simulate_input("Spell it out");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let comments: Vec<LineComment> = events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                DiffEvent::CommentAdded(comment) => Some(comment.clone()),
                _ => None,
            })
            .collect();
        let expected = LineComment {
            path: path.clone(),
            lines: 5..=5,
            before_change: false,
            code: "-line 5\n+five".into(),
            is_diff: true,
            comment: "Spell it out".into(),
        };
        assert_eq!(comments, [expected]);
        assert!(cx.debug_bounds("line-comment-box").is_none());
        view.read_with(cx, |view, _| assert!(view.selection.is_none()));

        // Escape drops the comment and leaves the selection.
        select(cx);
        let pill = cx.debug_bounds("line-comment-offer").expect("the pill");
        cx.simulate_click(pill.center(), Default::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("line-comment-box").is_none());
        view.read_with(cx, |view, _| assert!(view.selection.is_some()));
        // The removed line alone counts in the version before the change.
        view.update(cx, |view, cx| {
            view.begin_selection(row, false, false, cx);
            let lines = view.lines_to_comment(cx).expect("a line");
            assert!(lines.before_change);
            assert_eq!((lines.lines, lines.code.as_str()), (5..=5, "-line 5"));
        });
    }

    /// The menu's "Comment…" is about the clicked line unless the click was on the selection.
    #[gpui::test]
    async fn the_menus_comment_opens_the_box_for_the_clicked_line(cx: &mut TestAppContext) {
        setup(cx);
        if soprano_git::reader::executable().is_none() {
            return;
        }
        let (_root, path) = repository_with_changes(120);
        let (view, mut cx) = open_in_root(&path, cx);
        let cx = &mut cx;
        view.update(cx, |view, cx| view.set_comment_target(Some("Codex".into()), cx));
        let row = view.read_with(cx, |view, _| view.list.change_rows[0]);
        view.update_in(cx, |view, window, cx| {
            view.context_menu(Some(row), gpui::point(px(50.0), px(50.0)), window, cx)
        });
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("line-comment-box").is_some());
        view.read_with(cx, |view, _| {
            assert_eq!(view.selection.map(|s| (s.anchor, s.head)), Some((row, row)))
        });
        // The box has the keyboard, not the diff the menu took it from.
        cx.simulate_input("Hm");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("line-comment-box").is_none());
    }

    #[gpui::test]
    async fn wrapping_is_per_view_and_folds_and_blank_space_offer_the_menu(cx: &mut TestAppContext) {
        setup(cx);
        if soprano_git::reader::executable().is_none() {
            return;
        }
        let (_root, path) = repository_with_changes(120);
        let state = StateStore::in_memory();
        let (first, cx) =
            cx.add_window_view(|window, cx| DiffView::new(path.clone(), false, state.clone(), window, cx));
        cx.run_until_parked();
        let (second, cx) =
            cx.add_window_view(|window, cx| DiffView::new(path.clone(), false, state.clone(), window, cx));
        cx.run_until_parked();
        let before = second.read_with(cx, |view, _| view.wraps_lines());
        first.update(cx, |view, cx| view.toggle_wrap(cx));
        assert_eq!(first.read_with(cx, |view, _| view.wraps_lines()), !before);
        assert_eq!(second.read_with(cx, |view, _| view.wraps_lines()), before, "another tab keeps its own");
        first.update(cx, |view, cx| view.toggle_wrap(cx));

        // A right click on a fold or below the rows: Copy Line is off, Copy File Path is there.
        second.update_in(cx, |view, window, cx| {
            view.context_menu(None, gpui::point(px(10.0), px(10.0)), window, cx)
        });
        let labels = second.read_with(cx, |view, cx| {
            let (menu, _) = view.menu.as_ref().expect("a menu");
            menu.read(cx)
                .items()
                .iter()
                .map(|item| match item {
                    MenuItem::Action { label, disabled, .. } => (label.to_string(), *disabled),
                    _ => (String::new(), true),
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(labels, [("Copy Line".to_string(), true), ("Copy File Path".to_string(), false)]);
    }

    #[gpui::test]
    async fn a_sideways_swipe_never_scrolls_the_list_and_change_navigation_lands_on_the_change(
        cx: &mut TestAppContext,
    ) {
        setup(cx);
        if soprano_git::reader::executable().is_none() {
            return;
        }
        let (_root, path) = repository_with_changes(200);
        let state = StateStore::in_memory();
        let (view, cx) =
            cx.add_window_view(|window, cx| DiffView::new(path.clone(), false, state.clone(), window, cx));
        cx.run_until_parked();
        let swipe = |phase: TouchPhase, x: f32, y: f32| ScrollEvent {
            position: gpui::point(px(100.0), px(100.0)),
            delta: ScrollDelta::Pixels(gpui::point(px(x), px(y))),
            modifiers: Default::default(),
            touch_phase: phase,
            source: Default::default(),
        };
        view.update(cx, |view, cx| {
            assert!(view.scroll_gesture(&swipe(TouchPhase::Started, -12.0, 1.0), cx));
            // The gesture drifts vertically: still sideways, still not the list's.
            assert!(view.scroll_gesture(&swipe(TouchPhase::Moved, -2.0, 9.0), cx));
            // A new vertical gesture goes to the list.
            assert!(!view.scroll_gesture(&swipe(TouchPhase::Started, 0.0, 10.0), cx));
        });

        // F7 puts the second change a third of the way down (a short window, so it scrolls).
        cx.simulate_resize(gpui::size(px(900.0), px(260.0)));
        cx.run_until_parked();
        view.update(cx, |view, cx| view.navigate(true, cx));
        cx.run_until_parked();
        view.update(cx, |view, cx| view.navigate(true, cx));
        cx.run_until_parked();
        view.update(cx, |view, _| {
            let target = view.list.change_rows[1];
            let viewport = view.list_state.viewport_bounds();
            let bounds = view.list_state.bounds_for_item(target).expect("the change is on screen");
            let third = viewport.top() + viewport.size.height / 3.0;
            assert!((bounds.top() - third).abs() <= px(1.0), "{:?} vs {third:?}", bounds.top());
        });
    }

    #[test]
    fn mixing_halves_two_colors() {
        let black = gpui::black();
        let white = gpui::white();
        let mid = mix(black, white, 0.5).to_rgb();
        assert!((mid.r - 0.5).abs() < 0.01);
    }
}
