//! The chat's Subagents section, above the composer: what the helper agents the tab's agent
//! started are doing. Hidden while there are none.
//!
//! ```text
//! ┌ card r12 (composer width) ───────────────────────────────────┐
//! │ Subagents 3 ⌄                                  ◌ 2 running   │  header h31 (folds)
//! │ ◌ Working 12s  ThemeScout  scout   Read src/theme.rs         │  row h28, click: steps
//! │                  ✓ Read · src/theme.rs                       │  steps, oldest first
//! │ ✓ Done  Ampere  explorer   Replied · Five crates             │
//! └──────────────────────── scrolls past ~5 rows ────────────────┘
//! ```

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use gpui::{Context, FontWeight, IntoElement, ParentElement, Render, Styled, Task, Window, div, prelude::*};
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

pub struct SubagentsPanel {
    subagents: Vec<SubagentSnapshot>,
    /// The person's fold of the section; `None` follows the default (open while any runs).
    folded: Option<bool>,
    /// Rows showing their steps, by subagent id.
    expanded: HashSet<String>,
    /// Redraws once a second while a Working pill counts.
    clock: Option<Task<()>>,
}

impl SubagentsPanel {
    pub fn new() -> Self {
        Self { subagents: Vec::new(), folded: None, expanded: HashSet::new(), clock: None }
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

    /// Stops the clock (the tab is closing).
    pub fn close(&mut self) {
        self.clock = None;
    }

    fn running(&self) -> usize {
        self.subagents.iter().filter(|s| s.state.is_running()).count()
    }

    fn toggle_fold(&mut self, cx: &mut Context<Self>) {
        self.folded = Some(!self.is_folded());
        cx.notify();
    }

    fn toggle_row(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(id) {
            self.expanded.insert(id.to_owned());
        }
        cx.notify();
    }

    fn update_clock(&mut self, running: bool, cx: &mut Context<Self>) {
        if !running {
            self.clock = None;
            return;
        }
        if self.clock.is_some() {
            return;
        }
        self.clock = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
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
        let selector = format!("subagent-row-{id}");
        let steps_selector = format!("subagent-steps-{id}");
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
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_row(&id, cx)))
            .child(StatusPill::new(Some(StatusPillSpec::for_subagent(subagent.state, started_at))))
            .child(
                div()
                    .flex_none()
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
                        .flex_none()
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
                    icon(if expanded { IconName::ChevronDown } else { IconName::ChevronRight })
                        .size(11.0 * zoom)
                        .color(t.dim),
                )
            });
        let steps = (expanded && has_more).then(|| {
            div()
                .debug_selector(move || steps_selector.clone())
                .flex()
                .flex_col()
                .gap(t.cz(2.0))
                .pl(t.cz(24.0))
                .pr(t.cz(8.0))
                .pb(t.cz(6.0))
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
