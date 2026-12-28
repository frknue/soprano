//! What floats over the composer (`ComposerMenus.swift`, `ComposerPopover.swift`,
//! `ContextMeterCardContent`): the model picker, the thinking and permission menus, the context
//! card, and the approval's "More" menu.

use gpui::{
    Anchor, AnyElement, App, Context, DismissEvent, Entity, FocusHandle, FontWeight, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Point, SharedString, Styled, Subscription, Window, anchored,
    deferred, div, point, prelude::*, px,
};
use gpui_component::input::{Enter, Escape, MoveDown, MoveUp};
use soprano_chat::AgentChatConfigOption;
use soprano_ui::button::ButtonSize;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::menu::{ContextMenu, MenuItem};
use soprano_ui::{ActiveSopranoTheme, Button, IconName, SopranoTheme, icon};

use crate::composer::{ComposerEvent, ComposerView};
use crate::composer_logic::{
    ContextLevel, MODE_CATEGORY, MODEL_CATEGORY, THINKING_CATEGORY, option_of, option_title,
};
use crate::composer_parts::agent_glyph;
use crate::model_picker::{ModelPicker, ModelPickerContext, ModelPickerEvent};
use crate::widgets::text_size;
use crate::work_log::timeline_icon;

/// Space between a popover and the control that opened it.
const GAP: f32 = 6.0;
const OPTION_MENU_WIDTH: f32 = 296.0;
const CONTEXT_CARD_WIDTH: f32 = 272.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverKind {
    Agent,
    Model,
    Traits,
    Permissions,
    Context,
}

/// An open popover: its kind and the keyboard highlight, or the model picker.
pub struct Popover {
    pub kind: PopoverKind,
    pub(crate) highlighted: Option<usize>,
    /// The model picker, for that kind.
    pub(crate) picker: Option<Entity<ModelPicker>>,
    /// The card itself, which has the keyboard; the model picker has its own.
    focus: FocusHandle,
    /// The model or option list's scroll position (the highlight stays in view).
    pub(crate) scroll: gpui::ScrollHandle,
    _subscription: Option<Subscription>,
}

impl Popover {
    pub(crate) fn new(
        kind: PopoverKind,
        composer: &ComposerView,
        window: &mut Window,
        cx: &mut Context<ComposerView>,
    ) -> Self {
        let focus = cx.focus_handle();
        let mut popover = Self {
            kind,
            highlighted: None,
            picker: None,
            focus,
            scroll: gpui::ScrollHandle::new(),
            _subscription: None,
        };
        match kind {
            PopoverKind::Agent => {
                let current = composer.session.borrow().launch.profile_id.clone();
                popover.highlighted = composer
                    .available_agents
                    .iter()
                    .position(|agent| agent.profile_id == current)
                    .or_else(|| (!composer.available_agents.is_empty()).then_some(0));
                popover.focus.focus(window, cx);
            }
            PopoverKind::Model => {
                let context = composer.model_picker_context();
                let picker = cx.new(|cx| ModelPicker::new(context, true, window, cx));
                popover._subscription = Some(cx.subscribe_in(&picker, window, ComposerView::on_model_picker));
                popover.picker = Some(picker);
            }
            PopoverKind::Traits | PopoverKind::Permissions => {
                let category = if kind == PopoverKind::Traits { THINKING_CATEGORY } else { MODE_CATEGORY };
                popover.highlighted = composer_option(composer, category)
                    .and_then(|o| o.values.iter().position(|v| v.value == o.current_value));
                popover.focus.focus(window, cx);
            }
            PopoverKind::Context => popover.focus.focus(window, cx),
        }
        if let Some(index) = popover.highlighted {
            popover.scroll.scroll_to_item(index);
        }
        popover
    }
}

fn composer_option(composer: &ComposerView, category: &str) -> Option<AgentChatConfigOption> {
    option_of(composer.session.borrow().config_options(), category).cloned()
}

fn category(kind: PopoverKind) -> &'static str {
    match kind {
        PopoverKind::Model => MODEL_CATEGORY,
        PopoverKind::Traits => THINKING_CATEGORY,
        PopoverKind::Agent | PopoverKind::Permissions | PopoverKind::Context => MODE_CATEGORY,
    }
}

#[derive(Clone)]
enum PickTarget {
    Option { kind: PopoverKind, value: String },
    Agent { profile_id: String },
}

/// The selectable rows of a list popover, in order.
fn targets(composer: &ComposerView, kind: PopoverKind) -> Vec<PickTarget> {
    match kind {
        PopoverKind::Agent => composer
            .available_agents
            .iter()
            .map(|agent| PickTarget::Agent { profile_id: agent.profile_id.clone() })
            .collect(),
        PopoverKind::Traits | PopoverKind::Permissions => {
            let Some(option) = composer_option(composer, category(kind)) else { return Vec::new() };
            option.values.into_iter().map(|v| PickTarget::Option { kind, value: v.value }).collect()
        }
        PopoverKind::Model | PopoverKind::Context => Vec::new(),
    }
}

impl ComposerView {
    /// The approval panel's "More" menu (Always allow, …).
    pub(crate) fn show_more_approvals(
        &mut self,
        position: Point<Pixels>,
        options: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.weak_entity();
        let items = options
            .into_iter()
            .map(|(id, name)| {
                let entity = entity.clone();
                MenuItem::new(name).on_select(move |window, cx| {
                    if let Some(view) = entity.upgrade() {
                        view.update(cx, |view, cx| view.choose_permission(&id, window, cx));
                    }
                })
            })
            .collect();
        let menu = ContextMenu::new(position, items, window, cx);
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.more_menu = None;
            cx.notify();
        });
        self.more_menu = Some((menu, subscription));
        cx.notify();
    }

    fn popover_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.popover_command(&event.keystroke.key, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Escape closes, ↑/↓ move the highlight, Return picks (compacts in the context card).
    /// Returns whether the key was the popover's; the model picker takes its keys itself.
    fn popover_command(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(kind) = self.popover.as_ref().map(|p| p.kind) else { return false };
        if kind == PopoverKind::Model {
            return false;
        }
        if key == "escape" {
            self.close_popover(cx);
            self.focus_editor(window, cx);
            return true;
        }
        if kind == PopoverKind::Context {
            if key == "enter" && self.session.borrow().can_compact() {
                self.compact(window, cx);
                return true;
            }
            return false;
        }
        let options = targets(self, kind);
        let Some(popover) = self.popover.as_mut() else { return false };
        match key {
            "down" | "up" => {
                if !options.is_empty() {
                    let delta: isize = if key == "down" { 1 } else { -1 };
                    let current = popover
                        .highlighted
                        .map_or(if delta > 0 { -1 } else { options.len() as isize }, |h| h as isize);
                    let index = (current + delta).clamp(0, options.len() as isize - 1) as usize;
                    popover.highlighted = Some(index);
                    popover.scroll.scroll_to_item(index);
                    cx.notify();
                }
                true
            }
            "enter" => {
                if let Some(target) = popover.highlighted.and_then(|h| options.get(h)).cloned() {
                    self.apply_pick(target, window, cx);
                }
                true
            }
            _ => false,
        }
    }

    /// The pointer entered list row `index`: it takes the keyboard highlight, without scrolling.
    fn highlight_popover_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(popover) = self.popover.as_mut()
            && popover.highlighted != Some(index)
        {
            popover.highlighted = Some(index);
            cx.notify();
        }
    }

    fn apply_pick(&mut self, target: PickTarget, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            PickTarget::Option { kind, value } => {
                if let Some(option) = composer_option(self, category(kind)) {
                    self.set_option(&option.id, &value, window, cx);
                }
            }
            PickTarget::Agent { profile_id } => {
                self.request_switch_agent(profile_id, None, window, cx);
            }
        }
    }

    /// What the model picker shows now.
    fn model_picker_context(&self) -> ModelPickerContext {
        let session = self.session.borrow();
        ModelPickerContext {
            profile_id: session.launch.profile_id.clone(),
            agent_name: self.agent_name.clone(),
            options: session.config_options().to_vec(),
            agents: self.available_agents.clone(),
            can_switch: self.can_switch_agent(),
            loading: false,
        }
    }

    fn on_model_picker(
        &mut self,
        _: &Entity<ModelPicker>,
        event: &ModelPickerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ModelPickerEvent::PickModel(choice) if choice.is_current_agent => {
                self.session.borrow_mut().set_config_option(&choice.option_id, &choice.value.value);
            }
            ModelPickerEvent::PickModel(choice) => {
                if self.can_switch_agent() {
                    // `set_agent_name` moves the picker to the new agent once the chat switched.
                    cx.emit(ComposerEvent::SwitchAgent {
                        profile_id: choice.profile_id.clone(),
                        model: Some((choice.option_id.clone(), choice.value.value.clone())),
                    });
                }
            }
            ModelPickerEvent::PickEffort { id, value } => {
                self.session.borrow_mut().set_config_option(id, value);
            }
            ModelPickerEvent::SwitchAgent(profile_id) => {
                self.request_switch_agent(profile_id.clone(), None, window, cx);
            }
            ModelPickerEvent::Dismiss => {
                self.close_popover(cx);
                self.focus_editor(window, cx);
            }
        }
        cx.notify();
    }

    /// After a model pick switched the chat to another agent: the open picker shows that agent's
    /// models, and the keyboard goes to its effort levels.
    pub(crate) fn show_current_agent_in_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = self.popover.as_ref().and_then(|p| p.picker.clone()) else { return };
        let context = self.model_picker_context();
        picker.update(cx, |picker, cx| {
            picker.set_context(context);
            picker.show_current_agent(window, cx);
        });
    }

    /// Whether the open popover has the keyboard.
    pub(crate) fn popover_has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.popover.as_ref().is_some_and(|popover| match &popover.picker {
            Some(picker) => picker.read(cx).contains_focused(window, cx),
            None => popover.focus.is_focused(window),
        })
    }

    pub(crate) fn render_popover(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut layers: Vec<AnyElement> =
            self.more_menu.as_ref().map(|(menu, _)| menu.clone().into_any_element()).into_iter().collect();
        let Some(kind) = self.popover.as_ref().map(|p| p.kind) else { return layers };
        let t = cx.soprano_theme().clone();
        let focus = self.popover.as_ref().map(|p| p.focus.clone()).expect("popover");
        let (anchor_bounds, corner) = match kind {
            PopoverKind::Agent => (self.anchors.agent.get(), Anchor::BottomRight),
            PopoverKind::Model => (self.anchors.model.get(), Anchor::BottomRight),
            PopoverKind::Traits => (self.anchors.traits.get(), Anchor::BottomRight),
            PopoverKind::Permissions => (self.anchors.permissions.get(), Anchor::BottomLeft),
            PopoverKind::Context => (self.anchors.meter.get(), Anchor::BottomRight),
        };
        let position = match corner {
            Anchor::BottomRight => point(anchor_bounds.right(), anchor_bounds.top() - t.cz(GAP)),
            _ => point(anchor_bounds.left(), anchor_bounds.top() - t.cz(GAP)),
        };
        let content = match kind {
            PopoverKind::Agent => self.render_agent_menu(cx),
            PopoverKind::Model => {
                let context = self.model_picker_context();
                let picker = self.popover.as_ref().and_then(|p| p.picker.clone()).expect("model picker");
                picker.update(cx, |picker, _| picker.set_context(context));
                picker.into_any_element()
            }
            PopoverKind::Traits | PopoverKind::Permissions => self.render_option_menu(kind, cx),
            PopoverKind::Context => self.render_context_card(cx),
        };
        let card = div()
            .id("composer-popover")
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::popover_key))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.popover_command("escape", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.popover_command("up", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.popover_command("down", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if this.popover_command("enter", window, cx) {
                    cx.stop_propagation();
                }
            }))
            // A press on the popover's own chip is the chip's: it toggles the popover closed.
            .on_mouse_down_out(cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                if anchor_bounds.contains(&event.position) {
                    return;
                }
                this.close_popover(cx);
                this.focus_editor(window, cx);
            }))
            .occlude()
            .rounded(t.cz(8.0))
            .border_1()
            .border_color(t.border)
            .bg(t.popover)
            .shadow_lg()
            .overflow_hidden()
            .child(content);
        layers.push(
            deferred(
                anchored()
                    .position(position)
                    .anchor(corner)
                    .snap_to_window_with_margin(t.cz(8.0))
                    .child(card),
            )
            .with_priority(1)
            .into_any_element(),
        );
        layers
    }

    /// The agent switcher menu: all available chat agents with their icons, current one checked.
    fn render_agent_menu(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let Some(popover) = self.popover.as_ref() else { return div().into_any_element() };
        let highlighted = popover.highlighted;
        let scroll = popover.scroll.clone();
        let current_profile = self.session.borrow().launch.profile_id.clone();
        let rows: Vec<AnyElement> = self
            .available_agents
            .iter()
            .enumerate()
            .map(|(index, agent)| {
                let current = agent.profile_id == current_profile;
                let profile_id = agent.profile_id.clone();
                let fill = if highlighted == Some(index) {
                    Some(t.foreground.opacity(0.09))
                } else if current {
                    Some(t.foreground.opacity(0.06))
                } else {
                    None
                };
                let id = SharedString::from(format!("composer-agent-{index}"));
                let selector = id.to_string();
                div()
                    .id(id)
                    .debug_selector(move || selector.clone())
                    .min_h(t.cz(28.0))
                    .px(t.cz(8.0))
                    .py(t.cz(4.0))
                    .rounded(t.cz(4.0))
                    .flex()
                    .items_center()
                    .gap(t.cz(8.0))
                    .cursor_pointer()
                    .when_some(fill, |row, fill| row.bg(fill))
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.highlight_popover_row(index, cx);
                        }
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_pick(PickTarget::Agent { profile_id: profile_id.clone() }, window, cx)
                    }))
                    .child(agent_glyph(&agent.profile_id, 15.0, t.muted, &t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::BODY))
                            .text_color(t.foreground)
                            .truncate()
                            .child(agent.name.clone()),
                    )
                    .child(check(current, &t))
                    .into_any_element()
            })
            .collect();
        div()
            .w(t.cz(OPTION_MENU_WIDTH))
            .p(t.cz(4.0))
            .flex()
            .flex_col()
            .gap(t.cz(2.0))
            .child(
                div()
                    .px(t.cz(8.0))
                    .pt(t.cz(6.0))
                    .pb(t.cz(4.0))
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.muted)
                    .child("Agent"),
            )
            .child(
                div()
                    .id("composer-agent-list")
                    .debug_selector(|| "composer-agent-list".into())
                    .max_h(t.cz(400.0))
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .flex()
                    .flex_col()
                    .gap(t.cz(2.0))
                    .children(rows),
            )
            .into_any_element()
    }

    /// One setting's choices (thinking level, permission mode): a muted group label over rows
    /// with their descriptions, the current one checked; ↑/↓ and Return pick.
    fn render_option_menu(&mut self, kind: PopoverKind, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let Some(option) = composer_option(self, category(kind)) else { return div().into_any_element() };
        let Some(popover) = self.popover.as_ref() else { return div().into_any_element() };
        let highlighted = popover.highlighted;
        let scroll = popover.scroll.clone();
        let rows: Vec<AnyElement> = option
            .values
            .iter()
            .enumerate()
            .map(|(index, value)| {
                let current = value.value == option.current_value;
                let picked = value.value.clone();
                list_row(
                    SharedString::from(format!("composer-option-value-{index}")),
                    option_title(&value.name),
                    value.detail.clone(),
                    highlighted == Some(index),
                    current,
                    &t,
                )
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.highlight_popover_row(index, cx);
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_pick(PickTarget::Option { kind, value: picked.clone() }, window, cx)
                }))
                .child(check(current, &t))
                .into_any_element()
            })
            .collect();
        div()
            .w(t.cz(OPTION_MENU_WIDTH))
            .p(t.cz(4.0))
            .flex()
            .flex_col()
            .gap(t.cz(2.0))
            .child(
                div()
                    .px(t.cz(8.0))
                    .pt(t.cz(6.0))
                    .pb(t.cz(4.0))
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.muted)
                    .child(option.name.clone()),
            )
            // Only the rows scroll (Swift capped the list at 400), so the label stays put and
            // the scroll handle's items are the rows ↑/↓ bring into view.
            .child(
                div()
                    .id("composer-option-list")
                    .debug_selector(|| "composer-option-list".into())
                    .max_h(t.cz(400.0))
                    .overflow_y_scroll()
                    .track_scroll(&scroll)
                    .flex()
                    .flex_col()
                    .gap(t.cz(2.0))
                    .children(rows),
            )
            .into_any_element()
    }

    /// The meter's card: "Context window", a bar, `62.4k of 200k tokens used · 31%`, what
    /// compacting does, and "Compact conversation".
    fn render_context_card(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let reading = self.context_reading();
        let can_compact = self.session.borrow().can_compact();
        let tint = match reading.map(|r| r.level()).unwrap_or(ContextLevel::Normal) {
            ContextLevel::Normal => t.accent,
            ContextLevel::Warning => t.approval,
            ContextLevel::Critical => t.failed,
        };
        let inner = CONTEXT_CARD_WIDTH - 24.0;
        let fraction = reading.map_or(0.0, |r| r.clamped_fraction());
        div()
            .w(t.cz(CONTEXT_CARD_WIDTH))
            .p(t.cz(12.0))
            .flex()
            .flex_col()
            .child(
                div()
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::ROW))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.foreground)
                    .child("Context window"),
            )
            .child(
                div()
                    .mt(t.cz(10.0))
                    .h(t.cz(6.0))
                    .w(t.cz(inner))
                    .rounded(t.cz(3.0))
                    .bg(t.foreground.opacity(0.1))
                    .child(div().h_full().w(t.cz(inner * fraction)).rounded(t.cz(3.0)).bg(tint)),
            )
            .child(
                div()
                    .mt(t.cz(6.0))
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .text_color(t.muted)
                    .child(
                        reading
                            .map(|r| r.summary())
                            .unwrap_or_else(|| "Context usage is not known yet.".into()),
                    ),
            )
            .child(
                div()
                    .mt(t.cz(4.0))
                    .font_family(UI_FONT_FAMILY)
                    .text_size(t.cz(text_size::SMALL))
                    .text_color(t.muted)
                    .child("Compacting summarizes earlier messages to free space."),
            )
            .child(
                div().mt(t.cz(12.0)).flex().child(
                    Button::new("composer-compact", "Compact conversation")
                        .icon(timeline_icon::MINIMIZE)
                        .size(ButtonSize::Sm)
                        .scale(t.chat_zoom_factor())
                        .disabled(!can_compact)
                        .on_click(cx.listener(|this, _, window, cx| this.compact(window, cx))),
                ),
            )
            .into_any_element()
    }
}

/// A row of a composer list (min h28, r4, px8): the current value has a 6 % fill, the
/// highlighted row 9 %. The pointer moves that one highlight (`highlight_popover_row`) rather
/// than painting a second one, so Return picks the row under it (Swift's `ComposerListRow`).
fn list_row(
    id: SharedString,
    title: String,
    subtitle: Option<String>,
    highlighted: bool,
    current: bool,
    t: &SopranoTheme,
) -> gpui::Stateful<gpui::Div> {
    let fill = if highlighted {
        Some(t.foreground.opacity(0.09))
    } else if current {
        Some(t.foreground.opacity(0.06))
    } else {
        None
    };
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector.clone())
        .min_h(t.cz(28.0))
        .px(t.cz(8.0))
        .py(t.cz(4.0))
        .rounded(t.cz(4.0))
        .flex()
        .items_center()
        .gap(t.cz(8.0))
        .cursor_pointer()
        .when_some(fill, |row, fill| row.bg(fill))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(t.cz(2.0))
                .child(
                    div()
                        .font_family(UI_FONT_FAMILY)
                        .text_size(t.cz(text_size::BODY))
                        .text_color(t.foreground)
                        .truncate()
                        .child(title),
                )
                .when_some(subtitle, |texts, subtitle| {
                    texts.child(
                        div()
                            .font_family(UI_FONT_FAMILY)
                            .text_size(t.cz(text_size::SMALL))
                            .text_color(t.muted)
                            .line_clamp(3)
                            .child(subtitle),
                    )
                }),
        )
}

pub(crate) fn check(checked: bool, t: &SopranoTheme) -> impl IntoElement {
    div().w(t.cz(14.0)).flex_none().when(checked, |slot| {
        slot.child(icon(IconName::Check).size(13.0 * t.chat_zoom_factor()).color(t.foreground))
    })
}

#[allow(dead_code)]
fn _px(value: f32) -> Pixels {
    px(value)
}
