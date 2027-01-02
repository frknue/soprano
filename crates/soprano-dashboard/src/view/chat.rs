//! The chat column (Soprano Agents' chat): the 52 px header naming project and thread with
//! where it runs and what can be done with it, the conversation in the centered lane, and
//! the floating composer; or, for a new thread, the headline that picks its project over
//! the composer in the middle of the column.

use std::rc::Rc;

use gpui::{
    Anchor, AnyElement, Context, ExternalPaths, FontWeight, InteractiveElement, IntoElement, MouseDownEvent,
    ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, anchored, deferred,
    div, img, point, prelude::*,
};
use gpui_component::input::Textarea;
use soprano_chat_ui::agent_glyph;
use soprano_chat_ui::composer::EDITOR_LINE_HEIGHT;
use soprano_chat_ui::mentions::{BranchTrigger, render_composer_context_bar, split_mention_path};
use soprano_chat_ui::widgets::text_size;
use soprano_ui::button::IconButton;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::status::{StatusPill, StatusPillSpec};
use soprano_ui::tooltip::tooltip;
use soprano_ui::{IconName, Monogram, SopranoTheme, file_type_icon, icon};

use super::{AgentDashboard, DashboardEvent, Draft, TOPBAR_HEIGHT, drag_region, measure};
use crate::attachments::{self, Attachment};
use crate::state::{self, Controls, DashboardEntry, ThreadOption};

/// An attached image's thumbnail, and the ✕ that takes an attachment out again.
const THUMBNAIL_SIZE: f32 = 56.0;
const REMOVE_SIZE: f32 = 18.0;

impl AgentDashboard {
    pub(super) fn render_chat(
        &mut self,
        theme: &SopranoTheme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (gutter, lane) = self.lane(theme);
        self.timeline.update(cx, |timeline, cx| timeline.set_bottom_inset(theme.cz(16.0), cx));
        let controls = self.controls();
        self.sync_mention_menu(window, cx);
        let composer = div().w(theme.cz(lane)).child(self.render_composer(theme, cx));
        let body: AnyElement = match (&self.draft, self.selected(), self.selected_settled()) {
            // A new thread: headline and composer in the middle of the column.
            (Some(draft), _, _) => div()
                .id("agent-dashboard-draft")
                .debug_selector(|| "agent-dashboard-draft".into())
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .items_center()
                .justify_center()
                .px(theme.cz(gutter))
                .pb(theme.z(TOPBAR_HEIGHT))
                .child(self.render_hero(draft, theme, cx))
                .child(composer)
                .into_any_element(),
            (None, Some(_), _) | (None, _, Some(_)) => div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .overflow_hidden()
                        .child(self.timeline.clone().cached(soprano_ui::fill_style())),
                )
                .child(
                    div()
                        .flex_none()
                        .w_full()
                        .pt(theme.cz(8.))
                        .pb(theme.cz(gutter))
                        .px(theme.cz(gutter))
                        .bg(theme.background)
                        .flex()
                        .justify_center()
                        .child(composer),
                )
                .into_any_element(),
            // Nothing to show and nothing to start a thread with.
            (None, None, None) => div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .child("No agent is set up to start a thread with.")
                .into_any_element(),
        };
        let _ = window;
        div()
            .id("agent-dashboard-detail")
            .debug_selector(|| "agent-dashboard-detail".into())
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(measure(&self.column_bounds))
            .child(self.render_header(controls, theme, cx))
            .child(body)
    }

    /// `[SA] project / Title  ◌ Working 2m … ▢ ~/git/shop ⑂ branch [≡][↻][■][↗]`; the band
    /// moves the window.
    fn render_header(
        &self,
        controls: Controls,
        theme: &SopranoTheme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let header = drag_region(div().id("agent-dashboard-header"))
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(theme.z(12.))
            .h(theme.z(TOPBAR_HEIGHT))
            .pl(theme.z(20.))
            .pr(theme.z(12.))
            .font_weight(FontWeight::MEDIUM);
        if self.draft.is_none()
            && let Some(settled) = self.selected_settled()
        {
            let project = settled.project();
            let title = settled.display_title();
            let remove_id = settled.id.clone();
            return header
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(theme.z(12.))
                        .when(!project.is_empty(), |crumbs| {
                            crumbs
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .gap(theme.z(6.))
                                        .max_w(theme.z(180.))
                                        .text_color(theme.muted)
                                        .child(Monogram::new(project.clone()).size(14.))
                                        .child(div().min_w_0().truncate().child(project)),
                                )
                                .child(div().flex_none().text_color(theme.muted).child("/"))
                        })
                        .child(div().min_w_0().truncate().child(title))
                        .child(
                            div()
                                .flex_none()
                                .font_weight(FontWeight::NORMAL)
                                .child(StatusPill::new(Some(StatusPillSpec::SETTLED))),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(theme.z(4.))
                        .child(
                            IconButton::new("agent-dashboard-reopen-settled", IconName::RotateCcw)
                                .icon_size(14.)
                                .tooltip("Reopen thread (⇧⌘S)")
                                .on_click(cx.listener(|this, _, _, cx| this.settle_or_reopen_selected(cx))),
                        )
                        .child(
                            IconButton::new("agent-dashboard-remove-settled", IconName::Trash)
                                .icon_size(14.)
                                .tooltip("Remove from Settled (stays in History)")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.selected_settled_id = None;
                                    this.reopening_settled_id = None;
                                    this.clear_composer(window, cx);
                                    window.focus(&this.focus, cx);
                                    cx.emit(DashboardEvent::RemoveSettled(remove_id.clone()));
                                    cx.notify();
                                })),
                        ),
                );
        }
        let entry = match (&self.draft, self.selected()) {
            (None, Some(entry)) => entry,
            _ => return header.child(div().flex_1().min_w_0().truncate().child("New thread")),
        };
        let breadcrumb = div()
            .id("agent-dashboard-title")
            .flex()
            .flex_row()
            // The title keeps its room; the location chip gives way first.
            .flex_shrink(1.)
            .min_w_0()
            .items_center()
            .gap(theme.z(12.))
            .tooltip(tooltip(entry.title()))
            .when(!entry.project.is_empty(), |crumbs| {
                crumbs
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_none()
                            .items_center()
                            .gap(theme.z(6.))
                            .max_w(theme.z(180.))
                            .text_color(theme.muted)
                            .child(Monogram::new(entry.project.clone()).size(14.))
                            .child(div().min_w_0().truncate().child(entry.project.clone())),
                    )
                    .child(div().flex_none().text_color(theme.muted).child("/"))
            })
            .child(div().min_w_0().truncate().child(entry.title()))
            .child(
                div()
                    .flex_none()
                    .font_weight(FontWeight::NORMAL)
                    .child(StatusPill::new(entry.pill()).relative_to(Some(entry.since)).now(self.now)),
            );
        let detailed = self.timeline.read(cx).is_detailed();
        let button = |selector: &'static str, button: IconButton| {
            div().debug_selector(move || selector.into()).child(button)
        };
        let (sub_total, sub_running) = self.subagent_counts(cx);
        let subagents_button = {
            let hover = theme.hover;
            let open = self.drawer_open;
            div()
                .id("agent-dashboard-subagents-toggle")
                .debug_selector(|| "agent-dashboard-subagents-toggle".into())
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(theme.z(5.))
                .h(theme.z(28.))
                .px(theme.z(7.))
                .rounded(theme.z(6.))
                .bg(if open { theme.selected } else { gpui::transparent_black() })
                .text_size(theme.z(11.5))
                .text_color(if open { theme.foreground } else { theme.muted })
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(tooltip("Toggle subagents & orchestration panel (⇧⌘B)"))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| this.toggle_subagent_drawer(cx)))
                .child(icon(IconName::SUBAGENT).size(14.).color(if sub_running > 0 {
                    theme.working
                } else if open {
                    theme.foreground
                } else {
                    theme.muted
                }))
                .when(sub_total > 0, |btn| {
                    btn.child(
                        div()
                            .text_color(if sub_running > 0 { theme.working } else { theme.muted })
                            .font_weight(if sub_running > 0 {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .child(sub_total.to_string()),
                    )
                })
        };
        let buttons = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(theme.z(4.))
            .child(subagents_button)
            .child(button(
                "agent-dashboard-details",
                IconButton::new("agent-dashboard-details", IconName::ListChecks)
                    .icon_size(14.)
                    .selected(detailed && controls.details)
                    .disabled(!controls.details)
                    .tooltip("Show thinking, full commands and output (O)")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_details(cx))),
            ))
            .child(button(
                "agent-dashboard-restart",
                IconButton::new("agent-dashboard-restart", IconName::RotateCcw)
                    .icon_size(14.)
                    .disabled(!controls.restart)
                    .tooltip("Restart the agent")
                    .on_click(
                        cx.listener(|this, _, _, cx| this.emit_for_selection(DashboardEvent::Restart, cx)),
                    ),
            ))
            .child(button(
                "agent-dashboard-settle",
                IconButton::new("agent-dashboard-settle", IconName::CircleCheck)
                    .icon_size(14.)
                    .disabled(!entry.entry.owns_tab || entry.entry.machine.is_some())
                    .tooltip("Settle thread (⇧⌘S)")
                    .on_click(cx.listener(|this, _, _, cx| this.settle_or_reopen_selected(cx))),
            ))
            .child(button(
                "agent-dashboard-stop",
                IconButton::new("agent-dashboard-stop", IconName::STOP)
                    .icon_size(13.)
                    .disabled(!controls.stop)
                    .tooltip("Stop the agent")
                    .on_click(
                        cx.listener(|this, _, _, cx| this.emit_for_selection(DashboardEvent::Stop, cx)),
                    ),
            ))
            .child(button(
                "agent-dashboard-open",
                IconButton::new("agent-dashboard-open", IconName::ExternalLink)
                    .icon_size(14.)
                    .disabled(!controls.open)
                    .tooltip("Open in its window (Return)")
                    .on_click(
                        cx.listener(|this, _, _, cx| this.emit_for_selection(DashboardEvent::Open, cx)),
                    ),
            ));
        header
            .child(breadcrumb)
            .child(div().flex_1())
            .children(self.render_location(entry, theme, cx))
            .child(buttons)
    }

    /// Where the thread runs: its folder and, off the default branch, its branch. A click
    /// opens it in its window.
    fn render_location(
        &self,
        entry: &DashboardEntry,
        theme: &SopranoTheme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let path = entry.abbreviated_path(&self.host.home)?;
        let (hover, foreground) = (theme.hover, theme.foreground);
        let folder = if entry.entry.machine.is_some() { IconName::Server } else { IconName::Folder };
        Some(
            div()
                .id("agent-dashboard-location")
                .debug_selector(|| "agent-dashboard-location".into())
                .flex()
                .flex_row()
                .flex_shrink(1000.)
                .overflow_hidden()
                .min_w_0()
                .max_w(theme.z(320.))
                .items_center()
                .gap(theme.z(4.))
                .h(theme.z(28.))
                .px(theme.z(8.))
                .rounded(theme.z(6.))
                .text_size(theme.z(text_size::SMALL))
                .text_color(theme.muted)
                .cursor_pointer()
                .hover(move |chip| chip.bg(hover).text_color(foreground))
                .tooltip(tooltip(entry.location_tooltip(&self.host.home)))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, _, cx| this.emit_for_selection(DashboardEvent::Open, cx)))
                .child(icon(folder).size(12.).color(theme.muted))
                .child(div().min_w_0().truncate().child(path))
                .children(entry.entry.branch.clone().map(|branch| {
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(theme.z(4.))
                        .ml(theme.z(6.))
                        .max_w(theme.z(160.))
                        .child(icon(IconName::GitBranch).size(11.).color(theme.muted))
                        .child(div().min_w_0().truncate().child(branch))
                })),
        )
    }

    /// "What should we build in storefront?" — the project's name opens the picker — over
    /// where the thread's tab will go.
    fn render_hero(&self, draft: &Draft, theme: &SopranoTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let foreground = theme.foreground;
        let project = div()
            .id("agent-dashboard-draft-project")
            .debug_selector(|| "agent-dashboard-draft-project".into())
            .flex()
            .flex_row()
            .flex_shrink(1.)
            .min_w_0()
            .items_center()
            .gap(theme.z(6.))
            .ml(theme.z(7.))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .border_b_1()
            .border_color(gpui::transparent_black())
            .hover(move |name| name.border_color(foreground.opacity(0.6)))
            .tooltip(tooltip("Choose a project"))
            .on_click(cx.listener(|this, _, window, cx| this.open_project_picker(window, cx)))
            .child(div().min_w_0().truncate().child(draft.project.name.clone()))
            .child(icon(IconName::ChevronDown).size(14.).color(theme.muted));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .gap(theme.z(8.))
            .max_w_full()
            .mb(theme.z(24.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .max_w_full()
                    .text_size(theme.z(24.))
                    .child(div().flex_none().child("What should we build in"))
                    .child(project)
                    .child(div().flex_none().child("?")),
            )
            .child(
                div()
                    .id("agent-dashboard-draft-destination")
                    .text_color(theme.muted)
                    .font_weight(FontWeight::MEDIUM)
                    .child(state::draft_destination(draft.window_title.as_deref())),
            )
    }

    /// The floating composer: what the message brings along, the editor over the `+` attach
    /// button, hint, the agent and model chip and the round send button, plus Orca's
    /// host/folder/branch strip underneath and `@` file-mention popup above.
    fn render_composer(&self, theme: &SopranoTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let enabled = self.composer_enabled();
        let can_send =
            enabled && attachments::message_text(&self.editor.read(cx).value(), &self.attachments).is_some();
        let (hint, failed) = match self.dictation.read(cx).error() {
            Some(error) => (error.to_owned(), true),
            None => self.composer_hint(),
        };
        self.dictation.update(cx, |dictation, _| dictation.set_layout(enabled, false));
        let microphone = self.dictation.read(cx).is_available().then(|| self.dictation.clone());
        let can_send = can_send || self.dictation.read(cx).is_active();
        let dashboard = cx.entity().downgrade();
        let accent = theme.accent;
        let hover = theme.hover;
        let attach_button = div()
            .id("agent-dashboard-attach")
            .debug_selector(|| "agent-dashboard-attach".into())
            .size(theme.z(28.))
            .rounded(theme.z(8.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .tooltip(tooltip("Attach files"))
            .when(enabled, |button| {
                button
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(|this, _, window, cx| this.open_file_picker(window, cx)))
            })
            .when(!enabled, |button| button.opacity(0.45))
            .child(icon(IconName::Plus).size(15.).color(theme.muted));
        let card = div()
            .id("agent-dashboard-composer")
            .debug_selector(|| "agent-dashboard-composer".into())
            .relative()
            .w_full()
            .rounded(theme.z(16.))
            .border_1()
            .border_color(theme.foreground.opacity(if theme.is_dark() { 0.05 } else { 0.08 }))
            // Opaque: without a blur behind it, the conversation would read through the
            // card and run into what is typed.
            .bg(theme.popover)
            .when(!theme.is_dark(), |surface| surface.shadow_sm())
            .flex()
            .flex_col()
            .overflow_hidden()
            // The card floats over the conversation: a click into it must not also land on
            // the turn underneath, which would take the keyboard back from the editor.
            .block_mouse_except_scroll()
            .when(enabled, |card| {
                card.drag_over::<ExternalPaths>(move |card, _, _, _| card.border_color(accent)).on_drop(
                    cx.listener(|this, dropped: &ExternalPaths, window, cx| {
                        this.attach_files(dropped.paths().iter().cloned(), cx);
                        this.focus_composer(window, cx);
                    }),
                )
            })
            .children(self.render_attachments(theme, cx))
            .child(
                div()
                    .px(theme.cz(16.))
                    .pt(theme.cz(16.))
                    .pb(theme.cz(8.))
                    .text_size(theme.cz(text_size::BODY))
                    .text_color(theme.foreground)
                    .line_height(theme.cz(EDITOR_LINE_HEIGHT))
                    .capture_action(cx.listener(Self::on_enter))
                    .child(
                        Textarea::new(&self.editor)
                            .appearance(false)
                            .bordered(false)
                            .text_size(theme.cz(text_size::BODY))
                            .line_height(theme.cz(EDITOR_LINE_HEIGHT))
                            // A composer that cannot send steps back; the hint says why.
                            .disabled(!enabled)
                            .on_paste(move |clipboard, _, cx| {
                                dashboard.update(cx, |this, cx| this.paste(clipboard, cx)).unwrap_or(false)
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(theme.z(4.))
                    .h(theme.z(32.))
                    .mx(theme.z(8.))
                    .mb(theme.z(8.))
                    .child(attach_button)
                    .child(
                        div()
                            .id("agent-dashboard-composer-hint")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_size(theme.z(text_size::SMALL))
                            .text_color(if failed { theme.failed } else { theme.muted })
                            .child(hint),
                    )
                    .children(self.render_model_chip(theme, cx))
                    .children(microphone)
                    .child(div().ml(theme.z(4.)).child(send_button(can_send, theme, cx))),
            );
        div()
            .relative()
            .w_full()
            .child(card)
            .children(render_composer_context_bar(
                "agent-dashboard-composer-context",
                &self.composer_context,
                |v| theme.z(v),
                1.0,
                theme,
                self.can_switch_branch().then(|| {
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
            .children(self.render_mention_menu(theme, cx))
    }

    /// The `@` file-mention popup floating above the dashboard composer.
    fn render_mention_menu(&self, theme: &SopranoTheme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = &self.mention.as_ref()?.menu;
        let matches = self.shown_mentions();
        let empty = if menu.token.query.is_empty() {
            "No files found in this folder.".to_owned()
        } else {
            format!("No files match “@{}”", menu.token.query)
        };
        Some(
            div()
                .id("agent-dashboard-mention-menu")
                .debug_selector(|| "agent-dashboard-mention-menu".into())
                .absolute()
                .left_0()
                .right_0()
                .bottom_full()
                .mb(theme.z(6.))
                .rounded(theme.z(8.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .shadow_lg()
                .p(theme.z(4.))
                .max_h(theme.z(288.))
                .overflow_y_scroll()
                .track_scroll(&self.mention_scroll)
                .occlude()
                .map(|list| {
                    if matches.is_empty() {
                        return list.child(
                            div()
                                .min_h(theme.z(28.))
                                .px(theme.z(8.))
                                .flex()
                                .items_center()
                                .font_family(UI_FONT_FAMILY)
                                .text_size(theme.z(text_size::ROW))
                                .text_color(theme.muted)
                                .child(empty),
                        );
                    }
                    list.children(matches.iter().enumerate().map(|(index, path)| {
                        let highlighted = menu.highlighted == Some(index);
                        let (name, parent) = split_mention_path(path);
                        let name = name.to_owned();
                        let parent = parent.map(str::to_owned);
                        let icon_name = file_type_icon(&name);
                        let insert = path.clone();
                        div()
                            .id(SharedString::from(format!("agent-dashboard-mention-{index}")))
                            .min_h(theme.z(28.))
                            .px(theme.z(8.))
                            .py(theme.z(4.))
                            .rounded(theme.z(4.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(theme.z(8.))
                            .cursor_pointer()
                            .when(highlighted, |row| row.bg(theme.foreground.opacity(0.09)))
                            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                                if *hovered {
                                    this.set_mention_highlight(index, cx);
                                }
                            }))
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_mention(&insert, window, cx);
                            }))
                            .child(icon(icon_name).size(13.).color(theme.muted))
                            .child(
                                div()
                                    .flex_none()
                                    .font_family(UI_FONT_FAMILY)
                                    .text_size(theme.z(text_size::ROW))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.foreground)
                                    .child(name),
                            )
                            .when_some(parent, |row, parent| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(UI_FONT_FAMILY)
                                        .text_size(theme.z(text_size::SMALL))
                                        .text_color(theme.muted)
                                        .child(parent),
                                )
                            })
                    }))
                })
                .into_any_element(),
        )
    }

    /// What the message brings along, over the editor: images as thumbnails, other files by
    /// name, each with a ✕ that takes it out again.
    fn render_attachments(
        &self,
        theme: &SopranoTheme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if self.attachments.is_empty() {
            return None;
        }
        let items = self.attachments.iter().enumerate().map(|(index, attachment)| {
            let remove = remove_button(index, attachment, theme, cx);
            let item = div()
                .id(("agent-dashboard-attachment", index))
                .relative()
                .flex_none()
                .rounded(theme.z(8.))
                .overflow_hidden()
                .tooltip(tooltip(attachment.name()));
            if attachment.is_image() {
                item.size(theme.z(THUMBNAIL_SIZE))
                    .border_1()
                    .border_color(theme.border)
                    .child(img(attachment.path.clone()).size_full().object_fit(ObjectFit::Cover))
                    .child(div().absolute().top(theme.z(3.)).right(theme.z(3.)).child(remove))
            } else {
                let name = attachment.name();
                item.flex()
                    .flex_row()
                    .items_center()
                    .gap(theme.z(6.))
                    .h(theme.z(28.))
                    .max_w(theme.z(240.))
                    .pl(theme.z(8.))
                    .pr(theme.z(5.))
                    .bg(theme.hover)
                    .text_size(theme.z(text_size::SMALL))
                    .child(icon(file_type_icon(&name)).size(14.).color(theme.muted))
                    .child(div().min_w_0().truncate().child(name))
                    .child(remove)
            }
        });
        Some(
            div()
                .id("agent-dashboard-attachments")
                .debug_selector(|| "agent-dashboard-attachments".into())
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(theme.z(8.))
                .px(theme.z(16.))
                .pt(theme.z(14.))
                .children(items),
        )
    }

    /// Who the composer writes to, as one chip like the chat's: the agent's logo, its model and
    /// how hard that thinks; the agent's name while no model is known. A click opens the picker
    /// where there is something to pick.
    fn render_model_chip(
        &self,
        theme: &SopranoTheme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (profile_id, agent_name) = self.composer_agent()?;
        let options = self.composer_options();
        let label = |kind: ThreadOption| kind.of(options).map(|option| kind.label(option));
        let (model, effort) = (label(ThreadOption::Model), label(ThreadOption::Thinking));
        let tip = [Some(agent_name.clone()), model.clone(), effort.clone()]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let (pickable, open) = (self.can_pick_model(), self.model_picker.is_some());
        // A stopped thread's settings step back; an agent without any just names itself.
        let stopped = !pickable && (model.is_some() || effort.is_some());
        let (hover, foreground) = (theme.hover, theme.foreground);
        let muted = if open { foreground } else { theme.muted };
        let glyph = agent_glyph(&profile_id, 14., muted, &theme.without_chat_zoom());
        Some(
            div()
                .id("agent-dashboard-model")
                .debug_selector(|| "agent-dashboard-model".into())
                .relative()
                .flex()
                .flex_row()
                .items_center()
                .gap(theme.z(6.))
                .h(theme.z(28.))
                .pl(theme.z(7.))
                .pr(theme.z(8.))
                // The model's name gives way first in a narrow composer.
                .min_w(theme.z(64.))
                .rounded(theme.z(8.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if open { foreground } else { foreground.opacity(0.8) })
                .tooltip(tooltip(tip))
                .child(measure(&self.model_chip_bounds))
                .when(open, |chip| chip.bg(hover))
                .when(stopped, |chip| chip.opacity(0.55))
                .when(pickable, |chip| {
                    chip.cursor_pointer()
                        .hover(move |chip| chip.bg(hover).text_color(foreground))
                        .on_click(cx.listener(|this, _, window, cx| this.toggle_model_picker(window, cx)))
                })
                .child(glyph)
                .child(div().min_w_0().truncate().child(SharedString::from(model.unwrap_or(agent_name))))
                .when_some(effort, |chip, effort| {
                    chip.child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .text_color(muted)
                            .child(SharedString::from(effort)),
                    )
                })
                .when(pickable, |chip| chip.child(icon(IconName::ChevronDown).size(11.).color(theme.muted))),
        )
    }

    /// The open model picker, over the right end of its chip.
    pub(super) fn render_model_picker(
        &self,
        theme: &SopranoTheme,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (picker, _) = self.model_picker.as_ref()?;
        let context = self.model_picker_context(cx);
        picker.update(cx, |picker, _| picker.set_context(context));
        let chip = self.model_chip_bounds.get();
        let card = div()
            .id("agent-dashboard-model-picker")
            // A press on the chip is the chip's: it toggles the picker closed.
            .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                if !chip.contains(&event.position) {
                    this.close_model_picker(window, cx);
                }
            }))
            .occlude()
            .rounded(theme.z(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.popover)
            .shadow_lg()
            .overflow_hidden()
            .child(picker.clone());
        Some(
            deferred(
                anchored()
                    .position(point(chip.right(), chip.top() - theme.z(6.)))
                    .anchor(Anchor::BottomRight)
                    .snap_to_window_with_margin(theme.z(8.))
                    .child(card),
            )
            .with_priority(1),
        )
    }
}

/// The ✕ on an attachment: a small disc that stays readable over a thumbnail.
fn remove_button(
    index: usize,
    attachment: &Attachment,
    theme: &SopranoTheme,
    cx: &mut Context<AgentDashboard>,
) -> impl IntoElement + use<> {
    let (rest, hover) = (theme.background.opacity(0.8), theme.background);
    div()
        .id(("agent-dashboard-attachment-remove", index))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(theme.z(REMOVE_SIZE))
        .rounded(theme.z(REMOVE_SIZE / 2.))
        .bg(rest)
        .cursor_pointer()
        .hover(move |button| button.bg(hover))
        .tooltip(tooltip(format!("Remove {}", attachment.name())))
        .on_click(cx.listener(move |this, _, _, cx| this.remove_attachment(index, cx)))
        .child(icon(IconName::X).size(10.).color(theme.foreground))
}

/// The composer's round send button: the accent disc while there is something to send, faint
/// otherwise.
fn send_button(can_send: bool, theme: &SopranoTheme, cx: &mut Context<AgentDashboard>) -> impl IntoElement {
    let (fill, glyph) = if can_send {
        (theme.accent, theme.accent_foreground)
    } else {
        (theme.foreground.opacity(0.12), theme.muted)
    };
    let hover = theme.accent.blend(theme.background.opacity(0.1));
    div()
        .id("agent-dashboard-send")
        .debug_selector(|| "agent-dashboard-send".into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(theme.z(32.))
        .rounded(theme.z(16.))
        .bg(fill)
        .tooltip(tooltip("Send (Return)"))
        .when(can_send, |button| {
            button
                .cursor_pointer()
                .hover(move |button| button.bg(hover))
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        })
        .child(icon(IconName::ArrowUp).size(14.).color(glyph))
}
