//! The 52 px unified Thread Header (and 38 px full-viewport Zen Return Bar) for the Unfolding
//! Thread layout: replaces stacked window/layout tab rows with Soprano Agents' calm header while
//! keeping terminals, splits, full-viewport Neovim, and the right inspector one click away.

use std::time::{Duration, SystemTime};

use gpui::{
    App, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Render,
    SharedString, StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder,
};
use soprano_explorer::RightSidebar;
use soprano_model::{CommandOutcome, Workspace, terminal_title};
use soprano_types::{AgentCatalog, AgentStatus};
use soprano_ui::live_time::TickCadence;
use soprano_ui::status::{StatusClock, StatusPill, StatusPillSpec};
use soprano_ui::tooltip::tooltip;
use soprano_ui::{
    ActiveSopranoTheme, ContextMenu, Icon, IconButton, IconName, MenuItem, Monogram, SopranoTheme, icon,
};

use crate::shell::{CloseTarget, Command, Shell, dispatch};
use crate::window_chrome::{self, WindowButtons};
use crate::workspace::WorkspaceHandle;

/// Height of the unified thread header (matches Soprano Agents' 52 px top band).
pub const THREAD_HEADER_HEIGHT: f32 = 52.0;
/// Height of the slim full-viewport zen return bar (clears macOS traffic lights comfortably).
pub const ZEN_BAR_HEIGHT: f32 = 38.0;

pub struct ThreadHeader {
    workspace: WorkspaceHandle,
    shell: Entity<Shell>,
    right_sidebar: Entity<RightSidebar>,
    _subscriptions: Vec<Subscription>,
}

fn with_shortcut(label: &str, shell: &Shell, binding_ids: &[&str]) -> String {
    let caps = shell.shortcut(binding_ids);
    if caps.is_empty() { label.to_owned() } else { format!("{label} ({})", caps.join(" ")) }
}

impl ThreadHeader {
    pub fn new(
        workspace: WorkspaceHandle,
        shell: Entity<Shell>,
        right_sidebar: Entity<RightSidebar>,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.observe(&workspace.model, |_, _, cx| cx.notify()),
            cx.observe(&shell, |_, _, cx| cx.notify()),
            cx.observe(&right_sidebar, |_, _, cx| cx.notify()),
            cx.observe_global::<SopranoTheme>(|_, cx| cx.notify()),
        ];
        Self { workspace, shell, right_sidebar, _subscriptions: subscriptions }
    }

    fn overflow_menu(&self, cx: &App) -> Vec<MenuItem> {
        let ws = self.workspace.read(cx);
        let shell_ref = self.shell.read(cx);
        let active_pane = ws.pane(ws.active_pane_id());
        let active_tab = active_pane.and_then(|p| p.active_tab());
        let can_toggle_chat = active_tab.is_some_and(|tab| {
            tab.remote.is_none()
                && tab.agent.as_ref().is_some_and(|agent| soprano_model::chat_supports(&agent.profile_id))
        });
        let is_chat = active_tab.is_some_and(|tab| tab.is_chat());

        let can_settle = ws
            .active_window()
            .map(|w| w.active_tab().id.as_str())
            .and_then(|id| ws.primary_agent_in_room(id))
            .and_then(|t| ws.tab(&t.pane_id, &t.tab_id))
            .is_some_and(|tab| tab.pane_type == soprano_model::PaneType::Agent && tab.remote.is_none());

        let cmd = |title: String, command: Command| {
            let shell = self.shell.clone();
            MenuItem::new(title).on_select(move |_, cx| dispatch(&shell, command.clone(), cx))
        };

        let mut items = Vec::new();
        if can_settle {
            items.push(cmd(
                with_shortcut("Settle Thread", shell_ref, &["settle-thread"]),
                Command::SettleThread(None),
            ));
            items.push(MenuItem::separator());
        }
        items.extend([
            cmd(
                with_shortcut("Toggle Room Terminal", shell_ref, &["toggle-terminal"]),
                Command::ToggleTerminal,
            ),
            cmd(
                with_shortcut("New Terminal Beside", shell_ref, &["new-terminal"]),
                Command::NewTerminalBeside,
            ),
            cmd(
                with_shortcut("Fullscreen Terminal", shell_ref, &["maximize-terminal"]),
                Command::MaximizeTerminal,
            ),
            MenuItem::separator(),
        ]);
        if can_toggle_chat {
            let label = if is_chat { "Switch to Terminal CLI" } else { "Switch to Chat UI" };
            items.push(cmd(
                with_shortcut(label, shell_ref, &["toggle-chat-ui"]),
                Command::ToggleChatUi { pane_id: None, tab_id: None },
            ));
            items.push(MenuItem::separator());
        }
        items.extend([
            cmd(
                with_shortcut("Workspace Overview…", shell_ref, &["workspace-overview"]),
                Command::OpenWorkspaceOverview,
            ),
            cmd(with_shortcut("Agents Window", shell_ref, &["agent-dashboard"]), Command::ToggleDashboard),
            MenuItem::separator(),
            cmd("Open in VS Code".into(), Command::OpenInVsCode),
            cmd("Open in Soprano Git".into(), Command::OpenInSopranoGit),
            MenuItem::separator(),
            cmd("Close Room".into(), Command::Close(CloseTarget::ActiveLayoutTab)),
        ]);
        items
    }

    fn render_zen_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell_ref = self.shell.read(cx);
        let hide_bar = shell_ref.settings.hide_window_bar;
        let leading_inset = window_chrome::traffic_light_inset(window, hide_bar).unwrap_or(14.0);
        let window_buttons = window_chrome::shows_window_buttons(hide_bar);
        let restore_tip = with_shortcut("Restore previous layout", shell_ref, &["maximize-terminal"]);

        let ws = self.workspace.read(cx);
        let (project, title) = room_project_and_title(ws);
        let label = if project.is_empty() || project.eq_ignore_ascii_case(&title) {
            title
        } else {
            format!("{project} / {title}")
        };
        let urgent_count = urgent_agent_count(ws);

        let exit_shell = self.shell.clone();
        let restore_shell = self.shell.clone();
        let urgent_shell = self.shell.clone();
        let hover = theme.hover;
        let failed = theme.failed;

        window_chrome::window_drag_region(div().id("zen-return-bar"))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(z(ZEN_BAR_HEIGHT))
            .pl(z(leading_inset))
            .pr(z(if window_buttons { 0.0 } else { 10.0 }))
            .gap(z(8.0))
            .bg(theme.chrome)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .id("zen-back-button")
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(z(5.0))
                    .h(z(24.0))
                    .px(z(7.0))
                    .rounded(z(6.0))
                    .min_w_0()
                    .cursor_pointer()
                    .text_size(z(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.foreground)
                    .hover(move |s| s.bg(hover))
                    .tooltip(tooltip(restore_tip.clone()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| dispatch(&exit_shell, Command::ExitZenMode, cx))
                    .child(icon(IconName::ChevronLeft).size(13.0).color(theme.muted))
                    .child(div().min_w_0().truncate().child(SharedString::from(label))),
            )
            .child(div().flex_1())
            .when(urgent_count > 0, |bar| {
                let text = format!("{urgent_count} need you");
                bar.child(
                    div()
                        .id("zen-urgent-pill")
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(z(5.0))
                        .h(z(22.0))
                        .px(z(8.0))
                        .rounded(z(999.0))
                        .cursor_pointer()
                        .bg(failed.opacity(0.16))
                        .border_1()
                        .border_color(failed.opacity(0.35))
                        .text_size(z(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(failed)
                        .hover(move |s| s.bg(failed.opacity(0.24)))
                        .tooltip(tooltip("Jump to agent needing attention"))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| dispatch(&urgent_shell, Command::JumpToUrgentAgent, cx))
                        .child(div().size(z(6.0)).rounded(z(999.0)).bg(failed))
                        .child(text),
                )
            })
            .child(
                IconButton::new("zen-restore-button", IconName::Minimize2)
                    .tooltip(restore_tip)
                    .on_click(move |_, _, cx| dispatch(&restore_shell, Command::ExitZenMode, cx)),
            )
            .when(window_buttons, |bar| bar.child(WindowButtons))
    }

    fn render_thread_header(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = SystemTime::now();
        let mut clock = std::mem::take(cx.default_global::<StatusClock>());
        let ws = self.workspace.read(cx);
        let (project, title) = room_project_and_title(ws);
        let active_layout_tab_id = ws.active_window().map(|w| w.active_tab().id.clone());
        let room_info = active_layout_tab_id.as_deref().and_then(|id| ws.room_terminal_info(id));
        let active_pane_id = ws.active_pane_id().to_owned();
        let active_is_terminal = ws.is_plain_terminal_pane(&active_pane_id);
        let active_is_terminal_surface = ws.is_terminal_surface_pane(&active_pane_id);
        let leaf_count = ws.layout().map_or(0, |l| l.leaf_count());
        let (agent_pill, tick_cadence) = active_layout_tab_id
            .as_deref()
            .and_then(|tab_id| {
                let target = ws.primary_agent_in_room(tab_id)?;
                let agent = ws.agent(&target.pane_id, &target.tab_id)?;
                let since = clock.since(&agent.id, agent.status, agent.started_at, now);
                let pill = StatusPillSpec::of(
                    agent.status,
                    agent.waiting_reason,
                    (agent.status == AgentStatus::Running).then_some(since),
                );
                let cadence = if agent.status == AgentStatus::Running {
                    let elapsed = now.duration_since(since).unwrap_or_default();
                    Some(if elapsed < Duration::from_secs(60) {
                        TickCadence::Second
                    } else {
                        TickCadence::Minute
                    })
                } else {
                    None
                };
                Some((pill, cadence))
            })
            .unwrap_or((None, None));
        let primary_agent = active_layout_tab_id.as_deref().and_then(|id| ws.primary_agent_in_room(id));
        let has_agent = primary_agent.is_some();
        let settle_target = primary_agent.filter(|t| {
            ws.tab(&t.pane_id, &t.tab_id)
                .is_some_and(|tab| tab.pane_type == soprano_model::PaneType::Agent && tab.remote.is_none())
        });
        *cx.default_global::<StatusClock>() = clock;

        if let Some(cadence) = tick_cadence {
            soprano_ui::live_time::tick_with_cadence("thread-header-time", cadence, window, cx);
        }

        let theme = cx.soprano_theme();
        let z = |v: f32| theme.z(v);
        let shell_ref = self.shell.read(cx);
        let sidebar_visible = shell_ref.sidebar_visible;
        let hide_bar = shell_ref.settings.hide_window_bar;
        let leading_inset = if !sidebar_visible {
            window_chrome::traffic_light_inset(window, hide_bar).unwrap_or(14.0)
        } else {
            16.0
        };
        let window_buttons = window_chrome::shows_window_buttons(hide_bar);
        let right_open = self.right_sidebar.read(cx).is_open();

        let term_count = room_info.as_ref().map_or(0, |i| i.terminal_count);
        let term_outcome = room_info.as_ref().and_then(|i| i.outcome);
        let term_unfolded = room_info.as_ref().is_some_and(|i| i.terminal_count > 0 && !i.is_tucked);
        let show_maximize = term_count > 0 || active_is_terminal_surface;

        let sidebar_tip = with_shortcut("Show Sidebar", shell_ref, &["toggle-sidebar"]);
        let settle_tip = with_shortcut("Settle thread", shell_ref, &["settle-thread"]);
        let split_tip = with_shortcut("New Terminal Beside", shell_ref, &["new-terminal"]);
        let max_tip = with_shortcut("Fullscreen Terminal", shell_ref, &["maximize-terminal"]);
        let right_tip = with_shortcut(
            "Toggle Inspector — Files, Changes, History, Subagents",
            shell_ref,
            &["toggle-right-sidebar"],
        );
        let term_action_label = match term_outcome {
            Some(CommandOutcome::Running) => "Terminal running — toggle terminal",
            Some(CommandOutcome::Succeeded) => "Last command succeeded — toggle terminal",
            Some(CommandOutcome::Failed) => "Last command failed — toggle terminal",
            Some(CommandOutcome::Finished) => "Command finished — toggle terminal",
            None if !has_agent && leaf_count <= 1 => "Split terminal below",
            None if !has_agent => "Focus room terminal",
            None if term_unfolded && active_is_terminal => "Tuck terminal away",
            None if term_unfolded => "Focus room terminal",
            None if term_count > 0 => "Unfold room terminal",
            None => "Open terminal below",
        };
        let term_tooltip = with_shortcut(term_action_label, shell_ref, &["toggle-terminal"]);

        let sidebar_shell = self.shell.clone();
        let settle_shell = self.shell.clone();
        let term_shell = self.shell.clone();
        let split_shell = self.shell.clone();
        let max_shell = self.shell.clone();
        let right_shell = self.shell.clone();
        let menu_shell = self.shell.clone();
        let this = cx.entity().downgrade();

        let hover = theme.hover;
        let raised = theme.raised;
        let border = theme.border;
        let muted = theme.muted;
        let fg = theme.foreground;
        let term_bg = if term_unfolded { raised } else { gpui::transparent_black() };

        let term_badge: Option<(SharedString, gpui::Hsla)> = match term_outcome {
            Some(CommandOutcome::Running) => Some(("●".into(), theme.running_command)),
            Some(CommandOutcome::Succeeded) => Some(("✓".into(), theme.done)),
            Some(CommandOutcome::Failed) => Some(("✗".into(), theme.failed)),
            Some(CommandOutcome::Finished) => Some(("•".into(), theme.accent)),
            None => None,
        };

        let show_project = !project.is_empty() && !project.eq_ignore_ascii_case(&title);

        window_chrome::window_drag_region(div().id("thread-header"))
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .h(z(THREAD_HEADER_HEIGHT))
            .pl(z(leading_inset))
            .pr(z(if window_buttons { 0.0 } else { 12.0 }))
            .gap(z(8.0))
            .bg(theme.background)
            .border_b_1()
            .border_color(border)
            .when(!sidebar_visible, |row| {
                row.child(
                    IconButton::new("thread-header-sidebar", IconName::Sidebar)
                        .tooltip(sidebar_tip)
                        .on_click(move |_, _, cx| dispatch(&sidebar_shell, Command::ToggleSidebar, cx)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .gap(z(8.0))
                    .child(if has_agent {
                        Monogram::new(if project.is_empty() { title.clone() } else { project.clone() })
                            .size(20.0)
                            .into_any_element()
                    } else {
                        Icon::new(IconName::Terminal).size(15.0).color(muted).into_any_element()
                    })
                    .when(show_project, |row| {
                        row.child(
                            div()
                                .min_w_0()
                                .max_w(z(150.0))
                                .truncate()
                                .text_size(z(13.0))
                                .text_color(muted)
                                .child(SharedString::from(project)),
                        )
                        .child(div().flex_none().text_size(z(13.0)).text_color(theme.dim).child("/"))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(z(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .child(SharedString::from(title)),
                    )
                    .when_some(agent_pill, |row, pill| {
                        row.child(div().flex_none().child(StatusPill::new(Some(pill)).now(now)))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(z(4.0))
                    .when_some(settle_target, |row, target| {
                        row.child(
                            IconButton::new("thread-header-settle", IconName::CircleCheck)
                                .tooltip(settle_tip)
                                .on_click(move |_, _, cx| {
                                    dispatch(&settle_shell, Command::SettleThread(Some(target.clone())), cx)
                                }),
                        )
                    })
                    .child(
                        div()
                            .id("thread-header-terminal")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(z(5.0))
                            .h(z(26.0))
                            .px(z(8.0))
                            .rounded(z(6.0))
                            .bg(term_bg)
                            .when(term_unfolded, |el| el.border_1().border_color(border))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(tooltip(term_tooltip))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| dispatch(&term_shell, Command::ToggleTerminal, cx))
                            .child(Icon::new(IconName::Terminal).size(14.0).color(if term_unfolded {
                                fg
                            } else {
                                muted
                            }))
                            .when(term_count > 0, |btn| {
                                btn.child(
                                    div()
                                        .text_size(z(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(if term_unfolded { fg } else { muted })
                                        .child(term_count.to_string()),
                                )
                            })
                            .when_some(term_badge, |btn, (glyph, color)| {
                                btn.child(
                                    div()
                                        .text_size(z(10.5))
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(color)
                                        .child(glyph),
                                )
                            }),
                    )
                    .child(
                        IconButton::new("thread-header-split-beside", IconName::SplitRight)
                            .tooltip(split_tip)
                            .on_click(move |_, _, cx| dispatch(&split_shell, Command::NewTerminalBeside, cx)),
                    )
                    .when(show_maximize, |row| {
                        row.child(
                            IconButton::new("thread-header-zen", IconName::Maximize2)
                                .tooltip(max_tip)
                                .on_click(move |_, _, cx| {
                                    dispatch(&max_shell, Command::MaximizeTerminal, cx)
                                }),
                        )
                    })
                    .child(
                        IconButton::new("thread-header-right-sidebar", IconName::PanelRight)
                            .color(if right_open { fg } else { muted })
                            .tooltip(right_tip)
                            .on_click(move |_, _, cx| {
                                dispatch(&right_shell, Command::ToggleRightSidebar, cx)
                            }),
                    )
                    .child(
                        IconButton::new("thread-header-overflow", IconName::Ellipsis)
                            .tooltip("Room Actions")
                            .on_click(move |event, window, cx| {
                                let Ok(items) = this.read_with(cx, |header, cx| header.overflow_menu(cx))
                                else {
                                    return;
                                };
                                let menu = ContextMenu::new(event.position(), items, window, cx);
                                menu_shell.update(cx, |shell, cx| shell.show_popup(menu, window, cx));
                            }),
                    ),
            )
            .when(window_buttons, |bar| bar.child(WindowButtons))
    }
}

impl Render for ThreadHeader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shell.read(cx).zen_mode {
            self.render_zen_bar(window, cx).into_any_element()
        } else {
            self.render_thread_header(window, cx).into_any_element()
        }
    }
}

/// Returns `(project_name, thread_or_process_title)` for the active room.
fn room_project_and_title(ws: &Workspace) -> (String, String) {
    let Some(window) = ws.active_window() else {
        return (String::new(), "Soprano".into());
    };
    let project = window.title.clone();
    let active_layout_tab_id = window.active_tab().id.as_str();
    let tab = ws
        .primary_agent_in_room(active_layout_tab_id)
        .and_then(|target| ws.tab(&target.pane_id, &target.tab_id))
        .or_else(|| ws.pane(ws.active_pane_id()).and_then(|p| p.active_tab()));
    let Some(tab) = tab else {
        return (project.clone(), project);
    };
    let agent_name =
        tab.agent.as_ref().and_then(|a| AgentCatalog::shared().profile(&a.profile_id)).map(|p| p.name);
    let title = terminal_title::display(
        &tab.title,
        tab.effective_working_directory().as_deref(),
        agent_name.as_deref(),
    );
    (project, title)
}

/// Counts agents across the workspace that currently need attention (waiting, approval, or error).
pub fn urgent_agent_count(ws: &Workspace) -> usize {
    ws.agent_dashboard_entries()
        .into_iter()
        .filter(|entry| {
            entry.needs_attention || matches!(entry.status, AgentStatus::Error | AgentStatus::Waiting)
        })
        .count()
}
