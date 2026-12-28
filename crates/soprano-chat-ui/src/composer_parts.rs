//! The composer's panels and footer (`ComposerPanels.swift`, `ComposerControls.swift`,
//! `ContextMeterView.swift`, `SlashCommandMenu.swift`): the plan, the pending approval, the
//! agent's question, the footer's chips, context ring and round button, and the `/` menu.

use std::f32::consts::PI;

use gpui::{
    AnyElement, Context, FontWeight, Hsla, IntoElement, ObjectFit, ParentElement, PathBuilder, SharedString,
    Styled, Window, canvas, div, img, point, prelude::*, px,
};
use gpui_component::input::{Escape, Input};
use soprano_agents::ApprovalOptions;
use soprano_chat::{AgentChatPlanEntry, ChatInteraction, ChatPhase, PlanEntryStatus};
use soprano_ui::button::{ButtonSize, IconButtonSize};
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::{
    ActiveSopranoTheme, Button, Icon, IconButton, IconName, Keycaps, SopranoTheme, agent_icon_stem,
    file_type_icon, icon,
};

use crate::attachments::Attachment;
use crate::composer::ComposerView;
use crate::composer_logic::{
    ComposerPrimaryAction, ContextLevel, MODE_CATEGORY, MODEL_CATEGORY, THINKING_CATEGORY,
    current_value_entry, option_of, option_title, slash_empty_text,
};
use crate::format;
use crate::mentions::{is_bypass_permission_mode, split_mention_path};
use crate::notes::NoteSubject;
use crate::popovers::PopoverKind;
use crate::widgets::text_size;
use crate::work_log::timeline_icon;

/// The ✕ on an attachment: a small disc that stays readable over a thumbnail.
fn remove_attachment_button(
    index: usize,
    attachment: &Attachment,
    t: &SopranoTheme,
    cx: &mut Context<ComposerView>,
) -> impl IntoElement + use<> {
    let (rest, hover) = (t.background.opacity(0.8), t.background);
    div()
        .id(("chat-composer-attachment-remove", index))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(t.cz(18.0))
        .rounded(t.cz(9.0))
        .bg(rest)
        .cursor_pointer()
        .hover(move |button| button.bg(hover))
        .tooltip(soprano_ui::tooltip(format!("Remove {}", attachment.name())))
        .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(index, cx)))
        .child(icon(IconName::X).size(10.0 * t.chat_zoom_factor()).color(t.foreground))
}

/// The agent's mark in the model picker: its program icon (Claude Code, Codex, …); omp
/// (oh-my-pi) gets a heavy "π" in the UI font, an agent without an icon the bot glyph.
pub fn agent_glyph(profile_id: &str, size: f32, color: Hsla, t: &SopranoTheme) -> AnyElement {
    let side = size * t.chat_zoom_factor();
    match agent_icon_stem(profile_id) {
        _ if profile_id == "omp" => div()
            .w(t.cz(size))
            .h(t.cz(size))
            .flex()
            .items_center()
            .justify_center()
            .font_family(UI_FONT_FAMILY)
            .font_weight(FontWeight::EXTRA_BOLD)
            .text_size(t.cz(size * 1.05))
            .text_color(color)
            .child("π")
            .into_any_element(),
        Some(stem) => Icon::program(stem).size(side).color(color).into_any_element(),
        None => icon(IconName::Bot).size(side).color(color).into_any_element(),
    }
}

impl ComposerView {
    // MARK: Plan

    /// The plan, while it has open steps or a turn runs: "Plan  2 of 5 done" with the current
    /// step, and a chevron that lists every step (done ✓, current ◌, pending ○).
    pub(crate) fn render_plan(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (plan, working) = {
            let session = self.session.borrow();
            (session.plan().to_vec(), *session.phase() == ChatPhase::Working)
        };
        if plan.is_empty() || !(plan.iter().any(|e| e.status != PlanEntryStatus::Completed) || working) {
            return None;
        }
        let t = cx.soprano_theme().clone();
        let done = plan.iter().filter(|e| e.status == PlanEntryStatus::Completed).count();
        let current = plan
            .iter()
            .find(|e| e.status == PlanEntryStatus::InProgress)
            .or_else(|| plan.iter().find(|e| e.status == PlanEntryStatus::Pending))
            .map(|e| e.content.clone())
            .unwrap_or_default();
        let expanded = self.plan_expanded;
        Some(
            div()
                .pl(t.cz(16.0))
                .pr(t.cz(12.0))
                .pt(t.cz(10.0))
                .pb(t.cz(2.0))
                .flex()
                .flex_col()
                .gap(t.cz(4.0))
                .child(
                    div()
                        .h(t.cz(24.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(8.0))
                        .child(icon(timeline_icon::PLAN).size(13.0 * t.chat_zoom_factor()).color(t.muted))
                        .child(text("Plan", text_size::ROW, FontWeight::MEDIUM, t.foreground, &t))
                        .child(text(
                            format!("{done} of {} done", plan.len()),
                            text_size::SMALL,
                            FontWeight::NORMAL,
                            t.muted,
                            &t,
                        ))
                        .child(div().flex_1().min_w_0().ml(t.cz(2.0)).when(!expanded, |cell| {
                            cell.font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(text_size::ROW))
                                .text_color(t.muted)
                                .truncate()
                                .child(current)
                        }))
                        .child(
                            IconButton::new(
                                "composer-plan-toggle",
                                if expanded { IconName::ChevronUp } else { IconName::ChevronDown },
                            )
                            .size(IconButtonSize::Pane)
                            .scale(t.chat_zoom_factor())
                            .tooltip(if expanded { "Show the current step" } else { "Show every step" })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.plan_expanded = !this.plan_expanded;
                                cx.notify();
                            })),
                        ),
                )
                .when(expanded, |panel| {
                    panel.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(t.cz(2.0))
                            .children(plan.iter().map(|entry| plan_step(entry, &t))),
                    )
                })
                .into_any_element(),
        )
    }

    // MARK: Approval

    /// The approval the running turn waits on: kind title and detail, then Decline, Approve
    /// (primary) and ⋯ (Always allow, …).
    pub(crate) fn render_approval(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let permission = match self.session.borrow().interaction() {
            Some(ChatInteraction::Permission(permission)) => permission.clone(),
            _ => return None,
        };
        let t = cx.soprano_theme().clone();
        let detail = permission.subject();
        let detail = if detail.is_empty() { permission.kind.title().to_owned() } else { detail };
        let decline = permission.options.decline_option().map(|o| o.id.clone());
        let approve = permission.options.approve_option().map(|o| o.id.clone());
        let more: Vec<(String, String)> =
            permission.options.more_options().into_iter().map(|o| (o.id.clone(), o.name.clone())).collect();
        Some(
            div()
                .pl(t.cz(16.0))
                .pr(t.cz(12.0))
                .pt(t.cz(12.0))
                .pb(t.cz(2.0))
                .flex()
                .flex_col()
                .gap(t.cz(4.0))
                .child(
                    div()
                        .h(t.cz(24.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(8.0))
                        .child(
                            icon(approval_icon(permission.kind))
                                .size(13.0 * t.chat_zoom_factor())
                                .color(t.approval),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(text(
                            permission.kind.title(),
                            text_size::ROW,
                            FontWeight::MEDIUM,
                            t.foreground,
                            &t,
                        )))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(t.cz(6.0))
                                .when_some(decline, |buttons, id| {
                                    buttons.child(
                                        Button::new("composer-decline", "Decline")
                                            .size(ButtonSize::Xs)
                                            .scale(t.chat_zoom_factor())
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.choose_permission(&id, window, cx)
                                            })),
                                    )
                                })
                                .when_some(approve, |buttons, id| {
                                    buttons.child(
                                        Button::new("composer-approve", "Approve")
                                            .primary()
                                            .size(ButtonSize::Xs)
                                            .scale(t.chat_zoom_factor())
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.choose_permission(&id, window, cx)
                                            })),
                                    )
                                })
                                .when(!more.is_empty(), |buttons| {
                                    buttons.child(
                                        IconButton::new("composer-approval-more", IconName::Ellipsis)
                                            .size(IconButtonSize::Pane)
                                            .scale(t.chat_zoom_factor())
                                            .tooltip("More approval options")
                                            .on_click(cx.listener(
                                                move |this, event: &gpui::ClickEvent, window, cx| {
                                                    this.show_more_approvals(
                                                        event.position(),
                                                        more.clone(),
                                                        window,
                                                        cx,
                                                    )
                                                },
                                            )),
                                    )
                                }),
                        ),
                )
                .child(
                    div()
                        .font_family(crate::widgets::CODE_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(t.foreground)
                        .line_clamp(4)
                        .child(detail),
                )
                .when_some(permission.reason().filter(|r| !r.is_empty()), |panel, reason| {
                    panel.child(
                        div()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .text_color(t.muted)
                            .line_clamp(2)
                            .child(reason),
                    )
                })
                .into_any_element(),
        )
    }

    // MARK: Question

    /// The agent's question: header chip, count, dismiss, the question and its options (radio or
    /// checkbox, label, description, 1–9 hint).
    pub(crate) fn render_question(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (request, draft) = self.draft()?;
        let question = draft.current_question(&request)?.clone();
        let t = cx.soprano_theme().clone();
        let checked = draft.checked(&request);
        let total = request.questions.len();
        let context: Vec<SharedString> = self
            .question()
            .as_ref()
            .and_then(|q| q.context())
            .map(|context| context.split("\n\n").map(|p| SharedString::from(p.trim().to_owned())).collect())
            .unwrap_or_default();
        Some(
            div()
                .pl(t.cz(16.0))
                .pr(t.cz(12.0))
                .pt(t.cz(10.0))
                .pb(t.cz(4.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(t.cz(24.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(6.0))
                        // A form field's description can be a whole sentence: the chip gives way
                        // (its full text in the tooltip) before the count and ✕ do.
                        .when(!question.header.is_empty(), |top| {
                            top.child(
                                div()
                                    .id("composer-question-header")
                                    .min_w_0()
                                    .overflow_hidden()
                                    .h(t.cz(20.0))
                                    .px(t.cz(6.0))
                                    .rounded(t.cz(4.0))
                                    .bg(t.foreground.opacity(0.06))
                                    .flex()
                                    .items_center()
                                    .font_family(UI_FONT_FAMILY)
                                    .text_size(t.cz(text_size::SMALL))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.muted)
                                    .tooltip(soprano_ui::tooltip(question.header.clone()))
                                    .child(div().min_w_0().truncate().child(question.header.clone())),
                            )
                        })
                        .child(
                            div()
                                .debug_selector(|| "composer-question-end".into())
                                .ml_auto()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(t.cz(6.0))
                                .when(total > 1, |end| {
                                    end.child(text(
                                        format!("{}/{total}", draft.index + 1),
                                        text_size::SMALL,
                                        FontWeight::NORMAL,
                                        t.muted,
                                        &t,
                                    ))
                                })
                                .child(
                                    IconButton::new("composer-question-dismiss", timeline_icon::CLOSE)
                                        .size(IconButtonSize::Pane)
                                        .scale(t.chat_zoom_factor())
                                        .tooltip("Dismiss question without answering")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.decline_question(window, cx)
                                        })),
                                ),
                        ),
                )
                .when(!context.is_empty(), |panel| {
                    panel.child(
                        div()
                            .id("composer-question-context")
                            .mt(t.cz(8.0))
                            .max_h(t.cz(140.0))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(t.cz(6.0))
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::BODY))
                            .text_color(t.muted)
                            .children(context.into_iter().map(|paragraph| div().min_w_0().child(paragraph))),
                    )
                })
                .child(
                    div()
                        .mt(t.cz(8.0))
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::BODY))
                        .text_color(t.foreground.opacity(0.85))
                        .child(question.question.clone()),
                )
                .child(
                    div()
                        .id("composer-question-options")
                        .mt(t.cz(6.0))
                        .max_h(t.cz(260.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(question.options.iter().enumerate().map(|(index, option)| {
                            let is_checked = checked.contains(&option.label);
                            let description =
                                option.description.clone().filter(|d| !d.is_empty() && *d != option.label);
                            div()
                                .id(SharedString::from(format!("composer-option-{index}")))
                                .px(t.cz(6.0))
                                .py(t.cz(6.0))
                                .pr(t.cz(4.0))
                                .rounded(t.cz(6.0))
                                .flex()
                                .items_start()
                                .gap(t.cz(10.0))
                                .cursor_pointer()
                                .when(!is_checked, |row| row.hover(|s| s.bg(t.hover)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.toggle_option(index, window, cx)
                                }))
                                .child(div().pt(t.cz(2.0)).child(radio_mark(
                                    is_checked,
                                    question.allows_multiple,
                                    &t,
                                )))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .flex_col()
                                        .gap(t.cz(2.0))
                                        .child(
                                            div()
                                                .min_w_0()
                                                .font_family(UI_FONT_FAMILY)
                                                .text_size(t.cz(text_size::BODY))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(if is_checked {
                                                    t.foreground
                                                } else {
                                                    t.foreground.opacity(0.7)
                                                })
                                                .child(option.label.clone()),
                                        )
                                        .when_some(description, |texts, description| {
                                            texts.child(
                                                div()
                                                    .min_w_0()
                                                    .font_family(UI_FONT_FAMILY)
                                                    .text_size(t.cz(text_size::TINY))
                                                    .text_color(t.muted)
                                                    .child(description),
                                            )
                                        }),
                                )
                                // One cap width for every digit, so the column lines up.
                                .when(index < 9, |row| {
                                    row.child(
                                        div()
                                            .debug_selector(move || format!("composer-question-key-{index}"))
                                            .flex_none()
                                            .w(t.cz(20.0))
                                            .flex()
                                            .justify_end()
                                            .child(
                                                Keycaps::new([(index + 1).to_string()])
                                                    .small()
                                                    .cap_width(16.0)
                                                    .scale(t.chat_zoom_factor()),
                                            ),
                                    )
                                })
                        })),
                )
                .into_any_element(),
        )
    }

    // MARK: Usage limit

    /// The agent's account ran out: when that ends, and going on then or now.
    pub(crate) fn render_usage_limit(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let limit = self.session.borrow().usage_limit()?.clone();
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let waits = limit.resets_at.filter(|at| *at > chrono::Utc::now());
        let detail = match (waits, limit.resets_at) {
            (Some(at), _) if limit.resumes => format!("Resumes {}", format::upcoming(at)),
            (Some(at), _) => format!("Resets {}", format::upcoming(at)),
            (None, Some(_)) => "It has reset".to_owned(),
            (None, None) => "Reset time unknown".to_owned(),
        };
        let tip = format::tooltip(limit.resets_at);
        let resumes = limit.resumes;
        Some(
            div()
                .id("composer-usage-limit")
                .debug_selector(|| "composer-usage-limit".into())
                .pl(t.cz(16.0))
                .pr(t.cz(12.0))
                .pt(t.cz(12.0))
                .pb(t.cz(2.0))
                .min_h(t.cz(38.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(t.cz(8.0))
                .child(icon(IconName::ClockFading).size(13.0 * zoom).color(t.approval))
                .child(text("Usage limit reached", text_size::ROW, FontWeight::MEDIUM, t.foreground, &t))
                .child(
                    div()
                        .id("composer-usage-limit-reset")
                        .when_some(tip, |detail, tip| detail.tooltip(soprano_ui::tooltip(tip)))
                        .child(text(detail, text_size::SMALL, FontWeight::NORMAL, t.muted, &t)),
                )
                .child(
                    div()
                        .ml_auto()
                        .flex()
                        .items_center()
                        .gap(t.cz(6.0))
                        .when(waits.is_some(), |buttons| {
                            buttons.child(
                                Button::new(
                                    "composer-limit-resume-at-reset",
                                    if resumes { "Cancel auto-resume" } else { "Resume at reset" },
                                )
                                .size(ButtonSize::Xs)
                                .scale(zoom)
                                .tooltip(if resumes {
                                    "Wait for you after the reset"
                                } else {
                                    "Go on by itself once the limit has reset, while Soprano is open"
                                })
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.set_resume_at_reset(!resumes, cx)),
                                ),
                            )
                        })
                        .child(
                            Button::new("composer-limit-resume-now", "Resume now")
                                .size(ButtonSize::Xs)
                                .scale(zoom)
                                .map(|button| if waits.is_some() { button.ghost() } else { button.primary() })
                                .on_click(cx.listener(|this, _, _, cx| this.resume_after_limit(cx))),
                        ),
                )
                .into_any_element(),
        )
    }

    // MARK: Editing a queued message

    /// Says that the editor holds a queued message, whose edit Return saves.
    pub(crate) fn render_queued_edit(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.is_editing_queued() || self.question_request_id.is_some() {
            return None;
        }
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        Some(
            div()
                .id("composer-queued-edit")
                .debug_selector(|| "composer-queued-edit".into())
                .pl(t.cz(16.0))
                .pr(t.cz(12.0))
                .pt(t.cz(10.0))
                .flex()
                .items_center()
                .gap(t.cz(8.0))
                .child(icon(IconName::SquarePen).size(13.0 * zoom).color(t.accent))
                .child(div().flex_1().min_w_0().truncate().child(text(
                    "Editing queued message",
                    text_size::ROW,
                    FontWeight::MEDIUM,
                    t.foreground,
                    &t,
                )))
                .child(
                    Button::new("composer-queued-edit-cancel", "Cancel")
                        .ghost()
                        .size(ButtonSize::Xs)
                        .scale(zoom)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_queued_edit(window, cx);
                            this.focus_editor(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    // MARK: Quotes and comments

    /// The quotes and commented lines, a card each: what it refers to, the comment on it (a
    /// click edits it) and ✕.
    pub(crate) fn render_notes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.question_request_id.is_some() || self.notes.is_empty() {
            return None;
        }
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let open = self.note_editor.as_ref().map(|editor| (editor.index, editor.input.clone()));
        let cards = self.notes.iter().enumerate().map(|(index, note)| {
            let input = open.as_ref().filter(|(at, _)| *at == index).map(|(_, input)| input.clone());
            let (glyph, is_quote) = match note.subject {
                NoteSubject::Quote(_) => (IconName::TextQuote, true),
                NoteSubject::Lines(_) => (IconName::MessageSquare, false),
            };
            let comment = note.comment.trim().to_owned();
            div()
                .id(("composer-note", index))
                .debug_selector(move || format!("composer-note-{index}"))
                .w_full()
                .flex_none()
                .pl(t.cz(10.0))
                .pr(t.cz(6.0))
                .py(t.cz(5.0))
                .rounded(t.cz(8.0))
                .bg(t.hover)
                .flex()
                .items_start()
                .gap(t.cz(8.0))
                .font_family(UI_FONT_FAMILY)
                .child(
                    div()
                        .h(t.cz(20.0))
                        .flex()
                        .flex_none()
                        .items_center()
                        .child(icon(glyph).size(13.0 * zoom).color(t.muted)),
                )
                .child(
                    div()
                        .id(("composer-note-text", index))
                        .flex_1()
                        .min_w_0()
                        .when(input.is_none(), |texts| {
                            texts.cursor_pointer().on_click(
                                cx.listener(move |this, _, window, cx| this.open_note(index, window, cx)),
                            )
                        })
                        .child(
                            div()
                                .id(("composer-note-subject", index))
                                .text_size(t.cz(text_size::SMALL))
                                .line_height(t.cz(20.0))
                                .text_color(t.muted)
                                .when(is_quote, |subject| subject.italic())
                                .truncate()
                                .tooltip(soprano_ui::tooltip(note.subject_text()))
                                .child(note.title()),
                        )
                        .when(input.is_none() && !comment.is_empty(), |texts| {
                            texts.child(
                                div()
                                    .text_size(t.cz(text_size::ROW))
                                    .line_height(t.cz(20.0))
                                    .text_color(t.foreground)
                                    .line_clamp(3)
                                    .child(comment),
                            )
                        })
                        .when_some(input, |texts, input| {
                            texts.child(
                                div()
                                    .debug_selector(|| "composer-note-input".into())
                                    .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                                        cx.stop_propagation();
                                        this.close_note(window, cx);
                                    }))
                                    .child(
                                        Input::new(&input)
                                            .appearance(false)
                                            .cleanable(false)
                                            .px(px(0.0))
                                            .py(px(0.0))
                                            .h(t.cz(22.0))
                                            .text_size(t.cz(text_size::ROW)),
                                    ),
                            )
                        }),
                )
                .child(
                    IconButton::new(("composer-note-remove", index), IconName::X)
                        .size(IconButtonSize::Pane)
                        .scale(zoom)
                        .tooltip("Remove")
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.remove_note(index, window, cx)),
                        ),
                )
        });
        Some(
            div()
                .id("composer-notes")
                .debug_selector(|| "composer-notes".into())
                .mx(t.cz(12.0))
                .mt(t.cz(12.0))
                .max_h(t.cz(190.0))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(t.cz(6.0))
                .children(cards)
                .into_any_element(),
        )
    }

    // MARK: Attachments

    /// What the message brings along, over the editor: images as thumbnails, other files by
    /// name, each with a ✕ that takes it out again.
    pub(crate) fn render_attachments(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.question_request_id.is_some() || self.attachments.is_empty() {
            return None;
        }
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let items = self.attachments.iter().enumerate().map(|(index, attachment)| {
            let remove = remove_attachment_button(index, attachment, &t, cx);
            let item = div()
                .id(("chat-composer-attachment", index))
                .relative()
                .flex_none()
                .rounded(t.cz(8.0))
                .overflow_hidden()
                .tooltip(soprano_ui::tooltip(attachment.name()));
            if attachment.is_image() {
                item.size(t.cz(56.0))
                    .border_1()
                    .border_color(t.border)
                    .child(img(attachment.path.clone()).size_full().object_fit(ObjectFit::Cover))
                    .child(div().absolute().top(t.cz(3.0)).right(t.cz(3.0)).child(remove))
            } else {
                let name = attachment.name();
                item.flex()
                    .flex_row()
                    .items_center()
                    .gap(t.cz(6.0))
                    .h(t.cz(28.0))
                    .max_w(t.cz(240.0))
                    .pl(t.cz(8.0))
                    .pr(t.cz(5.0))
                    .bg(t.hover)
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .text_color(t.foreground)
                    .child(icon(file_type_icon(&name)).size(14.0 * zoom).color(t.muted))
                    .child(div().min_w_0().truncate().child(name))
                    .child(remove)
            }
        });
        Some(
            div()
                .id("chat-composer-attachments")
                .debug_selector(|| "chat-composer-attachments".into())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(t.cz(8.0))
                .px(t.cz(16.0))
                .pt(t.cz(14.0))
                .children(items)
                .into_any_element(),
        )
    }

    // MARK: Footer

    pub(crate) fn render_footer(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let compaction = self.chip_compaction();
        let running = self.session.borrow().is_running();
        let can_attach = self.can_attach();
        let open = self.popover.as_ref().map(|p| p.kind);
        let options = self.session.borrow().config_options().to_vec();
        let profile_id = self.session.borrow().launch.profile_id.clone();
        let anchors = self.anchors.clone();
        let footer_error =
            self.attach_error.clone().or_else(|| self.dictation.read(cx).error().map(str::to_owned));

        let attach_button = div()
            .id("composer-attach")
            .debug_selector(|| "composer-attach".into())
            .size(t.cz(28.0))
            .rounded(t.cz(8.0))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .tooltip(soprano_ui::tooltip("Attach files"))
            .when(can_attach, |button| {
                button
                    .cursor_pointer()
                    .hover(|s| s.bg(t.hover))
                    .on_click(cx.listener(|this, _, window, cx| this.open_file_picker(window, cx)))
            })
            .when(!can_attach, |button| button.opacity(0.45))
            .child(icon(IconName::Plus).size(15.0 * zoom).color(t.muted));

        let can_switch_agent = self.can_switch_agent();
        let multiple_agents = self.available_agents.len() > 1;
        let is_working = *self.session.borrow().phase() == ChatPhase::Working;
        let model_option = option_of(&options, MODEL_CATEGORY);
        let thinking_option = option_of(&options, THINKING_CATEGORY);
        // As in T3 Code, one chip stands for the agent, its model and its effort, and its picker
        // switches agents too. The agent has a chip of its own only while no models are known.
        let agent_chip =
            (model_option.is_none() && !self.available_agents.is_empty()).then(|| {
                let anchors = anchors.clone();
                let show_label = compaction < 2;
                let tip = if multiple_agents && is_working {
                    "Finish or stop the current turn to switch agents".to_owned()
                } else if multiple_agents {
                    format!("Switch agent ({})", self.agent_name)
                } else {
                    self.agent_name.clone()
                };
                div()
                    .id("composer-agent")
                    .debug_selector(|| "composer-agent".into())
                    .relative()
                    .h(t.cz(28.0))
                    .px(t.cz(7.0))
                    .rounded(t.cz(8.0))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(t.cz(5.0))
                    .when(open == Some(PopoverKind::Agent), |chip| chip.bg(t.hover))
                    .when(can_switch_agent, |chip| {
                        chip.cursor_pointer().hover(|s| s.bg(t.hover)).on_click(cx.listener(
                            |this, _, window, cx| this.toggle_popover(PopoverKind::Agent, window, cx),
                        ))
                    })
                    .when(multiple_agents && is_working, |chip| chip.opacity(0.55))
                    .tooltip(soprano_ui::tooltip(tip))
                    .child(agent_glyph(&profile_id, 14.0, t.muted, &t))
                    .when(show_label, |chip| {
                        chip.child(
                            div()
                                .max_w(t.cz(116.0))
                                .truncate()
                                .font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(text_size::SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground.opacity(0.84))
                                .child(self.agent_name.clone()),
                        )
                    })
                    .when(multiple_agents, |chip| {
                        chip.child(icon(IconName::ChevronDown).size(11.0 * zoom).color(t.muted))
                    })
                    .child(
                        canvas(move |bounds, _, _| anchors.agent.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
            });

        // The shield is a glyph already and the mode has no other way in: it stays until the
        // narrowest composer.
        let permissions_chip = option_of(&options, MODE_CATEGORY).filter(|_| compaction < 3).map(|mode| {
            let detail = current_value_entry(mode)
                .and_then(|v| v.detail.clone())
                .map(|d| format!(". {d}"))
                .unwrap_or_default();
            let tip = format!("{}: {}{detail}", mode.name, mode.current_name());
            let bypass = is_bypass_permission_mode(&mode.current_value, mode.current_name());
            let shield_icon = if bypass { IconName::ShieldAlert } else { IconName::Shield };
            let shield_color = if bypass { t.approval } else { t.muted };
            let anchors = anchors.clone();
            div()
                .id("composer-permissions")
                .debug_selector(|| "composer-permissions".into())
                .relative()
                .h(t.cz(28.0))
                .px(t.cz(7.0))
                .rounded(t.cz(8.0))
                .flex()
                .flex_none()
                .items_center()
                .gap(t.cz(4.0))
                .when(open == Some(PopoverKind::Permissions), |chip| chip.bg(t.hover))
                .when(running, |chip| {
                    chip.cursor_pointer().hover(|s| s.bg(t.hover)).on_click(cx.listener(
                        |this, _, window, cx| this.toggle_popover(PopoverKind::Permissions, window, cx),
                    ))
                })
                .when(!running, |chip| chip.opacity(0.55))
                .tooltip(soprano_ui::tooltip(tip))
                .child(icon(shield_icon).size(14.0 * zoom).color(shield_color))
                .child(icon(IconName::ChevronDown).size(11.0 * zoom).color(t.muted))
                .child(
                    canvas(move |bounds, _, _| anchors.permissions.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
        });

        let model_chip = model_option.map(|model| {
            let value = current_value_entry(model);
            let model_name = value.map(|v| v.name.clone()).unwrap_or_else(|| model.current_value.clone());
            let effort_title = thinking_option.map(|thinking| option_title(thinking.current_name()));
            let title = (compaction < 3).then(|| model_name.clone());
            let shown_effort = (compaction < 2).then(|| effort_title.clone()).flatten();
            let tip = match (thinking_option, effort_title.as_deref()) {
                (Some(thinking), Some(effort)) => {
                    format!("{} · {model_name} · {}: {effort}", self.agent_name, thinking.name)
                }
                _ => format!("{} · {model_name}", self.agent_name),
            };
            // A stopped agent takes no settings, but the chat can still go to another one.
            let enabled = running || can_switch_agent;
            let menu = if running { PopoverKind::Model } else { PopoverKind::Agent };
            let anchors = anchors.clone();
            let is_open = matches!(open, Some(PopoverKind::Model | PopoverKind::Agent));
            let glyph_only = title.is_none();
            let glyph_color = if is_open { t.foreground } else { t.muted };
            let glyph_color = if enabled { glyph_color } else { glyph_color.opacity(0.64) };
            let effort_color = if is_open { t.foreground } else { t.muted };
            let effort_color = if enabled { effort_color } else { effort_color.opacity(0.64) };
            let leading = Some(agent_glyph(&profile_id, 14.0, glyph_color, &t));
            let has_thinking = thinking_option.is_some();
            chip("composer-model", title, leading, false, is_open, enabled, &t)
                .debug_selector(|| "composer-model".into())
                .when_some(shown_effort, |c, effort| {
                    c.child(div().flex_none().whitespace_nowrap().text_color(effort_color).child(effort))
                })
                .child(icon(IconName::ChevronDown).size(11.0 * zoom).color(t.muted))
                // Only a title can give way; the mark and chevron keep their size.
                .when(glyph_only, |c| c.flex_none())
                .tooltip(soprano_ui::tooltip(tip))
                .on_click(cx.listener(move |this, _, window, cx| this.toggle_popover(menu, window, cx)))
                .child(
                    canvas(
                        move |bounds, _, _| {
                            anchors.model.set(bounds);
                            anchors.agent.set(bounds);
                            if has_thinking {
                                anchors.traits.set(bounds);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
        });
        // When an agent exposes thinking/effort without a model list, keep a standalone effort
        // chip that opens the effort menu.
        let traits_chip = model_option.is_none().then_some(thinking_option).flatten().map(|thinking| {
            let title = option_title(thinking.current_name());
            let tip = format!("{}: {title}", thinking.name);
            let anchors = anchors.clone();
            let is_open = open == Some(PopoverKind::Traits);
            let glyph_color = if is_open { t.foreground } else { t.muted };
            let glyph_color = if running { glyph_color } else { glyph_color.opacity(0.64) };
            // Beside an agent chip, which shows the logo, the title stays at every width.
            let logo_shown = agent_chip.is_some();
            let leading = (!logo_shown).then(|| agent_glyph(&profile_id, 14.0, glyph_color, &t));
            let title = (logo_shown || compaction < 3).then_some(title);
            chip("composer-traits", title, leading, true, is_open, running, &t)
                .debug_selector(|| "composer-traits".into())
                .flex_none()
                .child(icon(IconName::ChevronDown).size(11.0 * zoom).color(t.muted))
                .tooltip(soprano_ui::tooltip(tip))
                .on_click(
                    cx.listener(|this, _, window, cx| this.toggle_popover(PopoverKind::Traits, window, cx)),
                )
                .child(
                    canvas(move |bounds, _, _| anchors.traits.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
        });

        div()
            .px(t.cz(8.0))
            .pb(t.cz(8.0))
            .child(
                div()
                    .h(t.cz(32.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(4.0))
                    .child(attach_button)
                    .children(permissions_chip)
                    .child(div().flex_1().min_w_0().when_some(footer_error, |slot, error| {
                        slot.pl(t.cz(6.0))
                            .truncate()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .text_color(t.failed)
                            .child(error)
                    }))
                    // The chips give way (the model's title truncates) before the round button,
                    // the answer pill or the context ring would be pushed out of the card.
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .flex()
                            .items_center()
                            .gap(t.cz(0.0))
                            .children(agent_chip)
                            .children(model_chip)
                            .children(traits_chip),
                    )
                    .child(
                        div()
                            .ml(t.cz(4.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(t.cz(8.0))
                            .children(self.render_actions(cx)),
                    ),
            )
            .into_any_element()
    }

    /// Previous / the answer pill while answering questions; the context ring; the round button.
    fn render_actions(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let t = cx.soprano_theme().clone();
        let mut actions = Vec::new();
        let agent_name = self.agent_name.clone();
        let can_steer = self.session.borrow().supports_steering();
        if let Some((request, draft)) = self.draft() {
            if draft.index > 0 {
                actions.push(
                    Button::new("composer-previous", "Previous")
                        .size(ButtonSize::Sm)
                        .scale(t.chat_zoom_factor())
                        .on_click(cx.listener(|this, _, window, cx| this.previous_question(window, cx)))
                        .into_any_element(),
                );
            }
            let enabled = draft.can_advance(&request);
            actions.push(
                div()
                    .id("composer-answer")
                    .h(t.cz(28.0))
                    .px(t.cz(16.0))
                    .rounded(t.cz(14.0))
                    .bg(t.accent)
                    .flex()
                    .items_center()
                    .opacity(if enabled { 1.0 } else { 0.64 })
                    .when(enabled, |pill| {
                        pill.cursor_pointer()
                            .hover(|s| s.bg(t.accent.blend(t.background.opacity(0.1))))
                            .on_click(cx.listener(|this, _, window, cx| this.advance_question(window, cx)))
                    })
                    .child(text(
                        draft.button_title(&request),
                        text_size::BODY,
                        FontWeight::MEDIUM,
                        t.accent_foreground,
                        &t,
                    ))
                    .into_any_element(),
            );
            actions.extend(self.render_meter(cx));
            actions.extend(self.render_dictation(cx));
            if *self.session.borrow().phase() == ChatPhase::Working {
                let stopping = self.is_stopping();
                actions.push(primary_button(
                    ComposerPrimaryAction::Stop,
                    &agent_name,
                    can_steer,
                    stopping,
                    &t,
                    cx,
                ));
            }
            return actions;
        }
        actions.extend(self.render_meter(cx));
        actions.extend(self.render_dictation(cx));
        let action = self.primary_action(cx);
        let stopping = action == ComposerPrimaryAction::Stop && self.is_stopping();
        actions.push(primary_button(action, &agent_name, can_steer, stopping, &t, cx));
        actions
    }

    /// The microphone, where this computer has voice input.
    fn render_dictation(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let compact = self.chip_compaction() >= 2;
        self.dictation.update(cx, |dictation, _| dictation.set_layout(true, compact));
        self.dictation.read(cx).is_available().then(|| self.dictation.clone().into_any_element())
    }

    /// The context ring: a 16 px ring in a 28 px ghost button, the full muted track under an arc
    /// in foreground 70 % below 70 %, warning from 70 %, error from 90 %. Click opens its card.
    fn render_meter(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let reading = self.context_reading()?;
        let t = cx.soprano_theme().clone();
        let open = self.popover.as_ref().is_some_and(|p| p.kind == PopoverKind::Context);
        let tint = match reading.level() {
            ContextLevel::Normal => t.foreground.opacity(0.7),
            ContextLevel::Warning => t.approval,
            ContextLevel::Critical => t.failed,
        };
        let track = t.muted.opacity(0.25);
        let fraction = reading.clamped_fraction();
        let anchors = self.anchors.clone();
        let side = t.cz(16.0);
        Some(
            div()
                .id("composer-context")
                .relative()
                .size(t.cz(28.0))
                .rounded(t.cz(8.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(open, |button| button.bg(t.hover))
                .hover(|s| s.bg(t.hover))
                .tooltip(soprano_ui::tooltip(reading.tooltip()))
                .on_click(
                    cx.listener(|this, _, window, cx| this.toggle_popover(PopoverKind::Context, window, cx)),
                )
                .child(
                    canvas(move |bounds, _, _| anchors.meter.set(bounds), |_, _, _, _| {})
                        .absolute()
                        .size_full(),
                )
                .child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, _, window, _| {
                            let center = bounds.center();
                            let radius = f32::from(bounds.size.width) / 2.0 - 1.0;
                            let width = px(2.0);
                            let circle = |sweep: f32| {
                                let mut path = PathBuilder::stroke(width);
                                let start = point(center.x, center.y - px(radius));
                                path.move_to(start);
                                let steps = (sweep * 48.0).ceil().max(1.0) as usize;
                                for step in 1..=steps {
                                    let angle = -PI / 2.0 + 2.0 * PI * sweep * step as f32 / steps as f32;
                                    path.line_to(point(
                                        center.x + px(radius * angle.cos()),
                                        center.y + px(radius * angle.sin()),
                                    ));
                                }
                                path.build().ok()
                            };
                            if let Some(path) = circle(1.0) {
                                window.paint_path(path, track);
                            }
                            if fraction > 0.0
                                && let Some(path) = circle(fraction)
                            {
                                window.paint_path(path, tint);
                            }
                        },
                    )
                    .size(side),
                )
                .into_any_element(),
        )
    }

    // MARK: Slash menu

    /// The `/` command menu: a list above the composer; the editor keeps the keyboard and
    /// forwards ↑/↓, Return, Tab and Escape.
    pub(crate) fn render_slash_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.slash.clone()?;
        let t = cx.soprano_theme().clone();
        let commands = self.shown_commands();
        let has_candidates = !self.session.borrow().commands().is_empty();
        let empty = slash_empty_text(&self.agent_name, has_candidates, &menu.token.query);
        Some(
            div()
                .id("composer-slash-menu")
                .debug_selector(|| "composer-slash-menu".into())
                .absolute()
                .left_0()
                .right_0()
                .bottom_full()
                .mb(t.cz(6.0))
                .rounded(t.cz(8.0))
                .border_1()
                .border_color(t.border)
                .bg(t.popover)
                .shadow_lg()
                .p(t.cz(4.0))
                .max_h(t.cz(288.0))
                .overflow_y_scroll()
                .track_scroll(&self.slash_scroll)
                .occlude()
                .map(|list| {
                    if commands.is_empty() {
                        // Wraps: the message is longer than a narrow composer.
                        return list.child(
                            div().min_h(t.cz(28.0)).px(t.cz(8.0)).py(t.cz(4.0)).flex().items_center().child(
                                div()
                                    .debug_selector(|| "composer-slash-empty".into())
                                    .min_w_0()
                                    .font_family(UI_FONT_FAMILY)
                                    .text_size(t.cz(text_size::ROW))
                                    .text_color(t.muted)
                                    .child(empty),
                            ),
                        );
                    }
                    list.children(commands.into_iter().enumerate().map(|(index, command)| {
                        let highlighted = menu.highlighted == Some(index);
                        let insert = command.insert_text();
                        div()
                            .id(SharedString::from(format!("composer-command-{index}")))
                            .min_h(t.cz(28.0))
                            .px(t.cz(8.0))
                            .py(t.cz(4.0))
                            .rounded(t.cz(4.0))
                            .flex()
                            .flex_col()
                            .justify_center()
                            .cursor_pointer()
                            .when(highlighted, |row| row.bg(t.foreground.opacity(0.09)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.set_slash_highlight(index, cx);
                                }
                            }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_command(&insert, window, cx)
                            }))
                            .when_some(command.description.clone(), |row, tip| {
                                row.tooltip(soprano_ui::tooltip(tip))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .flex()
                                    .items_baseline()
                                    .gap(t.cz(6.0))
                                    .child(
                                        text(
                                            format!("/{}", command.name),
                                            text_size::BODY,
                                            FontWeight::MEDIUM,
                                            t.foreground,
                                            &t,
                                        )
                                        .flex_none(),
                                    )
                                    .when_some(command.hint.clone(), |title, hint| {
                                        title.child(
                                            text(hint, text_size::ROW, FontWeight::NORMAL, t.muted, &t)
                                                .min_w_0()
                                                .truncate(),
                                        )
                                    }),
                            )
                            .when_some(command.description.clone(), |row, description| {
                                row.child(
                                    div()
                                        .font_family(UI_FONT_FAMILY)
                                        .text_size(t.cz(text_size::SMALL))
                                        .text_color(t.muted)
                                        .truncate()
                                        .child(description),
                                )
                            })
                    }))
                })
                .into_any_element(),
        )
    }

    // MARK: @ Mention menu

    /// The `@` file-mention menu: floats above the composer; the editor keeps the keyboard and
    /// forwards ↑/↓, Return, Tab and Escape.
    pub(crate) fn render_mention_menu(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let cached = self.mention.as_ref()?;
        let menu = cached.menu.clone();
        let matches = cached.matches.clone();
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let empty = mention_empty_text(&menu.token.query, self.indexing_files());
        Some(
            div()
                .id("composer-mention-menu")
                .debug_selector(|| "composer-mention-menu".into())
                .absolute()
                .left_0()
                .right_0()
                .bottom_full()
                .mb(t.cz(6.0))
                .rounded(t.cz(8.0))
                .border_1()
                .border_color(t.border)
                .bg(t.popover)
                .shadow_lg()
                .p(t.cz(4.0))
                .max_h(t.cz(288.0))
                .overflow_y_scroll()
                .track_scroll(&self.mention_scroll)
                .occlude()
                .map(|list| {
                    if matches.is_empty() {
                        return list.child(
                            div().min_h(t.cz(28.0)).px(t.cz(8.0)).flex().items_center().child(text(
                                empty,
                                text_size::ROW,
                                FontWeight::NORMAL,
                                t.muted,
                                &t,
                            )),
                        );
                    }
                    list.children(matches.into_iter().enumerate().map(|(index, path)| {
                        let highlighted = menu.highlighted == Some(index);
                        let (name, parent) = split_mention_path(&path);
                        let name = name.to_owned();
                        let parent = parent.map(str::to_owned);
                        let icon_name = file_type_icon(&name);
                        let insert = path;
                        div()
                            .id(SharedString::from(format!("composer-mention-{index}")))
                            .min_h(t.cz(28.0))
                            .px(t.cz(8.0))
                            .py(t.cz(4.0))
                            .rounded(t.cz(4.0))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(t.cz(8.0))
                            .cursor_pointer()
                            .when(highlighted, |row| row.bg(t.foreground.opacity(0.09)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.set_mention_highlight(index, cx);
                                }
                            }))
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_mention(&insert, window, cx);
                            }))
                            .child(icon(icon_name).size(13.0 * zoom).color(t.muted))
                            .child(text(name, text_size::ROW, FontWeight::MEDIUM, t.foreground, &t))
                            .when_some(parent, |row, parent| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(UI_FONT_FAMILY)
                                        .text_size(t.cz(text_size::SMALL))
                                        .text_color(t.muted)
                                        .child(parent),
                                )
                            })
                    }))
                })
                .into_any_element(),
        )
    }
}

/// The muted single row of the `@` menu when no file is listed: while the folder's files are
/// still being listed, that rather than "no files".
pub(crate) fn mention_empty_text(query: &str, indexing: bool) -> String {
    if indexing {
        "Indexing files…".to_owned()
    } else if query.is_empty() {
        "No files found in this folder.".to_owned()
    } else {
        format!("No files match “@{query}”")
    }
}

fn text(
    content: impl Into<SharedString>,
    size: f32,
    weight: FontWeight,
    color: Hsla,
    t: &SopranoTheme,
) -> gpui::Div {
    div()
        .font_family(UI_FONT_FAMILY)
        .text_size(t.cz(size))
        .font_weight(weight)
        .text_color(color)
        .whitespace_nowrap()
        .child(content.into())
}

fn plan_step(entry: &AgentChatPlanEntry, t: &SopranoTheme) -> impl IntoElement {
    let (mark, mark_color, color) = match entry.status {
        PlanEntryStatus::Completed => (IconName::CircleCheck, t.done, t.muted),
        PlanEntryStatus::InProgress => (IconName::CircleDashed, t.working, t.foreground),
        PlanEntryStatus::Pending => (IconName::Circle, t.muted.opacity(0.7), t.muted),
    };
    div()
        .flex()
        .items_start()
        .gap(t.cz(8.0))
        .py(t.cz(1.0))
        .child(
            div()
                .pl(t.cz(2.0))
                .pt(t.cz(2.0))
                .w(t.cz(18.0))
                .child(icon(mark).size(12.0 * t.chat_zoom_factor()).color(mark_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .font_family(UI_FONT_FAMILY)
                .text_size(t.cz(text_size::ROW))
                .text_color(color)
                .line_clamp(2)
                .child(entry.content.clone()),
        )
}

fn approval_icon(kind: soprano_agents::ApprovalKind) -> IconName {
    match kind {
        soprano_agents::ApprovalKind::Command => IconName::Terminal,
        soprano_agents::ApprovalKind::FileChange => IconName::SquarePen,
        soprano_agents::ApprovalKind::FileRead => IconName::Eye,
        soprano_agents::ApprovalKind::Other => IconName::ShieldQuestionMark,
    }
}

/// The radio of a question option: outline circle, accent dot when checked (rounded square for
/// multiple choice).
fn radio_mark(checked: bool, multiple: bool, t: &SopranoTheme) -> impl IntoElement {
    let fill = if checked {
        t.accent
    } else if t.is_dark() {
        t.input.opacity(0.32)
    } else {
        t.background
    };
    div()
        .size(t.cz(16.0))
        .rounded(t.cz(if multiple { 4.0 } else { 8.0 }))
        .border_1()
        .border_color(if checked { t.accent } else { t.input })
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |mark| mark.child(div().size(t.cz(6.0)).rounded(t.cz(3.0)).bg(t.accent_foreground)))
}

/// A borderless footer chip (h28, 14 medium, foreground 80 %, muted icon); hover or open fills it.
fn chip(
    id: &'static str,
    title: Option<String>,
    leading: Option<AnyElement>,
    mutes_title: bool,
    open: bool,
    enabled: bool,
    t: &SopranoTheme,
) -> gpui::Stateful<gpui::Div> {
    let rest = if mutes_title { t.muted } else { t.foreground.opacity(0.8) };
    let text_color = if open { t.foreground } else { rest };
    let text_color = if enabled { text_color } else { text_color.opacity(0.64) };
    div()
        .id(id)
        .relative()
        .min_w_0()
        .h(t.cz(28.0))
        .pl(t.cz(7.0))
        .pr(t.cz(8.0))
        .rounded(t.cz(8.0))
        .flex()
        .items_center()
        .gap(t.cz(6.0))
        .when(open, |chip| chip.bg(t.hover))
        .when(enabled, |chip| chip.cursor_pointer().hover(|s| s.bg(t.hover).text_color(t.foreground)))
        .font_family(UI_FONT_FAMILY)
        .text_size(t.cz(text_size::BODY))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .children(leading)
        .when_some(title, |chip, title| {
            chip.child(div().min_w_0().whitespace_nowrap().truncate().child(title))
        })
}

/// The round button's fill, hover fill and glyph color.
pub(crate) fn primary_colors(
    action: ComposerPrimaryAction,
    stopping: bool,
    t: &SopranoTheme,
) -> (Hsla, Hsla, Hsla) {
    match action {
        ComposerPrimaryAction::SendDisabled => {
            (t.foreground.opacity(0.12), t.foreground.opacity(0.12), t.muted)
        }
        ComposerPrimaryAction::Stop => (
            t.failed.opacity(if stopping { 0.45 } else { 0.9 }),
            t.failed.opacity(if stopping { 0.45 } else { 1.0 }),
            t.solid_foreground,
        ),
        _ => (t.accent, t.accent.blend(t.background.opacity(0.1)), t.accent_foreground),
    }
}

/// The round primary button: send (arrow up), steer, queue, stop (dimmed while stopping), or
/// restart once the agent stopped.
fn primary_button(
    action: ComposerPrimaryAction,
    agent_name: &str,
    can_steer: bool,
    stopping: bool,
    t: &SopranoTheme,
    cx: &mut Context<ComposerView>,
) -> AnyElement {
    let enabled = action != ComposerPrimaryAction::SendDisabled && !stopping;
    let tip = if stopping { "Stopping…".to_owned() } else { action.tooltip(agent_name, can_steer) };
    let (fill, hover_fill, foreground) = primary_colors(action, stopping, t);
    let icon_size = 14.0 * t.chat_zoom_factor();
    let glyph: AnyElement = match action {
        ComposerPrimaryAction::Send | ComposerPrimaryAction::SendDisabled => {
            icon(IconName::ArrowUp).size(icon_size).color(foreground).into_any_element()
        }
        ComposerPrimaryAction::Stop => {
            div().size(t.cz(8.0)).rounded(t.cz(1.5)).bg(foreground).into_any_element()
        }
        ComposerPrimaryAction::Steer => {
            icon(IconName::Redo2).size(icon_size).color(foreground).into_any_element()
        }
        ComposerPrimaryAction::Queue => {
            icon(IconName::ListPlus).size(icon_size).color(foreground).into_any_element()
        }
        ComposerPrimaryAction::Restart => {
            icon(IconName::RefreshCw).size(icon_size).color(foreground).into_any_element()
        }
    };
    div()
        .id("composer-primary")
        .debug_selector(|| "composer-primary".into())
        .flex_none()
        .size(t.cz(32.0))
        .rounded(t.cz(16.0))
        .bg(fill)
        .flex()
        .items_center()
        .justify_center()
        .tooltip(soprano_ui::tooltip(tip))
        .when(enabled, |button| {
            button.cursor_pointer().hover(|s| s.bg(hover_fill)).on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    let alternate = crate::keys::holds_command(&event.modifiers());
                    this.primary_clicked(action, alternate, window, cx)
                },
            ))
        })
        .child(glyph)
        .into_any_element()
}
