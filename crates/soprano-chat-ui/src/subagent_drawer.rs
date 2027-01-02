//! Side-by-side Subagents & Orchestration drawer (T3-style):
//! - Top tab bar: `Subagents` list tab + open subagent detail tabs + `+` manual delegate + expand/close.
//! - List view: provider icon + status dot, title, live duration, model, git branch, verdict/activity
//!   preview, relative age, and footer status summary (`19 done · 1 failed · 2 stopped · 22 subagents`).
//! - Detail view: back button, title, status & duration, meta strip (role/branch/worktree), full
//!   live streaming [`TimelineView`], and an interactive follow-up composer for orchestrated subagents.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use chrono::Utc;
use gpui::{
    AnyElement, Bounds, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div, prelude::*, px,
};
use gpui_component::input::{Enter, Input, InputState, Textarea, TextareaState};
use soprano_agents::{AgentTimeline, ChatThread, Date, SubagentSnapshot};
use soprano_types::SubagentState;
use soprano_ui::button::IconButton;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::tooltip::tooltip;
use soprano_ui::{ActiveSopranoTheme, Icon, IconName, SopranoTheme, agent_icon_stem, fill_style, icon};

use crate::composer_logic::{AvailableChatAgent, ContextMeterReading};
use crate::source::{SessionSource, SharedSession, TimelineSource, TranscriptSource};
use crate::timeline_view::TimelineView;
use crate::widgets::text_size;

/// Default, expanded, minimum, and maximum widths in logical pixels.
pub const DEFAULT_DRAWER_WIDTH: f32 = 380.0;
const EXPANDED_DRAWER_WIDTH: f32 = 560.0;
const MIN_DRAWER_WIDTH: f32 = 300.0;
const MAX_DRAWER_WIDTH: f32 = 760.0;
const HANDLE_WIDTH: f32 = 6.0;

/// Events emitted by [`SubagentDrawer`] for its host (`AgentDashboard` or `ChatView`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentDrawerEvent {
    /// User clicked a subagent row to open its detail tab; host should call [`SubagentDrawer::open_subagent`]
    /// with its live session (if orchestrated) or native transcript, and pin it if native.
    OpenRequested(String),
    /// Active inspected subagent changed (`Some(id)` when switching to an open detail tab, `None` on list).
    InspectChanged(Option<String>),
    /// User submitted the inline `+` manual delegation form.
    Delegate {
        provider: String,
        model: Option<String>,
        thinking: Option<String>,
        title: Option<String>,
        task: String,
        worktree: bool,
    },
    /// User sent a follow-up message in an orchestrated subagent's detail composer.
    SendFollowUp { task_id: String, message: String },
    /// User clicked Stop on a running orchestrated subagent.
    Cancel { task_id: String },
    /// User clicked the close button on the drawer.
    CloseDrawer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DrawerTab {
    List,
    Detail(String),
    NewDelegate,
}

struct OpenDetailTab {
    id: String,
    title: String,
    profile_id: Option<String>,
    timeline: Entity<TimelineView>,
    /// Used for native CLI subagents (read-only transcript).
    transcript_source: Option<Rc<TranscriptSource>>,
    /// Used for live Soprano-orchestrated subagents.
    live_session: Option<SharedSession>,
    /// Live `SessionSource` enabling incremental `TimelineView::refresh_session` updates.
    session_source: Option<Rc<SessionSource>>,
    last_timeline: Option<AgentTimeline>,
    reply_input: Entity<TextareaState>,
}

/// Inline `+` delegation form state.
struct DelegateDraft {
    provider: String,
    model: Option<String>,
    thinking: Option<String>,
    worktree: bool,
    title_input: Entity<InputState>,
    prompt_input: Entity<TextareaState>,
    error: Option<String>,
}

/// Resizable side drawer showing a thread's subagents (both live cross-provider orchestrated
/// subagents and native CLI subagents) with tabbed detail views and follow-up composers.
pub struct SubagentDrawer {
    subagents: Vec<SubagentSnapshot>,
    available_agents: Vec<AvailableChatAgent>,
    active_tab: DrawerTab,
    open_tabs: Vec<OpenDetailTab>,
    delegate_draft: DelegateDraft,
    width: f32,
    expanded: bool,
    /// Whether the drawer is currently visible; hosts may toggle this via [`Self::set_open`]
    /// so hidden drawers skip live timeline refreshes.
    open: bool,
    /// When embedded inside `RightSidebar`'s card frame, the host owns width, border, and resize.
    embedded: bool,
    resizing: Option<(Pixels, f32)>,
    resize_highlighted: bool,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl EventEmitter<SubagentDrawerEvent> for SubagentDrawer {}

impl SubagentDrawer {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional title (e.g. Review PR #4)"));
        let prompt_input = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(3, 10).placeholder("Describe the task for the subagent…")
        });
        Self {
            subagents: Vec::new(),
            available_agents: Vec::new(),
            active_tab: DrawerTab::List,
            open_tabs: Vec::new(),
            delegate_draft: DelegateDraft {
                provider: "claude-code".into(),
                model: None,
                thinking: None,
                worktree: false,
                title_input,
                prompt_input,
                error: None,
            },
            width: DEFAULT_DRAWER_WIDTH,
            expanded: false,
            open: true,
            embedded: false,
            resizing: None,
            resize_highlighted: false,
            bounds: Rc::new(Cell::new(Bounds::default())),
        }
    }

    /// Whether the drawer is currently marked open/visible.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Marks the drawer as open or closed so hosts can skip live refreshes while hidden.
    pub fn set_open(&mut self, open: bool) {
        self.open = open;
    }

    /// Current drawer width in logical pixels.
    pub fn width(&self) -> f32 {
        self.width
    }

    /// Marks the drawer as embedded inside a host card (such as the main window's `RightSidebar`),
    /// filling its parent's size without drawing a second left border or resize handle.
    pub fn set_embedded(&mut self, embedded: bool) {
        self.embedded = embedded;
    }

    /// Currently viewed subagent id, if a detail tab is active.
    pub fn active_detail_id(&self) -> Option<&str> {
        match &self.active_tab {
            DrawerTab::Detail(id) => Some(id.as_str()),
            _ => None,
        }
    }

    /// Counts `(total, running, done, failed, stopped)`.
    pub fn counts(&self) -> (usize, usize, usize, usize, usize) {
        let mut running = 0;
        let mut done = 0;
        let mut failed = 0;
        let mut stopped = 0;
        for s in &self.subagents {
            match s.state {
                SubagentState::Running => running += 1,
                SubagentState::Done => done += 1,
                SubagentState::Failed => failed += 1,
                SubagentState::Stopped => stopped += 1,
            }
        }
        (self.subagents.len(), running, done, failed, stopped)
    }

    /// Updates available providers & models for the inline `+` delegate form.
    pub fn set_available_agents(&mut self, agents: Vec<AvailableChatAgent>, cx: &mut Context<Self>) {
        if self.available_agents == agents {
            return;
        }
        if !agents.is_empty() && !agents.iter().any(|a| a.profile_id == self.delegate_draft.provider) {
            self.delegate_draft.provider = agents[0].profile_id.clone();
            self.delegate_draft.model = None;
        }
        self.available_agents = agents;
        cx.notify();
    }

    /// Updates the list of subagents for the current parent thread and keeps open detail tabs'
    /// metadata in sync (live timeline refreshes are handled incrementally by
    /// [`Self::refresh_live_timelines`]).
    pub fn set_subagents(&mut self, subagents: Vec<SubagentSnapshot>, cx: &mut Context<Self>) {
        let changed = self.subagents != subagents;
        let removed_ids: HashSet<String> = self
            .subagents
            .iter()
            .filter(|old| !subagents.iter().any(|next| next.id == old.id))
            .map(|old| old.id.clone())
            .collect();
        self.subagents = subagents;
        let mut tabs_changed = false;
        if !removed_ids.is_empty() {
            let before = self.open_tabs.len();
            self.open_tabs.retain(|tab| !removed_ids.contains(&tab.id));
            tabs_changed = self.open_tabs.len() != before;
            if let DrawerTab::Detail(active_id) = &self.active_tab
                && removed_ids.contains(active_id)
            {
                self.active_tab = DrawerTab::List;
                tabs_changed = true;
                cx.emit(SubagentDrawerEvent::InspectChanged(None));
            }
        }
        let mut meta_changed = false;
        for tab in &mut self.open_tabs {
            if let Some(snap) = self.subagents.iter().find(|s| s.id == tab.id) {
                if tab.title != snap.name {
                    tab.title = snap.name.clone();
                    meta_changed = true;
                }
                if tab.profile_id != snap.profile_id {
                    tab.profile_id = snap.profile_id.clone();
                    meta_changed = true;
                }
            }
        }
        if changed || tabs_changed || meta_changed {
            cx.notify();
        }
    }

    /// Resets open tabs when switching to a different parent thread.
    pub fn reset_for_parent(&mut self, cx: &mut Context<Self>) {
        let had_detail = matches!(self.active_tab, DrawerTab::Detail(_));
        if self.open_tabs.is_empty() && self.subagents.is_empty() && !had_detail {
            return;
        }
        self.open_tabs.clear();
        self.active_tab = DrawerTab::List;
        self.subagents.clear();
        if had_detail {
            cx.emit(SubagentDrawerEvent::InspectChanged(None));
        }
        cx.notify();
    }

    /// Opens a subagent in a drawer tab. Pass `live` (`(SharedSession, Rc<SessionSource>)`) for
    /// Soprano-orchestrated subagents so the tab streams live and enables the follow-up composer.
    pub fn open_subagent(
        &mut self,
        id: &str,
        live: Option<(SharedSession, Rc<SessionSource>)>,
        native_timeline: Option<AgentTimeline>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(existing) = self.open_tabs.iter_mut().find(|t| t.id == id) {
            if let Some((session, source)) = live {
                existing.live_session = Some(session);
                existing.session_source = Some(source);
            }
            if let Some(source) = existing.session_source.clone() {
                existing.timeline.update(cx, |tl, cx| {
                    tl.refresh_session(&source, cx);
                });
            }
            self.active_tab = DrawerTab::Detail(id.to_owned());
            cx.notify();
            return;
        }

        let snap = self.subagents.iter().find(|s| s.id == id).cloned();
        let title = snap.as_ref().map(|s| s.name.clone()).unwrap_or_else(|| id.to_owned());
        let profile_id = snap.as_ref().and_then(|s| s.profile_id.clone());
        let agent_name = title.clone();

        let (timeline, transcript_source, live_session, session_source, last_timeline) =
            if let Some((session, source)) = live {
                let timeline_source: Rc<dyn TimelineSource> = source.clone();
                let timeline = cx.new(|cx| {
                    let mut tl = TimelineView::new(timeline_source, agent_name, window, cx);
                    tl.set_detailed(false, cx);
                    tl
                });
                (timeline, None, Some(session), Some(source), None)
            } else {
                let source = TranscriptSource::new();
                let running = snap.as_ref().is_some_and(|s| s.state.is_running());
                let empty = native_empty_text(snap.as_ref(), native_timeline.is_some());
                let thread = native_timeline
                    .as_ref()
                    .map(|tl| ChatThread::from_transcript(tl, running))
                    .unwrap_or_default();
                source.set(thread, empty);
                let timeline_source: Rc<dyn TimelineSource> = source.clone();
                let timeline = cx.new(|cx| {
                    let mut tl = TimelineView::new(timeline_source, agent_name, window, cx);
                    tl.set_detailed(false, cx);
                    tl
                });
                (timeline, Some(source), None, None, native_timeline)
            };

        let reply_input = cx.new(|cx| {
            TextareaState::new(window, cx).auto_grow(1, 5).placeholder("Send a follow-up to this subagent…")
        });

        self.open_tabs.push(OpenDetailTab {
            id: id.to_owned(),
            title,
            profile_id,
            timeline,
            transcript_source,
            live_session,
            session_source,
            last_timeline,
            reply_input,
        });
        self.active_tab = DrawerTab::Detail(id.to_owned());
        cx.notify();
    }

    /// Updates a native CLI subagent's read-only transcript if it is currently open in a tab.
    pub fn set_native_timeline(&mut self, id: &str, timeline: Option<AgentTimeline>, cx: &mut Context<Self>) {
        let snap = self.subagents.iter().find(|s| s.id == id).cloned();
        let Some(tab) = self.open_tabs.iter_mut().find(|t| t.id == id) else { return };
        let Some(source) = &tab.transcript_source else { return };
        if tab.last_timeline == timeline {
            return;
        }
        let running = snap.as_ref().is_some_and(|s| s.state.is_running());
        let empty = native_empty_text(snap.as_ref(), timeline.is_some());
        let thread = timeline.as_ref().map(|tl| ChatThread::from_transcript(tl, running)).unwrap_or_default();
        source.set(thread, empty);
        tab.last_timeline = timeline;
        tab.timeline.update(cx, |tl, cx| tl.reload(false, cx));
        cx.notify();
    }

    /// Refreshes the active visible live detail tab incrementally via [`TimelineView::refresh_session`],
    /// skipping hidden drawers, inactive tabs, and unnecessary `cx.notify()` calls.
    pub fn refresh_live_timelines(&mut self, cx: &mut Context<Self>) {
        if !self.open {
            return;
        }
        let DrawerTab::Detail(active_id) = &self.active_tab else {
            return;
        };
        let Some(tab) = self.open_tabs.iter().find(|tab| tab.id == *active_id) else {
            return;
        };
        let updated = if let Some(source) = &tab.session_source {
            tab.timeline.update(cx, |tl, cx| tl.refresh_session(source, cx))
        } else if tab.live_session.is_some() {
            tab.timeline.update(cx, |tl, cx| tl.reload(false, cx));
            true
        } else {
            false
        };
        if updated {
            cx.notify();
        }
    }

    /// Shows an error on the inline delegate form if delegation failed.
    pub fn set_delegate_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.delegate_draft.error = Some(error);
        cx.notify();
    }

    /// Clears the inline delegate form and switches to the newly delegated subagent tab.
    pub fn delegate_succeeded(
        &mut self,
        task_id: &str,
        live: Option<(SharedSession, Rc<SessionSource>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.delegate_draft.error = None;
        self.delegate_draft.title_input.update(cx, |i, cx| i.set_value("", window, cx));
        self.delegate_draft.prompt_input.update(cx, |i, cx| i.set_value("", window, cx));
        self.open_subagent(task_id, live, None, window, cx);
    }

    fn close_tab(&mut self, id: &str, cx: &mut Context<Self>) {
        self.open_tabs.retain(|t| t.id != id);
        if self.active_tab == DrawerTab::Detail(id.to_owned()) {
            self.active_tab = DrawerTab::List;
            cx.emit(SubagentDrawerEvent::InspectChanged(None));
        }
        cx.notify();
    }

    fn select_list(&mut self, cx: &mut Context<Self>) {
        if self.active_tab != DrawerTab::List {
            self.active_tab = DrawerTab::List;
            cx.emit(SubagentDrawerEvent::InspectChanged(None));
            cx.notify();
        }
    }

    fn toggle_expand(&mut self, cx: &mut Context<Self>) {
        self.expanded = !self.expanded;
        self.width = if self.expanded { EXPANDED_DRAWER_WIDTH } else { DEFAULT_DRAWER_WIDTH };
        cx.notify();
    }

    fn submit_delegate(&mut self, cx: &mut Context<Self>) {
        let task = self.delegate_draft.prompt_input.read(cx).value().trim().to_owned();
        if task.is_empty() {
            self.delegate_draft.error = Some("Enter a task description for the subagent.".into());
            cx.notify();
            return;
        }
        let title_raw = self.delegate_draft.title_input.read(cx).value().trim().to_owned();
        let title = (!title_raw.is_empty()).then_some(title_raw);
        self.delegate_draft.error = None;
        cx.emit(SubagentDrawerEvent::Delegate {
            provider: self.delegate_draft.provider.clone(),
            model: self.delegate_draft.model.clone(),
            thinking: self.delegate_draft.thinking.clone(),
            title,
            task,
            worktree: self.delegate_draft.worktree,
        });
        cx.notify();
    }

    fn submit_follow_up(&mut self, task_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.open_tabs.iter().find(|t| t.id == task_id) else { return };
        let text = tab.reply_input.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        let reply_input = tab.reply_input.clone();
        reply_input.update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(SubagentDrawerEvent::SendFollowUp { task_id: task_id.to_owned(), message: text });
        cx.notify();
    }

    fn on_reply_enter(&mut self, action: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            return;
        }
        if let DrawerTab::Detail(id) = self.active_tab.clone() {
            cx.stop_propagation();
            self.submit_follow_up(&id, window, cx);
        }
    }

    // MARK: - Rendering

    fn render_tab_bar(&self, t: &SopranoTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let (_, running, _, _, _) = self.counts();
        let hover = t.hover;
        let list_active = self.active_tab == DrawerTab::List;

        let list_tab = div()
            .id("subagent-drawer-tab-list")
            .debug_selector(|| "subagent-drawer-tab-list".into())
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.z(6.))
            .h(t.z(28.))
            .px(t.z(9.))
            .rounded(t.z(7.))
            .border_1()
            .border_color(if list_active { t.border } else { gpui::transparent_black() })
            .bg(if list_active { t.raised } else { gpui::transparent_black() })
            .text_size(t.z(text_size::ROW))
            .font_weight(if list_active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
            .text_color(if list_active { t.foreground } else { t.muted })
            .cursor_pointer()
            .when(!list_active, |el| el.hover(move |s| s.bg(hover)))
            .on_click(cx.listener(|this, _, _, cx| this.select_list(cx)))
            .child(icon(IconName::SUBAGENT).size(13.).color(if list_active { t.foreground } else { t.muted }))
            .child("Subagents")
            .when(running > 0, |el| {
                el.child(
                    div()
                        .px(t.z(5.))
                        .py(t.z(1.))
                        .rounded(t.z(999.))
                        .bg(t.working.opacity(0.18))
                        .text_size(t.z(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(t.working)
                        .child(running.to_string()),
                )
            });

        let detail_tabs: Vec<AnyElement> = self
            .open_tabs
            .iter()
            .map(|tab| {
                let active = self.active_tab == DrawerTab::Detail(tab.id.clone());
                let select_id = tab.id.clone();
                let close_id = tab.id.clone();
                let glyph = provider_icon(tab.profile_id.as_deref());
                div()
                    .id(SharedString::from(format!("subagent-drawer-tab-{}", tab.id)))
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(t.z(5.))
                    .h(t.z(28.))
                    .max_w(t.z(150.))
                    .pl(t.z(8.))
                    .pr(t.z(5.))
                    .rounded(t.z(7.))
                    .border_1()
                    .border_color(if active { t.border } else { gpui::transparent_black() })
                    .bg(if active { t.raised } else { gpui::transparent_black() })
                    .text_size(t.z(12.))
                    .text_color(if active { t.foreground } else { t.muted })
                    .cursor_pointer()
                    .when(!active, |el| el.hover(move |s| s.bg(hover)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.active_tab = DrawerTab::Detail(select_id.clone());
                        if let Some(tab) = this.open_tabs.iter().find(|t| t.id == select_id)
                            && let Some(source) = &tab.session_source
                        {
                            tab.timeline.update(cx, |tl, cx| {
                                tl.refresh_session(source, cx);
                            });
                        }
                        cx.emit(SubagentDrawerEvent::InspectChanged(Some(select_id.clone())));
                        cx.notify();
                    }))
                    .child(glyph.size(13.).color(if active { t.foreground } else { t.muted }))
                    .child(div().min_w_0().flex_1().truncate().child(tab.title.clone()))
                    .child(
                        div()
                            .id(SharedString::from(format!("subagent-drawer-tab-close-{}", tab.id)))
                            .flex_none()
                            .size(t.z(16.))
                            .rounded(t.z(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_tab(&close_id, cx);
                            }))
                            .child(icon(IconName::X).size(10.).color(t.dim)),
                    )
                    .into_any_element()
            })
            .collect();

        let new_active = self.active_tab == DrawerTab::NewDelegate;
        let add_button = IconButton::new("subagent-drawer-new", IconName::Plus)
            .icon_size(14.)
            .selected(new_active)
            .tooltip("Delegate a new subagent")
            .on_click(cx.listener(|this, _, _, cx| {
                this.active_tab = if this.active_tab == DrawerTab::NewDelegate {
                    DrawerTab::List
                } else {
                    DrawerTab::NewDelegate
                };
                cx.notify();
            }));

        let expand_button = IconButton::new(
            "subagent-drawer-expand",
            if self.expanded { IconName::Minimize2 } else { IconName::Maximize2 },
        )
        .icon_size(13.)
        .tooltip(if self.expanded { "Compact width" } else { "Expand width" })
        .on_click(cx.listener(|this, _, _, cx| this.toggle_expand(cx)));

        let close_button = IconButton::new("subagent-drawer-close", IconName::PanelRight)
            .icon_size(14.)
            .tooltip("Close subagents panel")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(SubagentDrawerEvent::CloseDrawer)));

        div()
            .id("subagent-drawer-topbar")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.z(4.))
            .h(t.z(if self.embedded { 34. } else { 52. }))
            .px(t.z(8.))
            .bg(if self.embedded { t.background } else { t.chrome })
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .id("subagent-drawer-tabs-strip")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(t.z(4.))
                    .overflow_x_scroll()
                    .child(list_tab)
                    .children(detail_tabs)
                    .child(add_button),
            )
            .when(!self.embedded, |bar| {
                bar.child(
                    div()
                        .flex()
                        .flex_row()
                        .flex_none()
                        .items_center()
                        .gap(t.z(2.))
                        .child(expand_button)
                        .child(close_button),
                )
            })
    }

    fn render_list(&self, t: &SopranoTheme, now: Date, cx: &mut Context<Self>) -> AnyElement {
        if self.subagents.is_empty() {
            let hover = t.hover;
            return div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .px(t.z(24.))
                        .gap(t.z(10.))
                        .child(icon(IconName::SUBAGENT).size(24.).color(t.dim))
                        .child(
                            div()
                                .text_size(t.z(13.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .child("No subagents yet"),
                        )
                        .child(
                            div()
                                .text_size(t.z(12.))
                                .text_color(t.muted)
                                .text_center()
                                .child("Agents can delegate tasks across Claude, Codex, Antigravity, omp, OpenCode, or Hermes — or launch one manually."),
                        )
                        .child(
                            div()
                                .id("subagent-drawer-empty-delegate")
                                .mt(t.z(4.))
                                .h(t.z(30.))
                                .px(t.z(12.))
                                .rounded(t.z(8.))
                                .border_1()
                                .border_color(t.border)
                                .bg(t.raised)
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(t.z(6.))
                                .text_size(t.z(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.foreground)
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.active_tab = DrawerTab::NewDelegate;
                                    cx.notify();
                                }))
                                .child(icon(IconName::Plus).size(13.).color(t.foreground))
                                .child("Delegate subagent"),
                        ),
                )
                .child(self.render_footer(t))
                .into_any_element();
        }

        let rows: Vec<AnyElement> =
            self.subagents.iter().map(|sub| self.render_subagent_row(sub, t, now, cx)).collect();

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(
                div()
                    .id("subagent-drawer-list")
                    .debug_selector(|| "subagent-drawer-list".into())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(t.z(6.))
                    .py(t.z(6.))
                    .gap(t.z(2.))
                    .children(rows),
            )
            .child(self.render_footer(t))
            .into_any_element()
    }

    fn render_subagent_row(
        &self,
        sub: &SubagentSnapshot,
        t: &SopranoTheme,
        now: Date,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = sub.id.clone();
        let hover = t.hover;
        let dot_color = status_dot_color(sub.state, t);
        let duration = subagent_duration_text(sub, now);
        let age = subagent_age_text(sub, now);
        let preview = subagent_preview_text(sub);
        let is_failed = sub.state == SubagentState::Failed;
        let is_running = sub.state.is_running();

        let glyph = provider_icon(sub.profile_id.as_deref());
        let icon_badge = div()
            .relative()
            .flex_none()
            .size(t.z(22.))
            .mt(t.z(2.))
            .flex()
            .items_center()
            .justify_center()
            .child(glyph.size(16.).color(if is_running { t.foreground } else { t.muted }))
            .child(
                div()
                    .absolute()
                    .bottom(px(0.))
                    .right(px(0.))
                    .size(t.z(8.))
                    .rounded(t.z(4.))
                    .bg(dot_color)
                    .border_1()
                    .border_color(t.background),
            );

        let top_right = if is_failed {
            div()
                .flex_none()
                .text_size(t.z(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.failed)
                .child(if duration.is_empty() { "Failed".into() } else { format!("Failed · {duration}") })
        } else {
            div()
                .flex_none()
                .text_size(t.z(11.))
                .text_color(if is_running { t.working } else { t.dim })
                .child(duration)
        };

        let model_label = sub.model.clone().or_else(|| sub.agent_type.clone());

        div()
            .id(SharedString::from(format!("subagent-drawer-row-{}", sub.id)))
            .debug_selector(move || format!("subagent-drawer-row-{id}"))
            .flex()
            .flex_row()
            .items_start()
            .gap(t.z(9.))
            .px(t.z(8.))
            .py(t.z(7.))
            .rounded(t.z(8.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_click(cx.listener({
                let open_id = sub.id.clone();
                move |_, _, _, cx| {
                    cx.emit(SubagentDrawerEvent::OpenRequested(open_id.clone()));
                }
            }))
            .child(icon_badge)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(t.z(2.))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(t.z(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(t.z(12.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(t.foreground)
                                    .child(sub.name.clone()),
                            )
                            .child(top_right),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(t.z(5.))
                            .text_size(t.z(11.))
                            .text_color(t.muted)
                            .when_some(model_label, |line, model| {
                                line.child(
                                    div()
                                        .flex_none()
                                        .max_w(t.z(96.))
                                        .truncate()
                                        .text_color(t.muted)
                                        .child(model),
                                )
                            })
                            .when_some(sub.branch.clone(), |line, branch| {
                                line.child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .flex_none()
                                        .items_center()
                                        .gap(t.z(3.))
                                        .max_w(t.z(110.))
                                        .text_color(t.dim)
                                        .child(icon(IconName::GitBranch).size(10.).color(t.dim))
                                        .child(div().min_w_0().truncate().child(branch)),
                                )
                            })
                            .when_some(preview, |line, preview| {
                                line.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(if is_failed { t.failed } else { t.dim })
                                        .child(format!("· {preview}")),
                                )
                            })
                            .when(!age.is_empty(), |line| {
                                line.child(div().flex_none().text_color(t.dim).child(age))
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_footer(&self, t: &SopranoTheme) -> impl IntoElement {
        let (total, running, done, failed, stopped) = self.counts();
        let mut parts: Vec<AnyElement> = Vec::new();
        let push_sep = |parts: &mut Vec<AnyElement>| {
            if !parts.is_empty() {
                parts.push(div().text_color(t.dim).child("·").into_any_element());
            }
        };
        if running > 0 {
            parts.push(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.working)
                    .child(format!("{running} running"))
                    .into_any_element(),
            );
        }
        if done > 0 {
            push_sep(&mut parts);
            parts.push(div().text_color(t.dim).child(format!("{done} done")).into_any_element());
        }
        if failed > 0 {
            push_sep(&mut parts);
            parts.push(div().text_color(t.failed).child(format!("{failed} failed")).into_any_element());
        }
        if stopped > 0 {
            push_sep(&mut parts);
            parts.push(div().text_color(t.dim).child(format!("{stopped} stopped")).into_any_element());
        }
        push_sep(&mut parts);
        parts.push(
            div()
                .text_color(t.dim)
                .child(format!("{total} {}", if total == 1 { "subagent" } else { "subagents" }))
                .into_any_element(),
        );

        div()
            .id("subagent-drawer-footer")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.z(6.))
            .h(t.z(30.))
            .px(t.z(12.))
            .bg(t.chrome)
            .border_t_1()
            .border_color(t.border)
            .text_size(t.z(11.))
            .children(parts)
    }

    fn render_detail(&self, id: &str, t: &SopranoTheme, now: Date, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.open_tabs.iter().find(|tab| tab.id == id) else {
            return self.render_list(t, now, cx);
        };
        let snap = self.subagents.iter().find(|s| s.id == id);
        let state = snap.map(|s| s.state).unwrap_or(SubagentState::Done);
        let duration = snap.map(|s| subagent_duration_text(s, now)).unwrap_or_default();
        let status_label = match state {
            SubagentState::Running => {
                if duration.is_empty() {
                    "Working".into()
                } else {
                    format!("Working · {duration}")
                }
            }
            SubagentState::Done => {
                if duration.is_empty() {
                    "Done".into()
                } else {
                    format!("Done · {duration}")
                }
            }
            SubagentState::Failed => {
                if duration.is_empty() {
                    "Failed".into()
                } else {
                    format!("Failed · {duration}")
                }
            }
            SubagentState::Stopped => {
                if duration.is_empty() {
                    "Stopped".into()
                } else {
                    format!("Stopped · {duration}")
                }
            }
        };
        let status_color = match state {
            SubagentState::Running => t.working,
            SubagentState::Done => t.muted,
            SubagentState::Failed => t.failed,
            SubagentState::Stopped => t.dim,
        };
        let glyph = provider_icon(tab.profile_id.as_deref());
        let close_id = tab.id.clone();
        let stop_id = tab.id.clone();
        let is_orchestrated = tab.live_session.is_some();

        let header = div()
            .id("subagent-drawer-detail-header")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.z(6.))
            .h(t.z(40.))
            .px(t.z(8.))
            .bg(t.background)
            .border_b_1()
            .border_color(t.border)
            .child(
                IconButton::new("subagent-detail-back", IconName::ArrowLeft)
                    .icon_size(14.)
                    .tooltip("Back to Subagents")
                    .on_click(cx.listener(|this, _, _, cx| this.select_list(cx))),
            )
            .child(glyph.size(15.).color(t.foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(t.z(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.foreground)
                    .child(tab.title.clone()),
            )
            .child(div().flex_none().text_size(t.z(11.5)).text_color(status_color).child(status_label))
            .when(is_orchestrated && state.is_running(), |bar| {
                bar.child(
                    IconButton::new("subagent-detail-stop", IconName::STOP)
                        .icon_size(12.)
                        .tooltip("Stop subagent")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(SubagentDrawerEvent::Cancel { task_id: stop_id.clone() });
                        })),
                )
            })
            .child(
                IconButton::new("subagent-detail-close", IconName::X)
                    .icon_size(13.)
                    .tooltip("Close tab")
                    .on_click(cx.listener(move |this, _, _, cx| this.close_tab(&close_id, cx))),
            );

        let meta_strip = snap.and_then(|s| {
            if s.branch.is_none() && s.agent_type.is_none() && s.worktree_path.is_none() {
                return None;
            }
            Some(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(t.z(8.))
                    .px(t.z(12.))
                    .py(t.z(5.))
                    .bg(t.chrome)
                    .border_b_1()
                    .border_color(t.border)
                    .text_size(t.z(11.))
                    .text_color(t.muted)
                    .when_some(s.agent_type.clone(), |row, role| {
                        row.child(
                            div()
                                .px(t.z(6.))
                                .py(t.z(1.))
                                .rounded(t.z(4.))
                                .bg(t.raised)
                                .text_color(t.foreground)
                                .child(role),
                        )
                    })
                    .when_some(s.branch.clone(), |row, branch| {
                        row.child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(t.z(4.))
                                .min_w_0()
                                .child(icon(IconName::GitBranch).size(11.).color(t.dim))
                                .child(div().truncate().child(branch)),
                        )
                    })
                    .when_some(s.worktree_path.clone(), |row, wt| {
                        row.child(
                            div()
                                .id("subagent-detail-worktree")
                                .px(t.z(5.))
                                .py(t.z(1.))
                                .rounded(t.z(4.))
                                .border_1()
                                .border_color(t.border)
                                .text_color(t.dim)
                                .tooltip(tooltip(format!("Worktree: {wt}")))
                                .child("worktree"),
                        )
                    }),
            )
        });

        let composer: AnyElement = if is_orchestrated {
            let can_send = !tab.reply_input.read(cx).value().trim().is_empty();
            let send_id = tab.id.clone();
            let model_text = snap
                .and_then(|s| s.model.clone())
                .unwrap_or_else(|| tab.profile_id.clone().unwrap_or_else(|| "Agent".into()));
            let context_text =
                snap.and_then(|s| s.context_usage).map(|(used, _)| ContextMeterReading::tokens(used));
            let (fill, arrow_color) = if can_send {
                (t.accent, t.accent_foreground)
            } else {
                (t.foreground.opacity(0.12), t.muted)
            };
            div()
                .flex_none()
                .px(t.z(10.))
                .py(t.z(8.))
                .bg(t.background)
                .border_t_1()
                .border_color(t.border)
                .child(
                    div()
                        .rounded(t.z(12.))
                        .border_1()
                        .border_color(t.border)
                        .bg(t.popover)
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .px(t.z(12.))
                                .pt(t.z(10.))
                                .pb(t.z(6.))
                                .text_size(t.z(13.))
                                .text_color(t.foreground)
                                .capture_action(cx.listener(Self::on_reply_enter))
                                .child(
                                    Textarea::new(&tab.reply_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .text_size(t.z(13.)),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(t.z(6.))
                                .px(t.z(10.))
                                .pb(t.z(8.))
                                .child(provider_icon(tab.profile_id.as_deref()).size(13.).color(t.muted))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(t.z(11.5))
                                        .text_color(t.muted)
                                        .child(model_text),
                                )
                                .when_some(context_text, |row, ctx| {
                                    row.child(div().text_size(t.z(11.)).text_color(t.dim).child(ctx))
                                })
                                .child(
                                    div()
                                        .id("subagent-detail-send")
                                        .size(t.z(26.))
                                        .rounded(t.z(13.))
                                        .bg(fill)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when(can_send, |btn| {
                                            btn.cursor_pointer().on_click(cx.listener(
                                                move |this, _, window, cx| {
                                                    this.submit_follow_up(&send_id, window, cx);
                                                },
                                            ))
                                        })
                                        .child(icon(IconName::ArrowUp).size(13.).color(arrow_color)),
                                ),
                        ),
                )
                .into_any_element()
        } else {
            div()
                .flex_none()
                .h(t.z(32.))
                .px(t.z(12.))
                .bg(t.chrome)
                .border_t_1()
                .border_color(t.border)
                .flex()
                .items_center()
                .text_size(t.z(11.5))
                .text_color(t.dim)
                .child("Native CLI subagent · read-only transcript")
                .into_any_element()
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(header)
            .children(meta_strip)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(tab.timeline.clone().cached(fill_style())),
            )
            .child(composer)
            .into_any_element()
    }

    fn render_delegate_form(&self, t: &SopranoTheme, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.hover;
        let providers: Vec<(String, String)> = if self.available_agents.is_empty() {
            vec![
                ("claude-code".into(), "Claude Code".into()),
                ("codex".into(), "Codex".into()),
                ("agy".into(), "Antigravity".into()),
                ("omp".into(), "omp".into()),
                ("opencode".into(), "OpenCode".into()),
                ("hermes".into(), "Hermes".into()),
            ]
        } else {
            self.available_agents.iter().map(|a| (a.profile_id.clone(), a.name.clone())).collect()
        };

        let selected_models: Vec<(String, String)> = self
            .available_agents
            .iter()
            .find(|a| a.profile_id == self.delegate_draft.provider)
            .map(|a| a.models.iter().take(8).map(|m| (m.value.clone(), m.name.clone())).collect())
            .unwrap_or_default();

        let thinking_levels = [
            (None, "Default"),
            (Some("low"), "Low"),
            (Some("medium"), "Medium"),
            (Some("high"), "High"),
            (Some("xhigh"), "XHigh"),
        ];

        let pill = |id: String, label: String, selected: bool| {
            div()
                .id(SharedString::from(id))
                .h(t.z(26.))
                .px(t.z(8.))
                .rounded(t.z(6.))
                .border_1()
                .border_color(if selected { t.accent } else { t.border })
                .bg(if selected { t.selected } else { t.raised })
                .flex()
                .flex_row()
                .items_center()
                .gap(t.z(5.))
                .text_size(t.z(11.5))
                .text_color(if selected { t.foreground } else { t.muted })
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .child(label)
        };

        div()
            .id("subagent-drawer-delegate-form")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(t.z(14.))
            .gap(t.z(12.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(t.z(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(t.foreground)
                            .child("Delegate subagent"),
                    )
                    .child(
                        IconButton::new("delegate-form-close", IconName::X)
                            .icon_size(13.)
                            .on_click(cx.listener(|this, _, _, cx| this.select_list(cx))),
                    ),
            )
            // Provider
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(t.z(6.))
                    .child(div().text_size(t.z(11.5)).text_color(t.muted).child("Provider"))
                    .child(div().flex().flex_row().flex_wrap().gap(t.z(6.)).children(
                        providers.into_iter().map(|(pid, name)| {
                            let selected = self.delegate_draft.provider == pid;
                            let click_pid = pid.clone();
                            div()
                                .id(SharedString::from(format!("delegate-provider-{pid}")))
                                .h(t.z(28.))
                                .px(t.z(9.))
                                .rounded(t.z(7.))
                                .border_1()
                                .border_color(if selected { t.accent } else { t.border })
                                .bg(if selected { t.selected } else { t.raised })
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(t.z(6.))
                                .text_size(t.z(12.))
                                .text_color(if selected { t.foreground } else { t.muted })
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delegate_draft.provider = click_pid.clone();
                                    this.delegate_draft.model = None;
                                    cx.notify();
                                }))
                                .child(provider_icon(Some(&pid)).size(14.).color(t.foreground))
                                .child(name)
                        }),
                    )),
            )
            // Optional discovered models
            .when(!selected_models.is_empty(), |form| {
                form.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(t.z(6.))
                        .child(div().text_size(t.z(11.5)).text_color(t.muted).child("Model"))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .flex_wrap()
                                .gap(t.z(5.))
                                .child(
                                    pill(
                                        "delegate-model-default".into(),
                                        "Default".into(),
                                        self.delegate_draft.model.is_none(),
                                    )
                                    .on_click(cx.listener(
                                        |this, _, _, cx| {
                                            this.delegate_draft.model = None;
                                            cx.notify();
                                        },
                                    )),
                                )
                                .children(selected_models.into_iter().map(|(val, label)| {
                                    let selected = self.delegate_draft.model.as_deref() == Some(val.as_str());
                                    let click_val = val.clone();
                                    pill(format!("delegate-model-{val}"), label, selected).on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.delegate_draft.model = Some(click_val.clone());
                                            cx.notify();
                                        }),
                                    )
                                })),
                        ),
                )
            })
            // Thinking effort
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(t.z(6.))
                    .child(div().text_size(t.z(11.5)).text_color(t.muted).child("Thinking"))
                    .child(div().flex().flex_row().flex_wrap().gap(t.z(5.)).children(
                        thinking_levels.into_iter().map(|(val, label)| {
                            let selected = self.delegate_draft.thinking.as_deref() == val;
                            let click_val = val.map(str::to_owned);
                            pill(format!("delegate-think-{label}"), label.into(), selected).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.delegate_draft.thinking = click_val.clone();
                                    cx.notify();
                                }),
                            )
                        }),
                    )),
            )
            // Workspace isolation
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(t.z(6.))
                    .child(div().text_size(t.z(11.5)).text_color(t.muted).child("Workspace"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(t.z(6.))
                            .child(
                                pill(
                                    "delegate-iso-shared".into(),
                                    "Shared checkout".into(),
                                    !self.delegate_draft.worktree,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.delegate_draft.worktree = false;
                                    cx.notify();
                                })),
                            )
                            .child(
                                pill(
                                    "delegate-iso-worktree".into(),
                                    "Isolated git worktree".into(),
                                    self.delegate_draft.worktree,
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.delegate_draft.worktree = true;
                                    cx.notify();
                                })),
                            ),
                    ),
            )
            // Title
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(t.z(5.))
                    .child(div().text_size(t.z(11.5)).text_color(t.muted).child("Title"))
                    .child(
                        div()
                            .rounded(t.z(8.))
                            .border_1()
                            .border_color(t.input)
                            .bg(t.popover)
                            .px(t.z(8.))
                            .py(t.z(4.))
                            .child(Input::new(&self.delegate_draft.title_input).appearance(false)),
                    ),
            )
            // Task prompt
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(t.z(5.))
                    .child(div().text_size(t.z(11.5)).text_color(t.muted).child("Task"))
                    .child(
                        div()
                            .rounded(t.z(8.))
                            .border_1()
                            .border_color(t.input)
                            .bg(t.popover)
                            .px(t.z(10.))
                            .py(t.z(8.))
                            .child(
                                Textarea::new(&self.delegate_draft.prompt_input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(t.z(13.)),
                            ),
                    ),
            )
            .when_some(self.delegate_draft.error.clone(), |form, err| {
                form.child(div().text_size(t.z(12.)).text_color(t.failed).child(err))
            })
            // Buttons
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap(t.z(8.))
                    .pt(t.z(4.))
                    .child(
                        div()
                            .id("delegate-form-cancel")
                            .h(t.z(32.))
                            .px(t.z(12.))
                            .rounded(t.z(8.))
                            .border_1()
                            .border_color(t.border)
                            .bg(t.raised)
                            .flex()
                            .items_center()
                            .text_size(t.z(12.5))
                            .text_color(t.foreground)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .on_click(cx.listener(|this, _, _, cx| this.select_list(cx)))
                            .child("Cancel"),
                    )
                    .child(
                        div()
                            .id("delegate-form-submit")
                            .h(t.z(32.))
                            .px(t.z(14.))
                            .rounded(t.z(8.))
                            .bg(t.solid)
                            .flex()
                            .items_center()
                            .text_size(t.z(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(t.solid_foreground)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.submit_delegate(cx)))
                            .child("Delegate"),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SubagentDrawer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Utc::now();
        let (_, running, _, _, _) = self.counts();
        if running > 0 {
            let subminute = self.subagents.iter().any(|s| {
                s.state.is_running()
                    && s.started_at.is_some_and(|start| now.signed_duration_since(start).num_seconds() < 60)
            });
            let cadence = if subminute {
                soprano_ui::live_time::TickCadence::Second
            } else {
                soprano_ui::live_time::TickCadence::Minute
            };
            soprano_ui::live_time::tick_with_cadence(
                ("subagent-drawer-time", cx.entity_id()),
                cadence,
                window,
                cx,
            );
        }
        let t = cx.soprano_theme().clone();
        let width = t.z(self.width);
        let bounds = self.bounds.clone();
        let handle_color = if self.resize_highlighted || self.resizing.is_some() {
            t.input
        } else {
            gpui::transparent_black()
        };

        let body: AnyElement = match &self.active_tab {
            DrawerTab::List => self.render_list(&t, now, cx),
            DrawerTab::Detail(id) => self.render_detail(id, &t, now, cx),
            DrawerTab::NewDelegate => self.render_delegate_form(&t, cx),
        };

        let content = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.render_tab_bar(&t, cx))
            .child(body);

        if self.embedded {
            return div()
                .id("subagent-drawer")
                .debug_selector(|| "subagent-drawer".into())
                .flex()
                .flex_col()
                .size_full()
                .bg(t.background)
                .font_family(UI_FONT_FAMILY)
                .child(content)
                .into_any_element();
        }

        div()
            .id("subagent-drawer")
            .debug_selector(|| "subagent-drawer".into())
            .relative()
            .flex()
            .flex_row()
            .flex_none()
            .w(width)
            .h_full()
            .bg(t.background)
            .border_l_1()
            .border_color(t.border)
            .font_family(UI_FONT_FAMILY)
            .child(canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {}).absolute().size_full())
            // Leading resize handle
            .child(
                div()
                    .id("subagent-drawer-resize")
                    .absolute()
                    .left(px(-HANDLE_WIDTH / 2.))
                    .top_0()
                    .bottom_0()
                    .w(px(HANDLE_WIDTH))
                    .cursor_col_resize()
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        this.resize_highlighted = *hovered;
                        cx.notify();
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                            this.resizing = Some((event.position.x, this.width));
                            cx.notify();
                        }),
                    )
                    .child(div().mx_auto().w(px(2.)).h_full().bg(handle_color)),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if let Some((start_x, start_w)) = this.resizing {
                    let zoom = cx.soprano_theme().zoom();
                    let delta = f32::from(start_x - event.position.x) / zoom;
                    this.width = (start_w + delta).clamp(MIN_DRAWER_WIDTH, MAX_DRAWER_WIDTH);
                    this.expanded = this.width >= (DEFAULT_DRAWER_WIDTH + EXPANDED_DRAWER_WIDTH) * 0.5;
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.resizing.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(content)
            .into_any_element()
    }
}

fn provider_icon(profile_id: Option<&str>) -> Icon {
    match profile_id.and_then(agent_icon_stem) {
        Some(stem) => Icon::program(stem),
        None => icon(IconName::Bot),
    }
}

fn status_dot_color(state: SubagentState, t: &SopranoTheme) -> gpui::Hsla {
    match state {
        SubagentState::Running => t.working,
        SubagentState::Done => t.ansi[2],
        SubagentState::Failed => t.failed,
        SubagentState::Stopped => t.dim,
    }
}

fn subagent_duration_text(sub: &SubagentSnapshot, now: Date) -> String {
    let Some(start) = sub.started_at else { return String::new() };
    let end = sub.finished_at.unwrap_or(now);
    let secs = end.signed_duration_since(start).num_seconds().max(0) as u64;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else {
        format!("{}h {:02}m", secs / 3600, (secs % 3600) / 60)
    }
}

fn subagent_age_text(sub: &SubagentSnapshot, now: Date) -> String {
    if sub.state.is_running() {
        return String::new();
    }
    let Some(ref_time) = sub.finished_at.or(sub.started_at) else { return String::new() };
    let secs = now.signed_duration_since(ref_time).num_seconds().max(0) as u64;
    if secs < 60 {
        "now".into()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

fn subagent_preview_text(sub: &SubagentSnapshot) -> Option<String> {
    if sub.state == SubagentState::Failed
        && let Some(err) = &sub.error
        && !err.trim().is_empty()
    {
        return Some(err.trim().to_owned());
    }
    if sub.state.is_running()
        && let Some(activity) = &sub.activity
    {
        if let Some(code) = &activity.code {
            return Some(format!("{} {}", activity.title, code));
        }
        return Some(activity.title.clone());
    }
    if let Some(summary) = &sub.summary
        && !summary.trim().is_empty()
    {
        return Some(summary.trim().to_owned());
    }
    if let Some(activity) = &sub.activity {
        if let Some(detail) = &activity.detail {
            return Some(detail.clone());
        }
        return Some(activity.title.clone());
    }
    sub.task.clone()
}

fn native_empty_text(snapshot: Option<&SubagentSnapshot>, loaded: bool) -> String {
    let Some(snap) = snapshot else {
        return "Loading transcript…".into();
    };
    if !snap.has_transcript {
        if let Some(summary) = &snap.summary {
            return summary.clone();
        }
        return "This CLI does not record a separate transcript for this subagent.".into();
    }
    if loaded {
        if snap.state.is_running() {
            "Waiting for activity…".into()
        } else {
            "No messages in this subagent's transcript.".into()
        }
    } else {
        "Loading transcript…".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_subagent(id: &str, name: &str, state: SubagentState) -> SubagentSnapshot {
        let now = Utc::now();
        SubagentSnapshot {
            id: id.into(),
            name: name.into(),
            agent_type: Some("review".into()),
            task: Some("Verify PR #4".into()),
            state,
            started_at: Some(now - chrono::Duration::minutes(19)),
            finished_at: (!state.is_running()).then_some(now - chrono::Duration::minutes(2)),
            activity: None,
            steps: Vec::new(),
            steps_recorded: true,
            has_transcript: true,
            profile_id: Some("claude-code".into()),
            model: Some("Opus 5.6".into()),
            branch: Some("feat/carousel".into()),
            worktree_path: None,
            is_orchestrated: true,
            summary: Some("Verdict: PASS WITH NOTES".into()),
            error: (state == SubagentState::Failed).then(|| "Stream disconnected".into()),
            context_usage: Some((388_000, 1_000_000)),
        }
    }

    #[test]
    fn subagent_preview_prefers_error_for_failed_and_summary_for_done() {
        let done = sample_subagent("a", "Claude Review", SubagentState::Done);
        assert_eq!(subagent_preview_text(&done).as_deref(), Some("Verdict: PASS WITH NOTES"));
        let failed = sample_subagent("b", "Codex Test", SubagentState::Failed);
        assert_eq!(subagent_preview_text(&failed).as_deref(), Some("Stream disconnected"));
    }

    #[test]
    fn duration_and_age_formatting_match_compact_drawer_style() {
        let now = Utc::now();
        let mut sub = sample_subagent("a", "Test", SubagentState::Done);
        sub.started_at = Some(now - chrono::Duration::minutes(64));
        sub.finished_at = Some(now - chrono::Duration::minutes(0));
        assert_eq!(subagent_duration_text(&sub, now), "1h 04m");
        assert_eq!(subagent_age_text(&sub, now), "now");
        sub.finished_at = Some(now - chrono::Duration::hours(2));
        assert_eq!(subagent_age_text(&sub, now), "2h ago");
    }

    #[gpui::test]
    fn set_subagents_closes_open_detail_tabs_for_removed_subagents(cx: &mut gpui::TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let (drawer, cx) = cx.add_window_view(SubagentDrawer::new);
        let sub_a = sample_subagent("sub-a", "Review A", SubagentState::Done);
        let sub_b = sample_subagent("sub-b", "Review B", SubagentState::Done);
        drawer.update_in(cx, |drawer, window, cx| {
            drawer.set_subagents(vec![sub_a.clone(), sub_b.clone()], cx);
            drawer.open_subagent("sub-a", None, None, window, cx);
            assert_eq!(drawer.active_detail_id(), Some("sub-a"));
            // Clearing all subagents (e.g. New Chat in the same tab) drops stale detail tabs.
            drawer.set_subagents(Vec::new(), cx);
            assert_eq!(drawer.active_detail_id(), None);
            assert!(drawer.open_tabs.is_empty());
        });
    }
}
