//! How each timeline row draws (`Rows/*.swift`): message bubbles, answers, folds, the work log,
//! file diffs, approvals, errors, notices, the changed-files card and queued messages.

use std::collections::HashSet;
use std::sync::Arc;

use gpui::{
    AnyElement, Context, Entity, FontFeatures, FontWeight, Hsla, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, ScrollEvent, ScrollHandle, SharedString, StatefulInteractiveElement, Styled, TextRun,
    Window, canvas, div, img, linear_color_stop, linear_gradient, prelude::*, px, relative,
};
use gpui_component::scroll::{Scrollbar, ScrollbarAxis, ScrollbarMode};
use soprano_agents::{ApprovalKind, ApprovalOptions, TurnItemStatus, UserMessage};
use soprano_editor::rich::{DiffStat, HunkDiff, Markdown, MarkdownStyle, RichText};
use soprano_platform::paths::abbreviate_home;
use soprano_text::hunks::InlineDiff;
use soprano_ui::button::IconButtonSize;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::{ActiveSopranoTheme, IconButton, IconName, SopranoTheme, file_type_icon, icon};

use crate::attachments::{Attachment, split_message_attachments};
use crate::changed_file_tree::{self, ChangedFileNode};
use crate::format;
use crate::rows::{
    AssistantRowModel, ChangedFilesModel, ExpansionSet, FileDiffRowModel, FoldRowModel, LiveWorkRowModel,
    TimelineRowContent, UserRowModel, WorkEntryRowModel, WorkGroupRowModel,
};
use crate::timeline_view::{TimelineEvent, TimelineView};
use crate::widgets::{
    BODY_INSET, CODE_FONT_FAMILY, Chevron, TimelineButton, TimelineButtonStyle, WorkLogLine, icon_slot,
    label, text_size,
};
use crate::work_log::{self, WorkLogKind, timeline_icon};

/// A user bubble's text folds above this height.
const COLLAPSED_HEIGHT: f32 = 176.0;
/// A work entry's output scrolls past this height.
const ENTRY_BODY_MAX_HEIGHT: f32 = 256.0;
/// A file's diff scrolls past this height.
const DIFF_BODY_MAX_HEIGHT: f32 = 360.0;
/// An approval's command scrolls past this height.
const APPROVAL_DETAIL_MAX_HEIGHT: f32 = 160.0;
/// Lanes narrower than this drop the diff's indent under the label.
const DIFF_NARROW_WIDTH: f32 = 360.0;
/// Cards narrower than this tighten the tree.
const CARD_NARROW_WIDTH: f32 = 300.0;
/// Prose line height of the 14 px body text (1.625).
const BODY_LINE_HEIGHT: f32 = 22.75;

fn tabular() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// The dark palettes' faint fill of output panels (`foreground` at 4 %, 3 % light).
fn panel_fill(t: &SopranoTheme) -> Hsla {
    t.foreground.opacity(if t.is_dark() { 0.04 } else { 0.03 })
}

impl TimelineView {
    pub(crate) fn render_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = self.rows.get(index).cloned() else { return div().into_any_element() };
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom();
        let width = f32::from(self.viewport.width) / zoom;
        let lane = crate::timeline_view::lane_width_for(width, t.chat_full_width());
        let group = Self::row_group(&row.id);
        // Whether the pointer is over the row, kept with the row's element: work-log lines lay
        // out their time only then (a hover style is known too late to take room).
        let hover =
            window.use_keyed_state(SharedString::from(format!("{}-hovered", row.id)), cx, |_, _| false);
        let hovered = *hover.read(cx);
        let content: AnyElement = match &row.content {
            TimelineRowContent::User(model) => self.render_user(&row.id, model, lane, window, cx),
            TimelineRowContent::Fold(model) => self.render_fold(&row.id, model, cx),
            TimelineRowContent::Working { started_at, stopping } => {
                render_working(*started_at, *stopping, &t)
            }
            TimelineRowContent::Assistant(model) => self.render_assistant(&row.id, model, lane, cx),
            TimelineRowContent::WorkGroup(model) => self.render_group(&row.id, model, hovered, cx),
            TimelineRowContent::WorkEntry(model) => self.render_entry(&row.id, model, hovered, cx),
            TimelineRowContent::FileDiff(model) => {
                self.render_file_diff(&row.id, model, lane, hovered, window, cx)
            }
            TimelineRowContent::LiveWork(model) => self.render_live(&row.id, Some(model), cx),
            TimelineRowContent::Thinking => self.render_live(&row.id, None, cx),
            TimelineRowContent::Approval(request) => self.render_approval(&row.id, request, cx),
            TimelineRowContent::Error { message, date } => render_error(&row.id, message, *date, &t, cx),
            TimelineRowContent::Notice { text } => render_notice(text, &t),
            TimelineRowContent::ChangedFiles(model) => {
                div().px(t.cz(4.0)).child(self.render_card(&row.id, model, lane - 8.0, cx)).into_any_element()
            }
            TimelineRowContent::Queued(message) => self.render_queued(&row.id, message, lane, window, cx),
            TimelineRowContent::Empty(text) => div()
                .h(px(self.empty_height(zoom)))
                .flex()
                .items_center()
                .justify_center()
                .child(label(text.clone(), text_size::BODY, t.muted, cx))
                .into_any_element(),
        };
        let find_state = self.row_find_state(index);
        // The current match's bar is drawn over the row, never as a border or padding: those
        // would narrow the content, rewrap it and move every row below on each step.
        let lane_box = div()
            .relative()
            .w(t.cz(lane))
            .flex_none()
            .when_some(find_state, |el, is_current| {
                el.rounded(t.cz(6.0)).bg(t.accent.opacity(if is_current { 0.10 } else { 0.04 }))
            })
            .child(content)
            .when(find_state == Some(true), |el| {
                el.child(
                    div().absolute().left_0().top_0().bottom_0().w(px(2.0)).rounded_l(t.cz(6.0)).bg(t.accent),
                )
            });
        div()
            .id(SharedString::from(row.id.clone()))
            .group(group)
            .on_hover(move |hovered, _, cx| {
                hover.update(cx, |state, cx| {
                    if *state != *hovered {
                        *state = *hovered;
                        cx.notify();
                    }
                })
            })
            .w_full()
            .flex()
            .justify_center()
            .px(t.cz(crate::timeline_view::gutter(width)))
            .pb(t.cz(row.bottom_spacing))
            .child(lane_box)
            .into_any_element()
    }

    // MARK: Messages

    /// A right-aligned bubble (`max-w-[80%] rounded-2xl p-3 bg-message`): long text folded at
    /// 176 px with "Show full message", the "↪ Steer" marker, attached images/files rendered as
    /// thumbnails and chips above the bubble, and a hover footer with the timestamp, "Edit from
    /// here" (when the conversation can go back to the message) and "Copy message".
    fn render_user(
        &mut self,
        row_id: &str,
        model: &UserRowModel,
        lane: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let max_bubble = (lane * 0.8).floor();
        let content_width = max_bubble - 24.0;
        let body = model.body();
        let attachments = model.attachments();
        let has_body = !body.is_empty();
        // The Markdown's height as last laid out (its blank lines are 10 px gaps, its code
        // smaller), kept with the row; the source text's height stands in until then.
        let measured = window.use_keyed_state(
            SharedString::from(format!("{row_id}-text-height")),
            cx,
            |_, _| None::<f32>,
        );
        let full_height = match *measured.read(cx) {
            _ if !has_body => 0.0,
            Some(height) => height,
            None => text_height(body, content_width, window, cx),
        };
        let collapsible = has_body && full_height > COLLAPSED_HEIGHT + 24.0;
        let folded = collapsible && !model.expanded;
        let message_id = model.message.id.clone();
        let copy_text = model.message.text.clone();
        let copied = self.copied.as_deref() == Some(row_id);
        let row = row_id.to_owned();
        let attachment_strip = self.render_message_attachments(row_id, attachments, max_bubble, &t);
        let rewinds = model.turn_id.clone().filter(|turn| self.rewind_support(turn).is_some());
        let commands = self.known_commands();
        let text_bubble = has_body.then(|| {
            let markdown = Markdown::new(
                SharedString::from(format!("{row_id}-text")),
                body.to_owned(),
                MarkdownStyle::USER,
            )
            .scale(t.chat_zoom())
            .shrink_to_fit(true)
            .slash_commands(commands);
            div()
                .max_w(t.cz(max_bubble))
                .rounded(t.cz(16.0))
                .bg(t.raised)
                .p(t.cz(12.0))
                .overflow_hidden()
                .flex()
                .flex_col()
                .items_end()
                .child(
                    div()
                        .relative()
                        .w_full()
                        .when(folded, |text| text.max_h(t.cz(COLLAPSED_HEIGHT)).overflow_hidden())
                        .child(measure_height(markdown, measured, t.chat_zoom()))
                        .when(folded, |text| {
                            text.child(div().absolute().left_0().right_0().bottom_0().h(t.cz(28.0)).bg(
                                linear_gradient(
                                    180.0,
                                    linear_color_stop(t.raised.opacity(0.0), 0.0),
                                    linear_color_stop(t.raised, 1.0),
                                ),
                            ))
                        }),
                )
                .when(collapsible, |bubble| {
                    bubble.child(
                        div()
                            .debug_selector(|| "user-message-fold".into())
                            .mt(t.cz(6.0))
                            .mr(t.cz(-4.0))
                            .child(
                                TimelineButton::new(
                                    format!("{row_id}-toggle"),
                                    if model.expanded { "Show less" } else { "Show full message" },
                                    TimelineButtonStyle::GhostMuted,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.toggle(ExpansionSet::Messages, &message_id, cx)
                                    },
                                )),
                            ),
                    )
                })
        });
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .when(model.turn_id.is_none(), |column| {
                column.child(
                    div()
                        .id(SharedString::from(format!("{row_id}-steer")))
                        .h(t.cz(16.0))
                        .mb(t.cz(4.0))
                        .pr(t.cz(4.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(4.0))
                        .tooltip(soprano_ui::tooltip("Steered the active turn"))
                        .child(icon(timeline_icon::REDO).size(11.0 * t.chat_zoom_factor()).color(t.muted))
                        .child(label("Steer", text_size::SMALL, t.muted, cx)),
                )
            })
            .when_some(attachment_strip, |column, strip| {
                column.child(div().when(has_body, |el| el.mb(t.cz(6.0))).child(strip))
            })
            .when_some(text_bubble, |column, bubble| column.child(bubble))
            .child(
                div()
                    .mt(t.cz(4.0))
                    .h(t.cz(24.0))
                    .pr(t.cz(4.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(10.0))
                    .opacity(0.0)
                    .group_hover(group, |s| s.opacity(1.0))
                    .child(time_label(model.message.created_at, &t, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(t.cz(2.0))
                            .when_some(rewinds, |buttons, turn_id| {
                                buttons.child(
                                    IconButton::new(
                                        SharedString::from(format!("{row_id}-edit")),
                                        IconName::SquarePen,
                                    )
                                    .size(IconButtonSize::Pane)
                                    .scale(t.chat_zoom_factor())
                                    .tooltip("Edit from here")
                                    .on_click(cx.listener(
                                        move |this, event: &gpui::ClickEvent, window, cx| {
                                            this.show_rewind_menu(event.position(), &turn_id, window, cx)
                                        },
                                    )),
                                )
                            })
                            .child(self.copy_button(&row, copy_text, copied, cx)),
                    ),
            )
            .into_any_element()
    }

    fn copy_button(&self, row_id: &str, text: String, copied: bool, cx: &mut Context<Self>) -> IconButton {
        let t = cx.soprano_theme();
        let row = row_id.to_owned();
        IconButton::new(
            SharedString::from(format!("{row_id}-copy")),
            if copied { IconName::Check } else { IconName::Copy },
        )
        .size(IconButtonSize::Pane)
        .scale(t.chat_zoom_factor())
        .when(copied, |button| button.color(t.accent))
        .tooltip("Copy message")
        .on_click(cx.listener(move |this, _, _, cx| this.copy(&row, text.clone(), cx)))
    }

    /// An answer: no bubble, Markdown at 14/1.625 `foreground/90`, the changed-files card under
    /// the turn's answer, and a hover meta row (Copy message, timestamp).
    fn render_assistant(
        &mut self,
        row_id: &str,
        model: &AssistantRowModel,
        lane: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let copied = self.copied.as_deref() == Some(row_id);
        div()
            .w_full()
            .py(t.cz(2.0))
            .px(t.cz(4.0))
            .flex()
            .flex_col()
            .map(|column| {
                if model.text.is_empty() && !model.is_streaming {
                    column.child(div().py(t.cz(2.0)).child(label(
                        "(empty response)",
                        text_size::BODY,
                        t.muted,
                        cx,
                    )))
                } else {
                    column.child(
                        Markdown::new(
                            SharedString::from(format!("{row_id}-text")),
                            model.text.clone(),
                            MarkdownStyle::ASSISTANT,
                        )
                        .scale(t.chat_zoom())
                        .streaming(model.is_streaming),
                    )
                }
            })
            .when_some(model.changed_files.as_ref(), |column, files| {
                column.child(div().mt(t.cz(16.0)).child(self.render_card(row_id, files, lane - 8.0, cx)))
            })
            .when(model.show_meta, |column| {
                let first_cmd =
                    self.can_paste_to_terminal.then(|| first_fenced_command(&model.text)).flatten();
                column.child(
                    div()
                        .mt(t.cz(6.0))
                        .h(t.cz(24.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(6.0))
                        .opacity(0.0)
                        .group_hover(group, |s| s.opacity(1.0))
                        .child(self.copy_button(row_id, model.text.clone(), copied, cx))
                        .when_some(first_cmd, |meta, cmd| {
                            let btn_id = SharedString::from(format!("{row_id}-paste-term"));
                            meta.child(
                                IconButton::new(btn_id, IconName::Terminal)
                                    .size(IconButtonSize::Pane)
                                    .scale(t.chat_zoom_factor())
                                    .tooltip("Paste command into room terminal")
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(crate::timeline_view::TimelineEvent::PasteIntoTerminal(
                                            cmd.clone(),
                                        ));
                                    })),
                            )
                        })
                        .child(time_label(model.date, &t, cx)),
                )
            })
            .into_any_element()
    }

    /// A message waiting for the running turn: dashed bubble at the end with "Send now" (steers
    /// it in, when the agent can be steered), "Edit" (its text goes to the composer; the bubble
    /// says so and offers nothing meanwhile) and "Remove".
    fn render_queued(
        &mut self,
        row_id: &str,
        message: &UserMessage,
        lane: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let max_bubble = (lane * 0.8).floor();
        let send_id = message.id.clone();
        let remove_id = message.id.clone();
        let edit_id = message.id.clone();
        let editing = self.editing_queued().as_ref() == Some(&message.id);
        let (body, attachments) = split_message_attachments(&message.text);
        let has_body = !body.is_empty();
        let attachment_strip = self.render_message_attachments(row_id, &attachments, max_bubble - 24.0, &t);
        let commands = self.known_commands();
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .child(
                div()
                    .max_w(t.cz(max_bubble))
                    .rounded(t.cz(16.0))
                    .border_1()
                    .border_dashed()
                    .border_color(if editing { t.accent } else { t.input })
                    .when(editing, |bubble| bubble.opacity(0.6))
                    .p(t.cz(12.0))
                    .flex()
                    .flex_col()
                    .items_end()
                    .when_some(attachment_strip, |bubble, strip| {
                        bubble.child(div().when(has_body, |el| el.mb(t.cz(8.0))).child(strip))
                    })
                    .when(has_body, |bubble| {
                        bubble.child(
                            Markdown::new(
                                SharedString::from(format!("{row_id}-text")),
                                body,
                                MarkdownStyle::USER,
                            )
                            .scale(t.chat_zoom())
                            .shrink_to_fit(true)
                            .slash_commands(commands),
                        )
                    }),
            )
            .child(
                div()
                    .mt(t.cz(4.0))
                    .h(t.cz(24.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(4.0))
                    .child(div().mr(t.cz(4.0)).child(label(
                        if editing { "Editing in the composer" } else { "Queued" },
                        text_size::SMALL,
                        t.muted,
                        cx,
                    )))
                    .when(!editing && self.can_send_queued_now(), |footer| {
                        footer.child(
                            TimelineButton::new(
                                format!("{row_id}-send"),
                                "Send now",
                                TimelineButtonStyle::GhostMuted,
                            )
                            .icon(IconName::ArrowUp)
                            .on_click(cx.listener(move |this, _, _, cx| this.send_queued_now(&send_id, cx))),
                        )
                    })
                    .when(!editing && self.can_edit_queued(), |footer| {
                        footer.child(
                            TimelineButton::new(
                                format!("{row_id}-edit"),
                                "Edit",
                                TimelineButtonStyle::GhostMuted,
                            )
                            .icon(IconName::SquarePen)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(TimelineEvent::EditQueuedRequested(edit_id.clone()))
                            })),
                        )
                    })
                    .when(!editing, |footer| {
                        footer.child(
                            TimelineButton::new(
                                format!("{row_id}-remove"),
                                "Remove",
                                TimelineButtonStyle::GhostMuted,
                            )
                            .icon(timeline_icon::CLOSE)
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_queued(&remove_id, cx))),
                        )
                    }),
            )
            .into_any_element()
    }

    // MARK: Folds

    /// "Worked for 3m 12s ›" at the top of a finished turn (`border-b border-border/60`).
    fn render_fold(&mut self, row_id: &str, model: &FoldRowModel, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let header = SharedString::from(format!("{row_id}-header"));
        let turn_id = model.turn_id.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .pt(t.cz(4.0))
                    .pb(t.cz(8.0))
                    .h(t.cz(4.0 + 23.0 + 8.0))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .id(header.clone())
                            .group(header.clone())
                            .pl(t.cz(4.0))
                            .pr(t.cz(4.0))
                            .flex()
                            .items_center()
                            .gap(t.cz(4.0))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle(ExpansionSet::Turns, &turn_id, cx)
                            }))
                            .child(
                                div()
                                    .font_family(UI_FONT_FAMILY)
                                    .font_features(tabular())
                                    .text_size(t.cz(text_size::BODY))
                                    .text_color(t.muted)
                                    .group_hover(header.clone(), |s| s.text_color(t.foreground))
                                    .whitespace_nowrap()
                                    .child(model.label.clone()),
                            )
                            .child(
                                icon(if model.expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(11.0 * t.chat_zoom_factor())
                                .color(t.muted)
                                .group_hover_color(header, t.foreground),
                            ),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .pr(t.cz(2.0))
                            .opacity(0.0)
                            .group_hover(group, |s| s.opacity(1.0))
                            .child(time_label(model.date, &t, cx)),
                    ),
            )
            .child(div().h(px(1.0)).w_full().bg(t.border.opacity(0.6)))
            .into_any_element()
    }

    // MARK: Work log

    fn render_group(
        &mut self,
        row_id: &str,
        model: &WorkGroupRowModel,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let group_id = model.group_id.clone();
        div()
            .id(SharedString::from(format!("{row_id}-header")))
            .py(t.cz(2.0))
            .cursor_pointer()
            .text_color(t.muted)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(ExpansionSet::Groups, &group_id, cx)))
            .child(
                WorkLogLine::new(row_id.to_owned(), group.clone(), model.icon, model.summary.clone())
                    .label_color(t.muted)
                    .label_hover(t.foreground)
                    .icon_color(if model.failed { t.failed.opacity(0.85) } else { t.muted })
                    .chevron(Chevron::AfterLabel(model.expanded))
                    .when(hovered, |line| line.time(format::timestamp(model.date))),
            )
            .hover(|s| s.text_color(t.foreground))
            .into_any_element()
    }

    /// One work-log entry that opens to its output (mono 13, at most 256 px, scrolls) or, for
    /// thoughts and answered questions, its Markdown.
    fn render_entry(
        &mut self,
        row_id: &str,
        model: &WorkEntryRowModel,
        hovered: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let entry = &model.entry;
        let group = Self::row_group(row_id);
        let pad = if model.grouped { 0.0 } else { 2.0 };
        let can_expand = entry.can_expand();
        let expanded = model.expanded && can_expand;
        let label_color = if entry.is_tool_like() { t.muted } else { t.foreground.opacity(0.8) };
        let detail =
            if entry.kind == WorkLogKind::Reasoning && model.expanded { None } else { entry.detail.clone() };
        let note =
            entry.note.clone().map(|note| label(note, text_size::SMALL, t.muted, cx).into_any_element());
        let entry_id = entry.id.clone();
        let line = WorkLogLine::new(row_id.to_owned(), group, entry.icon, entry.label.clone())
            .label_color(label_color)
            .icon_color(if entry.is_failed() { t.failed.opacity(0.85) } else { t.muted })
            .shimmer(entry.is_active(), if entry.is_active() { t.foreground } else { label_color })
            .detail(detail, entry.detail_is_code)
            .note(note)
            .when(hovered, |line| line.time(format::timestamp(entry.started_at)))
            .chevron(Chevron::Trailing(can_expand.then_some(model.expanded)));
        div()
            .py(t.cz(pad))
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("{row_id}-header")))
                    .when(can_expand, |header| {
                        header.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle(ExpansionSet::Entries, &entry_id, cx)
                        }))
                    })
                    .child(line),
            )
            .when(expanded && entry.body_is_markdown, |column| {
                column.child(
                    div().mt(t.cz(2.0)).mb(t.cz(8.0)).pl(t.cz(BODY_INSET)).pr(t.cz(4.0)).child(
                        Markdown::new(
                            SharedString::from(format!("{row_id}-body")),
                            entry.body.clone().unwrap_or_default(),
                            MarkdownStyle::THOUGHT,
                        )
                        .scale(t.chat_zoom())
                        .streaming(entry.is_active()),
                    ),
                )
            })
            .when(expanded && !entry.body_is_markdown, |column| {
                let scroll = self.scroll_handle(row_id, "output");
                let output = entry.body.clone().unwrap_or_default();
                column.child(
                    div()
                        .debug_selector(|| "work-log-output".into())
                        .mt(t.cz(2.0))
                        .mb(t.cz(8.0))
                        .ml(t.cz(BODY_INSET))
                        .rounded(t.cz(6.0))
                        .bg(panel_fill(&t))
                        .p(t.cz(8.0))
                        .on_scroll(contain_scroll(scroll.clone()))
                        .child(capped_scroll(
                            format!("{row_id}-output"),
                            &scroll,
                            ENTRY_BODY_MAX_HEIGHT,
                            false,
                            &t,
                            div()
                                .font_family(CODE_FONT_FAMILY)
                                .text_size(t.cz(text_size::CODE))
                                .line_height(t.cz((text_size::CODE * 1.625).round()))
                                .text_color(t.muted)
                                .child(selectable(format!("{row_id}-output-text"), output, &t)),
                        )),
                )
            })
            .into_any_element()
    }

    /// One file an edit or write touched: "Edited Sources/App.swift  +12 −3" (shimmering while
    /// the call runs) that opens to its diff, at most 360 px tall (it scrolls); while the call
    /// runs the diff keeps its newest line in view unless the person scrolled up.
    fn render_file_diff(
        &mut self,
        row_id: &str,
        model: &FileDiffRowModel,
        lane: f32,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let pad = if model.grouped { 0.0 } else { 2.0 };
        let diff = if model.can_expand() {
            self.inline_diff(&model.id, &model.change, model.expanded)
        } else {
            None
        };
        let failed = model.status == TurnItemStatus::Failed;
        let note: Option<AnyElement> = diff.as_ref().and_then(|diff| {
            if model.change.is_full_content == Some(true) {
                // A write carries the whole new file, not a change: +N would claim every line is new.
                let lines = diff.additions;
                Some(
                    div()
                        .font_family(CODE_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(t.muted)
                        .child(format!("{lines} {}", if lines == 1 { "line" } else { "lines" }))
                        .into_any_element(),
                )
            } else if diff.additions + diff.deletions > 0 {
                Some(
                    DiffStat::new(diff.additions, diff.deletions, text_size::SMALL)
                        .scale(t.chat_zoom())
                        .mute_zero(true)
                        .into_any_element(),
                )
            } else {
                None
            }
        });
        let diff_id = model.id.clone();
        let line = WorkLogLine::new(row_id.to_owned(), group, timeline_icon::WORK_EDIT, model.label())
            .label_color(t.muted)
            .shimmer(model.is_active(), t.foreground)
            .note(note)
            .failed(failed)
            .when(hovered, |line| line.time(format::timestamp(model.date)))
            .chevron(Chevron::Trailing(model.can_expand().then_some(model.expanded)));
        let open = model.expanded && diff.is_some();
        let indent = if lane < DIFF_NARROW_WIDTH { 0.0 } else { BODY_INSET };
        let body = diff.filter(|_| open).map(|diff| {
            let scroll = self.scroll_handle(row_id, "diff");
            let wraps = wraps(&diff, lane - indent, window);
            if model.is_active() {
                let max = scroll.max_offset().y;
                let at_end = max <= px(0.0) || -scroll.offset().y >= max - px(1.0);
                if at_end {
                    scroll.scroll_to_bottom();
                }
            }
            div()
                .mt(t.cz(2.0))
                .mb(t.cz(8.0))
                .ml(t.cz(indent))
                .rounded(t.cz(6.0))
                .border_1()
                .border_color(t.border.opacity(0.6))
                .bg(panel_fill(&t))
                .py(t.cz(4.0))
                .overflow_hidden()
                .on_scroll(contain_scroll(scroll.clone()))
                .child(capped_scroll(
                    format!("{row_id}-diff"),
                    &scroll,
                    DIFF_BODY_MAX_HEIGHT,
                    !wraps,
                    &t,
                    HunkDiff::new(SharedString::from(format!("{row_id}-hunks")), diff)
                        .scale(t.chat_zoom())
                        .wrap(wraps),
                ))
        });
        div()
            .py(t.cz(pad))
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("{row_id}-header")))
                    .when(model.can_expand(), |header| {
                        header.cursor_pointer().on_click(
                            cx.listener(move |this, _, _, cx| this.toggle(ExpansionSet::Diffs, &diff_id, cx)),
                        )
                    })
                    .child(line),
            )
            .children(body)
            .into_any_element()
    }

    /// The running turn's current step, shimmering, with the latest thought above it (up to 4
    /// lines); clicking shows the group's steps. Also the "Thinking" row.
    fn render_live(
        &mut self,
        row_id: &str,
        model: Option<&LiveWorkRowModel>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let (icon_name, text, active) = match model {
            Some(model) => (model.entry.icon, work_log::live_label(&model.entry), model.active),
            None => (timeline_icon::WORK_REASONING, "Thinking".to_owned(), true),
        };
        let thought = model
            .filter(|m| !m.expanded && m.entry.kind != WorkLogKind::Reasoning)
            .and_then(|m| m.thought.clone())
            .filter(|thought| !thought.is_empty());
        let group_id = model.map(|m| m.group_id.clone());
        div()
            .id(SharedString::from(format!("{row_id}-header")))
            .py(t.cz(2.0))
            .flex()
            .flex_col()
            .when_some(group_id, |row, group_id| {
                row.cursor_pointer().on_click(
                    cx.listener(move |this, _, _, cx| this.toggle(ExpansionSet::Groups, &group_id, cx)),
                )
            })
            .when_some(thought, |row, thought| {
                row.child(
                    div()
                        .flex()
                        .items_start()
                        .min_h(t.cz(24.0))
                        .child(
                            icon_slot(
                                icon(timeline_icon::WORK_REASONING)
                                    .size(13.0 * t.chat_zoom_factor())
                                    .color(t.muted),
                                &t,
                            )
                            .pt(t.cz(4.0)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .pt(t.cz(2.0))
                                .pb(t.cz(2.0))
                                .font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(text_size::BODY))
                                .line_height(t.cz(20.0))
                                .text_color(t.muted)
                                .line_clamp(4)
                                .child(thought),
                        ),
                )
            })
            .child(
                WorkLogLine::new(row_id.to_owned(), group, icon_name, text)
                    .icon_color(t.foreground)
                    .label_color(t.muted)
                    .shimmer(active, t.foreground)
                    .chevron(match model {
                        Some(model) => Chevron::AfterLabel(model.expanded),
                        None => Chevron::None,
                    }),
            )
            .into_any_element()
    }

    // MARK: Cards

    /// A pending approval: kind icon and title, the command or path in mono, the reason, then
    /// "Waiting for approval · Decline Approve More".
    fn render_approval(
        &mut self,
        row_id: &str,
        request: &soprano_agents::ApprovalRequest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let group = Self::row_group(row_id);
        let detail =
            if request.detail.is_empty() { request.kind.title().to_owned() } else { request.detail.clone() };
        let decline = request.options.decline_option().map(|o| o.id.clone());
        let approve = request.options.approve_option().map(|o| o.id.clone());
        let more: Vec<(String, String)> =
            request.options.more_options().into_iter().map(|o| (o.id.clone(), o.name.clone())).collect();
        // All three sit inline in the 20 px status bar, without a fill (Swift `inline(muted:)`).
        let inline_button = |id: &str, title: &'static str, muted: bool| {
            TimelineButton::new(format!("{row_id}-{id}"), title, TimelineButtonStyle::Inline { muted })
        };
        div()
            .py(t.cz(2.0))
            .flex()
            .flex_col()
            .child(
                WorkLogLine::new(row_id.to_owned(), group, approval_icon(request.kind), request.kind.title())
                    .label_color(t.muted)
                    .chevron(Chevron::None),
            )
            .child({
                let scroll = self.scroll_handle(row_id, "detail");
                div()
                    .debug_selector(|| "approval-detail".into())
                    .ml(t.cz(BODY_INSET))
                    .mr(t.cz(4.0))
                    .mb(t.cz(4.0))
                    .on_scroll(contain_scroll(scroll.clone()))
                    .child(capped_scroll(
                        format!("{row_id}-detail"),
                        &scroll,
                        APPROVAL_DETAIL_MAX_HEIGHT,
                        false,
                        &t,
                        div()
                            .font_family(CODE_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .line_height(t.cz(20.0))
                            .text_color(t.foreground)
                            .child(selectable(format!("{row_id}-detail-text"), detail, &t)),
                    ))
            })
            .when_some(request.reason.clone().filter(|r| !r.is_empty()), |column, reason| {
                column.child(
                    div()
                        .debug_selector(|| "approval-reason".into())
                        .ml(t.cz(BODY_INSET))
                        .mr(t.cz(4.0))
                        .mb(t.cz(4.0))
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(t.muted)
                        .child(selectable(format!("{row_id}-reason"), reason, &t)),
                )
            })
            .child(
                div()
                    .debug_selector(|| "approval-status".into())
                    .ml(t.cz(BODY_INSET))
                    .mb(t.cz(4.0))
                    .h(t.cz(20.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(8.0))
                    .child(icon(timeline_icon::SHIELD).size(10.0 * t.chat_zoom_factor()).color(t.approval))
                    .child(label("Waiting for approval", text_size::SMALL, t.approval, cx))
                    .child(label("·", text_size::SMALL, t.muted, cx))
                    .when_some(decline, |bar, id| {
                        bar.child(
                            inline_button("decline", "Decline", true)
                                .on_click(cx.listener(move |this, _, _, cx| this.respond(&id, cx))),
                        )
                    })
                    .when_some(approve, |bar, id| {
                        bar.child(
                            inline_button("approve", "Approve", false)
                                .on_click(cx.listener(move |this, _, _, cx| this.respond(&id, cx))),
                        )
                    })
                    .when(!more.is_empty(), |bar| {
                        bar.child(
                            inline_button("more", "More", true).tooltip("More approval options").on_click(
                                cx.listener(move |this, event, window, cx| {
                                    this.show_more_menu(event, more.clone(), window, cx)
                                }),
                            ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The changed-files card: `rounded-lg`, collapsible header "N changed files +A −D" (collapsed
    /// by default), with "Expand/Collapse all folders" and the folder tree when open. Clicking a
    /// file shows its diff.
    pub(crate) fn render_card(
        &mut self,
        row_id: &str,
        model: &ChangedFilesModel,
        width: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let tree = &model.tree;
        let count = model.files.len();
        let expanded = model.expanded;
        let has_directories = tree.has_directories;
        let all_open = model.closed_folders.is_empty();
        let narrow = width < CARD_NARROW_WIDTH;
        let turn_id = model.turn_id.clone();
        let toggle_turn_id = turn_id.clone();
        let all_paths = tree.directory_paths.clone();
        let fill = if t.is_dark() { t.input.opacity(0.2) } else { t.raised };
        div()
            .w_full()
            .rounded(t.cz(8.0))
            .overflow_hidden()
            .bg(fill)
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("{row_id}-files-header")))
                    .h(t.cz(40.0))
                    .px(t.cz(12.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(8.0))
                    .overflow_hidden()
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle(ExpansionSet::ChangedFiles, &toggle_turn_id, cx)
                    }))
                    .child(
                        div().w(t.cz(14.0)).flex_none().flex().justify_center().child(
                            icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(11.0 * t.chat_zoom_factor())
                                .color(t.muted),
                        ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.foreground)
                            .child(format!("{count} changed file{}", if count == 1 { "" } else { "s" })),
                    )
                    .when(!narrow, |header| {
                        header.child(
                            div().ml(t.cz(4.0)).child(
                                DiffStat::new(model.additions(), model.deletions(), text_size::SMALL)
                                    .scale(t.chat_zoom())
                                    .minus_sign(true),
                            ),
                        )
                    })
                    .child(div().flex_1())
                    .when(expanded && has_directories, |header| {
                        let tip = if all_open { "Collapse all folders" } else { "Expand all folders" };
                        let turn = turn_id.clone();
                        header.child(
                            IconButton::new(
                                SharedString::from(format!("{row_id}-folders")),
                                timeline_icon::UNFOLD_ALL,
                            )
                            .size(IconButtonSize::Pane)
                            .scale(t.chat_zoom_factor())
                            .tooltip(tip)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                let closed = if all_open { all_paths.clone() } else { HashSet::new() };
                                this.set_closed_folders(&turn, closed, cx)
                            })),
                        )
                    }),
            )
            .when(expanded, |card| {
                card.child(
                    div().px(t.cz(if narrow { 4.0 } else { 8.0 })).pb(t.cz(8.0)).flex().flex_col().children(
                        tree.rows.iter().enumerate().map(|(index, tree_row)| {
                            let closed = model.closed_folders.contains(tree_row.node.path());
                            self.render_tree_row(
                                row_id,
                                index,
                                &model.turn_id,
                                tree_row,
                                closed,
                                has_directories,
                                narrow,
                                &model.closed_folders,
                                cx,
                            )
                        }),
                    ),
                )
            })
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_tree_row(
        &mut self,
        row_id: &str,
        index: usize,
        turn_id: &str,
        tree_row: &changed_file_tree::ChangedFileTreeRow,
        closed: bool,
        shows_spacer: bool,
        narrow: bool,
        closed_folders: &HashSet<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let node = &tree_row.node;
        let is_directory = node.is_directory();
        let (additions, deletions) = node.stats();
        let hover = SharedString::from(format!("{row_id}-tree-{index}"));
        let turn = turn_id.to_owned();
        let path = node.path().to_owned();
        let closed_folders = closed_folders.clone();
        let node_kind_is_dir = is_directory;
        let icon_gap = if narrow { 4.0 } else { 8.0 };
        div()
            .id(hover.clone())
            .group(hover.clone())
            .h(t.cz(28.0))
            .rounded(t.cz(6.0))
            .pl(t
                .cz((if narrow { 4.0 } else { 8.0 })
                    + tree_row.depth as f32 * if narrow { 8.0 } else { 14.0 }))
            .pr(t.cz(8.0))
            .flex()
            .items_center()
            .gap(t.cz(icon_gap))
            .cursor_pointer()
            .hover(|s| s.bg(t.hover))
            .tooltip(soprano_ui::tooltip(node.path().to_owned()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if node_kind_is_dir {
                    let mut closed = closed_folders.clone();
                    if !closed.remove(&path) {
                        closed.insert(path.clone());
                    }
                    this.set_closed_folders(&turn, closed, cx);
                } else {
                    this.reveal_diff(&turn, &path, cx);
                }
            }))
            .when(is_directory || shows_spacer || tree_row.depth > 0, |row| {
                row.child(div().w(t.cz(14.0)).flex_none().flex().justify_center().when(
                    is_directory,
                    |slot| {
                        slot.child(
                            icon(if closed { IconName::ChevronRight } else { IconName::ChevronDown })
                                .size(10.0 * t.chat_zoom_factor())
                                .color(t.muted.opacity(0.7)),
                        )
                    },
                ))
            })
            .child(
                div().w(t.cz(14.0)).flex_none().flex().justify_center().child(
                    icon(match node {
                        ChangedFileNode::Directory { .. } if closed => timeline_icon::FOLDER,
                        ChangedFileNode::Directory { .. } => timeline_icon::FOLDER_OPEN,
                        ChangedFileNode::File { .. } => timeline_icon::FILE,
                    })
                    .size(12.0 * t.chat_zoom_factor())
                    .color(t.muted.opacity(0.75)),
                ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(CODE_FONT_FAMILY)
                    .text_size(t.cz(if is_directory { text_size::TINY } else { text_size::SMALL }))
                    .text_color(if is_directory { t.muted.opacity(0.9) } else { t.foreground.opacity(0.85) })
                    .group_hover(hover, |s| s.text_color(t.foreground))
                    .text_ellipsis_middle()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(node.name().to_owned()),
            )
            .when(additions + deletions > 0 && !narrow, |row| {
                row.child(
                    div().flex_none().child(
                        DiffStat::new(additions, deletions, 10.0).scale(t.chat_zoom()).minus_sign(true),
                    ),
                )
            })
            .into_any_element()
    }
}

/// The scroll position of a row's inner box (`part`: its diff, output or detail).
impl TimelineView {
    fn scroll_handle(&mut self, row_id: &str, part: &str) -> ScrollHandle {
        self.diff_scrolls.entry(format!("{row_id}|{part}")).or_default().clone()
    }
}

/// Keeps a wheel the box can still use away from the timeline; at the box's edge the timeline
/// scrolls (Swift `PassThroughScrollView`). Registered on the box's parent, so it runs after
/// the box scrolled.
fn contain_scroll(handle: ScrollHandle) -> impl Fn(&ScrollEvent, &mut Window, &mut gpui::App) + 'static {
    move |event, _, cx| {
        let delta = event.delta.pixel_delta(px(20.0));
        let offset = handle.offset();
        let max = handle.max_offset();
        let movable = if delta.y.abs() >= delta.x.abs() {
            (delta.y > px(0.0) && offset.y < px(0.0)) || (delta.y < px(0.0) && -offset.y < max.y)
        } else {
            (delta.x > px(0.0) && offset.x < px(0.0)) || (delta.x < px(0.0) && -offset.x < max.x)
        };
        if movable {
            cx.stop_propagation();
        }
    }
}

/// A box at most `max_height` tall that scrolls `content` (sideways too with `horizontal`, with
/// room under it for that scrollbar), under Herdr's auto-hiding scrollbar (shown while it
/// scrolls), as Swift's overlay scrollers. `content` is the scroll box's own child: the box
/// measures how far it scrolls from its children only.
fn capped_scroll(
    id: String,
    scroll: &ScrollHandle,
    max_height: f32,
    horizontal: bool,
    t: &SopranoTheme,
    content: impl IntoElement,
) -> gpui::Div {
    let scrollbar_id = SharedString::from(format!("{id}-scrollbar"));
    div()
        .relative()
        .child(
            div()
                .id(SharedString::from(id))
                .max_h(t.cz(max_height))
                .overflow_y_scroll()
                .when(horizontal, |body| body.overflow_x_scroll().flex().flex_col())
                .track_scroll(scroll)
                .child(content)
                .when(horizontal, |body| body.child(div().flex_none().h(t.cz(8.0)))),
        )
        .child(
            div().absolute().inset_0().child(
                Scrollbar::new(scroll)
                    .id(scrollbar_id)
                    .axis(if horizontal { ScrollbarAxis::Both } else { ScrollbarAxis::Vertical })
                    .viewport_from_layout()
                    .mode(ScrollbarMode::Scrolling),
            ),
        )
}

fn approval_icon(kind: ApprovalKind) -> IconName {
    match kind {
        ApprovalKind::Command => timeline_icon::WORK_COMMAND,
        ApprovalKind::FileChange => timeline_icon::WORK_EDIT,
        ApprovalKind::FileRead => timeline_icon::WORK_READ,
        ApprovalKind::Other => timeline_icon::SHIELD,
    }
}

/// "Working for 12s" while a turn runs; the timeline's clock re-renders it every second.
fn render_working(started_at: Option<soprano_agents::Date>, stopping: bool, t: &SopranoTheme) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .pt(t.cz(4.0))
                .pb(t.cz(8.0))
                .h(t.cz(4.0 + 24.0 + 8.0))
                .pl(t.cz(4.0))
                .flex()
                .items_center()
                .font_family(UI_FONT_FAMILY)
                .font_features(tabular())
                .text_size(t.cz(text_size::BODY))
                .text_color(t.muted)
                .child(format::working_label(started_at, stopping, chrono::Utc::now())),
        )
        .child(div().h(px(1.0)).w_full().bg(t.border.opacity(0.6)))
        .into_any_element()
}

/// A failure in the error color (selectable, so it can be copied) with its time, whose tooltip
/// is the full date.
fn render_error(
    row_id: &str,
    message: &str,
    date: Option<soprano_agents::Date>,
    t: &SopranoTheme,
    cx: &mut gpui::App,
) -> AnyElement {
    div()
        .py(t.cz(2.0))
        .min_h(t.cz(28.0))
        .flex()
        .items_start()
        .child(
            icon_slot(icon(IconName::CircleAlert).size(13.0 * t.chat_zoom_factor()).color(t.failed), t)
                .pt(t.cz(4.0)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .pt(t.cz(2.0))
                .font_family(UI_FONT_FAMILY)
                .text_size(t.cz(text_size::BODY))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.failed)
                .child(selectable(format!("{row_id}-message"), message.to_owned(), t)),
        )
        .child(
            div()
                .debug_selector(|| "error-row-time".into())
                .flex_none()
                .pt(t.cz(4.0))
                .pl(t.cz(8.0))
                .pr(t.cz(2.0))
                .child(time_label(date, t, cx)),
        )
        .into_any_element()
}

/// Text that takes part in the window's selection (drag, ⌘C) in the inherited text style.
fn selectable(id: String, text: impl Into<SharedString>, t: &SopranoTheme) -> RichText {
    RichText::new(SharedString::from(id), text).selection_color(t.selection)
}

/// "Context compacted" divider: hairlines on both sides of a muted label.
fn render_notice(text: &str, t: &SopranoTheme) -> AnyElement {
    let rule = || div().flex_1().h(px(1.0)).bg(t.border.opacity(0.7));
    div()
        .h(t.cz(24.0))
        .flex()
        .items_center()
        .gap(t.cz(12.0))
        .child(rule())
        .child(
            div()
                .flex()
                .items_center()
                .gap(t.cz(6.0))
                .max_w(relative(0.8))
                .child(icon(timeline_icon::MINIMIZE).size(10.0 * t.chat_zoom_factor()).color(t.muted))
                .child(
                    div()
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(t.muted)
                        .truncate()
                        .child(work_log::single_line(text)),
                ),
        )
        .child(rule())
        .into_any_element()
}

/// Attached images and files extracted from a user message: existing images render as rounded
/// clickable thumbnails, non-image files (and missing images) as file-type chips with a path
/// tooltip. Uses `TimelineView::attachment_exists` to avoid repeated `stat()` syscalls per frame.
impl TimelineView {
    fn render_message_attachments(
        &mut self,
        row_id: &str,
        attachments: &[Attachment],
        max_width: f32,
        t: &SopranoTheme,
    ) -> Option<AnyElement> {
        if attachments.is_empty() {
            return None;
        }
        let zoom = t.chat_zoom_factor();
        let mut images: Vec<(usize, &Attachment)> = Vec::new();
        let mut files: Vec<(usize, &Attachment, bool)> = Vec::new();
        for (index, attachment) in attachments.iter().enumerate() {
            let exists = self.attachment_exists(&attachment.path);
            if attachment.is_image() && exists {
                images.push((index, attachment));
            } else {
                files.push((index, attachment, exists));
            }
        }

        let single_image = images.len() == 1;
        let image_row = (!images.is_empty()).then(|| {
            let tiles = images.into_iter().map(|(index, attachment)| {
                let name = attachment.name();
                let open_path = attachment.path.to_string_lossy().into_owned();
                let hover_border = t.muted;
                div()
                    .id(SharedString::from(format!("{row_id}-attachment-{index}")))
                    .flex_none()
                    .map(|tile| {
                        if single_image { tile.w(t.cz(180.0)).h(t.cz(120.0)) } else { tile.size(t.cz(104.0)) }
                    })
                    .rounded(t.cz(10.0))
                    .overflow_hidden()
                    .bg(t.raised)
                    .border_1()
                    .border_color(t.border)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(hover_border))
                    .tooltip(soprano_ui::tooltip(name))
                    .on_click(move |_, _, _| {
                        let _ = soprano_platform::system::open_default(&open_path);
                    })
                    .child(img(attachment.path.clone()).size_full().object_fit(ObjectFit::Cover))
            });
            div().flex().flex_row().flex_wrap().justify_end().gap(t.cz(6.0)).children(tiles)
        });

        let file_row = (!files.is_empty()).then(|| {
            let chips = files.into_iter().map(|(index, attachment, exists)| {
                let name = attachment.name();
                let display_path = abbreviate_home(&attachment.path);
                let tip = if exists { display_path } else { format!("{display_path} (file not found)") };
                let open_path = attachment.path.to_string_lossy().into_owned();
                let hover_bg = t.hover;
                let hover_border = t.muted;
                div()
                    .id(SharedString::from(format!("{row_id}-attachment-{index}")))
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(t.cz(6.0))
                    .h(t.cz(30.0))
                    .max_w(t.cz(260.0))
                    .px(t.cz(10.0))
                    .rounded(t.cz(10.0))
                    .bg(t.raised)
                    .border_1()
                    .border_color(t.border)
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .text_color(t.foreground)
                    .when(!exists, |chip| chip.opacity(0.75))
                    .when(exists, |chip| {
                        chip.cursor_pointer()
                            .hover(move |s| s.bg(hover_bg).border_color(hover_border))
                            .on_click(move |_, _, _| {
                                let _ = soprano_platform::system::open_default(&open_path);
                            })
                    })
                    .tooltip(soprano_ui::tooltip(tip))
                    .child(icon(file_type_icon(&name)).size(14.0 * zoom).color(t.muted))
                    .child(div().min_w_0().truncate().child(name))
            });
            div().flex().flex_row().flex_wrap().justify_end().gap(t.cz(6.0)).children(chips)
        });

        Some(
            div()
                .debug_selector(|| "user-message-attachments".into())
                .max_w(t.cz(max_width.max(0.0)))
                .flex()
                .flex_col()
                .items_end()
                .gap(t.cz(6.0))
                .when_some(image_row, |col, row| col.child(row))
                .when_some(file_row, |col, row| col.child(row))
                .into_any_element(),
        )
    }
}

/// The muted timestamp of a row, with the full date as its tooltip.
fn time_label(date: Option<soprano_agents::Date>, t: &SopranoTheme, _cx: &mut gpui::App) -> AnyElement {
    let text = format::timestamp(date);
    let tip = format::tooltip(date);
    div()
        .id(SharedString::from(format!("time-{}", date.map(|d| d.timestamp_millis()).unwrap_or_default())))
        .font_family(UI_FONT_FAMILY)
        .text_size(t.cz(text_size::SMALL))
        .text_color(t.muted)
        .whitespace_nowrap()
        .when_some(tip, |time, tip| time.tooltip(soprano_ui::tooltip(tip)))
        .child(text)
        .into_any_element()
}

/// `content` with its laid-out height (in designed pixels) kept in `height`; a change redraws
/// the row.
fn measure_height(content: impl IntoElement, height: Entity<Option<f32>>, zoom: f32) -> gpui::Div {
    div().relative().child(content).child(
        canvas(
            move |bounds, _, cx| {
                let laid_out = f32::from(bounds.size.height) / zoom;
                height.update(cx, |height, cx| {
                    if height.is_none_or(|old| (old - laid_out).abs() > 0.5) {
                        *height = Some(laid_out);
                        cx.notify();
                    }
                });
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full(),
    )
}

/// The height plain text takes at the user bubble's 14 px prose, wrapped to `width`.
fn text_height(text: &str, width: f32, window: &mut Window, cx: &gpui::App) -> f32 {
    let t = cx.soprano_theme();
    let font_size = t.cz(text_size::BODY);
    let run = TextRun {
        len: text.len(),
        font: gpui::font(UI_FONT_FAMILY),
        color: t.foreground,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line_height = t.cz(BODY_LINE_HEIGHT);
    let shaped = match window.text_system().shape_text(
        SharedString::from(text.to_owned()),
        font_size,
        &[run],
        Some(t.cz(width)),
        None,
    ) {
        Ok(lines) => {
            lines.iter().map(|line| f32::from(line.size(line_height).height)).sum::<f32>() / t.chat_zoom()
        }
        Err(_) => text.lines().count() as f32 * BODY_LINE_HEIGHT,
    };
    // Blank lines render as one paragraph gap per run, not as lines.
    let (blank, gaps) = blank_lines(text);
    shaped - blank as f32 * BODY_LINE_HEIGHT + gaps as f32 * MarkdownStyle::USER.block_margin()
}

/// How many lines of `text` are blank, and in how many runs between other lines.
fn blank_lines(text: &str) -> (usize, usize) {
    let (mut blank, mut gaps, mut in_run, mut seen_text) = (0, 0, false, false);
    // Split as the text is shaped: every `\n` starts a line, a trailing one too.
    for line in text.split('\n') {
        if line.trim().is_empty() {
            blank += 1;
            in_run = true;
        } else {
            if in_run && seen_text {
                gaps += 1;
            }
            (in_run, seen_text) = (false, true);
        }
    }
    (blank, gaps)
}

/// Whether a diff `width` wide wraps its lines: at least 40 columns of code fit beside the
/// number gutter; narrower, lines stay whole and the diff scrolls sideways.
fn wraps(diff: &InlineDiff, width: f32, window: &mut Window) -> bool {
    use soprano_editor::rich::diff::{DIFF_FONT_SIZE, digit_width, number_width};
    // `HunkDiff` draws no number column for a diff without positions.
    let numbers = if diff.max_number > 0 { number_width(diff.max_number, window) } else { 0.0 };
    wraps_beside(width, numbers, digit_width(DIFF_FONT_SIZE, window))
}

/// Whether 40 columns of `digit`-wide code fit in a diff box `width` wide (its 1 px border on
/// each side included) beside a `numbers`-wide number column.
fn wraps_beside(width: f32, numbers: f32, digit: f32) -> bool {
    let text_width =
        width - 2.0 - numbers - soprano_text::diff::CODE_INSET - soprano_text::diff::CODE_TRAILING;
    text_width >= InlineDiff::MINIMUM_WRAP_COLUMNS as f32 * digit
}

/// Extracts the first fenced shell/command block (`sh`, `bash`, `zsh`, `shell`, `console`, `fish`)
/// for the hover "Paste into terminal" action. Strips leading `$ ` prompts from `console` blocks
/// and ignores non-shell code blocks (like `rust`, `json`, `ts`).
fn first_fenced_command(markdown: &str) -> Option<String> {
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.split_whitespace().next().unwrap_or("").to_lowercase();
            let mut body = Vec::new();
            for code_line in lines.by_ref() {
                if code_line.trim_start().starts_with("```") {
                    break;
                }
                body.push(code_line);
            }
            if !matches!(lang.as_str(), "sh" | "bash" | "zsh" | "shell" | "console" | "fish") {
                continue;
            }
            let text = if lang == "console" {
                let prompted: Vec<&str> = body.iter().filter_map(|l| l.strip_prefix("$ ")).collect();
                if !prompted.is_empty() {
                    prompted.join("\n").trim().to_owned()
                } else {
                    body.join("\n").trim().to_owned()
                }
            } else {
                body.join("\n").trim().to_owned()
            };
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_fenced_command_only_extracts_shell_blocks_and_strips_console_prompts() {
        let md =
            "Try this:\n```rust\nfn main() {}\n```\nThen run:\n```bash\ncargo test -p soprano-model\n```\n";
        assert_eq!(first_fenced_command(md).as_deref(), Some("cargo test -p soprano-model"));
        assert_eq!(first_fenced_command("```rust\nlet x = 1;\n```"), None);
        assert_eq!(
            first_fenced_command("```console\n$ cargo fmt\n$ cargo test\n   ok 42 passed\n```").as_deref(),
            Some("cargo fmt\ncargo test")
        );
        assert_eq!(first_fenced_command("```console\n$HOME/bin/app\n```").as_deref(), Some("$HOME/bin/app"));
        assert_eq!(first_fenced_command("plain text only"), None);
    }

    #[test]
    fn blank_lines_count_once_per_paragraph_gap() {
        assert_eq!(blank_lines("a\n\nb\n\n\nc"), (3, 2));
        assert_eq!(blank_lines("\n\na\nb\n\n"), (4, 0));
    }

    #[test]
    fn an_unnumbered_diff_wraps_wherever_forty_columns_of_code_fit() {
        // 40 columns of 7 px, 12 px inset and trailing, the box's 1 px borders.
        let fits = 40.0 * 7.0 + 12.0 + 12.0 + 2.0;
        assert!(wraps_beside(fits, 0.0, 7.0));
        assert!(!wraps_beside(fits - 1.0, 0.0, 7.0));
        // A numbered diff needs its number column too.
        assert!(!wraps_beside(fits, 34.0, 7.0));
        assert!(wraps_beside(fits + 34.0, 34.0, 7.0));
    }
}
