//! Pieces the timeline's rows share: the work-log line (`WorkLogLineView`, `ShimmerLabel`) and
//! the chat's type scale.

use std::rc::Rc;
use std::time::Duration;

use gpui::{Animation, AnimationExt as _, HighlightStyle, StyledText};
use gpui::{
    AnyElement, App, ClickEvent, ElementId, FontWeight, Hsla, IntoElement, MouseButton, ParentElement,
    RenderOnce, SharedString, Styled, Window, div, prelude::*, px,
};
use soprano_ui::fonts::{MONO_FONT_FAMILY, TERMINAL_FONT_FAMILY, UI_FONT_FAMILY};
use soprano_ui::{ActiveSopranoTheme, IconName, SopranoTheme, icon};

use crate::work_log::timeline_icon;

/// The chat's type scale (Soprano Agents' Tailwind sizes).
pub mod text_size {
    /// `text-sm`: titles, body, assistant prose.
    pub const BODY: f32 = 14.0;
    /// Rows of menus and panels.
    pub const ROW: f32 = 13.0;
    /// `text-xs`: meta lines, buttons.
    pub const SMALL: f32 = 12.0;
    /// `text-2xs`: kbd hints.
    pub const TINY: f32 = 11.0;
    /// Command output.
    pub const CODE: f32 = 13.0;
}

/// The code font of every command, output, path and diff in the chat (Swift used one mono
/// family for all of them); Geist Mono stays for tabular numbers.
pub const CODE_FONT_FAMILY: &str = TERMINAL_FONT_FAMILY;

/// Where a work-log line's label starts, and with it every body hung under the line (output,
/// diff, thought, an approval's command, reason and status): the 16 px icon slot 6 px in,
/// then 10 px (Swift `WorkLogRows`: icon frame at 6, label at 32).
pub const BODY_INSET: f32 = 32.0;

/// The 16 px slot a work-log icon is centered in, so labels start at [`BODY_INSET`] whatever
/// the glyph's size.
pub fn icon_slot(icon: impl IntoElement, t: &SopranoTheme) -> gpui::Div {
    div().flex_none().ml(t.cz(6.0)).w(t.cz(16.0)).mr(t.cz(10.0)).flex().justify_center().child(icon)
}

/// A single line of UI text.
pub fn label(text: impl Into<SharedString>, size: f32, color: Hsla, cx: &App) -> gpui::Div {
    let t = cx.soprano_theme();
    div()
        .font_family(UI_FONT_FAMILY)
        .text_size(t.cz(size))
        .text_color(color)
        .whitespace_nowrap()
        .child(text.into())
}

/// A single line of mono text.
pub fn mono(text: impl Into<SharedString>, size: f32, color: Hsla, cx: &App) -> gpui::Div {
    let t = cx.soprano_theme();
    div()
        .font_family(MONO_FONT_FAMILY)
        .text_size(t.cz(size))
        .text_color(color)
        .whitespace_nowrap()
        .child(text.into())
}

/// A label that shimmers while its step runs: `color` with a window of `highlight` sweeping
/// across it every 2.2 s; under Reduce Motion or while the window is inactive/hidden it simply
/// shows in `highlight` so background windows don't submit GPU frames.
pub fn shimmer_label(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
    color: Hsla,
    highlight: Hsla,
    shimmering: bool,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let t = cx.soprano_theme();
    let text = text.into();
    if !shimmering {
        return div()
            .font_family(UI_FONT_FAMILY)
            .text_size(t.cz(text_size::BODY))
            .text_color(color)
            .truncate()
            .child(text)
            .into_any_element();
    }
    if cx.reduce_motion() || t.reduce_motion() || !window.is_window_active() || !window.is_visible() {
        return div()
            .font_family(UI_FONT_FAMILY)
            .text_size(t.cz(text_size::BODY))
            .text_color(highlight)
            .truncate()
            .child(text)
            .into_any_element();
    }
    // One capped sweep for every active label. Only color the handful of
    // characters inside the highlight, keeping one text layout for truncation.
    let len = text.chars().count() as f32;
    div()
        .font_family(UI_FONT_FAMILY)
        .text_size(t.cz(text_size::BODY))
        .text_color(color)
        .truncate()
        .child(StyledText::new(text.clone()).with_animation(
            id,
            Animation::new(Duration::from_millis(2_200)).repeat_synced().with_max_fps(12.0),
            move |label, phase| {
                // Roughly 36 logical pixels either side at the 14 px body size.
                let radius = 5.0;
                let center = phase * (len + 2.0 * radius) - radius;
                let highlights = text
                    .char_indices()
                    .enumerate()
                    .skip((center - radius).max(0.0) as usize)
                    .take(11)
                    .filter_map(|(i, (start, ch))| {
                        let amount = 1.0 - (i as f32 - center).abs() / radius;
                        (amount > 0.0).then(|| {
                            (
                                start..start + ch.len_utf8(),
                                HighlightStyle {
                                    color: Some(color.blend(highlight.opacity(amount))),
                                    ..Default::default()
                                },
                            )
                        })
                    });
                label.with_highlights(highlights)
            },
        ))
        .into_any_element()
}

/// Where a work-log line's chevron sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chevron {
    /// No chevron and no slot (approvals, Thinking).
    None,
    /// In the trailing 16 px slot; `None` leaves the slot empty.
    Trailing(Option<bool>),
    /// Right after the label (group summaries, live work rows).
    AfterLabel(bool),
}

/// A work-log line: a 24 px line with a 16 px icon in a 24 px column, the label (truncating),
/// an optional detail, then the trailing note, failure mark, hover timestamp and chevron.
#[derive(IntoElement)]
pub struct WorkLogLine {
    id: SharedString,
    /// The row's hover group: the timestamp shows while it is hovered.
    group: SharedString,
    icon: IconName,
    icon_color: Option<Hsla>,
    label: SharedString,
    label_color: Option<Hsla>,
    highlight: Option<Hsla>,
    /// The label's color while the row is hovered (group summaries).
    label_hover: Option<Hsla>,
    shimmering: bool,
    detail: Option<(SharedString, bool)>,
    note: Option<AnyElement>,
    failed: bool,
    time: Option<SharedString>,
    chevron: Chevron,
}

fn one_line(text: SharedString) -> SharedString {
    if text.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        crate::work_log::single_line(&text).into()
    } else {
        text
    }
}

impl WorkLogLine {
    pub fn new(
        id: impl Into<SharedString>,
        group: impl Into<SharedString>,
        icon: IconName,
        label: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            group: group.into(),
            icon,
            icon_color: None,
            label: one_line(label.into()),
            label_color: None,
            highlight: None,
            label_hover: None,
            shimmering: false,
            detail: None,
            note: None,
            failed: false,
            time: None,
            chevron: Chevron::Trailing(None),
        }
    }

    pub fn label_color(mut self, color: Hsla) -> Self {
        self.label_color = Some(color);
        self
    }

    /// The label's color while the row (its hover group) is hovered.
    pub fn label_hover(mut self, color: Hsla) -> Self {
        self.label_hover = Some(color);
        self
    }

    pub fn icon_color(mut self, color: Hsla) -> Self {
        self.icon_color = Some(color);
        self
    }

    /// Shimmers toward `highlight` while `shimmering`.
    pub fn shimmer(mut self, shimmering: bool, highlight: Hsla) -> Self {
        self.shimmering = shimmering;
        self.highlight = Some(highlight);
        self
    }

    /// Text after the label: mono when `is_code`.
    pub fn detail(mut self, detail: Option<String>, is_code: bool) -> Self {
        self.detail = detail.map(|d| one_line(d.into())).filter(|d| !d.is_empty()).map(|d| (d, is_code));
        self
    }

    pub fn note(mut self, note: Option<AnyElement>) -> Self {
        self.note = note;
        self
    }

    pub fn failed(mut self, failed: bool) -> Self {
        self.failed = failed;
        self
    }

    /// The time at the end of the line; pass it only while the row is hovered (it takes its
    /// room from the label). Empty for a replayed item.
    pub fn time(mut self, time: String) -> Self {
        self.time = (!time.is_empty()).then(|| time.into());
        self
    }

    pub fn chevron(mut self, chevron: Chevron) -> Self {
        self.chevron = chevron;
        self
    }
}

fn chevron_icon(open: bool, size: f32, color: Hsla) -> impl IntoElement {
    icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(size).color(color)
}

impl RenderOnce for WorkLogLine {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        let muted = t.muted;
        let label_color = self.label_color.unwrap_or(muted);
        let icon_color = self.icon_color.unwrap_or(if self.failed { t.failed.opacity(0.85) } else { muted });
        let label = match self.label_hover.filter(|_| !self.shimmering) {
            Some(hover) => div()
                .font_family(UI_FONT_FAMILY)
                .text_size(t.cz(text_size::BODY))
                .text_color(label_color)
                .group_hover(self.group.clone(), move |s| s.text_color(hover))
                .truncate()
                .child(self.label.clone())
                .into_any_element(),
            None => shimmer_label(
                SharedString::from(format!("{}-label", self.id)),
                self.label.clone(),
                label_color,
                self.highlight.unwrap_or(label_color),
                self.shimmering,
                window,
                cx,
            ),
        };
        let icon_scale = t.chat_zoom_factor();
        let chevron_color = muted.opacity(0.7);
        div()
            .h(t.cz(24.0))
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .child(icon_slot(icon(self.icon).size(13.0 * icon_scale).color(icon_color), &t))
            .child(div().debug_selector(|| format!("work-log-label:{}", self.id)).min_w_0().child(label))
            .when_some(
                match self.chevron {
                    Chevron::AfterLabel(open) => Some(open),
                    _ => None,
                },
                |line, open| {
                    line.child(div().flex_none().ml(t.cz(4.0)).child(chevron_icon(
                        open,
                        10.0 * icon_scale,
                        chevron_color,
                    )))
                },
            )
            .child(div().flex_1().min_w_0().pl(t.cz(6.0)).when_some(
                self.detail,
                |cell, (detail, is_code)| {
                    let family = if is_code { CODE_FONT_FAMILY } else { UI_FONT_FAMILY };
                    let size = if is_code { text_size::SMALL } else { text_size::BODY };
                    cell.font_family(family)
                        .text_size(t.cz(size))
                        .text_color(muted.opacity(0.85))
                        .truncate()
                        .child(detail)
                },
            ))
            .when_some(self.note, |line, note| {
                line.child(div().flex_none().max_w(gpui::relative(0.4)).truncate().ml(t.cz(6.0)).child(note))
            })
            .when(self.failed, |line| {
                line.child(div().flex_none().ml(t.cz(6.0)).child(
                    icon(timeline_icon::CIRCLE_X).size(10.0 * icon_scale).color(t.failed.opacity(0.85)),
                ))
            })
            .when_some(self.time, |line, time| {
                // The owner passes the time only while the row is hovered, so it takes room
                // from the label then and never otherwise (Swift `layoutLine`). A group-hover
                // style cannot do that: it is only known while painting, too late to lay out.
                line.child(
                    div()
                        .debug_selector(|| format!("work-log-time:{}", self.id))
                        .flex_none()
                        .ml(t.cz(6.0))
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::SMALL))
                        .text_color(muted)
                        .whitespace_nowrap()
                        .child(time),
                )
            })
            .when_some(
                match self.chevron {
                    Chevron::Trailing(state) => Some(state),
                    _ => None,
                },
                |line, state| {
                    line.child(
                        div()
                            .flex_none()
                            .w(t.cz(16.0))
                            .ml(t.cz(6.0))
                            .mr(t.cz(2.0))
                            .flex()
                            .justify_center()
                            .when_some(state, |slot, open| {
                                slot.child(chevron_icon(open, 10.0 * icon_scale, chevron_color))
                            }),
                    )
                },
            )
            .font_weight(FontWeight::NORMAL)
            .line_height(px(t.cz(24.0).into()))
    }
}

/// How a [`TimelineButton`] looks (Swift `TimelineButton.Style`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineButtonStyle {
    /// Muted text without a fill; hovered, foreground on the hover fill ("Send now", "Remove",
    /// "Show full message").
    GhostMuted,
    /// A 20 px inline action without a fill, muted or in the foreground; hovered, foreground
    /// and underlined (an approval's "Decline", "Approve", "More").
    Inline { muted: bool },
}

impl TimelineButtonStyle {
    /// The text color at rest and while hovered, and the fill while hovered.
    pub fn colors(self, t: &SopranoTheme) -> (Hsla, Hsla, Option<Hsla>) {
        match self {
            Self::GhostMuted => (t.muted, t.foreground, Some(t.hover)),
            Self::Inline { muted } => (if muted { t.muted } else { t.foreground }, t.foreground, None),
        }
    }

    /// Height and side padding (designed px).
    fn metrics(self) -> (f32, f32) {
        match self {
            Self::GhostMuted => (24.0, 8.0),
            Self::Inline { .. } => (20.0, 2.0),
        }
    }
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// A quiet text button of the timeline's rows, with an optional leading icon that brightens with
/// its label.
#[derive(IntoElement)]
pub struct TimelineButton {
    id: SharedString,
    label: SharedString,
    icon: Option<IconName>,
    style: TimelineButtonStyle,
    tooltip: Option<SharedString>,
    on_click: Option<ClickHandler>,
}

impl TimelineButton {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        style: TimelineButtonStyle,
    ) -> Self {
        Self { id: id.into(), label: label.into(), icon: None, style, tooltip: None, on_click: None }
    }

    pub fn icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for TimelineButton {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        let (rest, hovered, fill) = self.style.colors(&t);
        let (height, padding) = self.style.metrics();
        let underline = matches!(self.style, TimelineButtonStyle::Inline { .. });
        let group = SharedString::from(format!("{}-group", self.id));
        div()
            .id(ElementId::Name(self.id.clone()))
            .group(group.clone())
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.cz(6.0))
            .h(t.cz(height))
            .px(t.cz(padding))
            .rounded(t.cz(6.0))
            .font_family(UI_FONT_FAMILY)
            .text_size(t.cz(text_size::SMALL))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rest)
            .whitespace_nowrap()
            .cursor_pointer()
            .hover(move |style| {
                let style = style.text_color(hovered);
                let style = if underline { style.underline() } else { style };
                match fill {
                    Some(fill) => style.bg(fill),
                    None => style,
                }
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(self.icon, |button, name| {
                button.child(
                    icon(name)
                        .size(12.0 * t.chat_zoom_factor())
                        .color(rest)
                        .group_hover_color(group.clone(), hovered),
                )
            })
            .child(self.label)
            .when_some(self.tooltip, |button, text| button.tooltip(soprano_ui::tooltip(text)))
            .when_some(self.on_click, |button, handler| {
                button.on_click(move |event, window, cx| handler(event, window, cx))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn queued_message_buttons_are_muted_until_hovered(cx: &mut gpui::TestAppContext) {
        cx.update(soprano_ui::init_for_tests);
        let t = cx.update(|cx| cx.soprano_theme().clone());
        let (rest, hovered, fill) = TimelineButtonStyle::GhostMuted.colors(&t);
        assert_eq!((rest, hovered, fill), (t.muted, t.foreground, Some(t.hover)));
        // The approval bar's actions never fill: the bar is 20 px, as they are.
        assert_eq!(TimelineButtonStyle::Inline { muted: true }.colors(&t), (t.muted, t.foreground, None));
        assert_eq!(TimelineButtonStyle::Inline { muted: false }.colors(&t).0, t.foreground);
        assert_eq!(TimelineButtonStyle::Inline { muted: false }.metrics().0, 20.0);
    }

    #[test]
    fn command_output_and_diffs_in_a_chat_use_the_same_code_font() {
        // Diffs, code blocks and inline code are set in the terminal font by soprano-editor.
        assert_eq!(CODE_FONT_FAMILY, soprano_ui::fonts::TERMINAL_FONT_FAMILY);
    }

    #[test]
    fn a_work_log_label_starts_where_the_bodies_under_it_do() {
        // The icon slot: 6 px in, 16 px wide, 10 px before the label.
        assert_eq!(6.0 + 16.0 + 10.0, BODY_INSET);
    }
}
