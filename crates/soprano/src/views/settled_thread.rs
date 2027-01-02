//! Read-only preview of a settled agent thread: matches the 52 px Thread Header + centered
//! chat timeline lane without spawning any child process, and includes a floating reply
//! composer that automatically un-settles, resumes the conversation, and sends the message.

use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use gpui_component::input::{Enter, Textarea, TextareaState};
use soprano_agents::{AgentTranscriptSource, ChatThread};
use soprano_chat_ui::composer::EDITOR_LINE_HEIGHT;
use soprano_chat_ui::timeline_view::{TimelineEvent, TimelineView};
use soprano_chat_ui::{TimelineSource, TranscriptSource};
use soprano_model::SettledThread;
use soprano_ui::status::{StatusPill, StatusPillSpec};
use soprano_ui::tooltip::tooltip;
use soprano_ui::{ActiveSopranoTheme, Icon, IconButton, IconName, Monogram, SopranoTheme, fill_style, icon};

use crate::shell::{Command, Shell, dispatch};
use crate::views::thread_header::THREAD_HEADER_HEIGHT;
use crate::window_chrome::{self, WindowButtons};

fn with_shortcut(label: &str, shell: &Shell, binding_ids: &[&str]) -> String {
    let caps = shell.shortcut(binding_ids);
    if caps.is_empty() { label.to_owned() } else { format!("{label} ({})", caps.join(" ")) }
}

pub struct SettledThreadView {
    thread: SettledThread,
    shell: Entity<Shell>,
    transcript_source: Rc<TranscriptSource>,
    timeline: Entity<TimelineView>,
    editor: Entity<TextareaState>,
    focus: FocusHandle,
    _load_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Focusable for SettledThreadView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl SettledThreadView {
    pub fn new(
        thread: SettledThread,
        shell: Entity<Shell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let transcript_source = TranscriptSource::new();
        transcript_source.set(ChatThread::default(), "Loading transcript…");
        let agent_name = thread.profile_name.clone();
        let timeline = cx.new(|cx| {
            let source: Rc<dyn TimelineSource> = transcript_source.clone();
            let mut timeline = TimelineView::new(source, agent_name, window, cx);
            timeline.set_detailed(false, cx);
            timeline.set_can_paste_to_terminal(false);
            timeline
        });
        let editor = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, soprano_chat_ui::composer::EDITOR_MAX_LINES)
                .placeholder("Reply to reopen this thread…")
        });
        let subscriptions = vec![
            cx.observe(&shell, |_, _, cx| cx.notify()),
            cx.observe_global::<SopranoTheme>(|_, cx| cx.notify()),
            cx.subscribe_in(&timeline, window, |this, _, event: &TimelineEvent, window, cx| {
                if let TimelineEvent::QuoteRequested(text) = event {
                    let quoted = text.lines().map(|line| format!("> {line}")).collect::<Vec<_>>().join("\n");
                    this.editor.update(cx, |editor, cx| {
                        let current = editor.value().to_string();
                        let next = if current.trim().is_empty() {
                            format!("{quoted}\n\n")
                        } else {
                            format!("{current}\n{quoted}\n\n")
                        };
                        editor.set_value(next, window, cx);
                    });
                    let handle = this.editor.focus_handle(cx);
                    window.focus(&handle, cx);
                }
            }),
        ];

        // Load the on-disk transcript asynchronously so clicking a settled row never blocks UI.
        let profile_id = thread.profile_id.clone();
        let conversation = thread.conversation.clone();
        let fallback_note = thread.last_message.clone();
        let home = soprano_platform::paths::home_dir();
        let load_task = cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    let source = AgentTranscriptSource::new(&profile_id, Some(&conversation))?;
                    let mut reader = source.make_reader(&home);
                    let timeline = reader.read_appended()?;
                    Some(ChatThread::from_transcript(&timeline, false))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                match loaded {
                    Some(chat_thread) if !chat_thread.turns.is_empty() => {
                        this.transcript_source.set(chat_thread, "");
                    }
                    _ => {
                        let empty = match fallback_note.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            Some(last) => format!(
                                "Transcript file not found on disk.\n\nLast message: {last}\n\nReply below or click Reopen to resume this conversation."
                            ),
                            None => "Reply below or click Reopen to resume this conversation.".to_owned(),
                        };
                        this.transcript_source.set(ChatThread::default(), empty);
                    }
                }
                this.timeline.update(cx, |timeline, cx| {
                    timeline.reload(true, cx);
                });
                cx.notify();
            });
        });

        Self {
            thread,
            shell,
            transcript_source,
            timeline,
            editor,
            focus: cx.focus_handle(),
            _load_task: load_task,
            _subscriptions: subscriptions,
        }
    }

    pub fn settled_id(&self) -> &str {
        &self.thread.id
    }

    pub fn conversation_id(&self) -> &str {
        &self.thread.conversation.id
    }

    fn on_enter(&mut self, action: &Enter, _window: &mut Window, cx: &mut Context<Self>) {
        if action.shift {
            return;
        }
        cx.stop_propagation();
        self.submit_reply(cx);
    }

    fn submit_reply(&mut self, cx: &mut Context<Self>) {
        let text = self.editor.read(cx).value().trim().to_owned();
        if text.is_empty() {
            return;
        }
        dispatch(
            &self.shell,
            Command::ReopenSettledThread { id: self.thread.id.clone(), prompt: Some(text) },
            cx,
        );
    }

    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let sidebar_tip = with_shortcut("Show Sidebar", shell_ref, &["toggle-sidebar"]);
        let reopen_tip = with_shortcut("Reopen thread", shell_ref, &["settle-thread"]);

        let project = self.thread.project();
        let title = self.thread.display_title();
        let show_project = !project.is_empty() && !project.eq_ignore_ascii_case(&title);

        let sidebar_shell = self.shell.clone();
        let reopen_shell = self.shell.clone();
        let remove_shell = self.shell.clone();
        let close_shell = self.shell.clone();
        let reopen_id = self.thread.id.clone();
        let remove_id = self.thread.id.clone();

        let hover = theme.hover;
        let border = theme.border;
        let fg = theme.foreground;
        let muted = theme.muted;

        window_chrome::window_drag_region(div().id("settled-thread-header"))
            .flex()
            .flex_row()
            .flex_none()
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
                    IconButton::new("settled-header-sidebar", IconName::Sidebar)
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
                    .child(Monogram::new(project.clone()).size(20.0))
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
                    .child(div().flex_none().child(StatusPill::new(Some(StatusPillSpec::SETTLED)))),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .gap(z(4.0))
                    .child(
                        div()
                            .id("settled-header-reopen")
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(z(5.0))
                            .h(z(26.0))
                            .px(z(9.0))
                            .rounded(z(6.0))
                            .bg(theme.raised)
                            .border_1()
                            .border_color(border)
                            .text_size(z(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(fg)
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .tooltip(tooltip(reopen_tip))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                dispatch(
                                    &reopen_shell,
                                    Command::ReopenSettledThread { id: reopen_id.clone(), prompt: None },
                                    cx,
                                );
                            })
                            .child(Icon::new(IconName::RotateCcw).size(12.5).color(fg))
                            .child("Reopen"),
                    )
                    .child(
                        IconButton::new("settled-header-remove", IconName::Trash)
                            .tooltip("Remove from Settled (keeps transcript in History)")
                            .on_click(move |_, _, cx| {
                                dispatch(&remove_shell, Command::RemoveSettledThread(remove_id.clone()), cx);
                            }),
                    )
                    .child(
                        IconButton::new("settled-header-close", IconName::X)
                            .tooltip("Close preview (Esc)")
                            .on_click(move |_, _, cx| dispatch(&close_shell, Command::LeavePage, cx)),
                    ),
            )
            .when(window_buttons, |bar| bar.child(WindowButtons))
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme();
        let cz = |v: f32| theme.cz(v);
        let has_text = !self.editor.read(cx).value().trim().is_empty();
        let accent = theme.solid;
        let accent_fg = theme.solid_foreground;
        let muted_bg = theme.raised;
        let muted_fg = theme.dim;
        let border = theme.border;

        div().flex_none().w_full().px(cz(20.0)).pt(cz(8.0)).pb(cz(18.0)).flex().justify_center().child(
            div()
                .w_full()
                .max_w(cz(736.0))
                .flex()
                .flex_row()
                .items_end()
                .gap(cz(8.0))
                .px(cz(14.0))
                .py(cz(10.0))
                .rounded(cz(16.0))
                .bg(theme.background)
                .border_1()
                .border_color(border)
                .capture_action(cx.listener(Self::on_enter))
                .child(
                    div().flex_1().min_w_0().child(
                        Textarea::new(&self.editor)
                            .appearance(false)
                            .line_height(cz(EDITOR_LINE_HEIGHT))
                            .text_size(cz(13.5))
                            .text_color(theme.foreground),
                    ),
                )
                .child(
                    div()
                        .id("settled-composer-send")
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(cz(28.0))
                        .rounded(cz(999.0))
                        .bg(if has_text { accent } else { muted_bg })
                        .when(has_text, |el| el.cursor_pointer())
                        .tooltip(tooltip("Send & reopen thread (Enter)"))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| this.submit_reply(cx)))
                        .child(icon(IconName::ArrowUp).size(14.0).color(if has_text {
                            accent_fg
                        } else {
                            muted_fg
                        })),
                ),
        )
    }
}

impl Render for SettledThreadView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.soprano_theme();
        let shell = self.shell.clone();
        div()
            .id("settled-thread-view")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme.background)
            .on_key_down(move |event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    dispatch(&shell, Command::LeavePage, cx);
                }
            })
            .child(self.render_header(window, cx))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .child(self.timeline.clone().cached(fill_style())),
            )
            .child(self.render_composer(cx))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{Entity, TestAppContext, VisualTestContext};
    use soprano_config::DefaultKeybindings;
    use soprano_model::{ReferenceDate, SettledThread};
    use soprano_platform::StateStore;
    use soprano_types::AgentConversation;

    use super::*;

    fn sample_settled() -> SettledThread {
        SettledThread {
            id: "settled-42".into(),
            title: "Fix billing".into(),
            window_title: "shop".into(),
            profile_id: "claude-code".into(),
            profile_name: "Claude Code".into(),
            cwd: Some("/tmp/shop".into()),
            session_name: Some("Session 1".into()),
            conversation: AgentConversation {
                id: "conv-settled-42".into(),
                cwd: Some("/tmp/shop".into()),
                transcript_path: None,
            },
            chat_options: Vec::new(),
            was_chat: true,
            settled_at: ReferenceDate::now(),
            last_message: Some("All tests passed.".into()),
            branch: None,
        }
    }

    fn mount(
        cx: &mut TestAppContext,
    ) -> (Entity<SettledThreadView>, Rc<RefCell<Vec<Command>>>, &mut VisualTestContext) {
        let store = StateStore::in_memory();
        let shell = cx
            .new(|_| Shell::new(store, soprano_config::AppSettings::default(), DefaultKeybindings::config()));
        let commands = Rc::new(RefCell::new(Vec::new()));
        let sink = commands.clone();
        cx.update(|cx| {
            soprano_ui::init_for_tests(cx);
            cx.subscribe(&shell, move |_, event: &Command, _| {
                sink.borrow_mut().push(event.clone());
            })
            .detach();
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            SettledThreadView::new(sample_settled(), shell.clone(), window, cx)
        });
        cx.run_until_parked();
        (view, commands, cx)
    }

    #[gpui::test]
    fn enter_submits_reopen_reply_shift_enter_inserts_newline_and_escape_leaves_page(
        cx: &mut TestAppContext,
    ) {
        let (view, commands, cx) = mount(cx);
        view.update_in(cx, |view, window, cx| {
            let handle = view.focus_handle(cx);
            window.focus(&handle, cx);
        });
        cx.run_until_parked();

        cx.simulate_input("line one");
        cx.simulate_keystrokes("shift-enter");
        cx.simulate_input("line two");
        cx.run_until_parked();
        assert!(commands.borrow().is_empty(), "shift-enter must not submit");

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            commands.borrow().as_slice(),
            &[Command::ReopenSettledThread {
                id: "settled-42".into(),
                prompt: Some("line one\nline two".into()),
            }]
        );

        commands.borrow_mut().clear();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(commands.borrow().as_slice(), &[Command::LeavePage]);
    }
}
