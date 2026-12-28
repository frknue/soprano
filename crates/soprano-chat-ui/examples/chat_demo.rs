//! A chat tab over a fake agent that replays a recorded ACP log (`chat_demo.acp.jsonl`) for
//! every prompt: thinking, reads, a search, an edit, a write, an approval, a command, a plan,
//! commands for the `/` menu, the answer and the context usage.
//!
//! `cargo run -p soprano-chat-ui --example chat_demo`
//! `-- --snapshot /abs/dir [--size 900x760] [--appearance dark|light] [--theme ID] [--chat-zoom 1.5]`
//! writes the chat at each stage of a turn (empty, typed, streaming, approval, finished, details,
//! the `/` menu and the model picker) as PNGs instead of opening a window to use.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use gpui::{
    App, AppContext as _, AsyncWindowContext, Bounds, Entity, WindowBounds, WindowOptions, point, px, size,
};
use serde_json::{Value, json};
use soprano_agents::subagents::SubagentSnapshot;
use soprano_chat::{
    AcpToolStyle, AgentChatLaunch, AgentChatSession, ConfigOptionValue, JsonRpcError, JsonRpcPeer,
    LaunchSpec, PeerEvent, PeerSink,
};
use soprano_chat_ui::dictation::{Recorder, RecorderEvent};
use soprano_chat_ui::{AvailableChatAgent, ChatView, ComposerNote, PopoverKind};
use soprano_editor::LineComment;
use soprano_types::SubagentState;
use soprano_ui::snapshot::{self, Args};

const RECORDING: &str = include_str!("chat_demo.acp.jsonl");
/// The second prompt's turn: a failed command with long output, a failed read, a diff with
/// long lines, a question form, and a long Markdown answer.
const EDGE_RECORDING: &str = include_str!("chat_demo_edge.acp.jsonl");
/// Pause between replayed messages, so the timeline streams.
const STEP: Duration = Duration::from_millis(350);

/// Three subagents: one running, one done, one failed.
fn demo_subagents(now: chrono::DateTime<chrono::Utc>) -> Vec<SubagentSnapshot> {
    let minutes = |m: i64| Some(now - chrono::Duration::minutes(m));
    let agent = |id: &str, name: &str, task: &str, state, started, finished| SubagentSnapshot {
        id: id.into(),
        name: name.into(),
        agent_type: Some("scout".into()),
        task: Some(task.into()),
        state,
        started_at: started,
        finished_at: finished,
        activity: None,
        steps: Vec::new(),
        steps_recorded: true,
        has_transcript: true,
        profile_id: Some("claude-code".into()),
        model: Some("Opus 5.6".into()),
        branch: Some("main".into()),
        worktree_path: None,
        is_orchestrated: true,
        summary: Some(task.into()),
        error: (state == SubagentState::Failed).then(|| "Timed out verifying script".into()),
        context_usage: Some((48_200, 200_000)),
    };
    vec![
        agent("a", "RouteScout", "Find every caller of redirect()", SubagentState::Running, minutes(2), None),
        agent(
            "b",
            "TestWriter",
            "Write a test for the query string",
            SubagentState::Done,
            minutes(9),
            minutes(4),
        ),
        agent("c", "Checker", "Check the analytics script", SubagentState::Failed, minutes(6), minutes(5)),
    ]
}

struct DemoRecorder;

impl Recorder for DemoRecorder {
    fn finish(&mut self) {}
}

/// Voice input without a microphone: a recording that has been going on for a moment.
fn demo_recording() -> std::io::Result<(async_channel::Receiver<RecorderEvent>, Box<dyn Recorder>)> {
    let (events, received) = async_channel::unbounded();
    let _ = events.try_send(RecorderEvent::Recording);
    for step in 0..18 {
        let _ = events.try_send(RecorderEvent::Level(0.45 + 0.4 * (step as f32 * 0.9).sin()));
    }
    // Keeps going until it is discarded.
    std::mem::forget(events);
    Ok((received, Box::new(DemoRecorder)))
}

/// Writes the chat before, during and after the recorded turn, and its menus.
async fn write_snapshots(
    directory: PathBuf,
    chat: Entity<ChatView>,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(&directory)?;
    let mut number = 0;
    let mut shot = async |name: &str, cx: &mut AsyncWindowContext| -> anyhow::Result<()> {
        cx.update(|window, cx| chat.update(cx, |chat, cx| chat.refresh_pending(window, cx)))?;
        snapshot::redraw(cx).await;
        number += 1;
        let path = directory.join(format!("{number:02}-{name}.png"));
        cx.update(|window, _| snapshot::write_png(window, &path))?
    };
    let wait = async |millis: u64, cx: &mut AsyncWindowContext| {
        cx.background_executor().timer(Duration::from_millis(millis)).await;
    };
    wait(300, cx).await;
    shot("empty", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.set_text(
                "Fix the redirect after login.\nIt should keep the page the person came from.",
                window,
                cx,
            )
        });
    })?;
    shot("typed", cx).await?;
    cx.update(|window, cx| snapshot::press("enter", window, cx))?;
    wait(1600, cx).await;
    shot("streaming", cx).await?;
    // The recording pauses at its permission request.
    wait(3800, cx).await;
    shot("approval", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("and run clippy too", window, cx));
    })?;
    shot("approval-typed", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("", window, cx));
        chat.read(cx).session().borrow_mut().choose_permission_option("allow_once");
    })?;
    wait(800, cx).await;
    shot("approved-running", cx).await?;
    wait(3000, cx).await;
    shot("finished", cx).await?;
    cx.update(|window, cx| {
        snapshot::drag(point(px(200.), px(187.)), point(px(400.), px(187.)), window, cx);
    })?;
    shot("quote-pill", cx).await?;
    // The "Edit from here" button under the message.
    cx.update(|window, cx| snapshot::click(point(px(782.), px(102.)), window, cx))?;
    shot("edit-from-here", cx).await?;
    cx.update(|window, cx| snapshot::press("escape", window, cx))?;
    let comment = LineComment {
        path: "/work/shop/src/redirect.rs".into(),
        lines: 12..=14,
        before_change: false,
        code: "+    let target = request.uri().path();".into(),
        is_diff: true,
        comment: "Keep the query string too.".into(),
    };
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.add_note(ComposerNote::lines(comment), cx);
            composer.quote("The redirect now keeps the page the person came from.", window, cx);
        });
    })?;
    shot("notes", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.remove_note(1, window, cx);
            composer.remove_note(0, window, cx);
        });
    })?;
    cx.update(|_, cx| {
        let timeline = chat.read(cx).timeline().clone();
        timeline.update(cx, |timeline, cx| timeline.set_detailed(true, cx));
    })?;
    shot("details", cx).await?;
    cx.update(|window, cx| {
        let timeline = chat.read(cx).timeline().clone();
        timeline.update(cx, |timeline, cx| timeline.set_detailed(false, cx));
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("/", window, cx));
    })?;
    shot("slash-menu", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("/co", window, cx));
    })?;
    shot("slash-menu-filtered", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.set_text("", window, cx);
            composer.toggle_popover(PopoverKind::Model, window, cx);
        });
    })?;
    shot("model-picker", cx).await?;
    cx.update(|window, cx| snapshot::press("escape", window, cx))?;
    shot("after-escape", cx).await?;
    cx.update(|window, cx| chat.update(cx, |chat, cx| chat.open_find(window, cx)))?;
    shot("find", cx).await?;
    cx.update(|window, cx| {
        chat.update(cx, |chat, cx| chat.close_find(window, cx));
        let timeline = chat.read(cx).timeline().clone();
        timeline.update(cx, |timeline, cx| timeline.jump_to_message(-1, cx));
    })?;
    shot("scrolled-up", cx).await?;
    cx.update(|window, cx| {
        let timeline = chat.read(cx).timeline().clone();
        timeline.update(cx, |timeline, cx| timeline.jump_to_latest(cx));
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.set_project_files(
                ["src/redirect.rs", "src/routes.rs", "tests/redirect.rs", "README.md"]
                    .map(String::from)
                    .to_vec(),
                cx,
            );
            composer.set_text("Look at @re", window, cx);
        });
    })?;
    shot("mention-menu", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("", window, cx));
    })?;
    let resources = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources"));
    cx.update(|_, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer
                .attach_files([resources.join("icons/app-icon.png"), resources.join("icons/LICENSES.md")], cx)
        });
    })?;
    wait(400, cx).await;
    shot("attachments", cx).await?;
    cx.update(|_, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.remove_attachment(1, cx);
            composer.remove_attachment(0, cx);
        });
    })?;
    cx.update(|_, cx| {
        let dictation = chat.read(cx).composer().read(cx).dictation().clone();
        dictation.update(cx, |dictation, cx| dictation.start(cx));
    })?;
    wait(200, cx).await;
    shot("voice-recording", cx).await?;
    cx.update(|_, cx| {
        let dictation = chat.read(cx).composer().read(cx).dictation().clone();
        dictation.update(cx, |dictation, cx| dictation.cancel(cx));
    })?;
    for (kind, name) in [
        (PopoverKind::Traits, "popover-thinking"),
        (PopoverKind::Permissions, "popover-permissions"),
        (PopoverKind::Context, "popover-context"),
    ] {
        cx.update(|window, cx| {
            let composer = chat.read(cx).composer().clone();
            composer.update(cx, |composer, cx| composer.toggle_popover(kind, window, cx));
        })?;
        shot(name, cx).await?;
        cx.update(|window, cx| snapshot::press("escape", window, cx))?;
    }
    let now = chrono::Utc::now();
    cx.update(|_, cx| {
        chat.update(cx, |chat, cx| {
            chat.set_subagents(demo_subagents(now), cx);
        })
    })?;
    shot("subagents", cx).await?;
    cx.update(|_, cx| chat.update(cx, |chat, cx| chat.set_subagents(Vec::new(), cx)))?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("Now build the whole workspace.", window, cx));
        chat.update(cx, |chat, cx| chat.focus_composer(window, cx));
        snapshot::press("enter", window, cx);
    })?;
    wait(1200, cx).await;
    shot("edge-streaming", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.set_text("Also update the changelog.", window, cx));
        snapshot::press("enter", window, cx);
    })?;
    shot("queued", cx).await?;
    cx.update(|window, cx| {
        let queued = chat.read(cx).session().borrow().queued_messages().first().map(|m| m.id.clone());
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| {
            composer.edit_queued(&queued.unwrap_or_default(), window, cx);
        });
    })?;
    shot("queued-editing", cx).await?;
    cx.update(|window, cx| {
        let composer = chat.read(cx).composer().clone();
        composer.update(cx, |composer, cx| composer.cancel_queued_edit(window, cx));
    })?;
    wait(2200, cx).await;
    shot("question", cx).await?;
    cx.update(|window, cx| snapshot::press("2", window, cx))?;
    wait(400, cx).await;
    shot("question-second", cx).await?;
    cx.update(|window, cx| snapshot::press("1 3 enter", window, cx))?;
    wait(2500, cx).await;
    // The queued message ran into the limit.
    shot("usage-limit", cx).await?;
    cx.update(|_, cx| chat.read(cx).session().borrow_mut().set_resume_at_reset(true))?;
    shot("usage-limit-resumes", cx).await?;
    // Under the message it belongs to, once the pointer is there.
    cx.update(|window, cx| snapshot::click(point(px(720.), px(444.)), window, cx))?;
    shot("own-message-actions", cx).await?;
    for step in 1..=3 {
        cx.update(|_, cx| {
            let timeline = chat.read(cx).timeline().clone();
            timeline.update(cx, |timeline, cx| timeline.scroll_by(px(-520.), cx));
        })?;
        shot(&format!("edge-scrolled-{step}"), cx).await?;
    }
    cx.update(|window, cx| {
        let timeline = chat.read(cx).timeline().clone();
        timeline.update(cx, |timeline, cx| timeline.set_detailed(true, cx));
        chat.update(cx, |chat, cx| chat.stop(window, cx));
    })?;
    wait(600, cx).await;
    shot("stopped", cx).await?;
    Ok(())
}

#[derive(Default)]
struct State {
    sink: Option<PeerSink>,
    next_id: u64,
    /// How many prompts were sent; the second one replays [`EDGE_RECORDING`],
    /// the third hits the usage limit.
    prompts: usize,
    /// The request waiting for its answer, by our id for it: where its recording resumes.
    waiting: Option<(Value, &'static str, usize, u64)>,
    exited: bool,
}

/// Answers the session's setup itself and replays the recording for each prompt; a recorded
/// permission request pauses the replay until the person answers it.
#[derive(Clone, Default)]
struct ReplayAgent(Arc<Mutex<State>>);

impl ReplayAgent {
    fn send(&self, event: PeerEvent) {
        if let Some(sink) = self.0.lock().ok().and_then(|s| s.sink.clone()) {
            sink.send(event);
        }
    }

    /// Plays `recording` from `start` for the prompt with request id `prompt`.
    fn replay(&self, recording: &'static str, start: usize, prompt: u64) {
        let agent = self.clone();
        thread::spawn(move || {
            for (index, line) in recording.lines().enumerate().skip(start) {
                thread::sleep(STEP);
                let Ok(message) = serde_json::from_str::<Value>(line) else { continue };
                if agent.0.lock().map(|s| s.exited).unwrap_or(true) {
                    return;
                }
                if let Some(method) = message.get("method").and_then(Value::as_str) {
                    let params = message.get("params").cloned().unwrap_or(Value::Null);
                    match message.get("id") {
                        Some(id) => {
                            if let Ok(mut state) = agent.0.lock() {
                                state.waiting = Some((id.clone(), recording, index + 1, prompt));
                            }
                            agent.send(PeerEvent::Request { id: id.clone(), method: method.into(), params });
                            return;
                        }
                        None => agent.send(PeerEvent::Notification { method: method.into(), params }),
                    }
                } else if let Some(result) = message.get("result") {
                    agent.send(PeerEvent::Response { id: prompt, result: Ok(result.clone()) });
                }
            }
        });
    }
}

impl JsonRpcPeer for ReplayAgent {
    fn start(&mut self, sink: PeerSink) -> std::io::Result<()> {
        if let Ok(mut state) = self.0.lock() {
            state.sink = Some(sink);
        }
        Ok(())
    }

    fn request(&mut self, method: &str, _params: Value) -> Result<u64, JsonRpcError> {
        let id = {
            let mut state = self.0.lock().map_err(|_| JsonRpcError::closed())?;
            if state.exited {
                return Err(JsonRpcError::closed());
            }
            state.next_id += 1;
            state.next_id
        };
        let result = match method {
            "initialize" => json!({
                "protocolVersion": 1,
                "agentCapabilities": {"loadSession": true},
                "_meta": {
                    "steering": {"supported": true},
                    "rewind": {"supported": true, "files": true},
                },
            }),
            "session/new" | "session/load" => json!({"sessionId": "demo", "configOptions": [
                {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "anthropic/claude-opus-5-5",
                 "options": [
                    {"value": "anthropic/claude-opus-5-5", "name": "Claude Opus 5.5"},
                    {"value": "anthropic/claude-sonnet-5", "name": "Claude Sonnet 5"},
                    {"value": "openai/gpt-6", "name": "GPT-6"},
                 ]},
                {"id": "thinking", "name": "Thinking", "category": "thought_level", "type": "select", "currentValue": "high",
                 "options": [
                    {"value": "low", "name": "low", "description": "Quick answers"},
                    {"value": "medium", "name": "medium"},
                    {"value": "high", "name": "high", "description": "Think it through"},
                 ]},
                {"id": "permissions", "name": "Permissions", "category": "mode", "type": "select", "currentValue": "bypassPermissions",
                 "options": [
                    {"value": "bypassPermissions", "name": "Full access", "description": "Runs everything without asking"},
                    {"value": "acceptEdits", "name": "Accept edits", "description": "Changes files freely and asks before other commands"},
                    {"value": "default", "name": "Ask first", "description": "Asks before changing files or running commands"},
                    {"value": "plan", "name": "Plan", "description": "Reads and plans without changing anything"},
                 ]},
            ]}),
            "session/prompt" => {
                let prompts = self.0.lock().map(|mut s| {
                    s.prompts += 1;
                    s.prompts
                });
                self.send(PeerEvent::Notification {
                    method: "_session/prompt_id".into(),
                    params: json!({"promptId": format!("prompt-{id}")}),
                });
                match prompts.unwrap_or_default() {
                    2 => self.replay(EDGE_RECORDING, 0, id),
                    // The third prompt hits the account's usage limit.
                    3 => {
                        let resets_at = chrono::Utc::now().timestamp() + 2 * 60 * 60;
                        self.send(PeerEvent::Notification {
                            method: "_session/usage_limit".into(),
                            params: json!({"resetsAt": resets_at}),
                        });
                        let message = "You've hit your session limit.";
                        self.send(PeerEvent::Response {
                            id,
                            result: Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, message)),
                        });
                    }
                    _ => self.replay(RECORDING, 0, id),
                }
                return Ok(id);
            }
            _ => json!({}),
        };
        self.send(PeerEvent::Response { id, result: Ok(result) });
        Ok(id)
    }

    fn notify(&mut self, _method: &str, _params: Value) {}

    fn reply(&mut self, id: Value, _result: Result<Value, JsonRpcError>) {
        let waiting = self.0.lock().ok().and_then(|mut s| s.waiting.take_if(|w| w.0 == id));
        if let Some((_, recording, resume, prompt)) = waiting {
            self.replay(recording, resume, prompt);
        }
    }

    fn terminate(&mut self) {
        let sink = self.0.lock().ok().and_then(|mut state| {
            state.exited = true;
            state.sink.clone()
        });
        if let Some(sink) = sink {
            sink.send(PeerEvent::Exit { status: 0, stderr: String::new() });
        }
    }

    fn has_exited(&self) -> bool {
        self.0.lock().map(|s| s.exited).unwrap_or(true)
    }
}

fn main() {
    let args = Args::parse(900., 760.);
    let mut theme = "folio".to_owned();
    let mut chat_zoom = 1.0;
    for (flag, value) in &args.rest {
        match flag.as_str() {
            "--theme" => theme = value.clone(),
            "--chat-zoom" => chat_zoom = value.parse().expect("--chat-zoom takes a number"),
            _ => panic!("unknown option {flag}"),
        }
    }
    gpui_platform::application()
        .with_assets(soprano_ui::SopranoAssets::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources")))
        .run(move |cx: &mut App| {
            soprano_ui::init(cx, &theme, args.appearance);
            soprano_ui::SopranoTheme::set_chat_zoom(chat_zoom, cx);
            let bounds = Bounds::centered(None, size(px(args.width), px(args.height)), cx);
            let snapshot = args.directory.clone();
            let interactive = snapshot.is_none();
            cx.open_window(
                WindowOptions { window_bounds: Some(WindowBounds::Windowed(bounds)), ..Default::default() },
                |window, cx| {
                    let launch = AgentChatLaunch {
                        profile_id: "claude-code".into(),
                        agent_name: "Claude Code".into(),
                        spec: LaunchSpec {
                            argv: vec!["claude".into()],
                            cwd: PathBuf::from("/work/shop"),
                            env: Vec::new(),
                        },
                        mcp_servers: Vec::new(),
                        tool_style: AcpToolStyle::Omp,
                    };
                    let session = AgentChatSession::with_peer_factory(
                        launch,
                        Box::new(|_| Box::new(ReplayAgent::default()) as Box<dyn JsonRpcPeer>),
                    );
                    let chat = cx.new(|cx| {
                        let mut chat = ChatView::new(session, "Claude Code", window, cx);
                        chat.set_available_agents(
                            vec![
                                AvailableChatAgent {
                                    profile_id: "claude-code".into(),
                                    name: "Claude Code".into(),
                                    model_option_id: Some("model".into()),
                                    models: Vec::new(),
                                },
                                AvailableChatAgent {
                                    profile_id: "codex".into(),
                                    name: "Codex".into(),
                                    model_option_id: Some("model".into()),
                                    models: Vec::new(),
                                },
                                AvailableChatAgent {
                                    profile_id: "opencode".into(),
                                    name: "Open Code".into(),
                                    model_option_id: Some("model".into()),
                                    models: Vec::new(),
                                },
                                AvailableChatAgent {
                                    profile_id: "agy".into(),
                                    name: "Antigravity".into(),
                                    model_option_id: Some("model".into()),
                                    models: ["Gemini Neon", "Gemini Carbon", "Gemini Helium"]
                                        .map(|name| ConfigOptionValue {
                                            value: name.into(),
                                            name: name.into(),
                                            detail: None,
                                        })
                                        .into(),
                                },
                                AvailableChatAgent {
                                    profile_id: "omp".into(),
                                    name: "omp".into(),
                                    model_option_id: Some("model".into()),
                                    models: Vec::new(),
                                },
                            ],
                            cx,
                        );
                        let dictation = chat.composer().read(cx).dictation().clone();
                        dictation
                            .update(cx, |dictation, cx| dictation.set_recorder(Rc::new(demo_recording), cx));
                        chat.start(None, window, cx);
                        chat
                    });
                    chat.update(cx, |chat, cx| chat.focus_composer(window, cx));
                    if let Some(directory) = snapshot {
                        let chat = chat.clone();
                        window
                            .spawn(cx, async move |cx| {
                                let result = write_snapshots(directory, chat, cx).await;
                                snapshot::finish(result, cx);
                            })
                            .detach();
                    }
                    cx.new(|cx| gpui_component::Root::new(chat, window, cx))
                },
            )
            .expect("window opens");
            if interactive {
                cx.activate(true);
            }
        });
}
