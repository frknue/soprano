//! Comments on lines of a file or its diff, for a chat's agent: select lines, "Comment", say
//! what about them. The host names the chat they go to ([`LineCommenter::set_target`]) and
//! puts each [`LineComment`] in its composer.

use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::Duration;

use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, IntoElement, ParentElement,
    Pixels, Point, Render, SharedString, Styled, Subscription, Task, Window, div, prelude::*,
};
use gpui_component::Sizable as _;
use gpui_component::input::{Enter, Escape, Textarea, TextareaState};
use soprano_ui::button::{Button, ButtonSize};
use soprano_ui::fonts::{UI_FONT_FAMILY, size};
use soprano_ui::{ActiveSopranoTheme, IconName, SopranoTheme, beside_pointer, floating, floating_pill, icon};

/// How long the pill says that a comment was added.
const ADDED_NOTICE: Duration = Duration::from_millis(1_600);

/// Lines of a file, and what the person says about them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineComment {
    /// The file, as the view that made the comment knows it (absolute).
    pub path: PathBuf,
    /// The first and last line's numbers, from 1.
    pub lines: RangeInclusive<usize>,
    /// The numbers count lines of the version before the change (only removed lines are
    /// selected).
    pub before_change: bool,
    /// The lines; in a diff each starts with `+`, `-` or a space.
    pub code: String,
    pub is_diff: bool,
    /// May be empty: the lines alone then go to the chat.
    pub comment: String,
}

impl LineComment {
    /// "main.rs:12" or "main.rs:12–14".
    pub fn title(&self) -> String {
        let name = self
            .path
            .file_name()
            .map_or_else(|| self.path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
        format!("{name}:{}", lines_label(&self.lines))
    }
}

/// "12", or "12–14" for more than one line.
pub fn lines_label(lines: &RangeInclusive<usize>) -> String {
    let (first, last) = (lines.start(), lines.end());
    if first == last { first.to_string() } else { format!("{first}–{last}") }
}

/// What the comment box tells the view that opened it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommentBoxEvent {
    Submitted(String),
    Cancelled,
}

/// The card a comment is written in: Return adds it, ⇧Return starts a line, Escape drops it.
pub struct CommentBox {
    position: Point<Pixels>,
    title: SharedString,
    target: SharedString,
    editor: Entity<TextareaState>,
}

impl EventEmitter<CommentBoxEvent> for CommentBox {}

impl Focusable for CommentBox {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl CommentBox {
    fn new(
        position: Point<Pixels>,
        title: String,
        target: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx
            .new(|cx| TextareaState::new(window, cx).auto_grow(2, 8).placeholder("What should change here?"));
        editor.update(cx, |editor, cx| editor.focus(window, cx));
        Self { position, title: title.into(), target, editor }
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().trim().to_owned();
        cx.emit(CommentBoxEvent::Submitted(text));
    }

    fn on_enter(&mut self, action: &Enter, _: &mut Window, cx: &mut Context<Self>) {
        if !action.shift {
            cx.stop_propagation();
            self.submit(cx);
        }
    }

    fn on_escape(&mut self, _: &Escape, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        cx.emit(CommentBoxEvent::Cancelled);
    }
}

impl Render for CommentBox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        let card = div()
            .id("line-comment-box")
            .debug_selector(|| "line-comment-box".into())
            .occlude()
            .w(t.z(360.0))
            .rounded(t.z(10.0))
            .border_1()
            .border_color(t.border)
            .bg(t.popover)
            .shadow_lg()
            .flex()
            .flex_col()
            .font_family(UI_FONT_FAMILY)
            .capture_action(cx.listener(Self::on_enter))
            .capture_action(cx.listener(Self::on_escape))
            .child(
                div()
                    .px(t.z(12.0))
                    .pt(t.z(10.0))
                    .flex()
                    .items_center()
                    .gap(t.z(6.0))
                    .text_size(t.z(size::SMALL))
                    .text_color(t.muted)
                    .child(icon(IconName::MessageSquarePlus).size(13.0).color(t.muted))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child(self.title.clone()),
                    ),
            )
            .child(
                div().px(t.z(8.0)).pt(t.z(6.0)).text_size(t.z(size::ROW)).text_color(t.foreground).child(
                    Textarea::new(&self.editor)
                        .xsmall()
                        .appearance(false)
                        .bordered(false)
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.z(size::ROW))
                        .line_height(t.z(20.0)),
                ),
            )
            .child(
                div()
                    .px(t.z(10.0))
                    .py(t.z(10.0))
                    .flex()
                    .justify_end()
                    .gap(t.z(6.0))
                    .child(
                        Button::new("line-comment-cancel", "Cancel")
                            .ghost()
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(CommentBoxEvent::Cancelled))),
                    )
                    .child(
                        Button::new(
                            "line-comment-add",
                            SharedString::from(format!("Add to {}", self.target)),
                        )
                        .primary()
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(|this, _, _, cx| this.submit(cx))),
                    ),
            );
        floating(self.position, card)
    }
}

/// The part of a file or diff view that offers comments on its selected lines.
#[derive(Default)]
pub struct LineCommenter {
    /// The agent of the chat comments go to; without one nothing is offered.
    target: Option<SharedString>,
    /// Where the "Comment" pill shows.
    offer: Option<Point<Pixels>>,
    /// The comment being written, on these lines.
    open: Option<(LineComment, Entity<CommentBox>, Subscription)>,
    /// The pill says "Added to …" for a moment.
    added: Option<(Point<Pixels>, Task<()>)>,
}

/// A view that offers comments on its lines.
pub trait CommentsOnLines: Sized + 'static {
    fn commenter(&mut self) -> &mut LineCommenter;
    /// The selected lines as a comment without its text.
    fn lines_to_comment(&self, cx: &App) -> Option<LineComment>;
    /// The person wrote a comment: tell the host.
    fn comment_added(&mut self, comment: LineComment, cx: &mut Context<Self>);
    /// Where the keyboard goes when the comment box closes.
    fn focus_after_comment(&self) -> FocusHandle;
}

impl LineCommenter {
    /// The agent whose chat takes the comments. True when that changed.
    pub fn set_target(&mut self, target: Option<SharedString>) -> bool {
        if self.target == target {
            return false;
        }
        if target.is_none() {
            self.offer = None;
        }
        self.target = target;
        true
    }

    pub fn target(&self) -> Option<&SharedString> {
        self.target.as_ref()
    }

    /// The pointer that selected lines came up at `pointer`: offer a comment there.
    pub fn offer(&mut self, pointer: Point<Pixels>, theme: &SopranoTheme) {
        if self.target.is_some() && self.open.is_none() {
            self.added = None;
            self.offer = Some(beside_pointer(pointer, 1.0, theme));
        }
    }

    /// Takes the pill away (a press elsewhere, a scroll). True when it showed.
    pub fn withdraw(&mut self) -> bool {
        self.offer.take().is_some()
    }

    pub fn is_offered(&self) -> bool {
        self.offer.is_some()
    }

    /// The comment being written.
    pub fn comment_box(&self) -> Option<&Entity<CommentBox>> {
        self.open.as_ref().map(|(_, comment_box, _)| comment_box)
    }
}

/// Opens the comment box at `position` for the view's selected lines.
pub fn open_comment_box<V: CommentsOnLines>(
    view: &mut V,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    let Some(target) = view.commenter().target.clone() else { return };
    let Some(lines) = view.lines_to_comment(cx) else { return };
    let comment_box = cx.new(|cx| CommentBox::new(position, lines.title(), target, window, cx));
    let subscription = cx.subscribe_in(&comment_box, window, move |view, _, event, window, cx| {
        let Some((mut lines, _, _)) = view.commenter().open.take() else { return };
        window.focus(&view.focus_after_comment(), cx);
        if let CommentBoxEvent::Submitted(comment) = event {
            lines.comment = comment.clone();
            let timer = cx.spawn(async move |view, cx| {
                cx.background_executor().timer(ADDED_NOTICE).await;
                view.update(cx, |view, cx| {
                    view.commenter().added = None;
                    cx.notify();
                })
                .ok();
            });
            view.commenter().added = Some((position, timer));
            view.comment_added(lines, cx);
        }
        cx.notify();
    });
    let commenter = view.commenter();
    commenter.offer = None;
    commenter.added = None;
    commenter.open = Some((lines, comment_box, subscription));
    cx.notify();
}

/// The pill, the comment box, or for a moment "Added to …"; draw it last in the view.
pub fn render_commenter<V: CommentsOnLines>(view: &mut V, cx: &mut Context<V>) -> Option<gpui::AnyElement> {
    let t = cx.soprano_theme().clone();
    let commenter = view.commenter();
    if let Some((_, comment_box, _)) = &commenter.open {
        return Some(comment_box.clone().into_any_element());
    }
    let target = commenter.target.clone()?;
    if let Some((position, _)) = &commenter.added {
        let pill =
            floating_pill("line-comment-added", IconName::Check, format!("Added to {target}"), 1.0, &t);
        return Some(floating(*position, pill).into_any_element());
    }
    let position = commenter.offer?;
    let pill = floating_pill("line-comment-offer", IconName::MessageSquarePlus, "Comment", 1.0, &t)
        .debug_selector(|| "line-comment-offer".into())
        .cursor_pointer()
        .tooltip(soprano_ui::tooltip(format!("Comment on these lines in {target}'s chat")))
        .on_mouse_down_out(cx.listener(|view, _, _, cx| {
            view.commenter().withdraw();
            cx.notify();
        }))
        .on_click(cx.listener(move |view, _, window, cx| open_comment_box(view, position, window, cx)));
    Some(floating(position, pill).into_any_element())
}
