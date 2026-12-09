//! The chat's Subagents section, above the composer: what the helper agents the tab's agent
//! started are doing. Hidden while there are none.
//!
//! ```text
//! ┌ card r12 (composer width) ───────────────────────────────────┐
//! │ Subagents 3 ⌄                                  ◌ 2 running   │  header h31 (folds)
//! │ ◌ Working 12s  ThemeScout  scout   Read src/theme.rs         │  row h28, click: steps,
//! │                  ✓ Read · src/theme.rs                       │  double-click: open
//! │ ✓ Done  Ampere  explorer   Replied · Five crates             │
//! └──────────────────────── scrolls past ~5 rows ────────────────┘
//! ```

use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    ClickEvent, Context, EventEmitter, FontWeight, IntoElement, ParentElement, Render, Styled, Task, Window,
    div, prelude::*,
};
use soprano_agents::SubagentSnapshot;
use soprano_ui::fonts::{UI_FONT_FAMILY, size};
use soprano_ui::{
    ActiveSopranoTheme, IconName, SectionHeader, SopranoTheme, StatusPill, StatusPillSpec, icon,
};

use crate::activity::ActivityLine;
use crate::widgets::text_size;

/// A subagent row's height in designed pixels.
const ROW_HEIGHT: f32 = 28.0;
/// Rows the list shows before it scrolls, so the composer keeps its place.
const VISIBLE_ROWS: f32 = 5.5;
/// Delay before a single click on a row body toggles its inline steps, so the row does not shift
/// upward (the card grows up from the composer) before the second click of a double-click lands.
const SINGLE_CLICK_DELAY: Duration = Duration::from_millis(220);
/// How long after a delayed single-click toggle a double-click on the same row still counts as
/// that click's second half: macOS's default double-click interval, which outlasts the delay
/// (GPUI doesn't expose the user's setting).
const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);

/// What the Subagents section tells the chat that hosts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubagentsPanelEvent {
    /// The person double-clicked a subagent row to enter its conversation.
    Open(String),
}

pub struct SubagentsPanel {
    subagents: Vec<SubagentSnapshot>,
    /// The person's fold of the section; `None` follows the default (open while any runs).
    folded: Option<bool>,
    /// Rows showing their steps, by subagent id.
    expanded: HashSet<String>,
    /// A pending single-click row toggle waiting out the double-click window.
    pending_toggle: Option<(String, Task<()>)>,
    /// The last delayed single-click toggle that fired, and when, so a slow double-click's
    /// second click can undo it.
    last_toggle: Option<(String, Instant)>,
    /// Redraws once a second while a Working pill counts.
    clock: Option<Task<()>>,
}

impl EventEmitter<SubagentsPanelEvent> for SubagentsPanel {}

impl SubagentsPanel {
    pub fn new() -> Self {
        Self {
            subagents: Vec::new(),
            folded: None,
            expanded: HashSet::new(),
            pending_toggle: None,
            last_toggle: None,
            clock: None,
        }
    }

    /// Shows `subagents`, keeping the fold and the open rows of the ones still listed. A new
    /// run after all had finished opens the section again. An unchanged list redraws nothing.
    pub fn set_subagents(&mut self, subagents: Vec<SubagentSnapshot>, cx: &mut Context<Self>) {
        if subagents == self.subagents {
            return;
        }
        let was_running = self.running() > 0;
        self.subagents = subagents;
        let running = self.running() > 0;
        if running && !was_running {
            self.folded = None;
        }
        let listed: HashSet<&str> = self.subagents.iter().map(|s| s.id.as_str()).collect();
        self.expanded.retain(|id| listed.contains(id.as_str()));
        if self.pending_toggle.as_ref().is_some_and(|(id, _)| !listed.contains(id.as_str())) {
            self.pending_toggle = None;
        }
        self.update_clock(running, cx);
        cx.notify();
    }

    pub fn is_empty(&self) -> bool {
        self.subagents.is_empty()
    }

    /// How many subagents are listed and how many of them run.
    pub fn counts(&self) -> (usize, usize) {
        (self.subagents.len(), self.running())
    }

    pub fn is_folded(&self) -> bool {
        self.folded.unwrap_or(self.running() == 0)
    }

    pub fn is_expanded(&self, id: &str) -> bool {
        self.expanded.contains(id)
    }

    pub fn subagent(&self, id: &str) -> Option<&SubagentSnapshot> {
        self.subagents.iter().find(|s| s.id == id)
    }

    /// Stops the clock (the tab is closing).
    pub fn close(&mut self) {
        self.pending_toggle = None;
        self.clock = None;
    }

    fn running(&self) -> usize {
        self.subagents.iter().filter(|s| s.state.is_running()).count()
    }

    fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        self.pending_toggle = None;
        self.folded = Some(!self.is_folded());
        cx.notify();
    }

    fn toggle_row(&mut self, id: &str, cx: &mut Context<Self>) {
        self.last_toggle = None;
        if self.pending_toggle.as_ref().is_some_and(|(pending, _)| pending == id) {
            self.pending_toggle = None;
        }
        if !self.expanded.remove(id) {
            self.expanded.insert(id.to_owned());
        }
        cx.notify();
    }

    fn schedule_toggle_row(&mut self, id: &str, cx: &mut Context<Self>) {
        // A new click starts over: the toggle before it was meant on its own.
        self.last_toggle = None;
        if let Some((prev_id, _)) = self.pending_toggle.take()
            && prev_id != id
        {
            self.toggle_row(&prev_id, cx);
        }
        let target = id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SINGLE_CLICK_DELAY).await;
            let _ = this.update(cx, |panel, cx| {
                if panel.pending_toggle.as_ref().is_some_and(|(pending, _)| pending == &target) {
                    panel.pending_toggle = None;
                    panel.toggle_row(&target, cx);
                    let now = cx.background_executor().now();
                    panel.last_toggle = Some((target.clone(), now));
                }
            });
        });
        self.pending_toggle = Some((id.to_owned(), task));
    }

    fn open_row(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.pending_toggle.as_ref().is_some_and(|(pending, _)| pending == id) {
            self.pending_toggle = None;
        }
        // A double-click slower than the toggle delay: its first click already toggled the
        // steps, which the double-click didn't mean.
        let now = cx.background_executor().now();
        if let Some((toggled, at)) = self.last_toggle.take()
            && toggled == id
            && now.saturating_duration_since(at) < DOUBLE_CLICK_INTERVAL
        {
            self.toggle_row(id, cx);
        }
        cx.emit(SubagentsPanelEvent::Open(id.to_owned()));
    }

    fn next_clock_delay(&self, now: SystemTime) -> Option<Duration> {
        let mut next: Option<Duration> = None;
        for subagent in &self.subagents {
            let started_at = subagent.started_at.map(SystemTime::from);
            if let Some(since) = StatusPillSpec::for_subagent(subagent.state, started_at).since {
                let delay = soprano_ui::status::next_duration_tick(since, now);
                next = Some(next.map_or(delay, |current| current.min(delay)));
            }
        }
        next
    }

    fn update_clock(&mut self, running: bool, cx: &mut Context<Self>) {
        if !running {
            self.clock = None;
            return;
        }
        let Some(delay) = self.next_clock_delay(SystemTime::now()) else {
            self.clock = None;
            return;
        };
        self.clock = Some(cx.spawn(async move |this, cx| {
            let mut delay = delay;
            loop {
                cx.background_executor().timer(delay).await;
                let next = this.update(cx, |this, cx| {
                    cx.notify();
                    let next = this.next_clock_delay(SystemTime::now());
                    if next.is_none() {
                        this.clock = None;
                    }
                    next
                });
                match next {
                    Ok(Some(next_delay)) => delay = next_delay,
                    _ => break,
                }
            }
        }));
    }

    fn render_row(
        &self,
        subagent: &SubagentSnapshot,
        t: &SopranoTheme,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let zoom = t.chat_zoom_factor();
        let expanded = self.is_expanded(&subagent.id);
        let id = subagent.id.clone();
        let chevron_id = id.clone();
        let steps_open_id = id.clone();
        let selector = format!("subagent-row-{id}");
        let toggle_selector = format!("subagent-toggle-{id}");
        let steps_selector = format!("subagent-steps-{id}");
        let pill_selector = format!("subagent-pill-{id}");
        let has_more = !subagent.steps.is_empty() || subagent.task.is_some() || !subagent.steps_recorded;
        let started_at = subagent.started_at.map(SystemTime::from);
        let hover = t.hover;
        let row = div()
            .id(gpui::ElementId::Name(format!("chat-subagent-{id}").into()))
            .debug_selector(move || selector.clone())
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.cz(8.0))
            .h(t.cz(ROW_HEIGHT))
            .px(t.cz(8.0))
            .rounded(t.cz(8.0))
            .overflow_hidden()
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .tooltip(soprano_ui::tooltip("Double-click to open"))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() >= 2 {
                    this.open_row(&id, cx);
                } else {
                    this.schedule_toggle_row(&id, cx);
                }
            }))
            .child(div().debug_selector(move || pill_selector.clone()).flex_none().child(
                StatusPill::new(Some(StatusPillSpec::for_subagent(subagent.state, started_at))).scale(zoom),
            ))
            // Name and type give way before the chevron does (a Claude subagent is named by its
            // task, often longer than the cap); the pill and chevron keep their size.
            .child(
                div()
                    .flex_shrink_1()
                    .min_w_0()
                    .max_w(t.cz(180.0))
                    .truncate()
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::ROW))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.foreground)
                    .child(subagent.name.clone()),
            )
            .when_some(subagent.agent_type.clone(), |row, agent_type| {
                row.child(
                    div()
                        .flex_shrink_1()
                        .min_w_0()
                        .max_w(t.cz(120.0))
                        .truncate()
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(t.muted)
                        .child(agent_type),
                )
            })
            .child(div().flex_1().min_w_0().when_some(subagent.activity.clone(), |cell, activity| {
                cell.child(
                    ActivityLine::new(activity)
                        .compact(true)
                        .fonts(text_size::SMALL * zoom, FontWeight::NORMAL)
                        .color(t.muted),
                )
            }))
            .when(has_more, |row| {
                row.child(
                    div()
                        .id(gpui::ElementId::Name(format!("chat-subagent-toggle-{chevron_id}").into()))
                        .debug_selector(move || toggle_selector.clone())
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(t.cz(18.0))
                        .h(t.cz(18.0))
                        .rounded(t.cz(4.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover))
                        // Its own tooltip over the row's: a click here toggles at once.
                        .tooltip(soprano_ui::tooltip(if expanded { "Hide steps" } else { "Show steps" }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_row(&chevron_id, cx);
                        }))
                        .child(
                            icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(11.0 * zoom)
                                .color(t.dim),
                        ),
                )
            });
        let steps = (expanded && has_more).then(|| {
            div()
                .id(gpui::ElementId::Name(format!("chat-subagent-steps-{steps_open_id}").into()))
                .debug_selector(move || steps_selector.clone())
                .flex()
                .flex_col()
                .gap(t.cz(2.0))
                .pl(t.cz(24.0))
                .pr(t.cz(8.0))
                .pb(t.cz(6.0))
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if event.click_count() >= 2 {
                        this.open_row(&steps_open_id, cx);
                    }
                }))
                .when_some(subagent.task.clone(), |steps, task| {
                    steps.child(
                        div()
                            .truncate()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .text_color(t.dim)
                            .child(task),
                    )
                })
                .children(subagent.steps.iter().map(|step| {
                    ActivityLine::new(step.clone())
                        .fonts(text_size::SMALL * zoom, FontWeight::NORMAL)
                        .color(t.muted)
                }))
                .when(!subagent.steps_recorded, |steps| {
                    steps.child(
                        div()
                            .truncate()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .text_color(t.dim)
                            .child("Its own steps aren't recorded; only its call and result are"),
                    )
                })
        });
        div().flex().flex_col().child(row).children(steps)
    }
}

impl Default for SubagentsPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for SubagentsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.subagents.is_empty() {
            return div().into_any_element();
        }
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let (total, running) = self.counts();
        let folded = self.is_folded();
        let header = SectionHeader::new("chat-subagents-header", "Subagents")
            .count(total)
            .collapsed(folded)
            .scale(zoom)
            .on_toggle(cx.listener(|this, _, _, cx| this.toggle_fold(cx)))
            .h(t.cz(31.0))
            .pl(t.cz(12.0))
            .pr(t.cz(12.0))
            .text_size(t.cz(size::SECTION))
            .when(running > 0, |header| {
                header.end_slot(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(t.cz(4.0))
                        .text_size(t.cz(size::SECTION))
                        .text_color(t.working)
                        .child(icon(IconName::STATUS_WORKING).size(11.0 * zoom).color(t.working))
                        .child(format!("{running} running")),
                )
            });
        let rows: Vec<_> = if folded {
            Vec::new()
        } else {
            self.subagents.iter().map(|s| self.render_row(s, &t, cx).into_any_element()).collect()
        };
        div()
            .debug_selector(|| "chat-subagents".into())
            .w_full()
            .flex()
            .flex_col()
            .rounded(t.cz(12.0))
            .border_1()
            .border_color(t.foreground.opacity(if t.is_dark() { 0.05 } else { 0.08 }))
            .bg(t.popover)
            .overflow_hidden()
            .child(header)
            .when(!folded, |panel| {
                panel.child(
                    div()
                        .id("chat-subagents-list")
                        .flex()
                        .flex_col()
                        .px(t.cz(4.0))
                        .pb(t.cz(4.0))
                        .max_h(t.cz(ROW_HEIGHT * VISIBLE_ROWS))
                        .overflow_y_scroll()
                        .children(rows),
                )
            })
            .into_any_element()
    }
}
