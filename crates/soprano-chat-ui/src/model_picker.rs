//! The model picker of the chat composer and the Agent Dashboard: an agent rail, the searchable
//! models and the current model's effort levels. It shows what its owner's [`ModelPickerContext`]
//! says and reports picks as [`ModelPickerEvent`]s; the owner places it over its chip.

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, Styled, Subscription, Window, div,
    prelude::*,
};
use gpui_component::input::{Enter, Escape, MoveDown, MoveLeft, MoveRight, MoveUp};
use soprano_chat::AgentChatConfigOption;
use soprano_ui::button::ButtonSize;
use soprano_ui::fonts::UI_FONT_FAMILY;
use soprano_ui::{ActiveSopranoTheme, Button, IconName, InputEvent, InputState, Keycaps, icon, text_input};

use crate::composer_logic::{
    AvailableChatAgent, MODEL_CATEGORY, ModelChoice, THINKING_CATEGORY, current_value_entry, model_provider,
    option_of, option_title, shown_model_choices,
};
use crate::composer_parts::agent_glyph;
use crate::keys;
use crate::popovers::check;
use crate::widgets::text_size;

const MODEL_PICKER_WIDTH: f32 = 404.0;
const EFFORT_PANE_WIDTH: f32 = 192.0;
const EFFORT_PANE_NARROW_WIDTH: f32 = 140.0;
/// One height for every agent and model, so browsing never resizes the picker (T3 Code's 346).
const MODEL_PICKER_HEIGHT: f32 = 346.0;
const MODEL_PICKER_HEADER_HEIGHT: f32 = 40.0;

/// What the picker shows, as its owner knows it now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelPickerContext {
    /// The current agent.
    pub profile_id: String,
    pub agent_name: String,
    /// The settings the current agent offers, its model and effort level among them.
    pub options: Vec<AgentChatConfigOption>,
    /// The agents in the rail, the current one included.
    pub agents: Vec<AvailableChatAgent>,
    /// Whether another agent can be picked now.
    pub can_switch: bool,
    /// The current agent has not said yet what it offers.
    pub loading: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModelPickerEvent {
    /// A model of the current agent ([`ModelChoice::is_current_agent`]) or of another one, which
    /// the owner switches to.
    PickModel(ModelChoice),
    /// Another level of the current model, as the setting's id and value.
    PickEffort { id: String, value: String },
    /// Another agent, on whatever model it starts with.
    SwitchAgent(String),
    /// Escape.
    Dismiss,
}

pub struct ModelPicker {
    context: ModelPickerContext,
    /// Whether it is drawn at the chat zoom.
    chat_zoomed: bool,
    search: Entity<InputState>,
    /// The highlighted row of the model list.
    highlighted: Option<usize>,
    /// Another agent's profile id being browsed in the rail (`None` = the current agent).
    browsed_agent: Option<String>,
    /// The effort row the keyboard is on (`None` = the current level).
    effort_highlighted: Option<usize>,
    /// The card itself: it has the keyboard while ↑/↓ move through the effort levels; the
    /// search field has it otherwise.
    focus: FocusHandle,
    /// The model list's scroll position (the highlight stays in view).
    scroll: gpui::ScrollHandle,
    _search: Subscription,
}

impl EventEmitter<ModelPickerEvent> for ModelPicker {}

impl Focusable for ModelPicker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ModelPicker {
    /// A picker on the current model, with the keyboard in its search field.
    pub fn new(
        context: ModelPickerContext,
        chat_zoomed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let placeholder =
            if context.can_switch { "Search models (all agents)..." } else { "Search models..." };
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe(&search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let query = this.query(cx);
                let (shown, _) = this.choices(&query);
                let highlighted = if query.trim().is_empty() {
                    shown.iter().position(|c| c.is_current_model).or(Some(0))
                } else {
                    Some(0)
                };
                this.highlighted = highlighted.filter(|_| !shown.is_empty());
                if let Some(index) = this.highlighted {
                    this.scroll.scroll_to_item(index);
                }
                cx.notify();
            }
        });
        search.update(cx, |search, cx| search.focus(window, cx));
        let mut picker = Self {
            context,
            chat_zoomed,
            search,
            highlighted: None,
            browsed_agent: None,
            effort_highlighted: None,
            focus: cx.focus_handle(),
            scroll: gpui::ScrollHandle::new(),
            _search: subscription,
        };
        picker.highlight_current_model("");
        picker
    }

    pub fn search_input(&self) -> &Entity<InputState> {
        &self.search
    }

    /// Takes over what the owner knows now; call it before the picker is drawn.
    pub fn set_context(&mut self, context: ModelPickerContext) {
        if self.context == context {
            return;
        }
        let models_changed =
            self.context.profile_id != context.profile_id || self.context.loading != context.loading;
        self.context = context;
        if !self.context.can_switch {
            self.browsed_agent = None;
        }
        if models_changed && self.browsed_agent.is_none() {
            self.highlighted = None;
        }
    }

    /// The owner switched to another agent: shows its models, with the keyboard on its effort
    /// levels.
    pub fn show_current_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browse(self.context.profile_id.clone(), window, cx);
        self.focus_effort_levels(window, cx);
    }

    /// Gives the keyboard to the current model's effort levels, or to the search field when it
    /// has none.
    pub fn focus_effort_levels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.effort().is_none() {
            self.focus_search(window, cx);
            return;
        }
        self.effort_highlighted = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Whether the keyboard is in the picker: its search field or its effort levels.
    pub fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx) || self.search.focus_handle(cx).is_focused(window)
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.focus(window, cx));
        cx.notify();
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().to_string()
    }

    fn effort(&self) -> Option<&AgentChatConfigOption> {
        option_of(&self.context.options, THINKING_CATEGORY)
    }

    /// The rows for `query`, and how many more there are.
    fn choices(&self, query: &str) -> (Vec<ModelChoice>, usize) {
        shown_model_choices(
            &self.context.profile_id,
            &self.context.agent_name,
            option_of(&self.context.options, MODEL_CATEGORY),
            &self.context.agents,
            self.browsed_agent.as_deref(),
            query,
            self.context.can_switch,
        )
    }

    fn highlight_current_model(&mut self, query: &str) {
        let (shown, _) = self.choices(query);
        self.highlighted =
            shown.iter().position(|c| c.is_current_model).or_else(|| (!shown.is_empty()).then_some(0));
        if let Some(index) = self.highlighted {
            self.scroll.scroll_to_item(index);
        }
    }

    /// The pointer entered list row `index`: it takes the keyboard highlight, without scrolling.
    fn highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.highlighted != Some(index) {
            self.highlighted = Some(index);
            cx.notify();
        }
    }

    /// Lists the models of `profile_id`.
    fn browse(&mut self, profile_id: String, window: &mut Window, cx: &mut Context<Self>) {
        // The click on the rail took the keyboard from the search field.
        self.focus_search(window, cx);
        self.browsed_agent = (profile_id != self.context.profile_id).then_some(profile_id);
        self.highlight_current_model(&self.query(cx));
        cx.notify();
    }

    /// Picks a model. The picker stays open for its effort level; after a pick of another agent's
    /// model the owner calls [`Self::show_current_agent`].
    fn pick_model(&mut self, choice: ModelChoice, window: &mut Window, cx: &mut Context<Self>) {
        let is_current_agent = choice.is_current_agent;
        cx.emit(ModelPickerEvent::PickModel(choice));
        if is_current_agent {
            self.focus_effort_levels(window, cx);
        }
    }

    /// Sets effort level `index`. The picker stays open, so the model can still change.
    fn pick_effort(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(effort) = self.effort() else { return };
        let Some(value) = effort.values.get(index) else { return };
        let event = ModelPickerEvent::PickEffort { id: effort.id.clone(), value: value.value.clone() };
        cx.emit(event);
        self.focus_effort_levels(window, cx);
        self.effort_highlighted = Some(index);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keys::is_command(&keystroke.modifiers)
            && let Ok(digit) = keystroke.key.parse::<usize>()
            && (1..=9).contains(&digit)
        {
            cx.stop_propagation();
            if let Some(choice) = self.choices(&self.query(cx)).0.into_iter().nth(digit - 1) {
                self.pick_model(choice, window, cx);
            }
            return;
        }
        if self.command(&keystroke.key, window, cx) {
            cx.stop_propagation();
        }
    }

    /// Escape closes, ↑/↓ move the highlight, Return picks, → goes on to the effort levels and ←
    /// back. Returns whether the key was the picker's. The search field sends these as its own
    /// actions, which reach here too.
    fn command(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if key == "escape" {
            cx.emit(ModelPickerEvent::Dismiss);
            return true;
        }
        if self.effort_has_keyboard(window) {
            return self.effort_command(key, window, cx);
        }
        if key == "right" {
            return self.enter_effort_from_models(window, cx);
        }
        let choices = self.choices(&self.query(cx)).0;
        match key {
            "down" | "up" => {
                if !choices.is_empty() {
                    let delta: isize = if key == "down" { 1 } else { -1 };
                    let current = self
                        .highlighted
                        .map_or(if delta > 0 { -1 } else { choices.len() as isize }, |h| h as isize);
                    let index = (current + delta).clamp(0, choices.len() as isize - 1) as usize;
                    self.highlighted = Some(index);
                    self.scroll.scroll_to_item(index);
                    cx.notify();
                }
                true
            }
            "enter" => {
                if let Some(choice) = self.highlighted.and_then(|h| choices.into_iter().nth(h)) {
                    self.pick_model(choice, window, cx);
                }
                true
            }
            _ => false,
        }
    }

    /// Whether ↑/↓ and Return act on the effort levels.
    fn effort_has_keyboard(&self, window: &Window) -> bool {
        self.focus.is_focused(window) && self.effort().is_some()
    }

    /// The effort row the keyboard is on.
    fn highlighted_effort(&self) -> Option<usize> {
        let effort = self.effort()?;
        self.effort_highlighted
            .filter(|index| *index < effort.values.len())
            .or_else(|| effort.values.iter().position(|v| v.value == effort.current_value))
            .or((!effort.values.is_empty()).then_some(0))
    }

    /// A key while the effort levels have the keyboard: ← goes back to the models.
    fn effort_command(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.highlighted_effort() else { return false };
        let last = self.effort().map_or(0, |effort| effort.values.len().saturating_sub(1));
        match key {
            "down" | "up" => {
                let next = if key == "down" { (index + 1).min(last) } else { index.saturating_sub(1) };
                self.effort_highlighted = Some(next);
                cx.notify();
            }
            "enter" => self.pick_effort(index, window, cx),
            "left" => self.focus_search(window, cx),
            _ => return false,
        }
        true
    }

    /// → at the end of the search text: on to the effort levels, picking the highlighted model
    /// first since the levels are the current model's. Another agent's model is not picked this
    /// way, as that switches to the agent.
    fn enter_effort_from_models(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let caret_at_end = {
            let search = self.search.read(cx);
            let end = search.value().len();
            search.selected_range() == (end..end)
        };
        if !caret_at_end {
            return false;
        }
        let highlighted = self.highlighted.and_then(|h| self.choices(&self.query(cx)).0.into_iter().nth(h));
        match highlighted {
            Some(choice) if choice.is_current_agent && !choice.is_current_model => {
                self.pick_model(choice, window, cx);
            }
            _ => self.focus_effort_levels(window, cx),
        }
        true
    }

    /// The card: a 44 px agent rail, the searchable model list (with each agent's logo, current
    /// model checked, ⌘1–9 jumps and Return to pick), and the current model's effort levels in a
    /// column that is always there, as in T3 Code: browsing another agent keeps it, and a pick on
    /// either side leaves the picker open.
    fn render_card(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.soprano_theme();
        let t = if self.chat_zoomed { theme.clone() } else { theme.without_chat_zoom() };
        let zoom = t.chat_zoom_factor();
        let query = self.query(cx);
        // An agent that has just listed its models has none highlighted yet.
        if self.highlighted.is_none() {
            self.highlight_current_model(&query);
        }
        let search = self.search.clone();
        let highlighted = self.highlighted;
        let scroll = self.scroll.clone();
        let browsed_agent = self.browsed_agent.clone();
        let loading = self.context.loading;
        let (shown, hidden) = self.choices(&query);
        let profile_id = self.context.profile_id.clone();
        let can_switch = self.context.can_switch;
        let active_rail = browsed_agent.as_deref().unwrap_or(&profile_id).to_owned();
        let effort_option = self.effort().cloned();
        let effort_has_keyboard = self.effort_has_keyboard(window);
        let effort_highlighted = if effort_has_keyboard { self.highlighted_effort() } else { None };
        let current_model_name = option_of(&self.context.options, MODEL_CATEGORY).map(|model| {
            current_value_entry(model).map(|v| v.name.clone()).unwrap_or_else(|| model.current_value.clone())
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
                            this.highlight(index, cx);
                        }
                    }))
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.pick_model(picked.clone(), window, cx)),
                    )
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
        let rail_items: Vec<AnyElement> = if self.context.agents.len() > 1 {
            self.context
                .agents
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
                                this.browse(agent_id.clone(), window, cx);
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
            .and_then(|id| self.context.agents.iter().find(|a| &a.profile_id == id))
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
                                    .child(if loading {
                                        "Loading effort levels…"
                                    } else {
                                        "No effort levels"
                                    }),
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
                                        } else if loading {
                                            "Loading models…"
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
                                            move |_, _, _, cx| {
                                                cx.emit(ModelPickerEvent::SwitchAgent(switch_id.clone()));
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
}

impl Render for ModelPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let card = self.render_card(window, cx);
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.command("escape", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.command("up", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.command("down", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                if this.command("left", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                if this.command("right", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if this.command("enter", window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(card)
    }
}
