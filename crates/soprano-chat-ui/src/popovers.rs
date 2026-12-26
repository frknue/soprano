//! What floats over the composer (`ComposerMenus.swift`, `ComposerPopover.swift`,
//! `ContextMeterCardContent`): the model picker, the thinking and permission menus, the context
//! card, and the approval's "More" menu.

use gpui::{
    Anchor, AnyElement, App, Context, DismissEvent, Entity, FocusHandle, FontWeight, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Point, SharedString, Styled, Subscription, Window, anchored,
    deferred, div, point, prelude::*, px,
};
use gpui_component::input::{Enter, Escape, MoveDown, MoveLeft, MoveRight, MoveUp};
use soprano_chat::AgentChatConfigOption;
use soprano_ui::button::ButtonSize;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::menu::{ContextMenu, MenuItem};
use soprano_ui::{
    ActiveSopranoTheme, Button, IconName, InputEvent, InputState, Keycaps, SopranoTheme, icon, text_input,
};

use crate::composer::{ComposerEvent, ComposerView};
use crate::composer_logic::{
    ContextLevel, MODE_CATEGORY, MODEL_CATEGORY, ModelChoice, THINKING_CATEGORY, current_value_entry,
    model_provider, option_of, option_title, shown_model_choices,
};
use crate::composer_parts::agent_glyph;
use crate::keys;
use crate::widgets::text_size;
use crate::work_log::timeline_icon;

/// Space between a popover and the control that opened it.
const GAP: f32 = 6.0;
const MODEL_PICKER_WIDTH: f32 = 404.0;
const EFFORT_PANE_WIDTH: f32 = 192.0;
const EFFORT_PANE_NARROW_WIDTH: f32 = 140.0;
/// One height for every agent and model, so browsing never resizes the picker (T3 Code's 346).
const MODEL_PICKER_HEIGHT: f32 = 346.0;
const MODEL_PICKER_HEADER_HEIGHT: f32 = 40.0;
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

/// An open popover: its kind, the keyboard highlight and, for the model picker, its search.
pub struct Popover {
    pub kind: PopoverKind,
    pub(crate) highlighted: Option<usize>,
    pub(crate) search: Option<Entity<InputState>>,
    /// Another agent's profile id being browsed in the model picker's left rail (`None` = active agent).
    pub(crate) browsed_agent: Option<String>,
    /// The model picker's effort row the keyboard is on (`None` = the current level).
    effort_highlighted: Option<usize>,
    /// The card itself. In the model picker it has the keyboard while ↑/↓ move through the
    /// effort levels; the search field has it otherwise.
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
            search: None,
            browsed_agent: None,
            effort_highlighted: None,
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
                let placeholder = if composer.can_switch_agent() {
                    "Search models (all agents)..."
                } else {
                    "Search models..."
                };
                let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
                popover._subscription = Some(cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let query = this
                            .popover
                            .as_ref()
                            .and_then(|p| p.search.clone())
                            .map(|s| s.read(cx).value().to_string())
                            .unwrap_or_default();
                        let (shown, _) = model_choices(this, &query);
                        let highlighted = if query.trim().is_empty() {
                            shown.iter().position(|c| c.is_current_model).or(Some(0))
                        } else {
                            Some(0)
                        };
                        if let Some(popover) = this.popover.as_mut() {
                            popover.highlighted = highlighted.filter(|_| !shown.is_empty());
                            if let Some(index) = popover.highlighted {
                                popover.scroll.scroll_to_item(index);
                            }
                        }
                        cx.notify();
                    }
                }));
                search.update(cx, |search, cx| search.focus(window, cx));
                popover.search = Some(search);
                let (shown, _) = model_choices(composer, "");
                popover.highlighted = shown
                    .iter()
                    .position(|c| c.is_current_model)
                    .or_else(|| (!shown.is_empty()).then_some(0));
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

fn model_choices(composer: &ComposerView, query: &str) -> (Vec<ModelChoice>, usize) {
    let profile_id = composer.session.borrow().launch.profile_id.clone();
    let option = composer_option(composer, MODEL_CATEGORY);
    let browsed = composer.popover.as_ref().and_then(|p| p.browsed_agent.as_deref());
    shown_model_choices(
        &profile_id,
        &composer.agent_name,
        option.as_ref(),
        &composer.available_agents,
        browsed,
        query,
        composer.can_switch_agent(),
    )
}

#[derive(Clone)]
enum PickTarget {
    Option { kind: PopoverKind, value: String },
    Agent { profile_id: String },
    Model(ModelChoice),
}

/// The selectable rows of a list popover, in order.
fn targets(composer: &ComposerView, kind: PopoverKind, cx: &App) -> Vec<PickTarget> {
    match kind {
        PopoverKind::Agent => composer
            .available_agents
            .iter()
            .map(|agent| PickTarget::Agent { profile_id: agent.profile_id.clone() })
            .collect(),
        PopoverKind::Model => {
            let query = composer
                .popover
                .as_ref()
                .and_then(|p| p.search.as_ref())
                .map(|s| s.read(cx).value().to_string())
                .unwrap_or_default();
            model_choices(composer, &query).0.into_iter().map(PickTarget::Model).collect()
        }
        PopoverKind::Traits | PopoverKind::Permissions => {
            let Some(option) = composer_option(composer, category(kind)) else { return Vec::new() };
            option.values.into_iter().map(|v| PickTarget::Option { kind, value: v.value }).collect()
        }
        PopoverKind::Context => Vec::new(),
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
        let Some(kind) = self.popover.as_ref().map(|p| p.kind) else { return };
        let keystroke = &event.keystroke;
        if kind == PopoverKind::Model
            && keys::is_command(&keystroke.modifiers)
            && let Ok(digit) = keystroke.key.parse::<usize>()
            && (1..=9).contains(&digit)
        {
            cx.stop_propagation();
            if let Some(target) = targets(self, kind, cx).get(digit - 1).cloned() {
                self.apply_pick(target, window, cx);
            }
            return;
        }
        if self.popover_command(&keystroke.key, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Escape closes, ↑/↓ move the highlight, Return picks (compacts in the context card).
    /// Returns whether the key was the popover's. The model picker's search field sends these
    /// as its own actions, which reach here too.
    fn popover_command(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(kind) = self.popover.as_ref().map(|p| p.kind) else { return false };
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
        if kind == PopoverKind::Model {
            if self.effort_has_keyboard(window) {
                return self.effort_command(key, window, cx);
            }
            if key == "right" {
                return self.enter_effort_from_models(window, cx);
            }
        }
        let options = targets(self, kind, cx);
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

    /// Whether ↑/↓ and Return act on the model picker's effort levels.
    fn effort_has_keyboard(&self, window: &Window) -> bool {
        self.popover.as_ref().is_some_and(|p| p.kind == PopoverKind::Model && p.focus.is_focused(window))
            && composer_option(self, THINKING_CATEGORY).is_some_and(|effort| !effort.values.is_empty())
    }

    /// The effort row the keyboard is on.
    fn highlighted_effort(&self, effort: &AgentChatConfigOption) -> Option<usize> {
        self.popover
            .as_ref()
            .and_then(|p| p.effort_highlighted)
            .filter(|index| *index < effort.values.len())
            .or_else(|| effort.values.iter().position(|v| v.value == effort.current_value))
            .or((!effort.values.is_empty()).then_some(0))
    }

    /// A key while the effort levels have the keyboard: ← goes back to the models.
    fn effort_command(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(effort) = composer_option(self, THINKING_CATEGORY) else { return false };
        let Some(index) = self.highlighted_effort(&effort) else { return false };
        match key {
            "down" | "up" => {
                let next = if key == "down" {
                    (index + 1).min(effort.values.len() - 1)
                } else {
                    index.saturating_sub(1)
                };
                if let Some(popover) = self.popover.as_mut() {
                    popover.effort_highlighted = Some(next);
                }
                cx.notify();
            }
            "enter" => self.pick_effort(index, window, cx),
            "left" => self.focus_model_search(window, cx),
            _ => return false,
        }
        true
    }

    /// → at the end of the search text: on to the effort levels, picking the highlighted model
    /// first since the levels are the current model's. Another agent's model is not picked this
    /// way, as that switches the chat to the agent.
    fn enter_effort_from_models(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(popover) = self.popover.as_ref() else { return false };
        let caret_at_end = popover.search.as_ref().is_none_or(|search| {
            let search = search.read(cx);
            let end = search.value().len();
            search.selected_range() == (end..end)
        });
        if !caret_at_end {
            return false;
        }
        let highlighted =
            popover.highlighted.and_then(|h| targets(self, PopoverKind::Model, cx).into_iter().nth(h));
        match highlighted {
            Some(PickTarget::Model(choice)) if choice.is_current_agent && !choice.is_current_model => {
                self.apply_pick(PickTarget::Model(choice), window, cx);
            }
            _ => self.focus_effort_levels(window, cx),
        }
        true
    }

    /// Gives the keyboard to the current model's effort levels, or to the search field when it
    /// has none.
    fn focus_effort_levels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let has_levels = composer_option(self, THINKING_CATEGORY).is_some_and(|e| !e.values.is_empty());
        if !has_levels {
            self.focus_model_search(window, cx);
            return;
        }
        if let Some(popover) = self.popover.as_mut() {
            popover.effort_highlighted = None;
            popover.focus.focus(window, cx);
            self.popover_focus = window.focused(cx);
            cx.notify();
        }
    }

    fn focus_model_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(search) = self.popover.as_ref().and_then(|p| p.search.clone()) {
            search.update(cx, |search, cx| search.focus(window, cx));
            self.popover_focus = window.focused(cx);
            cx.notify();
        }
    }

    /// Sets effort level `index`. The picker stays open, so the model can still change.
    fn pick_effort(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(effort) = composer_option(self, THINKING_CATEGORY) else { return };
        let Some(value) = effort.values.get(index) else { return };
        self.session.borrow_mut().set_config_option(&effort.id, &value.value);
        self.focus_effort_levels(window, cx);
        if let Some(popover) = self.popover.as_mut() {
            popover.effort_highlighted = Some(index);
        }
    }

    /// After a model pick switched the chat to another agent: the open picker shows that agent's
    /// models, and the keyboard goes to its effort levels.
    pub(crate) fn show_current_agent_in_model_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let profile_id = self.session.borrow().launch.profile_id.clone();
        self.browse_model_agent(profile_id, window, cx);
        self.focus_effort_levels(window, cx);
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
            PickTarget::Model(choice) => {
                // The picker stays open for the model's effort level.
                if choice.is_current_agent {
                    self.session.borrow_mut().set_config_option(&choice.option_id, &choice.value.value);
                    self.focus_effort_levels(window, cx);
                } else if self.can_switch_agent() {
                    // `set_agent_name` moves the picker to the new agent once the chat switched.
                    cx.emit(ComposerEvent::SwitchAgent {
                        profile_id: choice.profile_id,
                        model: Some((choice.option_id, choice.value.value)),
                    });
                }
            }
        }
    }

    fn browse_model_agent(&mut self, profile_id: String, window: &mut Window, cx: &mut Context<Self>) {
        // The click on the rail took the keyboard from the search field.
        self.focus_model_search(window, cx);
        let current = self.session.borrow().launch.profile_id.clone();
        if let Some(popover) = self.popover.as_mut() {
            popover.browsed_agent = (profile_id != current).then_some(profile_id);
            let query = popover.search.as_ref().map(|s| s.read(cx).value().to_string()).unwrap_or_default();
            let (shown, _) = model_choices(self, &query);
            let highlighted =
                shown.iter().position(|c| c.is_current_model).or_else(|| (!shown.is_empty()).then_some(0));
            if let Some(popover) = self.popover.as_mut() {
                popover.highlighted = highlighted;
                if let Some(index) = highlighted {
                    popover.scroll.scroll_to_item(index);
                }
            }
            cx.notify();
        }
    }

    pub(crate) fn render_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
            PopoverKind::Model => self.render_model_picker(window, cx),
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
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                if this.popover_command("left", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                if this.popover_command("right", window, cx) {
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

    /// The model picker: a 44 px agent rail, the searchable model list (with each harness's
    /// logo, current model checked, ⌘1–9 jumps and Return to pick), and the current model's
    /// effort levels in a column that is always there, as in T3 Code: browsing another agent
    /// keeps it, and a pick on either side leaves the picker open.
    fn render_model_picker(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.soprano_theme().clone();
        let zoom = t.chat_zoom_factor();
        let popover = self.popover.as_ref().expect("popover");
        let search = popover.search.clone().expect("model search");
        let highlighted = popover.highlighted;
        let scroll = popover.scroll.clone();
        let browsed_agent = popover.browsed_agent.clone();
        let query = search.read(cx).value().to_string();
        let (shown, hidden) = model_choices(self, &query);
        let profile_id = self.session.borrow().launch.profile_id.clone();
        let can_switch = self.can_switch_agent();
        let active_rail = browsed_agent.as_deref().unwrap_or(&profile_id).to_owned();
        let effort_option = composer_option(self, THINKING_CATEGORY).filter(|e| !e.values.is_empty());
        let effort_has_keyboard = self.effort_has_keyboard(window);
        let effort_highlighted = effort_option
            .as_ref()
            .filter(|_| effort_has_keyboard)
            .and_then(|effort| self.highlighted_effort(effort));
        let current_model_name = composer_option(self, MODEL_CATEGORY).map(|model| {
            current_value_entry(&model).map(|v| v.name.clone()).unwrap_or_else(|| model.current_value.clone())
        });
        let viewport_w = f32::from(window.viewport_size().width) / t.chat_zoom();
        let max_width = if viewport_w > 0.0 { (viewport_w - 16.0).max(280.0) } else { f32::INFINITY };
        let viewport_h = f32::from(window.viewport_size().height) / t.chat_zoom();
        let max_height = if viewport_h > 0.0 { (viewport_h - 16.0).max(120.0) } else { f32::INFINITY };
        let picker_height = MODEL_PICKER_HEIGHT.min(max_height);
        let picker_width = (MODEL_PICKER_WIDTH + EFFORT_PANE_WIDTH).min(max_width);
        let effort_width = if picker_width < 480.0 { EFFORT_PANE_NARROW_WIDTH } else { EFFORT_PANE_WIDTH };
        let rows: Vec<AnyElement> = shown
            .iter()
            .enumerate()
            .map(|(index, choice)| {
                let current = choice.is_current_model;
                let is_highlighted = highlighted == Some(index);
                let kbd = (index < 9).then(|| keys::command_digit(index + 1));
                let picked = choice.clone();
                let show_agent_badge = !choice.is_current_agent;
                let provider = model_provider(&choice.value).map(str::to_owned);
                let secondary = if show_agent_badge { Some(choice.agent_name.clone()) } else { provider };
                let fill = if is_highlighted && !effort_has_keyboard {
                    Some(t.foreground.opacity(0.09))
                } else if current || is_highlighted {
                    Some(t.foreground.opacity(0.06))
                } else {
                    None
                };
                let id = SharedString::from(format!("composer-model-{index}"));
                let selector = id.to_string();
                let glyph_color = if current || is_highlighted { t.foreground } else { t.muted };
                div()
                    .id(id)
                    .debug_selector(move || selector.clone())
                    .flex_none()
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
                        this.apply_pick(PickTarget::Model(picked.clone()), window, cx)
                    }))
                    .child(agent_glyph(&choice.profile_id, 14.0, glyph_color, &t))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(t.cz(6.0))
                            .child(
                                div()
                                    .min_w_0()
                                    .font_family(UI_FONT_FAMILY)
                                    .text_size(t.cz(text_size::BODY))
                                    .text_color(t.foreground)
                                    .truncate()
                                    .child(choice.value.name.clone()),
                            )
                            .when(current, |title| {
                                title.child(icon(IconName::Check).size(13.0 * zoom).color(t.muted))
                            }),
                    )
                    .when_some(secondary, |row, label| {
                        row.child(
                            div()
                                .flex_none()
                                .font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(10.0))
                                .text_color(t.muted)
                                .child(label),
                        )
                    })
                    .when_some(kbd, |row, kbd| row.child(Keycaps::new([kbd]).small().scale(zoom)))
                    .into_any_element()
            })
            .collect();
        let empty = shown.is_empty();
        let rail_items: Vec<AnyElement> = if self.available_agents.len() > 1 {
            self.available_agents
                .iter()
                .map(|agent| {
                    let selected = agent.profile_id == active_rail;
                    let is_current = agent.profile_id == profile_id;
                    let clickable = is_current || can_switch;
                    let tip = if clickable {
                        agent.name.clone()
                    } else {
                        format!("{}: finish or stop the current turn to switch", agent.name)
                    };
                    let agent_id = agent.profile_id.clone();
                    let selector = format!("composer-model-rail-{}", agent.profile_id);
                    div()
                        .id(SharedString::from(selector.clone()))
                        .debug_selector(move || selector.clone())
                        .relative()
                        .flex_none()
                        .size(t.cz(36.0))
                        .rounded(t.cz(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .tooltip(soprano_ui::tooltip(tip))
                        .when(selected, |slot| slot.bg(t.foreground.opacity(0.08)))
                        .when(!selected && clickable, |slot| slot.cursor_pointer().hover(|s| s.bg(t.hover)))
                        .when(selected && clickable, |slot| slot.cursor_pointer())
                        .when(!clickable, |slot| slot.opacity(0.4))
                        .when(clickable, |slot| {
                            slot.on_click(cx.listener(move |this, _, window, cx| {
                                this.browse_model_agent(agent_id.clone(), window, cx);
                            }))
                        })
                        .child(agent_glyph(
                            &agent.profile_id,
                            18.0,
                            if selected { t.foreground } else { t.muted },
                            &t,
                        ))
                        .when(selected, |slot| {
                            slot.child(
                                div()
                                    .absolute()
                                    .right(t.cz(-4.0))
                                    .top(t.cz(8.0))
                                    .w(t.cz(3.0))
                                    .h(t.cz(20.0))
                                    .rounded(t.cz(1.5))
                                    .bg(t.accent),
                            )
                        })
                        .into_any_element()
                })
                .collect()
        } else {
            vec![
                div()
                    .relative()
                    .size(t.cz(36.0))
                    .rounded(t.cz(6.0))
                    .bg(t.foreground.opacity(0.08))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(agent_glyph(&profile_id, 20.0, t.foreground, &t))
                    .child(
                        div()
                            .absolute()
                            .right(t.cz(-4.0))
                            .top(t.cz(8.0))
                            .w(t.cz(3.0))
                            .h(t.cz(20.0))
                            .rounded(t.cz(1.5))
                            .bg(t.accent),
                    )
                    .into_any_element(),
            ]
        };
        let switch_browsed = browsed_agent
            .as_ref()
            .filter(|_| empty && query.trim().is_empty() && can_switch)
            .and_then(|id| self.available_agents.iter().find(|a| &a.profile_id == id))
            .map(|agent| (agent.profile_id.clone(), agent.name.clone()));
        let effort_column = {
            let header_title = effort_option
                .as_ref()
                .map(|effort| effort.name.clone())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| "Effort".to_owned());
            let no_levels = effort_option.is_none();
            let effort_rows: Vec<AnyElement> = effort_option
                .iter()
                .flat_map(|effort| effort.values.iter().map(|value| (value, &effort.current_value)))
                .enumerate()
                .map(|(index, (value, current_value))| {
                    let current = value.value == *current_value;
                    let id = SharedString::from(format!("composer-effort-{index}"));
                    let selector = id.to_string();
                    let fill = if effort_highlighted == Some(index) {
                        Some(t.foreground.opacity(0.09))
                    } else {
                        current.then(|| t.foreground.opacity(0.06))
                    };
                    let hover_fill = t.foreground.opacity(0.09);
                    div()
                        .id(id)
                        .debug_selector(move || selector.clone())
                        .flex_none()
                        .min_h(t.cz(28.0))
                        .px(t.cz(8.0))
                        .py(t.cz(4.0))
                        .rounded(t.cz(4.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(6.0))
                        .cursor_pointer()
                        .when_some(fill, |row, fill| row.bg(fill))
                        .hover(move |row| row.bg(hover_fill))
                        .when_some(value.detail.clone(), |row, tip| row.tooltip(soprano_ui::tooltip(tip)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick_effort(index, window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(text_size::BODY))
                                .text_color(t.foreground)
                                .truncate()
                                .child(option_title(&value.name)),
                        )
                        .child(check(current, &t))
                        .into_any_element()
                })
                .collect();
            div()
                .id("composer-effort-pane")
                .debug_selector(|| "composer-effort-pane".into())
                .w(t.cz(effort_width))
                .flex_none()
                .border_l_1()
                .border_color(t.border.opacity(0.7))
                .bg(t.raised.opacity(0.4))
                .pb(t.cz(4.0))
                .flex()
                .flex_col()
                .child(
                    div()
                        .h(t.cz(MODEL_PICKER_HEADER_HEIGHT))
                        .flex_none()
                        .px(t.cz(12.0))
                        .flex()
                        .items_center()
                        .gap(t.cz(8.0))
                        .border_b_1()
                        .border_color(t.border.opacity(0.7))
                        .child(
                            div()
                                .flex_none()
                                .font_family(UI_FONT_FAMILY)
                                .text_size(t.cz(text_size::SMALL))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.muted)
                                .child(header_title),
                        )
                        .when_some(current_model_name.clone(), |header, model_name| {
                            header.child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_right()
                                    .truncate()
                                    .font_family(UI_FONT_FAMILY)
                                    .text_size(t.cz(text_size::SMALL))
                                    .text_color(t.muted.opacity(0.8))
                                    .child(model_name),
                            )
                        }),
                )
                .child(
                    div()
                        .id("composer-effort-list")
                        .debug_selector(|| "composer-effort-list".into())
                        .mt(t.cz(4.0))
                        .px(t.cz(8.0))
                        .pt(t.cz(2.0))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(t.cz(2.0))
                        .children(effort_rows)
                        .when(no_levels, |list| {
                            list.child(
                                div()
                                    .min_h(t.cz(28.0))
                                    .px(t.cz(8.0))
                                    .flex()
                                    .items_center()
                                    .font_family(UI_FONT_FAMILY)
                                    .text_size(t.cz(text_size::BODY))
                                    .text_color(t.muted)
                                    .child("No effort levels"),
                            )
                        }),
                )
        };
        div()
            .debug_selector(|| "composer-model-picker".into())
            .w(t.cz(picker_width))
            .h(t.cz(picker_height))
            .flex()
            .child(
                div()
                    .id("composer-model-rail")
                    .w(t.cz(44.0))
                    .h_full()
                    .flex_none()
                    .overflow_y_scroll()
                    .bg(t.raised.opacity(0.3))
                    .p(t.cz(4.0))
                    .flex()
                    .flex_col()
                    .gap(t.cz(4.0))
                    .children(rail_items),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .border_l_1()
                    .border_color(t.border.opacity(0.7))
                    .bg(t.raised.opacity(0.4))
                    .pb(t.cz(4.0))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .h(t.cz(MODEL_PICKER_HEADER_HEIGHT))
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(t.cz(6.0))
                            .px(t.cz(8.0))
                            .border_b_1()
                            .border_color(t.border.opacity(0.7))
                            .child(icon(IconName::Search).size(13.0 * zoom).color(t.muted))
                            .child(div().debug_selector(|| "composer-model-search".into()).flex_1().child(
                                text_input(&search).small().scale(zoom).text_size(t.cz(text_size::SMALL)),
                            )),
                    )
                    .when(empty, |column| {
                        column.child(
                            div()
                                .min_h(t.cz(56.0))
                                .px(t.cz(12.0))
                                .py(t.cz(10.0))
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(t.cz(8.0))
                                .child(
                                    div()
                                        .font_family(UI_FONT_FAMILY)
                                        .text_size(t.cz(text_size::BODY))
                                        .text_color(t.muted)
                                        .child(if switch_browsed.is_some() {
                                            "Models not loaded yet"
                                        } else {
                                            "No models found"
                                        }),
                                )
                                .when_some(switch_browsed, |box_, (switch_id, switch_name)| {
                                    box_.child(
                                        Button::new(
                                            "composer-model-switch-agent",
                                            format!("Switch to {switch_name}"),
                                        )
                                        .size(ButtonSize::Sm)
                                        .scale(zoom)
                                        .on_click(cx.listener(
                                            move |this, _, window, cx| {
                                                this.apply_pick(
                                                    PickTarget::Agent { profile_id: switch_id.clone() },
                                                    window,
                                                    cx,
                                                );
                                            },
                                        )),
                                    )
                                }),
                        )
                    })
                    .when(!empty, |column| {
                        column.child(
                            div()
                                .id("composer-model-list")
                                .mt(t.cz(4.0))
                                .px(t.cz(8.0))
                                .pt(t.cz(2.0))
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .track_scroll(&scroll)
                                .flex()
                                .flex_col()
                                .gap(t.cz(2.0))
                                .children(rows)
                                .when(hidden > 0, |list| {
                                    list.child(
                                        div().min_h(t.cz(28.0)).px(t.cz(8.0)).flex().items_center().child(
                                            div()
                                                .font_family(UI_FONT_FAMILY)
                                                .text_size(t.cz(text_size::BODY))
                                                .text_color(t.muted.opacity(0.6))
                                                .child(format!("{hidden} more — type to search")),
                                        ),
                                    )
                                }),
                        )
                    }),
            )
            .child(effort_column)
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

fn check(checked: bool, t: &SopranoTheme) -> impl IntoElement {
    div().w(t.cz(14.0)).flex_none().when(checked, |slot| {
        slot.child(icon(IconName::Check).size(13.0 * t.chat_zoom_factor()).color(t.foreground))
    })
}

#[allow(dead_code)]
fn _px(value: f32) -> Pixels {
    px(value)
}
