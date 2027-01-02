//! The unified Inbox Sidebar for Soprano's Unfolding Thread layout:
//! - Brand row with session switcher, New Thread (`✎`), and sidebar toggle
//! - Inline search filter across threads and standalone terminals (keeps keyboard focus while
//!   typing, `Esc` clears search and returns focus to the active pane)
//! - Attention-grouped agent cards (`Needs you` / `Working` / `Ready` / `Stopped`) with one card
//!   per agent, `⌃1–9` jump caps matched 1-to-1 to `agent_target(n)`, clickable subagent badges,
//!   and a clickable `>_` terminal pill on the room's first card that unfolds terminals directly
//!   and reports running / `✓` / `✗` outcomes
//! - Conditional `Terminals N ⌄` section shown only when standalone rooms (or stopped-agent rooms
//!   with active commands) exist, with accurate room icons and right-click menus
//! - Footer with Workspace Overview, Statistics, and Settings

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, Focusable as _, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Pixels, Point, Render,
    ScrollHandle, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity, Window,
    div, img, prelude::FluentBuilder, px,
};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::scroll::ScrollbarMode;
use soprano_agents::SubagentSnapshot;
use soprano_agents::dashboard::{AgentDashboardSection, AgentDashboardSnapshot, DashboardEntryStatus};
use soprano_model::{
    AgentDashboardEntry, CommandOutcome, RoomTerminalInfo, SettledThread, StandaloneRoomKind,
    StandaloneTerminalRoom, WorkspaceSession,
};
use soprano_types::{AgentStatus, TerminalTarget};
use soprano_ui::button::IconButtonSize;
use soprano_ui::fonts::MONO_FONT_FAMILY;
use soprano_ui::keycaps::{KeyPlatform, chord_cap};
use soprano_ui::live_time::TickCadence;
use soprano_ui::status::{StatusClock, StatusPill, StatusPillSpec, relative_time};
use soprano_ui::tooltip::tooltip;
use soprano_ui::{
    ActiveSopranoTheme, ContextMenu, Icon, IconButton, IconName, Keycaps, MenuItem, Monogram, ScrollList,
    SidebarRow, SopranoTheme, icon,
};

use crate::services::Services;
use crate::shell::{CloseTarget, Command, Page, Shell, dispatch};
use crate::window_chrome;
use crate::workspace::WorkspaceHandle;

const BRAND_HEIGHT: f32 = 46.0;
const BRAND_INSET: f32 = 14.0;
/// Shared outer horizontal inset for the search field, scroll list, and footer so every surface
/// in the sidebar shares one outer edge (`8 px`).
const SIDEBAR_INSET: f32 = 8.0;
/// Shared inner horizontal inset for section headers, agent cards, slim rows, and footer entries
/// so every icon and label shares one clean vertical rail (`8 + 10 = 18 px`).
const ROW_INSET: f32 = 10.0;

enum SectionLeading {
    Dot(Hsla),
    Ring(Hsla),
    Icon(IconName, Hsla),
}

struct SectionHeaderConfig {
    id: ElementId,
    title: &'static str,
    count: usize,
    folded: bool,
    leading: SectionLeading,
    emphasize: bool,
    badge_accent: Option<Hsla>,
    end_slot: Option<AnyElement>,
}

fn with_shortcut(label: &str, shell: &Shell, binding_ids: &[&str]) -> String {
    let caps = shell.shortcut(binding_ids);
    if caps.is_empty() { label.to_owned() } else { format!("{label} ({})", caps.join(" ")) }
}

pub struct InboxSidebar {
    this: WeakEntity<Self>,
    workspace: WorkspaceHandle,
    shell: Entity<Shell>,
    services: Services,
    scroll: ScrollHandle,
    search_input: Entity<InputState>,
    query: String,
    folded_sections: HashSet<AgentDashboardSection>,
    settled_folded: bool,
    terminals_folded: bool,
    /// Exact ordered 1..=9 jump targets currently displayed in the inbox, so `⌃1–⌃9` always
    /// selects the exact agent whose badge is shown on screen.
    jump_targets: Vec<TerminalTarget>,
    watched: Vec<String>,
    _branch_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl InboxSidebar {
    pub fn new(
        workspace: WorkspaceHandle,
        shell: Entity<Shell>,
        services: Services,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("Search threads…"));
        let mut subscriptions = vec![
            cx.observe(&workspace.model, |_, _, cx| cx.notify()),
            cx.observe(&shell, |_, _, cx| cx.notify()),
            cx.observe(&services.sessions, |_, _, cx| cx.notify()),
            cx.observe(&services.subagents, |_, _, cx| cx.notify()),
            cx.observe_global::<SopranoTheme>(|_, cx| cx.notify()),
        ];
        subscriptions.push(cx.subscribe(&search_input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let next = input.read(cx).value().to_string();
                if this.query != next {
                    this.query = next;
                    cx.notify();
                }
            }
        }));
        let (changed, branch_changes) = async_channel::unbounded::<()>();
        services.branches.set_on_change(move || {
            let _ = changed.try_send(());
        });
        let branch_task = cx.spawn(async move |this, cx| {
            while branch_changes.recv().await.is_ok() {
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let mut folded_sections = HashSet::new();
        folded_sections.insert(AgentDashboardSection::Stopped);
        Self {
            this: cx.weak_entity(),
            workspace,
            shell,
            services,
            scroll: ScrollHandle::new(),
            search_input,
            query: String::new(),
            folded_sections,
            settled_folded: true,
            terminals_folded: false,
            jump_targets: Vec::new(),
            watched: Vec::new(),
            _branch_task: branch_task,
            _subscriptions: subscriptions,
        }
    }

    /// True while the inbox's search field holds keyboard focus (so workspace updates and app
    /// shortcuts do not steal keystrokes while the user is filtering threads).
    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.search_input.focus_handle(cx).contains_focused(window, cx)
    }

    /// The exact agent target shown with `⌃<number>` (1-based) in the inbox right now.
    pub fn agent_target(&self, number: usize) -> Option<TerminalTarget> {
        number.checked_sub(1).and_then(|idx| self.jump_targets.get(idx).cloned())
    }

    fn toggle_section(&mut self, section: AgentDashboardSection, cx: &mut Context<Self>) {
        if !self.folded_sections.remove(&section) {
            self.folded_sections.insert(section);
        }
        cx.notify();
    }

    fn session_menu(&self, cx: &App) -> Vec<MenuItem> {
        let ws = self.workspace.read(cx);
        let mut items: Vec<MenuItem> = ws
            .ordered_sessions()
            .into_iter()
            .map(|session| {
                let workspace = self.workspace.clone();
                let id = session.id.clone();
                MenuItem::new(session.name.clone())
                    .checked(session.id == ws.active_session_id())
                    .on_select(move |_, cx| workspace.update(cx, |ws| ws.activate_session(&id)))
            })
            .collect();
        items.push(MenuItem::separator());
        for (title, command) in [
            ("New Session…", Command::NewSession),
            ("Rename Session…", Command::RenameSession),
            ("Close Session…", Command::CloseSession),
        ] {
            items.push(self.command_item(title, command));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::header("Saved Workspaces"));
        let saved = self.services.sessions.read(cx).sessions();
        if saved.is_empty() {
            items.push(MenuItem::new("No Saved Workspaces").disabled(true));
        }
        for session in saved {
            let sessions = self.services.sessions.clone();
            let id = session.id.clone();
            items.push(MenuItem::submenu(
                saved_workspace_label(session),
                vec![
                    self.command_item("Load", Command::LoadWorkspace(session.id.clone())),
                    MenuItem::new("Delete").on_select(move |_, cx| {
                        sessions.update(cx, |manager, cx| {
                            manager.delete_session(&id);
                            cx.notify();
                        })
                    }),
                ],
            ));
        }
        items.push(MenuItem::separator());
        items.push(self.command_item("Save Workspace As…", Command::SaveWorkspaceAs));
        items
    }

    fn card_menu(&self, entry: &AgentDashboardEntry, has_terminals: bool, cx: &App) -> Vec<MenuItem> {
        let shell = self.shell.clone();
        let shell_ref = self.shell.read(cx);
        let settle_label = with_shortcut("Settle Thread", shell_ref, &["settle-thread"]);
        let pane_id = entry.pane_id.clone();
        let tab_id = entry.tab_id.clone();
        let target = entry.target();
        let mut items = vec![MenuItem::new("Open Thread").on_select({
            let shell = shell.clone();
            let pane_id = pane_id.clone();
            let tab_id = tab_id.clone();
            move |_, cx| {
                dispatch(&shell, Command::LeavePage, cx);
                dispatch(
                    &shell,
                    Command::FocusAgentCard { pane_id: pane_id.clone(), tab_id: tab_id.clone() },
                    cx,
                );
            }
        })];
        if entry.owns_tab && entry.machine.is_none() {
            items.push(MenuItem::new(settle_label).on_select({
                let shell = shell.clone();
                let target = target.clone();
                move |_, cx| {
                    dispatch(&shell, Command::SettleThread(Some(target.clone())), cx);
                }
            }));
        }
        items.push(
            MenuItem::new(if has_terminals { "Unfold Terminals" } else { "Open Terminal Below" }).on_select(
                {
                    let shell = shell.clone();
                    let pane_id = pane_id.clone();
                    move |_, cx| {
                        dispatch(&shell, Command::LeavePage, cx);
                        dispatch(&shell, Command::UnfoldRoomTerminals(pane_id.clone()), cx);
                    }
                },
            ),
        );
        if entry.owns_tab {
            items.push(MenuItem::separator());
            let ws_stop = self.workspace.clone();
            let t_stop = target.clone();
            if entry.status != AgentStatus::Stopped {
                items.push(MenuItem::new("Stop Agent").on_select(move |_, cx| {
                    ws_stop.update(cx, |ws| ws.stop_agent(&t_stop));
                }));
            }
            let ws_restart = self.workspace.clone();
            let t_restart = target.clone();
            items.push(MenuItem::new("Restart Agent").on_select(move |_, cx| {
                ws_restart.update(cx, |ws| ws.restart_agent(&t_restart));
            }));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::new("Close Tab").on_select({
            let shell = shell.clone();
            move |_, cx| {
                dispatch(
                    &shell,
                    Command::Close(CloseTarget::PaneTab { pane_id: pane_id.clone(), tab_id: tab_id.clone() }),
                    cx,
                );
            }
        }));
        items
    }

    fn settled_menu(&self, thread: &SettledThread) -> Vec<MenuItem> {
        let shell = self.shell.clone();
        let id = thread.id.clone();
        vec![
            MenuItem::new("View Transcript").on_select({
                let shell = shell.clone();
                let id = id.clone();
                move |_, cx| dispatch(&shell, Command::ViewSettledThread(id.clone()), cx)
            }),
            MenuItem::new("Reopen Thread").on_select({
                let shell = shell.clone();
                let id = id.clone();
                move |_, cx| {
                    dispatch(&shell, Command::ReopenSettledThread { id: id.clone(), prompt: None }, cx);
                }
            }),
            MenuItem::separator(),
            MenuItem::new("Remove from Settled").on_select({
                let shell = shell.clone();
                let id = id.clone();
                move |_, cx| dispatch(&shell, Command::RemoveSettledThread(id.clone()), cx)
            }),
            MenuItem::new("Clear All Settled").on_select(move |_, cx| {
                dispatch(&shell, Command::ClearSettledThreads, cx);
            }),
        ]
    }

    fn terminal_room_menu(&self, room: &StandaloneTerminalRoom) -> Vec<MenuItem> {
        let shell = self.shell.clone();
        let layout_tab_id = room.layout_tab_id.clone();
        vec![
            MenuItem::new("Open").on_select({
                let shell = shell.clone();
                let lt = layout_tab_id.clone();
                move |_, cx| {
                    dispatch(&shell, Command::LeavePage, cx);
                    dispatch(&shell, Command::FocusStandaloneRoom { layout_tab_id: lt.clone() }, cx);
                }
            }),
            MenuItem::new("Fullscreen Terminal").on_select({
                let shell = shell.clone();
                let lt = layout_tab_id.clone();
                move |_, cx| {
                    dispatch(&shell, Command::LeavePage, cx);
                    dispatch(&shell, Command::FocusStandaloneRoom { layout_tab_id: lt.clone() }, cx);
                    dispatch(&shell, Command::MaximizeTerminal, cx);
                }
            }),
            MenuItem::separator(),
            MenuItem::new("Close Room").on_select({
                let shell = shell.clone();
                move |_, cx| {
                    dispatch(&shell, Command::Close(CloseTarget::LayoutTab(layout_tab_id.clone())), cx);
                }
            }),
        ]
    }

    fn command_item(&self, title: &'static str, command: Command) -> MenuItem {
        let shell = self.shell.clone();
        MenuItem::new(title).on_select(move |_, cx| dispatch(&shell, command.clone(), cx))
    }

    fn menu_handler(
        &self,
        build: impl Fn(&InboxSidebar, &App) -> Vec<MenuItem> + 'static,
    ) -> impl Fn(Point<Pixels>, &mut Window, &mut App) + 'static {
        let (this, shell) = (self.this.clone(), self.shell.clone());
        move |position, window, cx| {
            let Ok(items) = this.read_with(cx, |sidebar, cx| build(sidebar, cx)) else { return };
            let menu = ContextMenu::new(position, items, window, cx);
            shell.update(cx, |shell, cx| shell.show_popup(menu, window, cx));
        }
    }

    fn brand_row(&self, inset: f32, session_name: SharedString, cx: &App) -> impl IntoElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let hover = theme.hover;
        let shell_ref = self.shell.read(cx);
        let new_thread_tip = with_shortcut("New Thread", shell_ref, &["new-window"]);
        let hide_tip = with_shortcut("Hide Sidebar", shell_ref, &["toggle-sidebar"]);
        let show_sessions = self.menu_handler(|sidebar, cx| sidebar.session_menu(cx));
        let new_thread_shell = self.shell.clone();
        let toggle_shell = self.shell.clone();

        let session = div()
            .id("inbox-session-selector")
            .flex()
            .flex_row()
            .items_center()
            .min_w_0()
            .gap(z(8.))
            .h(z(26.))
            .px(z(6.))
            .rounded(z(6.))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |event, window, cx| show_sessions(event.position(), window, cx))
            .tooltip(tooltip("Current Session"))
            .child(img("icons/app-icon.png").flex_none().size(z(20.)).rounded(z(5.)))
            .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(session_name))
            .child(icon(IconName::ChevronDown).size(11.).color(theme.dim));

        window_chrome::window_drag_region(div().id("inbox-brand"))
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .h(z(BRAND_HEIGHT))
            .pl(z(inset))
            .pr(z(10.))
            .gap(z(4.))
            .text_size(z(13.5))
            .text_color(theme.foreground)
            .child(div().flex().flex_row().flex_1().min_w_0().child(session))
            .when(!cfg!(target_os = "macos"), |row| {
                let show_commands = self.menu_handler(|sidebar, _| {
                    crate::menus::commands_menu_items()
                        .into_iter()
                        .map(|(title, command)| sidebar.command_item(title, command))
                        .collect()
                });
                row.child(
                    IconButton::new("inbox-commands", IconName::Ellipsis)
                        .tooltip("Commands")
                        .on_click(move |event, window, cx| show_commands(event.position(), window, cx)),
                )
            })
            .child(
                IconButton::new("inbox-new-thread", IconName::NEW_THREAD)
                    .tooltip(new_thread_tip)
                    .on_click(move |_, _, cx| dispatch(&new_thread_shell, Command::NewThread, cx)),
            )
            .child(
                IconButton::new("inbox-sidebar-toggle", IconName::Sidebar)
                    .tooltip(hide_tip)
                    .on_click(move |_, _, cx| dispatch(&toggle_shell, Command::ToggleSidebar, cx)),
            )
    }

    fn search_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell = self.shell.clone();
        let focused = self.search_input.focus_handle(cx).contains_focused(window, cx);
        let active = focused || !self.query.is_empty();
        let hover_bg = theme.background.opacity(0.78);
        let hover_border = theme.border;
        let bg = if focused {
            theme.background
        } else if active {
            theme.background.opacity(0.75)
        } else {
            theme.background.opacity(0.45)
        };
        let border = if focused {
            theme.accent.opacity(0.75)
        } else if active {
            theme.border
        } else {
            theme.border.opacity(0.55)
        };
        div()
            .flex_none()
            .px(z(SIDEBAR_INSET))
            .pb(z(8.))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    if !this.query.is_empty() {
                        this.query.clear();
                        this.search_input.update(cx, |input, cx| input.set_value("", window, cx));
                        cx.notify();
                    }
                    dispatch(&shell, Command::ReturnFocusToPanes, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(z(7.))
                    .h(z(30.))
                    .px(z(ROW_INSET))
                    .rounded(z(7.))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .when(!focused, |el| el.hover(move |s| s.bg(hover_bg).border_color(hover_border)))
                    .child(icon(IconName::Search).size(13.0).color(if active {
                        theme.muted
                    } else {
                        theme.dim
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.search_input).appearance(false).cleanable(true)),
                    ),
            )
    }

    fn render_section_header(
        &self,
        config: SectionHeaderConfig,
        on_toggle: impl Fn(&mut Window, &mut App) + 'static,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let hover = theme.hover;
        let foreground = theme.foreground;
        let title_color = if config.emphasize { theme.foreground.opacity(0.92) } else { theme.muted };
        let (badge_bg, badge_fg) = match config.badge_accent {
            Some(color) => (color.opacity(0.15), color),
            None => (theme.hover, theme.dim),
        };
        let leading: AnyElement = match config.leading {
            SectionLeading::Dot(color) => {
                div().flex_none().size(z(6.)).rounded_full().bg(color).into_any_element()
            }
            SectionLeading::Ring(color) => {
                div().flex_none().size(z(6.)).rounded_full().border_1().border_color(color).into_any_element()
            }
            SectionLeading::Icon(glyph, color) => icon(glyph).size(12.0).color(color).into_any_element(),
        };
        let chevron = icon(if config.folded { IconName::ChevronRight } else { IconName::ChevronDown })
            .size(11.0)
            .color(theme.dim);

        let header_selector = config.id.to_string();
        div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .h(z(28.))
            .pl(z(ROW_INSET))
            .pr(z(if config.end_slot.is_some() { 7. } else { ROW_INSET }))
            .rounded(z(6.))
            .text_color(title_color)
            .hover(move |s| s.bg(hover).text_color(foreground))
            .debug_selector(move || header_selector.clone())
            .child(
                div()
                    .id(config.id)
                    .flex()
                    .flex_row()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .items_center()
                    .gap(z(6.))
                    .cursor_pointer()
                    .on_click(move |_, window, cx| on_toggle(window, cx))
                    .child(div().flex().flex_none().w(z(14.)).items_center().justify_center().child(leading))
                    .child(
                        div()
                            .truncate()
                            .text_size(z(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .child(config.title),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .min_w(z(16.))
                            .h(z(16.))
                            .px(z(5.))
                            .rounded(z(4.))
                            .bg(badge_bg)
                            .font_family(MONO_FONT_FAMILY)
                            .text_size(z(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(badge_fg)
                            .child(config.count.to_string()),
                    )
                    .child(chevron),
            )
            .when_some(config.end_slot, |row, end| row.child(end))
            .into_any_element()
    }

    fn section_divider(&self, cx: &App) -> AnyElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        div()
            .flex_none()
            .w_full()
            .px(z(ROW_INSET))
            .py(z(6.))
            .child(div().w_full().h(px(1.)).bg(theme.border.opacity(0.65)))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_agent_card(
        &self,
        entry: &AgentDashboardEntry,
        is_selected: bool,
        branch: Option<String>,
        subagent_running: usize,
        room_info: Option<&RoomTerminalInfo>,
        pill_spec: Option<StatusPillSpec>,
        since: SystemTime,
        jump_number: Option<usize>,
        control_held: bool,
        platform: KeyPlatform,
        now: SystemTime,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell = self.shell.clone();
        let shell_ref = self.shell.read(cx);
        let pane_id = entry.pane_id.clone();
        let tab_id = entry.tab_id.clone();
        let hover = theme.hover;
        let selected_bg = theme.selected;
        let receded = !is_selected && !entry.needs_attention && entry.status == AgentStatus::Idle;
        let border = if is_selected {
            if theme.is_dark() { theme.border.opacity(0.45) } else { theme.border.opacity(0.8) }
        } else {
            gpui::transparent_black()
        };
        let bg = if is_selected {
            selected_bg
        } else if entry.needs_attention {
            theme.attention_row_wash
        } else {
            gpui::transparent_black()
        };

        let has_terminals = room_info.is_some_and(|i| i.terminal_count > 0);
        let term_pill = room_info.filter(|i| i.terminal_count > 0).map(|info| {
            let unfold_shell = self.shell.clone();
            let unfold_pane = entry.pane_id.clone();
            let count = info.terminal_count;
            let (badge_glyph, badge_color): (Option<&'static str>, gpui::Hsla) = match info.outcome {
                Some(CommandOutcome::Running) => (Some("●"), theme.running_command),
                Some(CommandOutcome::Succeeded) => (Some("✓"), theme.done),
                Some(CommandOutcome::Failed) => (Some("✗"), theme.failed),
                Some(CommandOutcome::Finished) => (Some("•"), theme.accent),
                None => (None, theme.muted),
            };
            let pill_bg = if !info.is_tucked { theme.raised } else { theme.hover };
            let pill_tip = match info.outcome {
                Some(CommandOutcome::Running) => "Command running — click to unfold terminals".into(),
                Some(CommandOutcome::Succeeded) => "Command succeeded — click to unfold terminals".into(),
                Some(CommandOutcome::Failed) => "Command failed — click to unfold terminals".into(),
                Some(CommandOutcome::Finished) => "Command finished — click to unfold terminals".into(),
                None => {
                    with_shortcut("Click to unfold this room's terminals", shell_ref, &["toggle-terminal"])
                }
            };
            div()
                .id(ElementId::Name(format!("inbox-term-pill-{}", entry.id()).into()))
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .gap(z(3.))
                .h(z(18.))
                .px(z(5.))
                .rounded(z(5.))
                .bg(pill_bg)
                .border_1()
                .border_color(theme.border.opacity(0.6))
                .cursor_pointer()
                .hover(move |s| s.bg(hover))
                .tooltip(tooltip(pill_tip))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    dispatch(&unfold_shell, Command::LeavePage, cx);
                    dispatch(&unfold_shell, Command::UnfoldRoomTerminals(unfold_pane.clone()), cx);
                })
                .child(Icon::new(IconName::Terminal).size(10.5).color(theme.muted))
                .when(count > 1, |el| {
                    el.child(div().text_size(z(10.5)).text_color(theme.muted).child(count.to_string()))
                })
                .when_some(badge_glyph, |el, glyph| {
                    el.child(
                        div()
                            .text_size(z(9.5))
                            .font_weight(FontWeight::BOLD)
                            .text_color(badge_color)
                            .child(glyph),
                    )
                })
        });

        let trailing: AnyElement = if control_held && let Some(num) = jump_number {
            Keycaps::new([chord_cap(true, false, false, &num.to_string(), platform)])
                .small()
                .into_any_element()
        } else {
            StatusPill::new(pill_spec).relative_to(Some(since)).now(now).scale(0.92).into_any_element()
        };

        let subagent_pill = (subagent_running > 0).then(|| {
            let sub_shell = self.shell.clone();
            let sub_pane = entry.pane_id.clone();
            let sub_tab = entry.tab_id.clone();
            let label = if subagent_running == 1 {
                "1 subagent".to_owned()
            } else {
                format!("{subagent_running} subagents")
            };
            let accent = theme.accent;
            div()
                .id(ElementId::Name(format!("inbox-subagents-{}", entry.id()).into()))
                .flex()
                .flex_none()
                .items_center()
                .h(z(17.))
                .px(z(5.))
                .rounded(z(4.))
                .bg(accent.opacity(0.14))
                .cursor_pointer()
                .text_size(z(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(accent)
                .hover(move |s| s.bg(accent.opacity(0.22)))
                .tooltip(tooltip("Open Subagents drawer for this thread"))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    dispatch(&sub_shell, Command::LeavePage, cx);
                    dispatch(
                        &sub_shell,
                        Command::FocusAgentCard { pane_id: sub_pane.clone(), tab_id: sub_tab.clone() },
                        cx,
                    );
                    dispatch(&sub_shell, Command::OpenSubagentsDrawer, cx);
                })
                .child(label)
        });

        let entry_for_menu = entry.clone();
        let menu_shell = self.shell.clone();
        let this = self.this.clone();
        let provider_icon = soprano_ui::agent_icon_stem(&entry.profile_id);
        let provider_tint = if is_selected { theme.muted } else { theme.dim };
        let group_name: SharedString = format!("inbox-card-group-{}", entry.id()).into();
        let settle_shell = self.shell.clone();
        let settle_target = entry.target();
        let settle_tip = with_shortcut("Settle thread", shell_ref, &["settle-thread"]);

        div()
            .id(ElementId::Name(format!("inbox-card-{}", entry.id()).into()))
            .group(group_name.clone())
            .flex()
            .flex_col()
            .w_full()
            .px(z(ROW_INSET))
            .py(z(8.))
            .gap(z(4.))
            .rounded(z(8.))
            .bg(bg)
            .border_1()
            .border_color(border)
            .cursor_pointer()
            .hover(move |s| if is_selected { s } else { s.bg(hover) })
            .tooltip(tooltip(entry.location()))
            .on_click(move |_, _, cx| {
                dispatch(&shell, Command::LeavePage, cx);
                dispatch(
                    &shell,
                    Command::FocusAgentCard { pane_id: pane_id.clone(), tab_id: tab_id.clone() },
                    cx,
                );
            })
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let Ok(items) =
                    this.read_with(cx, |sidebar, cx| sidebar.card_menu(&entry_for_menu, has_terminals, cx))
                else {
                    return;
                };
                let menu = ContextMenu::new(event.position, items, window, cx);
                menu_shell.update(cx, |shell, cx| shell.show_popup(menu, window, cx));
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(z(18.))
                    .gap(z(6.))
                    .child(Monogram::new(entry.window_title.clone()).size(16.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(z(11.5))
                            .text_color(if is_selected { theme.muted } else { theme.muted.opacity(0.88) })
                            .child(entry.window_title.clone()),
                    )
                    .child(trailing),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(z(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(z(13.0))
                            .font_weight(if is_selected {
                                FontWeight::SEMIBOLD
                            } else if receded {
                                FontWeight::NORMAL
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if receded {
                                theme.foreground.opacity(0.82)
                            } else {
                                theme.foreground
                            })
                            .child(entry.title()),
                    )
                    // Use `invisible()` / `visible()` on group_hover (never `hidden()`) so GPUI
                    // always prepaints the button before painting it. Only local dedicated agent
                    // tabs (`owns_tab && machine.is_none()`) can be settled.
                    .when(entry.owns_tab && entry.machine.is_none(), |row| {
                        row.child(
                            div()
                                .id(ElementId::Name(format!("inbox-settle-{}", entry.id()).into()))
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .size(z(20.))
                                .rounded(z(5.))
                                .invisible()
                                .group_hover(group_name, |s| s.visible())
                                .hover(move |s| s.bg(hover))
                                .cursor_pointer()
                                .tooltip(tooltip(settle_tip))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    dispatch(
                                        &settle_shell,
                                        Command::SettleThread(Some(settle_target.clone())),
                                        cx,
                                    );
                                })
                                .child(Icon::new(IconName::CircleCheck).size(12.5).color(theme.muted)),
                        )
                    })
                    .when_some(term_pill, |row, pill| row.child(pill))
                    .child(match provider_icon {
                        Some(stem) => Icon::program(stem).size(13.0).color(provider_tint).into_any_element(),
                        None => Icon::new(IconName::Bot).size(13.0).color(provider_tint).into_any_element(),
                    }),
            )
            .when(branch.is_some() || subagent_pill.is_some(), |card| {
                card.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(z(6.))
                        .min_w_0()
                        .when_some(branch, |row, b| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(z(4.))
                                    .min_w_0()
                                    .child(icon(IconName::GitBranch).size(11.0).color(theme.dim))
                                    .child(
                                        div().truncate().text_size(z(11.0)).text_color(theme.dim).child(b),
                                    ),
                            )
                        })
                        .when_some(subagent_pill, |row, pill| row.child(pill)),
                )
            })
            .into_any_element()
    }

    fn render_stopped_row(
        &self,
        entry: &AgentDashboardEntry,
        is_selected: bool,
        jump_number: Option<usize>,
        control_held: bool,
        platform: KeyPlatform,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell = self.shell.clone();
        let pane_id = entry.pane_id.clone();
        let tab_id = entry.tab_id.clone();
        let entry_for_menu = entry.clone();
        let menu_shell = self.shell.clone();
        let this = self.this.clone();
        div()
            .w_full()
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let Ok(items) =
                    this.read_with(cx, |sidebar, cx| sidebar.card_menu(&entry_for_menu, false, cx))
                else {
                    return;
                };
                let menu = ContextMenu::new(event.position, items, window, cx);
                menu_shell.update(cx, |shell, cx| shell.show_popup(menu, window, cx));
            })
            .child(
                SidebarRow::new(ElementId::Name(format!("inbox-stopped-{}", entry.id()).into()))
                    .w_full()
                    .height(30.)
                    .px(z(ROW_INSET))
                    .gap(z(8.))
                    .rounded(z(7.))
                    .selected(is_selected)
                    .tooltip(entry.location())
                    .child(
                        div()
                            .flex_none()
                            .opacity(if is_selected { 1.0 } else { 0.55 })
                            .child(Monogram::new(entry.window_title.clone()).size(15.0)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(z(12.5))
                            .text_color(if is_selected { theme.foreground } else { theme.muted })
                            .child(entry.title()),
                    )
                    .when(control_held && jump_number.is_some(), |row| {
                        let num = jump_number.unwrap_or_default();
                        row.child(
                            Keycaps::new([chord_cap(true, false, false, &num.to_string(), platform)]).small(),
                        )
                    })
                    .on_click(move |_, _, cx| {
                        dispatch(&shell, Command::LeavePage, cx);
                        dispatch(
                            &shell,
                            Command::FocusAgentCard { pane_id: pane_id.clone(), tab_id: tab_id.clone() },
                            cx,
                        );
                    }),
            )
            .into_any_element()
    }

    fn render_settled_row(
        &self,
        thread: &SettledThread,
        is_selected: bool,
        now: SystemTime,
        cx: &App,
    ) -> AnyElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell = self.shell.clone();
        let id = thread.id.clone();
        let thread_for_menu = thread.clone();
        let menu_shell = self.shell.clone();
        let this = self.this.clone();
        let age = relative_time(thread.settled_system_time(), now);
        div()
            .w_full()
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let Ok(items) = this.read_with(cx, |sidebar, _| sidebar.settled_menu(&thread_for_menu))
                else {
                    return;
                };
                let menu = ContextMenu::new(event.position, items, window, cx);
                menu_shell.update(cx, |shell, cx| shell.show_popup(menu, window, cx));
            })
            .child(
                SidebarRow::new(ElementId::Name(format!("inbox-settled-{}", thread.id).into()))
                    .w_full()
                    .height(30.)
                    .px(z(ROW_INSET))
                    .gap(z(8.))
                    .rounded(z(7.))
                    .selected(is_selected)
                    .tooltip(format!("{} — click to preview, right-click to reopen", thread.location()))
                    .child(
                        div()
                            .flex_none()
                            .opacity(if is_selected { 1.0 } else { 0.55 })
                            .child(Monogram::new(thread.project()).size(15.0)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(z(12.5))
                            .text_color(if is_selected { theme.foreground } else { theme.muted })
                            .child(thread.display_title()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(MONO_FONT_FAMILY)
                            .text_size(z(10.5))
                            .text_color(theme.dim)
                            .child(age),
                    )
                    .on_click(move |_, _, cx| {
                        dispatch(&shell, Command::ViewSettledThread(id.clone()), cx);
                    }),
            )
            .into_any_element()
    }

    fn render_terminal_row(&self, room: &StandaloneTerminalRoom, cx: &App) -> AnyElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell = self.shell.clone();
        let layout_tab_id = room.layout_tab_id.clone();
        let running = room.running_commands > 0;
        let icon_color = if running {
            theme.running_command
        } else if room.is_active {
            theme.foreground
        } else {
            theme.dim
        };
        let glyph = match room.kind {
            StandaloneRoomKind::Terminal => IconName::Terminal,
            StandaloneRoomKind::Browser => IconName::Globe,
            StandaloneRoomKind::Document => IconName::FileText,
        };
        let badge: Option<(SharedString, gpui::Hsla)> = match room.outcome {
            Some(CommandOutcome::Running) => Some(("●".into(), theme.running_command)),
            Some(CommandOutcome::Succeeded) => Some(("✓".into(), theme.done)),
            Some(CommandOutcome::Failed) => Some(("✗".into(), theme.failed)),
            Some(CommandOutcome::Finished) => Some(("•".into(), theme.accent)),
            None => None,
        };
        let same_title = room.window_title.eq_ignore_ascii_case(&room.title);
        let tooltip_label =
            if same_title { room.title.clone() } else { format!("{} · {}", room.window_title, room.title) };
        let primary_label = if same_title { room.title.clone() } else { room.window_title.clone() };
        let secondary_label = (!same_title).then(|| room.title.clone());
        let room_for_menu = room.clone();
        let menu_shell = self.shell.clone();
        let this = self.this.clone();
        div()
            .w_full()
            .on_mouse_down(MouseButton::Right, move |event, window, cx| {
                cx.stop_propagation();
                let Ok(items) = this.read_with(cx, |sidebar, _| sidebar.terminal_room_menu(&room_for_menu))
                else {
                    return;
                };
                let menu = ContextMenu::new(event.position, items, window, cx);
                menu_shell.update(cx, |shell, cx| shell.show_popup(menu, window, cx));
            })
            .child(
                SidebarRow::new(ElementId::Name(format!("inbox-term-room-{}", room.layout_tab_id).into()))
                    .w_full()
                    .height(30.)
                    .px(z(ROW_INSET))
                    .gap(z(8.))
                    .rounded(z(7.))
                    .selected(room.is_active)
                    .tooltip(format!(
                        "{tooltip_label} ({} pane{})",
                        room.pane_count,
                        if room.pane_count == 1 { "" } else { "s" }
                    ))
                    .child(Icon::new(glyph).size(13.5).color(icon_color))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_1()
                            .min_w_0()
                            .items_baseline()
                            .gap(z(5.))
                            .child(
                                div()
                                    .flex_none()
                                    .max_w_full()
                                    .truncate()
                                    .text_size(z(12.5))
                                    .font_weight(if room.is_active {
                                        FontWeight::MEDIUM
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .text_color(if room.is_active { theme.foreground } else { theme.muted })
                                    .child(primary_label),
                            )
                            .when_some(secondary_label, |row, detail| {
                                row.child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(z(11.5))
                                        .text_color(theme.dim)
                                        .child(detail),
                                )
                            }),
                    )
                    .when(room.pane_count > 1, |row| {
                        row.child(
                            div()
                                .flex_none()
                                .px(z(4.))
                                .h(z(16.))
                                .flex()
                                .items_center()
                                .rounded(z(4.))
                                .bg(theme.hover)
                                .font_family(MONO_FONT_FAMILY)
                                .text_size(z(10.0))
                                .text_color(theme.dim)
                                .child(format!("{}p", room.pane_count)),
                        )
                    })
                    .when_some(badge, |row, (glyph, color)| {
                        row.child(
                            div()
                                .flex_none()
                                .text_size(z(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(color)
                                .child(glyph),
                        )
                    })
                    .on_click(move |_, _, cx| {
                        dispatch(&shell, Command::LeavePage, cx);
                        dispatch(
                            &shell,
                            Command::FocusStandaloneRoom { layout_tab_id: layout_tab_id.clone() },
                            cx,
                        );
                    }),
            )
            .into_any_element()
    }

    fn footer(&self, page: Option<&Page>, cx: &App) -> impl IntoElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell_ref = self.shell.read(cx);
        let overview_tip = with_shortcut(
            "Workspace Overview — all sessions, windows and splits",
            shell_ref,
            &["workspace-overview"],
        );
        let overview_shell = self.shell.clone();
        let statistics_shell = self.shell.clone();
        let settings_shell = self.shell.clone();
        let entry = |id: &'static str, glyph: IconName, label: &'static str, selected: bool| {
            let color = if selected { theme.foreground } else { theme.muted };
            SidebarRow::new(id)
                .height(28.)
                .px(z(ROW_INSET))
                .gap(z(8.))
                .rounded(z(7.))
                .selected(selected)
                .text_color(color)
                .child(icon(glyph).size(14.).color(color))
                .child(div().min_w_0().truncate().child(label))
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .border_t_1()
            .border_color(theme.border)
            .px(z(SIDEBAR_INSET))
            .pt(z(6.))
            .pb(z(8.))
            .gap(z(1.))
            .child(
                entry("inbox-workspace-overview", IconName::Layers, "Workspace", false)
                    .tooltip(overview_tip)
                    .on_click(move |_, _, cx| dispatch(&overview_shell, Command::OpenWorkspaceOverview, cx)),
            )
            .child(
                entry(
                    "inbox-statistics",
                    IconName::STATISTICS,
                    "Statistics",
                    matches!(page, Some(Page::Statistics)),
                )
                .on_click(move |_, _, cx| dispatch(&statistics_shell, Command::ToggleStatistics, cx)),
            )
            .child(
                entry("inbox-settings", IconName::Settings, "Settings", false)
                    .on_click(move |_, _, cx| dispatch(&settings_shell, Command::OpenSettings, cx)),
            )
    }
}

impl Render for InboxSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shell = self.shell.read(cx);
        let control_held = shell.control_held;
        let page = shell.page.clone();
        let selected_settled_id = match &page {
            Some(Page::SettledThread(id)) => Some(id.clone()),
            _ => None,
        };
        let hide_window_bar = shell.settings.hide_window_bar;
        let new_term_tip = with_shortcut("New Terminal Room", shell, &["new-tab-direct", "new-tab"]);
        let platform = KeyPlatform::current();
        let now = SystemTime::now();

        let mut clock = std::mem::take(cx.default_global::<StatusClock>());
        let ws = self.workspace.model.read(cx);

        let watched = crate::views::sidebar::watched_cwds(ws);
        if watched != self.watched {
            self.services.branches.set_watched_paths(&watched);
            self.watched = watched;
        }
        let branches = self.services.branches.clone();
        let subagents: HashMap<String, Vec<SubagentSnapshot>> =
            self.services.subagents.read(cx).by_tab(now, cx);
        let session_name: SharedString =
            ws.active_session().map_or("Session".into(), |s| s.name.clone().into());
        let active_pane_id = ws.active_pane_id().to_owned();
        let active_tab_id = ws.pane(&active_pane_id).and_then(|p| p.active_tab()).map(|t| t.id.clone());

        let standalone_rooms = ws.standalone_terminal_rooms();
        let suppressed_stopped_rooms: HashSet<String> = standalone_rooms
            .iter()
            .filter(|r| r.has_stopped_agents)
            .map(|r| r.layout_tab_id.clone())
            .collect();

        let needle = self.query.trim().to_lowercase();
        let searching = !needle.is_empty();

        let all_entries = ws.agent_dashboard_entries();
        let filtered_entries: Vec<AgentDashboardEntry> = all_entries
            .into_iter()
            .filter(|entry| {
                if entry.status == AgentStatus::Stopped
                    && let Some(lt) = ws.layout_tab_id_of_pane(&entry.pane_id)
                    && suppressed_stopped_rooms.contains(lt)
                {
                    return false;
                }
                if needle.is_empty() {
                    return true;
                }
                entry.title().to_lowercase().contains(&needle)
                    || entry.window_title.to_lowercase().contains(&needle)
                    || entry.profile_name.to_lowercase().contains(&needle)
            })
            .collect();

        #[derive(Clone)]
        struct InboxEntry(AgentDashboardEntry);
        impl DashboardEntryStatus for InboxEntry {
            fn status(&self) -> AgentStatus {
                self.0.status
            }
            fn needs_attention(&self) -> bool {
                self.0.needs_attention
            }
        }
        let snapshot = AgentDashboardSnapshot::new(filtered_entries.into_iter().map(InboxEntry).collect());
        let grouped = AgentDashboardSection::group(&snapshot.entries);

        let mut seen_rooms: HashSet<String> = HashSet::new();
        let mut room_infos: HashMap<String, RoomTerminalInfo> = HashMap::new();
        let mut pill_owner_by_entry: HashMap<String, String> = HashMap::new();
        for (_, entries) in &grouped {
            for InboxEntry(entry) in entries {
                if let Some(lt) = ws.layout_tab_id_of_pane(&entry.pane_id)
                    && seen_rooms.insert(lt.to_owned())
                    && let Some(info) = ws.room_terminal_info(lt)
                {
                    room_infos.insert(lt.to_owned(), info);
                    pill_owner_by_entry.insert(entry.id(), lt.to_owned());
                }
            }
        }

        // Compute visible 1..=9 jump targets ONLY from expanded sections so every badge on screen
        // matches `self.agent_target(n)` 1-to-1.
        let mut jump_numbers: HashMap<String, usize> = HashMap::new();
        let mut jump_targets: Vec<TerminalTarget> = Vec::new();
        for (section, entries) in &grouped {
            let folded = !searching && self.folded_sections.contains(section);
            if folded {
                continue;
            }
            for InboxEntry(entry) in entries {
                if jump_targets.len() < 9 {
                    jump_targets.push(entry.target());
                    jump_numbers.insert(entry.id(), jump_targets.len());
                }
            }
        }
        self.jump_targets = jump_targets;

        struct RenderedAgent {
            entry: AgentDashboardEntry,
            is_selected: bool,
            branch: Option<String>,
            subagent_running: usize,
            room_info: Option<RoomTerminalInfo>,
            pill: Option<StatusPillSpec>,
            since: SystemTime,
            jump_number: Option<usize>,
        }
        let mut tick_cadence: Option<TickCadence> = None;
        let mut sections: Vec<(AgentDashboardSection, Vec<RenderedAgent>)> = Vec::new();
        for (section, entries) in grouped {
            let folded = !searching && self.folded_sections.contains(&section);
            let mut items = Vec::with_capacity(entries.len());
            for InboxEntry(entry) in entries {
                let is_selected = selected_settled_id.is_none()
                    && entry.pane_id == active_pane_id
                    && active_tab_id.as_deref() == Some(entry.tab_id.as_str());
                let branch = entry
                    .cwd
                    .as_deref()
                    .filter(|_| entry.machine.is_none())
                    .and_then(|cwd| branches.notable_branch(cwd));
                let subagent_running = subagents
                    .get(&entry.tab_id)
                    .map(|list| list.iter().filter(|s| s.state.is_running()).count())
                    .unwrap_or(0);
                let room_info =
                    pill_owner_by_entry.get(&entry.id()).and_then(|lt| room_infos.get(lt)).cloned();
                let waiting_reason = ws.agent(&entry.pane_id, &entry.tab_id).and_then(|a| a.waiting_reason);
                let since = clock.since(&entry.tab_id, entry.status, entry.started_at, now);
                let pill = StatusPillSpec::of(
                    entry.status,
                    waiting_reason,
                    (entry.status == AgentStatus::Running).then_some(since),
                );
                if !folded && section != AgentDashboardSection::Stopped {
                    let row_cadence = if entry.status == AgentStatus::Running
                        && now.duration_since(since).unwrap_or_default() < Duration::from_secs(60)
                    {
                        TickCadence::Second
                    } else {
                        TickCadence::Minute
                    };
                    tick_cadence = match (tick_cadence, row_cadence) {
                        (Some(TickCadence::Second), _) | (_, TickCadence::Second) => {
                            Some(TickCadence::Second)
                        }
                        _ => Some(TickCadence::Minute),
                    };
                }
                let jump_number = jump_numbers.get(&entry.id()).copied();
                items.push(RenderedAgent {
                    entry,
                    is_selected,
                    branch,
                    subagent_running,
                    room_info,
                    pill,
                    since,
                    jump_number,
                });
            }
            sections.push((section, items));
        }

        let filtered_settled: Vec<SettledThread> = ws
            .settled_threads()
            .iter()
            .filter(|thread| needle.is_empty() || thread.matches(&needle))
            .cloned()
            .collect();
        if !filtered_settled.is_empty() && (searching || !self.settled_folded) && tick_cadence.is_none() {
            tick_cadence = Some(TickCadence::Minute);
        }

        let filtered_terminals: Vec<StandaloneTerminalRoom> = standalone_rooms
            .into_iter()
            .filter(|room| {
                needle.is_empty()
                    || room.title.to_lowercase().contains(&needle)
                    || room.window_title.to_lowercase().contains(&needle)
            })
            .collect();

        *cx.default_global::<StatusClock>() = clock;

        if let Some(cadence) = tick_cadence {
            soprano_ui::live_time::tick_with_cadence("inbox-time", cadence, window, cx);
        }

        let search_bar = self.search_bar(window, cx);
        let inset = window_chrome::traffic_light_inset(window, hide_window_bar).unwrap_or(BRAND_INSET);
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);

        let has_agent_sections = !sections.is_empty();
        let has_secondary_shelves = !filtered_settled.is_empty() || !filtered_terminals.is_empty();
        let mut list_children: Vec<AnyElement> = Vec::new();
        for (section_idx, (section, items)) in sections.into_iter().enumerate() {
            let count = items.len();
            let folded = !searching && self.folded_sections.contains(&section);
            let entity = self.this.clone();
            let (leading, emphasize, badge_accent) = match section {
                AgentDashboardSection::NeedsYou => {
                    (SectionLeading::Dot(theme.approval), true, Some(theme.approval))
                }
                AgentDashboardSection::Working => {
                    (SectionLeading::Dot(theme.working), false, Some(theme.working))
                }
                AgentDashboardSection::Ready => (SectionLeading::Dot(theme.done), false, None),
                AgentDashboardSection::Stopped => (SectionLeading::Ring(theme.dim), false, None),
            };
            let header = self.render_section_header(
                SectionHeaderConfig {
                    id: ("inbox-section", section as usize).into(),
                    title: section.title(),
                    count,
                    folded,
                    leading,
                    emphasize,
                    badge_accent,
                    end_slot: None,
                },
                move |_, cx| {
                    let _ = entity.update(cx, |this, cx| this.toggle_section(section, cx));
                },
                cx,
            );
            list_children
                .push(div().when(section_idx > 0, |el| el.mt(z(2.))).child(header).into_any_element());
            if !folded {
                let mut group = div().flex().flex_col().gap(z(3.)).mt(z(2.)).mb(z(6.));
                for item in items {
                    let element = if section == AgentDashboardSection::Stopped {
                        self.render_stopped_row(
                            &item.entry,
                            item.is_selected,
                            item.jump_number,
                            control_held,
                            platform,
                            cx,
                        )
                    } else {
                        self.render_agent_card(
                            &item.entry,
                            item.is_selected,
                            item.branch,
                            item.subagent_running,
                            item.room_info.as_ref(),
                            item.pill,
                            item.since,
                            item.jump_number,
                            control_held,
                            platform,
                            now,
                            cx,
                        )
                    };
                    group = group.child(element);
                }
                list_children.push(group.into_any_element());
            }
        }

        if has_agent_sections && has_secondary_shelves {
            list_children.push(self.section_divider(cx));
        }

        let mut secondary_idx = 0usize;
        if !filtered_settled.is_empty() {
            let count = filtered_settled.len();
            let folded = !searching && self.settled_folded;
            let entity = self.this.clone();
            let clear_shell = self.shell.clone();
            let end_slot = (!folded).then(|| {
                IconButton::new("inbox-clear-settled", IconName::Trash)
                    .size(IconButtonSize::Pane)
                    .icon_size(12.5)
                    .color(theme.dim)
                    .tooltip("Clear Settled shelf (transcripts stay in History)")
                    .on_click(move |_, _, cx| {
                        dispatch(&clear_shell, Command::ClearSettledThreads, cx);
                    })
                    .into_any_element()
            });
            let header = self.render_section_header(
                SectionHeaderConfig {
                    id: "inbox-section-settled".into(),
                    title: "Settled",
                    count,
                    folded,
                    leading: SectionLeading::Icon(IconName::Archive, theme.dim),
                    emphasize: false,
                    badge_accent: None,
                    end_slot,
                },
                move |_, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.settled_folded = !this.settled_folded;
                        cx.notify();
                    });
                },
                cx,
            );
            list_children
                .push(div().when(secondary_idx > 0, |el| el.mt(z(2.))).child(header).into_any_element());
            secondary_idx += 1;
            if !folded {
                let mut group = div().flex().flex_col().gap(z(2.)).mt(z(2.)).mb(z(6.));
                for thread in &filtered_settled {
                    let is_selected = selected_settled_id.as_deref() == Some(thread.id.as_str());
                    group = group.child(self.render_settled_row(thread, is_selected, now, cx));
                }
                list_children.push(group.into_any_element());
            }
        }

        if !filtered_terminals.is_empty() {
            let count = filtered_terminals.len();
            let folded = !searching && self.terminals_folded;
            let entity = self.this.clone();
            let new_term_shell = self.shell.clone();
            let header = self.render_section_header(
                SectionHeaderConfig {
                    id: "inbox-section-terminals".into(),
                    title: "Terminals",
                    count,
                    folded,
                    leading: SectionLeading::Icon(IconName::Terminal, theme.dim),
                    emphasize: false,
                    badge_accent: None,
                    end_slot: Some(
                        IconButton::new("inbox-new-terminal-room", IconName::Plus)
                            .size(IconButtonSize::Pane)
                            .icon_size(13.)
                            .color(theme.dim)
                            .tooltip(new_term_tip)
                            .on_click(move |_, _, cx| {
                                dispatch(&new_term_shell, Command::RunBinding("new-tab-direct".into()), cx)
                            })
                            .into_any_element(),
                    ),
                },
                move |_, cx| {
                    let _ = entity.update(cx, |this, cx| {
                        this.terminals_folded = !this.terminals_folded;
                        cx.notify();
                    });
                },
                cx,
            );
            list_children
                .push(div().when(secondary_idx > 0, |el| el.mt(z(2.))).child(header).into_any_element());
            if !folded {
                let mut group = div().flex().flex_col().gap(z(2.)).mt(z(2.)).mb(z(6.));
                for room in &filtered_terminals {
                    group = group.child(self.render_terminal_row(room, cx));
                }
                list_children.push(group.into_any_element());
            }
        }

        if list_children.is_empty() {
            let empty_text = if searching { "No matching threads" } else { "No threads yet" };
            list_children.push(
                div()
                    .flex()
                    .justify_center()
                    .pt(z(24.))
                    .text_size(z(12.0))
                    .text_color(theme.muted)
                    .child(empty_text)
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme.chrome)
            .text_size(z(soprano_ui::fonts::size::UI))
            .text_color(theme.foreground)
            .child(self.brand_row(inset, session_name, cx))
            .child(search_bar)
            .child(
                ScrollList::new("inbox-sidebar-list", &self.scroll)
                    .mode(ScrollbarMode::Always)
                    .flex_1()
                    .min_h_0()
                    .px(z(SIDEBAR_INSET))
                    .pb(z(12.))
                    .children(list_children),
            )
            .child(self.footer(page.as_ref(), cx))
    }
}

fn saved_workspace_label(session: &WorkspaceSession) -> String {
    let name = session.name.trim();
    if name.is_empty() { "Saved Workspace".into() } else { name.to_owned() }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{Modifiers, TestAppContext, VisualTestContext, px, size};
    use soprano_accounts::AccountsController;
    use soprano_agents::SubagentMonitor;
    use soprano_config::{AppSettings, ConfigStore, DefaultKeybindings};
    use soprano_git::branch::GitBranchMonitor;
    use soprano_model::{SessionManager, Workspace};
    use soprano_platform::StateStore;

    use super::*;
    use crate::subagents::SubagentFeed;

    struct Harness<'a> {
        view: Entity<InboxSidebar>,
        commands: Rc<RefCell<Vec<Command>>>,
        _sub: Subscription,
        cx: &'a mut VisualTestContext,
    }

    impl Harness<'_> {
        fn redraw(&mut self) {
            self.cx.update(|window, _| window.refresh());
            self.cx.run_until_parked();
            self.cx.update(|window, _| window.refresh());
            self.cx.run_until_parked();
        }
    }

    fn harness<'a>(cx: &'a mut TestAppContext, build: impl FnOnce(&mut Workspace)) -> Harness<'a> {
        cx.update(soprano_ui::init_for_tests);
        let state = StateStore::in_memory();
        let mut workspace = Workspace::new();
        build(&mut workspace);
        let commands = Rc::new(RefCell::new(Vec::new()));
        let recorded = commands.clone();
        let (handle, shell, services, _sub) = cx.update(|cx| {
            let handle = WorkspaceHandle::new(workspace, cx);
            let shell = cx.new(|_| {
                Shell::new(state.clone(), AppSettings::default_settings(), DefaultKeybindings::config())
            });
            let sub = cx.subscribe(&shell, move |_, command: &Command, _| {
                recorded.borrow_mut().push(command.clone());
            });
            let (mobile, _) = soprano_mobile::MobileController::new(state.clone());
            let services = Services {
                state: state.clone(),
                config: ConfigStore::new(std::env::temp_dir().join("soprano-inbox-sidebar-tests.json")),
                accounts: AccountsController::new(state.clone()),
                mobile,
                branches: Arc::new(GitBranchMonitor::new()),
                sessions: cx.new(|_| SessionManager::new(state.clone())),
                subagents: cx.new(|cx| {
                    let home = std::env::temp_dir().join("soprano-inbox-sidebar-home");
                    let monitor = SubagentMonitor::with_home(home, SubagentMonitor::DEFAULT_POLL_INTERVAL);
                    SubagentFeed::new(&handle, monitor, cx)
                }),
                orchestrator: cx.new(|_| {
                    crate::orchestrator::Orchestrator::new(std::env::temp_dir().join("soprano-inbox-wt"))
                }),
            };
            (handle, shell, services, sub)
        });
        let (view, cx) =
            cx.add_window_view(|window, cx| InboxSidebar::new(handle, shell, services, window, cx));
        cx.simulate_resize(size(px(280.), px(640.)));
        let mut h = Harness { view, commands, _sub, cx };
        h.redraw();
        h
    }

    #[gpui::test]
    fn inbox_section_headers_and_cards_share_one_outer_alignment(cx: &mut TestAppContext) {
        let h = harness(cx, |ws| {
            ws.spawn_agent("codex", Some("/tmp/soprano"), false).expect("agent");
            ws.create_window(None, None).expect("terminal room");
        });

        let list = h.view.read_with(h.cx, |sidebar, _| sidebar.scroll.clone());
        let first_header = list.bounds_for_item(0).expect("first section header");
        let card_group = list.bounds_for_item(1).expect("first card group");
        let divider = list.bounds_for_item(2).expect("divider before terminals");
        let terminals_header = list.bounds_for_item(3).expect("terminals header");
        let terminals_group = list.bounds_for_item(4).expect("terminals rows");

        assert_eq!(first_header.left(), card_group.left());
        assert_eq!(first_header.right(), card_group.right());
        assert_eq!(first_header.left(), divider.left());
        assert_eq!(first_header.left(), terminals_header.left());
        assert_eq!(first_header.right(), terminals_header.right());
        assert_eq!(first_header.left(), terminals_group.left());
        assert_eq!(first_header.right(), terminals_group.right());
    }

    #[gpui::test]
    fn clicking_terminals_plus_dispatches_without_folding_terminals(cx: &mut TestAppContext) {
        let mut h = harness(cx, |ws| {
            ws.spawn_agent("codex", Some("/tmp/soprano"), false).expect("agent");
            ws.create_window(None, None).expect("terminal room");
        });

        assert!(!h.view.read_with(h.cx, |sidebar, _| sidebar.terminals_folded));

        let plus = h.cx.debug_bounds("inbox-new-terminal-room").expect("plus button");
        h.cx.simulate_click(plus.center(), Modifiers::none());
        h.redraw();

        assert!(
            !h.view.read_with(h.cx, |sidebar, _| sidebar.terminals_folded),
            "clicking + should not collapse the Terminals section"
        );
        assert!(
            h.commands
                .borrow()
                .iter()
                .any(|cmd| matches!(cmd, Command::RunBinding(id) if id == "new-tab-direct")),
            "clicking + should dispatch new-tab-direct"
        );

        let header = h.cx.debug_bounds("inbox-section-terminals").expect("terminals header");
        h.cx.simulate_click(header.center(), Modifiers::none());
        h.redraw();

        assert!(
            h.view.read_with(h.cx, |sidebar, _| sidebar.terminals_folded),
            "clicking the Terminals header bar should fold the section"
        );
    }
}
