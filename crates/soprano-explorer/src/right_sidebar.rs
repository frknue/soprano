//! The right sidebar: a T3-style multi-surface drawer hosting `Files`, `Changes`, `History`,
//! and `Subagents` inside one unified card.
//!
//! - Top surface bar: open surface tabs (each closable with `×` or middle-click), a `+`
//!   button opening the surface picker menu, and an expand/restore width button.
//! - Empty launcher: when all surface tabs are closed, shows the centered "Open a surface"
//!   list with clickable rows and single-letter keycaps (`F`, `C`, `H`, `S`).
//! - A panel only reads and watches the disk while the sidebar is open and actively showing it.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, App, Bounds, ClickEvent, Context, DismissEvent, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement,
    Pixels, Point, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Window, canvas,
    div, point, prelude::*, px,
};
use soprano_platform::StateStore;
use soprano_ui::button::IconButton;
use soprano_ui::fonts::size;
use soprano_ui::tooltip::tooltip;
use soprano_ui::{ActiveSopranoTheme, ContextMenu, IconName, MenuItem, SopranoTheme, fill_style, icon};

use crate::chords;
use crate::sidebar::{PanelToggle, RightSidebarState, RightSidebarTab};
use crate::{ChangesPanel, FilesPanel, HistoryPanel, SidebarEvent};

/// The leading edge's grab area.
const HANDLE_WIDTH: f32 = 6.0;
/// Top surface bar height in logical pixels.
const SURFACE_BAR_HEIGHT: f32 = 38.0;

pub struct RightSidebar {
    state: RightSidebarState,
    focus_handle: FocusHandle,
    files: Entity<FilesPanel>,
    changes: Entity<ChangesPanel>,
    history: Entity<HistoryPanel>,
    /// Host-supplied Subagents & Orchestration drawer rendered when [`RightSidebarTab::Subagents`]
    /// is selected.
    subagents_view: Option<AnyView>,
    /// Optional host-configured global shortcuts displayed in the `+` surface picker menu.
    shortcuts: HashMap<RightSidebarTab, String>,
    /// Open `+` surface picker popup menu, anchored below the `+` button.
    add_menu: Option<(Entity<ContextMenu>, Subscription)>,
    /// Last painted bounds of the `+` button so the surface menu anchors directly beneath it.
    add_button_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Window width minus the left sidebar: what a drag may share with the panes.
    available_width: Option<f32>,
    /// The sidebar's right edge in window coordinates while the edge is dragged.
    resizing: Option<Pixels>,
    resize_highlighted: bool,
    /// The focused pane runs on this remote machine: the panels, which read this computer's
    /// disk, give way to a note.
    remote_machine: Option<String>,
    last_working_directory: Option<String>,
    _subscriptions: Vec<Subscription>,
}

impl RightSidebar {
    pub fn new(store: StateStore, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let files = cx.new(|cx| {
            let mut panel = FilesPanel::new(store.clone(), window, cx);
            panel.set_embedded(true);
            panel
        });
        let changes = cx.new(|cx| {
            let mut panel = ChangesPanel::new(window, cx);
            panel.set_embedded(true);
            panel
        });
        let history = cx.new(|cx| {
            let mut panel = HistoryPanel::new(window, cx);
            panel.set_embedded(true);
            panel
        });
        let subscriptions = vec![
            cx.subscribe(&files, |_, _, event: &SidebarEvent, cx| cx.emit(event.clone())),
            cx.subscribe(&changes, |_, _, event: &SidebarEvent, cx| cx.emit(event.clone())),
            cx.subscribe(&history, |_, _, event: &SidebarEvent, cx| cx.emit(event.clone())),
        ];
        let mut sidebar = Self {
            state: RightSidebarState::load(store),
            focus_handle: cx.focus_handle(),
            files,
            changes,
            history,
            subagents_view: None,
            shortcuts: HashMap::new(),
            add_menu: None,
            add_button_bounds: Rc::new(Cell::new(Bounds::default())),
            available_width: None,
            resizing: None,
            resize_highlighted: false,
            remote_machine: None,
            last_working_directory: None,
            _subscriptions: subscriptions,
        };
        sidebar.update_activity(cx);
        sidebar
    }

    pub fn files(&self) -> &Entity<FilesPanel> {
        &self.files
    }

    pub fn changes(&self) -> &Entity<ChangesPanel> {
        &self.changes
    }

    pub fn history(&self) -> &Entity<HistoryPanel> {
        &self.history
    }

    /// Installs the host-owned Subagents & Orchestration drawer shown on [`RightSidebarTab::Subagents`].
    pub fn set_subagents_view(&mut self, view: AnyView, cx: &mut Context<Self>) {
        self.subagents_view = Some(view);
        cx.notify();
    }

    /// Sets formatted shortcut labels shown in the `+` surface picker menu.
    pub fn set_shortcuts(&mut self, shortcuts: HashMap<RightSidebarTab, String>, cx: &mut Context<Self>) {
        if self.shortcuts != shortcuts {
            self.shortcuts = shortcuts;
            cx.notify();
        }
    }

    pub fn tab(&self) -> RightSidebarTab {
        self.state.tab()
    }

    pub fn active_tab(&self) -> Option<RightSidebarTab> {
        self.state.active_tab()
    }

    pub fn open_tabs(&self) -> &[RightSidebarTab] {
        self.state.open_tabs()
    }

    pub fn is_open(&self) -> bool {
        self.state.is_open()
    }

    /// The width while open.
    pub fn width(&self) -> f32 {
        self.state.width()
    }

    /// The width the shell gives the sidebar now (0 while closed).
    pub fn frame_width(&self) -> f32 {
        self.state.frame_width()
    }

    /// Window width minus the left sidebar (`None`: no cap besides the maximum).
    pub fn set_available_width(&mut self, width: Option<f32>) {
        self.available_width = width;
    }

    /// The focused pane's working directory, for all panels (`None` keeps the roots).
    /// Resolves `ExplorerRoot` once and shares it between Files and Changes to avoid duplicate
    /// upward `.git` filesystem walks.
    pub fn set_working_directory(&mut self, cwd: Option<&str>, cx: &mut Context<Self>) {
        let Some(cwd) = cwd else { return };
        if self.last_working_directory.as_deref() == Some(cwd) {
            return;
        }
        self.last_working_directory = Some(cwd.to_owned());
        let root = soprano_files::explorer_root(cwd);
        self.files.update(cx, |files, cx| files.set_working_directory_with_root(cwd, root.clone(), cx));
        self.changes.update(cx, |changes, cx| changes.set_working_directory_with_root(cwd, root, cx));
        self.history.update(cx, |history, cx| history.set_working_directory(Some(cwd), cx));
    }

    /// The remote machine the focused pane runs on (`None`: this computer).
    pub fn set_remote_machine(&mut self, machine: Option<String>, cx: &mut Context<Self>) {
        if self.remote_machine != machine {
            self.remote_machine = machine;
            cx.notify();
        }
    }

    /// Whether the keyboard is in any panel or the empty surface launcher.
    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
            || self.files.read(cx).contains_focus(window, cx)
            || self.changes.read(cx).contains_focus(window, cx)
            || self.history.read(cx).contains_focus(window, cx)
    }

    /// Opens `tab` (adding it to the open surface strip if needed), activates it, and remembers
    /// it; the keyboard moves along when it was in the panel being hidden.
    pub fn select_tab(&mut self, tab: RightSidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.contains_focus(window, cx);
        if !self.state.select_tab(tab) {
            return;
        }
        self.update_activity(cx);
        if had_focus {
            self.focus_active_panel(window, cx);
        }
        cx.notify();
    }

    /// Closes one surface tab. Closing the last open tab shows the "Open a surface" launcher.
    pub fn close_tab(&mut self, tab: RightSidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.contains_focus(window, cx);
        if !self.state.close_tab(tab) {
            return;
        }
        self.update_activity(cx);
        if had_focus {
            self.focus_active_panel(window, cx);
        }
        cx.notify();
    }

    /// Opens or closes the sidebar (remembered). A closing sidebar hands the keyboard back
    /// to the panes ([`SidebarEvent::FocusPane`]).
    pub fn set_open(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.contains_focus(window, cx);
        if !self.state.set_open(open) {
            return;
        }
        if !open {
            self.add_menu = None;
        }
        self.update_activity(cx);
        if !open && had_focus {
            cx.emit(SidebarEvent::FocusPane);
        }
        cx.notify();
    }

    /// ⌘L / the single right-panel toggle button.
    pub fn toggle_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.state.is_open();
        self.set_open(open, window, cx);
    }

    /// ⇧⌘E: opens Files and moves the keyboard into it; pressed again while Files has the
    /// keyboard, hides the sidebar and returns to the panes.
    pub fn toggle_explorer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_tab(RightSidebarTab::Explorer, window, cx);
    }

    /// ⇧⌘G: the same for Changes.
    pub fn toggle_source_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_tab(RightSidebarTab::SourceControl, window, cx);
    }

    /// ⇧⌘H: the same for History (focuses its search input).
    pub fn toggle_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_tab(RightSidebarTab::History, window, cx);
    }

    /// ⇧⌘B: opens Subagents, or hides the sidebar when Subagents is already shown.
    pub fn toggle_subagents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.is_open() && self.state.active_tab() == Some(RightSidebarTab::Subagents) {
            self.set_open(false, window, cx);
        } else {
            self.select_tab(RightSidebarTab::Subagents, window, cx);
            self.set_open(true, window, cx);
        }
    }

    /// Opens and selects the Subagents tab without closing it if it is already visible.
    pub fn open_subagents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.select_tab(RightSidebarTab::Subagents, window, cx);
        self.set_open(true, window, cx);
    }

    fn toggle_tab(&mut self, tab: RightSidebarTab, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.contains_focus(window, cx);
        match self.state.toggle_tab(tab, had_focus) {
            PanelToggle::Hide => {
                self.add_menu = None;
                self.update_activity(cx);
                cx.emit(SidebarEvent::FocusPane);
            }
            PanelToggle::ShowAndFocus => {
                self.update_activity(cx);
                self.focus_active_panel(window, cx);
            }
        }
        cx.notify();
    }

    /// Moves the keyboard into the active surface's primary control (or the empty launcher).
    pub fn focus_active_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.state.active_tab() {
            Some(RightSidebarTab::Explorer) => {
                self.files.update(cx, |files, cx| files.focus_tree(window, cx))
            }
            Some(RightSidebarTab::SourceControl) => {
                self.changes.update(cx, |changes, cx| changes.focus_list(window, cx))
            }
            Some(RightSidebarTab::History) => {
                self.history.update(cx, |history, cx| history.focus_search(window, cx))
            }
            Some(RightSidebarTab::Subagents) => {}
            None => window.focus(&self.focus_handle, cx),
        }
    }

    fn update_activity(&mut self, cx: &mut Context<Self>) {
        let open = self.state.is_open();
        let active = self.state.active_tab();
        self.files
            .update(cx, |files, cx| files.set_active(open && active == Some(RightSidebarTab::Explorer), cx));
        self.changes.update(cx, |changes, cx| {
            changes.set_active(open && active == Some(RightSidebarTab::SourceControl), cx)
        });
        self.history.update(cx, |history, cx| {
            history.set_active(open && active == Some(RightSidebarTab::History), cx)
        });
    }

    /// Double-clicking the edge restores the default width.
    pub fn reset_width(&mut self, cx: &mut Context<Self>) {
        self.state.reset_width(self.available_width);
        cx.notify();
    }

    /// Toggles between normal width and expanded width.
    pub fn toggle_expand(&mut self, cx: &mut Context<Self>) {
        if self.state.toggle_expand(self.available_width) {
            cx.notify();
        }
    }

    /// Opens (or dismisses) the `+` surface picker dropdown anchored beneath the `+` button.
    pub fn toggle_surface_menu(
        &mut self,
        fallback_position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.add_menu.take().is_some() {
            cx.notify();
            return;
        }
        let bounds = self.add_button_bounds.get();
        let gap = cx.soprano_theme().z(4.);
        let position = if f32::from(bounds.size.width) > 0.0 && f32::from(bounds.size.height) > 0.0 {
            point(bounds.left(), bounds.bottom() + gap)
        } else {
            fallback_position
        };
        let active = self.state.active_tab();
        let weak = cx.entity().downgrade();
        let items: Vec<MenuItem> = RightSidebarTab::ALL
            .into_iter()
            .map(|tab| {
                let entity = weak.clone();
                let shortcut =
                    self.shortcuts.get(&tab).cloned().unwrap_or_else(|| tab.shortcut_key().to_owned());
                MenuItem::new(tab.card_title())
                    .icon(surface_icon(tab))
                    .shortcut(shortcut)
                    .checked(active == Some(tab))
                    .on_select(move |window, cx| {
                        let _ = entity.update(cx, |this, cx| {
                            this.select_tab(tab, window, cx);
                            this.focus_active_panel(window, cx);
                        });
                    })
            })
            .collect();
        let menu = ContextMenu::new(position, items, window, cx);
        menu.update(cx, |menu, _| menu.set_width(210.0));
        let subscription = cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.add_menu = None;
            cx.notify();
        });
        self.add_menu = Some((menu, subscription));
        cx.notify();
    }

    fn drag_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(right) = self.resizing else { return };
        let proposed = f32::from(right - x) / cx.soprano_theme().zoom();
        if self.state.drag_width(proposed, self.available_width) {
            cx.notify();
        }
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.resizing.take().is_some() {
            self.state.save_width();
            self.resize_highlighted = false;
            cx.notify();
        }
    }

    fn handle_launcher_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !chords::is_plain(&event.keystroke.modifiers) {
            return;
        }
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(SidebarEvent::FocusPane);
            return;
        }
        if let Some(tab) = RightSidebarTab::from_shortcut_key(&event.keystroke.key) {
            cx.stop_propagation();
            self.select_tab(tab, window, cx);
            self.focus_active_panel(window, cx);
        }
    }

    fn render_surface_bar(&self, t: &SopranoTheme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.state.active_tab();
        let hover = t.hover;
        let menu_open = self.add_menu.is_some();

        let tabs: Vec<AnyElement> = self
            .state
            .open_tabs()
            .iter()
            .copied()
            .map(|tab| {
                let is_active = active == Some(tab);
                let title = tab.card_title();
                let tab_id = SharedString::from(format!("right-surface-tab-{}", tab.raw_value()));
                let close_id = SharedString::from(format!("right-surface-close-{}", tab.raw_value()));
                div()
                    .id(tab_id.clone())
                    .debug_selector(move || tab_id.to_string())
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(t.z(5.))
                    .h(t.z(26.))
                    .pl(t.z(8.))
                    .pr(t.z(5.))
                    .rounded(t.z(6.))
                    .border_1()
                    .border_color(if is_active { t.border } else { gpui::transparent_black() })
                    .bg(if is_active { t.raised } else { gpui::transparent_black() })
                    .text_size(t.z(size::META))
                    .font_weight(if is_active { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if is_active { t.foreground } else { t.muted })
                    .cursor_pointer()
                    .when(!is_active, |el| el.hover(move |s| s.bg(hover)))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(tab, window, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_tab(tab, window, cx);
                    }))
                    .child(icon(surface_icon(tab)).size(13.).color(if is_active {
                        t.foreground
                    } else {
                        t.muted
                    }))
                    .child(title)
                    .child(
                        div()
                            .id(close_id.clone())
                            .debug_selector(move || close_id.to_string())
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .size(t.z(16.))
                            .rounded(t.z(4.))
                            .hover(move |s| s.bg(hover))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close_tab(tab, window, cx);
                            }))
                            .child(icon(IconName::X).size(10.).color(t.dim)),
                    )
                    .into_any_element()
            })
            .collect();

        let add_bounds = self.add_button_bounds.clone();
        let add_button = div()
            .id("right-surface-add")
            .debug_selector(|| "right-surface-add".into())
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(t.z(26.))
            .rounded(t.z(6.))
            .border_1()
            .border_color(if menu_open { t.input } else { t.border })
            .bg(if menu_open { t.selected } else { gpui::transparent_black() })
            .cursor_pointer()
            .when(!menu_open, |el| el.hover(move |s| s.bg(hover)))
            .tooltip(tooltip("Open a surface"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                this.toggle_surface_menu(event.position(), window, cx);
            }))
            .child(
                canvas(
                    move |bounds, _, _| {
                        add_bounds.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .child(icon(IconName::Plus).size(14.).color(if menu_open { t.foreground } else { t.muted }));

        let expanded = self.state.is_expanded();
        let expand_button = IconButton::new(
            "right-surface-expand",
            if expanded { IconName::Minimize2 } else { IconName::Maximize2 },
        )
        .icon_size(13.)
        .tooltip(if expanded { "Restore panel width" } else { "Expand panel" })
        .on_click(cx.listener(|this, _, _, cx| this.toggle_expand(cx)));

        div()
            .id("right-surface-bar")
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap(t.z(4.))
            .h(t.z(SURFACE_BAR_HEIGHT))
            .px(t.z(8.))
            .bg(t.chrome)
            .border_b_1()
            .border_color(t.border)
            .child(
                div()
                    .id("right-surface-tabs")
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(t.z(4.))
                    .overflow_x_scroll()
                    .children(tabs)
                    .child(add_button),
            )
            .child(div().flex().flex_row().flex_none().items_center().gap(t.z(2.)).child(expand_button))
    }

    fn render_empty_launcher(&self, t: &SopranoTheme, cx: &mut Context<Self>) -> AnyElement {
        let hover = t.hover;
        let rows: Vec<AnyElement> = RightSidebarTab::ALL
            .into_iter()
            .map(|tab| {
                let row_id = SharedString::from(format!("right-surface-launch-{}", tab.raw_value()));
                div()
                    .id(row_id.clone())
                    .debug_selector(move || row_id.to_string())
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(t.z(10.))
                    .h(t.z(34.))
                    .px(t.z(10.))
                    .rounded(t.z(7.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_tab(tab, window, cx);
                        this.focus_active_panel(window, cx);
                    }))
                    .child(icon(surface_icon(tab)).size(15.).color(t.muted))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(t.z(size::UI))
                            .text_color(t.foreground)
                            .child(tab.card_title()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .h(t.z(22.))
                            .min_w(t.z(22.))
                            .px(t.z(6.))
                            .rounded(t.z(5.))
                            .bg(t.raised)
                            .border_1()
                            .border_color(t.border)
                            .text_size(t.z(size::SMALL))
                            .text_color(t.muted)
                            .child(tab.shortcut_key()),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .id("right-surface-launcher")
            .debug_selector(|| "right-surface-launcher".into())
            .key_context("RightSurfaceLauncher")
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_center()
            .justify_center()
            .px(t.z(20.))
            .on_key_down(cx.listener(Self::handle_launcher_key))
            .child(
                div()
                    .mb(t.z(14.))
                    .text_size(t.z(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.foreground)
                    .child("Open a surface"),
            )
            .child(div().flex().flex_col().w_full().max_w(t.z(220.)).gap(t.z(2.)).children(rows))
            .into_any_element()
    }
}

fn surface_icon(tab: RightSidebarTab) -> IconName {
    match tab {
        RightSidebarTab::Explorer => IconName::Files,
        RightSidebarTab::SourceControl => IconName::Changes,
        RightSidebarTab::History => IconName::Clock,
        RightSidebarTab::Subagents => IconName::SUBAGENT,
    }
}

impl Render for RightSidebar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.soprano_theme().clone();
        if !self.state.is_open() {
            return div().into_any_element();
        }
        let body: AnyElement = match (&self.remote_machine, self.state.active_tab()) {
            (_, None) => self.render_empty_launcher(&t, cx),
            (_, Some(RightSidebarTab::Subagents)) => match &self.subagents_view {
                Some(view) => div().flex_1().min_h_0().w_full().child(view.clone()).into_any_element(),
                None => div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(crate::ui::empty_state(&t, "No subagents panel attached."))
                    .into_any_element(),
            },
            (Some(machine), Some(tab)) => {
                let note = if tab == RightSidebarTab::History {
                    format!(
                        "Not available on {machine}\nSession History indexes transcripts on this computer."
                    )
                } else {
                    format!("Not available on {machine}\nFiles and Changes show this computer's folders.")
                };
                div().flex_1().min_h_0().w_full().child(crate::ui::empty_state(&t, &note)).into_any_element()
            }
            (None, Some(RightSidebarTab::Explorer)) => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.files.clone().cached(fill_style()))
                .into_any_element(),
            (None, Some(RightSidebarTab::SourceControl)) => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.changes.clone().cached(fill_style()))
                .into_any_element(),
            (None, Some(RightSidebarTab::History)) => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.history.clone().cached(fill_style()))
                .into_any_element(),
        };

        let card = crate::ui::card(&t)
            .child(self.render_surface_bar(&t, cx))
            .child(body)
            .children(self.add_menu.as_ref().map(|(menu, _)| menu.clone()));

        let highlight = if self.resize_highlighted { t.input } else { gpui::transparent_black() };
        let entity = cx.entity().downgrade();
        let resizing = self.resizing.is_some();
        div()
            .relative()
            .h_full()
            .w(t.z(self.state.width()))
            .child(card)
            .child(
                div()
                    .id("right-sidebar-resize-handle")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(-t.z(HANDLE_WIDTH + 1.))
                    .w(t.z(HANDLE_WIDTH))
                    .cursor_col_resize()
                    .child(div().absolute().top_0().bottom_0().right(px(0.)).w(px(1.)).bg(highlight))
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if this.resizing.is_none() {
                            this.resize_highlighted = *hovered;
                            cx.notify();
                        }
                    }))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if event.click_count >= 2 {
                                this.reset_width(cx);
                                return;
                            }
                            let zoom = cx.soprano_theme().zoom();
                            // The sidebar's right edge stays put while its leading edge moves.
                            this.resizing = Some(event.position.x + px(this.state.width() * zoom));
                            this.resize_highlighted = true;
                            cx.notify();
                        }),
                    ),
            )
            .when(resizing, |sidebar| {
                // While dragging, follow the pointer anywhere in the window.
                sidebar.child(
                    canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let moved = entity.clone();
                            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                                if phase.bubble() {
                                    moved.update(cx, |this, cx| this.drag_to(event.position.x, cx)).ok();
                                }
                            });
                            let released = entity.clone();
                            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                if phase.bubble() {
                                    released.update(cx, |this, cx| this.end_resize(cx)).ok();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    use super::*;

    fn sidebar(cx: &mut TestAppContext) -> (Entity<RightSidebar>, VisualTestContext) {
        cx.update(soprano_ui::init_for_tests);
        let store = StateStore::in_memory();
        let window = cx.add_window(move |window, cx| RightSidebar::new(store, window, cx));
        let view = window.root(cx).unwrap();
        let cx = VisualTestContext::from_window(*window, cx);
        (view, cx)
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let at = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is drawn")).center();
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn plus_menu_opens_surfaces_and_closing_the_last_tab_shows_the_launcher(cx: &mut TestAppContext) {
        let (view, mut cx) = sidebar(cx);
        cx.simulate_resize(gpui::size(px(420.), px(640.)));
        cx.read(|cx| {
            let s = view.read(cx);
            assert!(s.is_open());
            assert_eq!(s.open_tabs(), &[RightSidebarTab::Explorer]);
            assert_eq!(s.active_tab(), Some(RightSidebarTab::Explorer));
        });

        // Open Changes via the `+` surface picker dropdown.
        click(&mut cx, "right-surface-add");
        click(&mut cx, "menu-item-Changes");
        cx.read(|cx| {
            let s = view.read(cx);
            assert_eq!(s.open_tabs(), &[RightSidebarTab::Explorer, RightSidebarTab::SourceControl]);
            assert_eq!(s.active_tab(), Some(RightSidebarTab::SourceControl));
        });

        // Close both tabs to reach the empty "Open a surface" launcher.
        click(&mut cx, "right-surface-close-sourceControl");
        click(&mut cx, "right-surface-close-explorer");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("right-surface-launcher").is_some());
        cx.read(|cx| assert_eq!(view.read(cx).active_tab(), None));

        // Clicking a row in "Open a surface" opens that surface immediately.
        click(&mut cx, "right-surface-launch-subagents");
        cx.read(|cx| {
            let s = view.read(cx);
            assert_eq!(s.open_tabs(), &[RightSidebarTab::Subagents]);
            assert_eq!(s.active_tab(), Some(RightSidebarTab::Subagents));
        });
    }

    #[gpui::test]
    fn launcher_shortcut_key_opens_the_matching_surface(cx: &mut TestAppContext) {
        let (view, mut cx) = sidebar(cx);
        cx.simulate_resize(gpui::size(px(420.), px(640.)));
        cx.update(|window, cx| {
            view.update(cx, |s, cx| {
                s.close_tab(RightSidebarTab::Explorer, window, cx);
                s.focus_active_panel(window, cx);
            });
        });
        cx.simulate_keystrokes("h");
        cx.run_until_parked();
        cx.read(|cx| {
            let s = view.read(cx);
            assert_eq!(s.active_tab(), Some(RightSidebarTab::History));
            assert_eq!(s.open_tabs(), &[RightSidebarTab::History]);
        });
    }
}
