use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};
use soprano_chat::*;
use soprano_types::{AgentStatus, AgentWaitingReason, DefaultAgents};

/// Stands in for an agent's ACP server: answers `initialize` and the session methods at once
/// and holds every `session/prompt` until the test answers it.
#[derive(Default)]
struct FakeState {
    sink: Option<PeerSink>,
    requests: Vec<(String, Value)>,
    notifications: Vec<(String, Value)>,
    replies: Vec<(Value, Result<Value, JsonRpcError>)>,
    load_error: Option<JsonRpcError>,
    /// Leaves `session/set_config_option` unanswered, like an agent that dies first.
    holds_settings: bool,
    /// A reopened conversation reports its settings, as omp does.
    load_reports_settings: bool,
    /// What `_session/steering` answers instead of an empty result: omp's `promptRequired` or
    /// `failed` when it does not take the message into the running turn.
    steering_outcome: Option<&'static str>,
    /// What `_session/steering` answers with instead of a result.
    steering_error: Option<JsonRpcError>,
    /// What `session/new` answers with instead of a conversation.
    new_error: Option<JsonRpcError>,
    /// Leaves `session/load` unanswered, like an agent still replaying a long conversation.
    holds_load: bool,
    /// What `_session/rewind` answers; the agent offers going back only when set.
    rewind: Option<Value>,
    prompts: Vec<u64>,
    next_id: u64,
    next_request_id: u64,
    terminated: bool,
    exited: bool,
}

#[derive(Clone, Default)]
struct FakeAgent(Arc<Mutex<FakeState>>);

impl FakeAgent {
    fn state(&self) -> MutexGuard<'_, FakeState> {
        self.0.lock().expect("fake state")
    }

    fn sink(&self) -> PeerSink {
        self.state().sink.clone().expect("started")
    }

    fn methods(&self) -> Vec<String> {
        self.state().requests.iter().map(|r| r.0.clone()).collect()
    }

    fn requests(&self) -> Vec<(String, Value)> {
        self.state().requests.clone()
    }

    fn waiting_prompts(&self) -> usize {
        self.state().prompts.len()
    }

    fn is_terminated(&self) -> bool {
        self.state().terminated
    }

    fn sent_prompts(&self) -> Vec<Value> {
        self.requests()
            .into_iter()
            .filter(|r| r.0 == "session/prompt")
            .map(|r| r.1["prompt"][0]["text"].clone())
            .collect()
    }

    fn end_turn(&self, stop_reason: &str) {
        let id = self.state().prompts.remove(0);
        self.sink().send(PeerEvent::Response { id, result: Ok(json!({"stopReason": stop_reason})) });
    }

    /// The account ran out: says when it resets, then fails the turn.
    fn hit_limit(&self, resets_at: Option<i64>) {
        self.notify("_session/usage_limit", json!({"resetsAt": resets_at}));
        let id = self.state().prompts.remove(0);
        let error = JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "You've hit your limit");
        self.sink().send(PeerEvent::Response { id, result: Err(error) });
    }

    fn send(&self, update: Value) {
        self.sink().send(PeerEvent::Notification {
            method: "session/update".into(),
            params: json!({"sessionId": "new-session", "update": update}),
        });
    }

    fn notify(&self, method: &str, params: Value) {
        self.sink().send(PeerEvent::Notification { method: method.into(), params });
    }

    /// Sends the agent's request; `answer` returns what the session replied.
    fn ask(&self, method: &str, params: Value) -> Value {
        let id = {
            let mut state = self.state();
            state.next_request_id += 1;
            json!(format!("agent-{}", state.next_request_id))
        };
        self.sink().send(PeerEvent::Request { id: id.clone(), method: method.into(), params });
        id
    }

    fn answer(&self, id: &Value) -> Option<Result<Value, JsonRpcError>> {
        self.state().replies.iter().find(|r| &r.0 == id).map(|r| r.1.clone())
    }

    fn exit(&self, status: i32, stderr: &str) {
        let (sink, prompts) = {
            let mut state = self.state();
            state.exited = true;
            (state.sink.clone().expect("started"), std::mem::take(&mut state.prompts))
        };
        for id in prompts {
            sink.send(PeerEvent::Response { id, result: Err(JsonRpcError::closed()) });
        }
        sink.send(PeerEvent::Exit { status, stderr: stderr.into() });
    }
}

impl JsonRpcPeer for FakeAgent {
    fn start(&mut self, sink: PeerSink) -> std::io::Result<()> {
        self.state().sink = Some(sink);
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value) -> Result<u64, JsonRpcError> {
        let mut state = self.state();
        if state.exited {
            return Err(JsonRpcError::closed());
        }
        state.next_id += 1;
        let id = state.next_id;
        state.requests.push((method.into(), params));
        let result = match method {
            "initialize" => Some(Ok(json!({
                "protocolVersion": 1, "agentCapabilities": {"loadSession": true},
                "_meta": {
                    "steering": {"supported": true},
                    "rewind": {"supported": state.rewind.is_some(), "files": true},
                }
            }))),
            "_session/rewind" => state.rewind.clone().map(Ok),
            "session/new" => {
                Some(state.new_error.clone().map_or_else(
                    || Ok(json!({"sessionId": "new-session", "configOptions": settings()})),
                    Err,
                ))
            }
            "session/load" if state.holds_load => None,
            "session/load" => Some(state.load_error.clone().map_or_else(
                || {
                    Ok(if state.load_reports_settings {
                        json!({"configOptions": settings()})
                    } else {
                        json!({})
                    })
                },
                Err,
            )),
            "session/set_config_option" if state.holds_settings => None,
            "_session/steering" if state.steering_error.is_some() => state.steering_error.clone().map(Err),
            "_session/steering" if state.steering_outcome.is_some() => {
                Some(Ok(json!({"outcome": state.steering_outcome, "queue": []})))
            }
            "session/prompt" => {
                state.prompts.push(id);
                None
            }
            _ => Some(Ok(json!({}))),
        };
        if let (Some(result), Some(sink)) = (result, state.sink.clone()) {
            sink.send(PeerEvent::Response { id, result });
        }
        Ok(id)
    }

    fn notify(&mut self, method: &str, params: Value) {
        self.state().notifications.push((method.into(), params));
    }

    fn reply(&mut self, id: Value, result: Result<Value, JsonRpcError>) {
        self.state().replies.push((id, result));
    }

    /// Like a real agent, the process outlives the signal until `exit`.
    fn terminate(&mut self) {
        self.state().terminated = true;
    }

    fn has_exited(&self) -> bool {
        self.state().exited
    }
}

/// What the stand-in agent offers a conversation.
fn settings() -> Value {
    json!([
        {"id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "a/one",
         "options": [{"value": "a/one", "name": "One"}, {"value": "a/two", "name": "Two"}]},
    ])
}

fn launch() -> AgentChatLaunch {
    AgentChatLaunch::new(
        &DefaultAgents::omp(),
        LaunchSpec { argv: vec!["/bin/zsh".into()], cwd: PathBuf::from("/work/repo"), env: Vec::new() },
    )
    .expect("omp chats")
}

type Events = Rc<RefCell<Vec<AgentChatEvent>>>;

fn make_session() -> (AgentChatSession, FakeAgent, Events) {
    let agent = FakeAgent::default();
    let peer = agent.clone();
    let mut session =
        AgentChatSession::with_peer_factory(launch(), Box::new(move |_| Box::new(peer.clone())));
    let events: Events = Rc::default();
    let recorded = Rc::clone(&events);
    session.set_on_event(move |event| recorded.borrow_mut().push(event.clone()));
    (session, agent, events)
}

/// Lets the session apply what the agent said.
fn settle(session: &mut AgentChatSession) {
    for _ in 0..10 {
        if !session.process_events() {
            return;
        }
    }
}

fn started() -> (AgentChatSession, FakeAgent, Events) {
    let (mut session, agent, events) = make_session();
    session.start(None);
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    (session, agent, events)
}

#[test]
fn a_new_chat_opens_a_session_and_reports_its_conversation_and_settings() {
    let (session, agent, events) = started();

    assert_eq!(agent.methods(), vec!["initialize", "session/new"]);
    assert_eq!(agent.requests()[1].1["cwd"], json!("/work/repo"));
    assert_eq!(session.session_id(), Some("new-session"));
    assert_eq!(session.config_options().iter().map(|o| o.current_name()).collect::<Vec<_>>(), vec!["One"]);
    assert!(
        events
            .borrow()
            .contains(&AgentChatEvent::Conversation { id: "new-session".into(), cwd: "/work/repo".into() })
    );
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Idle)));
}

#[test]
fn reopening_a_conversation_loads_it_and_falls_back_to_a_new_one_when_it_is_gone() {
    let (mut session, agent, _) = make_session();
    session.start(Some("old-session"));
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(agent.methods(), vec!["initialize", "session/load"]);
    assert_eq!(session.session_id(), Some("old-session"));

    let (mut missing, gone, _) = make_session();
    gone.state().load_error = Some(JsonRpcError::new(-32_002, "Resource not found: old-session"));
    missing.start(Some("old-session"));
    settle(&mut missing);
    assert_eq!(missing.phase(), &ChatPhase::Ready);
    assert_eq!(gone.methods(), vec!["initialize", "session/load", "session/new"]);
    assert_eq!(missing.session_id(), Some("new-session"));
    assert_eq!(
        missing.thread().preamble.first().map(|i| i.kind.clone()),
        Some(TurnItemKind::Error {
            message: "Could not reopen the conversation: Resource not found: old-session".into()
        })
    );
}

#[test]
fn shared_acp_servers_are_sent_on_both_resume_and_a_fresh_session() {
    let server = json!({"name":"project", "command":"soprano", "args":["agent-setup"], "env":[]});
    let (mut session, agent, _) = make_session();
    session.launch.mcp_servers = vec![server.clone()];
    agent.state().load_error = Some(JsonRpcError::new(-32_002, "Resource not found"));
    session.start(Some("old"));
    settle(&mut session);
    for (_, params) in &agent.requests()[1..] {
        assert_eq!(params["mcpServers"], json!([server]));
    }
    assert_eq!(agent.methods(), ["initialize", "session/load", "session/new"]);
}

#[test]
fn prompts_sent_during_a_turn_wait_and_go_out_when_it_ends() {
    let (mut session, agent, events) = started();

    assert!(session.send("First"));
    settle(&mut session);
    assert_eq!(agent.waiting_prompts(), 1);
    assert_eq!(session.phase(), &ChatPhase::Working);
    assert!(session.send("Second"));
    assert_eq!(session.queued_prompts(), vec!["Second"]);

    agent.send(json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": {"type": "text", "text": "Done."}}));
    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(agent.waiting_prompts(), 1);
    assert!(session.queued_prompts().is_empty());

    let thread = session.thread();
    assert_eq!(
        thread.turns.iter().map(|t| t.user_message.text.as_str()).collect::<Vec<_>>(),
        vec!["First", "Second"]
    );
    assert_eq!(
        thread.turns[0].items.iter().map(|i| i.kind.clone()).collect::<Vec<_>>(),
        vec![TurnItemKind::AssistantMessage { text: "Done.".into(), is_final: true }]
    );
    assert_eq!(thread.turns[0].status, TurnStatus::Completed);
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Running)));
    assert_eq!(agent.sent_prompts(), vec![json!("First"), json!("Second")]);
}

#[test]
fn steering_sends_into_the_running_turn_and_escape_cancels_it() {
    let (mut session, agent, _) = started();
    session.send("Refactor");
    settle(&mut session);
    assert_eq!(agent.waiting_prompts(), 1);

    assert!(session.steer("Keep the tests"));
    settle(&mut session);
    assert!(agent.methods().contains(&"_session/steering".to_owned()));
    assert!(session.queued_prompts().is_empty());
    assert_eq!(
        session.thread().turns.last().map(|t| t.steers.iter().map(|s| s.text.clone()).collect::<Vec<_>>()),
        Some(vec!["Keep the tests".to_owned()])
    );

    session.cancel();
    assert_eq!(
        agent.state().notifications.iter().map(|n| n.0.clone()).collect::<Vec<_>>(),
        vec!["session/cancel"]
    );
    assert!(session.thread().active_turn().and_then(|t| t.stop_requested_at).is_some());
    agent.end_turn("cancelled");
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(session.thread().turns.last().map(|t| t.status), Some(TurnStatus::Interrupted));
    assert_eq!(session.thread().turns.last().and_then(|t| t.stop_requested_at), None);
}

#[test]
fn a_message_the_agent_does_not_take_into_the_running_turn_is_sent_after_it() {
    // omp answers a steer it cannot place (its `/compact` runs outside a prompt, a turn is
    // just ending) with a result that asks for an ordinary prompt.
    for outcome in ["promptRequired", "failed"] {
        let (mut session, agent, _) = started();
        agent.state().steering_outcome = Some(outcome);
        session.send("Refactor");
        settle(&mut session);

        assert!(session.steer("Keep the tests"));
        settle(&mut session);
        // Not shown as part of the turn it never reached, and not lost.
        assert_eq!(session.thread().turns.last().map(|turn| turn.steers.len()), Some(0), "{outcome}");
        assert_eq!(session.queued_prompts(), vec!["Keep the tests".to_owned()], "{outcome}");

        agent.end_turn("end_turn");
        settle(&mut session);
        assert_eq!(agent.sent_prompts(), vec![json!("Refactor"), json!("Keep the tests")], "{outcome}");
    }
}

#[test]
fn stopping_a_turn_keeps_queued_prompts_until_the_next_turn_ends() {
    let (mut session, agent, _) = started();
    session.send("Long task");
    settle(&mut session);
    session.send("Follow-up");

    session.cancel();
    agent.end_turn("cancelled");
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(agent.waiting_prompts(), 0);
    assert_eq!(session.queued_prompts(), vec!["Follow-up"]);

    session.send("Something else first");
    settle(&mut session);
    assert_eq!(agent.waiting_prompts(), 1);
    assert_eq!(session.queued_prompts(), vec!["Follow-up"]);
    agent.end_turn("end_turn");
    settle(&mut session);
    assert!(session.queued_prompts().is_empty());
    assert_eq!(agent.waiting_prompts(), 1);
    assert_eq!(
        agent.sent_prompts(),
        vec![json!("Long task"), json!("Something else first"), json!("Follow-up")]
    );
}

#[test]
fn a_permission_request_waits_for_the_persons_choice_and_returns_it() {
    let (mut session, agent, events) = started();
    session.send("List files");
    settle(&mut session);

    let id = agent.ask(
        "session/request_permission",
        json!({
            "sessionId": "new-session",
            "toolCall": {"toolCallId": "t1", "title": "rm -rf build", "kind": "execute", "rawInput": {"command": "rm -rf build"}},
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
            ],
        }),
    );
    settle(&mut session);
    let Some(ChatInteraction::Permission(permission)) = session.interaction() else {
        panic!("no permission card")
    };
    assert_eq!(permission.title, "rm -rf build");
    assert_eq!(permission.detail, None);
    assert_eq!(
        permission.options.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
        vec!["Allow once", "Reject"]
    );
    assert_eq!(agent.answer(&id), None);
    assert_eq!(
        events.borrow().last(),
        Some(&AgentChatEvent::Status {
            status: AgentStatus::Waiting,
            waiting_reason: Some(AgentWaitingReason::Approval),
            notify: true,
            message: Some("rm -rf build".into()),
        })
    );
    let thread = session.thread();
    let pending = thread.active_turn().and_then(|t| t.pending_approval()).expect("pending approval");
    assert_eq!(pending.kind, ApprovalKind::Command);
    assert_eq!(pending.detail, "rm -rf build");

    session.choose_permission_option("reject_once");
    assert_eq!(
        agent.answer(&id),
        Some(Ok(json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}})))
    );
    assert_eq!(session.interaction(), None);
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Running)));
    // The turn keeps what was asked and the answer.
    let thread = session.thread();
    let turn = thread.active_turn().expect("running turn");
    let item = turn.items.last().expect("approval item");
    let TurnItemKind::Approval(request) = &item.kind else { panic!("no approval item") };
    assert_eq!(request.decision, Some(ApprovalDecision::Decline));
    assert_eq!(item.status, TurnItemStatus::Declined);
    assert_eq!(turn.pending_approval(), None);
}

#[test]
fn approve_and_decline_pick_allow_once_and_reject_once_and_more_holds_the_rest() {
    let options: &[ApprovalOption] = &[
        ApprovalOption::new("always", "Always allow", "allow_always"),
        ApprovalOption::new("once", "Allow once", "allow_once"),
        ApprovalOption::new("no", "Reject", "reject_once"),
        ApprovalOption::new("never", "Always reject", "reject_always"),
    ];
    assert_eq!(options.approve_option().map(|o| o.id.as_str()), Some("once"));
    assert_eq!(options.decline_option().map(|o| o.id.as_str()), Some("no"));
    assert_eq!(
        options.more_options().iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
        vec!["Always allow", "Always reject"]
    );
    assert_eq!(ApprovalDecision::of_option_kind("allow_always"), ApprovalDecision::AcceptForSession);
    assert_eq!(ApprovalDecision::of_option_kind("reject_always"), ApprovalDecision::Decline);
}

#[test]
fn a_question_form_becomes_fields_in_order_with_their_own_answer_keys() {
    let schema: Value = serde_json::from_str(
        r#"{"type":"object","properties":{
          "q10":{"type":"string","title":"Last?","oneOf":[{"const":"Yes","title":"Yes"}]},
          "q0":{"type":"string","title":"Which database?","description":"Storage","oneOf":[{"const":"SQLite","title":"SQLite","description":"Local file"},{"const":"Postgres","title":"Postgres"}],"default":"SQLite"},
          "q0__other":{"type":"string","title":"Other (type your own)"},
          "q2":{"type":"array","title":"Which targets?","items":{"anyOf":[{"const":"macOS","title":"macOS"},{"const":"Linux","title":"Linux"}]}}
        }}"#,
    )
    .expect("schema");
    let question = AgentChatQuestion::new("Answer 3 questions", &schema).expect("question");
    assert_eq!(question.fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), vec!["q0", "q2", "q10"]);
    let first = &question.fields[0];
    assert_eq!(first.title, "Which database?");
    assert_eq!(first.detail.as_deref(), Some("Storage"));
    assert_eq!(
        first.choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
        vec!["SQLite", "Postgres"]
    );
    assert_eq!(first.choices[0].detail.as_deref(), Some("Local file"));
    assert_eq!(first.other_key.as_deref(), Some("q0__other"));
    assert_eq!(first.preselected, ["SQLite"]);
    assert!(question.fields[1].allows_multiple);
    assert_eq!(question.fields[1].other_key, None);
}

#[test]
fn a_form_keeps_its_fields_in_the_order_sent_with_its_text_labels_and_checked_options() {
    // omp's `ask` form over ACP: named fields, the form's own text as the message, each radio as
    // `const` (its value) + `title` (its label), the checked one as `default`.
    let schema: Value = serde_json::from_str(
        r#"{"type":"object","properties":{
          "rollout":{"type":"string","title":"1. How far?","oneOf":[{"const":"dev_only","title":"Test on the dev store only"},{"const":"nothing","title":"Nothing yet"}]},
          "full_match":{"type":"string","title":"2. The rest","oneOf":[{"const":"ask_eric","title":"Keep $159 for now"},{"const":"leave","title":"Leave it"}],"default":"ask_eric"},
          "targets":{"type":"array","title":"3. Where?","items":{"anyOf":[{"const":"us","title":"US"},{"const":"uk","title":"UK"}]},"default":["uk"]}
        }}"#,
    )
    .expect("schema");
    let message = "The discount is built.\n\nThe rest needs a decision.";
    let question = AgentChatQuestion::new(message, &schema).expect("question");
    assert_eq!(
        question.fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
        vec!["rollout", "full_match", "targets"]
    );
    assert_eq!(
        question.fields[0].choices.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(),
        vec!["Test on the dev store only", "Nothing yet"]
    );
    assert_eq!(question.context(), Some(message));
    assert_eq!(
        question.preselected(),
        BTreeMap::from([
            ("full_match".to_owned(), vec!["Keep $159 for now".to_owned()]),
            ("targets".to_owned(), vec!["UK".to_owned()]),
        ])
    );
    // The preselected label goes back as the option's value.
    assert_eq!(
        Value::Object(question.content(&question.preselected())),
        json!({"full_match": "ask_eric", "targets": ["uk"]})
    );
}

#[test]
fn a_message_that_only_repeats_the_question_is_no_context() {
    let schema = json!({"type": "object", "properties": {
        "q0": {"type": "string", "title": "Pick one", "oneOf": [{"const": "A", "title": "A"}]},
    }});
    assert_eq!(AgentChatQuestion::new("Pick one", &schema).expect("question").context(), None);
    assert_eq!(AgentChatQuestion::new("", &schema).expect("question").context(), None);
}

#[test]
fn an_answered_question_goes_back_as_the_forms_content() {
    let (mut session, agent, _) = started();
    let id = agent.ask(
        "elicitation/create",
        json!({
            "mode": "form", "sessionId": "new-session", "message": "Pick one",
            "requestedSchema": {"type": "object", "properties": {
                "q0": {"type": "string", "title": "Pick one", "oneOf": [{"const": "A", "title": "A"}]},
            }},
        }),
    );
    settle(&mut session);
    let mut content = serde_json::Map::new();
    content.insert("q0".into(), json!("A"));
    session.answer_question(content);
    assert_eq!(agent.answer(&id), Some(Ok(json!({"action": "accept", "content": {"q0": "A"}}))));
    let thread = session.thread();
    let Some(TurnItemKind::UserInput(request)) =
        thread.turns.last().and_then(|t| t.items.last()).map(|i| &i.kind)
    else {
        panic!("no question item")
    };
    assert_eq!(request.answers, Some(BTreeMap::from([("q0".to_owned(), vec!["A".to_owned()])])));
}

#[test]
fn answers_by_question_become_the_forms_content_with_typed_answers_under_the_other_key() {
    let schema: Value = serde_json::from_str(
        r#"{"type":"object","properties":{
          "q0":{"type":"string","title":"Which database?","description":"Storage","oneOf":[{"const":"SQLite","title":"SQLite"}]},
          "q0__other":{"type":"string","title":"Other (type your own)"},
          "q1":{"type":"array","title":"Which targets?","items":{"anyOf":[{"const":"macOS","title":"macOS"},{"const":"Linux","title":"Linux"}]}},
          "q2":{"type":"string","title":"Anything else?"}
        }}"#,
    )
    .expect("schema");
    let question = AgentChatQuestion::new("Answer 3 questions", &schema).expect("question");
    let request = question.user_input_request("r");
    assert_eq!(
        request.questions.iter().map(|q| q.header.as_str()).collect::<Vec<_>>(),
        vec!["Storage", "", ""]
    );
    assert_eq!(request.questions.iter().map(|q| q.allows_other).collect::<Vec<_>>(), vec![true, false, true]);

    let answers = |pairs: &[(&str, &[&str])]| -> BTreeMap<String, Vec<String>> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), v.iter().map(|s| (*s).to_owned()).collect())).collect()
    };
    let picked =
        question.content(&answers(&[("q0", &["SQLite"]), ("q1", &["macOS", "Linux"]), ("q2", &["No"])]));
    assert_eq!(Value::Object(picked), json!({"q0": "SQLite", "q1": ["macOS", "Linux"], "q2": "No"}));
    let typed = question.content(&answers(&[("q0", &["DuckDB"]), ("q1", &[]), ("q2", &["No"])]));
    assert_eq!(Value::Object(typed.clone()), json!({"q0__other": "DuckDB", "q1": [], "q2": "No"}));
    assert_eq!(question.answers(&typed), answers(&[("q0", &["DuckDB"]), ("q1", &[]), ("q2", &["No"])]));
}

#[test]
fn titled_enums_and_enum_names_display_human_labels_while_returning_wire_values() {
    // Matches Antigravity (`agy acp`) and standard MCP/ACP elicitation schemas:
    // - `const` is a short machine value ("1", "2") while `title` is the human label
    // - single-underscore `q0_other` companion field for custom write-ins
    // - `enum` + `enumNames` for single- and multi-select fields
    let schema = json!({
        "type": "object",
        "properties": {
            "q0": {
                "type": "string",
                "title": "How should the mic button work?",
                "oneOf": [
                    {"const": "1", "title": "(Recommended) Trigger macOS Dictation"},
                    {"const": "2", "title": "Skip for now"},
                    {"const": "3", "title": "Add Whisper STT", "description": "Local model"}
                ],
                "default": "1"
            },
            "q0_other": {"type": "string", "title": "Other"},
            "q1": {
                "type": "array",
                "title": "Which views?",
                "items": {
                    "anyOf": [
                        {"const": "chat", "title": "Chat UI tabs"},
                        {"const": "dash", "title": "Agent Dashboard"}
                    ]
                }
            },
            "q2": {
                "type": "string",
                "title": "Branch?",
                "enum": ["feat", "main"],
                "enumNames": ["New feature branch", "Directly on main"]
            }
        }
    });
    let question = AgentChatQuestion::new("Questions", &schema).expect("question");
    // Companion `q0_other` is paired with `q0`, not shown as a separate question.
    assert_eq!(question.fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(), vec!["q0", "q1", "q2"]);
    assert_eq!(question.fields[0].other_key.as_deref(), Some("q0_other"));
    assert_eq!(question.fields[0].preselected, ["(Recommended) Trigger macOS Dictation"]);

    // The UI sees human-readable labels, never raw "1"/"2"/"3".
    let request = question.user_input_request("r");
    assert_eq!(
        request.questions[0].options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
        vec!["(Recommended) Trigger macOS Dictation", "Skip for now", "Add Whisper STT"]
    );
    assert_eq!(request.questions[0].options[2].description.as_deref(), Some("Local model"));
    assert!(request.questions[0].allows_other);
    assert_eq!(
        request.questions[2].options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
        vec!["New feature branch", "Directly on main"]
    );

    // Picking by label sends wire `const`/`enum` values back to the agent, and decodes back to
    // human labels for the timeline.
    let picked = BTreeMap::from([
        ("q0".into(), vec!["(Recommended) Trigger macOS Dictation".into()]),
        ("q1".into(), vec!["Chat UI tabs".into(), "Agent Dashboard".into()]),
        ("q2".into(), vec!["Directly on main".into()]),
    ]);
    let content = question.content(&picked);
    assert_eq!(Value::Object(content.clone()), json!({"q0": "1", "q1": ["chat", "dash"], "q2": "main"}));
    assert_eq!(question.answers(&content), picked);

    // Typing a custom answer sends it under `q0_other`.
    let custom = BTreeMap::from([
        ("q0".into(), vec!["Use push-to-talk".into()]),
        ("q1".into(), vec!["Chat UI tabs".into()]),
        ("q2".into(), vec!["New feature branch".into()]),
    ]);
    let custom_content = question.content(&custom);
    assert_eq!(
        Value::Object(custom_content.clone()),
        json!({"q0_other": "Use push-to-talk", "q1": ["chat"], "q2": "feat"})
    );
    assert_eq!(question.answers(&custom_content), custom);
}

#[test]
fn an_agent_that_exits_mid_turn_fails_the_turn_with_its_exit_reason() {
    let (mut session, agent, events) = started();
    session.send("Go");
    settle(&mut session);
    agent.send(json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "name": "bash", "title": "$ make", "status": "pending", "rawInput": {"command": "make"}}));

    agent.exit(1, "boot\nerror: Config overlay not found");
    settle(&mut session);
    assert!(!session.is_running());

    let thread = session.thread();
    assert_eq!(
        thread.turns.last().and_then(|t| t.items.first()).map(|i| i.status),
        Some(TurnItemStatus::Interrupted)
    );
    let reason = "The agent exited with status 1:\nboot\nerror: Config overlay not found";
    assert_eq!(session.phase(), &ChatPhase::Stopped(Some(reason.into())));
    // The turn failed with the exit, never "You stopped", and says why once.
    let turn = thread.turns.last().expect("turn");
    assert_eq!(turn.status, TurnStatus::Failed);
    assert_eq!(turn.failure_message.as_deref(), Some(reason));
    assert_eq!(turn.items.len(), 1);
    assert_eq!(
        events.borrow().last(),
        Some(&AgentChatEvent::Status {
            status: AgentStatus::Error,
            waiting_reason: None,
            notify: true,
            message: Some(reason.into())
        })
    );
    assert!(!session.send("Again"));
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RestartPath {
    Restart,
    StopThenRestart,
    RestartTwice,
}

fn restart_waits_for_the_old_agent(path: RestartPath) {
    let first = FakeAgent::default();
    let second = FakeAgent::default();
    let peers = Rc::new(RefCell::new(vec![first.clone(), second.clone()]));
    let factory_peers = Rc::clone(&peers);
    let mut session = AgentChatSession::with_peer_factory(
        launch(),
        Box::new(move |_| Box::new(factory_peers.borrow_mut().remove(0))),
    );
    let events: Events = Rc::default();
    let recorded = Rc::clone(&events);
    session.set_on_event(move |event| recorded.borrow_mut().push(event.clone()));
    session.start(None);
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    let reported = events.borrow().len();

    match path {
        RestartPath::Restart => session.restart(None),
        RestartPath::StopThenRestart => {
            session.stop();
            session.restart(None);
        }
        RestartPath::RestartTwice => {
            session.restart(None);
            settle(&mut session);
            session.restart(None);
        }
    }
    assert!(first.is_terminated());
    // The old process still holds the conversation: nothing opens it yet.
    settle(&mut session);
    assert!(second.requests().is_empty());
    assert_eq!(session.phase(), &ChatPhase::Starting);

    first.exit(0, "");
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(second.methods(), vec!["initialize", "session/load"]);
    assert_eq!(second.requests().last().map(|r| r.1["sessionId"].clone()), Some(json!("new-session")));
    // Only a stop the person asked for reports one.
    let stopped = events.borrow()[reported..].contains(&AgentChatEvent::status(AgentStatus::Stopped));
    assert_eq!(stopped, path == RestartPath::StopThenRestart);
}

#[test]
fn restarting_waits_for_the_old_agent_to_exit_then_reopens_the_conversation() {
    restart_waits_for_the_old_agent(RestartPath::Restart);
}

#[test]
fn stopping_then_restarting_waits_for_the_old_agent_to_exit_then_reopens_the_conversation() {
    restart_waits_for_the_old_agent(RestartPath::StopThenRestart);
}

#[test]
fn restarting_twice_waits_for_the_old_agent_to_exit_then_reopens_the_conversation() {
    restart_waits_for_the_old_agent(RestartPath::RestartTwice);
}

#[test]
fn only_agents_that_serve_acp_open_as_a_chat() {
    let spec = LaunchSpec {
        argv: vec!["omp".into(), "acp".into()],
        cwd: PathBuf::from("/work/repo"),
        env: Vec::new(),
    };
    let launch = AgentChatLaunch::new(&DefaultAgents::omp(), spec.clone()).expect("omp chats");
    assert_eq!(launch.tool_style, AcpToolStyle::Omp);
    assert_eq!(launch.working_directory(), "/work/repo");
    let codex = AgentChatLaunch::new(&DefaultAgents::codex(), spec.clone()).expect("codex chats");
    assert_eq!(codex.tool_style, AcpToolStyle::Generic);
    assert_eq!(AgentChatLaunch::new(&DefaultAgents::terminal(), spec), None);
    assert_eq!(
        AgentChatLaunch::chat_profiles().iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        vec!["codex", "claude-code", "opencode", "omp", "agy", "hermes"]
    );
}

#[test]
fn the_agents_commands_feed_the_slash_menu_and_compact_sends_its_command() {
    let (mut session, agent, _) = started();
    assert!(!session.can_compact());
    agent.send(json!({"sessionUpdate": "available_commands_update", "availableCommands": [
        {"name": "compact", "description": "Compact the conversation", "input": {"hint": "[focus]"}},
        {"name": "review", "description": ""},
    ]}));
    settle(&mut session);
    assert_eq!(
        session.commands(),
        &[
            AgentChatCommand {
                name: "compact".into(),
                description: Some("Compact the conversation".into()),
                hint: Some("[focus]".into())
            },
            AgentChatCommand { name: "review".into(), description: None, hint: None },
        ]
    );
    assert_eq!(session.commands()[0].insert_text(), "/compact ");
    assert!(session.can_compact());

    session.compact();
    settle(&mut session);
    assert_eq!(agent.waiting_prompts(), 1);
    assert_eq!(agent.sent_prompts().last(), Some(&json!("/compact")));
    assert!(!session.can_compact());
}

#[test]
fn a_queued_prompt_can_be_removed_or_steered_in_by_its_id() {
    let (mut session, agent, _) = started();
    session.send("Work");
    settle(&mut session);
    session.send("Later");
    session.send("Now");
    let queue = session.thread().queue;
    assert_eq!(queue.iter().map(|m| m.text.as_str()).collect::<Vec<_>>(), vec!["Later", "Now"]);
    assert_ne!(queue[0].id, queue[1].id);

    session.remove_queued_prompt(&queue[0].id);
    session.send_queued_prompt_now(&queue[1].id);
    assert!(session.queued_prompts().is_empty());
    settle(&mut session);
    assert!(agent.methods().contains(&"_session/steering".to_owned()));
    assert_eq!(
        session.thread().active_turn().map(|t| t.steers.iter().map(|s| s.text.clone()).collect::<Vec<_>>()),
        Some(vec!["Now".to_owned()])
    );
}

#[test]
fn model_mode_plan_and_context_updates_change_what_the_chat_shows() {
    let (mut session, agent, _) = started();
    session.set_config_option("model", "a/two");
    settle(&mut session);
    assert_eq!(
        agent.requests().last().map(|r| r.1.clone()),
        Some(json!({"sessionId": "new-session", "configId": "model", "value": "a/two"}))
    );

    agent.send(json!({"sessionUpdate": "plan", "entries": [
        {"content": "Read the code", "status": "completed"},
        {"content": "Fix it", "status": "in_progress"},
        {"content": "", "status": "pending"},
        {"content": "Test it"},
    ]}));
    agent.send(json!({"sessionUpdate": "usage_update", "used": 1200, "size": 200000}));
    agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": [
        {"id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "default",
         "options": [{"value": "default", "name": "Default"}, {"value": "plan", "name": "Plan"}]},
    ]}));
    agent.send(json!({"sessionUpdate": "current_mode_update", "currentModeId": "plan"}));
    settle(&mut session);

    assert_eq!(
        session.plan().iter().map(|e| (e.content.as_str(), e.status)).collect::<Vec<_>>(),
        vec![
            ("Read the code", PlanEntryStatus::Completed),
            ("Fix it", PlanEntryStatus::InProgress),
            ("Test it", PlanEntryStatus::Pending),
        ]
    );
    assert_eq!(session.context_usage(), Some((1200, 200_000)));
    assert_eq!(session.config_options().iter().map(|o| o.current_name()).collect::<Vec<_>>(), vec!["Plan"]);
}

#[test]
fn a_fully_completed_plan_is_cleared_when_the_next_prompt_starts() {
    let (mut session, agent, _) = started();
    let contents =
        |session: &AgentChatSession| session.plan().iter().map(|e| e.content.clone()).collect::<Vec<_>>();

    session.send("Fix it");
    settle(&mut session);
    agent.send(json!({"sessionUpdate": "plan", "entries": [
        {"content": "Read", "status": "completed"},
        {"content": "Fix", "status": "completed"},
    ]}));
    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(contents(&session), vec!["Read", "Fix"], "the finished plan shows until the next turn");

    session.send("Now the tests");
    settle(&mut session);
    assert!(session.plan().is_empty(), "a finished plan does not come back for the next turn");

    agent.send(json!({"sessionUpdate": "plan", "entries": [
        {"content": "Write", "status": "completed"},
        {"content": "Run", "status": "in_progress"},
    ]}));
    agent.end_turn("end_turn");
    settle(&mut session);
    session.send("Keep going");
    settle(&mut session);
    assert_eq!(contents(&session), vec!["Write", "Run"], "an unfinished plan stays");
}

#[test]
fn a_conversation_started_with_a_model_gets_it_before_its_first_prompt() {
    let (mut session, agent, _) = make_session();
    // The agent offers neither a thinking level nor a model a/nine: both are skipped.
    session.set_opening_options(vec![
        ("thinking".into(), "high".into()),
        ("model".into(), "a/two".into()),
        ("model".into(), "a/nine".into()),
    ]);
    session.start(None);
    assert!(session.send("Fix the totals"));
    settle(&mut session);

    assert_eq!(
        agent.methods(),
        vec!["initialize", "session/new", "session/set_config_option", "session/prompt"]
    );
    assert_eq!(
        agent.requests()[2].1,
        json!({"sessionId": "new-session", "configId": "model", "value": "a/two"})
    );
    assert!(!session.has_opening_options());
    assert_eq!(session.phase(), &ChatPhase::Working);
}

#[test]
fn opening_settings_the_conversation_already_has_send_nothing() {
    let (mut session, agent, _) = started();
    session.set_opening_options(vec![("model".into(), "a/one".into())]);
    assert!(session.send("Hello"));
    settle(&mut session);
    assert_eq!(agent.methods(), vec!["initialize", "session/new", "session/prompt"]);
}

#[test]
fn probing_reads_what_a_new_conversation_offers_and_ends_the_agent() {
    let (session, agent, _) = make_session();
    let options = session
        .probe_config_options(vec![("model".into(), "a/two".into())], std::time::Duration::from_secs(5));

    assert_eq!(options.iter().map(|option| option.id.as_str()).collect::<Vec<_>>(), vec!["model"]);
    assert_eq!(agent.methods(), vec!["initialize", "session/new", "session/set_config_option"]);
    assert!(agent.is_terminated());
}

#[test]
fn a_restart_before_an_opening_setting_is_answered_applies_it_again_then_sends_the_prompt() {
    let first = FakeAgent::default();
    first.state().holds_settings = true;
    let second = FakeAgent::default();
    second.state().load_reports_settings = true;
    let peers = Rc::new(RefCell::new(vec![first.clone(), second.clone()]));
    let mut session = AgentChatSession::with_peer_factory(
        launch(),
        Box::new(move |_| Box::new(peers.borrow_mut().remove(0))),
    );
    session.set_opening_options(vec![("model".into(), "a/two".into())]);
    session.start(None);
    assert!(session.send("Fix the totals"));
    settle(&mut session);
    // The setting is with the agent, and the prompt waits for its answer.
    assert_eq!(first.methods().last().map(String::as_str), Some("session/set_config_option"));
    assert!(session.has_opening_options());

    // The agent goes away without answering: the conversation it reopens gets the setting
    // again, and the prompt after it.
    session.restart(None);
    first.exit(0, "");
    settle(&mut session);
    assert_eq!(
        second.methods(),
        vec!["initialize", "session/load", "session/set_config_option", "session/prompt"]
    );
    assert_eq!(second.requests()[2].1["value"], json!("a/two"));
    assert!(!session.has_opening_options());
}

#[test]
fn an_agent_that_exits_before_answering_an_opening_setting_does_not_hold_later_prompts() {
    let first = FakeAgent::default();
    first.state().holds_settings = true;
    let second = FakeAgent::default();
    let peers = Rc::new(RefCell::new(vec![first.clone(), second.clone()]));
    let mut session = AgentChatSession::with_peer_factory(
        launch(),
        Box::new(move |_| Box::new(peers.borrow_mut().remove(0))),
    );
    session.set_opening_options(vec![("model".into(), "a/two".into())]);
    session.start(None);
    settle(&mut session);
    first.exit(1, "boom");
    settle(&mut session);
    assert!(!session.is_running());

    // Started again, on a conversation that reports no settings: the prompt goes out.
    session.restart(None);
    settle(&mut session);
    assert!(session.send("Hello"));
    settle(&mut session);
    assert_eq!(second.sent_prompts(), vec![json!("Hello")]);
}

// AgentChatTabTests: the part that is the session's — what the chat reports to its tab.
#[test]
fn the_chat_reports_status_conversation_and_title_to_its_tab() {
    let (mut session, agent, events) = started();
    assert!(
        events
            .borrow()
            .contains(&AgentChatEvent::Conversation { id: "new-session".into(), cwd: "/work/repo".into() })
    );
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Idle)));

    assert!(session.send("Hello"));
    settle(&mut session);
    assert_eq!(agent.waiting_prompts(), 1);
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Running)));

    agent.send(json!({"sessionUpdate": "session_info_update", "title": "Greet the user"}));
    settle(&mut session);
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::Title("Greet the user".into())));

    // Stopping a chat leaves it stopped.
    session.stop();
    assert!(!session.is_running());
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Stopped)));
    assert_eq!(session.thread().turns.last().map(|t| t.status), Some(TurnStatus::Interrupted));
}

#[test]
fn a_waker_set_after_the_agent_started_is_still_woken() {
    let (mut session, agent, _) = started();
    let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&woken);
    session.set_waker(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    agent.send(json!({"sessionUpdate": "session_info_update", "title": "Hi"}));
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn starting_while_an_agent_runs_retires_it_and_waits_for_it_to_exit() {
    let first = FakeAgent::default();
    let second = FakeAgent::default();
    let peers = Rc::new(RefCell::new(vec![first.clone(), second.clone()]));
    let factory_peers = Rc::clone(&peers);
    let mut session = AgentChatSession::with_peer_factory(
        launch(),
        Box::new(move |_| Box::new(factory_peers.borrow_mut().remove(0))),
    );
    session.start(None);
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);

    session.start(None);
    assert!(first.is_terminated());
    let id = first
        .ask("session/request_permission", json!({"options": [{"optionId": "a", "kind": "allow_once"}]}));
    settle(&mut session);
    assert_eq!(
        first.answer(&id),
        Some(Err(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "Session closed")))
    );
    assert!(second.requests().is_empty());

    first.exit(0, "");
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(second.methods(), vec!["initialize", "session/new"]);
}

fn permission_params(tool: &str) -> Value {
    json!({
        "sessionId": "new-session",
        "toolCall": {"toolCallId": tool, "title": format!("$ {tool}"), "kind": "execute"},
        "options": [
            {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
            {"optionId": "reject_once", "name": "Reject", "kind": "reject_once"},
        ],
    })
}

fn question_params() -> Value {
    json!({
        "mode": "form", "sessionId": "new-session", "message": "Pick one",
        "requestedSchema": {"type": "object", "properties": {
            "q0": {"type": "string", "title": "Pick one", "oneOf": [{"const": "A", "title": "A"}]},
        }},
    })
}

fn permission_title(session: &AgentChatSession) -> Option<String> {
    match session.interaction() {
        Some(ChatInteraction::Permission(permission)) => Some(permission.title.clone()),
        _ => None,
    }
}

#[test]
fn a_second_permission_request_waits_until_the_first_is_answered() {
    let (mut session, agent, events) = started();
    session.send("Build both");
    settle(&mut session);
    let first = agent.ask("session/request_permission", permission_params("make"));
    let second = agent.ask("session/request_permission", permission_params("test"));
    settle(&mut session);

    // The first stays on screen and unanswered; the second waits behind it.
    assert_eq!(permission_title(&session).as_deref(), Some("$ make"));
    assert_eq!(agent.answer(&first), None);
    assert_eq!(agent.answer(&second), None);
    assert_eq!(session.thread().active_turn().map(|t| t.items.len()), Some(1));

    session.choose_permission_option("allow_once");
    assert_eq!(
        agent.answer(&first),
        Some(Ok(json!({"outcome": {"outcome": "selected", "optionId": "allow_once"}})))
    );
    assert_eq!(permission_title(&session).as_deref(), Some("$ test"));
    assert_eq!(
        events.borrow().last(),
        Some(&AgentChatEvent::Status {
            status: AgentStatus::Waiting,
            waiting_reason: Some(AgentWaitingReason::Approval),
            notify: true,
            message: Some("$ test".into()),
        })
    );
    let pending = session.thread().active_turn().and_then(|t| t.pending_approval().cloned());
    assert_eq!(pending.map(|p| p.detail), Some("test".to_owned()));

    session.choose_permission_option("reject_once");
    assert_eq!(
        agent.answer(&second),
        Some(Ok(json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}})))
    );
    assert_eq!(session.interaction(), None);
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Running)));
}

#[test]
fn a_reply_while_an_approval_waits_declines_it_and_steers_the_turn() {
    let (mut session, agent, _) = started();
    session.send("Clean up");
    settle(&mut session);
    let id = agent.ask("session/request_permission", permission_params("rm"));
    settle(&mut session);
    assert_eq!(permission_title(&session).as_deref(), Some("$ rm"));

    assert!(session.reply("no, use the other file"));
    settle(&mut session);
    assert_eq!(
        agent.answer(&id),
        Some(Ok(json!({"outcome": {"outcome": "selected", "optionId": "reject_once"}})))
    );
    assert_eq!(session.interaction(), None);
    assert!(agent.methods().contains(&"_session/steering".to_owned()));
    assert!(session.queued_prompts().is_empty(), "the reply does not wait in the queue");
    assert_eq!(
        session.thread().turns.last().map(|t| t.steers.iter().map(|s| s.text.clone()).collect::<Vec<_>>()),
        Some(vec!["no, use the other file".to_owned()])
    );
}

#[test]
fn a_reply_without_a_pending_approval_is_sent_like_any_message() {
    let (mut session, agent, _) = started();
    assert!(!session.reply("   "));
    assert!(session.reply("Hello"));
    settle(&mut session);
    assert_eq!(agent.sent_prompts(), vec![json!("Hello")]);

    // While the turn runs, it waits in the queue as before.
    assert!(session.reply("Then this"));
    assert_eq!(session.queued_prompts(), vec!["Then this".to_owned()]);
    assert!(!agent.methods().contains(&"_session/steering".to_owned()));
}

#[test]
fn a_turn_that_ends_withdraws_every_request_still_waiting() {
    let (mut session, agent, _) = started();
    session.send("Build both");
    settle(&mut session);
    let first = agent.ask("session/request_permission", permission_params("make"));
    let second = agent.ask("elicitation/create", question_params());
    settle(&mut session);

    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(agent.answer(&first), Some(Ok(json!({"outcome": {"outcome": "cancelled"}}))));
    assert_eq!(agent.answer(&second), Some(Ok(json!({"action": "cancel"}))));
    assert_eq!(session.interaction(), None);
}

#[test]
fn a_withdrawn_question_returns_the_tab_to_working() {
    let (mut session, agent, events) = started();
    session.send("Plan it");
    settle(&mut session);
    let question = agent.ask("elicitation/create", question_params());
    settle(&mut session);
    assert!(matches!(session.interaction(), Some(ChatInteraction::Question(_))));

    // A cancel for some other request leaves the question alone.
    agent.notify("$/cancel_request", json!({"requestId": "agent-99"}));
    settle(&mut session);
    assert!(matches!(session.interaction(), Some(ChatInteraction::Question(_))));

    agent.notify("$/cancel_request", json!({"requestId": question}));
    settle(&mut session);
    assert_eq!(session.interaction(), None);
    assert_eq!(events.borrow().last(), Some(&AgentChatEvent::status(AgentStatus::Running)));
    assert_eq!(
        agent.answer(&question),
        Some(Err(JsonRpcError::new(JsonRpcError::REQUEST_CANCELLED, "Request cancelled")))
    );
    let thread = session.thread();
    let item = thread.active_turn().and_then(|t| t.items.last()).expect("question item");
    assert_eq!(item.status, TurnItemStatus::Declined);
}

#[test]
fn a_withdrawn_request_that_still_waits_is_never_shown() {
    let (mut session, agent, _) = started();
    session.send("Build both");
    settle(&mut session);
    let first = agent.ask("session/request_permission", permission_params("make"));
    let second = agent.ask("session/request_permission", permission_params("test"));
    settle(&mut session);

    agent.notify("$/cancel_request", json!({"requestId": second}));
    settle(&mut session);
    assert_eq!(permission_title(&session).as_deref(), Some("$ make"));
    session.choose_permission_option("allow_once");
    assert!(agent.answer(&first).is_some_and(|a| a.is_ok()));
    assert_eq!(session.interaction(), None);
}

#[test]
fn stopping_a_chat_while_it_reopens_its_conversation_leaves_no_turn_running() {
    let (mut session, agent, _) = make_session();
    agent.state().holds_load = true;
    session.start(Some("old-session"));
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Starting);
    agent.send(json!({"sessionUpdate": "user_message_chunk", "messageId": "u1", "content": {"type": "text", "text": "Old question"}}));
    agent.send(json!({"sessionUpdate": "agent_message_chunk", "messageId": "a1", "content": {"type": "text", "text": "Thinking about"}}));
    settle(&mut session);
    assert!(session.thread().is_running());

    session.stop();
    assert!(!session.thread().is_running());
    assert!(!session.builder().is_replaying());
    assert_eq!(session.thread().turns.last().map(|t| t.status), Some(TurnStatus::Completed));
}

#[test]
fn a_model_chosen_while_the_chat_restarts_is_applied_once_the_conversation_opens() {
    let first = FakeAgent::default();
    let second = FakeAgent::default();
    second.state().load_reports_settings = true;
    let peers = Rc::new(RefCell::new(vec![first.clone(), second.clone()]));
    let mut session = AgentChatSession::with_peer_factory(
        launch(),
        Box::new(move |_| Box::new(peers.borrow_mut().remove(0))),
    );
    session.start(None);
    settle(&mut session);

    // The old process is still ending: the choice is kept, and the chip shows it.
    session.restart(None);
    session.set_config_option("model", "a/two");
    assert_eq!(session.config_options().iter().map(|o| o.current_name()).collect::<Vec<_>>(), vec!["Two"]);
    assert!(session.send("Fix the totals"));

    first.exit(0, "");
    settle(&mut session);
    assert_eq!(
        second.methods(),
        vec!["initialize", "session/load", "session/set_config_option", "session/prompt"]
    );
    assert_eq!(second.requests()[2].1["value"], json!("a/two"));
}

#[test]
fn a_steer_the_agent_rejects_is_queued_for_after_the_turn() {
    let (mut session, agent, _) = started();
    agent.state().steering_error = Some(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "busy"));
    session.send("Refactor");
    settle(&mut session);

    assert!(session.steer("Also update the docs"));
    settle(&mut session);
    let thread = session.thread();
    let turn = thread.turns.last().expect("turn");
    assert!(turn.steers.is_empty());
    assert_eq!(
        turn.items.last().map(|i| i.kind.clone()),
        Some(TurnItemKind::Error { message: "Could not steer the agent: busy".into() })
    );
    assert_eq!(session.queued_prompts(), vec!["Also update the docs".to_owned()]);

    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(agent.sent_prompts(), vec![json!("Refactor"), json!("Also update the docs")]);
}

#[test]
fn a_conversation_that_cannot_open_reports_one_error_with_its_cause() {
    let (mut session, agent, events) = make_session();
    agent.state().new_error = Some(JsonRpcError::new(-32_000, "Folder not allowed"));
    session.start(None);
    settle(&mut session);
    assert!(agent.is_terminated());

    // The process ends from the signal the session sent it.
    agent.exit(15, "");
    settle(&mut session);
    let reason = "The agent could not start a conversation: Folder not allowed";
    assert_eq!(session.phase(), &ChatPhase::Stopped(Some(reason.into())));
    assert_eq!(
        session.thread().preamble.iter().map(|i| i.kind.clone()).collect::<Vec<_>>(),
        vec![TurnItemKind::Error { message: reason.into() }]
    );
    assert_eq!(
        events.borrow().last(),
        Some(&AgentChatEvent::Status {
            status: AgentStatus::Error,
            waiting_reason: None,
            notify: true,
            message: Some(reason.into()),
        })
    );
}

#[test]
fn an_aborted_compaction_removes_its_progress_notice() {
    let (mut session, agent, _) = started();
    session.send("Hello");
    settle(&mut session);
    let notices = |session: &AgentChatSession| -> Vec<TurnItemKind> {
        session
            .thread()
            .turns
            .last()
            .map(|t| t.items.iter().map(|i| i.kind.clone()).collect())
            .unwrap_or_default()
    };

    agent.notify("_omp/compaction/start", json!({}));
    settle(&mut session);
    assert_eq!(notices(&session), vec![TurnItemKind::Notice { text: "Compacting context…".into() }]);
    agent.notify("_omp/compaction/end", json!({"aborted": true}));
    settle(&mut session);
    assert_eq!(notices(&session), Vec::new());

    // A compaction that went through is one row.
    agent.notify("_omp/compaction/start", json!({}));
    agent.notify("_omp/compaction/end", json!({}));
    settle(&mut session);
    assert_eq!(notices(&session), vec![TurnItemKind::Notice { text: "Context compacted".into() }]);

    // An agent that only reports the end still gets its row.
    agent.notify("_omp/compaction/end", json!({"errorMessage": "too large"}));
    settle(&mut session);
    assert_eq!(
        notices(&session).last(),
        Some(&TurnItemKind::Error { message: "Context compaction failed: too large".into() })
    );
}

#[test]
fn a_turn_followed_by_a_queued_message_does_not_notify() {
    let (mut session, agent, events) = started();
    session.send("First");
    settle(&mut session);
    session.send("Second");
    let turn_ended = |events: &Events| {
        events.borrow().iter().any(|e| {
            matches!(e, AgentChatEvent::Status { waiting_reason: Some(AgentWaitingReason::TurnEnded), .. })
        })
    };

    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(agent.sent_prompts(), vec![json!("First"), json!("Second")]);
    assert!(!turn_ended(&events));

    agent.send(json!({"sessionUpdate": "agent_message_chunk", "messageId": "m2", "content": {"type": "text", "text": "Both done."}}));
    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(
        events.borrow().last(),
        Some(&AgentChatEvent::Status {
            status: AgentStatus::Waiting,
            waiting_reason: Some(AgentWaitingReason::TurnEnded),
            notify: true,
            message: Some("Both done.".into()),
        })
    );
}

#[test]
fn handoff_context_prepends_only_to_the_first_wire_prompt_and_keeps_the_user_bubble_clean() {
    let (mut session, agent, _) = started();
    session.set_handoff_context(Some("<conversation_handoff>\nPrior work.\n</conversation_handoff>".into()));

    assert!(session.send("Continue with tests"));
    settle(&mut session);
    assert_eq!(session.thread().turns[0].user_message.text, "Continue with tests");
    assert_eq!(
        agent.sent_prompts(),
        vec![json!("<conversation_handoff>\nPrior work.\n</conversation_handoff>\n\nContinue with tests")]
    );

    agent.end_turn("end_turn");
    settle(&mut session);
    assert!(session.send("Second message"));
    settle(&mut session);
    assert_eq!(
        agent.sent_prompts()[1],
        json!("Second message"),
        "handoff context is consumed after the first prompt"
    );
}

#[test]
fn seeded_config_options_show_while_starting_and_apply_changes_when_open() {
    let (mut session, agent, _) = make_session();
    let cached = AgentChatConfigOption::parse(Some(&settings()));
    session.seed_config_options(cached);
    assert_eq!(session.config_options().len(), 1);
    assert_eq!(session.config_options()[0].current_value, "a/one");

    // Start the session (before processing initialize / session/new) and pick another model while Starting.
    agent.state().holds_settings = true;
    session.start(None);
    assert_eq!(*session.phase(), ChatPhase::Starting);
    session.set_config_option("model", "a/two");
    assert_eq!(session.config_options()[0].current_value, "a/two");

    // Even after session/new returns with the server default `a/one`, the pre-selected `a/two`
    // stays visible while `session/set_config_option` is in flight.
    settle(&mut session);
    assert_eq!(*session.phase(), ChatPhase::Ready);
    assert_eq!(session.config_options()[0].current_value, "a/two");
    assert!(agent.requests().iter().any(|(m, p)| {
        m == "session/set_config_option" && p["configId"] == "model" && p["value"] == "a/two"
    }));
}

/// The settings the session last reported for keeping, if any.
fn kept(events: &Events) -> Option<Vec<(String, String)>> {
    events.borrow().iter().rev().find_map(|event| match event {
        AgentChatEvent::Settings(options) => Some(options.clone()),
        _ => None,
    })
}

fn model_is(value: &str) -> Vec<(String, String)> {
    vec![("model".to_owned(), value.to_owned())]
}

/// The agent's report that the conversation is on `model`.
fn report_model(agent: &FakeAgent, model: &str) {
    let mut options = settings();
    options[0]["currentValue"] = json!(model);
    agent.send(json!({"sessionUpdate": "config_option_update", "configOptions": options}));
}

#[test]
fn a_reopened_conversation_goes_back_to_the_model_it_was_on() {
    let (mut session, agent, events) = started();
    assert_eq!(kept(&events), Some(model_is("a/one")));
    session.set_config_option("model", "a/two");
    report_model(&agent, "a/two");
    settle(&mut session);
    let saved = kept(&events).expect("reported");
    assert_eq!(saved, model_is("a/two"));

    // The app starts again: another session on the same conversation, whose agent reports its
    // default model.
    let (mut session, agent, events) = make_session();
    agent.state().load_reports_settings = true;
    agent.state().holds_settings = true;
    session.seed_config_options(AgentChatConfigOption::parse(Some(&settings())));
    session.set_kept_options(saved);
    session.start(Some("new-session"));
    assert_eq!(session.config_options()[0].current_value, "a/two", "shown while it opens");
    assert!(session.send("Go on"));
    settle(&mut session);
    assert_eq!(agent.methods(), vec!["initialize", "session/load", "session/set_config_option"]);
    assert_eq!(agent.requests()[2].1["value"], json!("a/two"));
    assert!(agent.sent_prompts().is_empty(), "the message waits for the model");
    assert_eq!(kept(&events), None, "the agent's default does not replace the kept model");
}

#[test]
fn a_restarted_agent_goes_back_to_the_model_the_conversation_was_on() {
    let first = FakeAgent::default();
    let second = FakeAgent::default();
    second.state().load_reports_settings = true;
    let peers = Rc::new(RefCell::new(vec![first.clone(), second.clone()]));
    let mut session = AgentChatSession::with_peer_factory(
        launch(),
        Box::new(move |_| Box::new(peers.borrow_mut().remove(0))),
    );
    session.start(None);
    settle(&mut session);
    report_model(&first, "a/two");
    settle(&mut session);

    session.restart(None);
    first.exit(0, "");
    settle(&mut session);
    assert_eq!(second.methods(), vec!["initialize", "session/load", "session/set_config_option"]);
    assert_eq!(second.requests()[2].1["value"], json!("a/two"));
}

#[test]
fn a_model_chosen_while_the_conversation_reopens_wins_over_the_kept_one() {
    let (mut session, agent, events) = make_session();
    agent.state().load_reports_settings = true;
    session.set_kept_options(model_is("a/two"));
    session.start(Some("old-session"));
    session.set_config_option("model", "a/one");
    settle(&mut session);
    assert_eq!(agent.methods(), vec!["initialize", "session/load"], "it is on that model already");
    assert_eq!(kept(&events), Some(model_is("a/one")));
}

/// What the session reported for new chats to start with, in order.
fn picked(events: &Events) -> Vec<Vec<(String, String)>> {
    let events = events.borrow();
    let picked = events.iter().filter_map(|event| match event {
        AgentChatEvent::Picked(options) => Some(options.clone()),
        _ => None,
    });
    picked.collect()
}

#[test]
fn only_a_model_the_person_picks_is_reported_for_new_chats() {
    let (mut session, agent, events) = make_session();
    session.set_opening_options(model_is("a/two"));
    session.start(None);
    settle(&mut session);
    assert_eq!(kept(&events), Some(model_is("a/two")), "the tab saves the model it opened with");
    report_model(&agent, "a/one");
    settle(&mut session);
    assert!(picked(&events).is_empty(), "neither opening settings nor the agent's changes are picks");

    // The model it is on already, picked again.
    session.set_config_option("model", "a/one");
    assert_eq!(picked(&events), [model_is("a/one")]);
    session.set_config_option("model", "a/two");
    report_model(&agent, "a/two");
    settle(&mut session);
    assert_eq!(picked(&events).last(), Some(&model_is("a/two")));
}

#[test]
fn a_model_picked_while_a_new_chat_starts_is_reported_for_new_chats() {
    let (mut session, _agent, events) = make_session();
    session.seed_config_options(AgentChatConfigOption::parse(Some(&settings())));
    session.start(None);
    session.set_config_option("model", "a/two");
    assert!(picked(&events).is_empty(), "not before the agent answered");
    settle(&mut session);
    assert_eq!(picked(&events), [model_is("a/two")]);
}

#[test]
fn a_model_picked_with_another_agent_goes_before_the_effort_picked_last() {
    let (mut session, agent, events) = make_session();
    let effort = ("effort".to_owned(), "high".to_owned());
    session.set_opening_options(vec![("model".to_owned(), "a/one".to_owned()), effort]);
    session.pick_opening_model("model", "a/two");
    session.start(None);
    settle(&mut session);
    assert_eq!(agent.methods(), ["initialize", "session/new", "session/set_config_option"]);
    assert_eq!(agent.requests()[2].1["value"], json!("a/two"));
    assert_eq!(picked(&events), [model_is("a/two")]);
}

/// A chat whose agent can go back, after one finished turn per text. Each prompt's id is its
/// text.
fn after_turns(texts: &[&str], rewind: Value) -> (AgentChatSession, FakeAgent) {
    let (mut session, agent, _) = make_session();
    agent.state().rewind = Some(rewind);
    session.start(None);
    settle(&mut session);
    for text in texts {
        assert!(session.send(text));
        agent.notify("_session/prompt_id", json!({"promptId": text}));
        agent.end_turn("end_turn");
        settle(&mut session);
    }
    (session, agent)
}

fn turn_texts(session: &AgentChatSession) -> Vec<String> {
    session.thread().turns.iter().map(|turn| turn.user_message.text.clone()).collect()
}

#[test]
fn going_back_drops_the_message_and_what_followed_and_hands_the_message_over() {
    let (mut session, agent) =
        after_turns(&["one", "two", "three"], json!({"rewoundTo": "two", "filesRestored": true}));
    let target = session.thread().turns[1].id.clone();
    assert!(session.can_rewind_to(&target));

    assert!(session.rewind_to(&target, true));
    assert!(!session.can_rewind_to(&target), "one at a time");
    settle(&mut session);

    assert_eq!(turn_texts(&session), ["one"]);
    assert_eq!(session.take_rewound_prompt().as_deref(), Some("two"));
    assert_eq!(session.take_rewound_prompt(), None);
    let (_, params) = agent.requests().into_iter().find(|r| r.0 == "_session/rewind").expect("asked");
    assert_eq!(params["promptIds"], json!(["three", "two"]), "newest first, the target last");
    assert_eq!(params["restoreFiles"], json!(true));

    // The next message starts a turn as usual.
    assert!(session.send("two, reworded"));
    assert_eq!(turn_texts(&session), ["one", "two, reworded"]);
}

#[test]
fn going_back_only_part_of_the_way_shows_what_the_agent_still_knows_and_says_so() {
    let (mut session, _agent) =
        after_turns(&["one", "two", "three"], json!({"rewoundTo": "three", "error": "it was cleared"}));
    let target = session.thread().turns[0].id.clone();
    assert!(session.rewind_to(&target, false));
    settle(&mut session);

    assert_eq!(turn_texts(&session), ["one", "two"]);
    assert_eq!(session.take_rewound_prompt(), None, "the message is still in the chat");
    let thread = session.thread();
    let last = thread.turns[1].items.last().map(|item| item.kind.clone());
    assert!(
        matches!(&last, Some(TurnItemKind::Error { message }) if message.contains("part of the way") && message.contains("it was cleared")),
        "{last:?}"
    );
}

#[test]
fn an_agent_that_cannot_go_back_offers_no_message_to_go_back_to() {
    let (mut session, agent, _) = started();
    assert!(session.send("one"));
    agent.notify("_session/prompt_id", json!({"promptId": "one"}));
    agent.end_turn("end_turn");
    settle(&mut session);
    let turn = session.thread().turns[0].id.clone();
    assert_eq!(session.rewind_support(), None);
    assert!(!session.can_rewind_to(&turn));
    assert!(!session.rewind_to(&turn, false));
}

#[test]
fn going_back_past_a_handoff_sends_its_context_again() {
    let (mut session, agent, _) = make_session();
    agent.state().rewind = Some(json!({"rewoundTo": "one"}));
    session.set_handoff_context(Some("Earlier: the plan".into()));
    session.start(None);
    settle(&mut session);
    assert!(session.send("one"));
    agent.notify("_session/prompt_id", json!({"promptId": "one"}));
    agent.end_turn("end_turn");
    settle(&mut session);
    let turn = session.thread().turns[0].id.clone();
    assert!(session.rewind_to(&turn, false));
    settle(&mut session);
    assert!(session.send("one, reworded"));
    assert_eq!(
        agent.sent_prompts(),
        [json!("Earlier: the plan\n\none"), json!("Earlier: the plan\n\none, reworded")]
    );
}

#[test]
fn a_usage_limit_holds_the_queue_until_the_person_resumes() {
    let (mut session, agent, _) = started();
    assert!(session.send("one"));
    assert!(session.send("queued"));
    agent.hit_limit(Some(4_000_000_000));
    settle(&mut session);

    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(session.queued_prompts(), ["queued"], "it would only be refused too");
    let limit = session.usage_limit().cloned().expect("limited");
    assert_eq!(limit.resets_at.map(|at| at.timestamp()), Some(4_000_000_000));
    assert!(!limit.resumes, "only when asked");

    assert!(session.resume_after_limit());
    assert_eq!(session.usage_limit(), None);
    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(agent.sent_prompts(), [json!("one"), json!("Continue where you left off."), json!("queued")]);
}

#[test]
fn a_turn_told_to_resume_at_the_reset_goes_on_then_and_waits_again_when_refused() {
    let (mut session, agent, _) = started();
    let reset = soprano_agents::Date::from_timestamp(4_000_000_000, 0).expect("date");
    assert!(session.send("one"));
    agent.hit_limit(Some(reset.timestamp()));
    settle(&mut session);

    let later = reset + chrono::TimeDelta::minutes(1);
    assert!(!session.resume_if_reset(later), "not asked for");
    session.set_resume_at_reset(true);
    assert!(!session.resume_if_reset(reset - chrono::TimeDelta::minutes(1)));
    assert!(session.resume_if_reset(later));
    assert_eq!(agent.sent_prompts().len(), 2);

    // Refused again with a later reset: still wanted. Refused without one: up to the person.
    agent.hit_limit(Some(reset.timestamp() + 3_600));
    settle(&mut session);
    assert!(session.usage_limit().expect("limited").resumes);
    assert!(session.resume_if_reset(later + chrono::TimeDelta::hours(1)));
    agent.hit_limit(None);
    settle(&mut session);
    assert!(!session.usage_limit().expect("limited").resumes);
}

#[test]
fn a_chat_held_by_a_usage_limit_goes_on_after_an_account_switch() {
    for (resumes, expected) in
        [(false, vec![json!("queued")]), (true, vec![json!("Continue where you left off."), json!("queued")])]
    {
        let (old, new) = (FakeAgent::default(), FakeAgent::default());
        let peers = RefCell::new(vec![old.clone(), new.clone()]);
        let mut session = AgentChatSession::with_peer_factory(
            launch(),
            Box::new(move |_| Box::new(peers.borrow_mut().remove(0))),
        );
        session.start(None);
        settle(&mut session);
        assert!(session.can_switch_account());
        assert!(session.send("one"));
        assert!(session.send("queued"));
        assert!(!session.can_switch_account(), "a turn is running");
        old.hit_limit(Some(4_000_000_000));
        settle(&mut session);
        session.set_resume_at_reset(resumes);

        assert!(session.can_switch_account(), "the new account is what lets it go on");
        session.restart_on_new_account(None);
        old.exit(0, "");
        settle(&mut session);
        assert_eq!(session.usage_limit(), None);
        assert_eq!(new.methods()[..2], ["initialize", "session/load"]);
        while new.waiting_prompts() > 0 {
            new.end_turn("end_turn");
            settle(&mut session);
        }
        assert_eq!(new.sent_prompts(), expected);
        assert_eq!(old.sent_prompts(), [json!("one")]);
    }
}

#[test]
fn an_account_switch_leaves_messages_a_stop_held_alone() {
    let (mut session, agent, _) = started();
    assert!(session.send("one"));
    assert!(session.send("queued"));
    session.cancel();
    agent.end_turn("cancelled");
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert_eq!(session.queued_prompts(), ["queued"]);
    assert!(!session.can_switch_account(), "a restart would send it and undo the stop");
}

#[test]
fn an_ordinary_failure_is_no_usage_limit_and_the_queue_goes_on() {
    let (mut session, agent, _) = started();
    assert!(session.send("one"));
    assert!(session.send("queued"));
    let id = agent.state().prompts.remove(0);
    let error = JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "Overloaded");
    agent.sink().send(PeerEvent::Response { id, result: Err(error) });
    settle(&mut session);
    assert_eq!(session.usage_limit(), None);
    assert_eq!(agent.sent_prompts(), [json!("one"), json!("queued")]);
}

#[test]
fn an_edited_queued_message_keeps_its_place_and_the_queue_waits_for_the_edit() {
    let (mut session, agent, _) = started();
    for text in ["one", "two", "three"] {
        assert!(session.send(text));
    }
    let id = session.queued_messages()[0].id.clone();
    assert_eq!(session.edit_queued_prompt(&id).as_deref(), Some("two"));

    agent.end_turn("end_turn");
    settle(&mut session);
    assert_eq!(session.phase(), &ChatPhase::Ready, "two is being edited, three comes after it");

    session.finish_queued_edit("two, reworded");
    assert_eq!(agent.sent_prompts(), [json!("one"), json!("two, reworded")]);
    assert_eq!(session.queued_prompts(), ["three"]);
}

#[test]
fn a_cancelled_or_emptied_queue_edit_leaves_or_removes_the_message() {
    let (mut session, agent, _) = started();
    for text in ["one", "two", "three"] {
        assert!(session.send(text));
    }
    let id = session.queued_messages()[0].id.clone();
    session.edit_queued_prompt(&id);
    session.cancel_queued_edit();
    assert_eq!(session.queued_prompts(), ["two", "three"]);
    session.edit_queued_prompt(&id);
    session.finish_queued_edit("  ");
    assert_eq!(session.queued_prompts(), ["three"]);

    // After a stop the queue stays held, also once an edit ends.
    let id = session.queued_messages()[0].id.clone();
    session.edit_queued_prompt(&id);
    session.cancel();
    agent.end_turn("cancelled");
    settle(&mut session);
    session.finish_queued_edit("three, reworded");
    assert_eq!(session.queued_prompts(), ["three, reworded"]);
    assert_eq!(agent.sent_prompts(), [json!("one")]);
}

#[test]
fn a_failed_session_load_does_not_send_queued_replies_into_the_fallback_session() {
    let (mut session, agent, _) = make_session();
    agent.state().load_error = Some(JsonRpcError::new(JsonRpcError::INTERNAL_ERROR, "Resource not found"));
    session.start(Some("missing-settled-conv"));
    assert!(session.reply("continue where you left off"));
    let queued_id = session.queued_messages()[0].id.clone();
    assert_eq!(session.edit_queued_prompt(&queued_id).as_deref(), Some("continue where you left off"));
    settle(&mut session);

    assert_eq!(session.phase(), &ChatPhase::Ready);
    assert!(
        agent.sent_prompts().is_empty(),
        "queued reply meant for the missing conversation must not be sent to the new fallback session"
    );
    assert!(session.queued_prompts().is_empty());
    assert!(session.editing_queued().is_none(), "stale queued-edit id must clear on load failure");
}
