//! A delegated task owns a fresh dashboard chat. Its first turn belongs to exactly
//! one caller, either a waiting CLI or the chat which submitted /delegate.
use std::path::PathBuf;
use std::time::Duration;

use gpui::{App, AppContext, Context, Window};
use soprano_automations::worktree;
use soprano_ipc::{Replier, Response};
use soprano_types::TerminalTarget;
use soprano_ui::ToastLevel;

use super::{MainView, Shell};

pub(super) struct TaskRequest {
    pub parent: TerminalTarget,
    pub agent: String,
    pub task: String,
    pub cwd: PathBuf,
    pub worktree: bool,
    pub machine: Option<String>,
    pub reply: Option<Replier>,
}

struct Child {
    target: TerminalTarget,
    run: u64,
}

impl MainView {
    fn chat_run(&self, target: &TerminalTarget, cx: &App) -> Option<u64> {
        let view = self.content.read(cx).chat_for(target)?;
        let session = view.read(cx).session();
        let chat = session.borrow();
        chat.is_running().then(|| chat.run_id())
    }

    pub(super) fn delegate(&mut self, request: TaskRequest, window: &mut Window, cx: &mut Context<Self>) {
        let parent_run = self.chat_run(&request.parent, cx);
        let prepare = if request.connected(self, parent_run, cx) {
            request.prepare(&self.shell.read(cx).machines)
        } else {
            Err("Delegation requires an active local chat or terminal.".into())
        };
        let work = cx.background_spawn(async move { prepare?.checkout() });
        cx.spawn_in(window, async move |this, cx| {
            let mut context = String::new();
            let result = async {
                let folder = work.await?;
                context = folder.context;
                let child = this
                    .update_in(cx, |this, window, cx| {
                        if !request.connected(this, parent_run, cx) {
                            return Err("The calling chat or terminal closed.".into());
                        }
                        let target = this
                            .workspace
                            .update(cx, |ws| {
                                ws.open_delegated_chat(
                                    &folder.profile,
                                    &folder.cwd,
                                    request.machine.as_deref(),
                                )
                            })
                            .ok_or("Could not open the delegated chat.")?;
                        let started = this.content.update(cx, |host, cx| {
                            host.start_thread(&target, &request.task, vec![], window, cx)
                        });
                        if !started {
                            return Err(
                                "Could not start the delegated agent. See Agent Dashboard.".to_owned()
                            );
                        }
                        let run = this.chat_run(&target, cx).ok_or("The delegated agent could not start.")?;
                        if request.reply.is_none() {
                            this.toast(
                                ToastLevel::Success,
                                format!(
                                    "Delegated to {}. Follow the task in Agent Dashboard.",
                                    request.agent
                                ),
                                cx,
                            );
                        }
                        Ok(Child { target, run })
                    })
                    .map_err(|e| e.to_string())??;
                loop {
                    let result = this
                        .update(cx, |this, cx| {
                            let Some(view) = this.content.read(cx).chat_for(&child.target) else {
                                return Some(Err("The delegated chat closed.".to_owned()));
                            };
                            let session = view.read(cx).session();
                            if session.borrow().run_id() != child.run {
                                return Some(Err("The delegated chat was replaced.".to_owned()));
                            }
                            if let Some(result) = session.borrow().delegated_result() {
                                return Some(result);
                            }
                            if !request.connected(this, parent_run, cx) {
                                this.workspace.update(cx, |ws| ws.stop_agent(&child.target));
                                return Some(Err("The caller stopped waiting.".to_owned()));
                            }
                            None
                        })
                        .map_err(|e| e.to_string())?;
                    if let Some(result) = result {
                        break result;
                    }
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                }
            }
            .await;
            let response = match result {
                Ok(answer) => Response::success(format!("{context}{answer}")),
                Err(error) => Response::failure(format!("{context}{error}")),
            };
            if let Some(reply) = request.reply {
                cx.background_executor()
                    .spawn(async move {
                        let _ = reply.send(&response);
                    })
                    .detach();
            } else {
                let _ = this.update(cx, |this, cx| match response {
                    Response::Ok { output } => {
                        if let Some(run) = parent_run
                            && let Some(view) = this.content.read(cx).chat_for(&request.parent)
                        {
                            view.read(cx).session().borrow_mut().accept_delegation(
                                run,
                                &request.agent,
                                &request.task,
                                &output,
                            );
                        }
                    }
                    Response::Error { error } => this.toast(ToastLevel::Error, error, cx),
                });
            }
        })
        .detach();
    }
}

impl TaskRequest {
    fn connected(&self, view: &MainView, run: Option<u64>, cx: &App) -> bool {
        let Some(tab) = view.workspace.read(cx).tab(&self.parent.pane_id, &self.parent.tab_id) else {
            return false;
        };
        tab.remote.is_none()
            && if let Some(run) = run {
                view.chat_run(&self.parent, cx) == Some(run)
                    && self.reply.as_ref().is_none_or(Replier::is_connected)
            } else {
                !tab.is_chat() && self.reply.as_ref().is_some_and(Replier::is_connected)
            }
    }

    fn prepare(&self, machines: &[soprano_types::Machine]) -> Result<Folder, String> {
        let profile = Shell::resolve_chat_agent_name(&self.agent).ok_or_else(|| {
            format!("Unknown chat agent '{}'. Try claude, codex, omp, opencode, agy or hermes.", self.agent)
        })?;
        let cwd = self.cwd.to_str().ok_or("The task needs a UTF-8 working directory.")?;
        if let Some(machine) = &self.machine {
            if !machines.iter().any(|m| &m.name == machine) {
                return Err(format!("Unknown machine '{machine}'. See soprano machine list."));
            }
            if self.worktree || !cwd.starts_with('/') {
                return Err("Supply an absolute remote folder without --worktree.".into());
            }
        }
        if self.task.trim().is_empty() || (self.machine.is_none() && !self.cwd.is_absolute()) {
            return Err("Delegation needs a task and an absolute working directory.".into());
        }
        Ok(Folder {
            profile,
            cwd: cwd.into(),
            remote: self.machine.is_some(),
            isolated: self.worktree,
            context: String::new(),
        })
    }
}

struct Folder {
    profile: String,
    cwd: String,
    isolated: bool,
    remote: bool,
    context: String,
}

impl Folder {
    fn checkout(mut self) -> Result<Self, String> {
        if self.remote {
            return Ok(self);
        }
        if self.isolated {
            let dir = worktree::default_directory(&soprano_platform::AppIdentity::current());
            let checkout = worktree::for_delegation(&self.cwd, &dir).map_err(|e| e.to_string())?;
            self.context =
                format!("Branch: {}\nWorktree: {}\n\n", checkout.worktree.branch, checkout.worktree.path);
            self.cwd = checkout.working_directory;
        }
        if !std::path::Path::new(&self.cwd).is_dir() {
            return Err(format!("{}No working directory at {}.", self.context, self.cwd));
        }
        Ok(self)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    use soprano_chat::{AgentChatLaunch, AgentChatSession, LaunchSpec};
    use soprano_types::{DefaultAgents, Machine};

    #[test]
    fn a_delegated_chat_runs_the_remote_protocol_and_returns_the_answer() {
        // Stand in for the SSH server, login shell and agent. No connection or user rc files.
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        let folder = dir.join("it's a project");
        std::fs::create_dir(&folder).unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path
        };
        let shell = script("login", r#"exec /bin/sh -c "$2""#);
        script(
            "omp",
            r#"
[ "$1" = acp ] && [ "$PWD" = "$PROJECT" ] || exit 4
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
read -r request
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"helper"}}'
read -r request
case "$request" in *"Check this"*) ;; *) exit 5 ;; esac
printf '%s\n' '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"helper","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"Checked."}}}}'
printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
read -r end
"#,
        );
        let mut argv =
            soprano_launch::remote::chat_arguments(&Machine::new("build"), "omp", folder.to_str().unwrap())
                .unwrap();
        let remote_command = argv.pop().unwrap();
        let spec = LaunchSpec {
            argv: vec!["/bin/sh".into(), "-c".into(), remote_command],
            cwd: dir.clone(),
            env: vec![
                ("SHELL".into(), shell.to_string_lossy().into_owned()),
                ("PATH".into(), dir.to_string_lossy().into_owned()),
                ("PROJECT".into(), folder.to_string_lossy().into_owned()),
            ],
        };
        let mut session = AgentChatSession::new(AgentChatLaunch::new(&DefaultAgents::omp(), spec).unwrap());
        session.start(None);
        assert!(session.send("Check this"));
        let start = Instant::now();
        while session.delegated_result().is_none() && start.elapsed() < Duration::from_secs(5) {
            session.wait_and_process_events(Duration::from_millis(50));
        }
        assert_eq!(session.delegated_result(), Some(Ok("Checked.".into())));
        session.stop();
    }
}
